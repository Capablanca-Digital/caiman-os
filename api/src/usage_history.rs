//! What this node and each of its machines used, kept for thirty days.
//!
//! `usage` knows only the last reading. This keeps the readings: for the
//! node and for each machine that runs here, how busy its processors were
//! and how much memory it held, as an average and a peak for each stretch
//! of time. Four stretches, each a ring of fixed size, so a file never
//! grows:
//!
//! | a point every | points | covers  |
//! |---------------|--------|---------|
//! | 20 seconds    | 180    | 1 hour  |
//! | 2 minutes     | 720    | 1 day   |
//! | 15 minutes    | 672    | 7 days  |
//! | 1 hour        | 720    | 30 days |
//!
//! 2,292 points of four numbers: 36,744 bytes a file with its heading.
//!
//! Each node keeps its own, on its own disk, under [`DIR`]; none of it is
//! in the cluster's record. It is written once a minute, and only the
//! points that changed. A stretch with no reading stays empty: nothing is
//! made up to fill it.

use std::collections::HashMap;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use axum::extract::{Path as InPath, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::vm::state::VmState;

/// Where the files are, unless `CAIMAN_HISTORY_DIR` says otherwise.
const DIR: &str = "/var/lib/caiman/history";
/// The node's own file; a machine's is named by its id.
const NODE: &str = "node";
/// How often what changed goes to disk, in seconds.
const WRITE_EVERY: i64 = 60;

/// (seconds a point covers, how many points are kept), finest first.
pub const TIERS: [(i64, usize); 4] = [(20, 180), (120, 720), (900, 672), (3600, 720)];
/// The names a range is asked by, in the order of [`TIERS`].
pub const RANGES: [&str; 4] = ["hour", "day", "week", "month"];

const MAGIC: &[u8; 8] = b"CAIUSE1\0";
/// For each tier: the number of its newest point (8 bytes), how many
/// readings went into it (4) and four spare.
const HEAD: usize = 8 + TIERS.len() * 16;
/// Processor average and peak, memory average and peak, as f32.
const POINT: usize = 16;
const EMPTY: [f32; 4] = [f32::NAN; 4];

fn size_of_file() -> usize {
    HEAD + TIERS.iter().map(|(_, n)| n * POINT).sum::<usize>()
}

/// Where a point is in the file.
fn offset(tier: usize, slot: usize) -> u64 {
    (HEAD + TIERS[..tier].iter().map(|(_, n)| n * POINT).sum::<usize>() + slot * POINT) as u64
}

#[derive(Clone)]
struct Tier {
    /// The number of the newest point: its time divided by what a point
    /// covers. Zero while there is none.
    last: i64,
    /// How many readings the newest point is the average of.
    count: u32,
    points: Vec<[f32; 4]>,
}

/// The readings of one node or one machine.
#[derive(Clone)]
pub struct Series {
    tiers: Vec<Tier>,
    /// (tier, slot) of every point changed since the file was written.
    changed: Vec<(usize, usize)>,
    /// When the last reading was added.
    read_at: i64,
}

impl Default for Series {
    fn default() -> Self {
        Self {
            tiers: TIERS.iter().map(|(_, n)| Tier { last: 0, count: 0, points: vec![EMPTY; *n] }).collect(),
            changed: Vec::new(),
            read_at: 0,
        }
    }
}

impl Series {
    /// Take in one reading made at `at` (seconds since 1970): `cpu` in
    /// percent, `mem` in MiB. A reading from before the newest point, which
    /// is a clock set back, is left out.
    pub fn add(&mut self, at: i64, cpu: f64, mem: f64) {
        let (cpu, mem) = (cpu as f32, mem as f32);
        self.read_at = at;
        for (which, tier) in self.tiers.iter_mut().enumerate() {
            let (step, kept) = (TIERS[which].0, TIERS[which].1 as i64);
            let now = at.div_euclid(step);
            if now < tier.last { continue; }
            let slot = now.rem_euclid(kept) as usize;
            if now == tier.last {
                let (p, n) = (&mut tier.points[slot], tier.count as f32);
                *p = [(p[0] * n + cpu) / (n + 1.0), p[1].max(cpu), (p[2] * n + mem) / (n + 1.0), p[3].max(mem)];
                tier.count += 1;
            } else {
                // The points between the last one and this one had no
                // reading: whatever an older turn of the ring left there goes.
                if tier.last != 0 {
                    for gone in (tier.last + 1).max(now - kept + 1)..now {
                        let s = gone.rem_euclid(kept) as usize;
                        if !tier.points[s][0].is_nan() {
                            tier.points[s] = EMPTY;
                            self.changed.push((which, s));
                        }
                    }
                }
                tier.points[slot] = [cpu, cpu, mem, mem];
                tier.count = 1;
                tier.last = now;
            }
            if !self.changed.contains(&(which, slot)) {
                self.changed.push((which, slot));
            }
        }
    }

    /// Every point of a tier up to `now`, oldest first, as (when it starts,
    /// the four numbers); a point with no reading comes as nothing.
    pub fn points(&self, which: usize, now: i64) -> Vec<(i64, Option<[f32; 4]>)> {
        let (step, kept) = (TIERS[which].0, TIERS[which].1 as i64);
        let tier = &self.tiers[which];
        let newest = now.div_euclid(step);
        (newest - kept + 1..=newest)
            .map(|n| {
                let p = tier.points[n.rem_euclid(kept) as usize];
                let there = tier.last != 0 && n <= tier.last && n > tier.last - kept && !p[0].is_nan();
                (n * step, there.then_some(p))
            })
            .collect()
    }

    fn heading(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        for tier in &self.tiers {
            out.extend(tier.last.to_le_bytes());
            out.extend(tier.count.to_le_bytes());
            out.extend([0u8; 4]);
        }
        out
    }

    /// The whole file.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.heading();
        for p in self.tiers.iter().flat_map(|t| &t.points) {
            for f in p { out.extend(f.to_le_bytes()); }
        }
        out
    }

    /// A file read back; nothing if it is not one of these.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != size_of_file() || &bytes[..8] != MAGIC { return None; }
        let mut at = HEAD;
        let tiers = TIERS.iter().enumerate().map(|(which, (_, n))| {
            let head = &bytes[8 + which * 16..];
            let points = (0..*n).map(|_| {
                let p: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[at + i * 4..at + i * 4 + 4].try_into().unwrap()));
                at += POINT;
                p
            }).collect();
            Tier {
                last: i64::from_le_bytes(head[..8].try_into().unwrap()),
                count: u32::from_le_bytes(head[8..12].try_into().unwrap()),
                points,
            }
        }).collect();
        Some(Self { tiers, changed: Vec::new(), read_at: 0 })
    }

    /// Put on disk what changed since the last time. The points go first
    /// and the heading last, so a write cut short leaves points the
    /// heading does not count yet, never a heading that counts too many.
    pub fn write(&mut self, file: &Path) -> std::io::Result<()> {
        let whole = std::fs::metadata(file).map(|m| m.len() as usize == size_of_file()).unwrap_or(false);
        if !whole {
            if let Some(dir) = file.parent() { std::fs::create_dir_all(dir)?; }
            let tmp = file.with_extension("tmp");
            std::fs::write(&tmp, self.to_bytes())?;
            std::fs::rename(&tmp, file)?;
        } else if !self.changed.is_empty() {
            let f = std::fs::OpenOptions::new().write(true).open(file)?;
            for (tier, slot) in &self.changed {
                let bytes: Vec<u8> = self.tiers[*tier].points[*slot].iter().flat_map(|v| v.to_le_bytes()).collect();
                f.write_all_at(&bytes, offset(*tier, *slot))?;
            }
            f.write_all_at(&self.heading(), 0)?;
        }
        self.changed.clear();
        Ok(())
    }
}

