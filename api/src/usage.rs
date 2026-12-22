//! How busy this node and each of its machines are, read from /proc.
//!
//! A percentage of processor time needs two readings some time apart, so a
//! single look when somebody asks always says nothing. This keeps the last
//! reading and looks again every few seconds; whoever answers a request
//! takes what was worked out last. Nothing here changes a machine: it only
//! reads.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::vm::state::{VmState, VmStatus};

/// How often the readings are taken.
const EVERY: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Seen {
    /// (busy, all) jiffies of the node at the last look.
    node: Option<(u64, u64)>,
    node_pct: Option<f64>,
    /// For each monitor process: its jiffies and when they were read.
    machines: HashMap<u32, (u64, Instant)>,
    machine_pct: HashMap<u32, f64>,
    /// For each monitor process: the memory it and its worker hold, in MiB.
    machine_mib: HashMap<u32, u64>,
}

fn seen() -> &'static Mutex<Seen> {
    static SEEN: OnceLock<Mutex<Seen>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(Seen::default()))
}

/// The first line of /proc/stat as (busy, all) jiffies. Idle and waiting
/// for disk are not busy; time given to guests is already inside user time.
pub fn node_jiffies(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let n: Vec<u64> = line.split_whitespace().skip(1).take(8).filter_map(|f| f.parse().ok()).collect();
    if n.len() < 4 { return None; }
    let all: u64 = n.iter().sum();
    let idle = n[3] + n.get(4).copied().unwrap_or(0);
    Some((all.saturating_sub(idle), all))
}

/// The jiffies a process has run, in its own code and in the kernel's,
/// from its /proc/PID/stat. Its name may hold spaces and brackets, so the
/// fields are counted from the last closing bracket.
pub fn process_jiffies(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // After the name: state is the 1st field, utime the 12th, stime the 13th.
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

/// The process that started this one, from its /proc/PID/stat.
pub fn parent_of(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After the name: state is the 1st field, the parent the 2nd.
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// The memory a process holds, in kB, from its /proc/PID/status.
pub fn resident_kb(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// A machine is two processes: the monitor the API started, which only
/// watches, and the worker it starts in turn, which holds the guest's
/// memory and runs its processors. What the machine uses is what both
/// use: `all` is every process as (pid, parent, jiffies), and the answer
/// is the pids to count and the jiffies they have run between them.
pub fn family(monitor: u32, all: &[(u32, u32, u64)]) -> (Vec<u32>, u64) {
    let mine: Vec<&(u32, u32, u64)> = all.iter().filter(|(pid, parent, _)| *pid == monitor || *parent == monitor).collect();
    (mine.iter().map(|p| p.0).collect(), mine.iter().map(|p| p.2).sum())
}

/// Every process of the node as (pid, parent, jiffies).
fn processes() -> Vec<(u32, u32, u64)> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            Some((pid, parent_of(&stat)?, process_jiffies(&stat)?))
        })
        .collect()
}

/// Percentage of the node's processors that were busy between two looks.
pub fn node_share(before: (u64, u64), now: (u64, u64)) -> Option<f64> {
    let all = now.1.checked_sub(before.1)?;
    if all == 0 { return None; }
    Some((now.0.saturating_sub(before.0) as f64 / all as f64 * 100.0).clamp(0.0, 100.0))
}

/// Percentage of its own processors a machine used: `jiffies` run in
/// `secs` seconds, with `per_sec` jiffies to the second, by a machine of
/// `cpus` processors.
pub fn machine_share(jiffies: u64, secs: f64, per_sec: f64, cpus: u32) -> Option<f64> {
    if secs <= 0.0 || per_sec <= 0.0 { return None; }
    Some((jiffies as f64 / per_sec / secs / cpus.max(1) as f64 * 100.0).clamp(0.0, 100.0))
}

fn look() {
    let per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let node = std::fs::read_to_string("/proc/stat").ok().and_then(|s| node_jiffies(&s));
    let mut ids: HashMap<u32, String> = HashMap::new();
    let running: Vec<(u32, u32)> = VmState::list_all().into_iter()
        .filter(|v| v.status == VmStatus::Active)
        .filter_map(|v| { ids.insert(v.pid?, v.id.clone()); Some((v.pid?, v.cpus as u32)) })
        .collect();
    let now = Instant::now();
    let all = if running.is_empty() { Vec::new() } else { processes() };
    let read: Vec<(u32, u32, u64, Option<u64>)> = running.into_iter()
        .filter_map(|(pid, cpus)| {
            let (pids, jiffies) = family(pid, &all);
            if pids.is_empty() { return None; }
            let kb: Vec<u64> = pids.iter()
                .filter_map(|p| resident_kb(&std::fs::read_to_string(format!("/proc/{p}/status")).ok()?))
                .collect();
            let mib = (!kb.is_empty()).then(|| kb.iter().sum::<u64>() / 1024);
            Some((pid, cpus, jiffies, mib))
        })
        .collect();

    let mut s = seen().lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(before), Some(n)) = (s.node, node) {
        s.node_pct = node_share(before, n);
    }
    s.node = node;
    let mut machines = HashMap::new();
    let mut pct = HashMap::new();
    let mut held = HashMap::new();
    for (pid, cpus, jiffies, mib) in read {
        if let Some(mib) = mib { held.insert(pid, mib); }
        if let Some((before, when)) = s.machines.get(&pid) {
            if let Some(p) = jiffies.checked_sub(*before)
                .and_then(|d| machine_share(d, now.duration_since(*when).as_secs_f64(), per_sec, cpus)) {
                pct.insert(pid, p);
            }
        }
        machines.insert(pid, (jiffies, now));
    }
    // What was just read also goes into what is kept of the past. A
    // machine counts once it has both figures, which is from its second look.
    let past: Vec<(String, f64, f64)> = pct.iter()
        .filter_map(|(pid, p)| Some((ids.get(pid)?.clone(), *p, *held.get(pid)? as f64)))
        .collect();
    let node_now = s.node_pct.zip(
        std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| crate::usage_history::node_memory(&m)),
    ).map(|(p, (_, used))| (p, used as f64));
    s.machines = machines;
    s.machine_pct = pct;
    s.machine_mib = held;
    drop(s);
    crate::usage_history::note(node_now, &past);
}

