//! Restarting a node, switching it off, and taking a lost one out of the
//! cluster.
//!
//! A node is restarted or switched off only once it has been emptied
//! (`drain`): what could go to the other nodes has gone. What stayed is
//! shut down here in an orderly way, each guest asked as a finger on the
//! power button asks. The record goes on saying those machines should be
//! running, so the node starts them when it is back. Then the node gives
//! up the lead, says in the record that an administrator did this
//! (`node/<id>/off`), so that nobody takes it for fallen, and asks its
//! own system to restart or power off.
//!
//! When it is back it says so and forgets the mark. It is still out of
//! service, as an emptied node is, until someone puts it back.
//!
//! Switching a node *on* is not here: a node that is off runs nothing
//! that could be asked.
//!
//! Taking a member out is for one that is lost for good. It is refused
//! for a member that answers (it would go on believing it belongs), for
//! one that still has machines in the record, and when the members left
//! would not be a majority among themselves.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::{Path, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::{Cluster, Command};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::registry::{self, Refusal};
use crate::vm::state::VmState;

/// How long the guests are given to switch themselves off.
const GUESTS_HAVE: Duration = Duration::from_secs(120);

fn key(id: u64) -> String {
    format!("node/{id}/off")
}

/// What an administrator did to a node, and when.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Off {
    /// restart | shutdown
    pub how: String,
    pub since: String,
}

pub async fn of(cluster: &Cluster, id: u64) -> Option<Off> {
    cluster.get(&key(id)).await.and_then(|v| serde_json::from_value(v).ok())
}

/// Set from the moment this node is told to restart or power off.
static GOING: AtomicBool = AtomicBool::new(false);

/// Whether this node is on its way to a restart or a power off: a machine
/// that ends now was not stopped by its user, and is not started again.
pub fn going_off() -> bool {
    GOING.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How {
    Restart,
    Shutdown,
}

impl How {
    fn named(name: &str) -> Option<Self> {
        match name {
            "restart" => Some(How::Restart),
            "shutdown" => Some(How::Shutdown),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            How::Restart => "restart",
            How::Shutdown => "shutdown",
        }
    }
    fn doing(self) -> &'static str {
        match self {
            How::Restart => "restarting",
            How::Shutdown => "shutting down",
        }
    }
    fn done(self) -> &'static str {
        match self {
            How::Restart => "restarted",
            How::Shutdown => "switched off",
        }
    }
}

/// The command that asks this system to restart or power off. With
/// systemd it is asked of systemd; anywhere else (OpenRC, busybox) of
/// `reboot` and `poweroff`. `CAIMAN_POWER_COMMAND`, for a test, is run
/// in their place with `restart` or `shutdown` as its one argument.
fn command_for(how: How, systemd: bool, instead: Option<String>) -> (String, Vec<String>) {
    if let Some(program) = instead.filter(|p| !p.is_empty()) {
        return (program, vec![how.name().to_string()]);
    }
    match (how, systemd) {
        (How::Restart, true) => ("systemctl".into(), vec!["reboot".into()]),
        (How::Shutdown, true) => ("systemctl".into(), vec!["poweroff".into()]),
        (How::Restart, false) => ("reboot".into(), vec![]),
        (How::Shutdown, false) => ("poweroff".into(), vec![]),
    }
}

fn the_command(how: How) -> (String, Vec<String>) {
    command_for(how, std::path::Path::new("/run/systemd/system").exists(), std::env::var("CAIMAN_POWER_COMMAND").ok())
}

