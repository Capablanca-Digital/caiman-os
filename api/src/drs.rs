//! Evening the nodes out.
//!
//! Where a machine goes when it is made, or when its node is lost or
//! emptied, is `placement.rs`. This is the rest of it: machines that are
//! already somewhere, on nodes that have ended up one full and another
//! empty. Any node can say, from the record, which moves would bring
//! them closer; an administrator looks at that advice and has it done,
//! one move at a time, each without stopping the machine.
//!
//! Two things are set, apart from each other. Who makes the moves:
//! nobody (off), an administrator who is shown them (recommend), or the
//! cluster itself (auto). And how hard it tries: a low level only mends
//! what is far out of balance and hardly touches the machines, a high
//! one keeps the nodes close and moves more often.
//!
//! In auto it is the member that leads the cluster that moves, one
//! machine at a time: only once the nodes have been apart for a while,
//! never more than so many times an hour, and never a machine whose
//! move failed in the last hour.
//!
//! The cluster's settings for all of placement live here too
//! (`cluster/drs`), with how full a node may be made.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::{Cluster, Command};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::events::{note, Level as Level_};
use crate::placement::{advise, fullness, spread, Limits};
use crate::registry;

const KEY: &str = "cluster/drs";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Nothing is advised.
    Off,
    /// Moves are advised, and done when an administrator says so.
    #[default]
    Recommend,
    /// Moves are made by the cluster itself.
    Auto,
}

/// How hard the nodes are kept even.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Low,
    #[default]
    Medium,
    High,
}

/// What a level comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effort {
    /// Moves are in order when the fullest and the emptiest node are
    /// further apart than this, in hundredths of a node.
    pub within_pct: u32,
    /// And each must bring them at least this much closer.
    pub worth_pct: u32,
    /// By itself: only once they have been that far apart for this long,
    pub lasting_secs: u64,
    /// and no more than this many moves in an hour.
    pub per_hour: usize,
}

