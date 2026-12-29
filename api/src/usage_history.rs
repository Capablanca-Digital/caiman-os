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
    // Once an hour is plenty for something that takes thirty days to happen.
    if at.div_euclid(3600) != k.written_at.div_euclid(3600) {
        drop_the_expired(dir);
    }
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

/// More readings of the same kind, kept the same way under keys of their
/// own: what the cards of the machines carry (megabits a second in and
/// out), from `traffic`. They are written with the rest.
pub fn note_more(readings: &[(String, f64, f64)]) {
    let at = chrono::Utc::now().timestamp();
    let dir = dir();
    let mut k = kept().lock().unwrap_or_else(|e| e.into_inner());
    for (key, a, b) in readings {
        take_in(&mut k, &dir, key, at, *a, *b);
    }
}

/// What is in memory of the last `secs` for the node (`None`) or a
/// machine read here: one (processor %, memory MiB) per 20 s, oldest
/// first, nothing where there was no reading. The point being filled now
/// is left out, so every one counted is whole.
pub fn lately(machine: Option<&str>, secs: i64, now: i64) -> Vec<Option<(f64, f64)>> {
    let k = kept().lock().unwrap_or_else(|e| e.into_inner());
    let Some(series) = k.series.get(machine.unwrap_or(NODE)) else { return Vec::new() };
    let step = TIERS[0].0;
    let want = (secs / step).clamp(1, TIERS[0].1 as i64 - 1) as usize;
    let mut all = series.points(0, now);
    all.pop();
    all.split_off(all.len().saturating_sub(want)).into_iter().map(|(_, p)| p.map(|p| (p[0] as f64, p[2] as f64))).collect()
}

/// The machines read on this node within the last minute.
pub fn machines_read(now: i64) -> Vec<String> {
    let k = kept().lock().unwrap_or_else(|e| e.into_inner());
    k.series.iter().filter(|(key, s)| key.as_str() != NODE && !crate::traffic::is_key(key) && now - s.read_at < WRITE_EVERY).map(|(key, _)| key.clone()).collect()
}

/// A machine was deleted: what it used goes with it.
pub fn forget(id: &str) {
    if !plain(id) || id == NODE { return; }
    // And what its cards carried, kept under keys made from its id.
    let mut keys = vec![id.to_string(), crate::traffic::key_of(id, None)];
    keys.extend((0..crate::nics::MOST as u8).map(|n| crate::traffic::key_of(id, Some(n))));
    let mut k = kept().lock().unwrap_or_else(|e| e.into_inner());
    for key in keys {
        k.series.remove(&key);
        let _ = std::fs::remove_file(file_of(&dir(), &key));
    }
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

/// Files nothing has written for longer than the longest stretch hold no
/// reading that could still be shown: a machine that was deleted while
/// this node was off, or one that moved away for good.
fn drop_the_expired(dir: &Path) {
    let Ok(all) = std::fs::read_dir(dir) else { return };
    let limit = std::time::Duration::from_secs(31 * 86_400);
    for entry in all.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("use") { continue; }
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age > limit);
        if old { let _ = std::fs::remove_file(path); }
    }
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

fn with(mut answer: Value, more: Value) -> Value {
    if let (Some(a), Some(m)) = (answer.as_object_mut(), more.as_object()) {
        a.extend(m.clone());
    }
    answer
}

fn my_name() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "node".into())
}

/// What this node keeps of itself, up to `now`.
fn of_this_node(which: usize, now: i64) -> Value {
    let series = series_of(NODE).unwrap_or_default();
    let total = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| node_memory(&m)).map(|(total, _)| total);
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let name = my_name();
    with(answer(&series, which, now), json!({ "kind": "node", "name": name, "node": name, "memTotalMib": total, "cpus": cpus }))
}

/// What this node keeps of a machine, if it ever ran here.
fn of_a_machine_here(id: &str, which: usize, now: i64) -> Option<Value> {
    let series = if id == NODE { None } else { series_of(id) }?;
    let state = VmState::load(id).ok();
    Some(with(answer(&series, which, now), json!({
        "kind": "vm", "id": id, "node": my_name(),
        "name": state.as_ref().map(|s| s.name.clone()),
        "memTotalMib": state.as_ref().map(|s| s.mem_mib),
        "cpus": state.as_ref().map(|s| s.cpus),
    })))
}

