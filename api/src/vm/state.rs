//! vm/state.rs -- VM state persisted to /var/lib/caiman/vms/{id}/state.json

use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use chrono::{DateTime, Utc};
use anyhow::{Context, Result};

pub const STATE_DIR: &str = "/var/lib/caiman/vms";
pub const BASE_IMAGES_DIR: &str = "/var/lib/caiman/base-images";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VmStatus {
    Active,
    Stopped,
    Booting,
    Migrating,
    Error,
    ShutOff,
}

impl std::fmt::Display for VmStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VmStatus::Active    => write!(f, "ACTIVE"),
            VmStatus::Stopped   => write!(f, "STOPPED"),
            VmStatus::Booting   => write!(f, "BOOTING"),
            VmStatus::Migrating => write!(f, "MIGRATING"),
            VmStatus::Error     => write!(f, "ERROR"),
            VmStatus::ShutOff   => write!(f, "SHUT_OFF"),
        }
    }
}

/// A disk of a machine beyond the one it starts from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraDisk {
    /// "disk-1", "disk-2"...: also the serial the guest finds it by.
    pub id: String,
    pub path: String,
    pub size_gib: Option<u64>,
    /// A block device of the node, which is never made or deleted here.
    #[serde(default)]
    pub device: bool,
    /// "host" or "direct"; as the kind of disk has it when absent.
    #[serde(default)]
    pub cache: Option<String>,
    /// The volume it is, once it is one (see volumes/). Absent in disks
    /// given before volumes existed, until their node enters them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
}

/// A network card of a machine beyond its first one. It is on a network
/// of the site: the internal network is the first card's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraNic {
    /// 1 to 7: its place among the machine's cards, the first being 0.
    /// It does not change when another card is taken away, so that the
    /// guest finds each card where it was.
    pub n: u8,
    pub mac: String,
    /// The network of the site it is on, by name.
    pub network: String,
    /// A fixed address on it; without one the guest asks the site's DHCP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    /// How fast it may go, when it is held to something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<crate::limits::Limit>,
    /// Where what it carries is copied to, when it is mirrored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<crate::mirrors::Mirror>,
    /// The networks it carries with their VLAN tags, when it is a trunk.
    /// `network` is then the one it carries without a tag, or empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk: Option<Trunk>,
}