impl Level {
    pub fn effort(self) -> Effort {
        match self {
            Level::Low => Effort { within_pct: 40, worth_pct: 10, lasting_secs: 900, per_hour: 2 },
            Level::Medium => Effort { within_pct: 20, worth_pct: 5, lasting_secs: 300, per_hour: 6 },
            Level::High => Effort { within_pct: 10, worth_pct: 3, lasting_secs: 60, per_hour: 20 },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Setting {
    pub mode: Mode,
    pub level: Level,
    #[serde(flatten)]
    pub limits: Limits,
}

impl Default for Setting {
    fn default() -> Self {
        Self { mode: Mode::default(), level: Level::default(), limits: Limits::default() }
    }
}

pub async fn setting(cluster: &Cluster) -> Setting {
    cluster.get(KEY).await.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

/// How full a node may be made, as this cluster has it.
pub async fn limits(cluster: &Cluster) -> Limits {
    setting(cluster).await.limits
}

/// A change to the setting: what is named changes, the rest stays.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Change {
    mode: Option<Mode>,
    level: Option<Level>,
    memory_pct: Option<u32>,
    vcpus_per_core: Option<u32>,
    disk_pct: Option<u32>,
}

/// The setting with `change` made, or why it cannot be.
pub fn changed(mut now: Setting, change: &Change) -> Result<Setting, String> {
    if let Some(mode) = change.mode {
        now.mode = mode;
    }
    if let Some(level) = change.level {
        now.level = level;
    }
    if let Some(memory) = change.memory_pct {
        if !(50..=400).contains(&memory) {
            return Err("memoryPct is between 50 and 400: 100 never promises more memory than a node has".into());
        }
        now.limits.memory_pct = memory;
    }
    if let Some(vcpus) = change.vcpus_per_core {
        if !(1..=32).contains(&vcpus) {
            return Err("vcpusPerCore is between 1 and 32".into());
        }
        now.limits.vcpus_per_core = vcpus;
    }
    if let Some(disk) = change.disk_pct {
        if !(50..=1000).contains(&disk) {
            return Err("diskPct is between 50 and 1000: 100 never promises more disk than a node or the store holds".into());
        }
        now.limits.disk_pct = disk;
    }
    Ok(now)
}

fn refuse(code: StatusCode, why: impl ToString) -> Response {
    (code, Json(json!({ "error": why.to_string() }))).into_response()
}

/// What is known and what is advised, for a person or a program.
async fn account(cluster: &Cluster, most: usize) -> Value {
    let set = setting(cluster).await;
    let effort = set.level.effort();
    let mut picture = registry::for_balancing(cluster).await;
    // A machine whose move failed is left alone for an hour: asked again
    // at once it would fail again, and nothing else would be tried.
    let not_now = failed_lately();
    picture.machines.retain(|m| !not_now.contains_key(&m.id));
    let nothing = Default::default();
    let mut nodes = Vec::new();
    for (id, name) in &picture.names {
        let load = picture.load.get(id).unwrap_or(&nothing);
        let mut node = json!({
            "id": id.to_string(), "name": name, "machines": load.machines, "vcpusGiven": load.vcpus, "memGivenMib": load.mem_mib,
            "takesMachines": picture.able.contains(id),
        });
        if let Some(has) = picture.capacity.get(id) {
            node["fullPct"] = json!(fullness(has, load, &set.limits) / 10);
            node["memForMachinesMib"] = json!(crate::placement::for_machines(has, &set.limits));
            if let Some(over) = crate::placement::over(Some(has), load, &set.limits) {
                node["memOverMib"] = json!(over);
            }
            node["cores"] = json!(has.cores);
            node["memMib"] = json!(has.mem_mib);
        }
        nodes.push(node);
    }
    let apart = spread(&picture.able, &picture.capacity, &picture.load, &set.limits).map(|(apart, _, _)| apart / 10);
    let advice: Vec<Value> = if set.mode == Mode::Off {
        Vec::new()
    } else {
        advise(&picture.machines, &picture.able, &picture.capacity, &picture.load, &set.limits, effort.within_pct * 10, effort.worth_pct * 10, most)
            .into_iter()
            .map(|a| {
                let name = |id: u64| picture.names.get(&id).cloned().unwrap_or_else(|| id.to_string());
                json!({
                    "id": a.id, "name": picture.machine_names.get(&a.id).cloned().unwrap_or_else(|| a.id.clone()),
                    "from": name(a.from), "to": name(a.to), "toAddr": picture.addrs.get(&a.to),
                    "apartBeforePct": a.before / 10, "apartAfterPct": a.after / 10,
                })
            })
            .collect()
    };
    let left_alone: Vec<Value> = not_now.iter().map(|(id, why)| json!({ "name": picture.machine_names.get(id).cloned().unwrap_or_else(|| id.clone()), "why": why })).collect();
    json!({
        "clustered": true, "mode": set.mode, "level": set.level,
        "withinPct": effort.within_pct, "worthPct": effort.worth_pct, "lastingSecs": effort.lasting_secs, "perHour": effort.per_hour,
        "memoryPct": set.limits.memory_pct, "vcpusPerCore": set.limits.vcpus_per_core, "diskPct": set.limits.disk_pct,
        "apartPct": apart, "nodes": nodes, "advice": advice, "leftAlone": left_alone,
        "movedThisHour": moves_lately(cluster).await.len(),
    })
}

/// `GET /api/drs`
pub async fn get() -> Response {
    match crate::cluster::current().await {
        Some(cluster) => Json(account(&cluster, 8).await).into_response(),
        None => Json(json!({ "clustered": false })).into_response(),
    }
}

/// `PUT /api/drs`
pub async fn put(Json(change): Json<Change>) -> Response {
    let Some(cluster) = crate::cluster::current().await else { return refuse(StatusCode::CONFLICT, "this node is in no cluster") };
    let before = setting(&cluster).await;
    let after = match changed(before, &change) {
        Ok(after) => after,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    if after != before {
        if let Err(e) = cluster.write(Command::Put { key: KEY.into(), value: json!(after) }).await {
            return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}"));
        }
        // Written is not yet read: whoever asks this node right after
        // must be told what was just set, not what was there before.
        for _ in 0..100 {
            if setting(&cluster).await == after {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        note(
            Level_::Info,
            None,
            format!(
                "An administrator changed how machines are placed: evening the nodes out is {}, at the {} level (moves when nodes are more than {} % apart); memory promised up to {} % of a node's, {} processors of machines for each of the node.",
                match after.mode {
                    Mode::Off => "off",
                    Mode::Recommend => "advised, and done when asked",
                    Mode::Auto => "done by the cluster itself",
                },
                match after.level {
                    Level::Low => "low",
                    Level::Medium => "medium",
                    Level::High => "high",
                },
                after.level.effort().within_pct,
                after.limits.memory_pct,
                after.limits.vcpus_per_core
            ),
        );
    }
    Json(json!(after)).into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Apply {
    /// Go on until the nodes are close enough, not just the first move.
    all: bool,
}

/// One at a time on a node: two would work from the same picture.
static APPLYING: AtomicBool = AtomicBool::new(false);

/// `POST /api/drs/apply`: do what is advised. Each move is worked out
/// afresh just before it is made, and the first that fails ends it.
pub async fn apply(body: Option<Json<Apply>>) -> Response {
    let all = body.is_some_and(|Json(apply)| apply.all);
    let Some(cluster) = crate::cluster::current().await else { return refuse(StatusCode::CONFLICT, "this node is in no cluster") };
    if setting(&cluster).await.mode == Mode::Off {
        return refuse(StatusCode::CONFLICT, "advice on evening the nodes out is off");
    }
    if APPLYING.swap(true, Ordering::AcqRel) {
        return refuse(StatusCode::CONFLICT, "moves are being made already; wait for them");
    }
    // To the end, whoever asked or not.
    let done = tokio::spawn(async move {
        let mut moved = Vec::new();
        let mut stopped = None;
        for _ in 0..if all { 16 } else { 1 } {
            match one_move(&cluster, "").await {
                Ok(Some(done)) => moved.push(done),
                Ok(None) => break,
                Err(why) => {
                    stopped = Some(why);
                    break;
                }
            }
            // The record has it a moment later; the next move is worked
            // out from the record.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        APPLYING.store(false, Ordering::Release);
        json!({ "moved": moved, "stopped": stopped })
    });
    match done.await {
        Ok(said) => Json(said).into_response(),
        Err(_) => {
            APPLYING.store(false, Ordering::Release);
            refuse(StatusCode::INTERNAL_SERVER_ERROR, "making the moves ended badly")
        }
    }
}

/// Make the first move advised, if there is one. `by` says who is having
/// it made, for the machine's history.
async fn one_move(cluster: &Cluster, by: &str) -> Result<Option<Value>, String> {
    let now = account(cluster, 1).await;
    let Some(next) = now["advice"].as_array().and_then(|a| a.first()).cloned() else { return Ok(None) };
    let (id, name, to) = (next["id"].as_str().unwrap_or_default(), next["name"].as_str().unwrap_or_default(), next["toAddr"].as_str().unwrap_or_default());
    note(
        Level_::Info,
        Some((id, name)),
        format!("To even the nodes out{by}, this machine goes from {} to {}: they are {} % apart, and would be {} %.", next["from"].as_str().unwrap_or("?"), next["to"].as_str().unwrap_or("?"), next["apartBeforePct"], next["apartAfterPct"]),
    );
    match registry::move_wherever_it_is(cluster, id, to).await {
        Ok(()) => {
            let mut moves = moves_lately(cluster).await;
            moves.push(chrono::Utc::now().timestamp_millis());
            let _ = cluster.write(Command::Put { key: MOVES_KEY.into(), value: json!(moves) }).await;
            Ok(Some(next))
        }
        Err(e) => {
            let why = format!("{e:#}");
            FAILED.lock().unwrap().insert(id.to_string(), (Instant::now(), why.clone()));
            Err(format!("{name} could not be moved: {why}"))
        }
    }
}

/// When machines were moved to even the nodes out, in the record: the
/// hour's count is the cluster's, whoever leads it and whoever is asked.
const MOVES_KEY: &str = "cluster/drs-moves";
/// Which machines would not move, with why. In this member's memory:
/// another that takes the lead finds out for itself.
static FAILED: Mutex<BTreeMap<String, (Instant, String)>> = Mutex::new(BTreeMap::new());
const AN_HOUR: Duration = Duration::from_secs(3600);

/// The moves of the last hour, as moments in milliseconds, oldest first.
async fn moves_lately(cluster: &Cluster) -> Vec<i64> {
    let all: Vec<i64> = cluster.get(MOVES_KEY).await.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    within_the_hour(all, chrono::Utc::now().timestamp_millis())
}

fn within_the_hour(mut moves: Vec<i64>, now_ms: i64) -> Vec<i64> {
    moves.retain(|at| now_ms - at < AN_HOUR.as_millis() as i64);
    moves.sort_unstable();
    moves
}

fn failed_lately() -> BTreeMap<String, String> {
    let mut failed = FAILED.lock().unwrap();
    failed.retain(|_, (at, _)| at.elapsed() < AN_HOUR);
    failed.iter().map(|(id, (_, why))| (id.clone(), why.clone())).collect()
}

/// Whether the cluster should move a machine now, by itself: the nodes
/// have been too far apart for long enough, the hour's moves are not
/// spent, and the last one is not just over.
pub fn due(effort: &Effort, apart_for: Option<Duration>, moves_this_hour: usize, since_last: Option<Duration>) -> bool {
    apart_for.is_some_and(|lasted| lasted >= Duration::from_secs(effort.lasting_secs))
        && moves_this_hour < effort.per_hour
        && since_last.is_none_or(|since| since >= BETWEEN_MOVES)
}

/// A breath between two moves made by the cluster itself.
const BETWEEN_MOVES: Duration = Duration::from_secs(30);

/// Every few seconds on every member: in auto, the one that leads the
/// cluster moves a machine when one is due.
pub async fn tick(cluster: &Cluster) {
    static APART_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
    let set = setting(cluster).await;
    if set.mode != Mode::Auto || cluster.status().leader != Some(cluster.id()) {
        *APART_SINCE.lock().unwrap() = None;
        return;
    }
    let advised = account(cluster, 1).await["advice"].as_array().is_some_and(|a| !a.is_empty());
    let apart_for = {
        let mut since = APART_SINCE.lock().unwrap();
        if !advised {
            *since = None;
        } else if since.is_none() {
            *since = Some(Instant::now());
        }
        since.map(|at| at.elapsed())
    };
    let moves = moves_lately(cluster).await;
    let since_last = moves.last().map(|at| Duration::from_millis((chrono::Utc::now().timestamp_millis() - at).max(0) as u64));
    if !due(&set.level.effort(), apart_for, moves.len(), since_last) || APPLYING.swap(true, Ordering::AcqRel) {
        return;
    }
    // In a task of its own: a move takes seconds, and this loop is the
    // one that looks after machines of nodes that are lost.
    let cluster = cluster.clone();
    tokio::spawn(async move {
        if let Err(why) = one_move(&cluster, " (by itself)").await {
            note(Level_::Warn, None, format!("Evening the nodes out by itself: {why}. That machine is left alone for an hour."));
        }
        APPLYING.store(false, Ordering::Release);
    });
}

/// What `account` works from.
pub struct Picture {
    pub machines: Vec<crate::placement::Movable>,
    pub machine_names: BTreeMap<String, String>,
    pub names: BTreeMap<u64, String>,
    pub addrs: BTreeMap<u64, String>,
    pub able: Vec<u64>,
    pub capacity: BTreeMap<u64, crate::placement::Capacity>,
    pub load: BTreeMap<u64, crate::placement::Load>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_touches_what_it_names_and_is_refused_out_of_bounds() {
        let now = Setting::default();
        assert_eq!((now.mode, now.level, now.limits.memory_pct, now.limits.vcpus_per_core), (Mode::Recommend, Level::Medium, 100, 4));
        let after = changed(now, &Change { mode: Some(Mode::Auto), level: Some(Level::High), vcpus_per_core: Some(8), ..Default::default() }).unwrap();
        assert_eq!((after.mode, after.level, after.limits.vcpus_per_core, after.limits.memory_pct), (Mode::Auto, Level::High, 8, 100));
        for bad in [Change { memory_pct: Some(10), ..Default::default() }, Change { vcpus_per_core: Some(0), ..Default::default() }] {
            assert!(changed(now, &bad).is_err(), "{bad:?}");
        }
        // The disk limit, which a setting kept before it existed reads as 100.
        assert_eq!(changed(now, &Change { disk_pct: Some(150), ..Default::default() }).unwrap().limits.disk_pct, 150);
        assert!(changed(now, &Change { disk_pct: Some(5), ..Default::default() }).is_err());
        assert_eq!(serde_json::from_value::<Setting>(json!({ "mode": "auto", "memoryPct": 120 })).unwrap().limits.disk_pct, 100);
        // As it is kept, and read back; one kept by a version that said less,
        // or something else, still reads.
        let kept = json!(after);
        assert_eq!((kept["mode"].as_str(), kept["level"].as_str(), kept["vcpusPerCore"].as_u64()), (Some("auto"), Some("high"), Some(8)));
        assert_eq!(serde_json::from_value::<Setting>(kept).unwrap(), after);
        assert_eq!(serde_json::from_value::<Setting>(json!({ "mode": "off", "withinPct": 30 })).unwrap().level, Level::Medium);
    }

    #[test]
    fn the_hours_moves_are_those_of_the_last_hour_in_order() {
        let now = 10 * 3_600_000;
        assert_eq!(within_the_hour(vec![now - 5, now - 3_600_001, now - 60_000, now - 3_599_999], now), vec![now - 3_599_999, now - 60_000, now - 5]);
        assert!(within_the_hour(Vec::new(), now).is_empty());
    }

    #[test]
    fn a_higher_level_acts_sooner_on_less_and_more_often() {
        let (low, medium, high) = (Level::Low.effort(), Level::Medium.effort(), Level::High.effort());
        assert!(low.within_pct > medium.within_pct && medium.within_pct > high.within_pct);
        assert!(low.worth_pct > medium.worth_pct && medium.worth_pct > high.worth_pct);
        assert!(low.lasting_secs > medium.lasting_secs && medium.lasting_secs > high.lasting_secs);
        assert!(low.per_hour < medium.per_hour && medium.per_hour < high.per_hour);
        // A move is never worth more than what sets it off.
        for effort in [low, medium, high] {
            assert!(effort.worth_pct < effort.within_pct);
        }
    }

    #[test]
    fn by_itself_it_moves_only_when_it_has_lasted_the_hour_is_not_spent_and_the_last_is_not_just_over() {
        let medium = Level::Medium.effort();
        let secs = Duration::from_secs;
        assert!(!due(&medium, None, 0, None));
        assert!(!due(&medium, Some(secs(299)), 0, None));
        assert!(due(&medium, Some(secs(300)), 0, None));
        assert!(due(&medium, Some(secs(900)), 5, Some(secs(31))));
        assert!(!due(&medium, Some(secs(900)), 6, Some(secs(600))));
        assert!(!due(&medium, Some(secs(900)), 1, Some(secs(10))));
        // The same minute and a half is enough at the high level, not at the low.
        assert!(due(&Level::High.effort(), Some(secs(90)), 0, None));
        assert!(!due(&Level::Low.effort(), Some(secs(90)), 0, None));
    }
}
