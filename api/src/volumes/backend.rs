//! The interface every backend of volumes has, and the three there are.
//!
//! Five operations: make, delete, connect to this node (the path the
//! monitor is given, and how it caches), disconnect, and "may the node
//! that had it still be writing to it?", which is what recovering a
//! machine on another node needs to know.
//!
//! Everything here touches files or devices and can wait a long time on a
//! shared store that stopped answering: call it off the threads that serve
//! requests.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use super::{Kind, Volume};

/// What a new volume is made from.
pub enum Source {
    /// A new empty file of this many GiB.
    Size(u64),
    /// A block device of the node, by its path.
    Device(String),
}

/// Where a new volume's data is, and how large it is.
#[derive(Debug)]
pub struct Made {
    pub path: String,
    pub bytes: u64,
}

/// A volume connected to this node.
#[derive(Debug)]
pub struct Connected {
    pub path: String,
}

/// Whether the node a machine was on may still be writing to one of its
/// volumes. Asked before a machine taken from a lost node is started.
#[derive(Debug, PartialEq, Eq)]
pub enum StillWriting {
    /// It cannot be: the volume may be used elsewhere.
    No,
    /// It may be, or there is no telling yet.
    Maybe,
    /// The volume is that node's, so its machine is not started elsewhere.
    NotApplicable,
}

pub trait Backend: Send + Sync {
    fn create(&self, id: &str, source: Source) -> Result<Made>;
    fn delete(&self, volume: &Volume) -> Result<()>;
    fn connect(&self, volume: &Volume) -> Result<Connected>;
    fn disconnect(&self, volume: &Volume) -> Result<()>;
    fn previous_may_write(&self, volume: &Volume, previous: u64) -> StillWriting;
}

/// The largest file volume, as for disks.
const LARGEST_GIB: u64 = 65_536;

/// A backend whose volumes are files in one directory.
pub struct Files {
    pub dir: PathBuf,
    pub kind: Kind,
}

impl Files {
    pub fn path_of(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.img"))
    }
}

/// Where the files of a local volume are kept on a node.
pub fn local_dir() -> PathBuf {
    std::env::var_os("CAIMAN_VOLUMES_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/volumes"))
}

/// Where the files of shared volumes are kept on a store of the cluster.
pub fn shared_dir_on(store: &str) -> PathBuf {
    crate::stores::dir_of(store).join("volumes")
}

/// Where the shared volumes are kept on the store `path` is on; on the
/// hand-mounted one when `path` is on none.
pub fn shared_dir_of(path: &str) -> PathBuf {
    shared_dir_on(&store_of(path))
}

/// The store a shared volume is on, by its path.
pub fn store_of(path: &str) -> String {
    crate::stores::id_of_path(path).unwrap_or_else(|| crate::stores::DEFAULT.to_string())
}

/// The backend that makes shared volumes on one store.
pub fn shared_on(store: &str) -> Box<dyn Backend> {
    Box::new(Files { dir: shared_dir_on(store), kind: Kind::Shared })
}

/// The backend of a kind.
pub fn of(kind: Kind) -> Box<dyn Backend> {
    match kind {
        Kind::Shared => shared_on(crate::stores::DEFAULT),
        Kind::Local => Box::new(Files { dir: local_dir(), kind }),
        Kind::Device => Box::new(Devices),
        // Which store is told by a volume's path: see `for_volume`.
        Kind::Lun => Box::new(Lvm { store: String::new() }),
        Kind::Replicated => Box::new(Replicated),
    }
}

/// The backend that has a volume.
pub fn for_volume(volume: &Volume) -> Box<dyn Backend> {
    match volume.backend {
        Kind::Lun => Box::new(Lvm { store: store_of(&volume.path) }),
        kind => of(kind),
    }
}

/// Volumes of a replicated store. Making and deleting one is the work of
/// several nodes, done by [`crate::replicated`]; here is what one node
/// does for a machine of its own.
pub struct Replicated;

impl Backend for Replicated {
    fn create(&self, _id: &str, _source: Source) -> Result<Made> {
        bail!("a replicated volume is made by the nodes that keep it, together")
    }

    fn delete(&self, _volume: &Volume) -> Result<()> {
        Ok(())
    }

    /// The device is there on every node of the volume, always.
    fn connect(&self, volume: &Volume) -> Result<Connected> {
        crate::replicated::usable_here(volume)?;
        Ok(Connected { path: volume.path.clone() })
    }

    fn disconnect(&self, _volume: &Volume) -> Result<()> {
        Ok(())
    }

