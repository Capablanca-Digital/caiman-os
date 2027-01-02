//! Emptying a node: its machines go to the others while they run, and
//! nothing new is put on it, so that it can be updated or switched off
//! with nothing stopped.
//!
//! A node being emptied says so in the record (`node/<id>/draining`),
//! and from then on is not chosen for any machine: not for a new one,
//! not for one of a node that is lost. It moves its own machines, one
//! after another, each to the node the others would be left best off
//! with. What cannot go stays, and is said: a machine whose disk is on
//! the node, one suspended to the node's disk, one that fits nowhere
//! else. The node stays out until it is put back.
//!
//! The emptying runs on the node that is emptied, to its end, whoever
//! asked or not. If that node's API is restarted in the middle the node
//! stays out and what is left stays on it: it is asked again, and does
//! not start moving machines by itself on coming back.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::{Cluster, Command};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::registry;
use crate::vm::state::VmState;

fn key(id: u64) -> String {
    format!("node/{id}/draining")
}

/// A machine that stays on the node, and why.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Stays {
    pub name: String,
    pub why: String,
}

/// How the emptying of a node stands.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Draining {
    /// draining | drained | stopped (asked to stop, or its API restarted)
    pub state: String,
    pub since: String,
    /// Machines the node had when it began.
    pub total: u32,
    pub moved: u32,
    /// The machine being moved right now.
    pub now: Option<String>,
    pub stays: Vec<Stays>,
}

pub async fn of(cluster: &Cluster, id: u64) -> Option<Draining> {
    cluster.get(&key(id)).await.and_then(|v| serde_json::from_value(v).ok())
}

/// Whether the node is being emptied or was: nothing is put on it.
pub async fn is_out(cluster: &Cluster, id: u64) -> bool {
    cluster.get(&key(id)).await.is_some()
}

async fn say(cluster: &Cluster, how: &Draining) {
    if let Err(e) = cluster.write(Command::Put { key: key(cluster.id()), value: json!(how) }).await {
        warn!("drain: the record could not be told how the emptying stands: {e:#}");
    }
}

/// One emptying at a time on a node, and a way to stop it.
static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

