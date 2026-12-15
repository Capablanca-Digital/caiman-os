//! The disks of a machine beyond the one it starts from.
//!
//! A machine can be given more disks while it is stopped: a new empty
//! file beside its first disk (on the node, or on the shared store if
//! that is where the machine is), or a block device of the node that the
//! administrator made, such as an LVM volume.
//!
//! A device of the node pins the machine to the node, so only a machine
//! whose first disk is on the node takes one: one of the shared store
//! would stop being movable and recoverable without anyone having said so.
//!
//! This is the plain start of volumes: a disk here belongs to one
//! machine, is made with it and goes with it.

use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::vm::state::{ExtraDisk, VmState};

/// With the one it starts from. The monitor takes no more.
pub const MOST: usize = 8;
const LARGEST_GIB: u64 = 65_536;

/// What is asked about a machine's disks, as it travels to its node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Ask {
    List,
    #[serde(rename_all = "camelCase")]
    Add {
        /// A new empty file of this size, beside the machine's first disk.
        size_gib: Option<u64>,
        /// Or a block device of the node, by its path.
        device: Option<String>,
        /// "host" or "direct"; as the kind of disk has it when absent.
        cache: Option<String>,
    },
    Remove {
        disk: String,
    },
}

/// A disk as it is shown.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    pub id: String,
    pub path: String,
    /// "file" or "device".
    pub kind: &'static str,
    pub bytes: Option<u64>,
    pub cache: String,
    /// Whether the machine starts from it.
    pub boot: bool,
}

pub fn list(state: &VmState) -> Vec<Shown> {
    let first = state.disk_path.iter().map(|path| Shown {
        id: "boot".into(),
        path: path.clone(),
        kind: "file",
        // A machine on a store on a LUN starts from a logical volume, which
        // is there only while it is active on this node: when it is not,
        // what the machine was made with is what there is to say.
        bytes: size_of(Path::new(path), false).or_else(|| state.disk_size_gib.map(|gib| gib << 30)),
        cache: "host".into(),
        boot: true,
    });
    let more = state.disks.iter().map(|d| Shown {
        id: d.id.clone(),
        path: d.path.clone(),
        kind: if d.device { "device" } else { "file" },
        bytes: size_of(Path::new(&d.path), d.device),
        cache: d.cache.clone().unwrap_or_else(|| if d.device { "direct" } else { "host" }.into()),
        boot: false,
    });
    first.chain(more).collect()
}

pub(crate) fn size_of(path: &Path, device: bool) -> Option<u64> {
    if !device {
        use std::os::unix::fs::FileTypeExt;
        let found = std::fs::metadata(path).ok()?;
        // What is given as a file may be a logical volume: the length of
        // a block device is not in its metadata.
        if !found.file_type().is_block_device() {
            return Some(found.len());
        }
    }
    // A block device's size is in /sys, in sectors of 512 bytes.
    let name = std::fs::canonicalize(path).ok()?.file_name()?.to_str()?.to_string();
    let sectors: u64 = std::fs::read_to_string(format!("/sys/class/block/{name}/size")).ok()?.trim().parse().ok()?;
    Some(sectors * 512)
}

/// What the monitor is told for each of them: `--disk` and its value.
pub fn monitor_args(disks: &[ExtraDisk]) -> Vec<String> {
    disks
        .iter()
        .flat_map(|d| {
            let cache = d.cache.as_ref().map(|c| format!(",cache={c}")).unwrap_or_default();
            ["--disk".to_string(), format!("{}{cache},serial={}", d.path, d.id)]
        })
        .collect()
}

/// The first of disk-1, disk-2... that the machine does not have.
fn next_id(disks: &[ExtraDisk]) -> String {
    (1..).map(|n| format!("disk-{n}")).find(|id| disks.iter().all(|d| &d.id != id)).expect("a number not taken")
}

fn cache_given(cache: Option<String>) -> Result<Option<String>> {
    match cache.as_deref() {
        None | Some("host") | Some("direct") => Ok(cache),
        Some(other) => bail!("cache is host or direct, not {other}"),
    }
}