/// Looks every few seconds for as long as the API runs.
pub async fn run() {
    loop {
        let _ = tokio::task::spawn_blocking(look).await;
        tokio::time::sleep(EVERY).await;
    }
}

/// How busy the node's processors were at the last look, or nothing if
/// there have not been two looks yet.
pub fn node_pct() -> Option<f64> {
    seen().lock().unwrap_or_else(|e| e.into_inner()).node_pct
}

/// Put into a machine's state what it uses now: processor and memory from
/// the last look, time running worked out at this moment. A machine that is
/// not running is left with nothing.
pub fn fill(vm: &mut VmState) {
    if vm.status != VmStatus::Active { return; }
    let Some(pid) = vm.pid else { return };
    {
        let s = seen().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = s.machine_pct.get(&pid) {
            vm.cpu_usage_pct = (*p * 10.0).round() / 10.0;
        }
        if let Some(mib) = s.machine_mib.get(&pid) {
            vm.mem_used_mib = *mib;
        }
    }
    if let Some(at) = vm.started_at {
        vm.uptime_secs = (chrono::Utc::now() - at).num_seconds().max(0) as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_node_is_busy_by_what_was_not_idle() {
        let before = node_jiffies("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 2 3 4\n").unwrap();
        let now = node_jiffies("cpu  150 0 150 1500 200 0 0 0 0 0\n").unwrap();
        assert_eq!(before, (200, 1000));
        assert_eq!(now, (300, 2000));
        assert_eq!(node_share(before, now), Some(10.0));
    }

    #[test]
    fn nothing_is_said_of_the_node_without_time_between_looks() {
        assert_eq!(node_share((5, 10), (5, 10)), None);
        assert_eq!(node_jiffies("intr 1 2 3\n"), None);
    }

    #[test]
    fn a_process_is_read_past_a_name_with_spaces_and_brackets() {
        let stat = "4242 (caiman vm (web) 1) S 1 4242 4242 0 -1 4194560 100 0 0 0 730 270 0 0 20 0 5 0 1000 1 1";
        assert_eq!(process_jiffies(stat), Some(1000));
        assert_eq!(process_jiffies("garbage"), None);
    }

    #[test]
    fn a_machine_is_measured_against_its_own_processors() {
        // 500 jiffies in 5 s at 100 a second is one processor kept busy.
        assert_eq!(machine_share(500, 5.0, 100.0, 1), Some(100.0));
        assert_eq!(machine_share(500, 5.0, 100.0, 2), Some(50.0));
        assert_eq!(machine_share(5000, 5.0, 100.0, 2), Some(100.0));
        assert_eq!(machine_share(500, 0.0, 100.0, 2), None);
    }

    #[test]
    fn memory_is_what_the_process_holds() {
        assert_eq!(resident_kb("Name:\tx\nVmRSS:\t  524288 kB\n"), Some(524288));
        assert_eq!(resident_kb("Name:\tx\n"), None);
    }

    #[test]
    fn the_parent_is_read_past_a_name_with_brackets() {
        assert_eq!(parent_of("4243 (caiman (vmm)) S 4242 4242 4242 0 -1 0 0 0 0 0 7 3 0 0"), Some(4242));
        assert_eq!(parent_of("garbage"), None);
    }

    #[test]
    fn a_machine_is_its_monitor_and_the_worker_under_it() {
        // 4242 watches and 4243 runs the guest; 4300 is another machine's
        // monitor and 4301 its worker; 9 is a grandchild and is not counted.
        let all = [(1, 0, 50), (4242, 1, 10), (4243, 4242, 900), (4300, 1, 20), (4301, 4300, 400), (9, 4243, 5)];
        let (mut pids, jiffies) = family(4242, &all);
        pids.sort();
        assert_eq!(pids, [4242, 4243]);
        assert_eq!(jiffies, 910);
        assert_eq!(family(7777, &all), (vec![], 0));
    }
}