/// What a machine of this node is to the emptying.
#[derive(Debug, PartialEq)]
pub enum Fate {
    Goes,
    Stays(&'static str),
}

/// A machine can go if its disk is where another node reaches it and
/// nothing of it is on this node alone.
pub fn fate(storage: Option<&str>, suspended: bool) -> Fate {
    if storage != Some("shared") {
        Fate::Stays("its disk is on this node and not on the shared store")
    } else if suspended {
        Fate::Stays("it is suspended, and what it had in memory is on this node's disk")
    } else {
        Fate::Goes
    }
}

/// What to say of the replicated volumes a node leaves short while it is
/// away: nothing when there are none.
pub fn short_said(one_copy: usize, no_tie: usize) -> String {
    let mut parts = Vec::new();
    if one_copy > 0 {
        parts.push(format!("{one_copy} replicated volume(s) are left with one copy"));
    }
    if no_tie > 0 {
        parts.push(format!("{no_tie} with nobody to break a tie, so that losing one more of their nodes stops them"));
    }
    match parts.is_empty() {
        true => String::new(),
        false => format!(" While it is switched off or cut from the others, {}.", parts.join(" and ")),
    }
}

/// On the node to be emptied: mark it, and start moving.
pub async fn begin_here() -> Result<Value> {
    let Some(cluster) = crate::cluster::current().await else { anyhow::bail!("this node is in no cluster, so there is nowhere for its machines to go") };
    if RUNNING.swap(true, Ordering::AcqRel) {
        return Err(registry::Refusal::NotNow("this node is being emptied already".into()).into());
    }
    STOP.store(false, Ordering::Release);
    let me = cluster.id();
    let mine: Vec<_> = registry::records(&cluster).await.into_iter().filter(|r| r.owner == me).collect();
    let how = Draining { state: "draining".into(), since: chrono::Utc::now().to_rfc3339(), total: mine.len() as u32, ..Default::default() };
    if let Err(e) = cluster.write(Command::Put { key: key(me), value: json!(how) }).await {
        RUNNING.store(false, Ordering::Release);
        return Err(e.context("noting in the record that the node is being emptied"));
    }
    // Written is not yet read: this node's copy of the record has the
    // change a moment later, and whoever asks how it stands right after
    // being told it began must not hear that the node is in service.
    for _ in 0..100 {
        if is_out(&cluster, me).await {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let stay = mine.iter().filter(|r| fate(r.storage.as_deref(), crate::vm::runner::is_suspended(&r.id)) != Fate::Goes).count();
    // What its being away leaves short, of the replicated volumes it has
    // a part in. Nothing is moved for it: said, so that it is known.
    let (one_copy, no_tie) = crate::replicated::short_without(me);
    let short = short_said(one_copy, no_tie);
    note(Level::Info, None, format!("This node is being emptied: {} of its {} machines are to go to other nodes, and nothing new is put on it.{short}", mine.len() - stay, mine.len()));
    tokio::spawn(async move {
        empty(&cluster, how).await;
        RUNNING.store(false, Ordering::Release);
    });
    Ok(json!({ "state": "draining", "machines": mine.len(), "toMove": mine.len() - stay, "stay": stay, "volumesLeftWithOneCopy": one_copy, "volumesLeftWithoutTiebreaker": no_tie, "short": short.trim() }))
}

async fn empty(cluster: &Cluster, mut how: Draining) {
    let me = cluster.id();
    let mut mine: Vec<_> = registry::records(cluster).await.into_iter().filter(|r| r.owner == me).collect();
    // Those that are off first: they change hands at once.
    mine.sort_by_key(|r| (VmState::load(&r.id).is_ok_and(|s| s.is_alive()), r.name.clone()));
    for r in mine {
        if STOP.load(Ordering::Acquire) {
            how.state = "stopped".into();
            break;
        }
        let alive = VmState::load(&r.id).is_ok_and(|s| s.is_alive());
        let stays = match fate(r.storage.as_deref(), crate::vm::runner::is_suspended(&r.id)) {
            Fate::Stays(why) => Some(why.to_string()),
            // Moved as it is, it would arrive as one that was switched off.
            Fate::Goes if r.desired == registry::Desired::Running && !alive => Some("it should be running and is not: left for this node to start it".to_string()),
            Fate::Goes => {
                how.now = Some(r.name.clone());
                say(cluster, &how).await;
                match registry::place_elsewhere(cluster, &r).await {
                    Err(why) => Some(why),
                    Ok(addr) => match registry::move_away(&r.id, &addr, &registry::HowToMove::default()).await {
                        Ok(_) => None,
                        Err(e) => Some(format!("{e:#}")),
                    },
                }
            }
        };
        how.now = None;
        match stays {
            None => how.moved += 1,
            Some(why) => {
                info!("drain: {} ({}) stays: {why}", r.id, r.name);
                how.stays.push(Stays { name: r.name.clone(), why });
            }
        }
        say(cluster, &how).await;
    }
    if how.state != "stopped" {
        how.state = "drained".into();
    }
    say(cluster, &how).await;
    let left = if how.stays.is_empty() {
        "None is left on it.".to_string()
    } else {
        format!("{} stayed: {}.", how.stays.len(), how.stays.iter().map(|s| format!("{} ({})", s.name, s.why)).collect::<Vec<_>>().join("; "))
    };
    let (level, what) = if how.state == "stopped" { (Level::Warn, "The emptying of this node was stopped") } else { (Level::Info, "This node was emptied") };
    note(level, None, format!("{what}: {} of {} machines went to other nodes. {left} It takes no machines until it is put back in service.", how.moved, how.total));
    // A node about to be switched off should not be the one that leads:
    // better an election now than one with the node already gone.
    if how.state == "drained" {
        if let Err(e) = cluster.lead_no_more().await {
            info!("drain: leadership stays here for now: {e:#}");
        }
    }
}

/// When this program starts: an emptying that was going on is not any
/// more. The node stays out, and the record says where it was left.
pub async fn after_a_restart(cluster: &Cluster) {
    if RUNNING.load(Ordering::Acquire) {
        return;
    }
    if let Some(mut how) = of(cluster, cluster.id()).await.filter(|how| how.state == "draining") {
        how.state = "stopped".into();
        how.now = None;
        say(cluster, &how).await;
        note(Level::Warn, None, format!("This node's API was restarted while the node was being emptied: {} of {} machines had gone. It takes no machines; ask again to go on, or put it back in service.", how.moved, how.total));
    }
}

/// On the node being emptied: move nothing more. It stays out.
pub async fn stop_here() -> Value {
    STOP.store(true, Ordering::Release);
    json!({ "stopping": RUNNING.load(Ordering::Acquire) })
}

/// On the node: back in service. Machines are put on it again; none is
/// brought back.
pub async fn resume_here() -> Result<Value> {
    let Some(cluster) = crate::cluster::current().await else { anyhow::bail!("this node is in no cluster") };
    STOP.store(true, Ordering::Release);
    let was = is_out(&cluster, cluster.id()).await;
    cluster.write(Command::Delete { key: key(cluster.id()) }).await?;
    if was {
        note(Level::Info, None, "This node is back in service: machines can be put on it again.");
    }
    Ok(json!({ "state": "in service", "wasOut": was }))
}

// -- What is asked of any node, about any node ------------------------------

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

async fn on_its_node(node: &str, action: &str) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return (StatusCode::CONFLICT, Json(json!({ "error": "this node is in no cluster" }))).into_response();
    };
    let (id, addr) = match registry::member_called(&cluster, node).await {
        Ok(found) => found,
        Err(e) => return refused(e),
    };
    if id != cluster.id() {
        return registry::relay(&addr, reqwest::Method::POST, &format!("/cluster/drain/{action}"), None).await;
    }
    here(action).await
}

async fn here(action: &str) -> Response {
    let done = match action {
        "begin" => begin_here().await,
        "stop" => Ok(stop_here().await),
        "resume" => resume_here().await,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    match done {
        Ok(said) => Json(said).into_response(),
        Err(e) => refused(e),
    }
}

/// `POST /api/nodes/:node/drain`
pub async fn drain(Path(node): Path<String>) -> Response {
    on_its_node(&node, "begin").await
}

/// `POST /api/nodes/:node/drain/stop`
pub async fn stop(Path(node): Path<String>) -> Response {
    on_its_node(&node, "stop").await
}

/// `POST /api/nodes/:node/resume`
pub async fn resume(Path(node): Path<String>) -> Response {
    on_its_node(&node, "resume").await
}

/// `GET /api/nodes/:node/drain`: how it stands, from the record, so any
/// node can say.
pub async fn status(Path(node): Path<String>) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return (StatusCode::CONFLICT, Json(json!({ "error": "this node is in no cluster" }))).into_response();
    };
    match registry::member_called(&cluster, &node).await {
        Ok((id, _)) => Json(of(&cluster, id).await.map(|how| json!(how)).unwrap_or_else(|| json!({ "state": "in service" }))).into_response(),
        Err(e) => refused(e),
    }
}

