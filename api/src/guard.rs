//! What keeps two nodes from ever running one machine.
//!
//! A machine on the shared store can be started by any member, so before a
//! member takes over a machine of a node that went silent it has to know
//! that node is not still writing the disk. "It stopped answering" is not
//! knowing: a node cut off from the others may be running everything.
//!
//! The answer is on the store itself, the one thing both sides must reach
//! to do any harm.
//!
//! - **The beat.** Every member that runs machines from the store rewrites
//!   a small file there, `.nodes/<its number>`, every five seconds. The
//!   other members watch those files. A node whose file keeps changing is
//!   alive and has its storage, whatever the cluster's network says: its
//!   machines are left alone. A node whose file has stood still for
//!   the cluster's wait before taking is no longer writing anything there.
//! - **The node's own limit.** A member that has not managed to write its
//!   beat for its own limit kills its machines from the store, by itself.
//!   That limit is well under the cluster's wait before taking, so by the time anyone else
//!   may start them they are dead.
//! - **The watchdog.** The rule above is this program's to keep, and this
//!   program can hang. While it runs machines from the store it holds the
//!   kernel's watchdog and feeds it; if it stops for the watchdog's time, the
//!   kernel restarts the node, machines and all.
//! - **Maintenance.** Stopping this program on purpose releases the
//!   watchdog and says so in the cluster's record, so nobody takes for dead
//!   a node whose administrator is updating it.
//!
//! Under all of it there is still the lock `caiman-vmm` takes on the image.
//!
//! Times are measured on each node's own steady clock, between its own
//! observations. Nothing compares the clocks of two nodes.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde_json::{json, Value};
use tracing::{error, info, warn};

use crate::vm::state::VmState;

const NODES: &str = ".nodes";

// ---- the beat ----------------------------------------------------------------------

/// Write this node's beat: set the time on its file. The file is made once
/// and then only its time changes, which takes no room on the store. A
/// beat that needed room would stop on a full store, on every node at
/// once, and every node would then kill its machines.
fn write_beat(store: &Path, id: u64, addr: &str, beat: u64) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let dir = store.join(NODES);
    let file = dir.join(id.to_string());
    if !file.is_file() {
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(".{id}.new"));
        let mut new = std::fs::File::create(&tmp)?;
        new.write_all(json!({ "id": id.to_string(), "addr": addr }).to_string().as_bytes())?;
        new.sync_all()?;
        std::fs::rename(tmp, &file)?;
    }
    // The beat itself is the time written: it only has to differ each time.
    let stamp = libc::timespec { tv_sec: (beat / 1_000_000_000) as libc::time_t, tv_nsec: (beat % 1_000_000_000) as _ };
    let path = std::ffi::CString::new(file.as_os_str().as_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), [stamp, stamp].as_ptr(), 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// What a node's beat looks like from outside, without opening it: which
/// file it is and when it was written. A new beat is a new file, so this
/// changes with every beat.
///
/// Not opening it is the point. On NFS a server may hand a client that
/// opens a file a delegation on it, and has to take it back before another
/// client may replace the file. If the client holding it is the node that
/// just died, taking it back waits for a timeout of a minute and more, and
/// for that long the *healthy* node cannot write its own beat: one node's
/// death would make the others kill their machines. Seen in the lab. So a
/// beat is only ever looked at, and the look asks the server each time
/// instead of trusting what this node remembers of the file.
fn look_at_beat(store: &Path, id: u64) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    // The part of the kernel's `struct statx` that is read here.
    #[repr(C)]
    struct Statx {
        mask: u32,
        blksize: u32,
        attributes: u64,
        nlink: u32,
        uid: u32,
        gid: u32,
        mode: u16,
        _pad: u16,
        ino: u64,
        size: u64,
        blocks: u64,
        attributes_mask: u64,
        atime: [u64; 2],
        btime: [u64; 2],
        ctime: [u64; 2],
        mtime_sec: i64,
        mtime_nsec: u32,
        _rest: [u8; 256 - 124],
    }
    const AT_STATX_FORCE_SYNC: libc::c_int = 0x2000;
    const STATX_BASIC_STATS: libc::c_uint = 0x7ff;
    let path = std::ffi::CString::new(store.join(NODES).join(id.to_string()).as_os_str().as_bytes()).ok()?;
    let mut st: Statx = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::syscall(libc::SYS_statx, libc::AT_FDCWD, path.as_ptr(), AT_STATX_FORCE_SYNC, STATX_BASIC_STATS, &mut st as *mut Statx)
    };
    if rc != 0 {
        return None;
    }
    // One number that differs whenever the file or its time of writing does.
    Some(st.ino.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (st.mtime_sec as u64).wrapping_mul(1_000_000_007) ^ st.mtime_nsec as u64 ^ st.size.rotate_left(48))
}

