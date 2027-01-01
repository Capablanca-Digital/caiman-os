//! Snapshots: a machine as it was at a moment, kept so that it can be
//! gone back to.
//!
//! A snapshot is of the whole machine: every one of its disks at the same
//! moment, and how many processors and how much memory it had. It is
//! taken while the machine is stopped, so each disk is whole.
//!
//! Disks stay what they are, plain raw files, and a snapshot is a copy of
//! each of them kept beside the machine's first disk, in
//! `snapshots/<snapshot id>/`, with `meta.json` to say what it is. On a
//! store the nodes share it is therefore there for whichever node has
//! the machine, and it goes when the machine is deleted.
//!
//! How much a copy costs is the file system's to say. Where it can share
//! blocks between files (XFS made with reflink, btrfs, NFS 4.2 in front
//! of one of them) the copy is made at once and takes only what later
//! changes. Where it cannot (ext4) the copy is the whole disk, less its
//! holes, and takes as long as that takes. Which of the two happened is
//! noted in the snapshot.
//!
//! Each snapshot stands alone: any can be deleted, and going back to one
//! leaves the others as they are.
//!
//! A running machine can be taken too, where blocks are shared: its
//! monitor stops it for the moment it takes to share each disk's blocks
//! (see `main.rs`, which gives the orders; here are the files). With its
//! memory, the monitor writes the machine out as it does to suspend it,
//! into the snapshot, and going back leaves the machine suspended at
//! that moment: starting it goes on from there.
//!
//! A machine whose disks are on stores on a LUN is kept another way, as
//! a store on a LUN has no files: see [`crate::snapshots_lun`]. One with
//! a disk that is a device of its node is refused, with the reason.
//!
//! Everything here copies files and can take minutes: call it off the
//! threads that serve requests.

use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::registry::Refusal;
use crate::vm::state::VmState;

/// The most snapshots one machine keeps.
pub const MOST: usize = 32;
const NAME_AT_MOST: usize = 64;
const DESCRIPTION_AT_MOST: usize = 500;

/// What is asked about a machine's snapshots, as it travels to its node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Ask {
    List,
    #[serde(rename_all = "camelCase")]
    Take {
        name: String,
        description: Option<String>,
        /// The memory of a running machine too.
        #[serde(default)]
        memory: bool,
    },
    /// By its id or its name.
    #[serde(rename_all = "camelCase")]
    Revert {
        snapshot: String,
        /// Leave the memory a snapshot holds where it is.
        #[serde(default)]
        disks_only: bool,
    },
    Delete { snapshot: String },
}

/// One disk as a snapshot keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    /// "boot", or "disk-1", "disk-2"... as the machine names them.
    pub id: String,
    /// Where the disk it was taken from is.
    pub path: String,
    /// The copy's name in the snapshot's directory.
    pub file: String,
    pub bytes: u64,
    /// Whether the copy shares its blocks with the disk, and so was made
    /// at once and takes only what changes since.
    pub shared_blocks: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// `snap-1a2b3c4d`.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub taken_at: DateTime<Utc>,
    /// Who asked for it, when that is known.
    #[serde(default)]
    pub by: Option<String>,
    pub cpus: u8,
    pub mem_mib: u64,
    #[serde(default)]
    pub disk_size_gib: Option<u64>,
    /// Whether it holds the machine's memory, in the file `memory`.
    #[serde(default)]
    pub memory: bool,
    /// Whether the machine was running when it was taken.
    #[serde(default)]
    pub running: bool,
    /// What the guest saw the machine built of, for one that holds
    /// memory: it goes on only in a machine built the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_as: Option<String>,
    pub disks: Vec<Kept>,
}

/// The file a snapshot keeps the machine's memory in.
pub const MEMORY: &str = "memory";

