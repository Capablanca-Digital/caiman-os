//! Snapshots of a machine whose disks are on stores on a LUN.
//!
//! Such a store has no files and shares no blocks: every disk there is
//! a logical volume of its whole size (see [`crate::lvm`]). A snapshot
//! is therefore a whole copy of each disk, in a new logical volume of
//! the same size on the same store, `<machine id>-<snapshot id>-<disk>`,
//! and it is taken with the machine stopped, for as long as the copy
//! takes. What the snapshot is, which a store of files keeps in
//! `meta.json`, is kept in the cluster's record, `snapshots/<machine
//! id>/<snapshot id>`: any node that is given the machine finds it.
//!
//! The volume group is changed under the store's lock, as always, and
//! held only for that: never while a disk is copied. What is copied is
//! active on this node for the copy and claimed in the record first, as
//! a machine's volumes are when it starts.
//!
//! Going back copies each of the snapshot's disks to a new volume,
//! `<machine id>-new-<disk>`, and when every copy is whole gives each
//! the name of the disk it replaces, whose own becomes `<machine
//! id>-was-<disk>` for the moment before it is removed. A copy that
//! fails leaves the machine with the disks it had. A node that stops in
//! the middle of the names is set right by the next thing asked of the
//! machine's snapshots: see [`leftovers`].
//!
//! Not here: a machine that runs (nothing shares blocks, so it would be
//! stopped for the whole copy), one with disks of both kinds, and a
//! clone made from one of these snapshots.

use std::collections::BTreeSet;

use anyhow::{anyhow, bail, Result};
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::Utc;
use serde_json::json;
use tracing::warn;

use crate::lvm;
use crate::snapshots::{invalid, not_now, Kept, Snapshot};
use crate::vm::state::VmState;

const KEY: &str = "snapshots/";

/// Whether the machine keeps a disk on a store on a LUN, and so has its
/// snapshots here.
pub fn on_a_lun(state: &VmState) -> bool {
    state.disk_path.as_deref().and_then(lvm::of_path).is_some() || state.disks.iter().any(|d| lvm::of_path(&d.path).is_some())
}

/// One disk of the machine: a logical volume of a store.
#[derive(Debug, Clone, PartialEq)]
struct Disk {
    /// "boot", or what the machine knows it by.
    id: String,
    path: String,
    store: String,
    volume: String,
}

fn disks_of(state: &VmState) -> Result<Vec<Disk>> {
    let mut all = Vec::new();
    let named = state.disk_path.iter().map(|path| ("boot", path.as_str())).chain(state.disks.iter().map(|d| (d.id.as_str(), d.path.as_str())));
    for (id, path) in named {
        let Some((store, volume)) = lvm::of_path(path) else {
            bail!(not_now(format!(
                "{} has disks on a store on a LUN and the disk {id} elsewhere ({path}): a snapshot of a machine whose disks are of both kinds is not made yet",
                state.name
            )));
        };
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            bail!(not_now(format!("the disk {id} of {} has a name a logical volume cannot carry", state.name)));
        }
        all.push(Disk { id: id.to_string(), path: path.to_string(), store, volume });
    }
    Ok(all)
}

fn kept_as(vm: &str, snapshot: &str, disk: &str) -> String {
    format!("{vm}-{snapshot}-{disk}")
}

fn new_of(vm: &str, disk: &str) -> String {
    format!("{vm}-new-{disk}")
}

fn was_of(vm: &str, disk: &str) -> String {
    format!("{vm}-was-{disk}")
}

/// The machine's snapshots, the oldest first, as the record has them.
pub async fn list(cluster: &Cluster, id: &str) -> Vec<Snapshot> {
    let mut all: Vec<Snapshot> = cluster.list(&format!("{KEY}{id}/")).await.into_iter().filter_map(|(_, value)| serde_json::from_value(value).ok()).collect();
    all.sort_by(|a, b| a.taken_at.cmp(&b.taken_at).then(a.id.cmp(&b.id)));
    all
}

async fn find(cluster: &Cluster, state: &VmState, asked: &str) -> Result<Snapshot> {
    let all = list(cluster, &state.id).await;
    all.iter()
        .find(|s| s.id == asked)
        .or_else(|| all.iter().find(|s| s.name == asked))
        .cloned()
        .ok_or_else(|| invalid(format!("{} has no snapshot called {asked}", state.name)))
}

/// The stores a snapshot's volumes are on, with each volume.
fn volumes_of(snapshot: &Snapshot) -> Vec<(String, String)> {
    snapshot.disks.iter().filter_map(|kept| lvm::of_path(&kept.path).map(|(store, _)| (store, kept.file.clone()))).collect()
}