/// What this node has seen of the others' beats: the last value of each
/// and when it was first seen.
#[derive(Default)]
struct Watch {
    seen: HashMap<u64, (u64, Instant)>,
    /// When this node began watching. A node with no beat at all has been
    /// seen to have none only since then.
    began: Option<Instant>,
}

impl Watch {
    /// This node began watching, if it had not yet.
    fn begin(&mut self, now: Instant) {
        self.began.get_or_insert(now);
    }

    fn note(&mut self, beats: &HashMap<u64, u64>, now: Instant) {
        self.began.get_or_insert(now);
        for (id, beat) in beats {
            match self.seen.get(id) {
                Some((last, _)) if last == beat => {}
                _ => {
                    self.seen.insert(*id, (*beat, now));
                }
            }
        }
    }

    /// For how long `id` has been seen not to write. None: not watched long
    /// enough to say anything.
    fn still_for(&self, id: u64, now: Instant) -> Option<Duration> {
        match self.seen.get(&id) {
            Some((_, since)) => Some(now.duration_since(*since)),
            None => self.began.map(|began| now.duration_since(began)),
        }
    }
}

fn watch() -> &'static Mutex<Watch> {
    static WATCH: std::sync::OnceLock<Mutex<Watch>> = std::sync::OnceLock::new();
    WATCH.get_or_init(Default::default)
}

/// When this node last wrote its own beat.
static LAST_WRITTEN: Mutex<Option<Instant>> = Mutex::new(None);
/// One write of this node's beat at a time, and one look at each other
/// node's: on a store that stopped answering they do not return, and must
/// not pile up. Each is on its own, so that a look that waits on a dead
/// node holds up neither this node's beat nor the look at the others.
static AT_THE_STORE: AtomicBool = AtomicBool::new(false);
static LOOKING_AT: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);

/// For how long this node has seen `id` write nothing to the store.
pub fn silent_on_the_store(id: u64) -> Option<Duration> {
    watch().lock().unwrap().still_for(id, Instant::now())
}

/// Whether this node is itself reaching the store right now. What it sees
/// of the others means something only then: a node that cannot reach the
/// store sees every beat stand still.
pub fn i_reach_the_store() -> bool {
    LAST_WRITTEN.lock().unwrap().is_some_and(|at| at.elapsed() < crate::timing::now().beat * 2 + Duration::from_secs(2))
}

/// Whether `id` was seen writing to the store just now.
pub fn writing_to_the_store(id: u64) -> bool {
    i_reach_the_store() && silent_on_the_store(id).is_some_and(|still| still < crate::timing::now().beat * 3)
}

/// Whether this node has seen for itself that `id` is no longer writing to
/// the store, for long enough that its machines can be taken.
pub fn gone_from_the_store(id: u64) -> bool {
    i_reach_the_store() && silent_on_the_store(id).is_some_and(|still| still >= crate::timing::now().take_after)
}

/// `mark` is the store's mark as the cluster knows it. This node writes its
/// beat only into a directory that holds that mark. Everything that touches
/// the store happens here, off the loop: on a store that stopped answering
/// these calls do not return, and the loop must go on counting.
fn round_at_the_store(store: PathBuf, id: u64, addr: String, mark: Option<String>) {
    static BEAT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if AT_THE_STORE.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::task::spawn_blocking(move || {
        let writes = mark.is_some() && crate::shared::mark_at(&store) == mark;
        if writes {
            // This node's clock in nanoseconds, plus a count so that two
            // beats never carry the same value even if the clock stands.
            let beat = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
                + BEAT.fetch_add(1, Ordering::SeqCst);
            match write_beat(&store, id, &addr, beat) {
                Ok(()) => {
                    let now = Instant::now();
                    *LAST_WRITTEN.lock().unwrap() = Some(now);
                    watch().lock().unwrap().note(&HashMap::from([(id, beat)]), now);
                }
                Err(e) => warn!("guard: this node's beat could not be written to the store: {e}"),
            }
        }
        AT_THE_STORE.store(false, Ordering::SeqCst);
    });
}