/// Give `state` one more disk. The machine is stopped and not suspended:
/// the caller saw to that. Nothing is saved here.
pub fn add(state: &mut VmState, size_gib: Option<u64>, device: Option<String>, cache: Option<String>, others: &[VmState]) -> Result<ExtraDisk> {
    let cache = cache_given(cache)?;
    if state.disk_path.is_some() as usize + state.disks.len() >= MOST {
        bail!("{} has {MOST} disks already, and a machine takes no more", state.name);
    }
    let id = next_id(&state.disks);
    let disk = match (size_gib, device) {
        (Some(gib), None) => {
            if !(1..=LARGEST_GIB).contains(&gib) {
                bail!("sizeGib must be between 1 and {LARGEST_GIB}");
            }
            let dir = match &state.disk_path {
                Some(first) => Path::new(first).parent().map(Path::to_path_buf).context("the machine's first disk has no directory")?,
                None => VmState::dir(&state.id),
            };
            let path = dir.join(format!("{id}.img"));
            create_empty(&path, gib)?;
            ExtraDisk { id, path: path.to_string_lossy().into_owned(), size_gib: Some(gib), device: false, cache, volume: None }
        }
        (None, Some(device)) => {
            if state.storage.as_deref() == Some("shared") {
                bail!("{} is on the shared store, and with a device of this node it could no longer be moved or started again elsewhere. Give it a disk by size instead", state.name);
            }
            // Kept by the name it was given with, which is the one that
            // stays (/dev/vg/data); what it resolves to today (/dev/dm-3)
            // may be another device after the node restarts. Compared
            // by what each resolves to now.
            let real = usable_device(&device)?;
            let same = |d: &ExtraDisk| d.device && std::fs::canonicalize(&d.path).is_ok_and(|p| p == real);
            if let Some(other) = others.iter().find(|o| o.id != state.id && o.disks.iter().any(same)) {
                bail!("{device} is a disk of {} already", other.name);
            }
            if state.disks.iter().any(same) {
                bail!("{device} is a disk of {} already", state.name);
            }
            ExtraDisk { id, path: device, size_gib: None, device: true, cache, volume: None }
        }
        _ => bail!("give sizeGib, for a new disk, or device, for a block device of the node: one of the two"),
    };
    state.disks.push(disk.clone());
    Ok(disk)
}

/// Take a disk away from `state`. A file made for the machine is deleted;
/// a device of the node is left exactly as it is.
pub fn remove(state: &mut VmState, id: &str) -> Result<ExtraDisk> {
    if id == "boot" {
        bail!("the disk a machine starts from cannot be taken away");
    }
    let at = state.disks.iter().position(|d| d.id == id).with_context(|| format!("{} has no disk {id}", state.name))?;
    let disk = state.disks.remove(at);
    if !disk.device {
        match std::fs::remove_file(&disk.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                state.disks.insert(at, disk.clone());
                return Err(e).with_context(|| format!("deleting {}", disk.path));
            }
        }
    }
    Ok(disk)
}

/// An empty file of `gib`, taking no room until it is written. Refused
/// when the file system could never hold it.
pub(crate) fn create_empty(path: &Path, gib: u64) -> Result<()> {
    let dir = path.parent().context("no directory to put the disk in")?;
    if let Some(free) = free_bytes(dir) {
        if gib << 30 > free {
            bail!("{gib} GiB were asked for and {} has {} GiB free", dir.display(), free >> 30);
        }
    }
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path).with_context(|| format!("creating {}", path.display()))?;
    if let Err(e) = file.set_len(gib << 30) {
        let _ = std::fs::remove_file(path);
        return Err(e).with_context(|| format!("giving {} its size", path.display()));
    }
    Ok(())
}

fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some(stat.f_bavail as u64 * stat.f_frsize as u64)
}

