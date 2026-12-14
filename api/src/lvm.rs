//! Stores on a LUN: a volume group that every node sees, a logical
//! volume for each disk.
//!
//! The LUN is one that every node reaches (see [`crate::san`]). Caimanos
//! makes a volume group on it, `caiman-<store id>`, whose identifier is
//! the store's mark in the record. A volume of the store is a logical
//! volume, of its whole size from the start, and a machine is given the
//! device `/dev/caiman-<store id>/<volume id>`.
//!
//! Nothing but the cluster's record keeps two nodes apart here, so:
//!
//! - The volume group is changed by one node at a time, whoever holds
//!   `lun/lock/<store>` in the record. There is no lock manager of LVM's.
//! - A logical volume is active on one node at most: where the machine it
//!   is attached to runs, from just before its monitor starts until soon
//!   after it ends. Who has it is in the record, `lun/active/<store>/<lv>`,
//!   and a node that finds another's name there does not activate it.
//!   Nothing is activated by itself when a node starts.
//!
//! What this does not do yet: a machine with such a volume is not moved
//! while it runs, and is not started elsewhere when its node is lost. Both
//! need the node that had it to be kept from the LUN for certain, which
//! is what SCSI reservations are for, and they come with them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::registry::Refusal;
use crate::vm::state::VmState;

const LOCK: &str = "lun/lock/";
const ACTIVE: &str = "lun/active/";
/// A lock older than this was left by a node that stopped half way.
const LOCK_LASTS: Duration = Duration::from_secs(120);

/// The volume group of a store.
pub fn vg_of(store: &str) -> String {
    format!("caiman-{store}")
}

/// The device of a volume of a store, where it is active.
pub fn path_of(store: &str, volume: &str) -> String {
    format!("/dev/{}/{volume}", vg_of(store))
}

/// The store and the logical volume a device path names, if it is one of
/// a store on a LUN. Looks at nothing.
pub fn of_path(path: &str) -> Option<(String, String)> {
    let mut parts = path.strip_prefix("/dev/caiman-st-")?.split('/');
    let (store, volume) = (parts.next()?, parts.next()?);
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    (parts.next().is_none() && plain(store) && plain(volume)).then(|| (format!("st-{store}"), volume.to_string()))
}

/// Every logical volume a machine has among its disks: (store, volume).
pub fn used_by_state(state: &VmState) -> Vec<(String, String)> {
    state.disks.iter().filter_map(|d| of_path(&d.path)).collect()
}

/// The stores on a LUN a machine keeps a volume on.
pub fn stores_of_state(state: &VmState) -> Vec<String> {
    let mut stores: Vec<String> = used_by_state(state).into_iter().map(|(store, _)| store).collect();
    stores.sort();
    stores.dedup();
    stores
}

/// Whether a machine, as the record describes it, has a volume on a LUN.
pub fn in_definition(definition: Option<&Value>) -> bool {
    definition
        .and_then(|d| d.get("disks"))
        .and_then(Value::as_array)
        .is_some_and(|disks| disks.iter().any(|d| d.get("path").and_then(Value::as_str).is_some_and(|p| of_path(p).is_some())))
}

// ---- what is asked of LVM ----------------------------------------------------------

fn tool(program: &str, args: &[&str], limit: u64) -> std::result::Result<String, String> {
    crate::san::run_for(program, args, Duration::from_secs(limit))
}

/// The identifier of a store's volume group, as this node reads it from
/// the LUN now.
pub fn vg_uuid(store: &str) -> std::result::Result<String, String> {
    let said = tool("vgs", &["--noheadings", "-o", "vg_uuid", &vg_of(store)], 20)?;
    let uuid = said.trim().to_string();
    if uuid.is_empty() { Err("its volume group has no identifier".into()) } else { Ok(uuid) }
}

/// The size of a store's volume group and what of it no volume has.
pub fn sizes(store: &str) -> Option<(u64, u64)> {
    let said = tool("vgs", &["--noheadings", "--units", "b", "--nosuffix", "-o", "vg_size,vg_free", &vg_of(store)], 20).ok()?;
    let mut numbers = said.split_whitespace().filter_map(|n| n.parse::<u64>().ok());
    Some((numbers.next()?, numbers.next()?))
}