fn dir() -> PathBuf {
    std::env::var_os("CAIMAN_HISTORY_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DIR))
}

/// A name that can only be a file of this folder.
fn plain(key: &str) -> bool {
    !key.is_empty() && key.len() <= 80 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn file_of(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.use"))
}

#[derive(Default)]
struct Kept {
    /// The node and every machine read lately, by file name.
    series: HashMap<String, Series>,
    written_at: i64,
}

fn kept() -> &'static Mutex<Kept> {
    static KEPT: OnceLock<Mutex<Kept>> = OnceLock::new();
    KEPT.get_or_init(|| Mutex::new(Kept::default()))
}

fn take_in(k: &mut Kept, dir: &Path, key: &str, at: i64, cpu: f64, mem: f64) {
    if !plain(key) { return; }
    k.series
        .entry(key.to_string())
        .or_insert_with(|| std::fs::read(file_of(dir, key)).ok().and_then(|b| Series::from_bytes(&b)).unwrap_or_default())
        .add(at, cpu, mem);
}

/// Write what changed, and let go of the machines that are no longer read
/// here: their files stay.
fn write_all(k: &mut Kept, dir: &Path, at: i64) {
    for (key, series) in k.series.iter_mut() {
        if let Err(e) = series.write(&file_of(dir, key)) {
            tracing::warn!("usage history of {key} was not written: {e}");
        }
    }
    k.series.retain(|key, s| key == NODE || at - s.read_at < WRITE_EVERY);
    k.written_at = at;
}

/// The readings of one look: the node's (processor %, memory MiB) and each
/// running machine's (id, processor %, memory MiB). Called by `usage`
/// every few seconds, off the async threads.
pub fn note(node: Option<(f64, f64)>, machines: &[(String, f64, f64)]) {
    let at = chrono::Utc::now().timestamp();
    let dir = dir();
    let mut k = kept().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cpu, mem)) = node {
        take_in(&mut k, &dir, NODE, at, cpu, mem);
    }
    for (id, cpu, mem) in machines {
        take_in(&mut k, &dir, id, at, *cpu, *mem);
    }
    if at - k.written_at >= WRITE_EVERY || at < k.written_at {
        write_all(&mut k, &dir, at);
    }
}

