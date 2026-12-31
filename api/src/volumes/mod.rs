//! Volumes: disks that exist apart from any one machine.
//!
//! A volume is an entry of the cluster's record, `vol/<id>` (on a node in
//! no cluster, a file of its own: see [`book`]). It has a size, a backend
//! that keeps its data, a node when the backend is one node's, and the
//! machine it is attached to, if any. The guest finds it by its serial,
//! `/dev/disk/by-id/virtio-<serial>`, wherever it is attached.
//!
//! Three backends, which are what there was before, put behind one
//! interface (see [`backend`]): a file on the shared store, a file on a
//! node, and a block device of a node that its administrator made.
//!
//! The disk a machine starts from is not a volume: it stays the machine's.
//! The disks given with `vm disk add` become volumes: their node enters
//! them (see [`enter_what_is_here`]), they keep `disk-N` as their serial so
//! the guest notices nothing, and they go with the machine when it is
//! deleted. A volume made apart is detached and kept when its machine is
//! deleted.
//!
//! Attaching and detaching are done with the machine stopped, by the node
//! that has the machine. Making and deleting a volume of a node are done
//! by that node.

pub mod backend;
pub mod book;
pub mod http;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::vm::state::{ExtraDisk, VmState};

/// Which backend keeps a volume's data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A file on the cluster's shared store: any member can use it.
    Shared,
    /// A file on one node.
    Local,
    /// A block device of one node, made by its administrator.
    Device,
    /// A logical volume of a store on a LUN that every member sees: any
    /// member can use it, one at a time (see [`crate::lvm`]).
    Lun,
    /// Kept on the own disks of two or three nodes at once, in a
    /// replicated store (see [`crate::replicated`]).
    Replicated,
}

