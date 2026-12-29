//! traffic.rs -- what goes through each network card of each machine.
//!
//! A card of a machine is a tap on its node, and the kernel counts what
//! every tap carries: bytes, packets, what it had to drop. That is read
//! here every few seconds, whatever the card is to the guest (virtio or
//! e1000) and without asking the monitor anything. Nothing here changes
//! a card: it only reads.
//!
//! Everything is told as the machine sees it. What a tap sends is what
//! the machine receives, so the tap's `tx` is the machine's `in`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::vm::state::{VmState, VmStatus};

/// How often the counters are read.
const EVERY: Duration = Duration::from_secs(5);

/// What a card has carried since its tap was made on this node.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Counted {
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub packets_in: u64,
    pub packets_out: u64,
    /// Frames for the machine that the node dropped: the machine was not
    /// taking them fast enough.
    pub dropped_in: u64,
    /// Frames from the machine that the node dropped.
    pub dropped_out: u64,
    pub errors_in: u64,
    pub errors_out: u64,
}

/// What a card carried between the last two looks, by the second.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rate {
    pub in_mbps: f64,
    pub out_mbps: f64,
    pub in_pps: f64,
    pub out_pps: f64,
    pub dropped_in_ps: f64,
    pub dropped_out_ps: f64,
}

/// The counters of a tap under `sys` (`/sys/class/net`), turned to the
/// machine's side. Nothing when there is no such tap.
pub fn read(sys: &Path, tap: &str) -> Option<Counted> {
    let of = |what: &str| -> Option<u64> { std::fs::read_to_string(sys.join(tap).join("statistics").join(what)).ok()?.trim().parse().ok() };
    Some(Counted {
        bytes_in: of("tx_bytes")?,
        bytes_out: of("rx_bytes")?,
        packets_in: of("tx_packets")?,
        packets_out: of("rx_packets")?,
        dropped_in: of("tx_dropped").unwrap_or(0),
        dropped_out: of("rx_dropped").unwrap_or(0),
        errors_in: of("tx_errors").unwrap_or(0),
        errors_out: of("rx_errors").unwrap_or(0),
    })
}

/// What was carried between two readings `secs` apart. Nothing when no
/// time passed or a counter went back: the tap was made anew, and what it
/// counts now has nothing to do with what it counted before.
pub fn between(before: &Counted, now: &Counted, secs: f64) -> Option<Rate> {
    if secs <= 0.0 { return None; }
    let d = |a: u64, b: u64| b.checked_sub(a).map(|d| d as f64 / secs);
    Some(Rate {
        in_mbps: d(before.bytes_in, now.bytes_in)? * 8.0 / 1_000_000.0,
        out_mbps: d(before.bytes_out, now.bytes_out)? * 8.0 / 1_000_000.0,
        in_pps: d(before.packets_in, now.packets_in)?,
        out_pps: d(before.packets_out, now.packets_out)?,
        dropped_in_ps: d(before.dropped_in, now.dropped_in)?,
        dropped_out_ps: d(before.dropped_out, now.dropped_out)?,
    })
}

#[derive(Default)]
struct Seen {
    /// For each tap: its counters and when they were read.
    counted: HashMap<String, (Counted, Instant)>,
    rate: HashMap<String, Rate>,
}

fn seen() -> &'static Mutex<Seen> {
    static SEEN: OnceLock<Mutex<Seen>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(Seen::default()))
}

/// The key the history of a machine's network is kept under, all its
/// cards together, and that of one card.
pub fn key_of(vm_id: &str, card: Option<u8>) -> String {
    match card {
        None => format!("{vm_id}_net"),
        Some(n) => format!("{vm_id}_nic{n}"),
    }
}

/// Whether a key of the history is one of these, and not a machine's
/// processor and memory.
pub fn is_key(key: &str) -> bool {
    key.ends_with("_net") || key.rsplit_once("_nic").is_some_and(|(_, n)| n.parse::<u8>().is_ok())
}

/// One look: take in `read`, each (tap, counters), made at `now`, and
/// give the rate of every tap that had a reading before.
fn take_in(s: &mut Seen, read: Vec<(String, Counted)>, now: Instant) {
    let mut counted = HashMap::new();
    let mut rate = HashMap::new();
    for (tap, c) in read {
        if let Some((before, when)) = s.counted.get(&tap) {
            if let Some(r) = between(before, &c, now.duration_since(*when).as_secs_f64()) {
                rate.insert(tap.clone(), r);
            }
        }
        counted.insert(tap, (c, now));
    }
    s.counted = counted;
    s.rate = rate;
}