/// What one member said when asked.
enum Said {
    This(Value),
    /// It answers, and keeps nothing under that name.
    Nothing,
    /// It did not answer.
    Silent,
}

struct Peer {
    id: String,
    name: String,
    at: String,
    me: bool,
}

async fn peers(cluster: &caiman_cluster::Cluster) -> Vec<Peer> {
    let mut all = Vec::new();
    for member in cluster.status().members {
        all.push(Peer {
            id: member.id.to_string(),
            name: crate::timing::name_of(cluster, member.id).await,
            at: cluster.reach(&member.addr),
            me: member.id == cluster.id(),
        });
    }
    all
}

/// Ask a member for what it keeps under `key` (`node`, or a machine's id).
async fn ask(cluster: &caiman_cluster::Cluster, peer: &Peer, key: &str, which: usize, now: i64) -> Said {
    if peer.me {
        let key = key.to_string();
        let found = tokio::task::spawn_blocking(move || {
            if key == NODE { Some(of_this_node(which, now)) } else { of_a_machine_here(&key, which, now) }
        }).await;
        return match found { Ok(Some(v)) => Said::This(v), _ => Said::Nothing };
    }
    let secret = std::fs::read_to_string(crate::cluster::secret_file()).unwrap_or_default();
    let answer = cluster.http()
        .get(format!("{}/cluster/usage/{key}?range={}&at={now}", peer.at, RANGES[which]))
        .header(caiman_cluster::node::SECRET_HEADER, secret.trim())
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await;
    match answer {
        Ok(r) if r.status().is_success() => r.json::<Value>().await.map(Said::This).unwrap_or(Said::Silent),
        Ok(r) if r.status() == StatusCode::NOT_FOUND => Said::Nothing,
        _ => Said::Silent,
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// One machine's pieces, each kept by a node it ran on, as one: where two
/// nodes have a reading for the same point (the machine moved in the
/// middle of it) the averages are averaged and the higher peak stands.
pub fn joined(parts: &[Value]) -> Vec<Value> {
    let Some(first) = parts.first().and_then(|p| p["points"].as_array()) else { return Vec::new() };
    first.iter().enumerate().map(|(i, point)| {
        let read: Vec<[f64; 4]> = parts.iter()
            .filter_map(|p| {
                let q = &p["points"][i];
                (q[0] == point[0]).then_some(())?;
                Some([number(&q[1])?, number(&q[2])?, number(&q[3])?, number(&q[4])?])
            })
            .collect();
        if read.is_empty() { return json!([point[0], null, null, null, null]); }
        let n = read.len() as f64;
        let mean = |k: usize| read.iter().map(|r| r[k]).sum::<f64>() / n;
        let peak = |k: usize| read.iter().map(|r| r[k]).fold(f64::MIN, f64::max);
        json!([point[0], (mean(0) * 10.0).round() / 10.0, peak(1), mean(2).round(), peak(3)])
    }).collect()
}

/// The nodes' own readings as the cluster's: processor as the share of all
/// the processors of the nodes that have a reading for the point, memory
/// as their sum, and how many nodes that was. The peaks are the nodes'
/// peaks added up, so they say the most it can have been, not that all
/// peaked at once.
pub fn summed(parts: &[Value]) -> Vec<Value> {
    let Some(first) = parts.first().and_then(|p| p["points"].as_array()) else { return Vec::new() };
    first.iter().enumerate().map(|(i, point)| {
        let read: Vec<(f64, [f64; 4])> = parts.iter()
            .filter_map(|p| {
                let q = &p["points"][i];
                (q[0] == point[0]).then_some(())?;
                Some((p["cpus"].as_f64().unwrap_or(1.0).max(1.0), [number(&q[1])?, number(&q[2])?, number(&q[3])?, number(&q[4])?]))
            })
            .collect();
        if read.is_empty() { return json!([point[0], null, null, null, null, 0]); }
        let cpus: f64 = read.iter().map(|r| r.0).sum();
        let share = |k: usize| ((read.iter().map(|r| r.1[k] * r.0).sum::<f64>() / cpus) * 10.0).round() / 10.0;
        let sum = |k: usize| read.iter().map(|r| r.1[k]).sum::<f64>();
        json!([point[0], share(0), share(1), sum(2), sum(3), read.len()])
    }).collect()
}

/// `GET /api/usage/nodes/:node?range=hour|day|week|month`: what a node
/// used. Each node keeps its own; whichever node is asked asks the one
/// meant, by its name, its number in the cluster, or `here` for itself.
pub async fn node(InPath(wanted): InPath<String>, Query(asked): Query<Asked>) -> Response {
    let which = match tier_asked(&asked) { Ok(w) => w, Err(r) => return r };
    let now = chrono::Utc::now().timestamp();
    let cluster = crate::cluster::current().await;
    let local = wanted == "here" || wanted == my_name();
    let Some(cluster) = cluster.filter(|c| !(local || wanted == c.id().to_string())) else {
        if !local && crate::cluster::current().await.is_none() {
            return not_here(format!("there is no node called \"{wanted}\": this one is {} and it is in no cluster", my_name()));
        }
        let id = crate::cluster::current().await.map(|c| c.id().to_string());
        return match tokio::task::spawn_blocking(move || of_this_node(which, now)).await {
            Ok(answer) => Json(with(answer, json!({ "id": id, "missing": [] }))).into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    };
    let all = peers(&cluster).await;
    let Some(peer) = all.iter().find(|p| p.name == wanted || p.id == wanted) else {
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        return not_here(format!("there is no node called \"{wanted}\"; the nodes are {}", names.join(", ")));
    };
    match ask(&cluster, peer, NODE, which, now).await {
        Said::This(answer) => Json(with(answer, json!({ "id": peer.id, "missing": [] }))).into_response(),
        _ => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({
            "error": format!("{} does not answer, and what it used is kept on its own disk: it can be read when it is back", peer.name),
            "missing": [peer.name],
        }))).into_response(),
    }
}

/// `GET /api/usage/vms/:id?range=…`: what a machine used, wherever it
/// ran: every node is asked for the piece it keeps and the pieces are
/// joined. `nodes` names those that had one, `missing` those that did not
/// answer, whose piece, if they have one, is not in the answer.
pub async fn vm(InPath(id): InPath<String>, Query(asked): Query<Asked>) -> Response {
    let which = match tier_asked(&asked) { Ok(w) => w, Err(r) => return r };
    match everywhere(&id, which).await {
        Ok(answer) => Json(answer).into_response(),
        Err(refused) => refused,
    }
}

#[derive(Deserialize)]
pub struct AskedOfNetwork {
    range: Option<String>,
    /// One card, by its place (0 is the first); without it, all together.
    card: Option<u8>,
}

/// The columns of what a machine's cards carried, in megabits a second.
const NETWORK_COLUMNS: [&str; 5] = ["at", "inMbps", "inMbpsMax", "outMbps", "outMbpsMax"];

/// What is kept under a network key, named for what it is: the same
/// points, with megabits a second where a machine has percent and MiB.
fn as_network(mut answer: Value, id: &str, card: Option<u8>, name: Option<String>) -> Value {
    if let Some(a) = answer.as_object_mut() {
        a.insert("columns".into(), json!(NETWORK_COLUMNS));
        a.insert("kind".into(), json!("vm-network"));
        a.insert("id".into(), json!(id));
        a.insert("name".into(), json!(name));
        a.insert("card".into(), json!(card));
        a.remove("memTotalMib");
        a.remove("cpus");
    }
    answer
}

/// `GET /api/usage/vms/:id/network?range=…&card=N`: what a machine's
/// cards carried, in megabits a second into the machine and out of it,
/// wherever it ran. All its cards together, or one with `card`. A machine
/// with one card keeps nothing apart for it: ask without `card`.
pub async fn vm_network(InPath(id): InPath<String>, Query(asked): Query<AskedOfNetwork>) -> Response {
    let which = match tier_asked(&Asked { range: asked.range }) { Ok(w) => w, Err(r) => return r };
    if asked.card.is_some_and(|n| n as usize >= crate::nics::MOST) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": format!("a machine has cards 0 to {}", crate::nics::MOST - 1) }))).into_response();
    }
    // Its name, when this node knows the machine.
    let name = VmState::load(&id).ok().map(|state| state.name);
    match everywhere(&crate::traffic::key_of(&id, asked.card), which).await {
        Ok(answer) => Json(as_network(answer, &id, asked.card, name)).into_response(),
        // The refusal names the key; say it in the machine's terms.
        Err(refused) if refused.status() == StatusCode::NOT_FOUND => not_here(match asked.card {
            Some(n) => format!("nothing is kept apart for card {n} of {id}: a card is kept on its own only while the machine has more than one. Ask without a card for all of them together"),
            None => format!("nothing is kept of what the cards of {id} carried: it has not run in the last thirty days, or only on nodes of an earlier version"),
        }),
        Err(refused) => refused,
    }
}