/// What the guest sees a machine built of, beyond its disks, processors
/// and memory, which a snapshot has by themselves.
pub fn built_as(state: &VmState) -> String {
    let or_usual = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".into());
    // A screen is said only when there is one: a snapshot taken before
    // machines could have one says the same as it always did.
    format!("mac={} net={} network={} disk={} card={} nested={}{}", state.mac, or_usual(&state.net_mode), or_usual(&state.network), or_usual(&state.disk_bus), or_usual(&state.net_model), state.nested_virt, if state.display { " screen=true" } else { "" })
}

impl Snapshot {
    /// What it holds in all, as the guest counts it.
    pub fn bytes(&self) -> u64 {
        self.disks.iter().map(|d| d.bytes).sum()
    }
}

pub(crate) fn not_now(why: String) -> anyhow::Error {
    Refusal::NotNow(why).into()
}

pub(crate) fn invalid(why: String) -> anyhow::Error {
    Refusal::Invalid(why).into()
}

/// Where a machine's snapshots are: beside its first disk, or in what
/// this node keeps of it when it has no disk of its own.
pub fn dir_of(state: &VmState) -> PathBuf {
    let beside = state.disk_path.as_deref().and_then(|disk| Path::new(disk).parent().map(Path::to_path_buf));
    dir_in(&beside.unwrap_or_else(|| VmState::dir(&state.id)))
}

fn dir_in(machine: &Path) -> PathBuf {
    machine.join("snapshots")
}

/// The machine's disks that a snapshot is of: (id, path).
fn disks_of(state: &VmState) -> Result<Vec<(String, String)>> {
    let mut all = Vec::new();
    if let Some(first) = &state.disk_path {
        all.push(("boot".to_string(), first.clone()));
    }
    for disk in &state.disks {
        if disk.device {
            bail!(not_now(format!("{} has the disk {}, which is a block device of its node ({}): a snapshot copies files, and a device is not copied yet", state.name, disk.id, disk.path)));
        }
        all.push((disk.id.clone(), disk.path.clone()));
    }
    if all.is_empty() {
        bail!(not_now(format!("{} has no disk to take a snapshot of", state.name)));
    }
    for (id, path) in &all {
        let found = std::fs::metadata(path).map_err(|e| not_now(format!("the disk {id} of {} ({path}) cannot be looked at: {e}", state.name)))?;
        if found.file_type().is_block_device() {
            bail!(not_now(format!("the disk {id} of {} is a block device ({path}), and a snapshot here copies files", state.name)));
        }
        if !found.is_file() {
            bail!(not_now(format!("the disk {id} of {} ({path}) is not a file", state.name)));
        }
    }
    Ok(all)
}

/// Hold a disk the way a monitor holds it, so that its machine cannot be
/// started while it is being copied. One that is held already is refused.
fn hold(path: &str) -> Result<std::fs::File> {
    // Opened for writing: a shared store only gives an exclusive hold on
    // a file opened so.
    let held = std::fs::OpenOptions::new().read(true).write(true).open(path).with_context(|| format!("opening the disk {path}"))?;
    // A hold let go a moment ago can linger for an instant in a process
    // this one was starting just then (a `cp` of another snapshot, before
    // it becomes `cp`): asked a few times before it is taken for held.
    let mut tries = 0;
    while unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        tries += 1;
        if tries < 5 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            continue;
        }
        bail!(not_now(format!("the disk {path} is in use: its machine is running, or something else is being done with it")));
    }
    Ok(held)
}

/// What is free right now on the file system `dir` is on.
fn free_in(dir: &Path) -> Option<u64> {
    let path = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
    let mut found: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(path.as_ptr(), &mut found) } == 0).then(|| found.f_bavail as u64 * found.f_frsize as u64)
}

/// Run `cp` with `how`; when it fails, what it said.
fn cp(how: &[&str], from: &Path, to: &Path) -> Result<Option<String>> {
    let done = std::process::Command::new("cp").args(how).arg(from).arg(to).output().context("running cp")?;
    if done.status.success() {
        return Ok(None);
    }
    let _ = std::fs::remove_file(to);
    Ok(Some(String::from_utf8_lossy(&done.stderr).trim().to_string()))
}