fn look() {
    let sys = crate::networks::sys();
    let sys = Path::new(&sys);
    let running: Vec<VmState> = VmState::list_all().into_iter().filter(|v| v.status == VmStatus::Active).collect();
    // The same look holds every card to what it may carry.
    crate::capture::sweep();
    crate::mirrors::keep(&running, &VmState::list_all());
    crate::limits::keep(&running.iter().flat_map(crate::limits::of).collect::<Vec<_>>());
    let machines: Vec<(String, Vec<(u8, String)>)> = running.iter().map(|v| (v.id.clone(), crate::nics::taps(v))).collect();
    let read: Vec<(String, Counted)> = machines.iter()
        .flat_map(|(_, taps)| taps.iter())
        .filter_map(|(_, tap)| Some((tap.clone(), read(sys, tap)?)))
        .collect();
    let now = Instant::now();
    let mut s = seen().lock().unwrap_or_else(|e| e.into_inner());
    take_in(&mut s, read, now);
    // What was just worked out also goes into what is kept of the past:
    // megabits a second in and out, of each card and of the machine whole.
    let mut past = Vec::new();
    for (id, taps) in &machines {
        let rates: Vec<(u8, Rate)> = taps.iter().filter_map(|(n, tap)| Some((*n, *s.rate.get(tap)?))).collect();
        if rates.is_empty() { continue; }
        past.push((key_of(id, None), rates.iter().map(|(_, r)| r.in_mbps).sum(), rates.iter().map(|(_, r)| r.out_mbps).sum()));
        if taps.len() > 1 {
            past.extend(rates.iter().map(|(n, r)| (key_of(id, Some(*n)), r.in_mbps, r.out_mbps)));
        }
    }
    drop(s);
    crate::usage_history::note_more(&past);
}

/// Looks every few seconds for as long as the API runs.
pub async fn run() {
    loop {
        let _ = tokio::task::spawn_blocking(look).await;
        tokio::time::sleep(EVERY).await;
    }
}

fn round(v: f64, places: f64) -> f64 {
    (v * places).round() / places
}

/// What is known of a card by its tap, as it is shown: what it carries
/// now and what it has carried since its tap was made on this node.
/// Nothing for a card that has not been read, which is one of a machine
/// that is not running here.
pub fn of(tap: &str) -> Value {
    let s = seen().lock().unwrap_or_else(|e| e.into_inner());
    let Some((c, _)) = s.counted.get(tap) else { return Value::Null };
    let rate = s.rate.get(tap);
    json!({
        "inMbps": rate.map(|r| round(r.in_mbps, 1000.0)),
        "outMbps": rate.map(|r| round(r.out_mbps, 1000.0)),
        "inPps": rate.map(|r| r.in_pps.round()),
        "outPps": rate.map(|r| r.out_pps.round()),
        "droppedInPerSec": rate.map(|r| round(r.dropped_in_ps, 10.0)),
        "droppedOutPerSec": rate.map(|r| round(r.dropped_out_ps, 10.0)),
        "bytesIn": c.bytes_in, "bytesOut": c.bytes_out,
        "packetsIn": c.packets_in, "packetsOut": c.packets_out,
        "droppedIn": c.dropped_in, "droppedOut": c.dropped_out,
        "errorsIn": c.errors_in, "errorsOut": c.errors_out,
    })
}