/// What a device holds that a person would miss: the kind of thing found
/// at its start, or None when nothing is recognised there.
pub fn found_on(device: &str) -> std::result::Result<Option<String>, String> {
    let Some(blkid) = crate::san::installed("blkid") else { return Err("blkid is not installed on this node".into()) };
    let out = std::process::Command::new(blkid).args(["-p", "-o", "export", device]).output().map_err(|e| format!("blkid could not be run: {e}"))?;
    match out.status.code() {
        // "Nothing found" is how blkid says a device is empty.
        Some(2) => Ok(None),
        Some(0) => {
            let said = String::from_utf8_lossy(&out.stdout);
            let field = |name: &str| said.lines().find_map(|l| l.strip_prefix(name).map(str::to_string));
            Ok(Some(match (field("TYPE="), field("PTTYPE=")) {
                (Some(kind), _) if kind == "LVM2_member" => "a physical volume of LVM".to_string(),
                (Some(kind), _) => format!("a {kind} file system or signature"),
                (None, Some(table)) => format!("a {table} partition table"),
                _ => "something blkid recognises".to_string(),
            }))
        }
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("blkid could not read it").to_string()),
    }
}

/// Make the volume group of a new store on `device`. With `erase`, what
/// is recognised on the device is wiped first.
pub fn make(store: &str, device: &str, erase: bool) -> std::result::Result<String, String> {
    if erase {
        tool("wipefs", &["-a", device], 60)?;
    }
    tool("pvcreate", &["-y", device], 60)?;
    if let Err(why) = tool("vgcreate", &["--setautoactivation", "n", &vg_of(store), device], 60) {
        let _ = tool("pvremove", &["-y", device], 60);
        return Err(why);
    }
    vg_uuid(store)
}

/// Take a store's volume group, which has no volumes, off its LUN.
pub fn unmake(store: &str) -> std::result::Result<(), String> {
    let vg = vg_of(store);
    // Gone already: a removal that stopped half way is finished.
    let known = tool("vgs", &["--noheadings", "-o", "vg_name"], 20)?;
    if !known.split_whitespace().any(|name| name == vg) {
        return Ok(());
    }
    let devices: Vec<String> = tool("vgs", &["--noheadings", "-o", "pv_name", &vg], 20)?.split_whitespace().map(str::to_string).collect();
    tool("vgremove", &["-y", &vg], 60)?;
    for device in devices {
        tool("pvremove", &["-y", &device], 60)?;
    }
    Ok(())
}

/// Whether a store has the logical volume.
pub fn exists(store: &str, volume: &str) -> bool {
    tool("lvs", &["--noheadings", "-o", "lv_name", &format!("{}/{volume}", vg_of(store))], 20).is_ok()
}

/// Make a logical volume of `gib` GiB, and leave it inactive. Its first
/// blocks are zeroed and what looked like a file system there is wiped;
/// the rest is whatever the LUN held.
pub fn create(store: &str, volume: &str, gib: u64) -> std::result::Result<u64, String> {
    let vg = vg_of(store);
    tool("lvcreate", &["-y", "-Wy", "-Zy", "-L", &format!("{gib}g"), "-n", volume, &vg], 120)?;
    if let Err(why) = deactivate(store, volume) {
        let _ = tool("lvremove", &["-y", &format!("{vg}/{volume}")], 60);
        return Err(format!("it was made and could not be left inactive: {why}"));
    }
    Ok(gib << 30)
}

pub fn remove(store: &str, volume: &str) -> std::result::Result<(), String> {
    match tool("lvremove", &["-y", &format!("{}/{volume}", vg_of(store))], 60) {
        Err(why) if why.contains("Failed to find") || why.contains("not found") => Ok(()),
        other => other.map(|_| ()),
    }
}

pub fn activate(store: &str, volume: &str) -> std::result::Result<(), String> {
    tool("lvchange", &["-ay", &format!("{}/{volume}", vg_of(store))], 60).map(|_| ())
}

pub fn deactivate(store: &str, volume: &str) -> std::result::Result<(), String> {
    tool("lvchange", &["-an", &format!("{}/{volume}", vg_of(store))], 60).map(|_| ())
}

/// The logical volumes of a store that are active on this node.
fn active_here(store: &str) -> Vec<String> {
    let Ok(said) = tool("lvs", &["--noheadings", "-o", "lv_name,lv_active", &vg_of(store)], 20) else { return Vec::new() };
    said.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            words.next().filter(|state| state.starts_with("active")).map(|_| name.to_string())
        })
        .collect()
}

// ---- what the record keeps apart ---------------------------------------------------