/// Copy `from` to `to`: sharing blocks where the file system can, and
/// whole where it cannot, if there is room. Says whether blocks are shared.
fn copy(from: &Path, to: &Path) -> Result<bool> {
    copy_as(from, to, false)
}

/// As [`copy`]; with `only_shared`, a file system that cannot share
/// blocks is an error and nothing is copied whole.
fn copy_as(from: &Path, to: &Path, only_shared: bool) -> Result<bool> {
    // Nothing about holes here: `cp` takes no --sparse with
    // --reflink=always, and a copy that shares blocks has the same holes.
    match cp(&["--reflink=always"], from, to)? {
        None => return Ok(true),
        // Refused as asked, which is not the file system saying no: left
        // at that, every copy would quietly be a whole one.
        Some(said) if said.contains("--help") => bail!("cp did not take what it was asked: {said}"),
        Some(_) if only_shared => bail!(not_now(format!(
            "the file system {} is on does not share blocks between files, so a copy of it would take as long as the disk is large, with the machine stopped all that time: shut the machine down and take the snapshot then",
            from.display()
        ))),
        Some(_) => {}
    }
    // What the file holds, without its holes.
    let written = std::fs::metadata(from).with_context(|| format!("looking at {}", from.display()))?.blocks() * 512;
    let into = to.parent().unwrap_or(Path::new("/"));
    if let Some(free) = free_in(into) {
        if free < written {
            bail!(not_now(format!(
                "there is no room for a whole copy of {}: it holds {} MiB and {} has {} MiB free. The file system there does not share blocks between files, so every copy is a whole one",
                from.display(),
                written >> 20,
                into.display(),
                free >> 20
            )));
        }
    }
    if let Some(said) = cp(&["--reflink=never", "--sparse=always"], from, to)? {
        bail!("copying {} to {} failed: {said}", from.display(), to.display());
    }
    Ok(false)
}

fn read(dir: &Path) -> Option<Snapshot> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("meta.json")).ok()?).ok()
}

fn list_in(dir: &Path) -> Vec<Snapshot> {
    let mut all: Vec<Snapshot> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        // One being taken, or left half taken, has another name.
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.starts_with("snap-") && !name.contains('.')))
        .filter_map(|entry| read(&entry.path()))
        .collect();
    all.sort_by(|a, b| a.taken_at.cmp(&b.taken_at).then(a.id.cmp(&b.id)));
    all
}

/// The machine's snapshots, the oldest first.
pub fn list(state: &VmState) -> Vec<Snapshot> {
    list_in(&dir_of(state))
}

/// How many snapshots the machine has, for whoever is about to delete it.
pub fn count(state: &VmState) -> usize {
    list(state).len()
}

fn find(state: &VmState, asked: &str) -> Result<Snapshot> {
    let all = list(state);
    all.iter()
        .find(|s| s.id == asked)
        .or_else(|| all.iter().find(|s| s.name == asked))
        .cloned()
        .ok_or_else(|| invalid(format!("{} has no snapshot called {asked}", state.name)))
}

/// A snapshot's disks as files to copy, for a clone made from it: the
/// one the machine starts from, and the others in their order.
pub fn files_of(state: &VmState, asked: &str) -> Result<(Snapshot, PathBuf, Vec<(Kept, PathBuf)>)> {
    let snapshot = find(state, asked)?;
    let dir = dir_of(state).join(&snapshot.id);
    let boot = snapshot.disks.iter().find(|d| d.id == "boot").map(|d| dir.join(&d.file)).ok_or_else(|| invalid(format!("the snapshot {} holds no disk to start a machine from", snapshot.name)))?;
    let others = snapshot.disks.iter().filter(|d| d.id != "boot").map(|d| (d.clone(), dir.join(&d.file))).collect();
    Ok((snapshot, boot, others))
}

pub(crate) fn name_given(name: &str, others: &[Snapshot]) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > NAME_AT_MOST || name.chars().any(char::is_control) {
        bail!(invalid(format!("a snapshot's name is 1 to {NAME_AT_MOST} characters")));
    }
    if name.starts_with("snap-") {
        bail!(invalid("a snapshot's name does not start with snap-, which is how their ids start".into()));
    }
    if others.iter().any(|s| s.name == name) {
        bail!(invalid(format!("the machine already has a snapshot called {name}")));
    }
    Ok(name.to_string())
}

