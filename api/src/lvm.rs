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
//! A machine made on such a store starts from a logical volume named
//! after it, and keeps its cloud-init seed in a small one beside it,
//! `<machine id>-seed`: a store on a LUN has no directories.
//!
//! While a running machine is carried to another node its volumes are
//! active on both: the node it goes to holds `lun/arriving/<store>/<lv>`
//! until the machine is its own, and only one of the two writes.
//!
//! A machine here is started elsewhere when its node is lost, once that
//! node has been kept from the LUN for certain: see [`crate::pr`].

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
const ARRIVING: &str = "lun/arriving/";
/// The size of the volume a machine's seed is kept in: one extent.
const SEED_MIB: u64 = 4;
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

/// The logical volume a machine starts from, if it starts from one.
pub fn boot_of(state: &VmState) -> Option<(String, String)> {
    state.disk_path.as_deref().and_then(of_path)
}

/// The name of the volume that keeps the seed of the machine `id`.
pub fn seed_name(id: &str) -> String {
    format!("{id}-seed")
}

/// Every logical volume a machine has: the one it starts from, with the
/// one of its seed, and its volumes. (store, volume).
pub fn used_by_state(state: &VmState) -> Vec<(String, String)> {
    let mut used = Vec::new();
    if let Some((store, volume)) = boot_of(state) {
        used.push((store.clone(), seed_name(&state.id)));
        used.push((store, volume));
    }
    used.extend(state.disks.iter().filter_map(|d| of_path(&d.path)));
    used
}

/// The stores on a LUN a machine keeps a disk on.
pub fn stores_of_state(state: &VmState) -> Vec<String> {
    let mut stores: Vec<String> = used_by_state(state).into_iter().map(|(store, _)| store).collect();
    stores.sort();
    stores.dedup();
    stores
}

// ---- which node can use which store ------------------------------------------------

/// The stores on a LUN, and the members that last said they can use each.
/// Kept from the record by [`round`], for those who cannot wait to ask.
static USABLE: Mutex<BTreeMap<String, BTreeSet<u64>>> = Mutex::new(BTreeMap::new());

/// Of a store on a LUN, whether the member `id` last said it can use it.
/// None of a store that is not on a LUN, or not known here yet.
pub fn usable_on(store: &str, id: u64) -> Option<bool> {
    USABLE.lock().unwrap().get(store).map(|nodes| nodes.contains(&id))
}

async fn look_who_can_use(cluster: &Cluster, stores: &[String]) {
    let mut usable: BTreeMap<String, BTreeSet<u64>> = stores.iter().map(|s| (s.clone(), BTreeSet::new())).collect();
    for m in cluster.status().members {
        let Some(said) = cluster.get(&format!("node/{}/stores", m.id)).await else { continue };
        for (store, nodes) in usable.iter_mut() {
            if said[store.as_str()]["available"] == json!(true) {
                nodes.insert(m.id);
            }
        }
    }
    *USABLE.lock().unwrap() = usable;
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
/// the rest is whatever the LUN held, until `erase_new` goes over it.
pub fn create(store: &str, volume: &str, gib: u64) -> std::result::Result<u64, String> {
    let vg = vg_of(store);
    tool("lvcreate", &["-y", "-Wy", "-Zy", "-L", &format!("{gib}g"), "-n", volume, &vg], 120)?;
    if let Err(why) = deactivate(store, volume) {
        let _ = tool("lvremove", &["-y", &format!("{vg}/{volume}")], 60);
        return Err(format!("it was made and could not be left inactive: {why}"));
    }
    Ok(gib << 30)
}

/// Make a logical volume that holds at least `bytes`, and leave it
/// inactive. Nothing of it is zeroed: it is for what is copied over it.
pub fn create_for(store: &str, volume: &str, bytes: u64) -> std::result::Result<(), String> {
    let vg = vg_of(store);
    let mib = bytes.div_ceil(1 << 20).max(1);
    tool("lvcreate", &["-y", "-Wn", "-Zn", "-L", &format!("{mib}m"), "-n", volume, &vg], 120)?;
    if let Err(why) = deactivate(store, volume) {
        let _ = tool("lvremove", &["-y", &format!("{vg}/{volume}")], 60);
        return Err(format!("it was made and could not be left inactive: {why}"));
    }
    Ok(())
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

/// Every logical volume of a store, by name.
pub fn names(store: &str) -> std::result::Result<Vec<String>, String> {
    Ok(tool("lvs", &["--noheadings", "-o", "lv_name", &vg_of(store)], 20)?.split_whitespace().map(str::to_string).collect())
}

/// How large a logical volume is, as LVM says: it need not be active.
pub fn bytes_of_volume(store: &str, volume: &str) -> std::result::Result<u64, String> {
    let said = tool("lvs", &["--noheadings", "--units", "b", "--nosuffix", "-o", "lv_size", &format!("{}/{volume}", vg_of(store))], 20)?;
    said.trim().parse().map_err(|_| format!("LVM gave no size for {volume}: {}", said.trim()))
}

/// Give a logical volume another name. Active or not: what has it open
/// keeps it.
pub fn rename(store: &str, from: &str, to: &str) -> std::result::Result<(), String> {
    tool("lvrename", &[&vg_of(store), from, to], 60).map(|_| ())
}

/// Hold a volume's device the way a monitor holds its disk, so that no
/// machine is started from it meanwhile on this node. It must be active.
pub fn hold_device(store: &str, volume: &str) -> std::result::Result<std::fs::File, String> {
    use std::os::fd::AsRawFd;
    let device = path_of(store, volume);
    let file = std::fs::OpenOptions::new().read(true).write(true).open(&device).map_err(|e| format!("opening {device}: {e}"))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!("the volume {volume} is in use: its machine is running, or something else is being done with it"));
    }
    Ok(file)
}