/// A card that carries several networks of the site at once, each with
/// its VLAN tag, for a machine that routes or filters between them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trunk {
    /// The networks whose frames reach the machine tagged.
    pub networks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmState {
    // Identity
    pub id:              String,
    pub uuid:            String,
    pub name:            String,
    pub status:          VmStatus,

    // Runtime
    pub pid:             Option<u32>,
    pub power_state:     String,
    pub task_state:      Option<String>,

    // Compute
    pub cpus:            u8,
    pub mem_mib:         u64,
    pub flavor:          Option<String>,

    // Storage
    pub base_image:      Option<String>,
    pub disk_path:       Option<String>,
    pub disk_size_gib:   Option<u64>,
    /// "shared" when the disk is on the cluster's shared store; otherwise
    /// it is on this node.
    #[serde(default)]
    pub storage:         Option<String>,
    /// Why the machine was left stopped, when the node gave up on it.
    #[serde(default)]
    pub fault:           Option<String>,
    pub volumes:         Vec<String>,
    /// Its disks beyond the first, in the order the guest was given them.
    #[serde(default)]
    pub disks:           Vec<ExtraDisk>,

    // Network
    pub ip:              Option<String>,
    pub mac:             String,
    pub uplink:          String,
    pub tap:             Option<String>,
    pub net_mode:        Option<String>,
    /// The external network it is on; none for its node's own, behind NAT.
    #[serde(default)]
    pub network:         Option<String>,
    /// That network's VLAN when the machine was put on it.
    #[serde(default)]
    pub vlan:            Option<u16>,
    /// Its network cards beyond the first, in the order the guest was
    /// given them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nics:            Vec<ExtraNic>,
    /// How fast its first card may go, when it is held to something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit:           Option<crate::limits::Limit>,
    /// Where what its first card carries is copied to, when mirrored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror:          Option<crate::mirrors::Mirror>,

    // Host
    pub node_name:       String,
    /// caiman-vmm
    pub hypervisor:      String,
    pub zone: String,
    pub autostart:       bool,
    /// The guest may run virtual machines of its own.
    #[serde(default)]
    pub nested_virt:     bool,
    /// It has a screen: a graphics card its firmware and system draw on.
    #[serde(default)]
    pub display:         bool,
    /// The time zone whose wall clock the clock on its board shows, by
    /// its tz database name; none for UTC, which is written "utc" so that
    /// whoever reads a machine is told either way.
    #[serde(default, with = "clock_word")]
    pub clock:           Option<String>,

    // Console
    pub pty:             Option<String>,
    pub console_log:     Option<String>,

    // Metadata
    pub kernel:          String,
    pub initrd:          Option<String>,
    /// Firmware image; when set the VM boots from its own disk and `kernel`,
    /// `initrd` and the kernel command line are not used.
    #[serde(default)]
    pub firmware:        Option<String>,
    /// How the guest sees its disk: `None` (virtio-blk) or "nvme".
    #[serde(default)]
    pub disk_bus:        Option<String>,
    /// The network card the guest sees: `None` (virtio-net) or "e1000".
    #[serde(default)]
    pub net_model:       Option<String>,
    pub labels:          std::collections::HashMap<String, String>,
    /// The tenant it was made for: see `tenants.rs`. The cluster's record
    /// is what says whose a machine is; this is what the record is given
    /// when the machine is entered in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant:          Option<String>,
    pub project_id:      Option<String>,
    pub user_id:         Option<String>,
    pub security_groups: Vec<String>,

    // Timestamps
    pub created_at:      DateTime<Utc>,
    pub started_at:      Option<DateTime<Utc>>,
    pub launched_at:     Option<DateTime<Utc>>,
    pub terminated_at:   Option<DateTime<Utc>>,

    // Live metrics
    #[serde(default)]
    pub cpu_usage_pct:   f64,
    #[serde(default)]
    pub mem_used_mib:    u64,
    #[serde(default)]
    pub net_rx_mbps:     f64,
    #[serde(default)]
    pub net_tx_mbps:     f64,
    #[serde(default)]
    pub uptime_secs:     u64,

    /// What the file says that this version does not know: fields a newer
    /// version wrote. They are kept and written back as they came, so
    /// that a node still on an older version does not lose them for the
    /// machine by rewriting its state.
    #[serde(flatten)]
    pub unknown:         std::collections::BTreeMap<String, serde_json::Value>,
}

/// `comm` is what `/proc/<pid>/comm` holds, if the process exists.
fn is_monitor(comm: Option<&str>) -> bool {
    comm.is_some_and(|name| name.trim() == "caiman-vmm")
}

impl VmState {
    pub fn dir(id: &str) -> PathBuf {
        PathBuf::from(STATE_DIR).join(id)
    }

    fn path(id: &str) -> PathBuf {
        Self::dir(id).join("state.json")
    }

    pub fn save(&self) -> Result<()> {
        let dir = Self::dir(&self.id);
        std::fs::create_dir_all(&dir)?;
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(Self::path(&self.id), json)
            .with_context(|| format!("writing state for {}", self.id))
    }

    /// Write down a change to a machine this node already keeps. Unlike
    /// `save` it never makes the machine's directory: a machine deleted
    /// in the meantime is not brought back as a directory with nothing
    /// but this file in it.
    pub fn update(&self) -> Result<()> {
        Self::update_in(&Self::dir(&self.id), self)
    }

    fn update_in(dir: &Path, state: &Self) -> Result<()> {
        let json = serde_json::to_string_pretty(state)?;
        std::fs::write(dir.join("state.json"), json)
            .with_context(|| format!("writing state for {}", state.id))
    }

    pub fn load(id: &str) -> Result<Self> {
        let data = std::fs::read_to_string(Self::path(id))
            .with_context(|| format!("reading state for {id}"))?;
        serde_json::from_str(&data)
            .with_context(|| format!("parsing state for {id}"))
    }