/// A machine was deleted: what it used goes with it.
pub fn forget(id: &str) {
    if !plain(id) || id == NODE { return; }
    kept().lock().unwrap_or_else(|e| e.into_inner()).series.remove(id);
    let _ = std::fs::remove_file(file_of(&dir(), id));
}

/// (total, in use) memory of the node in MiB, from /proc/meminfo: in use
/// is the total less what the kernel says is available.
pub fn node_memory(meminfo: &str) -> Option<(u64, u64)> {
    let kb = |name: &str| -> Option<u64> {
        meminfo.lines().find(|l| l.starts_with(name))?.split_whitespace().nth(1)?.parse().ok()
    };
    let (total, free) = (kb("MemTotal:")?, kb("MemAvailable:")?);
    Some((total / 1024, total.saturating_sub(free) / 1024))
}

/// What is kept under a name: from memory if it is being read now, from
/// its file otherwise.
fn series_of(key: &str) -> Option<Series> {
    if !plain(key) { return None; }
    if let Some(s) = kept().lock().unwrap_or_else(|e| e.into_inner()).series.get(key) {
        return Some(s.clone());
    }
    Series::from_bytes(&std::fs::read(file_of(&dir(), key)).ok()?)
}

#[derive(Deserialize)]
pub struct Asked {
    range: Option<String>,
}

fn round(v: f32, places: f64) -> f64 {
    (v as f64 * places).round() / places
}

/// The answer both routes give: the points of the range asked for, oldest
/// first, each `[when, cpu, cpuMax, mem, memMax]` with when in seconds
/// since 1970, processor in percent and memory in MiB. A point with no
/// reading has nulls.
pub fn answer(series: &Series, which: usize, now: i64) -> Value {
    let points: Vec<Value> = series
        .points(which, now)
        .into_iter()
        .map(|(t, p)| match p {
            Some(p) => json!([t, round(p[0], 10.0), round(p[1], 10.0), round(p[2], 1.0), round(p[3], 1.0)]),
            None => json!([t, null, null, null, null]),
        })
        .collect();
    json!({
        "range": RANGES[which],
        "stepSecs": TIERS[which].0,
        "from": points.first().map(|p| p[0].clone()),
        "to": now,
        "columns": ["at", "cpuPct", "cpuPctMax", "memMib", "memMibMax"],
        "points": points,
    })
}

fn tier_asked(asked: &Asked) -> Result<usize, Response> {
    let range = asked.range.as_deref().unwrap_or("hour");
    RANGES.iter().position(|r| *r == range).ok_or_else(|| {
        (StatusCode::BAD_REQUEST, Json(json!({ "error": format!("range is one of {}; \"{range}\" is not", RANGES.join(", ")) }))).into_response()
    })
}

fn not_here(what: String) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": what }))).into_response()
}