/// Copy one volume over another of the same size, whole. Both active.
pub fn copy_volume(store: &str, from: &str, to_store: &str, to: &str) -> std::result::Result<(), String> {
    let (from, to) = (path_of(store, from), path_of(to_store, to));
    let (has, takes) = (bytes_of(&from)?, bytes_of(&to)?);
    if takes < has {
        return Err(format!("{to} holds {takes} bytes and {from} has {has}: it does not fit"));
    }
    tool("dd", &[&format!("if={from}"), &format!("of={to}"), "bs=4M", "conv=notrunc,fsync", "status=none"], 6 * 3600)?;
    // What the one written has past the end of the other is whatever the
    // LUN held there before.
    zero_from(&to, has)
}

/// The logical volumes of a store that are active on this node.
pub(crate) fn active_here(store: &str) -> Vec<String> {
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
            Some(held) if began.elapsed() >= Duration::from_secs(40) => {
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

/// A node that was put out of a store no longer has anything active
/// there that counts: what the record says it has is given up for it.
pub async fn forget_claims_of(cluster: &Cluster, store: &str, lost: u64) {
    let theirs = json!(lost.to_string());
    for prefix in [ACTIVE, ARRIVING] {
        for (key, held) in cluster.list(&format!("{prefix}{store}/")).await {
            if held == theirs {
                let _ = cluster.write(Command::Swap { key, expect: Some(theirs.clone()), value: None }).await;
            }
        }
    }
}

async fn release(cluster: &Cluster, store: &str, volume: &str) {
    let me = json!(cluster.id().to_string());
    let _ = cluster.write(Command::Swap { key: format!("{ACTIVE}{store}/{volume}"), expect: Some(me), value: None }).await;
}

/// What is being filled here for a machine that is being made: active,
/// and no machine has it yet, for as long as the copy takes.
static FILLING: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

/// What was activated here a moment ago for a machine that is starting:
/// it has no monitor yet, and is not to be taken for something left over.
static STARTING: Mutex<BTreeMap<(String, String), Instant>> = Mutex::new(BTreeMap::new());

/// One at a time: the round that deactivates what no machine has, and
/// whoever activates a volume for something that is not running yet.
/// Without it the round could look, find nothing that wants a volume a
/// machine left active a moment ago, and deactivate it just after it was
/// asked for again.
static GATE: Mutex<()> = Mutex::new(());

/// Activate a volume here for a machine that has no monitor yet, and
/// keep it from being taken for something left over meanwhile.
async fn activate_here(store: &str, volume: &str, name: &str) -> Result<()> {
    STARTING.lock().unwrap().insert((store.to_string(), volume.to_string()), Instant::now());
    let done = {
        let (store, volume) = (store.to_string(), volume.to_string());
        tokio::task::spawn_blocking(move || {
            let _turn = GATE.lock().unwrap_or_else(|e| e.into_inner());
            activate(&store, &volume).and_then(|()| if std::path::Path::new(&path_of(&store, &volume)).exists() { Ok(()) } else { Err("its device did not appear".into()) })
        })
        .await
    };
    if let Err(why) = done.unwrap_or_else(|e| Err(e.to_string())) {
        bail!("the volume {volume} of the store {name} could not be activated on this node: {why}");
    }
    Ok(())
}

/// Volumes this node has active for something other than a running
/// machine: a copy from one to another. Each is claimed in the record as
/// a machine's would be, and is not taken for something left over.
pub struct Active {
    cluster: Cluster,
    volumes: Vec<(String, String)>,
}

/// Activate here every one of `volumes` (store, volume), each claimed in
/// the record first. All of them or none.
pub async fn activate_all(cluster: &Cluster, volumes: &[(String, String)]) -> Result<Active> {
    let mut active = Active { cluster: cluster.clone(), volumes: Vec::new() };
    for (store, volume) in volumes {
        let one = (store.clone(), volume.clone());
        let step = async {
            let name = crate::stores::name_of(cluster, store).await;
            crate::stores::ready(cluster, store).await?;
            // Nothing is written to a LUN this node has no key on.
            if let Some(entry) = crate::stores::find(cluster, store).await {
                crate::pr::tend(cluster, &entry).await.map_err(|why| anyhow!("this node may not write to the store {name} now: {why}"))?;
            }
            claim(cluster, store, volume).await?;
            FILLING.lock().unwrap().insert(one.clone());
            activate_here(store, volume, &name).await
        };
        let done = step.await;
        active.volumes.push(one);
        if let Err(e) = done {
            active.let_go().await;
            return Err(e);
        }
    }
    Ok(active)
}

impl Active {
    /// Deactivate them and give back what the record says of them. One
    /// that something else has open by now is left to whoever has it.
    pub async fn let_go(self) {
        for (store, volume) in self.volumes {
            let left = {
                let (store, volume) = (store.clone(), volume.clone());
                tokio::task::spawn_blocking(move || if exists(&store, &volume) { deactivate(&store, &volume) } else { Ok(()) }).await.unwrap_or_else(|e| Err(e.to_string()))
            };
            let one = (store.clone(), volume.clone());
            STARTING.lock().unwrap().remove(&one);
            FILLING.lock().unwrap().remove(&one);
            match left {
                Ok(()) => release(&self.cluster, &store, &volume).await,
                Err(why) => info!("lvm: {store}/{volume} stays active here after a copy: {why}"),
            }
        }
    }
}

/// Before a machine's monitor starts: activate here every volume it has
/// on a LUN, each one claimed in the record first. For a monitor that
/// waits for the machine to arrive running from another node, `arriving`,
/// the node it runs on keeps its claim and this one enters a second.
pub async fn activate_for(state: &VmState, arriving: bool) -> Result<()> {
    let wanted = used_by_state(state);
    if wanted.is_empty() {
        return Ok(());
    }
    let Some(cluster) = crate::cluster::current().await else { bail!("{} has a disk on a store of a cluster, and this node is in none", state.name) };
    for (store, volume) in wanted {
        let name = crate::stores::name_of(&cluster, &store).await;
        crate::stores::ready(&cluster, &store).await.map_err(|e| anyhow!("{} has the volume {volume} on the store {name}: {e:#}", state.name))?;
        // Nothing is started from a LUN this node has no key on: it
        // would run and none of what it writes would arrive.
        if let Some(entry) = crate::stores::find(&cluster, &store).await {
            crate::pr::tend(&cluster, &entry).await.map_err(|why| anyhow!("{} has the volume {volume} on the store {name}, which this node may not write to now: {why}", state.name))?;
        }
        if arriving {
            claim_arriving(&cluster, &store, &volume).await?;
        } else {
            claim(&cluster, &store, &volume).await?;
        }
        activate_here(&store, &volume, &name).await?;
        info!("lvm: {store}/{volume} active here for {}{}", state.id, if arriving { ", which is to arrive" } else { "" });
    }
    // Its seed is read from its volume into this node's copy, which is
    // what the monitor is given. One that waits for the machine to arrive
    // is built like the one it comes from, seed and all.
    if let Some((store, _)) = boot_of(state) {
        let (id, dir) = (state.id.clone(), crate::vm::runner::seed_dir_of(state));
        tokio::task::spawn_blocking(move || load_seed(&store, &id, std::path::Path::new(&dir)))
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
            .map_err(|why| anyhow!("the seed of {} could not be read from its volume: {why}", state.name))?;
    }
    Ok(())
}

async fn claim_arriving(cluster: &Cluster, store: &str, volume: &str) -> Result<()> {
    let key = format!("{ARRIVING}{store}/{volume}");
    let me = json!(cluster.id().to_string());
    // A machine that arrived somewhere a moment ago is moved again: the
    // node it runs on still holds this from its own arrival, until the
    // node before it has let go, which takes two rounds at most.
    let began = Instant::now();
    loop {
        match cluster.get(&key).await {
            Some(held) if held == me => return Ok(()),
            None => {
                if cluster.write(Command::Swap { key: key.clone(), expect: None, value: Some(me.clone()) }).await.map_err(anyhow::Error::from)?.applied {
                    return Ok(());
                }
            }
            Some(_) if began.elapsed() >= Duration::from_secs(30) => {
                return Err(Refusal::NotNow(format!("the volume {volume} is still being taken to a node by an earlier move; try again in a moment")).into());
            }
            Some(_) => {}
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

// ---- the disk a machine starts from, and its seed ----------------------------------

/// What `tar` leaves of a seed on its volume, and takes back from it.
fn save_seed(store: &str, id: &str, dir: &std::path::Path) -> std::result::Result<(), String> {
    seed_saved(&path_of(store, &seed_name(id)), dir)
}

/// The same, on the device given: a replicated store keeps seeds so too.
pub(crate) fn seed_saved(device: &str, dir: &std::path::Path) -> std::result::Result<(), String> {
    if dir.is_dir() {
        tool("tar", &["-C", &dir.to_string_lossy(), "-cf", device, "."], 60).map(|_| ())
    } else {
        // No seed: an archive with nothing in it, which is two empty blocks.
        // And all of the volume, so that nothing the LUN held is in it.
        zero_from(device, 0)
    }
}

fn load_seed(store: &str, id: &str, dir: &std::path::Path) -> std::result::Result<(), String> {
    seed_loaded(&path_of(store, &seed_name(id)), dir)
}

pub(crate) fn seed_loaded(device: &str, dir: &std::path::Path) -> std::result::Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("{} could not be made: {e}", dir.display()))?;
    tool("tar", &["-C", &dir.to_string_lossy(), "-xf", device], 60)?;
    // A machine without a seed has none here either.
    if std::fs::read_dir(dir).map(|mut d| d.next().is_none()).unwrap_or(false) {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

/// Before a machine's seed is written again on this node: have this
/// node's copy of it, read from its volume if it is not here.
pub async fn fetch_seed(state: &VmState) -> Result<()> {
    let Some((store, _)) = boot_of(state) else { return Ok(()) };
    let dir = crate::vm::runner::seed_dir_of(state);
    if std::path::Path::new(&dir).is_dir() {
        return Ok(());
    }
    let Some(cluster) = crate::cluster::current().await else { bail!("this node is in no cluster") };
    let (volume, name) = (seed_name(&state.id), crate::stores::name_of(&cluster, &store).await);
    claim(&cluster, &store, &volume).await?;
    activate_here(&store, &volume, &name).await?;
    let id = state.id.clone();
    let read = tokio::task::spawn_blocking({
        let store = store.clone();
        move || load_seed(&store, &id, std::path::Path::new(&dir))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    STARTING.lock().unwrap().remove(&(store, volume));
    read.map_err(|why| anyhow!("the seed of {} could not be read from its volume: {why}", state.name))
}

/// After a machine's seed was written again on this node: keep it on its
/// volume, which is where another node reads it from.
pub async fn keep_seed(state: &VmState) -> Result<()> {
    let Some((store, _)) = boot_of(state) else { return Ok(()) };
    let Some(cluster) = crate::cluster::current().await else { bail!("this node is in no cluster") };
    let (volume, name) = (seed_name(&state.id), crate::stores::name_of(&cluster, &store).await);
    claim(&cluster, &store, &volume).await?;
    activate_here(&store, &volume, &name).await?;
    let (id, dir) = (state.id.clone(), crate::vm::runner::seed_dir_of(state));
    let kept = tokio::task::spawn_blocking({
        let store = store.clone();
        move || save_seed(&store, &id, std::path::Path::new(&dir))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    // A machine that is not running has no use for it active: the next
    // round deactivates it and gives the claim back.
    STARTING.lock().unwrap().remove(&(store, volume));
    kept.map_err(|why| anyhow!("the seed of {} could not be kept on its volume: {why}", state.name))
}

/// How large a device is, as this node reads it.
fn bytes_of(device: &str) -> std::result::Result<u64, String> {
    use std::io::{Seek, SeekFrom};
    std::fs::File::open(device).and_then(|mut f| f.seek(SeekFrom::End(0))).map_err(|e| format!("reading the size of {device}: {e}"))
}

/// Write zeros over a device from `from` to its end: what a LUN held
/// there before, from a volume that was deleted, is not for whoever is
/// given the new one.
fn zero_from(device: &str, from: u64) -> std::result::Result<(), String> {
    let all = bytes_of(device)?;
    if from >= all {
        return Ok(());
    }
    tool(
        "dd",
        &[
            "if=/dev/zero",
            &format!("of={device}"),
            "bs=4M",
            &format!("seek={from}"),
            &format!("count={}", all - from),
            "iflag=count_bytes",
            "oflag=seek_bytes",
            "conv=notrunc,fsync",
            "status=none",
        ],
        6 * 3600,
    )
    .map(|_| ())
}

/// Write zeros over the whole of a volume that was just made and that
/// nothing has yet: active here for as long as that takes, and left
/// inactive. The store's lock is not held meanwhile.
pub async fn erase_new(cluster: &Cluster, store: &str, volume: &str) -> Result<()> {
    let name = crate::stores::name_of(cluster, store).await;
    claim(cluster, store, volume).await?;
    let one = (store.to_string(), volume.to_string());
    FILLING.lock().unwrap().insert(one.clone());
    let done = match activate_here(store, volume, &name).await {
        Ok(()) => {
            let device = path_of(store, volume);
            tokio::task::spawn_blocking(move || zero_from(&device, 0)).await.unwrap_or_else(|e| Err(e.to_string())).map_err(|why| anyhow!("the volume could not be erased: {why}"))
        }
        Err(e) => Err(e),
    };
    let left = {
        let (store, volume) = (store.to_string(), volume.to_string());
        tokio::task::spawn_blocking(move || deactivate(&store, &volume)).await.unwrap_or_else(|e| Err(e.to_string()))
    };
    STARTING.lock().unwrap().remove(&one);
    FILLING.lock().unwrap().remove(&one);
    // Left active, the round deactivates it and gives the claim back.
    if left.is_ok() {
        release(cluster, store, volume).await;
    }
    done
}

/// Make the disk a new machine starts from, on a store that is on a LUN:
/// a logical volume of at least `bytes`, filled with a copy of `source`,
/// and beside it the one for its seed. Both are left active here, for the
/// monitor that is about to start. Gives the device of the disk.
pub async fn make_boot(store: &str, id: &str, bytes: u64, source: std::path::PathBuf, hold_source: bool) -> Result<String> {
    let Some(cluster) = crate::cluster::current().await else { bail!("this node is in no cluster") };
    let name = crate::stores::name_of(&cluster, store).await;
    crate::stores::ready(&cluster, store).await?;
    let seed = seed_name(id);
    let held = lock(&cluster, store).await?;
    let made = {
        let (store, id, seed) = (store.to_string(), id.to_string(), seed.clone());
        tokio::task::spawn_blocking(move || {
            create_for(&store, &id, bytes)?;
            create_for(&store, &seed, SEED_MIB << 20).inspect_err(|_| {
                let _ = remove(&store, &id);
            })
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
    };
    unlock(&cluster, store, held).await;
    if let Err(why) = made {
        return Err(Refusal::NotNow(format!("the disk of the machine could not be made on the store {name}: {why}")).into());
    }
    let filled = async {
        for volume in [id, seed.as_str()] {
            claim(&cluster, store, volume).await?;
            activate_here(store, volume, &name).await?;
        }
        let both = [(store.to_string(), id.to_string()), (store.to_string(), seed.clone())];
        FILLING.lock().unwrap().extend(both.iter().cloned());
        let copied = {
            let (store, id) = (store.to_string(), id.to_string());
            tokio::task::spawn_blocking(move || fill(&path_of(&store, &id), &source, hold_source).and_then(|()| save_seed(&store, &id, std::path::Path::new("/nonexistent"))))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        };
        // From here they wait for the monitor like any that is starting.
        for one in both {
            STARTING.lock().unwrap().insert(one.clone(), Instant::now());
            FILLING.lock().unwrap().remove(&one);
        }
        copied.map_err(|why| anyhow!("copying the machine's disk to the store {name}: {why}"))
    };
    match filled.await {
        Ok(()) => Ok(path_of(store, id)),
        Err(e) => {
            unmake_boot(&cluster, store, id).await;
            Err(e)
        }
    }
}

/// Copy `source` over a device, whole. With `hold`, the source is another
/// machine's disk and is held for the copy the way a monitor holds it.
fn fill(device: &str, source: &std::path::Path, hold: bool) -> std::result::Result<(), String> {
    // Every block, holes too: what the volume held before is not zeros.
    // And what the volume has past the end of the copy, which is what
    // the LUN held there before.
    let copied = std::fs::metadata(source).map(|m| m.len()).map_err(|e| format!("reading the size of {}: {e}", source.display()));
    copy_over(device, source, hold).and_then(|()| copied).and_then(|copied| zero_from(device, copied))
}

/// The copy alone: for a device that is known to hold zeros past it.
pub(crate) fn copy_over(device: &str, source: &std::path::Path, hold: bool) -> std::result::Result<(), String> {
    use std::os::fd::AsRawFd;
    let held = match hold {
        false => None,
        true => {
            let file = std::fs::OpenOptions::new().read(true).write(true).open(source).map_err(|e| format!("opening the disk to copy, {}: {e}", source.display()))?;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err("the disk to copy is in use: stop its machine first".into());
            }
            Some(file)
        }
    };
    let done = tool("dd", &[&format!("if={}", source.display()), &format!("of={device}"), "bs=4M", "conv=notrunc,fsync", "status=none"], 6 * 3600).map(|_| ());
    drop(held);
    done
}

/// Take away the volumes a machine starts from, whatever was made of
/// them. Says which could not be removed, and why.
pub async fn remove_boot(cluster: &Cluster, store: &str, id: &str) -> Vec<String> {
    let seed = seed_name(id);
    for volume in [id, seed.as_str()] {
        STARTING.lock().unwrap().remove(&(store.to_string(), volume.to_string()));
    }
    let held = match lock(cluster, store).await {
        Ok(held) => held,
        Err(e) => return vec![format!("{e:#}")],
    };
    let failed = {
        let (store, id, seed) = (store.to_string(), id.to_string(), seed.clone());
        tokio::task::spawn_blocking(move || {
            let mut failed = Vec::new();
            for volume in [id, seed] {
                if !exists(&store, &volume) {
                    continue;
                }
                // A monitor that was killed a moment ago may still hold it.
                let mut gone = Err(String::new());
                for _ in 0..6 {
                    gone = deactivate(&store, &volume).and_then(|()| remove(&store, &volume));
                    if gone.is_ok() {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
                if let Err(why) = gone {
                    failed.push(format!("the volume {volume} could not be removed: {why}"));
                }
            }
            failed
        })
        .await
        .unwrap_or_else(|e| vec![e.to_string()])
    };
    unlock(cluster, store, held).await;
    if failed.is_empty() {
        for volume in [id, seed.as_str()] {
            release(cluster, store, volume).await;
        }
    }
    failed
}

async fn unmake_boot(cluster: &Cluster, store: &str, id: &str) {
    for why in remove_boot(cluster, store, id).await {
        warn!("lvm: of {id}, which was not made, {why}");
        note(Level::Error, None, format!("A machine could not be made on the store {} and left something there: {why}. Remove it by hand: lvremove {}/VOLUME.", crate::stores::name_of(cluster, store).await, vg_of(store)));
    }
}

/// After a machine could not be made on `store`: nothing of it stays.
pub async fn unmade(store: &str, id: &str) {
    if let Some(cluster) = crate::cluster::current().await {
        unmake_boot(&cluster, store, id).await;
    }
}

/// When a machine is deleted: the volumes it started from go with it. Its
/// volumes of data are volumes of the cluster, and are not touched here.
pub async fn remove_boot_of(state: &VmState) -> Result<()> {
    let Some((store, _)) = boot_of(state) else { return Ok(()) };
    let Some(cluster) = crate::cluster::current().await else { bail!("{} is on a store of a cluster, and this node is in none", state.name) };
    match remove_boot(&cluster, &store, &state.id).await {
        failed if failed.is_empty() => Ok(()),
        failed => bail!("{} is on the store {}, and {}", state.name, crate::stores::name_of(&cluster, &store).await, failed.join("; ")),
    }
}

/// The store on a LUN whose device directory `home` is, if it is one.
pub fn store_of_home(home: &std::path::Path) -> Option<String> {
    of_path(&home.join("x").to_string_lossy()).map(|(store, _)| store)
}

/// Whether the disk a machine starts from is there, as LVM says here.
pub fn boot_exists(state: &VmState) -> Option<bool> {
    boot_of(state).map(|(store, volume)| exists(&store, &volume))
}

/// Deactivate what is active here and no running machine of this node
/// has, and give back in the record what this node no longer has active.
async fn round(cluster: &Cluster) {
    let on_luns: Vec<crate::stores::Store> = crate::stores::entered(cluster).await.into_iter().filter(|s| s.is_lun()).collect();
    let stores: Vec<String> = on_luns.iter().map(|s| s.id.clone()).collect();
    look_who_can_use(cluster, &stores).await;
    crate::pr::round(cluster, &on_luns).await;
    if stores.is_empty() {
        return;
    }
    let looked = tokio::task::spawn_blocking(move || {
        let machines = VmState::list_all();
        let in_use: BTreeSet<(String, String)> = machines.iter().filter(|vm| vm.is_alive()).flat_map(used_by_state).collect();
        // What was activated for a start is kept for a minute and a half,
        // and only for twenty seconds once this node has no machine with
        // it: one that was to arrive and did not, or was not made.
        let known: BTreeSet<(String, String)> = machines.iter().flat_map(used_by_state).collect();
        STARTING.lock().unwrap().retain(|one, at| at.elapsed() < Duration::from_secs(if known.contains(one) { 90 } else { 20 }));
        let mut starting: BTreeSet<(String, String)> = STARTING.lock().unwrap().keys().cloned().collect();
        starting.extend(FILLING.lock().unwrap().iter().cloned());
        let mut still = BTreeSet::new();
        let mut said = Vec::new();
        for store in &stores {
            for volume in active_here(store) {
                let one = (store.clone(), volume.clone());
                // Asked again now, and nobody activates it meanwhile: what
                // was looked at above may be a moment old.
                let _turn = GATE.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = STARTING.lock().unwrap().contains_key(&one) || FILLING.lock().unwrap().contains(&one);
                if in_use.contains(&one) || starting.contains(&one) || wanted {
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
    // What this node activated for a machine that was to arrive running.
    // Once the node it came from has let go, the claim is this node's
    // like any other; if the machine did not come, nothing is kept.
    for (key, held) in cluster.list(ARRIVING).await {
        if held != me {
            continue;
        }
        let Some((store, volume)) = key.strip_prefix(ARRIVING).and_then(|rest| rest.split_once('/')) else { continue };
        let mine_now = match still.contains(&(store.to_string(), volume.to_string())) {
            false => true,
            true => {
                let active = format!("{ACTIVE}{store}/{volume}");
                match cluster.get(&active).await {
                    Some(held) => held == me,
                    None => cluster.write(Command::Swap { key: active, expect: None, value: Some(me.clone()) }).await.is_ok_and(|r| r.applied),
                }
            }
        };
        if mine_now {
            let _ = cluster.write(Command::Swap { key, expect: Some(me.clone()), value: None }).await;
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
    fn zeros_go_from_a_place_to_the_end_and_leave_what_is_before() {
        let path = std::env::temp_dir().join(format!("caiman-zero-{}", std::process::id()));
        std::fs::write(&path, vec![7u8; 3 * 1024 * 1024 + 123]).unwrap();
        let device = path.to_str().unwrap();
        zero_from(device, 1_000_001).unwrap();
        let now = std::fs::read(&path).unwrap();
        assert_eq!(now.len(), 3 * 1024 * 1024 + 123, "it is no larger and no smaller");
        assert!(now[..1_000_001].iter().all(|b| *b == 7), "what was before stays");
        assert!(now[1_000_001..].iter().all(|b| *b == 0), "the rest is zeros");
        zero_from(device, 0).unwrap();
        assert!(std::fs::read(&path).unwrap().iter().all(|b| *b == 0));
        // Past the end there is nothing to do.
        zero_from(device, 1 << 40).unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_volume_on_a_lun_is_told_by_its_path() {
        assert_eq!(vg_of("st-1a2b3c4d"), "caiman-st-1a2b3c4d");
        assert_eq!(path_of("st-1a2b3c4d", "vol-00ff00ff"), "/dev/caiman-st-1a2b3c4d/vol-00ff00ff");
        assert_eq!(of_path("/dev/caiman-st-1a2b3c4d/vol-00ff00ff"), Some(("st-1a2b3c4d".to_string(), "vol-00ff00ff".to_string())));
        for other in ["/dev/vg/data", "/dev/caiman-st-1a2b3c4d", "/dev/caiman-st-1a2b3c4d/", "/dev/caiman-st-1a2b3c4d/a/b", "/var/lib/caiman/stores/st-1/volumes/vol-1.img", "/dev/caiman-st-/x"] {
            assert_eq!(of_path(other), None, "{other}");
        }
        let mut vm: VmState = serde_json::from_value(crate::vm::state::tests_support::minimal("a")).unwrap();
        assert!(used_by_state(&vm).is_empty() && boot_of(&vm).is_none());
        for (id, path) in [("vol-1", "/dev/caiman-st-1a2b3c4d/vol-1"), ("vol-2", "/dev/caiman-st-1a2b3c4d/vol-2"), ("disk-1", "/dev/sdb")] {
            vm.disks.push(crate::vm::state::ExtraDisk { id: id.into(), path: path.into(), size_gib: None, device: true, cache: None, volume: None });
        }
        assert_eq!(used_by_state(&vm).len(), 2);
        assert_eq!(stores_of_state(&vm), ["st-1a2b3c4d"]);
        // The guard of stores watches files, and is not told of these.
        assert!(crate::stores::used_by_state(&vm).is_empty() && crate::guard::watched_for(&vm) == [crate::stores::DEFAULT]);
        // One that starts from a volume has that one and the one of its seed.
        vm.id = "vm-0a0a0a0a".into();
        vm.disk_path = Some("/dev/caiman-st-9z9z9z9z/vm-0a0a0a0a".into());
        assert_eq!(boot_of(&vm), Some(("st-9z9z9z9z".to_string(), "vm-0a0a0a0a".to_string())));
        assert_eq!(used_by_state(&vm)[..2], [("st-9z9z9z9z".to_string(), "vm-0a0a0a0a-seed".to_string()), ("st-9z9z9z9z".to_string(), "vm-0a0a0a0a".to_string())]);
        assert_eq!(stores_of_state(&vm), ["st-1a2b3c4d", "st-9z9z9z9z"]);
        // The store of its disk is the first of its stores, and is not one the guard watches.
        assert_eq!(crate::stores::used_by_state(&vm), ["st-9z9z9z9z"]);
        assert!(crate::guard::watched_for(&vm).is_empty());
    }
}