pub(crate) fn description_given(description: Option<String>) -> Result<Option<String>> {
    let description = description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
    if description.as_ref().is_some_and(|d| d.chars().count() > DESCRIPTION_AT_MOST) {
        bail!(invalid(format!("a snapshot's description is {DESCRIPTION_AT_MOST} characters at most")));
    }
    Ok(description)
}

/// Whether a machine that has `has` snapshots may have one more.
pub(crate) fn one_more(state: &VmState, has: usize) -> Result<()> {
    if has >= MOST {
        bail!(not_now(format!("{} has {MOST} snapshots already, and a machine keeps no more: delete one first", state.name)));
    }
    Ok(())
}

/// Remove what a take that never ended left behind.
fn clear_unfinished(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(|name| name.ends_with(".taking")) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A snapshot being taken: its directory is there, under another name,
/// and nothing is in it yet.
pub struct Taking {
    id: String,
    name: String,
    description: Option<String>,
    disks: Vec<(String, String)>,
    taking: PathBuf,
    taken: PathBuf,
    running: bool,
    /// The hold on each disk of a stopped machine. A running one's
    /// monitor has it.
    held: Vec<std::fs::File>,
}

impl Taking {
    /// Where the monitor is to write the machine's memory.
    pub fn memory_path(&self) -> PathBuf {
        self.taking.join(MEMORY)
    }

    /// Give up: nothing of it is left.
    pub fn abandon(self) {
        let _ = std::fs::remove_dir_all(&self.taking);
    }

    /// Copy every disk and call the snapshot taken. A running machine
    /// has been stopped by its monitor, which goes on holding its disks;
    /// `memory` says its monitor wrote it out to [`Self::memory_path`].
    pub fn finish(self, state: &VmState, by: Option<String>, memory: bool) -> Result<Snapshot> {
        let made = (|| -> Result<Snapshot> {
            let mut kept = Vec::new();
            for (disk, path) in &self.disks {
                if self.running {
                    // What the monitor wrote through the node's cache.
                    std::fs::File::open(path).and_then(|f| f.sync_all()).with_context(|| format!("putting what was written to {path} on the disk"))?;
                }
                let file = format!("{disk}.img");
                let shared_blocks = copy_as(Path::new(path), &self.taking.join(&file), self.running)?;
                let bytes = std::fs::metadata(path)?.len();
                kept.push(Kept { id: disk.clone(), path: path.clone(), file, bytes, shared_blocks });
            }
            if memory && !self.memory_path().is_file() {
                bail!("the monitor said it wrote the machine's memory, and {} is not there", self.memory_path().display());
            }
            let snapshot = Snapshot {
                id: self.id.clone(),
                name: self.name.clone(),
                description: self.description.clone(),
                taken_at: Utc::now(),
                by,
                cpus: state.cpus,
                mem_mib: state.mem_mib,
                disk_size_gib: state.disk_size_gib,
                memory,
                running: self.running,
                built_as: memory.then(|| built_as(state)),
                disks: kept,
            };
            std::fs::write(self.taking.join("meta.json"), serde_json::to_string_pretty(&snapshot)?).context("writing meta.json")?;
            // On the disk before it is called taken.
            for entry in std::fs::read_dir(&self.taking)?.flatten() {
                std::fs::File::open(entry.path()).and_then(|f| f.sync_all()).with_context(|| format!("putting {} on the disk", entry.path().display()))?;
            }
            std::fs::rename(&self.taking, &self.taken).with_context(|| format!("naming {}", self.taken.display()))?;
            Ok(snapshot)
        })();
        if made.is_err() {
            let _ = std::fs::remove_dir_all(&self.taking);
        }
        drop(self.held);
        made
    }
}

/// Whether a file in `dir` can share its blocks with another: tried.
fn shares_blocks(dir: &Path) -> bool {
    let (one, other) = (dir.join(".shares"), dir.join(".shares.b"));
    let shared = std::fs::write(&one, b"caimanos").is_ok() && matches!(cp(&["--reflink=always"], &one, &other), Ok(None));
    let _ = (std::fs::remove_file(&one), std::fs::remove_file(&other));
    shared
}

/// Begin a snapshot of a machine: everything that can be refused is
/// refused here, before a running machine is disturbed. `running` is
/// whether its monitor is; a stopped one is not suspended, as the caller
/// saw to, and the hold on each disk keeps it stopped.
pub fn begin(state: &VmState, name: &str, description: Option<String>, running: bool) -> Result<Taking> {
    let dir = dir_of(state);
    let others = list_in(&dir);
    let name = name_given(name, &others)?;
    let description = description_given(description)?;
    one_more(state, others.len())?;
    let disks = disks_of(state)?;
    // Every disk is held before any is copied: all of them or none.
    let held: Vec<std::fs::File> = if running { Vec::new() } else { disks.iter().map(|(_, path)| hold(path)).collect::<Result<_>>()? };

    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    clear_unfinished(&dir);
    let id = format!("snap-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let (taking, taken) = (dir.join(format!("{id}.taking")), dir.join(&id));
    std::fs::create_dir(&taking).with_context(|| format!("creating {}", taking.display()))?;
    if running && !shares_blocks(&taking) {
        let _ = std::fs::remove_dir_all(&taking);
        bail!(not_now(format!(
            "{} is running, and the file system its disks are on does not share blocks between files: a copy would take as long as its disks are large, with the machine stopped all that time. Shut it down and take the snapshot then",
            state.name
        )));
    }
    Ok(Taking { id, name, description, disks, taking, taken, running, held })
}

/// Take a snapshot of a stopped machine.
pub fn take(state: &VmState, name: &str, description: Option<String>, by: Option<String>) -> Result<Snapshot> {
    begin(state, name, description, false)?.finish(state, by, false)
}

/// Put the machine's disks back as a snapshot has them, and its
/// processors and memory. The machine is stopped and not suspended.
/// What `state` becomes is for the caller to write down.
pub fn revert(state: &mut VmState, asked: &str) -> Result<Snapshot> {
    revert_with(state, asked, None)
}

/// As [`revert`]; with `memory_to`, the memory a snapshot holds is put
/// there too, which is where a suspended machine's is kept: the machine
/// is then a suspended one. For a snapshot that holds none it is nothing.
pub fn revert_with(state: &mut VmState, asked: &str, memory_to: Option<&Path>) -> Result<Snapshot> {
    let snapshot = find(state, asked)?;
    let dir = dir_of(state).join(&snapshot.id);
    let memory_to = memory_to.filter(|_| snapshot.memory);
    if memory_to.is_some() {
        if let Some(then) = snapshot.built_as.as_ref().filter(|then| **then != built_as(state)) {
            bail!(not_now(format!(
                "{} is not built as it was when {} was taken, and what was in its memory would not find the machine it knew (then: {then}; now: {}). Change it back, or go back to its disks alone (--disks-only)",
                state.name,
                snapshot.name,
                built_as(state)
            )));
        }
        if !dir.join(MEMORY).is_file() {
            bail!("the snapshot {} has lost its copy of the machine's memory ({})", snapshot.name, dir.join(MEMORY).display());
        }
    }
    let now = disks_of(state)?;
    // Each disk the snapshot has must still be the machine's, where it was.
    for kept in &snapshot.disks {
        if !now.iter().any(|(id, path)| id == &kept.id && path == &kept.path) {
            bail!(not_now(format!(
                "{} no longer has the disk {} it had when {} was taken ({}), so it cannot be put back as it was",
                state.name, kept.id, snapshot.name, kept.path
            )));
        }
        if !dir.join(&kept.file).is_file() {
            bail!("the snapshot {} has lost its copy of the disk {} ({})", snapshot.name, kept.id, dir.join(&kept.file).display());
        }
    }
    let held: Vec<std::fs::File> = snapshot.disks.iter().map(|kept| hold(&kept.path)).collect::<Result<_>>()?;

    // Every copy is made beside its disk first, and only when all are
    // there does each take its disk's place: a copy that fails leaves the
    // machine as it was.
    let beside = |path: &str| PathBuf::from(format!("{path}.reverting"));
    let memory_beside = memory_to.map(|to| beside(&to.to_string_lossy()));
    let ready = (|| -> Result<()> {
        for kept in &snapshot.disks {
            let _ = std::fs::remove_file(beside(&kept.path));
            copy(&dir.join(&kept.file), &beside(&kept.path))?;
            std::fs::File::open(beside(&kept.path)).and_then(|f| f.sync_all()).with_context(|| format!("putting {} on the disk", beside(&kept.path).display()))?;
        }
        if let Some(to) = &memory_beside {
            let _ = std::fs::remove_file(to);
            copy(&dir.join(MEMORY), to)?;
            std::fs::File::open(to).and_then(|f| f.sync_all()).with_context(|| format!("putting {} on the disk", to.display()))?;
        }
        Ok(())
    })();
    if let Err(e) = ready {
        for kept in &snapshot.disks {
            let _ = std::fs::remove_file(beside(&kept.path));
        }
        if let Some(to) = &memory_beside {
            let _ = std::fs::remove_file(to);
        }
        return Err(e);
    }
    for kept in &snapshot.disks {
        std::fs::rename(beside(&kept.path), &kept.path).with_context(|| format!("putting {} in place", kept.path))?;
        // What was noted as written since a backup was of the disk before.
        crate::changed::forget(Path::new(&kept.path));
    }
    // Last: memory with disks that are not its own must never be there.
    if let (Some(from), Some(to)) = (&memory_beside, memory_to) {
        std::fs::rename(from, to).with_context(|| format!("putting {} in place", to.display()))?;
    }
    drop(held);

    state.cpus = snapshot.cpus;
    state.mem_mib = snapshot.mem_mib;
    if snapshot.disk_size_gib.is_some() {
        state.disk_size_gib = snapshot.disk_size_gib;
    }
    Ok(snapshot)
}

/// Delete one snapshot. The machine and the others are not touched.
pub fn delete(state: &VmState, asked: &str) -> Result<Snapshot> {
    let snapshot = find(state, asked)?;
    let dir = dir_of(state);
    // Out of the list first, so that one half deleted is never shown.
    let (was, going) = (dir.join(&snapshot.id), dir.join(format!("{}.taking", snapshot.id)));
    std::fs::rename(&was, &going).with_context(|| format!("removing {}", was.display()))?;
    std::fs::remove_dir_all(&going).with_context(|| format!("removing {}", going.display()))?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stopped machine with two disks in a directory of its own.
    fn machine(name: &str) -> (VmState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("caiman-snap-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut state: VmState = serde_json::from_value(crate::vm::state::tests_support::minimal(name)).unwrap();
        let (first, second) = (dir.join("disk.img"), dir.join("disk-1.img"));
        std::fs::write(&first, vec![1u8; 70_000]).unwrap();
        std::fs::write(&second, vec![2u8; 30_000]).unwrap();
        state.disk_path = Some(first.to_str().unwrap().into());
        state.disks = vec![crate::vm::state::ExtraDisk { id: "disk-1".into(), path: second.to_str().unwrap().into(), size_gib: None, device: false, cache: None, volume: None }];
        (state, dir)
    }

    fn why(e: anyhow::Error) -> String {
        format!("{e:#}")
    }

    #[test]
    fn every_disk_is_kept_and_put_back_as_it_was() {
        let (mut state, dir) = machine("back");
        let taken = take(&state, "before", Some(" the upgrade ".into()), Some("ana".into())).unwrap();
        assert_eq!(taken.disks.len(), 2);
        assert_eq!(taken.bytes(), 100_000);
        assert_eq!(taken.description.as_deref(), Some("the upgrade"));
        assert_eq!(list(&state), vec![taken.clone()]);

        // The machine goes on and changes: both disks, and its size.
        std::fs::write(dir.join("disk.img"), vec![9u8; 70_000]).unwrap();
        std::fs::write(dir.join("disk-1.img"), vec![9u8; 30_000]).unwrap();
        state.cpus = 4;
        state.mem_mib = 4096;

        let back = revert(&mut state, "before").unwrap();
        assert_eq!(back.id, taken.id);
        assert_eq!(std::fs::read(dir.join("disk.img")).unwrap(), vec![1u8; 70_000]);
        assert_eq!(std::fs::read(dir.join("disk-1.img")).unwrap(), vec![2u8; 30_000]);
        assert_eq!((state.cpus, state.mem_mib), (1, 512));
        assert!(!dir.join("disk.img.reverting").exists());
        // Going back uses nothing up: the snapshot is still there, whole.
        std::fs::write(dir.join("disk.img"), vec![7u8; 70_000]).unwrap();
        revert(&mut state, &taken.id).unwrap();
        assert_eq!(std::fs::read(dir.join("disk.img")).unwrap(), vec![1u8; 70_000]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshots_stand_alone_and_any_can_be_deleted() {
        let (mut state, dir) = machine("alone");
        take(&state, "one", None, None).unwrap();
        std::fs::write(dir.join("disk.img"), vec![5u8; 70_000]).unwrap();
        take(&state, "two", None, None).unwrap();
        assert_eq!(list(&state).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(count(&state), 2);

        delete(&state, "one").unwrap();
        assert_eq!(list(&state).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["two"]);
        std::fs::write(dir.join("disk.img"), vec![0u8; 70_000]).unwrap();
        revert(&mut state, "two").unwrap();
        assert_eq!(std::fs::read(dir.join("disk.img")).unwrap(), vec![5u8; 70_000]);
        assert!(why(delete(&state, "one").unwrap_err()).contains("no snapshot called one"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_name_is_asked_for_once_and_is_not_an_id() {
        let (state, dir) = machine("names");
        take(&state, "one", None, None).unwrap();
        assert!(why(take(&state, " one ", None, None).unwrap_err()).contains("already has a snapshot called one"));
        assert!(why(take(&state, "  ", None, None).unwrap_err()).contains("1 to 64"));
        assert!(why(take(&state, "snap-12345678", None, None).unwrap_err()).contains("does not start with snap-"));
        assert_eq!(count(&state), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_disk_in_use_is_left_alone() {
        let (mut state, dir) = machine("held");
        take(&state, "one", None, None).unwrap();
        // Held as a running machine's monitor holds it.
        let running = hold(dir.join("disk-1.img").to_str().unwrap()).unwrap();
        assert!(why(take(&state, "two", None, None).unwrap_err()).contains("in use"));
        assert!(why(revert(&mut state, "one").unwrap_err()).contains("in use"));
        assert_eq!(count(&state), 1);
        assert!(!dir.join("snapshots").read_dir().unwrap().flatten().any(|e| e.file_name().to_str().unwrap().ends_with(".taking")), "nothing half taken is left");
        drop(running);
        take(&state, "two", None, None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_device_of_the_node_is_refused_with_the_reason() {
        let (mut state, dir) = machine("device");
        state.disks[0].device = true;
        assert!(why(take(&state, "one", None, None).unwrap_err()).contains("block device of its node"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_disk_taken_away_since_cannot_be_put_back() {
        let (mut state, dir) = machine("gone");
        take(&state, "one", None, None).unwrap();
        state.disks.clear();
        let refused = why(revert(&mut state, "one").unwrap_err());
        assert!(refused.contains("no longer has the disk disk-1"), "{refused}");
        assert_eq!(std::fs::read(dir.join("disk.img")).unwrap(), vec![1u8; 70_000], "nothing was touched");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_a_take_that_never_ended_left_is_not_a_snapshot_and_is_cleared() {
        let (state, dir) = machine("half");
        let left = dir.join("snapshots/snap-00000000.taking");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("boot.img"), b"half").unwrap();
        assert!(list(&state).is_empty());
        take(&state, "one", None, None).unwrap();
        assert!(!left.exists());
        assert_eq!(count(&state), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_running_machine_is_taken_only_where_blocks_are_shared() {
        let (state, dir) = machine("running");
        // Held as its monitor holds it, which a running machine's take leaves alone.
        let _monitor = hold(dir.join("disk.img").to_str().unwrap()).unwrap();
        std::fs::create_dir_all(dir.join("snapshots")).unwrap();
        if shares_blocks(&dir.join("snapshots")) {
            let taken = begin(&state, "hot", None, true).unwrap().finish(&state, None, false).unwrap();
            assert!(taken.running && taken.disks.iter().all(|d| d.shared_blocks));
        } else {
            let refused = why(begin(&state, "hot", None, true).err().unwrap());
            assert!(refused.contains("does not share blocks") && refused.contains("Shut it down"), "{refused}");
            assert!(list(&state).is_empty());
            assert!(!dir.join("snapshots").read_dir().unwrap().flatten().any(|e| e.file_name().to_str().unwrap().ends_with(".taking")));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A snapshot with memory, made as a running machine's would be but
    /// with whole copies, which this file system may be all that it gives.
    fn with_memory(state: &VmState) -> Snapshot {
        let mut taking = begin(state, "live", None, false).unwrap();
        std::fs::write(taking.memory_path(), b"what was in memory").unwrap();
        taking.running = false;
        taking.finish(state, None, true).unwrap()
    }

    #[test]
    fn memory_goes_back_with_the_disks_and_only_into_a_machine_built_the_same() {
        let (mut state, dir) = machine("memory");
        let taken = with_memory(&state);
        assert!(taken.memory && taken.built_as.is_some());
        let saved = dir.join("saved");
        std::fs::write(dir.join("disk.img"), vec![9u8; 70_000]).unwrap();

        // Its disks alone: nothing of its memory is put anywhere.
        revert_with(&mut state, "live", None).unwrap();
        assert!(!saved.exists());
        assert_eq!(std::fs::read(dir.join("disk.img")).unwrap(), vec![1u8; 70_000]);

        // With another network card the memory would not know the machine.
        state.net_model = Some("e1000".into());
        std::fs::write(dir.join("disk.img"), vec![9u8; 70_000]).unwrap();
        let refused = why(revert_with(&mut state, "live", Some(&saved)).unwrap_err());
        assert!(refused.contains("not built as it was") && refused.contains("--disks-only"), "{refused}");
        assert_eq!(std::fs::read(dir.join("disk.img")).unwrap(), vec![9u8; 70_000], "nothing was touched");
        assert!(!saved.exists());

        state.net_model = None;
        revert_with(&mut state, "live", Some(&saved)).unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"what was in memory");
        assert_eq!(std::fs::read(dir.join("disk.img")).unwrap(), vec![1u8; 70_000]);
        assert!(dir.join("snapshots").join(&taken.id).join(MEMORY).is_file(), "the snapshot keeps its own");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_snapshot_with_no_memory_puts_none_back() {
        let (mut state, dir) = machine("nomem");
        take(&state, "cold", None, None).unwrap();
        revert_with(&mut state, "cold", Some(&dir.join("saved"))).unwrap();
        assert!(!dir.join("saved").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_machine_keeps_so_many_and_no_more() {
        let (state, dir) = machine("many");
        let snapshots = dir.join("snapshots");
        for n in 0..MOST {
            let one = Snapshot { id: format!("snap-{n:08}"), name: format!("s{n}"), description: None, taken_at: Utc::now(), by: None, cpus: 1, mem_mib: 512, disk_size_gib: None, memory: false, running: false, built_as: None, disks: vec![] };
            std::fs::create_dir_all(snapshots.join(&one.id)).unwrap();
            std::fs::write(snapshots.join(&one.id).join("meta.json"), serde_json::to_string(&one).unwrap()).unwrap();
        }
        assert!(why(take(&state, "one more", None, None).unwrap_err()).contains("keeps no more"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
