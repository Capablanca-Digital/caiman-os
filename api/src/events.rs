//! What happened, for a person to read afterwards.
//!
//! When a virtual machine changes node in the night, the answer to "why"
//! was spread over the logs of three nodes, one of which had died. This is
//! one account of it that every node gives the same.
//!
//! In a cluster the events are kept in the cluster's record, so a node
//! that dies does not take its part of the story with it. A node that has
//! no majority cannot write there: it holds what it has to say and writes
//! it when it can, with the time it happened. A node in no cluster keeps
//! its events in a file of its own.
//!
//! The last [`KEPT`] are kept.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::Query;
use axum::Json;
use caiman_cluster::types::Command;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const KEPT: usize = 500;
const PREFIX: &str = "event/";
const FILE: &str = "/var/lib/caiman/events.json";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Something that happened as it should.
    Info,
    /// Something went wrong and was dealt with.
    Warn,
    /// Something went wrong and a person is needed.
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub at: DateTime<Utc>,
    /// The node that says it.
    pub node: String,
    pub level: Level,
    /// The machine it is about, if it is about one.
    #[serde(default)]
    pub vm: Option<String>,
    #[serde(default)]
    pub vm_name: Option<String>,
    pub text: String,
    /// Who asked for what this tells of, when someone did. What the
    /// cluster does by itself has nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The tenant it was asked within, when it was within one: see
    /// `tenants.rs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

tokio::task_local! {
    static BY: String;
}

/// Who is asking, where this runs to answer someone.
pub fn asking() -> Option<String> {
    BY.try_with(|who| who.clone()).ok()
}

/// A member that passes a request on to another says under this who made it.
pub const ASKED_BY_HEADER: &str = "x-caiman-asked-by";

/// For what members ask of each other: what is noted while answering says
/// who asked the member that passed it on. Whether the request is a
/// member's at all is for each route to check, as before.
pub async fn asked_through_a_member(request: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let who = request.headers().get(ASKED_BY_HEADER).and_then(|v| v.to_str().ok()).filter(|w| !w.is_empty()).map(str::to_string);
    match who {
        Some(who) => asked_by(who, next.run(request)).await,
        None => next.run(request).await,
    }
}

/// Work a request starts and that must reach its end even if whoever
/// asked stops waiting: on a task of its own, where what it notes still
/// says who asked.
pub fn spawn_for_who_asked<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    match asking() {
        Some(who) => tokio::spawn(BY.scope(who, crate::tenants::spawn_within(work))),
        None => tokio::spawn(crate::tenants::spawn_within(work)),
    }
}

/// Answer a request so that what is noted meanwhile says `who` asked. It
/// holds for what the request does itself, not for work it leaves running
/// after it has answered.
pub async fn asked_by<F: std::future::Future>(who: String, answering: F) -> F::Output {
    BY.scope(who, answering).await
}

fn waiting() -> &'static Mutex<VecDeque<Event>> {
    static WAITING: std::sync::OnceLock<Mutex<VecDeque<Event>>> = std::sync::OnceLock::new();
    WAITING.get_or_init(Default::default)
}

fn this_node() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "node".into())
}

/// Note something that happened. Returns at once; the writing is done by
/// [`run`].
pub fn note(level: Level, vm: Option<(&str, &str)>, text: impl Into<String>) {
    let event = Event {
        at: Utc::now(),
        node: this_node(),
        level,
        vm: vm.map(|(id, _)| id.to_string()),
        vm_name: vm.map(|(_, name)| name.to_string()).filter(|n| !n.is_empty()),
        text: text.into(),
        by: asking(),
        tenant: crate::tenants::within(),
    };
    let mut waiting = waiting().lock().unwrap();
    waiting.push_back(event);
    // A node cut off for a long time does not hold events without end.
    while waiting.len() > KEPT {
        waiting.pop_front();
    }
}

/// The key an event is kept under: its time first, so that keys sort in the
/// order things happened, then something that tells two events of the same
/// instant apart.
fn key_of(event: &Event, writer: u64, count: u64) -> String {
    format!("{PREFIX}{:013}-{writer:x}-{count:06}", event.at.timestamp_millis().max(0))
}

/// Which of `keys` to drop so that the newest `keep` remain.
fn surplus(mut keys: Vec<String>, keep: usize) -> Vec<String> {
    keys.sort();
    let extra = keys.len().saturating_sub(keep);
    keys.truncate(extra);
    keys
}

fn read_file() -> Vec<Event> {
    std::fs::read_to_string(FILE).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn append_to_file(new: Vec<Event>) {
    let mut all = read_file();
    all.extend(new);
    let from = all.len().saturating_sub(KEPT);
    if let Ok(text) = serde_json::to_string(&all[from..]) {
        let tmp = format!("{FILE}.new");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(tmp, FILE);
        }
    }
}