fn with(mut answer: Value, more: Value) -> Response {
    if let (Some(a), Some(m)) = (answer.as_object_mut(), more.as_object()) {
        a.extend(m.clone());
    }
    Json(answer).into_response()
}

/// `GET /api/usage/nodes/:node?range=hour|day|week|month`: what this node
/// used. Each node keeps its own, so for now it is this node that has to
/// be asked: by its name, by its number in the cluster, or as `here`.
pub async fn node(InPath(wanted): InPath<String>, Query(asked): Query<Asked>) -> Response {
    let which = match tier_asked(&asked) { Ok(w) => w, Err(r) => return r };
    let name = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    let number = crate::cluster::current().await.map(|c| c.id().to_string());
    if wanted != "here" && wanted != name && Some(&wanted) != number.as_ref() {
        return not_here(format!("each node keeps what it used; this one is {name}, so ask {wanted} itself"));
    }
    let asked_at = chrono::Utc::now().timestamp();
    let answer = tokio::task::spawn_blocking(move || {
        let series = series_of(NODE).unwrap_or_default();
        let total = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| node_memory(&m)).map(|(total, _)| total);
        (answer(&series, which, asked_at), total)
    }).await;
    let Ok((answer, total)) = answer else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    with(answer, json!({ "kind": "node", "id": number, "name": name, "node": name, "memTotalMib": total, "cpus": cpus }))
}