/// What every node keeps under `id`, joined.
async fn everywhere(id: &str, which: usize) -> Result<Value, Response> {
    let id = id.to_string();
    let now = chrono::Utc::now().timestamp();
    let Some(cluster) = crate::cluster::current().await else {
        let key = id.clone();
        return match tokio::task::spawn_blocking(move || of_a_machine_here(&key, which, now)).await {
            Ok(Some(answer)) => Ok(with(answer.clone(), json!({ "nodes": [answer["node"]], "missing": [] }))),
            Ok(None) => Err(not_here(format!("nothing is kept of what {id} used: it has not run in the last thirty days"))),
            Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        };
    };
    let all = peers(&cluster).await;
    let said = futures::future::join_all(all.iter().map(|p| ask(&cluster, p, &id, which, now))).await;
    let (mut parts, mut nodes, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for (peer, said) in all.iter().zip(said) {
        match said {
            Said::This(v) => { nodes.push(peer.name.clone()); parts.push(v); }
            Said::Nothing => {}
            Said::Silent => missing.push(peer.name.clone()),
        }
    }
    if parts.is_empty() {
        let also = if missing.is_empty() { String::new() } else { format!(" ({} did not answer)", missing.join(", ")) };
        let code = if missing.is_empty() { StatusCode::NOT_FOUND } else { StatusCode::SERVICE_UNAVAILABLE };
        return Err((code, Json(json!({ "error": format!("no node keeps anything of what {id} used in the last thirty days{also}"), "missing": missing }))).into_response());
    }
    // Its name and size come from whichever node knows it as it is now.
    let known = parts.iter().find(|p| !p["name"].is_null()).unwrap_or(&parts[0]).clone();
    let points = joined(&parts);
    Ok(with(known, json!({ "points": points, "node": null, "nodes": nodes, "missing": missing })))
}

/// `GET /api/usage/cluster?range=…`: the nodes' readings added up.
pub async fn cluster(Query(asked): Query<Asked>) -> Response {
    let which = match tier_asked(&asked) { Ok(w) => w, Err(r) => return r };
    let now = chrono::Utc::now().timestamp();
    let (parts, nodes, missing) = match crate::cluster::current().await {
        None => match tokio::task::spawn_blocking(move || of_this_node(which, now)).await {
            Ok(v) => (vec![v], vec![my_name()], Vec::new()),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Some(cluster) => {
            let all = peers(&cluster).await;
            let said = futures::future::join_all(all.iter().map(|p| ask(&cluster, p, NODE, which, now))).await;
            let (mut parts, mut nodes, mut missing) = (Vec::new(), Vec::new(), Vec::new());
            for (peer, said) in all.iter().zip(said) {
                match said {
                    Said::This(v) => { nodes.push(peer.name.clone()); parts.push(v); }
                    _ => missing.push(peer.name.clone()),
                }
            }
            (parts, nodes, missing)
        }
    };
    let Some(first) = parts.first() else {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "no node answered", "missing": missing }))).into_response();
    };
    let total = |key: &str| parts.iter().filter_map(|p| p[key].as_u64()).sum::<u64>();
    Json(json!({
        "kind": "cluster",
        "range": first["range"], "stepSecs": first["stepSecs"], "from": first["from"], "to": now,
        "columns": ["at", "cpuPct", "cpuPctMax", "memMib", "memMibMax", "nodes"],
        "points": summed(&parts),
        "memTotalMib": total("memTotalMib"), "cpus": total("cpus"),
        "nodes": nodes, "missing": missing,
    })).into_response()
}