impl Kind {
    pub fn parse(text: &str) -> Result<Kind> {
        match text {
            "shared" => Ok(Kind::Shared),
            "local" => Ok(Kind::Local),
            "device" => Ok(Kind::Device),
            "lun" => Ok(Kind::Lun),
            "replicated" => Ok(Kind::Replicated),
            other => bail!("a volume's backend is shared, local, device or replicated, not {other:?}"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Shared => "shared",
            Kind::Local => "local",
            Kind::Device => "device",
            Kind::Lun => "lun",
            Kind::Replicated => "replicated",
        }
    }

    /// Whether the volume is on one node only, which ties its machine there.
    pub fn of_one_node(self) -> bool {
        !matches!(self, Kind::Shared | Kind::Lun | Kind::Replicated)
    }

    /// Whether the machine is given a block device, not a file.
    pub fn is_a_device(self) -> bool {
        matches!(self, Kind::Device | Kind::Lun | Kind::Replicated)
    }
}

/// One volume, as the record keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    /// `vol-1a2b3c4d`.
    pub id: String,
    pub name: String,
    pub backend: Kind,
    /// The member it is on, for a backend of one node. None for a shared
    /// one, and for every volume of a node that is in no cluster.
    #[serde(default)]
    pub node: Option<u64>,
    /// Where its data is: a file, or the device by the name it was given.
    pub path: String,
    pub bytes: u64,
    /// "host" or "direct"; as the backend has it when absent.
    #[serde(default)]
    pub cache: Option<String>,
    /// What the guest finds it by: its id, or `disk-N` for a disk that was
    /// given before volumes existed.
    pub serial: String,
    /// The machine it is attached to.
    #[serde(default)]
    pub attached_to: Option<String>,
    /// Deleted with its machine. True for the disks given with `vm disk add`.
    #[serde(default)]
    pub with_machine: bool,
    pub created_at: DateTime<Utc>,
    /// The tenant it is of, for one that goes with no machine: see
    /// `tenants.rs`. A disk that goes with a machine is of whose the
    /// machine is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

/// A new volume's id.
pub fn fresh_id() -> String {
    format!("vol-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
}

/// The id of the volume a machine's disk given before volumes becomes. The
/// same each time it is worked out, so that a node that stopped half way
/// through entering it finds the entry it made and does not make another.
pub fn id_for_disk(vm: &str, disk: &str) -> String {
    // FNV-1a: small, fixed, and the same on every build.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in vm.bytes().chain(*b"/").chain(disk.bytes()) {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("vol-{hash:08x}")
}

/// Lower-case letters, digits and hyphens, starting with a letter or digit.
pub fn name_refused(name: &str) -> Option<String> {
    let fine = !name.is_empty()
        && name.len() <= 63
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-');
    (!fine).then(|| format!("a volume's name is 1 to 63 lower-case letters, digits and hyphens, not starting with a hyphen: {name:?}"))
}

/// Which backend a disk given before volumes is.
pub fn kind_of_disk(disk: &ExtraDisk, on_the_store: impl Fn(&str) -> bool) -> Kind {
    if disk.device {
        Kind::Device
    } else if on_the_store(&disk.path) {
        Kind::Shared
    } else {
        Kind::Local
    }
}

/// The volume a disk given before volumes becomes: attached to its machine,
/// keeping its serial and path, going with the machine.
pub fn of_disk(vm: &VmState, disk: &ExtraDisk, kind: Kind, node: Option<u64>, bytes: u64) -> Volume {
    Volume {
        id: id_for_disk(&vm.id, &disk.id),
        name: format!("{}-{}", vm.name, disk.id),
        backend: kind,
        node: if kind.of_one_node() { node } else { None },
        path: disk.path.clone(),
        bytes,
        cache: disk.cache.clone(),
        serial: disk.id.clone(),
        attached_to: Some(vm.id.clone()),
        with_machine: true,
        created_at: Utc::now(),
        tenant: None,
    }
}

/// Put `volume` among the disks of `state`, at `path` as its backend
/// connected it. The machine is stopped and not suspended: the caller saw
/// to that. Nothing is saved here.
pub fn plug(state: &mut VmState, volume: &Volume, path: &str) -> Result<()> {
    if state.disk_path.is_some() as usize + state.disks.len() >= crate::disks::MOST {
        bail!("{} has {} disks already, and a machine takes no more", state.name, crate::disks::MOST);
    }
    if state.disks.iter().any(|d| d.volume.as_deref() == Some(&volume.id)) {
        bail!("{} is attached to {} already", volume.name, state.name);
    }
    if state.disks.iter().any(|d| d.id == volume.serial) {
        bail!("{} has a disk the guest knows as {} already, which is what {} is known by", state.name, volume.serial, volume.name);
    }
    if volume.backend.of_one_node() && state.storage.as_deref() == Some("shared") {
        bail!(
            "{} is on the shared store, and with a volume of one node it could no longer be moved or started again elsewhere. Attach a shared volume instead",
            state.name
        );
    }
    // Nothing takes a machine to another of the volume's nodes yet, and
    // nothing keeps it off a node that is not one of them.
    let boot = crate::replicated::boot_of(state);
    if let (Kind::Replicated, Some((_, boot))) = (volume.backend, &boot) {
        // One that starts from a replicated volume runs where that one
        // has its copies, and so must every volume it is given.
        if !crate::replicated::kept_alike(boot, &volume.id) {
            bail!(
                "{} keeps its copies on other nodes than the disk {} starts from, and a machine runs only where all it has is kept. A volume that follows a machine's nodes is not made yet",
                volume.name,
                state.name
            );
        }
    }
    if volume.backend == Kind::Replicated && boot.is_none() && state.storage.as_deref() == Some("shared") {
        bail!(
            "{} is on the shared store and may be started on any node, and {} is kept on some nodes only: for now a replicated volume is attached to a machine whose own disk is on its node",
            state.name,
            volume.name
        );
    }
    state.disks.push(ExtraDisk {
        id: volume.serial.clone(),
        path: path.to_string(),
        size_gib: Some(volume.bytes >> 30).filter(|gib| gib << 30 == volume.bytes),
        device: volume.backend.is_a_device(),
        cache: volume.cache.clone(),
        volume: Some(volume.id.clone()),
    });
    Ok(())
}

/// Take `volume` out of the disks of `state`. Nothing is saved here.
pub fn unplug(state: &mut VmState, volume: &str) -> Result<ExtraDisk> {
    let at = state
        .disks
        .iter()
        .position(|d| d.volume.as_deref() == Some(volume))
        .with_context(|| format!("{} has no volume {volume} attached", state.name))?;
    Ok(state.disks.remove(at))
}

/// The directories that go when a machine is deleted: a volume detached
/// from it must not be left in one of them.
pub fn machine_dirs(vm: &str, shared_dir: &Path) -> [PathBuf; 2] {
    [VmState::dir(vm), shared_dir.join(vm)]
}

/// Where a file volume that lives in a directory of its machine goes when
/// it is detached and kept: beside the other volumes of its backend. None
/// when it is not in a directory of its machine, or is a device.
pub fn way_out(volume: &Volume, dirs: &[PathBuf], volumes_dir: &Path) -> Option<PathBuf> {
    if volume.backend.is_a_device() {
        return None;
    }
    let path = Path::new(&volume.path);
    dirs.iter().any(|dir| path.starts_with(dir)).then(|| volumes_dir.join(format!("{}.img", volume.id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(name: &str) -> VmState {
        let mut state: VmState = serde_json::from_value(crate::vm::state::tests_support::minimal(name)).unwrap();
        state.disk_path = Some(format!("/var/lib/caiman/vms/{}/disk.img", state.id));
        state
    }

    fn volume(kind: Kind) -> Volume {
        Volume {
            id: "vol-0000abcd".into(),
            name: "data".into(),
            backend: kind,
            node: None,
            path: "/var/lib/caiman/volumes/vol-0000abcd.img".into(),
            bytes: 2 << 30,
            cache: None,
            serial: "vol-0000abcd".into(),
            attached_to: None,
            with_machine: false,
            created_at: Utc::now(),
            tenant: None,
        }
    }

    #[test]
    fn names_ids_and_kinds() {
        assert!(name_refused("data-1").is_none());
        for wrong in ["", "Data", "-a", "a_b", "a b", &"a".repeat(64)] {
            assert!(name_refused(wrong).is_some(), "{wrong:?}");
        }
        let id = fresh_id();
        assert!(id.starts_with("vol-") && id.len() == 12, "{id}");
        // Fits the monitor's serial: 1 to 20 ASCII characters.
        assert_eq!(id_for_disk("vm-5badbd24", "disk-1"), id_for_disk("vm-5badbd24", "disk-1"));
        assert_ne!(id_for_disk("vm-5badbd24", "disk-1"), id_for_disk("vm-5badbd24", "disk-2"));
        assert_eq!(id_for_disk("a", "b").len(), 12);
        assert_eq!(Kind::parse("local").unwrap(), Kind::Local);
        assert!(Kind::parse("nfs").is_err());

        let store = |p: &str| p.starts_with("/var/lib/caiman/shared/");
        let disk = |path: &str, device: bool| ExtraDisk { id: "disk-1".into(), path: path.into(), size_gib: None, device, cache: None, volume: None };
        assert_eq!(kind_of_disk(&disk("/dev/vg/data", true), store), Kind::Device);
        assert_eq!(kind_of_disk(&disk("/var/lib/caiman/shared/vm-1/disk-1.img", false), store), Kind::Shared);
        assert_eq!(kind_of_disk(&disk("/var/lib/caiman/vms/vm-1/disk-1.img", false), store), Kind::Local);
    }

    #[test]
    fn a_disk_given_before_keeps_what_the_guest_sees() {
        let mut vm = machine("web");
        let disk = ExtraDisk { id: "disk-2".into(), path: "/var/lib/caiman/vms/x/disk-2.img".into(), size_gib: Some(4), device: false, cache: Some("direct".into()), volume: None };
        vm.disks.push(disk.clone());
        let v = of_disk(&vm, &disk, Kind::Local, Some(7), 4 << 30);
        assert_eq!(v.serial, "disk-2");
        assert_eq!(v.path, disk.path);
        assert_eq!(v.attached_to.as_deref(), Some(vm.id.as_str()));
        assert!(v.with_machine && v.node == Some(7) && v.cache.as_deref() == Some("direct"));
        assert_eq!(v.name, "web-disk-2");
        // A shared one is on no node.
        assert_eq!(of_disk(&vm, &disk, Kind::Shared, Some(7), 1).node, None);
        // What the monitor is told is the same as before it was a volume.
        let before = crate::disks::monitor_args(&vm.disks);
        vm.disks[0].volume = Some(v.id.clone());
        assert_eq!(crate::disks::monitor_args(&vm.disks), before);
    }

    #[test]
    fn plugging_and_unplugging() {
        let mut vm = machine("web");
        let v = volume(Kind::Local);
        plug(&mut vm, &v, &v.path).unwrap();
        assert_eq!(vm.disks.len(), 1);
        let d = &vm.disks[0];
        assert_eq!((d.id.as_str(), d.size_gib, d.device, d.volume.as_deref()), ("vol-0000abcd", Some(2), false, Some("vol-0000abcd")));
        assert_eq!(crate::disks::monitor_args(&vm.disks), ["--disk", &format!("{},serial=vol-0000abcd", v.path)]);
        assert!(plug(&mut vm, &v, &v.path).unwrap_err().to_string().contains("already"));

        // Two volumes the guest would know by one serial.
        let mut other = volume(Kind::Local);
        other.id = "vol-11112222".into();
        other.serial = "vol-0000abcd".into();
        assert!(plug(&mut vm, &other, &other.path).unwrap_err().to_string().contains("knows as"));

        assert_eq!(unplug(&mut vm, "vol-0000abcd").unwrap().path, v.path);
        assert!(vm.disks.is_empty());
        assert!(unplug(&mut vm, "vol-0000abcd").is_err());

        // A machine of the shared store takes only shared volumes.
        vm.storage = Some("shared".into());
        assert!(plug(&mut vm, &volume(Kind::Device), "/dev/vg/x").unwrap_err().to_string().contains("shared store"));
        assert!(plug(&mut vm, &volume(Kind::Local), &v.path).is_err());
        plug(&mut vm, &volume(Kind::Shared), "/var/lib/caiman/shared/volumes/vol-0000abcd.img").unwrap();

        // No more than the monitor takes.
        let mut full = machine("full");
        for n in 1..crate::disks::MOST {
            let mut v = volume(Kind::Local);
            v.id = format!("vol-{n:08}");
            v.serial = v.id.clone();
            plug(&mut full, &v, &v.path).unwrap();
        }
        let mut last = volume(Kind::Local);
        last.id = "vol-last0000".into();
        last.serial = last.id.clone();
        assert!(plug(&mut full, &last, &last.path).unwrap_err().to_string().contains("takes no more"));
    }

    #[test]
    fn a_volume_kept_leaves_the_directories_of_its_machine() {
        let shared = Path::new("/var/lib/caiman/shared");
        let dirs = machine_dirs("vm-1", shared);
        let mut v = volume(Kind::Shared);
        v.path = "/var/lib/caiman/shared/vm-1/disk-1.img".into();
        assert_eq!(way_out(&v, &dirs, &shared.join("volumes")), Some(shared.join("volumes/vol-0000abcd.img")));
        v.backend = Kind::Local;
        v.path = "/var/lib/caiman/vms/vm-1/disk-1.img".into();
        assert_eq!(way_out(&v, &dirs, Path::new("/var/lib/caiman/volumes")), Some(PathBuf::from("/var/lib/caiman/volumes/vol-0000abcd.img")));
        // Already apart, or a device: stays where it is.
        v.path = "/var/lib/caiman/volumes/vol-0000abcd.img".into();
        assert_eq!(way_out(&v, &dirs, Path::new("/var/lib/caiman/volumes")), None);
        v.backend = Kind::Device;
        v.path = "/var/lib/caiman/vms/vm-1/odd".into();
        assert_eq!(way_out(&v, &dirs, Path::new("/x")), None);
        // Not fooled by a machine whose id begins the same.
        v.backend = Kind::Local;
        v.path = "/var/lib/caiman/vms/vm-10/disk-1.img".into();
        assert_eq!(way_out(&v, &dirs, Path::new("/x")), None);
    }
}