/// `GET /api/usage/vms/:id?range=…`: what a machine used while it ran on
/// this node.
pub async fn vm(InPath(id): InPath<String>, Query(asked): Query<Asked>) -> Response {
    let which = match tier_asked(&asked) { Ok(w) => w, Err(r) => return r };
    let name = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    let asked_at = chrono::Utc::now().timestamp();
    let key = id.clone();
    let found = tokio::task::spawn_blocking(move || {
        let series = if key == NODE { None } else { series_of(&key) }?;
        Some((answer(&series, which, asked_at), VmState::load(&key).ok()))
    }).await;
    match found {
        Ok(Some((answer, state))) => with(answer, json!({
            "kind": "vm", "id": id, "node": name,
            "name": state.as_ref().map(|s| s.name.clone()),
            "memTotalMib": state.as_ref().map(|s| s.mem_mib),
            "cpus": state.as_ref().map(|s| s.cpus),
        })),
        Ok(None) => not_here(format!("{name} keeps nothing of what {id} used: it has not run here in the last thirty days")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;

    #[test]
    fn a_file_is_as_big_as_the_design_says() {
        assert_eq!(TIERS.iter().map(|t| t.1).sum::<usize>(), 2292);
        assert_eq!(size_of_file(), 36_744);
        assert_eq!(Series::default().to_bytes().len(), 36_744);
        for (which, (step, kept)) in TIERS.iter().enumerate() {
            assert_eq!(*step * *kept as i64, [3600, 86_400, 7 * 86_400, 30 * 86_400][which]);
        }
    }

    #[test]
    fn a_point_is_the_average_and_the_peak_of_its_readings() {
        let mut s = Series::default();
        let start = T0 - T0 % 3600;
        for (i, cpu) in [10.0, 20.0, 60.0, 30.0].into_iter().enumerate() {
            s.add(start + i as i64 * 5, cpu, 1000.0 + cpu);
        }
        let last = s.points(0, start + 19).pop().unwrap();
        assert_eq!(last.0, start);
        assert_eq!(last.1, Some([30.0, 60.0, 1030.0, 1060.0]));
        // The same four readings are also the hour's point so far.
        assert_eq!(s.points(3, start + 19).pop().unwrap().1, Some([30.0, 60.0, 1030.0, 1060.0]));
        // Everything before it has no reading.
        assert!(s.points(0, start + 19).iter().rev().skip(1).all(|p| p.1.is_none()));
        assert_eq!(s.points(0, start + 19).len(), 180);
    }

    #[test]
    fn a_stretch_with_no_reading_stays_empty() {
        let mut s = Series::default();
        let start = T0 - T0 % 3600;
        s.add(start, 50.0, 100.0);
        s.add(start + 100, 70.0, 100.0);
        let points = s.points(0, start + 100);
        let read: Vec<i64> = points.iter().filter(|p| p.1.is_some()).map(|p| p.0).collect();
        assert_eq!(read, vec![start, start + 100]);
    }

    #[test]
    fn an_old_turn_of_the_ring_is_not_shown_as_new() {
        let mut s = Series::default();
        let start = T0 - T0 % 3600;
        // An hour of readings, then silence for fifty minutes, then one.
        for i in 0..180 { s.add(start + i * 20, 10.0, 1.0); }
        s.add(start + 3600 + 3000, 90.0, 1.0);
        let now = start + 3600 + 3000;
        let points = s.points(0, now);
        let read: Vec<&(i64, Option<[f32; 4]>)> = points.iter().filter(|p| p.1.is_some()).collect();
        // Of the first hour only its last ten minutes are still in range.
        assert_eq!(read.len(), 30 - 1 + 1);
        assert_eq!(read.last().unwrap().1.unwrap()[0], 90.0);
        assert!(read.iter().rev().skip(1).all(|p| p.1.unwrap()[0] == 10.0 && p.0 < start + 3600));
        // And after a silence longer than the ring, nothing old at all.
        s.add(now + 2 * 3600, 5.0, 1.0);
        assert_eq!(s.points(0, now + 2 * 3600).iter().filter(|p| p.1.is_some()).count(), 1);
    }

    #[test]
    fn a_clock_set_back_does_not_overwrite() {
        let mut s = Series::default();
        s.add(T0, 40.0, 1.0);
        s.add(T0 - 7200, 99.0, 1.0);
        let all: Vec<[f32; 4]> = s.points(0, T0).into_iter().filter_map(|p| p.1).collect();
        assert_eq!(all, vec![[40.0, 40.0, 1.0, 1.0]]);
    }

    #[test]
    fn what_is_written_is_what_is_read_back() {
        let dir = std::env::temp_dir().join(format!("caiman-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = file_of(&dir, "vm-1");
        let mut s = Series::default();
        for i in 0..50 { s.add(T0 + i * 5, i as f64, 2048.0); }
        s.write(&file).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 36_744);
        assert!(s.changed.is_empty());
        // More readings: only the points that changed are written again.
        for i in 50..90 { s.add(T0 + i * 5, i as f64, 2048.0); }
        assert!(s.changed.len() < 20);
        s.write(&file).unwrap();
        let back = Series::from_bytes(&std::fs::read(&file).unwrap()).unwrap();
        for which in 0..TIERS.len() {
            assert_eq!(back.points(which, T0 + 450), s.points(which, T0 + 450));
        }
        // And it goes on from there: the point it was in the middle of
        // keeps the readings it already had.
        let (mut a, mut b) = (s.clone(), back);
        a.add(T0 + 451, 7.0, 1.0);
        b.add(T0 + 451, 7.0, 1.0);
        assert_eq!(a.points(3, T0 + 451), b.points(3, T0 + 451));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_something_else_is_not_read() {
        assert!(Series::from_bytes(b"not one of these").is_none());
        let mut bytes = Series::default().to_bytes();
        bytes[0] = b'X';
        assert!(Series::from_bytes(&bytes).is_none());
    }

    #[test]
    fn only_plain_names_become_files() {
        for bad in ["", "../etc/passwd", "a/b", "vm 1", "vm.1"] {
            assert!(!plain(bad), "{bad}");
        }
        assert!(plain("vm-bccbe635"));
    }

    #[test]
    fn the_answer_says_when_and_how_much() {
        let mut s = Series::default();
        let start = T0 - T0 % 3600;
        s.add(start, 12.34, 2047.6);
        let a = answer(&s, 0, start + 5);
        assert_eq!(a["range"], "hour");
        assert_eq!(a["stepSecs"], 20);
        assert_eq!(a["points"].as_array().unwrap().len(), 180);
        assert_eq!(a["points"][179], json!([start, 12.3, 12.3, 2048.0, 2048.0]));
        assert_eq!(a["points"][178], json!([start - 20, null, null, null, null]));
        assert_eq!(a["from"], start - 179 * 20);
    }

    #[test]
    fn memory_in_use_is_the_total_less_what_is_available() {
        let meminfo = "MemTotal:       16384000 kB\nMemFree:         1000000 kB\nMemAvailable:    8192000 kB\n";
        assert_eq!(node_memory(meminfo), Some((16000, 8000)));
        assert_eq!(node_memory("MemTotal: 1 kB\n"), None);
    }
}