/// Hold the right to change a store's volume group, or say who has it.
pub async fn lock(cluster: &Cluster, store: &str) -> Result<Value> {
    let key = format!("{LOCK}{store}");
    let mine = json!({ "node": cluster.id().to_string(), "at": chrono::Utc::now() });
    for _ in 0..40 {
        let held = cluster.get(&key).await;
        let stale = held.as_ref().is_some_and(|h| {
            h.get("at").and_then(Value::as_str).and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).is_none_or(|at| {
                chrono::Utc::now().signed_duration_since(at).to_std().is_ok_and(|age| age > LOCK_LASTS)
            })
        });
        if held.is_none() || stale {
            if cluster.write(Command::Swap { key: key.clone(), expect: held, value: Some(mine.clone()) }).await.map_err(anyhow::Error::from)?.applied {
                return Ok(mine);
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(Refusal::NotNow("another node is changing this store and has not finished in 20 s; try again".into()).into())
}

pub async fn unlock(cluster: &Cluster, store: &str, mine: Value) {
    if let Err(e) = cluster.write(Command::Swap { key: format!("{LOCK}{store}"), expect: Some(mine), value: None }).await {
        warn!("lvm: the lock on {store} could not be given back, and lasts two minutes: {e}");
    }
}

/// The member that has a logical volume active, as the record says.
pub async fn active_on(cluster: &Cluster, store: &str, volume: &str) -> Option<u64> {
    cluster.get(&format!("{ACTIVE}{store}/{volume}")).await.and_then(|v| v.as_str().and_then(|n| n.parse().ok()))
}

async fn claim(cluster: &Cluster, store: &str, volume: &str) -> Result<()> {
    let key = format!("{ACTIVE}{store}/{volume}");
    let me = json!(cluster.id().to_string());
    // The node that had it lets go a few seconds after its machine ends.
    let began = Instant::now();
    loop {
        match cluster.get(&key).await {
            Some(held) if held == me => return Ok(()),
            None => {
                if cluster.write(Command::Swap { key: key.clone(), expect: None, value: Some(me.clone()) }).await.map_err(anyhow::Error::from)?.applied {
                    return Ok(());
                }
            }
            Some(held) if began.elapsed() >= Duration::from_secs(25) => {
                let other = match held.as_str().and_then(|n| n.parse::<u64>().ok()) {
                    Some(id) => crate::registry::node_name(cluster, id).await,
                    None => "another node".to_string(),
                };
                return Err(Refusal::NotNow(format!("the volume {volume} is still active on {other}, and is not activated on two nodes")).into());
            }
            Some(_) => {}
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn release(cluster: &Cluster, store: &str, volume: &str) {
    let me = json!(cluster.id().to_string());
    let _ = cluster.write(Command::Swap { key: format!("{ACTIVE}{store}/{volume}"), expect: Some(me), value: None }).await;
}

/// What was activated here a moment ago for a machine that is starting:
/// it has no monitor yet, and is not to be taken for something left over.
static STARTING: Mutex<BTreeMap<(String, String), Instant>> = Mutex::new(BTreeMap::new());

/// Before a machine's monitor starts: activate here every volume it has
/// on a LUN, each one claimed in the record first.
pub async fn activate_for(state: &VmState) -> Result<()> {
    let wanted = used_by_state(state);
    if wanted.is_empty() {
        return Ok(());
    }
    let Some(cluster) = crate::cluster::current().await else { bail!("{} has a volume on a store of a cluster, and this node is in none", state.name) };
    for (store, volume) in wanted {
        let name = crate::stores::name_of(&cluster, &store).await;
        crate::stores::ready(&cluster, &store).await.map_err(|e| anyhow!("{} has the volume {volume} on the store {name}: {e:#}", state.name))?;
        claim(&cluster, &store, &volume).await?;
        STARTING.lock().unwrap().insert((store.clone(), volume.clone()), Instant::now());
        let done = {
            let (store, volume) = (store.clone(), volume.clone());
            tokio::task::spawn_blocking(move || activate(&store, &volume).and_then(|()| if std::path::Path::new(&path_of(&store, &volume)).exists() { Ok(()) } else { Err("its device did not appear".into()) })).await
        };
        if let Err(why) = done.unwrap_or_else(|e| Err(e.to_string())) {
            bail!("the volume {volume} of the store {name} could not be activated on this node: {why}");
        }
        info!("lvm: {store}/{volume} active here for {}", state.id);
    }
    Ok(())
}

/// Deactivate what is active here and no running machine of this node
/// has, and give back in the record what this node no longer has active.
async fn round(cluster: &Cluster) {
    let stores: Vec<String> = crate::stores::entered(cluster).await.into_iter().filter(|s| s.is_lun()).map(|s| s.id).collect();
    if stores.is_empty() {
        return;
    }
    STARTING.lock().unwrap().retain(|_, at| at.elapsed() < Duration::from_secs(90));
    let starting: BTreeSet<(String, String)> = STARTING.lock().unwrap().keys().cloned().collect();
    let looked = tokio::task::spawn_blocking(move || {
        let in_use: BTreeSet<(String, String)> = VmState::list_all().iter().filter(|vm| vm.is_alive()).flat_map(used_by_state).collect();
        let mut still = BTreeSet::new();
        let mut said = Vec::new();
        for store in &stores {
            for volume in active_here(store) {
                let one = (store.clone(), volume.clone());
                if in_use.contains(&one) || starting.contains(&one) {
                    still.insert(one);
                    continue;
                }
                match deactivate(store, &volume) {
                    Ok(()) => info!("lvm: {store}/{volume} deactivated here: no running machine of this node has it"),
                    Err(why) => {
                        said.push(format!("The volume {volume} of the store {store} is active on this node with no machine running on it, and could not be deactivated: {why}."));
                        still.insert(one);
                    }
                }
            }
        }
        (still, said, in_use)
    })
    .await;
    let Ok((still, said, in_use)) = looked else { return };
    // A machine that is up needs no more allowance: from here its volume
    // is deactivated as soon as it ends.
    STARTING.lock().unwrap().retain(|one, _| !in_use.contains(one));
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    for text in &said {
        if SAID.lock().unwrap().insert(text.clone()) {
            note(Level::Error, None, text.clone());
        }
    }
    SAID.lock().unwrap().retain(|text| said.contains(text));
    let me = json!(cluster.id().to_string());
    for (key, held) in cluster.list(ACTIVE).await {
        if held != me {
            continue;
        }
        let Some((store, volume)) = key.strip_prefix(ACTIVE).and_then(|rest| rest.split_once('/')) else { continue };
        if !still.contains(&(store.to_string(), volume.to_string())) {
            release(cluster, store, volume).await;
        }
    }
}

/// Runs for the life of the API.
pub async fn run() {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if let Some(cluster) = crate::cluster::current().await {
            round(&cluster).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_volume_on_a_lun_is_told_by_its_path() {
        assert_eq!(vg_of("st-1a2b3c4d"), "caiman-st-1a2b3c4d");
        assert_eq!(path_of("st-1a2b3c4d", "vol-00ff00ff"), "/dev/caiman-st-1a2b3c4d/vol-00ff00ff");
        assert_eq!(of_path("/dev/caiman-st-1a2b3c4d/vol-00ff00ff"), Some(("st-1a2b3c4d".to_string(), "vol-00ff00ff".to_string())));
        for other in ["/dev/vg/data", "/dev/caiman-st-1a2b3c4d", "/dev/caiman-st-1a2b3c4d/", "/dev/caiman-st-1a2b3c4d/a/b", "/var/lib/caiman/stores/st-1/volumes/vol-1.img", "/dev/caiman-st-/x"] {
            assert_eq!(of_path(other), None, "{other}");
        }
        let mut vm: VmState = serde_json::from_value(crate::vm::state::tests_support::minimal("a")).unwrap();
        assert!(used_by_state(&vm).is_empty() && !in_definition(serde_json::to_value(&vm).ok().as_ref()));
        for (id, path) in [("vol-1", "/dev/caiman-st-1a2b3c4d/vol-1"), ("vol-2", "/dev/caiman-st-1a2b3c4d/vol-2"), ("disk-1", "/dev/sdb")] {
            vm.disks.push(crate::vm::state::ExtraDisk { id: id.into(), path: path.into(), size_gib: None, device: true, cache: None, volume: None });
        }
        assert_eq!(used_by_state(&vm).len(), 2);
        assert_eq!(stores_of_state(&vm), ["st-1a2b3c4d"]);
        assert!(in_definition(serde_json::to_value(&vm).ok().as_ref()));
        // The guard of stores watches files, and is not told of these.
        assert!(crate::stores::used_by_state(&vm).is_empty());
    }
}