/// Put into a machine's state what its cards carry now, all together.
pub fn fill(vm: &mut VmState) {
    if vm.status != VmStatus::Active { return; }
    let s = seen().lock().unwrap_or_else(|e| e.into_inner());
    let rates: Vec<&Rate> = crate::nics::taps(vm).iter().filter_map(|(_, tap)| s.rate.get(tap)).collect();
    if rates.is_empty() { return; }
    vm.net_rx_mbps = round(rates.iter().map(|r| r.in_mbps).sum(), 1000.0);
    vm.net_tx_mbps = round(rates.iter().map(|r| r.out_mbps).sum(), 1000.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of its own for a test, gone with it.
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("caiman-traffic-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path { &self.0 }
    }
    impl Drop for Scratch {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn tap_with(dir: &Path, tap: &str, numbers: &[(&str, u64)]) {
        let at = dir.join(tap).join("statistics");
        std::fs::create_dir_all(&at).unwrap();
        for (what, n) in numbers {
            std::fs::write(at.join(what), format!("{n}\n")).unwrap();
        }
    }

    #[test]
    fn a_tap_is_read_from_the_machines_side() {
        let dir = Scratch::new();
        tap_with(dir.path(), "caim39590f52", &[
            ("rx_bytes", 1000), ("tx_bytes", 5000), ("rx_packets", 10), ("tx_packets", 50),
            ("rx_dropped", 1), ("tx_dropped", 7), ("rx_errors", 0), ("tx_errors", 2),
        ]);
        let c = read(dir.path(), "caim39590f52").unwrap();
        // What the tap sent is what the machine received.
        assert_eq!((c.bytes_in, c.bytes_out, c.packets_in, c.packets_out), (5000, 1000, 50, 10));
        assert_eq!((c.dropped_in, c.dropped_out, c.errors_in, c.errors_out), (7, 1, 2, 0));
        assert_eq!(read(dir.path(), "caimnothere"), None);
    }

    #[test]
    fn a_tap_without_its_drop_counters_is_still_read() {
        let dir = Scratch::new();
        tap_with(dir.path(), "caima", &[("rx_bytes", 1), ("tx_bytes", 2), ("rx_packets", 3), ("tx_packets", 4)]);
        assert_eq!(read(dir.path(), "caima").unwrap().dropped_in, 0);
        tap_with(dir.path(), "caimb", &[("rx_bytes", 1)]);
        assert_eq!(read(dir.path(), "caimb"), None);
    }

    #[test]
    fn the_rate_is_what_went_by_in_the_time_between() {
        let before = Counted { bytes_in: 1_000_000, bytes_out: 0, packets_in: 100, packets_out: 0, dropped_in: 5, ..Default::default() };
        let now = Counted { bytes_in: 6_000_000, bytes_out: 2_500_000, packets_in: 600, packets_out: 50, dropped_in: 15, ..Default::default() };
        let r = between(&before, &now, 5.0).unwrap();
        // 5 MB in 5 s is 8 megabits a second.
        assert_eq!((r.in_mbps, r.out_mbps), (8.0, 4.0));
        assert_eq!((r.in_pps, r.out_pps, r.dropped_in_ps, r.dropped_out_ps), (100.0, 10.0, 2.0, 0.0));
    }

    #[test]
    fn a_tap_made_anew_says_nothing_until_its_second_reading() {
        let before = Counted { bytes_in: 9_000_000, packets_in: 900, ..Default::default() };
        let anew = Counted { bytes_in: 100, packets_in: 1, ..Default::default() };
        assert_eq!(between(&before, &anew, 5.0), None);
        assert_eq!(between(&before, &before, 0.0), None);

        let mut s = Seen::default();
        let t0 = Instant::now();
        take_in(&mut s, vec![("caima".into(), before)], t0);
        assert!(s.rate.is_empty());
        take_in(&mut s, vec![("caima".into(), anew)], t0 + Duration::from_secs(5));
        assert!(s.rate.is_empty(), "counters that went back give no rate");
        let later = Counted { bytes_in: 625_100, packets_in: 501, ..Default::default() };
        take_in(&mut s, vec![("caima".into(), later)], t0 + Duration::from_secs(10));
        assert_eq!(s.rate["caima"].in_mbps, 1.0);
        // A tap that is no longer read is let go of.
        take_in(&mut s, vec![], t0 + Duration::from_secs(15));
        assert!(s.counted.is_empty() && s.rate.is_empty());
    }

    #[test]
    fn the_history_keys_are_told_from_a_machines_own() {
        assert_eq!(key_of("vm-39590f52", None), "vm-39590f52_net");
        assert_eq!(key_of("vm-39590f52", Some(3)), "vm-39590f52_nic3");
        assert!(is_key("vm-39590f52_net") && is_key("vm-39590f52_nic0"));
        assert!(!is_key("vm-39590f52") && !is_key("node") && !is_key("vm-39590f52_nicx"));
    }
}