/// Under the lock of every one of `stores`, taken in one order by
/// everybody: `work`, off the threads that serve requests.
async fn locked<T: Send + 'static>(cluster: &Cluster, stores: &BTreeSet<String>, work: impl FnOnce() -> std::result::Result<T, String> + Send + 'static) -> Result<T> {
    let mut held = Vec::new();
    for store in stores {
        match lvm::lock(cluster, store).await {
            Ok(mine) => held.push((store.clone(), mine)),
            Err(e) => {
                for (store, mine) in held {
                    lvm::unlock(cluster, &store, mine).await;
                }
                return Err(e);
            }
        }
    }
    let done = tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| Err(e.to_string()));
    for (store, mine) in held {
        lvm::unlock(cluster, &store, mine).await;
    }
    done.map_err(|why| anyhow!(why))
}

/// Remove a volume, active or not. One that is not there is removed.
fn gone(store: &str, volume: &str) -> std::result::Result<(), String> {
    let mut done = Ok(());
    for _ in 0..3 {
        if !lvm::exists(store, volume) {
            return Ok(());
        }
        done = lvm::deactivate(store, volume).and_then(|()| lvm::remove(store, volume));
        if done.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    done.map_err(|why| format!("the volume {volume} could not be removed: {why}"))
}

/// What a machine's snapshots left on its stores that should not be
/// there, from the names of the volumes each store has: the names to
/// give back (store, from, to) and then the volumes to remove.
///
/// Going back renames in two rounds: every disk to `-was-`, then every
/// new copy to the disk's name. A node that stopped in the first round
/// left every `-new-` there: the disks are given their names back and
/// the machine is as it was. One that stopped in the second had given
/// some copy its name already, and the rest follow: the machine is as
/// the snapshot has it, every disk of it and not some.
fn leftovers(vm: &str, disks: &[Disk], known: &BTreeSet<String>, has: &BTreeSet<(String, String)>) -> (Vec<(String, String, String)>, Vec<(String, String)>) {
    let there = |store: &str, volume: String| has.contains(&(store.to_string(), volume));
    let forward = disks.iter().any(|d| there(&d.store, was_of(vm, &d.id)) && !there(&d.store, new_of(vm, &d.id)));
    let mut renames = Vec::new();
    for d in disks.iter().filter(|d| !there(&d.store, d.volume.clone())) {
        let from = if forward { new_of(vm, &d.id) } else { was_of(vm, &d.id) };
        if there(&d.store, from.clone()) {
            renames.push((d.store.clone(), from, d.volume.clone()));
        }
    }
    let renamed: BTreeSet<(String, String)> = renames.iter().map(|(store, from, _)| (store.clone(), from.clone())).collect();
    let (was, new, kept) = (format!("{vm}-was-"), format!("{vm}-new-"), format!("{vm}-snap-"));
    let removals = has
        .iter()
        .filter(|one| !renamed.contains(one))
        .filter(|(_, volume)| {
            // `<machine>-snap-1a2b3c4d-<disk>` of a snapshot nobody knows.
            let unknown = volume.strip_prefix(&kept).and_then(|rest| rest.get(..8)).is_some_and(|id| !known.contains(&format!("snap-{id}")));
            volume.starts_with(&was) || volume.starts_with(&new) || unknown
        })
        .cloned()
        .collect();
    (renames, removals)
}

fn names_on(stores: &BTreeSet<String>) -> std::result::Result<BTreeSet<(String, String)>, String> {
    let mut has = BTreeSet::new();
    for store in stores {
        has.extend(lvm::names(store)?.into_iter().map(|volume| (store.clone(), volume)));
    }
    Ok(has)
}

/// Before anything is done with a machine's snapshots: set right what a
/// node that stopped half way left. Most times there is nothing, and
/// the stores' locks are not asked for.
async fn tidy(cluster: &Cluster, state: &VmState, disks: &[Disk]) -> Result<()> {
    let all = list(cluster, &state.id).await;
    let known: BTreeSet<String> = all.iter().map(|s| s.id.clone()).collect();
    let mut stores: BTreeSet<String> = disks.iter().map(|d| d.store.clone()).collect();
    stores.extend(all.iter().flat_map(volumes_of).map(|(store, _)| store));
    if stores.is_empty() {
        return Ok(());
    }
    for store in &stores {
        crate::stores::ready(cluster, store).await?;
    }
    let looked = {
        let (stores, vm, disks, known) = (stores.clone(), state.id.clone(), disks.to_vec(), known.clone());
        tokio::task::spawn_blocking(move || names_on(&stores).map(|has| leftovers(&vm, &disks, &known, &has))).await.unwrap_or_else(|e| Err(e.to_string()))
    };
    match looked {
        Ok((renames, removals)) if renames.is_empty() && removals.is_empty() => return Ok(()),
        Ok(_) => {}
        Err(why) => bail!("the volumes of {} could not be listed: {why}", state.name),
    }
    let (vm, disks, on) = (state.id.clone(), disks.to_vec(), stores.clone());
    let did = locked(cluster, &stores, move || {
        let (renames, removals) = leftovers(&vm, &disks, &known, &names_on(&on)?);
        let mut did = Vec::new();
        for (store, from, to) in renames {
            lvm::rename(&store, &from, &to).map_err(|why| format!("the volume {from} could not be given the name {to}: {why}"))?;
            did.push(format!("{from} is {to} again"));
        }
        for (store, volume) in removals {
            gone(&store, &volume)?;
            did.push(format!("{volume} removed"));
        }
        Ok(did)
    })
    .await?;
    if !did.is_empty() {
        crate::events::note(crate::events::Level::Warn, Some((&state.id, &state.name)), format!("Something done with its snapshots had stopped half way, and was set right: {}.", did.join(", ")));
    }
    Ok(())
}

/// Take a snapshot of a stopped machine: a whole copy of each disk.
pub async fn take(cluster: &Cluster, state: &VmState, name: &str, description: Option<String>, by: Option<String>) -> Result<Snapshot> {
    let disks = disks_of(state)?;
    let others = list(cluster, &state.id).await;
    let name = crate::snapshots::name_given(name, &others)?;
    let description = crate::snapshots::description_given(description)?;
    crate::snapshots::one_more(state, others.len())?;
    tidy(cluster, state, &disks).await?;

    let id = format!("snap-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let stores: BTreeSet<String> = disks.iter().map(|d| d.store.clone()).collect();
    let sizes = {
        let disks = disks.clone();
        tokio::task::spawn_blocking(move || disks.iter().map(|d| lvm::bytes_of_volume(&d.store, &d.volume)).collect::<std::result::Result<Vec<u64>, String>>()).await.unwrap_or_else(|e| Err(e.to_string()))
    }
    .map_err(|why| anyhow!("the disks of {} could not be measured: {why}", state.name))?;
    room_for(cluster, &disks, &sizes, "a snapshot").await?;

    let copies: Vec<(Disk, String, u64)> = disks.iter().zip(&sizes).map(|(d, bytes)| (d.clone(), kept_as(&state.id, &id, &d.id), *bytes)).collect();
    make(cluster, &stores, copies.iter().map(|(d, to, bytes)| (d.store.clone(), to.clone(), *bytes)).collect()).await?;
    let made: Vec<(String, String)> = copies.iter().map(|(d, to, _)| (d.store.clone(), to.clone())).collect();

    let pairs: Vec<(String, String, String)> = copies.iter().map(|(d, to, _)| (d.store.clone(), d.volume.clone(), to.clone())).collect();
    let held: Vec<(String, String)> = disks.iter().map(|d| (d.store.clone(), d.volume.clone())).collect();
    let copied = async {
        let mut all = held.clone();
        all.extend(made.iter().cloned());
        let active = lvm::activate_all(cluster, &all).await?;
        let done = tokio::task::spawn_blocking(move || {
            let _held = held.iter().map(|(store, volume)| lvm::hold_device(store, volume)).collect::<std::result::Result<Vec<_>, String>>()?;
            pairs.iter().try_for_each(|(store, from, to)| lvm::copy_volume(store, from, store, to).map_err(|why| format!("copying {from}: {why}")))
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        active.let_go().await;
        done.map_err(|why| -> anyhow::Error {
            if why.contains("is in use") {
                not_now(why)
            } else {
                anyhow!("the snapshot was not taken: {why}")
            }
        })
    }
    .await;
    let snapshot = Snapshot {
        id: id.clone(),
        name,
        description,
        taken_at: Utc::now(),
        by,
        cpus: state.cpus,
        mem_mib: state.mem_mib,
        disk_size_gib: state.disk_size_gib,
        memory: false,
        running: false,
        built_as: None,
        disks: copies.iter().map(|(d, to, bytes)| Kept { id: d.id.clone(), path: d.path.clone(), file: to.clone(), bytes: *bytes, shared_blocks: false }).collect(),
    };
    let written = match copied {
        Ok(()) => cluster.write(Command::Put { key: format!("{KEY}{}/{id}", state.id), value: json!(snapshot) }).await.map(|_| ()).map_err(|e| anyhow!("the snapshot was copied and could not be written down: {e}")),
        Err(e) => Err(e),
    };
    if let Err(e) = written {
        unmake(cluster, &stores, made, &state.name).await;
        return Err(e);
    }
    Ok(snapshot)
}

/// Whether each store has room for one more whole copy of the disks.
async fn room_for(cluster: &Cluster, disks: &[Disk], sizes: &[u64], what: &str) -> Result<()> {
    let stores: BTreeSet<&String> = disks.iter().map(|d| &d.store).collect();
    for store in stores {
        let need: u64 = disks.iter().zip(sizes).filter(|(d, _)| &d.store == store).map(|(_, bytes)| *bytes).sum();
        let name = crate::stores::name_of(cluster, store).await;
        let free = {
            let store = store.clone();
            tokio::task::spawn_blocking(move || lvm::sizes(&store)).await.ok().flatten().map(|(_, free)| free)
        };
        if let Some(free) = free.filter(|free| *free < need) {
            bail!(not_now(format!(
                "there is no room on the store {name} for {what}: it is a whole copy of each disk, {} MiB in all, and the store has {} MiB that no volume has. A store on a LUN shares no blocks between volumes",
                need >> 20,
                free >> 20
            )));
        }
    }
    Ok(())
}

/// Make the volumes (store, volume, bytes), all of them or none.
async fn make(cluster: &Cluster, stores: &BTreeSet<String>, volumes: Vec<(String, String, u64)>) -> Result<()> {
    locked(cluster, stores, move || {
        let mut made: Vec<(&String, &String)> = Vec::new();
        for (store, volume, bytes) in &volumes {
            if let Err(why) = lvm::create_for(store, volume, *bytes) {
                for (store, volume) in made {
                    let _ = lvm::remove(store, volume);
                }
                return Err(format!("the volume {volume} could not be made: {why}"));
            }
            made.push((store, volume));
        }
        Ok(())
    })
    .await
    .map_err(|e| not_now(format!("{e:#}")))
}

/// Remove volumes that are of nothing now. One that stays is said.
async fn unmake(cluster: &Cluster, stores: &BTreeSet<String>, volumes: Vec<(String, String)>, of: &str) {
    let removed = locked(cluster, stores, move || {
        let failed: Vec<String> = volumes.iter().filter_map(|(store, volume)| gone(store, volume).err()).collect();
        if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
    })
    .await;
    if let Err(e) = removed {
        warn!("snapshots: of {of}, {e:#}");
        crate::events::note(crate::events::Level::Warn, None, format!("Something of the snapshots of {of} was left on its store: {e:#}. It is removed the next time a snapshot of it is taken, gone back to or deleted."));
    }
}

/// Put the machine's disks back as a snapshot has them, and its
/// processors and memory. The machine is stopped. What `state` becomes
/// is for the caller to write down.
pub async fn revert(cluster: &Cluster, state: &mut VmState, asked: &str) -> Result<Snapshot> {
    let snapshot = find(cluster, state, asked).await?;
    let disks = disks_of(state)?;
    tidy(cluster, state, &disks).await?;
    // Each disk the snapshot has must still be the machine's, where it was.
    let mut back: Vec<(Disk, String)> = Vec::new();
    for kept in &snapshot.disks {
        match disks.iter().find(|d| d.id == kept.id && d.path == kept.path) {
            Some(disk) => back.push((disk.clone(), kept.file.clone())),
            None => bail!(not_now(format!(
                "{} no longer has the disk {} it had when {} was taken ({}), so it cannot be put back as it was",
                state.name, kept.id, snapshot.name, kept.path
            ))),
        }
    }
    let stores: BTreeSet<String> = back.iter().map(|(d, _)| d.store.clone()).collect();
    let sizes = {
        let back = back.clone();
        tokio::task::spawn_blocking(move || back.iter().map(|(d, kept)| lvm::bytes_of_volume(&d.store, kept)).collect::<std::result::Result<Vec<u64>, String>>()).await.unwrap_or_else(|e| Err(e.to_string()))
    }
    .map_err(|why| anyhow!("the snapshot {} has lost a copy of a disk: {why}", snapshot.name))?;
    let of_back: Vec<Disk> = back.iter().map(|(d, _)| d.clone()).collect();
    room_for(cluster, &of_back, &sizes, "going back, which needs one more copy for as long as it takes").await?;

    let vm = state.id.clone();
    let new: Vec<(String, String)> = back.iter().map(|(d, _)| (d.store.clone(), new_of(&vm, &d.id))).collect();
    make(cluster, &stores, back.iter().zip(&sizes).map(|((d, _), bytes)| (d.store.clone(), new_of(&vm, &d.id), *bytes)).collect()).await?;

    // Every copy is made first, and only when all are there does each
    // take its disk's place: a copy that fails leaves the machine as it was.
    let ours: Vec<(String, String)> = back.iter().map(|(d, _)| (d.store.clone(), d.volume.clone())).collect();
    let mut all = ours.clone();
    all.extend(back.iter().map(|(d, kept)| (d.store.clone(), kept.clone())));
    all.extend(new.iter().cloned());
    let active = match lvm::activate_all(cluster, &all).await {
        Ok(active) => active,
        Err(e) => {
            unmake(cluster, &stores, new, &state.name).await;
            return Err(e);
        }
    };
    let copied = {
        let (back, vm) = (back.clone(), vm.clone());
        tokio::task::spawn_blocking(move || {
            // Held as a monitor holds them: the machine is not started
            // from the disks that are about to go.
            let held = ours.iter().map(|(store, volume)| lvm::hold_device(store, volume)).collect::<std::result::Result<Vec<_>, String>>()?;
            back.iter().try_for_each(|(d, kept)| lvm::copy_volume(&d.store, kept, &d.store, &new_of(&vm, &d.id)).map_err(|why| format!("copying {kept}: {why}")))?;
            Ok(held)
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
    };
    let held = match copied {
        Ok(held) => held,
        Err(why) => {
            active.let_go().await;
            unmake(cluster, &stores, new, &state.name).await;
            return Err(if why.contains("is in use") { not_now(why) } else { anyhow!("{} is as it was, its disks were not put back: {why}", state.name) });
        }
    };
    let named = {
        let (back, vm) = (back.clone(), vm.clone());
        locked(cluster, &stores, move || {
            for (at, (d, _)) in back.iter().enumerate() {
                if let Err(why) = lvm::rename(&d.store, &d.volume, &was_of(&vm, &d.id)) {
                    for (d, _) in &back[..at] {
                        let _ = lvm::rename(&d.store, &was_of(&vm, &d.id), &d.volume);
                    }
                    return Err(format!("first:the disk {} could not be set aside: {why}", d.id));
                }
            }
            for (d, _) in &back {
                let new = new_of(&vm, &d.id);
                lvm::rename(&d.store, &new, &d.volume).or_else(|_| lvm::rename(&d.store, &new, &d.volume)).map_err(|why| format!("the copy of the disk {} could not be given its name: {why}", d.id))?;
            }
            Ok(())
        })
        .await
    };
    drop(held);
    active.let_go().await;
    let was: Vec<(String, String)> = back.iter().map(|(d, _)| (d.store.clone(), was_of(&vm, &d.id))).collect();
    if let Err(e) = named {
        let why = format!("{e:#}");
        return Err(match why.strip_prefix("first:") {
            Some(why) => {
                unmake(cluster, &stores, new, &state.name).await;
                anyhow!("{} is as it was, its disks were not put back: {why}", state.name)
            }
            // Between the two: the next thing asked of its snapshots
            // gives the rest their names.
            None => anyhow!("the disks of {} are half put back: {why}. Ask to go back to {} again, and it is finished first", state.name, snapshot.name),
        });
    }
    unmake(cluster, &stores, was, &state.name).await;

    state.cpus = snapshot.cpus;
    state.mem_mib = snapshot.mem_mib;
    if snapshot.disk_size_gib.is_some() {
        state.disk_size_gib = snapshot.disk_size_gib;
    }
    Ok(snapshot)
}

/// Delete one snapshot. The machine and the others are not touched.
pub async fn delete(cluster: &Cluster, state: &VmState, asked: &str) -> Result<Snapshot> {
    let snapshot = find(cluster, state, asked).await?;
    // Out of the list first, so that one half deleted is never shown.
    let key = format!("{KEY}{}/{}", state.id, snapshot.id);
    cluster.write(Command::Delete { key }).await.map_err(|e| anyhow!("the snapshot could not be taken off the record: {e}"))?;
    let volumes = volumes_of(&snapshot);
    let stores: BTreeSet<String> = volumes.iter().map(|(store, _)| store.clone()).collect();
    locked(cluster, &stores, move || volumes.iter().try_for_each(|(store, volume)| gone(store, volume)))
        .await
        .map_err(|e| anyhow!("the snapshot {} is deleted, and something of it stays on its store until the next snapshot of the machine: {e:#}", snapshot.name))?;
    Ok(snapshot)
}

/// When a machine is deleted: its snapshots go with it, and whatever
/// they left on its stores.
pub async fn remove_all(cluster: &Cluster, state: &VmState) -> Result<()> {
    let all = list(cluster, &state.id).await;
    let mut stores: BTreeSet<String> = lvm::stores_of_state(state).into_iter().collect();
    stores.extend(all.iter().flat_map(volumes_of).map(|(store, _)| store));
    if stores.is_empty() {
        return Ok(());
    }
    let (vm, on) = (state.id.clone(), stores.clone());
    locked(cluster, &stores, move || {
        let (kept, was, new) = (format!("{vm}-snap-"), format!("{vm}-was-"), format!("{vm}-new-"));
        names_on(&on)?.iter().filter(|(_, volume)| volume.starts_with(&kept) || volume.starts_with(&was) || volume.starts_with(&new)).try_for_each(|(store, volume)| gone(store, volume))
    })
    .await
    .map_err(|e| anyhow!("the snapshots of {} could not be removed from its store: {e:#}", state.name))?;
    for snapshot in all {
        let _ = cluster.write(Command::Delete { key: format!("{KEY}{}/{}", state.id, snapshot.id) }).await;
    }
    Ok(())
}

/// What snapshots keep on a store, for whoever is about to remove it.
pub async fn kept_on(cluster: &Cluster, store: &str) -> Vec<String> {
    cluster
        .list(KEY)
        .await
        .into_iter()
        .filter_map(|(_, value)| serde_json::from_value::<Snapshot>(value).ok())
        .filter(|snapshot| volumes_of(snapshot).iter().any(|(on, _)| on == store))
        .map(|snapshot| format!("the snapshot {}", snapshot.name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn why(e: anyhow::Error) -> String {
        format!("{e:#}")
    }

    fn machine(name: &str, disks: &[(&str, &str)]) -> VmState {
        let mut state: VmState = serde_json::from_value(crate::vm::state::tests_support::minimal(name)).unwrap();
        for (id, path) in disks {
            match *id {
                "boot" => state.disk_path = Some(path.to_string()),
                id => state.disks.push(crate::vm::state::ExtraDisk { id: id.into(), path: path.to_string(), size_gib: None, device: true, cache: None, volume: None }),
            }
        }
        state
    }

    #[test]
    fn a_machine_is_here_when_every_disk_is_on_a_lun() {
        let on = machine("a", &[("boot", "/dev/caiman-st-1a2b3c4d/vm-a"), ("data", "/dev/caiman-st-9z9z9z9z/vol-1")]);
        assert!(on_a_lun(&on));
        let disks = disks_of(&on).unwrap();
        assert_eq!(disks.iter().map(|d| (d.id.as_str(), d.store.as_str(), d.volume.as_str())).collect::<Vec<_>>(), [("boot", "st-1a2b3c4d", "vm-a"), ("data", "st-9z9z9z9z", "vol-1")]);
        assert_eq!(kept_as("vm-a", "snap-0011aabb", "boot"), "vm-a-snap-0011aabb-boot");
        // Files alone are not kept here; with one disk of each kind, nowhere yet.
        assert!(!on_a_lun(&machine("b", &[("boot", "/var/lib/caiman/shared/vm-b/disk.img")])));
        for mixed in [machine("c", &[("boot", "/var/lib/caiman/shared/vm-c/disk.img"), ("data", "/dev/caiman-st-1a2b3c4d/vol-1")]), machine("c", &[("boot", "/dev/caiman-st-1a2b3c4d/vm-c"), ("disk-1", "/dev/sdb")])] {
            assert!(on_a_lun(&mixed));
            let refused = why(disks_of(&mixed).unwrap_err());
            assert!(refused.contains("of both kinds"), "{refused}");
        }
    }

    #[test]
    fn what_a_node_that_stopped_half_way_left_is_set_right() {
        let vm = "vm-a";
        let disks = disks_of(&machine("a", &[("boot", "/dev/caiman-st-1/vm-a"), ("data", "/dev/caiman-st-1/vol-1")])).unwrap();
        let known: BTreeSet<String> = ["snap-00000001".to_string()].into();
        let has = |names: &[&str]| -> BTreeSet<(String, String)> { names.iter().map(|n| ("st-1".to_string(), n.to_string())).collect() };
        let one = |n: &str| ("st-1".to_string(), n.to_string());
        let name = |from: &str, to: &str| ("st-1".to_string(), from.to_string(), to.to_string());

        // Nothing left: nothing done, and a snapshot that is known stays.
        assert_eq!(leftovers(vm, &disks, &known, &has(&["vm-a", "vm-a-seed", "vol-1", "vm-a-snap-00000001-boot", "vol-2", "vm-ab-new-boot"])), (vec![], vec![]));
        // A take that never ended, and a copy to go back with that never did.
        assert_eq!(
            leftovers(vm, &disks, &known, &has(&["vm-a", "vol-1", "vm-a-snap-00000001-boot", "vm-a-snap-00000002-boot", "vm-a-new-boot"])),
            (vec![], vec![one("vm-a-new-boot"), one("vm-a-snap-00000002-boot")])
        );
        // Stopped while the disks were set aside: they get their names back.
        assert_eq!(
            leftovers(vm, &disks, &known, &has(&["vm-a-was-boot", "vol-1", "vm-a-new-boot", "vm-a-new-data"])),
            (vec![name("vm-a-was-boot", "vm-a")], vec![one("vm-a-new-boot"), one("vm-a-new-data")])
        );
        assert_eq!(
            leftovers(vm, &disks, &known, &has(&["vm-a-was-boot", "vm-a-was-data", "vm-a-new-boot", "vm-a-new-data"])),
            (vec![name("vm-a-was-boot", "vm-a"), name("vm-a-was-data", "vol-1")], vec![one("vm-a-new-boot"), one("vm-a-new-data")])
        );
        // Stopped while the copies were given their names: the rest follow.
        assert_eq!(
            leftovers(vm, &disks, &known, &has(&["vm-a", "vm-a-was-boot", "vm-a-was-data", "vm-a-new-data"])),
            (vec![name("vm-a-new-data", "vol-1")], vec![one("vm-a-was-boot"), one("vm-a-was-data")])
        );
        // Stopped before the old ones were removed.
        assert_eq!(leftovers(vm, &disks, &known, &has(&["vm-a", "vol-1", "vm-a-was-boot", "vm-a-was-data"])), (vec![], vec![one("vm-a-was-boot"), one("vm-a-was-data")]));
    }

    const M: u64 = 1 << 20;

    fn filled(vg: &std::path::Path, volume: &str, with: u8) {
        let size = std::fs::metadata(vg.join(".lv").join(volume)).unwrap().len() as usize;
        std::fs::write(vg.join(".lv").join(volume), vec![with; size]).unwrap();
    }

    fn holds(vg: &std::path::Path, volume: &str, what: u8) -> bool {
        let all = std::fs::read(vg.join(".lv").join(volume)).unwrap();
        !all.is_empty() && all.iter().all(|b| *b == what)
    }

    /// The whole of it against a stand-in for LVM (`testdata/stand-in-lvm.sh`):
    /// the real one needs the device mapper, which a test has not. Skipped
    /// where /dev cannot be written to.
    #[tokio::test]
    async fn taken_gone_back_to_and_deleted_on_a_store_on_a_lun() {
        use std::os::unix::fs::PermissionsExt;
        let tag = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let store = format!("st-{tag}");
        let vg = std::path::PathBuf::from(format!("/dev/{}", lvm::vg_of(&store)));
        if std::fs::create_dir_all(vg.join(".lv")).is_err() {
            eprintln!("SKIPPED: /dev cannot be written to here, so there is no stand-in volume group");
            return;
        }
        let tools = std::env::temp_dir().join(format!("caiman-lvm-{tag}"));
        std::fs::create_dir_all(&tools).unwrap();
        for tool in ["vgs", "lvs", "lvcreate", "lvchange", "lvrename", "lvremove"] {
            std::fs::write(tools.join(tool), include_str!("testdata/stand-in-lvm.sh")).unwrap();
            std::fs::set_permissions(tools.join(tool), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        *crate::san::STAND_INS.lock().unwrap() = Some(tools.clone());
        std::fs::write(vg.join(".uuid"), "mark-of-the-test\n").unwrap();
        std::fs::write(vg.join(".size"), (40 * M).to_string()).unwrap();

        let dir = std::env::temp_dir().join(format!("caiman-snaplun-{tag}"));
        let cluster = Cluster::start(&dir.join("cluster"), "http://127.0.0.1:1", &"ab".repeat(32)).await.unwrap();
        cluster.found().await.unwrap();
        for _ in 0..100 {
            if cluster.status().has_quorum {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let entry = json!({ "id": store, "name": "on-a-lun", "protocol": "lun", "mark": "mark-of-the-test", "createdAt": Utc::now() });
        cluster.write(Command::Put { key: format!("stores/{store}"), value: entry }).await.unwrap();

        let vm = format!("vm-{tag}");
        let mut state = machine("lun", &[("boot", &lvm::path_of(&store, &vm)), ("data", &lvm::path_of(&store, "vol-1"))]);
        state.id = vm.clone();
        lvm::create_for(&store, &vm, 8 * M).unwrap();
        lvm::create_for(&store, "vol-1", 4 * M).unwrap();
        filled(&vg, &vm, 1);
        filled(&vg, "vol-1", 2);
        let nothing_active = || std::fs::read_dir(&vg).unwrap().flatten().all(|e| e.file_name().to_string_lossy().starts_with('.'));
        let names = || lvm::names(&store).unwrap().into_iter().collect::<BTreeSet<String>>();

        // Taken: a whole copy of each disk, written down in the record.
        let one = take(&cluster, &state, "one", Some(" before ".into()), Some("ana".into())).await.unwrap();
        assert_eq!((one.disks.len(), one.bytes(), one.description.as_deref()), (2, 12 * M, Some("before")));
        assert!(one.disks.iter().all(|d| !d.shared_blocks) && !one.memory);
        assert_eq!(list(&cluster, &vm).await, vec![one.clone()]);
        let (boot_kept, data_kept) = (kept_as(&vm, &one.id, "boot"), kept_as(&vm, &one.id, "data"));
        assert!(holds(&vg, &boot_kept, 1) && holds(&vg, &data_kept, 2));
        assert!(nothing_active(), "nothing is left active");
        assert!(cluster.list("lun/active/").await.is_empty() && cluster.list("lun/lock/").await.is_empty(), "nor claimed, nor locked");
        assert!(why(take(&cluster, &state, "one", None, None).await.unwrap_err()).contains("already has a snapshot called one"));
        assert_eq!(kept_on(&cluster, &store).await, ["the snapshot one"]);

        // The machine goes on and changes, and goes back.
        filled(&vg, &vm, 9);
        filled(&vg, "vol-1", 9);
        state.cpus = 4;
        let back = revert(&cluster, &mut state, "one").await.unwrap();
        assert_eq!((back.id.as_str(), state.cpus), (one.id.as_str(), 1));
        assert!(holds(&vg, &vm, 1) && holds(&vg, "vol-1", 2), "both disks are as they were");
        assert!(holds(&vg, &boot_kept, 1), "and the snapshot is still whole");
        assert_eq!(names(), [vm.clone(), "vol-1".to_string(), boot_kept.clone(), data_kept.clone()].into(), "nothing else is left");
        assert!(nothing_active() && cluster.list("lun/active/").await.is_empty());

        // A disk that is held, as by a running machine: nothing is done.
        lvm::activate(&store, &vm).unwrap();
        let running = lvm::hold_device(&store, &vm).unwrap();
        let refused = why(take(&cluster, &state, "two", None, None).await.unwrap_err());
        assert!(refused.contains("is in use"), "{refused}");
        filled(&vg, "vol-1", 7);
        let refused = why(revert(&cluster, &mut state, "one").await.unwrap_err());
        assert!(refused.contains("is in use"), "{refused}");
        assert!(holds(&vg, "vol-1", 7), "its disks were not touched");
        assert_eq!(names().len(), 4, "and nothing half made stays");
        assert_eq!(list(&cluster, &vm).await.len(), 1);
        drop(running);

        // No room for one more whole copy: said before anything is made.
        take(&cluster, &state, "two", None, None).await.unwrap();
        let refused = why(take(&cluster, &state, "three", None, None).await.unwrap_err());
        assert!(refused.contains("no room on the store on-a-lun") && refused.contains("12 MiB in all"), "{refused}");
        let refused = why(revert(&cluster, &mut state, "two").await.unwrap_err());
        assert!(refused.contains("no room") && refused.contains("going back"), "{refused}");
        assert!(holds(&vg, &vm, 1) && holds(&vg, "vol-1", 7));

        // Deleted: its volumes go, the other snapshot stays.
        delete(&cluster, &state, "two").await.unwrap();
        assert_eq!(names().len(), 4);
        assert_eq!(list(&cluster, &vm).await.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["one"]);

        // A node that stopped while going back, with the first disk set
        // aside: the next thing asked sets it right first.
        lvm::create_for(&store, &new_of(&vm, "boot"), 8 * M).unwrap();
        lvm::create_for(&store, &new_of(&vm, "data"), 4 * M).unwrap();
        lvm::rename(&store, &vm, &was_of(&vm, "boot")).unwrap();
        lvm::create_for(&store, &kept_as(&vm, "snap-0000dead", "boot"), 4 * M).unwrap();
        let again = revert(&cluster, &mut state, "one").await.unwrap();
        assert_eq!(again.id, one.id);
        assert!(holds(&vg, &vm, 1) && holds(&vg, "vol-1", 2));
        assert_eq!(names(), [vm.clone(), "vol-1".to_string(), boot_kept.clone(), data_kept.clone()].into());

        // A disk taken away since cannot be put back.
        let mut fewer = state.clone();
        fewer.disks.clear();
        assert!(why(revert(&cluster, &mut fewer, "one").await.unwrap_err()).contains("no longer has the disk data"));

        // With the machine, everything of its snapshots goes.
        remove_all(&cluster, &state).await.unwrap();
        assert_eq!(names(), [vm.clone(), "vol-1".to_string()].into());
        assert!(list(&cluster, &vm).await.is_empty() && kept_on(&cluster, &store).await.is_empty());

        *crate::san::STAND_INS.lock().unwrap() = None;
        let _ = (std::fs::remove_dir_all(&vg), std::fs::remove_dir_all(&tools), std::fs::remove_dir_all(&dir));
    }
}