    /// Remove a machine for good: what this node keeps of it, and its disk
    /// on the shared store if it has one.
    pub fn delete(id: &str) -> Result<()> {
        // Which store it is on is told by its disk, read before what this
        // node keeps of it goes. No other store is looked at: one that
        // stopped answering would hold this up for nothing.
        let store = Self::load(id).ok().and_then(|s| crate::stores::of_machine(s.disk_path.as_deref())).unwrap_or_else(|| crate::stores::DEFAULT.to_string());
        // The disk first, and what this node keeps of the machine only once
        // that is gone: if it cannot be removed the machine is still whole
        // here, and can be deleted again.
        let shared = crate::stores::dir_of(&store).join(id);
        Self::remove_dir(&shared).with_context(|| format!("removing {}", shared.display()))?;
        Self::forget_here(id)
    }

    /// Remove what this node keeps of a machine and leave its disk on the
    /// shared store alone: the machine goes on living on another node.
    pub fn forget_here(id: &str) -> Result<()> {
        let dir = Self::dir(id);
        Self::remove_dir(&dir).with_context(|| format!("removing {}", dir.display()))
    }

    /// Remove a machine's directory, with what a process that was killed a
    /// moment ago may still be doing in it: a file it writes while the
    /// directory is being emptied, or one NFS renames because it is still
    /// open, leaves it "not empty". Tried again for ten seconds.
    fn remove_dir(dir: &Path) -> std::io::Result<()> {
        let mut tries = 0;
        while dir.exists() {
            match std::fs::remove_dir_all(dir) {
                Ok(()) => break,
                Err(e) if tries < 20 && matches!(e.raw_os_error(), Some(libc::ENOTEMPTY) | Some(libc::EBUSY)) => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn list_all() -> Vec<Self> {
        let dir = Path::new(STATE_DIR);
        if !dir.exists() { return vec![]; }
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| {
                let id = e.file_name().to_str()?.to_string();
                match Self::load(&id) {
                    Ok(mut v) => { v.reconcile(); Some(v) }
                    Err(e) => { eprintln!("[VmState] failed to load {id}: {e}"); None }
                }
            })
            .collect()
    }

    /// Whether the machine's monitor is running. A process with the noted
    /// number is not enough: after a reboot of the node that number belongs
    /// to something else, and the machine would be taken for running.
    pub fn is_alive(&self) -> bool {
        match self.pid {
            None => false,
            Some(pid) => is_monitor(std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().as_deref()),
        }
    }

    pub fn reconcile(&mut self) {
        if self.status == VmStatus::Active && !self.is_alive() {
            self.status = VmStatus::ShutOff;
            self.power_state = "Stopped".to_string();
            self.terminated_at = Some(Utc::now());
            let _ = self.update();
        }
        // What it uses now is never kept on disk: it is read each time.
        crate::usage::fill(self);
        crate::traffic::fill(self);
    }

    /// Grow a disk image to `gib` GiB. Never shrinks: an image already that
    /// large is left alone. The guest sees a larger disk and its first boot
    /// extends the file system into it (cloud images do so by themselves).
    pub fn grow_disk(path: &str, gib: u64) -> Result<()> {
        let wanted = gib.checked_mul(1 << 30).context("disk size out of range")?;
        let file = std::fs::OpenOptions::new().write(true).open(path)
            .with_context(|| format!("opening disk {path}"))?;
        if file.metadata()?.len() < wanted {
            file.set_len(wanted).with_context(|| format!("growing disk {path} to {gib} GiB"))?;
            // What was noted of it as written was of a smaller disk.
            crate::changed::forget(std::path::Path::new(path));
        }
        Ok(())
    }

    /// Copy another machine's disk into `dir`, for a clone. The source is
    /// held for the length of the copy the way a monitor holds it, so it
    /// cannot be started halfway through; one that is running is refused.
    pub fn copy_disk_in(dir: &Path, source: &str) -> Result<String> {
        Self::copy_disk_as(dir, source, "disk.img")
    }

    /// As [`copy_disk_in`], under the name `called`: a clone's other disks.
    pub fn copy_disk_as(dir: &Path, source: &str, called: &str) -> Result<String> {
        use std::os::unix::io::AsRawFd;
        // Opened for writing: a shared store only gives an exclusive hold
        // on a file opened so.
        let held = std::fs::OpenOptions::new().read(true).write(true).open(source)
            .with_context(|| format!("opening the disk to copy, {source}"))?;
        if unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            anyhow::bail!("the disk to copy is in use: stop its machine first");
        }
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let disk_path = dir.join(called);
        let status = std::process::Command::new("cp")
            .args(["--reflink=auto", "--sparse=always", source, disk_path.to_str().unwrap()])
            .status()
            .context("running cp")?;
        if !status.success() {
            let _ = std::fs::remove_file(&disk_path);
            anyhow::bail!("copying {source} failed ({status})");
        }
        drop(held);
        Ok(disk_path.to_str().unwrap().to_string())
    }

    /// Move into `dir`, as `called`, a disk that was written out for
    /// this machine and is nobody else's: a restored backup's. Copied
    /// instead where it was written on another file system.
    pub fn take_disk_as(dir: &Path, source: &str, called: &str) -> Result<String> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let disk_path = dir.join(called);
        if std::fs::rename(source, &disk_path).is_err() {
            return Self::copy_disk_as(dir, source, called);
        }
        Ok(disk_path.to_str().unwrap().to_string())
    }