/// Runs for the life of the API: writes down what is waiting.
pub async fn run() {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if waiting().lock().unwrap().is_empty() {
            continue;
        }
        match crate::cluster::current().await {
            None => {
                let batch: Vec<Event> = waiting().lock().unwrap().drain(..).collect();
                append_to_file(batch);
            }
            Some(cluster) => {
                if !cluster.status().has_quorum {
                    continue; // kept until there is a majority to write to
                }
                loop {
                    let Some(event) = waiting().lock().unwrap().front().cloned() else { break };
                    let key = key_of(&event, cluster.id(), COUNT.fetch_add(1, Ordering::SeqCst));
                    let Ok(value) = serde_json::to_value(&event) else {
                        waiting().lock().unwrap().pop_front();
                        continue;
                    };
                    if cluster.write(Command::Put { key, value }).await.is_err() {
                        break; // still first in line; tried again next round
                    }
                    waiting().lock().unwrap().pop_front();
                }
                // Only the leader tidies, so three nodes do not delete the
                // same old events at once.
                if cluster.status().leader == Some(cluster.id()) {
                    let keys: Vec<String> = cluster.list(PREFIX).await.into_iter().map(|(k, _)| k).collect();
                    // Some slack, so this is not done at every event.
                    if keys.len() > KEPT + 50 {
                        for key in surplus(keys, KEPT) {
                            let _ = cluster.write(Command::Delete { key }).await;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Deserialize)]
pub struct Asked {
    /// Only the events about this machine.
    vm: Option<String>,
    limit: Option<usize>,
}

/// Newest first; `vm` narrows to one machine.
fn chosen(mut events: Vec<Event>, vm: Option<&str>, limit: usize) -> Vec<Event> {
    if let Some(vm) = vm {
        events.retain(|e| e.vm.as_deref() == Some(vm));
    }
    events.sort_by(|a, b| b.at.cmp(&a.at));
    events.truncate(limit);
    events
}

/// `GET /api/events`: what happened, newest first.
pub async fn list(Query(asked): Query<Asked>) -> Json<Value> {
    let mut events: Vec<Event> = match crate::cluster::current().await {
        Some(cluster) => cluster.list(PREFIX).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect(),
        None => read_file(),
    };
    // What this node has not been able to write yet is part of the story.
    let pending: Vec<Event> = waiting().lock().unwrap().iter().cloned().collect();
    let unwritten = pending.len();
    events.extend(pending);
    // Within a tenant: what was asked within it, and what happened to
    // its machines. An account of the tenant is not told on which node.
    if let Some(tenant) = crate::tenants::within() {
        let machines: std::collections::HashSet<String> = match crate::cluster::current().await {
            Some(cluster) => crate::registry::records(&cluster).await.into_iter().filter(|r| r.tenant.as_deref() == Some(tenant.as_str())).map(|r| r.id).collect(),
            None => Default::default(),
        };
        events.retain(|e| e.tenant.as_deref() == Some(tenant.as_str()) || e.vm.as_ref().is_some_and(|vm| machines.contains(vm)));
        if crate::tenants::own() {
            for event in &mut events {
                event.node = String::new();
            }
        }
    }
    let limit = asked.limit.unwrap_or(200).clamp(1, KEPT);
    Json(json!({ "events": chosen(events, asked.vm.as_deref(), limit), "unwritten": unwritten }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64, vm: Option<&str>, text: &str) -> Event {
        Event {
            at: DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap(),
            node: "n".into(),
            level: Level::Info,
            vm: vm.map(str::to_string),
            vm_name: None,
            text: text.into(),
            by: None,
            tenant: None,
        }
    }

    #[test]
    fn keys_sort_in_the_order_things_happened() {
        let early = key_of(&at(5, None, "a"), 0xabc, 7);
        let late = key_of(&at(600, None, "b"), 0x1, 0);
        let same_instant = key_of(&at(5, None, "c"), 0xabc, 8);
        assert!(early < late);
        assert!(early < same_instant && same_instant < late);
        assert!(early.starts_with(PREFIX));
    }

    #[test]
    fn the_oldest_are_the_ones_dropped() {
        let keys: Vec<String> = (0..10).map(|i| key_of(&at(i, None, "x"), 1, 0)).rev().collect();
        let dropped = surplus(keys.clone(), 7);
        assert_eq!(dropped.len(), 3);
        assert!(dropped.contains(&key_of(&at(0, None, "x"), 1, 0)));
        assert!(!dropped.contains(&key_of(&at(9, None, "x"), 1, 0)));
        assert!(surplus(keys, 50).is_empty());
    }

    #[test]
    fn the_list_is_newest_first_and_can_be_about_one_machine() {
        let events = vec![at(1, Some("vm-a"), "one"), at(3, None, "three"), at(2, Some("vm-b"), "two"), at(4, Some("vm-a"), "four")];
        let all: Vec<_> = chosen(events.clone(), None, 10).into_iter().map(|e| e.text).collect();
        assert_eq!(all, ["four", "three", "two", "one"]);
        let of_a: Vec<_> = chosen(events.clone(), Some("vm-a"), 10).into_iter().map(|e| e.text).collect();
        assert_eq!(of_a, ["four", "one"]);
        assert_eq!(chosen(events, None, 2).len(), 2);
    }

    #[test]
    fn an_event_reads_back_as_it_was_written() {
        let event = at(9, Some("vm-a"), "it happened");
        let back: Event = serde_json::from_value(serde_json::to_value(&event).unwrap()).unwrap();
        assert_eq!(back, event);
        // One written before a field existed still reads.
        let old: Event = serde_json::from_value(json!({ "at": "2026-12-06T10:00:00Z", "node": "n", "level": "warn", "text": "t" })).unwrap();
        assert_eq!((old.vm, old.level), (None, Level::Warn));
    }
}
