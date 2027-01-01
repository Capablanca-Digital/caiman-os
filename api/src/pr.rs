//! Who may write to the LUN of a store: SCSI persistent reservations.
//!
//! The record keeps two nodes of a cluster apart while both read it. A
//! node that is cut off does not, and goes on writing to a LUN it still
//! reaches. So the LUN itself is told who may write:
//!
//! - Every node registers a key of its own on the LUN, by each of its
//!   paths, and the LUN is reserved "write exclusive, registrants only":
//!   whoever has no key there reads and cannot write.
//! - Before a node starts a machine taken from another, it removes that
//!   node's key from the LUN ([`expel`]). From then on nothing the other
//!   node writes arrives, whatever it believes.
//! - The node that was put out finds either `lun/out/<store>/<node>` in
//!   the record or its key gone from the LUN. It kills what it runs from
//!   that store and registers again only once the record no longer has a
//!   machine being taken from it.
//!
//! The reservation is only set once every member that uses the store has
//! its key there: a node that does not know of keys yet (an older
//! version) is not cut off by the others.
//!
//! A node that cannot reach the LUN at all for a while kills what it runs
//! from the store too; what stays its own is started again by itself when
//! the LUN is back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::stores::Store;
use crate::vm::state::VmState;

const OUT: &str = "lun/out/";
/// "Write exclusive, registrants only".
const TYPE: &str = "--prout-type=5";

/// How the key of a member begins.
const PREFIX: u64 = 0xCA1;

/// The key of a member: told from anyone else's by how it begins.
pub fn key_of(id: u64) -> u64 {
    PREFIX << 52 | (id & 0x000F_FFFF_FFFF_FFFF)
}

fn hex(key: u64) -> String {
    format!("0x{key:x}")
}

// ---- what is asked of the LUN ------------------------------------------------------