#[derive(Deserialize)]
pub struct AskedByPeer {
    range: Option<String>,
    /// The asker's clock, so that every piece has the same points.
    at: Option<i64>,
}

/// `GET /cluster/usage/:key`: this node's own piece, for another member.
pub async fn for_peers(headers: axum::http::HeaderMap, InPath(key): InPath<String>, Query(asked): Query<AskedByPeer>) -> Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let which = match tier_asked(&Asked { range: asked.range }) { Ok(w) => w, Err(r) => return r };
    let mine = chrono::Utc::now().timestamp();
    // A clock far from this node's own would read the wrong points.
    let now = asked.at.filter(|at| (at - mine).abs() <= 300).unwrap_or(mine);
    let found = tokio::task::spawn_blocking(move || {
        if key == NODE { Some(of_this_node(which, now)) } else { of_a_machine_here(&key, which, now) }
    }).await;
    match found {
        Ok(Some(answer)) => Json(answer).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `DELETE /cluster/usage/:key`: a machine was deleted on another member;
/// the piece this node keeps of it goes too.
pub async fn forget_for_peers(headers: axum::http::HeaderMap, InPath(key): InPath<String>) -> Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    forget(&key);
    StatusCode::NO_CONTENT.into_response()
}

/// A machine was deleted: every node lets go of what it keeps of it. A
/// node that is off keeps its piece until it is thirty days old.
pub async fn forget_everywhere(id: &str) {
    forget(id);
    let Some(cluster) = crate::cluster::current().await else { return };
    let secret = std::fs::read_to_string(crate::cluster::secret_file()).unwrap_or_default();
    let all = peers(&cluster).await;
    futures::future::join_all(all.iter().filter(|p| !p.me).map(|p| {
        cluster.http()
            .delete(format!("{}/cluster/usage/{id}", p.at))
            .header(caiman_cluster::node::SECRET_HEADER, secret.trim())
            .timeout(std::time::Duration::from_secs(3))
            .send()
    })).await;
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

    fn part(cpus: u64, points: Value) -> Value {
        json!({ "cpus": cpus, "points": points })
    }

    #[test]
    fn a_moved_machine_reads_as_one() {
        let a = part(2, json!([[0, 10.0, 20.0, 500.0, 600.0], [20, 30.0, 50.0, 700.0, 800.0], [40, null, null, null, null], [60, null, null, null, null]]));
        let b = part(2, json!([[0, null, null, null, null], [20, 10.0, 90.0, 300.0, 400.0], [40, 5.0, 6.0, 100.0, 110.0], [60, null, null, null, null]]));
        assert_eq!(joined(&[a, b]), vec![
            json!([0, 10.0, 20.0, 500.0, 600.0]),
            json!([20, 20.0, 90.0, 500.0, 800.0]),
            json!([40, 5.0, 6.0, 100.0, 110.0]),
            json!([60, null, null, null, null]),
        ]);
    }

    #[test]
    fn the_cluster_is_its_nodes_added_up() {
        let a = part(4, json!([[0, 50.0, 100.0, 1000.0, 1200.0], [20, 10.0, 10.0, 1000.0, 1000.0], [40, null, null, null, null]]));
        let b = part(12, json!([[0, 10.0, 20.0, 3000.0, 3000.0], [20, null, null, null, null], [40, null, null, null, null]]));
        assert_eq!(summed(&[a, b]), vec![
            json!([0, 20.0, 40.0, 4000.0, 4200.0, 2]),
            json!([20, 10.0, 10.0, 1000.0, 1000.0, 1]),
            json!([40, null, null, null, null, 0]),
        ]);
    }

    #[test]
    fn memory_in_use_is_the_total_less_what_is_available() {
        let meminfo = "MemTotal:       16384000 kB\nMemFree:         1000000 kB\nMemAvailable:    8192000 kB\n";
        assert_eq!(node_memory(meminfo), Some((16000, 8000)));
        assert_eq!(node_memory("MemTotal: 1 kB\n"), None);
    }
}
