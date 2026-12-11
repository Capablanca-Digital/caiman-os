//! Evening the nodes out.
//!
//! Where a machine goes when it is made, or when its node is lost or
//! emptied, is `placement.rs`. This is the rest of it: machines that are
//! already somewhere, on nodes that have ended up one full and another
//! empty. Any node can say, from the record, which moves would bring
//! them closer; an administrator looks at that advice and has it done,
//! one move at a time, each without stopping the machine.
//!
//! Nothing here moves a machine by itself. That comes once the advice
//! has been seen to be good.
//!
//! The cluster's settings for all of placement live here too
//! (`cluster/drs`): whether advice is given, how far apart nodes may
//! be before it is, and how full a node may be made.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::{Cluster, Command};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::events::{note, Level};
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Setting {
    pub mode: Mode,
    /// How far apart the fullest and the emptiest node may be, in
    /// hundredths of a node, before moves are advised.
    pub within_pct: u32,
    #[serde(flatten)]
    pub limits: Limits,
}

impl Default for Setting {
    fn default() -> Self {
        Self { mode: Mode::default(), within_pct: 20, limits: Limits::default() }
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
    within_pct: Option<u32>,
    memory_pct: Option<u32>,
    vcpus_per_core: Option<u32>,
}

/// The setting with `change` made, or why it cannot be.
pub fn changed(mut now: Setting, change: &Change) -> Result<Setting, String> {
    if let Some(mode) = change.mode {
        now.mode = mode;
    }
    if let Some(within) = change.within_pct {
        if !(5..=90).contains(&within) {
            return Err("withinPct is how far apart nodes may be, between 5 and 90 hundredths".into());
        }
        now.within_pct = within;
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
    Ok(now)
}

fn refuse(code: StatusCode, why: impl ToString) -> Response {
    (code, Json(json!({ "error": why.to_string() }))).into_response()
}

/// What is known and what is advised, for a person or a program.
async fn account(cluster: &Cluster, most: usize) -> Value {
    let set = setting(cluster).await;
    let picture = registry::for_balancing(cluster).await;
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
            node["cores"] = json!(has.cores);
            node["memMib"] = json!(has.mem_mib);
        }
        nodes.push(node);
    }
    let apart = spread(&picture.able, &picture.capacity, &picture.load, &set.limits).map(|(apart, _, _)| apart / 10);
    let advice: Vec<Value> = if set.mode == Mode::Off {
        Vec::new()
    } else {
        advise(&picture.machines, &picture.able, &picture.capacity, &picture.load, &set.limits, set.within_pct * 10, most)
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
    json!({ "clustered": true, "mode": set.mode, "withinPct": set.within_pct, "memoryPct": set.limits.memory_pct, "vcpusPerCore": set.limits.vcpus_per_core, "apartPct": apart, "nodes": nodes, "advice": advice })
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
        note(
            Level::Info,
            None,
            format!(
                "An administrator changed how machines are placed: advice on evening the nodes out is {}, given when nodes are more than {} % apart; memory promised up to {} % of a node's, {} processors of machines for each of the node.",
                if after.mode == Mode::Off { "off" } else { "on" },
                after.within_pct,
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
            let now = account(&cluster, 1).await;
            let Some(next) = now["advice"].as_array().and_then(|a| a.first()).cloned() else { break };
            let (id, name, to) = (next["id"].as_str().unwrap_or_default(), next["name"].as_str().unwrap_or_default(), next["toAddr"].as_str().unwrap_or_default());
            note(
                Level::Info,
                Some((id, name)),
                format!("To even the nodes out, this machine goes from {} to {}: they are {} % apart, and would be {} %.", next["from"].as_str().unwrap_or("?"), next["to"].as_str().unwrap_or("?"), next["apartBeforePct"], next["apartAfterPct"]),
            );
            match registry::move_wherever_it_is(&cluster, id, to).await {
                Ok(()) => moved.push(next),
                Err(e) => {
                    stopped = Some(format!("{name} could not be moved: {e:#}"));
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
        assert_eq!((now.mode, now.within_pct, now.limits.memory_pct, now.limits.vcpus_per_core), (Mode::Recommend, 20, 100, 4));
        let after = changed(now, &Change { mode: Some(Mode::Off), vcpus_per_core: Some(8), ..Default::default() }).unwrap();
        assert_eq!((after.mode, after.within_pct, after.limits.vcpus_per_core, after.limits.memory_pct), (Mode::Off, 20, 8, 100));
        for bad in [Change { within_pct: Some(2), ..Default::default() }, Change { memory_pct: Some(10), ..Default::default() }, Change { vcpus_per_core: Some(0), ..Default::default() }] {
            assert!(changed(now, &bad).is_err(), "{bad:?}");
        }
        // As it is kept, and read back; one kept by a version that said less still reads.
        let kept = json!(after);
        assert_eq!(kept["vcpusPerCore"], json!(8));
        assert_eq!(serde_json::from_value::<Setting>(kept).unwrap(), after);
        assert_eq!(serde_json::from_value::<Setting>(json!({ "mode": "off" })).unwrap().within_pct, 20);
    }
}