/// The device at `asked`, by its real name, if a machine may have it: a
/// block device that nothing on the node is using. A mounted file system,
/// a disk with a partition in use and a physical volume of an active
/// volume group are all "in use" to the kernel, which is who is asked.
pub(crate) fn usable_device(asked: &str) -> Result<PathBuf> {
    if !asked.starts_with("/dev/") || asked.contains(',') {
        bail!("a device is given by its path under /dev, without commas: {asked:?}");
    }
    let path = std::fs::canonicalize(asked).with_context(|| format!("{asked} is not on this node"))?;
    if !std::fs::metadata(&path).with_context(|| format!("looking at {asked}"))?.file_type().is_block_device() {
        bail!("{asked} is not a block device");
    }
    match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_EXCL).open(&path) {
        Ok(_) => Ok(path),
        Err(e) if e.raw_os_error() == Some(libc::EBUSY) => bail!("{asked} is in use on this node (mounted, or part of something that is): a machine writing to it would destroy what is there"),
        Err(e) => Err(e).with_context(|| format!("opening {asked}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(name: &str, dir: &Path) -> VmState {
        let mut state: VmState = serde_json::from_value(crate::vm::state::tests_support::minimal(name)).unwrap();
        std::fs::create_dir_all(dir).unwrap();
        let first = dir.join("disk.img");
        std::fs::write(&first, b"boot").unwrap();
        state.disk_path = Some(first.to_string_lossy().into_owned());
        state
    }

    fn scratch(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("caiman-disks-{}-{tag}", std::process::id()))
    }

    #[test]
    fn a_new_disk_is_an_empty_file_beside_the_first_and_goes_when_removed() {
        let dir = scratch("file");
        let mut vm = machine("a", &dir);
        let one = add(&mut vm, Some(1), None, None, &[]).unwrap();
        assert_eq!(one.id, "disk-1");
        assert_eq!(Path::new(&one.path), dir.join("disk-1.img"));
        assert_eq!(std::fs::metadata(&one.path).unwrap().len(), 1 << 30);
        let two = add(&mut vm, Some(2), None, Some("direct".into()), &[]).unwrap();
        assert_eq!(two.id, "disk-2");

        assert_eq!(monitor_args(&vm.disks), ["--disk", &format!("{},serial=disk-1", one.path), "--disk", &format!("{},cache=direct,serial=disk-2", two.path)]);
        let shown = list(&vm);
        assert_eq!(shown.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["boot", "disk-1", "disk-2"]);
        assert!(shown[0].boot && shown[2].cache == "direct" && shown[1].bytes == Some(1 << 30));

        // The number of a disk that went is given again; the others keep theirs.
        remove(&mut vm, "disk-1").unwrap();
        assert!(!Path::new(&one.path).exists());
        assert_eq!(add(&mut vm, Some(1), None, None, &[]).unwrap().id, "disk-1");
        assert!(remove(&mut vm, "boot").is_err() && remove(&mut vm, "disk-9").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_cannot_be_a_disk_is_refused_with_the_reason() {
        let dir = scratch("refused");
        let mut vm = machine("a", &dir);
        let said = |r: Result<ExtraDisk>| r.unwrap_err().to_string();
        assert!(said(add(&mut vm, None, None, None, &[])).contains("one of the two"));
        assert!(said(add(&mut vm, Some(1), Some("/dev/null".into()), None, &[])).contains("one of the two"));
        assert!(said(add(&mut vm, Some(0), None, None, &[])).contains("between 1 and"));
        assert!(said(add(&mut vm, Some(1), None, Some("fast".into()), &[])).contains("host or direct"));
        assert!(said(add(&mut vm, None, Some("/etc/passwd".into()), None, &[])).contains("under /dev"));
        assert!(said(add(&mut vm, None, Some("/dev/null".into()), None, &[])).contains("not a block device"));
        assert!(said(add(&mut vm, None, Some("/dev/no-such-device".into()), None, &[])).contains("not on this node"));
        // More than the file system could ever hold.
        assert!(said(add(&mut vm, Some(LARGEST_GIB), None, None, &[])).contains("GiB free"));
        assert!(vm.disks.is_empty() && std::fs::read_dir(&dir).unwrap().count() == 1, "nothing was left behind");

        vm.storage = Some("shared".into());
        assert!(said(add(&mut vm, None, Some("/dev/null".into()), None, &[])).contains("shared store"));
        vm.storage = None;

        for _ in 1..MOST {
            add(&mut vm, Some(1), None, None, &[]).unwrap();
        }
        assert!(said(add(&mut vm, Some(1), None, None, &[])).contains("takes no more"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