    /// DRBD lets only the side that sees most of the volume's nodes
    /// write: when this node is that side, has its copy up to date and is
    /// not joined to the node that had the volume, that node cannot be
    /// writing to it.
    fn previous_may_write(&self, volume: &Volume, previous: u64) -> StillWriting {
        match crate::replicated::sees_gone(&volume.id, previous) {
            true => StillWriting::No,
            false => StillWriting::Maybe,
        }
    }
}

/// The backend that makes volumes on one store on a LUN.
pub fn on_a_lun(store: &str) -> Box<dyn Backend> {
    Box::new(Lvm { store: store.to_string() })
}

/// Logical volumes of a store on a LUN. Whoever calls `create` and
/// `delete` holds the store's lock in the record.
pub struct Lvm {
    pub store: String,
}

impl Backend for Lvm {
    fn create(&self, id: &str, source: Source) -> Result<Made> {
        let Source::Size(gib) = source else {
            bail!("a volume on a LUN store is made by its size");
        };
        if !(1..=LARGEST_GIB).contains(&gib) {
            bail!("sizeGib must be between 1 and {LARGEST_GIB}");
        }
        let bytes = crate::lvm::create(&self.store, id, gib).map_err(|why| anyhow::anyhow!("the logical volume could not be made: {why}"))?;
        Ok(Made { path: crate::lvm::path_of(&self.store, id), bytes })
    }

    fn delete(&self, volume: &Volume) -> Result<()> {
        let Some((store, lv)) = crate::lvm::of_path(&volume.path) else { bail!("{} is not a volume of a store on a LUN", volume.path) };
        crate::lvm::remove(&store, &lv).map_err(|why| anyhow::anyhow!("the logical volume could not be removed: {why}"))
    }

    /// Nothing is activated when a volume is attached: that is done where
    /// and when its machine starts.
    fn connect(&self, volume: &Volume) -> Result<Connected> {
        let Some((store, lv)) = crate::lvm::of_path(&volume.path) else { bail!("{} is not a volume of a store on a LUN", volume.path) };
        if !crate::lvm::exists(&store, &lv) {
            bail!("this node does not find the logical volume {lv} on the store");
        }
        Ok(Connected { path: volume.path.clone() })
    }

    fn disconnect(&self, _volume: &Volume) -> Result<()> {
        Ok(())
    }

    /// Nothing keeps a node that stopped answering from the LUN yet, so
    /// there is no telling: its machine is not started elsewhere.
    fn previous_may_write(&self, _volume: &Volume, previous: u64) -> StillWriting {
        // Only a node whose key this one took off the LUN, and saw gone,
        // is known not to write.
        match crate::pr::put_out_by_me(&self.store, previous) {
            true => StillWriting::No,
            false => StillWriting::Maybe,
        }
    }
}

impl Backend for Files {
    fn create(&self, id: &str, source: Source) -> Result<Made> {
        let Source::Size(gib) = source else {
            bail!("a {} volume is a new file, made by its size", self.kind.name());
        };
        if !(1..=LARGEST_GIB).contains(&gib) {
            bail!("sizeGib must be between 1 and {LARGEST_GIB}");
        }
        std::fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        let path = self.path_of(id);
        crate::disks::create_empty(&path, gib)?;
        Ok(Made { path: path.to_string_lossy().into_owned(), bytes: gib << 30 })
    }

    fn delete(&self, volume: &Volume) -> Result<()> {
        match std::fs::remove_file(&volume.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {}", volume.path)),
        }
    }

    fn connect(&self, volume: &Volume) -> Result<Connected> {
        match std::fs::metadata(&volume.path) {
            Ok(m) if m.is_file() => Ok(Connected { path: volume.path.clone() }),
            Ok(_) => bail!("{} is not a file", volume.path),
            Err(e) => Err(e).with_context(|| format!("{} is not here", volume.path)),
        }
    }

    fn disconnect(&self, _volume: &Volume) -> Result<()> {
        // A file needs nothing undone: the monitor that had it is gone.
        Ok(())
    }

    fn previous_may_write(&self, volume: &Volume, previous: u64) -> StillWriting {
        match self.kind {
            // What the beat says on the store the volume is on, as for a
            // machine's first disk.
            Kind::Shared if crate::guard::gone_from(&store_of(&volume.path), previous) => StillWriting::No,
            Kind::Shared => StillWriting::Maybe,
            _ => StillWriting::NotApplicable,
        }
    }
}

/// Block devices of a node, made by its administrator. Never made or
/// deleted here: entered and forgotten.
pub struct Devices;