/// Whether the members other than `without` that answer are a majority of
/// `voters_then`, the number of members that will count. A member the
/// leader has not spoken for is not counted as answering.
fn majority_left(members: &[caiman_cluster::node::Member], me: u64, without: u64, voters_then: usize) -> bool {
    let answering = members.iter().filter(|m| m.voter && m.id != without && (m.id == me || m.responding == Some(true))).count();
    answering * 2 > voters_then
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Asked {
    /// Go ahead although the cluster is left without a majority.
    force: bool,
}

/// On the node itself: shut down what is left on it and restart or power
/// off. Answers at once with what it is going to do; the rest is told in
/// the events.
pub async fn off_here(how: How, force: bool) -> Result<Value> {
    let Some(cluster) = crate::cluster::current().await else { anyhow::bail!("this node is in no cluster") };
    let me = cluster.id();
    if !cluster.status().has_quorum {
        return Err(Refusal::NoMajority.into());
    }
    match crate::drain::of(&cluster, me).await {
        Some(drain) if drain.state == "drained" => {}
        Some(drain) if drain.state == "draining" => return Err(Refusal::NotNow("this node is still being emptied: wait for it to finish".into()).into()),
        Some(_) => return Err(Refusal::NotNow("the emptying of this node was stopped half way: empty it again first".into()).into()),
        None => return Err(Refusal::NotNow("this node is in service: empty it first, so that its machines go to the other nodes".into()).into()),
    }
    if std::env::var("CAIMAN_POWER_COMMAND").is_err() && unsafe { libc::geteuid() } != 0 {
        return Err(Refusal::NotNow("the API of this node does not run as root, so it cannot ask the system to restart or power off".into()).into());
    }
    let status = crate::cluster::as_the_leader_sees_it(&cluster).await;
    let voters = status.members.iter().filter(|m| m.voter).count();
    let alone_after = !majority_left(&status.members, me, me, voters);
    if alone_after && !force {
        return Err(Refusal::NotNow(
            "with this node off the members that answer are not a majority: machines go on running, but nothing can be changed and no machine of a lost node is brought back until it returns. Ask again with force to go ahead"
                .into(),
        )
        .into());
    }
    if GOING.swap(true, Ordering::AcqRel) {
        return Err(Refusal::NotNow("this node is being restarted or switched off already".into()).into());
    }
    let off = Off { how: how.name().into(), since: chrono::Utc::now().to_rfc3339() };
    if let Err(e) = cluster.write(Command::Put { key: key(me), value: json!(off) }).await {
        GOING.store(false, Ordering::Release);
        return Err(e.context("noting in the record that the node is going off"));
    }
    let running: Vec<VmState> = VmState::list_all().into_iter().filter(|vm| vm.is_alive()).collect();
    let names: Vec<String> = running.iter().map(|vm| vm.name.clone()).collect();
    let left = if names.is_empty() { "No machine is running on it.".to_string() } else { format!("Its machines are shut down first, to be started when it is back: {}.", names.join(", ")) };
    note(Level::Warn, None, format!("An administrator asked this node to {}. {left}", if how == How::Restart { "restart" } else { "power off" }));
    tokio::spawn(go(cluster, how, running));
    Ok(json!({ "state": how.doing(), "stopping": names, "withoutMajority": alone_after }))
}

/// Shut the machines down, give up the lead, ask the system.
async fn go(cluster: Cluster, how: How, running: Vec<VmState>) {
    let mut stopped = Vec::new();
    for vm in &running {
        match crate::vm::runner::ask_to_shut_down(vm).await {
            Ok(()) => note(Level::Info, Some((&vm.id, &vm.name)), format!("Asked to shut down: its node is {}. It is started again when the node is back.", how.doing())),
            Err(e) => warn!("power: {} could not be asked to shut down: {e:#}", vm.id),
        }
        stopped.push(vm.id.clone());
    }
    let until = Instant::now() + GUESTS_HAVE;
    let still_up = loop {
        let up: Vec<VmState> = running.iter().filter_map(|vm| VmState::load(&vm.id).ok()).filter(|vm| vm.is_alive()).collect();
        if up.is_empty() || Instant::now() >= until {
            break up;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    for mut vm in still_up {
        note(
            Level::Warn,
            Some((&vm.id, &vm.name)),
            format!("It did not switch itself off in {} s and was ended: its node is {}. It is started again when the node is back.", GUESTS_HAVE.as_secs(), how.doing()),
        );
        if let Err(e) = crate::vm::runner::kill_vm(&mut vm) {
            warn!("power: {} could not be ended: {e:#}", vm.id);
        }
    }
    // Better an election now than one with the node already gone.
    if cluster.status().leader == Some(cluster.id()) {
        if let Err(e) = cluster.lead_no_more().await {
            info!("power: leadership stays here until the node goes: {e:#}");
        }
    }
    // What was just noted has a moment to reach the other members.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (program, args) = the_command(how);
    info!("power: asking the system: {program} {}", args.join(" "));
    let asked = tokio::process::Command::new(&program).args(&args).output().await;
    let failed = match asked {
        Ok(out) if out.status.success() => None,
        Ok(out) => Some(format!("{program} said: {}", String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect::<String>())),
        Err(e) => Some(format!("{program} could not be run: {e}")),
    };
    let Some(why) = failed else {
        // The system is on its way down and will end this program. If it
        // has not after five minutes, say so rather than stay silent.
        tokio::time::sleep(Duration::from_secs(300)).await;
        note(Level::Error, None, format!("This node asked its system to {} five minutes ago and is still running. Its machines were left stopped; restart its API to bring them back.", how.name()));
        return;
    };
    // The system said no: the node goes on as it was, with its machines.
    warn!("power: the system refused: {why}");
    let _ = cluster.write(Command::Delete { key: key(cluster.id()) }).await;
    GOING.store(false, Ordering::Release);
    note(Level::Error, None, format!("This node could not be {}: {why}. Its machines are being started again.", how.done()));
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    for id in stopped {
        if VmState::load(&id).is_ok_and(|vm| !vm.is_alive()) {
            if let Err(e) = crate::vm::runner::restart_vm(&id, &hostname).await {
                warn!("power: {id} could not be started again: {e:#}");
            }
        }
    }
}

/// When this program starts with a majority: the node is back.
pub async fn back(cluster: &Cluster) {
    if GOING.load(Ordering::Acquire) {
        return;
    }
    if let Some(off) = of(cluster, cluster.id()).await {
        let _ = cluster.write(Command::Delete { key: key(cluster.id()) }).await;
        let was = if off.how == "restart" { "restarted" } else { "switched off" };
        note(Level::Info, None, format!("This node is back after being {was} by an administrator. It takes no machines until it is put back in service."));
    }
}

// -- What is asked of any node, about any node ------------------------------

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

async fn on_its_node(node: &str, how: How, asked: Asked) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return (StatusCode::CONFLICT, Json(json!({ "error": "this node is in no cluster" }))).into_response();
    };
    let (id, addr) = match registry::member_called(&cluster, node).await {
        Ok(found) => found,
        Err(e) => return refused(e),
    };
    if id != cluster.id() {
        return registry::relay(&addr, reqwest::Method::POST, &format!("/cluster/power/{}", how.name()), Some(json!({ "force": asked.force }))).await;
    }
    match off_here(how, asked.force).await {
        Ok(said) => Json(said).into_response(),
        Err(e) => refused(e),
    }
}

/// `POST /api/nodes/:node/restart`
pub async fn restart(Path(node): Path<String>, asked: Option<Json<Asked>>) -> Response {
    on_its_node(&node, How::Restart, asked.map(|Json(a)| a).unwrap_or_default()).await
}

/// `POST /api/nodes/:node/shutdown`
pub async fn shutdown(Path(node): Path<String>, asked: Option<Json<Asked>>) -> Response {
    on_its_node(&node, How::Shutdown, asked.map(|Json(a)| a).unwrap_or_default()).await
}

/// Between members: the same two, asked of the node they are about.
pub async fn for_peers(headers: HeaderMap, Path(how): Path<String>, asked: Option<Json<Asked>>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(how) = How::named(&how) else { return StatusCode::NOT_FOUND.into_response() };
    match off_here(how, asked.map(|Json(a)| a.force).unwrap_or(false)).await {
        Ok(said) => Json(said).into_response(),
        Err(e) => refused(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Removal {
    /// Also forget the machines whose disk was on the node.
    forget: bool,
}

/// What stands in the way of taking a member out, given what it has in
/// the record: `(name, on the shared store)` of each machine.
fn machines_in_the_way(mine: &[(String, bool)], forget: bool) -> Option<String> {
    let shared: Vec<&str> = mine.iter().filter(|(_, shared)| *shared).map(|(name, _)| name.as_str()).collect();
    let local: Vec<&str> = mine.iter().filter(|(_, shared)| !*shared).map(|(name, _)| name.as_str()).collect();
    if !shared.is_empty() {
        return Some(format!(
            "it still has machines on the shared store ({}): they can run on another node, so move them or delete them first",
            shared.join(", ")
        ));
    }
    if !local.is_empty() && !forget {
        return Some(format!(
            "it still has machines whose disk is on it ({}): with the node gone for good they are gone too. Ask again with forget to take them out of the record with it",
            local.join(", ")
        ));
    }
    None
}

async fn remove_it(cluster: &Cluster, node: &str, forget: bool) -> Result<Value> {
    let (id, _) = registry::member_called(cluster, node).await?;
    let name = registry::node_name(cluster, id).await;
    if id == cluster.id() {
        return Err(Refusal::Invalid("a node does not take itself out: ask another member, once this one is switched off".into()).into());
    }
    if !cluster.status().has_quorum {
        return Err(Refusal::NoMajority.into());
    }
    let status = crate::cluster::as_the_leader_sees_it(cluster).await;
    let Some(member) = status.members.iter().find(|m| m.id == id) else { anyhow::bail!("{name} is no longer a member") };
    match member.responding {
        Some(false) => {}
        Some(true) => {
            return Err(Refusal::NotNow(format!("{name} answers. A member that is running would go on believing it belongs: switch it off first, and take it out when it is to stay off for good")).into())
        }
        None => return Err(Refusal::NotNow(format!("the leader did not say whether {name} answers: ask again in a moment")).into()),
    }
    let voters_then = status.members.iter().filter(|m| m.voter && m.id != id).count();
    if !majority_left(&status.members, cluster.id(), id, voters_then) {
        return Err(Refusal::NotNow(format!("without {name} the members that answer would not be a majority of those left: bring another member back first")).into());
    }
    let mine: Vec<_> = registry::records(cluster).await.into_iter().filter(|r| r.owner == id).collect();
    let said: Vec<(String, bool)> = mine.iter().map(|r| (r.name.clone(), r.storage.as_deref() == Some("shared"))).collect();
    if let Some(why) = machines_in_the_way(&said, forget) {
        return Err(Refusal::NotNow(why).into());
    }
    let mut forgotten = Vec::new();
    for r in &mine {
        registry::forget(cluster, &r.id).await?;
        note(Level::Warn, Some((&r.id, &r.name)), format!("Taken out of the record with its node, {name}, which was taken out of the cluster. Its disk was on that node."));
        forgotten.push(r.name.clone());
    }
    cluster.remove_member(id).await?;
    // What the record said of the node itself.
    for (k, _) in cluster.list(&format!("node/{id}/")).await {
        let _ = cluster.write(Command::Delete { key: k }).await;
    }
    note(Level::Warn, None, format!("An administrator took {name} out of the cluster. To bring that machine back it has to join again as a new node."));
    Ok(json!({ "removed": name, "forgotten": forgotten }))
}

/// `DELETE /api/nodes/:node`: take a lost member out of the cluster.
pub async fn remove(Path(node): Path<String>, Query(how): Query<Removal>) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return (StatusCode::CONFLICT, Json(json!({ "error": "this node is in no cluster" }))).into_response();
    };
    match remove_it(&cluster, &node, how.forget).await {
        Ok(said) => Json(said).into_response(),
        Err(e) => refused(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caiman_cluster::node::Member;

    fn member(id: u64, responding: Option<bool>) -> Member {
        Member { id, addr: format!("http://10.0.0.{id}:8765"), voter: true, leader: false, responding }
    }

    #[test]
    fn the_system_is_asked_in_its_own_way() {
        assert_eq!(command_for(How::Restart, true, None), ("systemctl".to_string(), vec!["reboot".to_string()]));
        assert_eq!(command_for(How::Shutdown, true, None), ("systemctl".to_string(), vec!["poweroff".to_string()]));
        assert_eq!(command_for(How::Restart, false, None), ("reboot".to_string(), vec![]));
        assert_eq!(command_for(How::Shutdown, false, None), ("poweroff".to_string(), vec![]));
        // A test puts its own command in their place.
        assert_eq!(command_for(How::Shutdown, true, Some("/tmp/fake".into())), ("/tmp/fake".to_string(), vec!["shutdown".to_string()]));
        assert_eq!(command_for(How::Restart, true, Some(String::new())).0, "systemctl");
    }

    #[test]
    fn three_nodes_keep_a_majority_with_one_off_and_two_do_not() {
        let three = [member(1, Some(true)), member(2, Some(true)), member(3, Some(true))];
        assert!(majority_left(&three, 1, 1, 3));
        // One is already silent: switching another off leaves one of three.
        let one_silent = [member(1, Some(true)), member(2, Some(false)), member(3, Some(true))];
        assert!(!majority_left(&one_silent, 1, 1, 3));
        let two = [member(1, Some(true)), member(2, Some(true))];
        assert!(!majority_left(&two, 1, 1, 2));
    }

    #[test]
    fn a_lost_member_goes_only_if_those_left_are_a_majority_among_themselves() {
        // Three members, the third lost: the two left are both there.
        let third_lost = [member(1, Some(true)), member(2, Some(true)), member(3, Some(false))];
        assert!(majority_left(&third_lost, 1, 3, 2));
        // Two lost: taking one out leaves one answering of two.
        let two_lost = [member(1, Some(true)), member(2, Some(false)), member(3, Some(false))];
        assert!(!majority_left(&two_lost, 1, 3, 2));
        // What the leader has not said is not counted as answering, but
        // this node counts itself.
        let unknown = [member(1, None), member(2, None), member(3, Some(false))];
        assert!(!majority_left(&unknown, 1, 3, 2));
    }

    #[test]
    fn machines_of_the_member_stand_in_the_way_unless_they_died_with_it_and_are_forgotten() {
        assert_eq!(machines_in_the_way(&[], false), None);
        let local = [("db".to_string(), false)];
        assert!(machines_in_the_way(&local, false).unwrap().contains("forget"));
        assert_eq!(machines_in_the_way(&local, true), None);
        let shared = [("web".to_string(), true), ("db".to_string(), false)];
        assert!(machines_in_the_way(&shared, false).unwrap().contains("web"));
        assert!(machines_in_the_way(&shared, true).unwrap().contains("shared store"));
    }

    #[test]
    fn what_was_done_reads_back_as_written() {
        let off = Off { how: "shutdown".into(), since: "2026-12-13T20:00:00Z".into() };
        assert_eq!(serde_json::from_value::<Off>(json!(off)).unwrap(), off);
        assert_eq!(How::named("restart"), Some(How::Restart));
        assert_eq!(How::named("explode"), None);
    }
}