    /// Create VM directory and clone base image
    pub fn create_disk(id: &str, base_image: &str) -> Result<String> {
        Self::create_disk_in(&Self::dir(id), base_image)
    }

    /// Clone a base image into `dir`: the machine's own directory on this
    /// node, or its directory on the shared store.
    pub fn create_disk_in(dir: &Path, base_image: &str) -> Result<String> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let disk_path = dir.join("disk.img");
        // The one on the shared store, if the cluster has it there.
        let base = crate::images::file_of(base_image);

        // Try reflink (CoW) first, fall back to copy
        let status = std::process::Command::new("cp")
            // Holes instead of zeros: a base image is mostly empty, and on a
            // shared store every block written crosses the network.
            .args(["--reflink=auto", "--sparse=always", base.to_str().unwrap(), disk_path.to_str().unwrap()])
            .status();

        match status {
            Ok(s) if s.success() => Ok(disk_path.to_str().unwrap().to_string()),
            _ => {
                // Fallback: regular copy
                std::fs::copy(&base, &disk_path)
                    .with_context(|| format!("copying base image {base_image}"))?;
                Ok(disk_path.to_str().unwrap().to_string())
            }
        }
    }
}

#[cfg(test)]
mod disk_tests {
    use super::VmState;

    #[test]
    fn a_disk_grows_to_the_size_asked_and_never_shrinks() {
        let path = std::env::temp_dir().join(format!("caiman-grow-{}", std::process::id()));
        std::fs::write(&path, b"image").unwrap();
        let p = path.to_str().unwrap();

        VmState::grow_disk(p, 2).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 2 << 30);
        assert_eq!(&std::fs::read(&path).unwrap()[..5], b"image", "what was there stays");

        VmState::grow_disk(p, 1).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 2 << 30, "asking for less changes nothing");
        std::fs::remove_file(&path).unwrap();
    }
}

#[cfg(test)]
mod alive_tests {
    use super::is_monitor;