impl Backend for Devices {
    fn create(&self, _id: &str, source: Source) -> Result<Made> {
        let Source::Device(asked) = source else {
            bail!("a device volume is a block device of the node that is there already: give its path");
        };
        let real = crate::disks::usable_device(&asked)?;
        let bytes = crate::disks::size_of(&real, true).with_context(|| format!("the size of {asked} cannot be read"))?;
        // Kept by the name it was given with, which stays across restarts.
        Ok(Made { path: asked, bytes })
    }

    fn delete(&self, _volume: &Volume) -> Result<()> {
        // What is on the device stays as it is.
        Ok(())
    }

    fn connect(&self, volume: &Volume) -> Result<Connected> {
        crate::disks::usable_device(&volume.path)?;
        Ok(Connected { path: volume.path.clone() })
    }

    fn disconnect(&self, _volume: &Volume) -> Result<()> {
        Ok(())
    }

    fn previous_may_write(&self, _volume: &Volume, _previous: u64) -> StillWriting {
        StillWriting::NotApplicable
    }
}

/// Whether a machine may be started elsewhere, by what the backends of its
/// volumes answered: only when every one says the node that had it cannot
/// be writing. A volume of that node alone never lets it go.
pub fn all_let_go(answers: &[StillWriting]) -> bool {
    answers.iter().all(|a| *a == StillWriting::No)
}

/// Whether two device paths are the same device now.
pub fn same_device(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => Path::new(a) == Path::new(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("caiman-volumes-{}-{tag}", std::process::id()))
    }

    fn volume_at(made: &Made, kind: Kind) -> Volume {
        Volume {
            id: "vol-1".into(),
            name: "v".into(),
            backend: kind,
            node: None,
            path: made.path.clone(),
            bytes: made.bytes,
            cache: None,
            serial: "vol-1".into(),
            attached_to: None,
            with_machine: false,
            created_at: chrono::Utc::now(),
            tenant: None,
        }
    }

    #[test]
    fn a_file_volume_is_made_connected_and_deleted() {
        let dir = scratch("files");
        let files = Files { dir: dir.clone(), kind: Kind::Local };
        let made = files.create("vol-1", Source::Size(2)).unwrap();
        assert_eq!(Path::new(&made.path), dir.join("vol-1.img"));
        assert_eq!(made.bytes, 2 << 30);
        assert_eq!(std::fs::metadata(&made.path).unwrap().len(), 2 << 30);
        // Made once: the same id again is refused, and the file is not touched.
        assert!(files.create("vol-1", Source::Size(1)).is_err());
        assert_eq!(std::fs::metadata(&made.path).unwrap().len(), 2 << 30);

        let v = volume_at(&made, Kind::Local);
        assert_eq!(files.connect(&v).unwrap().path, made.path);
        files.disconnect(&v).unwrap();
        assert_eq!(files.previous_may_write(&v, 3), StillWriting::NotApplicable);
        files.delete(&v).unwrap();
        assert!(!Path::new(&made.path).exists());
        files.delete(&v).unwrap();
        assert!(files.connect(&v).unwrap_err().to_string().contains("not here"));

        assert!(files.create("vol-2", Source::Size(0)).is_err());
        assert!(files.create("vol-2", Source::Device("/dev/null".into())).is_err());
        assert!(files.create("vol-2", Source::Size(LARGEST_GIB)).unwrap_err().to_string().contains("GiB free"));
        assert!(!dir.join("vol-2.img").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_device_is_entered_only_if_it_is_one_and_free() {
        let d = Devices;
        assert!(d.create("vol-1", Source::Size(1)).is_err());
        assert!(d.create("vol-1", Source::Device("/dev/null".into())).unwrap_err().to_string().contains("not a block device"));
        assert!(d.create("vol-1", Source::Device("/etc/passwd".into())).unwrap_err().to_string().contains("under /dev"));
        assert!(d.create("vol-1", Source::Device("/dev/no-such".into())).unwrap_err().to_string().contains("not on this node"));
        // Deleting one never touches it.
        let v = volume_at(&Made { path: "/dev/null".into(), bytes: 0 }, Kind::Device);
        d.delete(&v).unwrap();
        assert!(Path::new("/dev/null").exists());
        assert_eq!(d.previous_may_write(&v, 1), StillWriting::NotApplicable);
        // A machine is let go only when every volume is: none at all, or all "no".
        assert!(all_let_go(&[]) && all_let_go(&[StillWriting::No, StillWriting::No]));
        assert!(!all_let_go(&[StillWriting::No, StillWriting::Maybe]));
        assert!(!all_let_go(&[StillWriting::NotApplicable]));
        assert!(same_device("/dev/null", "/dev/../dev/null"));
        assert!(!same_device("/dev/null", "/dev/zero"));
    }
}