/// Between members: the same three, asked of the node they are about.
pub async fn for_peers(headers: HeaderMap, Path(action): Path<String>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    here(&action).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_node_leaves_short_is_said_only_when_there_is_something() {
        assert_eq!(short_said(0, 0), "");
        assert!(short_said(2, 0).contains("2 replicated volume(s) are left with one copy."));
        assert!(short_said(0, 3).contains("3 with nobody to break a tie"));
        assert!(short_said(1, 1).contains(" and "));
    }

    #[test]
    fn what_is_on_the_node_alone_stays_and_the_rest_goes() {
        assert_eq!(fate(Some("shared"), false), Fate::Goes);
        assert!(matches!(fate(None, false), Fate::Stays(why) if why.contains("disk is on this node")));
        assert!(matches!(fate(Some("local"), false), Fate::Stays(_)));
        assert!(matches!(fate(Some("shared"), true), Fate::Stays(why) if why.contains("suspended")));
    }

    #[test]
    fn how_it_stands_is_read_back_as_it_was_written() {
        let how = Draining { state: "draining".into(), total: 4, moved: 1, now: Some("web-1".into()), stays: vec![Stays { name: "db".into(), why: "local".into() }], ..Default::default() };
        let said = json!(how);
        assert_eq!(said["now"], json!("web-1"));
        assert_eq!(serde_json::from_value::<Draining>(said).unwrap(), how);
        // One written by a version that said less still reads.
        assert_eq!(serde_json::from_value::<Draining>(json!({ "state": "drained" })).unwrap().state, "drained");
    }
}