    #[test]
    fn only_a_monitor_counts_as_a_running_machine() {
        assert!(is_monitor(Some("caiman-vmm\n")));
        assert!(!is_monitor(Some("systemd-journal\n")), "the number was reused after a reboot");
        assert!(!is_monitor(None), "no such process");
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;
    use std::os::unix::io::AsRawFd;

    #[test]
    fn a_disk_is_copied_whole_and_one_in_use_is_refused() {
        let dir = std::env::temp_dir().join(format!("caimanos-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.img");
        std::fs::write(&source, vec![7u8; 70_000]).unwrap();

        let copy = VmState::copy_disk_in(&dir.join("new"), source.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), vec![7u8; 70_000]);

        // Held as a running machine's monitor holds it.
        let held = std::fs::OpenOptions::new().read(true).write(true).open(&source).unwrap();
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        let refused = VmState::copy_disk_in(&dir.join("other"), source.to_str().unwrap()).unwrap_err();
        assert!(refused.to_string().contains("in use"), "{refused}");
        assert!(!dir.join("other").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod update_tests {
    use super::VmState;

    #[test]
    fn a_change_to_a_deleted_machine_does_not_bring_its_directory_back() {
        let state: VmState = serde_json::from_value(super::tests_support::minimal("gone")).unwrap();
        let dir = std::env::temp_dir().join(format!("caiman-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        VmState::update_in(&dir, &state).unwrap();
        assert!(dir.join("state.json").exists(), "written while the machine is there");

        std::fs::remove_dir_all(&dir).unwrap();
        assert!(VmState::update_in(&dir, &state).is_err());
        assert!(!dir.exists(), "the directory of a deleted machine stays gone");
    }
}

/// For tests elsewhere: a machine with nothing in it but what must be there.
#[cfg(test)]
pub mod tests_support {
    pub fn minimal(name: &str) -> serde_json::Value {
        serde_json::json!({
            "id": format!("vm-{name}"), "uuid": "u", "name": name, "status": "SHUT_OFF", "pid": null,
            "powerState": "Shutdown", "taskState": null, "cpus": 1, "memMib": 512, "flavor": null,
            "baseImage": null, "diskPath": null, "diskSizeGib": null, "volumes": [],
            "ip": null, "mac": "02:00:00:00:00:01", "uplink": "eth0", "tap": null, "netMode": null, "vlan": null,
            "nodeName": "n", "hypervisor": "caiman", "zone": "z", "autostart": false, "nestedVirt": false,
            "pty": null, "consoleLog": null, "kernel": "/k", "initrd": null, "firmware": null,
            "diskBus": null, "netModel": null, "labels": {}, "projectId": null, "userId": null, "securityGroups": [],
            "createdAt": "2026-12-11T00:00:00Z", "startedAt": null, "launchedAt": null, "terminatedAt": null
        })
    }
}

#[cfg(test)]
mod keeps_what_it_does_not_know {
    use super::*;

    #[test]
    fn a_field_from_a_newer_version_is_written_back() {
        let mut file = tests_support::minimal("m");
        file["somethingNewer"] = serde_json::json!({"on": true, "size": 3});
        let state: VmState = serde_json::from_value(file).unwrap();
        assert_eq!(state.unknown.len(), 1);
        let back: serde_json::Value = serde_json::from_str(&serde_json::to_string_pretty(&state).unwrap()).unwrap();
        assert_eq!(back["somethingNewer"], serde_json::json!({"on": true, "size": 3}));
        let again: VmState = serde_json::from_value(back).unwrap();
        assert_eq!(again.unknown, state.unknown);
    }

    #[test]
    fn a_file_with_nothing_unknown_keeps_nothing() {
        let state: VmState = serde_json::from_value(tests_support::minimal("m")).unwrap();
        assert!(state.unknown.is_empty());
        let back: serde_json::Value = serde_json::to_value(&state).unwrap();
        assert!(back.get("unknown").is_none());
    }
}

/// A machine's clock as it is written: "utc", or the name of its zone.
mod clock_word {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(clock: &Option<String>, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(clock.as_deref().unwrap_or("utc"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
        Ok(Option::<String>::deserialize(from)?.filter(|word| !word.is_empty() && !word.eq_ignore_ascii_case("utc")))
    }
}

#[cfg(test)]
mod clock_tests {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Kept {
        #[serde(default, with = "super::clock_word")]
        clock: Option<String>,
    }

    #[test]
    fn a_clock_in_utc_is_written_as_such_and_read_back_as_none() {
        let read = |text: &str| serde_json::from_str::<Kept>(text).unwrap().clock;
        assert_eq!(serde_json::to_string(&Kept { clock: None }).unwrap(), r#"{"clock":"utc"}"#);
        assert_eq!(serde_json::to_string(&Kept { clock: Some("Europe/Madrid".into()) }).unwrap(), r#"{"clock":"Europe/Madrid"}"#);
        // As a version before machines had a clock wrote it, and as this one does.
        assert_eq!(read("{}"), None);
        assert_eq!(read(r#"{"clock":null}"#), None);
        assert_eq!(read(r#"{"clock":"utc"}"#), None);
        assert_eq!(read(r#"{"clock":"Europe/Madrid"}"#).as_deref(), Some("Europe/Madrid"));
    }
}