/// The paths this node has to a LUN: the disks under its multipath device.
fn paths(wwid: &str) -> Vec<String> {
    let Ok(real) = std::fs::canonicalize(format!("/dev/mapper/{wwid}")) else { return Vec::new() };
    let Some(dm) = real.file_name().and_then(|n| n.to_str()) else { return Vec::new() };
    let mut found: Vec<String> = std::fs::read_dir(crate::san::sys().join("block").join(dm).join("slaves"))
        .map(|dir| dir.filter_map(|e| e.ok()).filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    found.sort();
    found
}

fn sg(args: &[&str]) -> Result<String, String> {
    crate::san::run_for("sg_persist", args, Duration::from_secs(10))
}

/// The keys in an answer to "read keys"; None if it is no such answer.
fn keys_in(answer: &str) -> Option<Vec<u64>> {
    if !answer.contains("PR generation") {
        return None;
    }
    Some(answer.lines().filter_map(|line| line.trim().strip_prefix("0x")).filter_map(|key| u64::from_str_radix(key, 16).ok()).collect())
}

/// Who holds the reservation in an answer to "read reservation": None if
/// it is no such answer, Some(None) if nobody does.
fn holder_in(answer: &str) -> Option<Option<u64>> {
    if !answer.contains("PR generation") {
        return None;
    }
    Some(answer.lines().filter_map(|line| line.trim().strip_prefix("Key=0x")).find_map(|key| u64::from_str_radix(key, 16).ok()))
}

/// Ask by the first path that answers. A LUN whose registrations changed
/// answers the next command of each path with a "unit attention" and
/// nothing else, once: asked again.
fn ask<T>(wwid: &str, what: &str, read: fn(&str) -> Option<T>) -> Result<T, String> {
    let paths = paths(wwid);
    if paths.is_empty() {
        return Err("this node has no path to the LUN".into());
    }
    let mut last = String::new();
    for path in &paths {
        for _ in 0..3 {
            match sg(&["--in", what, &format!("/dev/{path}")]) {
                Ok(answer) => match read(&answer) {
                    // Seen in the lab: a path that had just been cut
                    // answered as a LUN with nothing on it. An answer
                    // counts only from a path a block can be read by.
                    Some(_) if !reads(path) => {
                        last = format!("{path} answered and nothing can be read by it");
                        break;
                    }
                    Some(found) => return Ok(found),
                    None => last = format!("{path} answered what is not understood: {}", answer.trim()),
                },
                Err(why) => {
                    let again = why.to_lowercase().contains("unit attention");
                    last = format!("{path}: {why}");
                    if !again {
                        break;
                    }
                }
            }
        }
    }
    Err(last)
}

/// Whether one block can be read from the LUN by this path, now.
fn reads(path: &str) -> bool {
    crate::san::run_for("dd", &[&format!("if=/dev/{path}"), "of=/dev/null", "bs=4096", "count=1", "iflag=direct"], Duration::from_secs(5)).is_ok()
}

/// Every key registered on the LUN, one for each path of each node.
pub fn keys(wwid: &str) -> Result<Vec<u64>, String> {
    ask(wwid, "-k", keys_in)
}

fn holder(wwid: &str) -> Result<Option<u64>, String> {
    ask(wwid, "-r", holder_in)
}

/// Register `key` by every path of this node. What counts is what the LUN
/// says afterwards: a target that cannot keep its registrations across a
/// restart answers each one with an error and has it all the same.
fn register(wwid: &str, key: u64) -> Result<(), String> {
    let paths = paths(wwid);
    let mut said = String::new();
    for path in &paths {
        if let Err(why) = sg(&["--out", "--register-ignore", &format!("--param-sark={}", hex(key)), &format!("/dev/{path}")]) {
            said = why;
        }
    }
    let there = keys(wwid)?.iter().filter(|k| **k == key).count();
    if there == 0 {
        return Err(if said.is_empty() { "the LUN does not show the key after it was registered".into() } else { said });
    }
    Ok(())
}

fn reserve(wwid: &str, key: u64) -> Result<(), String> {
    let Some(path) = paths(wwid).into_iter().next() else { return Err("this node has no path to the LUN".into()) };
    let asked = sg(&["--out", "--reserve", &format!("--param-rk={}", hex(key)), TYPE, &format!("/dev/{path}")]);
    match holder(wwid)? {
        Some(_) => Ok(()),
        None => Err(asked.err().unwrap_or_else(|| "the LUN shows no reservation after it was asked for".into())),
    }
}

/// Remove every registration of `theirs`, by this node's `mine`.
fn preempt(wwid: &str, mine: u64, theirs: u64) -> Result<(), String> {
    if !keys(wwid)?.contains(&theirs) {
        return Ok(());
    }
    let mut said = String::new();
    for path in paths(wwid) {
        match sg(&["--out", "--preempt", TYPE, &format!("--param-rk={}", hex(mine)), &format!("--param-sark={}", hex(theirs)), &format!("/dev/{path}")]) {
            Ok(_) => break,
            Err(why) => said = why,
        }
    }
    // Gone only if the LUN says so in an answer that has this node's own
    // key in it: an answer without it is not one to go by.
    let after = keys(wwid)?;
    if after.contains(&theirs) {
        return Err(if said.is_empty() { "its key is still on the LUN".into() } else { said });
    }
    if !after.contains(&mine) {
        return Err("the LUN does not show this node's own key either: its answer is not to be gone by".into());
    }
    Ok(())
}

/// Leave the LUN as it was found: no key and no reservation. For a store
/// that is being removed.
pub fn clear(wwid: &str, me: u64) {
    let mine = key_of(me);
    if register(wwid, mine).is_err() {
        return;
    }
    for path in paths(wwid) {
        if sg(&["--out", "--clear", &format!("--param-rk={}", hex(mine)), &format!("/dev/{path}")]).is_ok() {
            break;
        }
    }
}

// ---- what this node knows ----------------------------------------------------------

/// Stores on whose LUN this node has had its key since it started.
static HAD: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Stores this node is kept out of, and why it thinks so.
static KEPT_OUT: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// Since when this node has, or has not, been able to ask each LUN.
static REACHED: Mutex<BTreeMap<String, (bool, Instant)>> = Mutex::new(BTreeMap::new());
/// Whom this node put out of which store, and when.
static PUT_OUT: Mutex<BTreeMap<(String, u64), Instant>> = Mutex::new(BTreeMap::new());

/// What this node last read of who may write to each store's LUN.
static SEEN: Mutex<BTreeMap<String, Value>> = Mutex::new(BTreeMap::new());

/// What this node knows of the reservation of the store's LUN, for a
/// person to read: whether its own key is there, whether the LUN is
/// reserved, whose keys it saw, and whether it is being kept out.
pub fn said(store: &str) -> Value {
    let mut said = SEEN.lock().unwrap().get(store).cloned().unwrap_or_else(|| json!({ "registered": false, "reserved": null }));
    said["keptOut"] = json!(kept_out(store));
    said
}

/// Whether this node is being kept from writing to the store.
pub fn kept_out(store: &str) -> bool {
    KEPT_OUT.lock().unwrap().contains_key(store)
}

/// For how long this node has been reaching the LUN of `store` with its
/// key on it, without a break.
pub fn settled_for(store: &str) -> Option<Duration> {
    if kept_out(store) {
        return None;
    }
    REACHED.lock().unwrap().get(store).and_then(|(reached, since)| reached.then(|| since.elapsed()))
}

/// Whether this node removed the key of `node` from the store's LUN, and
/// saw it gone.
pub fn put_out_by_me(store: &str, node: u64) -> bool {
    PUT_OUT.lock().unwrap().contains_key(&(store.to_string(), node))
}

fn reached(store: &str, now: bool) -> Duration {
    let mut reached = REACHED.lock().unwrap();
    match reached.get(store) {
        Some((was, since)) if *was == now => since.elapsed(),
        _ => {
            reached.insert(store.to_string(), (now, Instant::now()));
            Duration::ZERO
        }
    }
}

fn running_from(store: &str) -> Vec<VmState> {
    VmState::list_all().into_iter().filter(|vm| vm.is_alive() && crate::lvm::stores_of_state(vm).iter().any(|s| s == store)).collect()
}

/// Kill what this node runs from `store`. True if anything was running.
fn kill_all(store: &Store, why: &str) -> bool {
    let running = running_from(&store.id);
    for mut vm in running.clone() {
        if crate::guard::killed_here(&vm.id) {
            note(Level::Error, Some((&vm.id, &vm.name)), format!("Killed by its node: {why}"));
        }
        let _ = crate::vm::runner::kill_vm(&mut vm);
    }
    !running.is_empty()
}

/// Have this node's key on the LUN of `store`, or say why it may not be.
/// Called every few seconds for every store on a LUN, and before a
/// machine is started from one.
pub async fn tend(cluster: &Cluster, store: &Store) -> Result<(), String> {
    let tended = tend_it(cluster, store).await;
    if tended.is_err() {
        // What was read before says nothing of now.
        SEEN.lock().unwrap().remove(&store.id);
    }
    tended
}

async fn tend_it(cluster: &Cluster, store: &Store) -> Result<(), String> {
    let Some(wwid) = store.wwid.clone() else { return Ok(()) };
    let me = cluster.id();
    let mine = key_of(me);
    let out_key = format!("{OUT}{}/{me}", store.id);
    let put_out = cluster.get(&out_key).await;

    let looked = {
        let wwid = wwid.clone();
        tokio::task::spawn_blocking(move || keys(&wwid).map(|keys| (keys, paths(&wwid).len()))).await.unwrap_or_else(|e| Err(e.to_string()))
    };
    let (found, paths) = match looked {
        Ok(found) => found,
        Err(why) => {
            // The LUN cannot be asked. Machines wait on their writes for
            // about a minute before those fail; after as long as a node
            // is given on any other store, they are killed.
            let gone_for = reached(&store.id, false);
            if gone_for >= crate::timing::now().own_limit {
                let store = store.clone();
                let text = format!("the node could not reach the store {} ({}) for {} s. It is started again here when the store is back, unless another node takes it first.", store.name, store.source(), gone_for.as_secs());
                let _ = tokio::task::spawn_blocking(move || kill_all(&store, &text)).await;
            }
            return Err(format!("its LUN cannot be asked who may write ({why})"));
        }
    };
    let have = found.iter().filter(|k| **k == mine).count();
    let mut forgotten = false;

    if let Some(said) = put_out {
        // Another node removed this one's key to take a machine from it.
        // Everything this node runs from the store is cut off with it.
        let by = said["by"].as_u64();
        if KEPT_OUT.lock().unwrap().insert(store.id.clone(), "the record says so".into()).is_none() {
            let who = match by {
                Some(id) => crate::registry::node_name(cluster, id).await,
                None => "another node".to_string(),
            };
            note(Level::Error, None, format!("This node was put out of the store {} ({}) by {who}, which took a machine from it. Nothing this node writes there arrives; what it runs from that store is killed.", store.name, store.source()));
        }
        let killing = store.clone();
        let _ = tokio::task::spawn_blocking(move || kill_all(&killing, "it was put out of the store by a node that took a machine from it. It is started again here if nobody else takes it.")).await;
        reached(&store.id, false);
        // Back in once nothing is being taken from this node any more:
        // whoever took a machine has it running, or gave up.
        if crate::registry::being_taken_from(cluster, me, &store.id).await || !running_from(&store.id).is_empty() {
            return Err("this node was put out of it while a machine was taken from it, and is not back in yet".into());
        }
        // Nor while a volume of the store is still active here: what the
        // kernel may still hold for it to write must not arrive once this
        // node can write again. The round of `crate::lvm` deactivates
        // what no running machine has.
        let id = store.id.clone();
        let active = tokio::task::spawn_blocking(move || crate::lvm::active_here(&id)).await.unwrap_or_default();
        if !active.is_empty() {
            return Err(format!("this node was put out of it and still has {} active; it is not back in until it is deactivated", active.join(", ")));
        }
        if !cluster.write(Command::Swap { key: out_key, expect: Some(said), value: None }).await.is_ok_and(|r| r.applied) {
            return Err("this node was put out of it, and could not yet write to the record that it is back".into());
        }
        KEPT_OUT.lock().unwrap().remove(&store.id);
        note(Level::Info, None, format!("Nothing is being taken from this node any more: it registers on the store {} ({}) again.", store.name, store.source()));
    } else if have == 0 && HAD.lock().unwrap().contains(&store.id) {
        // The key was there and is not, and the record does not say this
        // node was put out. If the record answers a write, it is to be
        // believed: the LUN lost its registrations, and they are made
        // again. If it does not, this node is cut off and was put out by
        // those it cannot hear.
        let heard = cluster.write(Command::Put { key: format!("lun/asked/{me}"), value: json!(chrono::Utc::now()) }).await.is_ok();
        if !heard || cluster.get(&out_key).await.is_some() {
            if KEPT_OUT.lock().unwrap().insert(store.id.clone(), "its key is gone".into()).is_none() {
                warn!("pr: this node's key is gone from the LUN of {} and the cluster does not answer: taken as put out", store.id);
            }
            let killing = store.clone();
            let _ = tokio::task::spawn_blocking(move || kill_all(&killing, "its key was removed from the store while it could not hear the cluster.")).await;
            reached(&store.id, false);
            return Err("this node's key was removed from its LUN".into());
        }
        KEPT_OUT.lock().unwrap().remove(&store.id);
        forgotten = true;
    } else {
        KEPT_OUT.lock().unwrap().remove(&store.id);
    }

    if have < paths.max(1) {
        let wwid = wwid.clone();
        tokio::task::spawn_blocking(move || register(&wwid, mine)).await.unwrap_or_else(|e| Err(e.to_string())).map_err(|why| format!("this node could not register on its LUN: {why}"))?;
        if HAD.lock().unwrap().insert(store.id.clone()) {
            info!("pr: registered {} on the LUN of {} by {paths} path(s)", hex(mine), store.id);
        }
        if forgotten {
            note(Level::Warn, None, format!("The LUN of the store {} ({}) no longer had this node's key, and no node had removed it: registered again. A target that forgets its registrations when it restarts does this.", store.name, store.source()));
        }
    } else {
        HAD.lock().unwrap().insert(store.id.clone());
    }
    reached(&store.id, true);

    // Reserved only when every member that uses the store has its key
    // there, so that one that knows nothing of keys is not cut off.
    let users: Vec<u64> = cluster.status().members.iter().map(|m| m.id).filter(|id| *id == me || crate::lvm::usable_on(&store.id, *id) == Some(true)).collect();
    let all_in = users.iter().all(|id| *id == me || found.contains(&key_of(*id)));
    let looked = {
        let wwid = wwid.clone();
        tokio::task::spawn_blocking(move || match holder(&wwid)? {
            Some(held) => Ok((Some(held), false)),
            None if all_in => reserve(&wwid, mine).and_then(|()| holder(&wwid)).map(|held| (held, true)),
            None => Ok((None, false)),
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
    };
    let held = match looked {
        Ok((held, made)) => {
            if made {
                note(Level::Info, None, format!("Every node has its key on the LUN of the store {} ({}): it is reserved now, and only they can write to it.", store.name, store.source()));
            }
            Some(held)
        }
        Err(why) => {
            warn!("pr: the LUN of {} could not be reserved or asked who holds it: {why}", store.id);
            None
        }
    };
    // What a person is shown of it. The keys are those read before this
    // node registered, so its own counts from what it has just done.
    let nodes: BTreeSet<u64> = found.iter().copied().chain(std::iter::once(mine)).filter(|k| k >> 52 == PREFIX).map(|k| k & ((1 << 52) - 1)).collect();
    SEEN.lock().unwrap().insert(
        store.id.clone(),
        json!({
            "registered": true,
            "reserved": held.map(|h| h.is_some()),
            "holder": held.flatten().filter(|k| k >> 52 == PREFIX).map(|k| (k & ((1 << 52) - 1)).to_string()),
            "keysOf": nodes.iter().map(u64::to_string).collect::<Vec<_>>(),
            "foreignKeys": found.iter().filter(|k| *k >> 52 != PREFIX).count(),
        }),
    );
    Ok(())
}

/// Keep `lost` from writing to the store, for certain, before a machine
/// taken from it is started here. The record is told first, so that the
/// node knows why when it looks.
pub async fn expel(cluster: &Cluster, store: &Store, lost: u64) -> Result<(), String> {
    let Some(wwid) = store.wwid.clone() else { return Ok(()) };
    let me = cluster.id();
    if lost == me {
        return Err("a node does not put itself out".into());
    }
    tend(cluster, store).await?;
    let key = format!("{OUT}{}/{lost}", store.id);
    if cluster.get(&key).await.is_none() {
        cluster.write(Command::Put { key, value: json!({ "by": me, "at": chrono::Utc::now() }) }).await.map_err(|e| format!("the record could not be told: {e}"))?;
    }
    let (mine, theirs) = (key_of(me), key_of(lost));
    tokio::task::spawn_blocking(move || preempt(&wwid, mine, theirs)).await.unwrap_or_else(|e| Err(e.to_string()))?;
    if PUT_OUT.lock().unwrap().insert((store.id.clone(), lost), Instant::now()).is_none() {
        let who = crate::registry::node_name(cluster, lost).await;
        warn!("pr: the key of node {lost} is off the LUN of {}", store.id);
        note(Level::Warn, None, format!("{who} was put out of the store {} ({}): its key is off the LUN and nothing it writes there arrives.", store.name, store.source()));
    }
    Ok(())
}

/// Every few seconds, with the stores on a LUN there are.
pub async fn round(cluster: &Cluster, stores: &[Store]) {
    let ids: BTreeSet<&str> = stores.iter().map(|s| s.id.as_str()).collect();
    HAD.lock().unwrap().retain(|store| ids.contains(store.as_str()));
    KEPT_OUT.lock().unwrap().retain(|store, _| ids.contains(store.as_str()));
    REACHED.lock().unwrap().retain(|store, _| ids.contains(store.as_str()));
    SEEN.lock().unwrap().retain(|store, _| ids.contains(store.as_str()));
    for store in stores {
        if let Err(why) = tend(cluster, store).await {
            info!("pr: {}: {why}", store.id);
        }
    }
    // Whoever this node put out and is back in is no longer out.
    let still: BTreeSet<String> = cluster.list(OUT).await.into_iter().map(|(key, _)| key).collect();
    PUT_OUT.lock().unwrap().retain(|(store, node), _| still.contains(&format!("{OUT}{store}/{node}")));
}

// ---- what the leader keeps of the others -------------------------------------------

/// Since when each member has not been responding, and since when each
/// has said it cannot use a store, as this node has seen while leading.
static SILENT: Mutex<BTreeMap<u64, Instant>> = Mutex::new(BTreeMap::new());
static WITHOUT: Mutex<BTreeMap<(String, u64), Instant>> = Mutex::new(BTreeMap::new());

/// The leader's look at who is there, once a round. Anyone else forgets.
pub fn watch(cluster: &Cluster, lun_stores: &[String]) {
    let status = cluster.status();
    if status.leader != Some(cluster.id()) {
        SILENT.lock().unwrap().clear();
        WITHOUT.lock().unwrap().clear();
        return;
    }
    let now = Instant::now();
    let mut silent = SILENT.lock().unwrap();
    let mut without = WITHOUT.lock().unwrap();
    let members: BTreeSet<u64> = status.members.iter().map(|m| m.id).collect();
    silent.retain(|id, _| members.contains(id));
    without.retain(|(store, id), _| members.contains(id) && lun_stores.contains(store));
    for m in &status.members {
        if m.id == cluster.id() || m.responding == Some(true) {
            silent.remove(&m.id);
        } else {
            silent.entry(m.id).or_insert(now);
        }
        for store in lun_stores {
            if crate::lvm::usable_on(store, m.id) == Some(false) {
                without.entry((store.clone(), m.id)).or_insert(now);
            } else {
                without.remove(&(store.clone(), m.id));
            }
        }
    }
    // A store that no member can use is not one a node has lost while
    // the others have it: nobody could take anything, and when it comes
    // back each node is given as long to have it again as if it had lost
    // it then. Seen in the lab: the first node to have the store back
    // took a machine from one that had it back nine seconds later.
    for store in lun_stores {
        if !status.members.iter().any(|m| crate::lvm::usable_on(store, m.id) == Some(true)) {
            without.retain(|(s, _), _| s != store);
        }
    }
}

/// That `node` has not responded to this node, the leader, for as long as
/// a node is given anywhere; None when it has, or not for that long yet.
pub fn silent_for(node: u64) -> Option<String> {
    let limit = crate::timing::now().take_after;
    SILENT.lock().unwrap().get(&node).filter(|since| since.elapsed() >= limit).map(|since| format!("has not responded for {} s", since.elapsed().as_secs()))
}

/// Why the machines `node` runs from the store on a LUN are to be taken
/// from it, if they are: it has not responded, or has said it cannot use
/// the store, for as long as a node is given anywhere.
pub fn lost_to(store: &str, node: u64) -> Option<String> {
    let limit = crate::timing::now().take_after;
    if let Some(since) = SILENT.lock().unwrap().get(&node).filter(|since| since.elapsed() >= limit) {
        return Some(format!("has not responded for {} s", since.elapsed().as_secs()));
    }
    WITHOUT.lock().unwrap().get(&(store.to_string(), node)).filter(|since| since.elapsed() >= limit).map(|since| format!("has not been able to use the store for {} s", since.elapsed().as_secs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_lun_says_is_read() {
        let none = "  LIO-ORG   caiman-lun2       4.0\n  Peripheral device type: disk\n  PR generation=0x9, there are NO registered reservation keys\n";
        assert_eq!(keys_in(none), Some(vec![]));
        let six = "  LIO-ORG   caiman-lun2       4.0\n  Peripheral device type: disk\n  PR generation=0xf, 6 registered reservation keys follow:\n    0xca10a001\n    0xca10a001\n    0xca10a002\n    0xca10a002\n    0xca10a003\n    0xca10a003\n";
        assert_eq!(keys_in(six), Some(vec![0xca10a001, 0xca10a001, 0xca10a002, 0xca10a002, 0xca10a003, 0xca10a003]));
        assert_eq!(keys_in("PR in (Read keys): Unit attention\nsg_persist failed: Unit attention\n"), None);
        let held = "  LIO-ORG   caiman-lun2       4.0\n  Peripheral device type: disk\n  PR generation=0x13, Reservation follows:\n    Key=0xca10a003\n    scope: LU_SCOPE,  type: Write Exclusive, registrants only\n";
        assert_eq!(holder_in(held), Some(Some(0xca10a003)));
        assert_eq!(holder_in("  PR generation=0x9, there is NO reservation held\n"), Some(None));
        assert_eq!(holder_in("nothing"), None);
    }

    #[test]
    fn a_key_is_one_node_s() {
        assert_eq!(hex(key_of(1)), "0xca10000000000001");
        assert_ne!(key_of(0x000A_1234_5678_9ABD), key_of(0x000A_1234_5678_9ABF));
        assert_eq!(key_of(u64::MAX) >> 52, 0xCA1);
    }

    #[test]
    fn a_node_that_stays_silent_is_lost_to_the_leader_only_after_a_while() {
        assert_eq!(lost_to("st-none", 77), None);
        let long_ago = Instant::now().checked_sub(Duration::from_secs(3600)).expect("the clock has run for an hour");
        SILENT.lock().unwrap().insert(77, Instant::now());
        assert_eq!(lost_to("st-none", 77), None);
        SILENT.lock().unwrap().insert(77, long_ago);
        assert!(lost_to("st-none", 77).unwrap().starts_with("has not responded"));
        SILENT.lock().unwrap().remove(&77);
        WITHOUT.lock().unwrap().insert(("st-none".into(), 77), long_ago);
        assert!(lost_to("st-none", 77).unwrap().contains("use the store"));
        assert_eq!(lost_to("st-other", 77), None);
        WITHOUT.lock().unwrap().clear();
    }
}