/// Look at the beats of the other members, each on its own.
fn look_at_the_others(store: &Path, others: Vec<u64>) {
    watch().lock().unwrap().begin(Instant::now());
    for id in others {
        if !LOOKING_AT.lock().unwrap().get_or_insert_with(Default::default).insert(id) {
            continue; // the last look at this one has not come back
        }
        let store = store.to_path_buf();
        tokio::task::spawn_blocking(move || {
            if let Some(beat) = look_at_beat(&store, id) {
                watch().lock().unwrap().note(&HashMap::from([(id, beat)]), Instant::now());
            }
            if let Some(looking) = LOOKING_AT.lock().unwrap().as_mut() {
                looking.remove(&id);
            }
        });
    }
}

// ---- the node's own limit ----------------------------------------------------------

/// What a node does about its machines from the store, given when it last
/// wrote its beat.
#[derive(Debug, PartialEq)]
enum Verdict {
    /// Nothing from the store runs here.
    Idle,
    /// Machines run and the beat is fresh: feed the watchdog.
    Guarding,
    /// The beat is too old: these machines must die now.
    Kill,
}

/// `since_beat`: time since this node last wrote its beat, or since this
/// API started if it has not written one yet. A restarted API finds its
/// machines running and gets the same its own limit to prove it can reach
/// the store; it must not kill them for not having tried yet.
fn verdict(running: usize, since_beat: Duration, own_limit: Duration) -> Verdict {
    match running {
        0 => Verdict::Idle,
        _ if since_beat < own_limit => Verdict::Guarding,
        _ => Verdict::Kill,
    }
}

fn shared_machines_running() -> Vec<VmState> {
    VmState::list_all().into_iter().filter(|vm| vm.storage.as_deref() == Some("shared") && vm.is_alive()).collect()
}

/// Machines this guard killed. Their process ending is not the guest
/// switching itself off: they are still wanted running, somewhere else.
fn killed() -> &'static Mutex<std::collections::HashSet<String>> {
    static KILLED: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    KILLED.get_or_init(Default::default)
}

/// The machine is being started again: what the guard did to it before is
/// over.
pub fn starting(id: &str) {
    killed().lock().unwrap().remove(id);
}

/// Whether the guard, and not its guest, ended this machine.
pub fn killed_by_the_guard(id: &str) -> bool {
    killed().lock().unwrap().contains(id)
}

// ---- the watchdog --------------------------------------------------------------------

/// The device and the seconds it was last told to wait.
struct Watchdog(std::fs::File, i32);

static WATCHDOG: Mutex<Option<Watchdog>> = Mutex::new(None);

/// WDIOC_SETTIMEOUT
const SET_TIMEOUT: u32 = 0xC004_5706;

fn watchdog_device() -> Option<PathBuf> {
    match std::env::var("CAIMAN_WATCHDOG") {
        Ok(v) if v == "off" => None,
        Ok(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => Some(PathBuf::from("/dev/watchdog")),
    }
}

/// Take the watchdog, or feed it if it is already held.
fn feed_watchdog() {
    static SAID: AtomicBool = AtomicBool::new(false);
    let wanted = crate::timing::now().watchdog.as_secs() as i32;
    let mut held = WATCHDOG.lock().unwrap();
    if held.is_none() {
        let Some(device) = watchdog_device() else { return };
        match std::fs::OpenOptions::new().write(true).open(&device) {
            Ok(file) => {
                use std::os::fd::AsRawFd;
                let mut secs: libc::c_int = wanted;
                unsafe { libc::ioctl(file.as_raw_fd(), SET_TIMEOUT as _, &mut secs) };
                info!("guard: holding {} ({secs}s): if this API stops, the kernel restarts the node", device.display());
                *held = Some(Watchdog(file, wanted));
            }
            Err(e) => {
                if !SAID.swap(true, Ordering::SeqCst) {
                    warn!(
                        "guard: no watchdog at {} ({e}). If this API hangs while machines from the shared store run, \
                         nothing will stop them; load a watchdog (modprobe softdog) for that to be covered",
                        device.display()
                    );
                }
                return;
            }
        }
    }
    if let Some(Watchdog(file, told)) = held.as_mut() {
        // The cluster's timing changed while the watchdog was held.
        if *told != wanted {
            use std::os::fd::AsRawFd;
            let mut secs: libc::c_int = wanted;
            unsafe { libc::ioctl(file.as_raw_fd(), SET_TIMEOUT as _, &mut secs) };
            info!("guard: the watchdog now waits {secs}s");
            *told = wanted;
        }
        let _ = file.write_all(b"\0");
    }
}

/// Give the watchdog back: the letter V tells the kernel this is on
/// purpose, and it stops counting.
fn release_watchdog() {
    if let Some(Watchdog(mut file, _)) = WATCHDOG.lock().unwrap().take() {
        let _ = file.write_all(b"V");
        info!("guard: watchdog released");
    }
}

/// Once in the life of this program, the first time it has nothing to
/// guard: stop a watchdog that an earlier run of it left counting.
///
/// A run that ended without saying goodbye (it crashed, it was killed)
/// left the watchdog counting, which is the point: a node whose guard is
/// gone must not go on running machines from the store. The run that
/// follows takes the watchdog again if there are such machines. If there
/// are none (the last one was moved away just before), nobody took it,
/// and the node restarted half a minute later with nothing on it that
/// called for that, taking its other machines down. Seen in the lab.
fn calm_a_watchdog_left_counting() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let Some(device) = watchdog_device() else { return };
    // Opening it takes it; the letter V and closing give it back stopped.
    if let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(&device) {
        let _ = file.write_all(b"V");
        info!("guard: nothing from the shared store runs here; a watchdog left counting by an earlier run, if any, is stopped");
    }
}

