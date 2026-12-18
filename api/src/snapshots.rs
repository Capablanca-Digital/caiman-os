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
//! Not here yet: a running machine, its memory, and a machine with a
//! disk that is a block device (a store on a LUN, or a device of the
//! node). Those are refused with the reason.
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
    Take { name: String, description: Option<String> },
    /// By its id or its name.
    Revert { snapshot: String },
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
    /// Whether it holds the machine's memory. Never, for now.
    #[serde(default)]
    pub memory: bool,
    pub disks: Vec<Kept>,
}

impl Snapshot {
    /// What it holds in all, as the guest counts it.
    pub fn bytes(&self) -> u64 {
        self.disks.iter().map(|d| d.bytes).sum()
    }
}

fn not_now(why: String) -> anyhow::Error {
    Refusal::NotNow(why).into()
}

fn invalid(why: String) -> anyhow::Error {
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
            bail!(not_now(format!("the disk {id} of {} is a block device ({path}), as on a store on a LUN: snapshots there are not built yet", state.name)));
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
    // Nothing about holes here: `cp` takes no --sparse with
    // --reflink=always, and a copy that shares blocks has the same holes.
    match cp(&["--reflink=always"], from, to)? {
        None => return Ok(true),
        // Refused as asked, which is not the file system saying no: left
        // at that, every copy would quietly be a whole one.
        Some(said) if said.contains("--help") => bail!("cp did not take what it was asked: {said}"),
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

fn name_given(name: &str, others: &[Snapshot]) -> Result<String> {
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

/// Remove what a take that never ended left behind.
fn clear_unfinished(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(|name| name.ends_with(".taking")) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Take a snapshot of a machine. It is stopped and not suspended: the
/// caller saw to that, and the hold on each disk keeps it so.
pub fn take(state: &VmState, name: &str, description: Option<String>, by: Option<String>) -> Result<Snapshot> {
    let dir = dir_of(state);
    let others = list_in(&dir);
    let name = name_given(name, &others)?;
    let description = description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
    if description.as_ref().is_some_and(|d| d.chars().count() > DESCRIPTION_AT_MOST) {
        bail!(invalid(format!("a snapshot's description is {DESCRIPTION_AT_MOST} characters at most")));
    }
    if others.len() >= MOST {
        bail!(not_now(format!("{} has {MOST} snapshots already, and a machine keeps no more: delete one first", state.name)));
    }
    let disks = disks_of(state)?;
    // Every disk is held before any is copied: all of them or none.
    let held: Vec<std::fs::File> = disks.iter().map(|(_, path)| hold(path)).collect::<Result<_>>()?;

    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    clear_unfinished(&dir);
    let id = format!("snap-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let (taking, taken) = (dir.join(format!("{id}.taking")), dir.join(&id));
    std::fs::create_dir(&taking).with_context(|| format!("creating {}", taking.display()))?;

    let made = (|| -> Result<Snapshot> {
        let mut kept = Vec::new();
        for (disk, path) in &disks {
            let file = format!("{disk}.img");
            let shared_blocks = copy(Path::new(path), &taking.join(&file))?;
            let bytes = std::fs::metadata(path)?.len();
            kept.push(Kept { id: disk.clone(), path: path.clone(), file, bytes, shared_blocks });
        }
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
            disks: kept,
        };
        std::fs::write(taking.join("meta.json"), serde_json::to_string_pretty(&snapshot)?).context("writing meta.json")?;
        // On the disk before it is called taken.
        for entry in std::fs::read_dir(&taking)?.flatten() {
            std::fs::File::open(entry.path()).and_then(|f| f.sync_all()).with_context(|| format!("putting {} on the disk", entry.path().display()))?;
        }
        std::fs::rename(&taking, &taken).with_context(|| format!("naming {}", taken.display()))?;
        Ok(snapshot)
    })();
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&taking);
    }
    drop(held);
    made
}

/// Put the machine's disks back as a snapshot has them, and its
/// processors and memory. The machine is stopped and not suspended.
/// What `state` becomes is for the caller to write down.
pub fn revert(state: &mut VmState, asked: &str) -> Result<Snapshot> {
    let snapshot = find(state, asked)?;
    let dir = dir_of(state).join(&snapshot.id);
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
    let ready = (|| -> Result<()> {
        for kept in &snapshot.disks {
            let _ = std::fs::remove_file(beside(&kept.path));
            copy(&dir.join(&kept.file), &beside(&kept.path))?;
            std::fs::File::open(beside(&kept.path)).and_then(|f| f.sync_all()).with_context(|| format!("putting {} on the disk", beside(&kept.path).display()))?;
        }
        Ok(())
    })();
    if let Err(e) = ready {
        for kept in &snapshot.disks {
            let _ = std::fs::remove_file(beside(&kept.path));
        }
        return Err(e);
    }
    for kept in &snapshot.disks {
        std::fs::rename(beside(&kept.path), &kept.path).with_context(|| format!("putting {} in place", kept.path))?;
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
    fn a_machine_keeps_so_many_and_no_more() {
        let (state, dir) = machine("many");
        let snapshots = dir.join("snapshots");
        for n in 0..MOST {
            let one = Snapshot { id: format!("snap-{n:08}"), name: format!("s{n}"), description: None, taken_at: Utc::now(), by: None, cpus: 1, mem_mib: 512, disk_size_gib: None, memory: false, disks: vec![] };
            std::fs::create_dir_all(snapshots.join(&one.id)).unwrap();
            std::fs::write(snapshots.join(&one.id).join("meta.json"), serde_json::to_string(&one).unwrap()).unwrap();
        }
        assert!(why(take(&state, "one more", None, None).unwrap_err()).contains("keeps no more"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