// ---- maintenance ----------------------------------------------------------------------

fn maintenance_key(id: u64) -> String {
    format!("node/{id}/maintenance")
}

/// Whether `id` said it was being stopped on purpose.
pub async fn in_maintenance(cluster: &Cluster, id: u64) -> bool {
    cluster.get(&maintenance_key(id)).await.is_some()
}

/// The API is being stopped on purpose (SIGTERM): say so and let go of the
/// watchdog. The machines keep running; nobody should take them for lost.
pub async fn going_down() {
    if let Some(cluster) = crate::cluster::current().await {
        let said = cluster.write(Command::Put {
            key: maintenance_key(cluster.id()),
            value: json!(chrono::Utc::now().to_rfc3339()),
        });
        match tokio::time::timeout(Duration::from_secs(3), said).await {
            Ok(Ok(_)) => {
                info!("guard: stopping on purpose; the cluster knows");
                // Written directly: this process is about to end.
                let event = json!({ "at": chrono::Utc::now(), "node": sysinfo::System::host_name().unwrap_or_default(), "level": "info",
                    "text": "Its API was stopped on purpose. The node is in maintenance: its machines go on running and nobody takes them." });
                let key = format!("event/{:013}-{:x}-stop", chrono::Utc::now().timestamp_millis(), cluster.id());
                let _ = tokio::time::timeout(Duration::from_secs(2), cluster.write(Command::Put { key, value: event })).await;
            }
            _ => warn!("guard: stopping on purpose, and the cluster could not be told"),
        }
    }
    release_watchdog();
}

/// What this node knows of a member, for whoever looks at the cluster.
pub async fn about(cluster: &Cluster, id: u64) -> Value {
    json!({
        "storeSilentSecs": silent_on_the_store(id).map(|d| d.as_secs()),
        "goneFromStore": gone_from_the_store(id),
        "maintenance": in_maintenance(cluster, id).await,
    })
}

// ---- the round ---------------------------------------------------------------------------

/// Runs for the life of the API.
pub async fn run() {
    let mut trying_since: Option<Instant> = None;
    let mut back = false;
    let mut said_kill = false;
    loop {
        tokio::time::sleep(crate::timing::now().beat).await;
        let Some(cluster) = crate::cluster::current().await else {
            release_watchdog();
            continue;
        };
        // Back from being stopped on purpose.
        if !back && cluster.status().has_quorum {
            if in_maintenance(&cluster, cluster.id()).await {
                let _ = cluster.write(Command::Delete { key: maintenance_key(cluster.id()) }).await;
                crate::events::note(crate::events::Level::Info, None, "Its API is running again. The node is out of maintenance.");
            }
            crate::drain::after_a_restart(&cluster).await;
            crate::power::back(&cluster).await;
            back = true;
        }

        let running = shared_machines_running();
        // Only a cluster that has a store has anything to guard.
        let mark = cluster.get("store/shared").await.and_then(|m| m.as_str().map(str::to_string));
        if mark.is_some() || !running.is_empty() {
            // The limit counts from the first time this node had a beat to
            // write, not from when its API started: a node that ran for an
            // hour before its cluster got a store has not been failing to
            // reach it for an hour.
            trying_since.get_or_insert_with(Instant::now);
            let store = crate::shared::dir();
            let me = cluster.id();
            look_at_the_others(&store, cluster.status().members.iter().map(|m| m.id).filter(|id| *id != me).collect());
            round_at_the_store(store, me, cluster.addr().to_string(), mark);
        }

        let since_beat = LAST_WRITTEN.lock().unwrap().or(trying_since).map(|at| at.elapsed()).unwrap_or_default();
        match verdict(running.len(), since_beat, crate::timing::now().own_limit) {
            Verdict::Idle => {
                release_watchdog();
                calm_a_watchdog_left_counting();
                said_kill = false;
            }
            Verdict::Guarding => {
                feed_watchdog();
                said_kill = false;
            }
            Verdict::Kill => {
                if !said_kill {
                    error!(
                        "guard: this node has not reached the shared store for {}s. Its {} machine(s) from the store are \
                         being killed, so that another node can run them safely",
                        since_beat.as_secs(),
                        running.len()
                    );
                    said_kill = true;
                }
                for mut vm in running {
                    if killed().lock().unwrap().insert(vm.id.clone()) {
                        crate::events::note(
                            crate::events::Level::Error,
                            Some((&vm.id, &vm.name)),
                            format!(
                                "The node could not reach the shared store for {} s and killed this machine, so that another node can run it safely.",
                                since_beat.as_secs()
                            ),
                        );
                    }
                    let _ = crate::vm::runner::kill_vm(&mut vm);
                }
                // The watchdog is fed only once they are really gone; if
                // they cannot be killed, the kernel takes the node down.
                if shared_machines_running().is_empty() {
                    feed_watchdog();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_beat_looks_different_each_time_it_is_written_and_only_then() {
        let store = std::env::temp_dir().join(format!("caiman-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&store).unwrap();
        assert_eq!(look_at_beat(&store, 7), None, "no beat yet");
        write_beat(&store, 7, "http://n7", 1_796_000_000_000_000_041).unwrap();
        let first = look_at_beat(&store, 7).expect("a beat is there");
        assert_eq!(look_at_beat(&store, 7), Some(first), "looking does not change it");
        write_beat(&store, 7, "http://n7", 1_796_000_000_000_000_042).unwrap();
        let second = look_at_beat(&store, 7).unwrap();
        assert_ne!(first, second, "a beat one step later looks different");
        // The file says whose it is, for a person who looks, and a beat
        // does not rewrite it.
        let text = std::fs::read_to_string(store.join(NODES).join("7")).unwrap();
        assert!(text.contains("http://n7"), "{text}");
        assert!(!store.join(NODES).join(".7.new").exists());
        assert_eq!(look_at_beat(&store, 9), None);
        let _ = std::fs::remove_dir_all(store);
    }

    #[test]
    fn a_node_is_gone_only_after_standing_still_long_enough() {
        let mut watch = Watch::default();
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let beats = |a: u64, b: u64| HashMap::from([(1u64, a), (2u64, b)]);

        assert_eq!(watch.still_for(1, at(0)), None, "not watching yet");
        watch.note(&beats(10, 10), at(0));
        watch.note(&beats(11, 10), at(5));
        watch.note(&beats(12, 10), at(10));
        // Node 1 keeps writing; node 2 has not moved since first seen.
        assert_eq!(watch.still_for(1, at(12)), Some(Duration::from_secs(2)));
        assert_eq!(watch.still_for(2, at(12)), Some(Duration::from_secs(12)));
        let take_after = crate::timing::Times::of(crate::timing::Profile::Normal).take_after;
        assert!(watch.still_for(2, at(44)).unwrap() < take_after);
        assert!(watch.still_for(2, at(45)).unwrap() >= take_after);
        // It writes again: the count starts over.
        watch.note(&beats(12, 11), at(50));
        assert_eq!(watch.still_for(2, at(52)), Some(Duration::from_secs(2)));
        // A node with no beat at all: silent for as long as this one watched.
        assert_eq!(watch.still_for(3, at(60)), Some(Duration::from_secs(60)));
    }

    #[test]
    fn a_node_kills_its_machines_before_anyone_may_take_them() {
        let limit = Duration::from_secs(20);
        assert_eq!(verdict(0, Duration::from_secs(500), limit), Verdict::Idle);
        assert_eq!(verdict(2, Duration::from_secs(4), limit), Verdict::Guarding);
        // An API just restarted, machines running, no beat written yet.
        assert_eq!(verdict(2, Duration::from_secs(5), limit), Verdict::Guarding);
        assert_eq!(verdict(2, limit, limit), Verdict::Kill);
        // A shorter limit kills sooner. The order the whole thing rests on
        // is checked with the profiles, in `timing`.
        assert_eq!(verdict(2, Duration::from_secs(16), Duration::from_secs(15)), Verdict::Kill);
    }
}
