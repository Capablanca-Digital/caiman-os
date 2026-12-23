//! What a guest's disk is on the node: a file or a block device, read and
//! written through the node's cache or past it.
//!
//! `--disk PATH[,cache=host|direct][,ro][,serial=TEXT]`, as many times as
//! the machine has disks. The first is the one it starts from.
//!
//! - `cache=host`: through the node's page cache, as a file has always
//!   been opened. What the guest writes may sit in the node's memory until
//!   the guest asks for it to be put on the disk, which is honoured.
//! - `cache=direct`: past the cache (`O_DIRECT`). Every read and write
//!   goes to the disk itself. What a block device gets unless told
//!   otherwise: a volume that replicates itself must see every write.

use std::alloc::Layout;
use std::fs::File;
use std::ops::{Deref, DerefMut};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, FileTypeExt, OpenOptionsExt};

use anyhow::{bail, Context, Result};

/// How many disks a machine may have.
pub const MOST: usize = 8;
/// The block a guest counts in, whatever the disk's own.
pub const SECTOR: u64 = 512;
/// The most one request may carry.
pub const MOST_AT_ONCE: u64 = 32 << 20;

const BLKSSZGET: libc::c_ulong = 0x1268;
const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;
/// Every buffer of ours is aligned to this, which is at least what any
/// disk asks of a direct read or write.
const ALIGN: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cache {
    Host,
    Direct,
}

/// One `--disk`, as it was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub path: String,
    /// `None`: as the kind of disk has it (direct for a block device,
    /// the node's cache for a file).
    pub cache: Option<Cache>,
    pub read_only: bool,
    pub serial: Option<String>,
}

impl Spec {
    pub fn file(path: &str, read_only: bool) -> Self {
        Self { path: path.to_string(), cache: None, read_only, serial: None }
    }
}

impl std::str::FromStr for Spec {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let mut parts = text.split(',');
        let path = parts.next().unwrap_or_default();
        if path.is_empty() {
            bail!("--disk needs a path");
        }
        let mut spec = Spec::file(path, false);
        for option in parts {
            match option.split_once('=') {
                Some(("cache", "host")) => spec.cache = Some(Cache::Host),
                Some(("cache", "direct")) => spec.cache = Some(Cache::Direct),
                Some(("cache", other)) => bail!("--disk {path}: cache is host or direct, not {other}"),
                Some(("serial", serial)) if !serial.is_empty() && serial.len() <= 20 && serial.is_ascii() => spec.serial = Some(serial.to_string()),
                Some(("serial", _)) => bail!("--disk {path}: a serial is 1 to 20 ASCII characters"),
                None if option == "ro" => spec.read_only = true,
                _ => bail!("--disk {path}: unknown option {option:?} (cache=host|direct, ro, serial=TEXT)"),
            }
        }
        Ok(spec)
    }
}

/// Memory for a read or a write that a disk opened past the cache takes.
pub struct Aligned {
    at: *mut u8,
    len: usize,
    layout: Layout,
}

unsafe impl Send for Aligned {}

impl Aligned {
    pub fn new(len: usize) -> Self {
        let layout = Layout::from_size_align(len.max(1).next_multiple_of(ALIGN), ALIGN).expect("a size that fits");
        let at = unsafe { std::alloc::alloc_zeroed(layout) };
        if at.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Self { at, len, layout }
    }
}

impl Deref for Aligned {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl DerefMut for Aligned {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.at, self.len) }
    }
}

impl Drop for Aligned {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.at, self.layout) }
    }
}

/// A disk, open.
pub struct Backing {
    file: File,
    path: String,
    /// What the guest may use: whole blocks of the disk only.
    pub bytes: u64,
    /// The disk's own block. A direct read or write is a whole number of
    /// them, starting on one.
    pub block: u32,
    pub direct: bool,
    pub read_only: bool,
    pub is_device: bool,
    /// Which pieces were written since each backup: for a file this
    /// machine may write. See [`crate::changed`].
    changed: Option<std::sync::Arc<crate::changed::Changed>>,
}

impl Backing {
    pub fn open(spec: &Spec) -> Result<Self> {
        let path = &spec.path;
        let kind = std::fs::metadata(path).with_context(|| format!("opening disk {path}"))?.file_type();
        let is_device = kind.is_block_device();
        if !is_device && !kind.is_file() {
            bail!("disk {path} is neither a file nor a block device");
        }
        let direct = spec.cache.unwrap_or(if is_device { Cache::Direct } else { Cache::Host }) == Cache::Direct;
        let mut how = std::fs::OpenOptions::new();
        how.read(true).write(!spec.read_only);
        if direct {
            how.custom_flags(libc::O_DIRECT);
        }
        let file = how.open(path).map_err(|e| match e.raw_os_error() {
            Some(libc::EINVAL) if direct => anyhow::anyhow!("disk {path} is on a file system that takes no direct reads and writes: use cache=host"),
            _ => anyhow::Error::new(e).context(format!("opening disk {path}")),
        })?;

        let (size, mut block) = if is_device {
            let (mut size, mut block) = (0u64, 0 as libc::c_int);
            if unsafe { libc::ioctl(file.as_raw_fd(), BLKGETSIZE64 as _, &mut size) } != 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| format!("asking {path} its size"));
            }
            if unsafe { libc::ioctl(file.as_raw_fd(), BLKSSZGET as _, &mut block) } != 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| format!("asking {path} its block size"));
            }
            (size, block as u32)
        } else {
            (file.metadata().with_context(|| format!("asking {path} its size"))?.len(), SECTOR as u32)
        };
        if !is_device && direct && size >= ALIGN as u64 {
            // A file does not say what its file system asks of a direct
            // read. Trying says it: 512 bytes, or a block of 4096.
            let mut probe = Aligned::new(ALIGN);
            match file.read_exact_at(&mut probe[..SECTOR as usize], 0) {
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {
                    file.read_exact_at(&mut probe, 0).with_context(|| format!("disk {path} takes no direct read: use cache=host"))?;
                    block = ALIGN as u32;
                }
                Err(e) => return Err(e).with_context(|| format!("reading disk {path}")),
            }
        }
        if !block.is_power_of_two() || (block as u64) < SECTOR || block as usize > ALIGN {
            bail!("disk {path} has blocks of {block} bytes, which is not something this monitor can use");
        }
        let bytes = size / block as u64 * block as u64;
        // A LUN has nowhere beside it to leave the note, and is backed up
        // whole.
        let changed = (!spec.read_only && !is_device).then(|| crate::changed::of_disk(path, bytes));
        Ok(Self { file, path: path.clone(), bytes, block, direct, read_only: spec.read_only, is_device, changed })
    }

    /// For tests: a file already open, through the node's cache.
    #[cfg(test)]
    pub fn of_file(file: File, bytes: u64) -> Self {
        Self { file, path: "test".into(), bytes, block: SECTOR as u32, direct: false, read_only: false, is_device: false, changed: None }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// For handing reads and writes to the kernel without waiting for each.
    pub fn raw_fd(&self) -> std::os::fd::RawFd {
        self.file.as_raw_fd()
    }

    /// Whether `len` bytes at `offset` can go to the disk as they are,
    /// from memory that is aligned: always through the node's cache, and
    /// past it when they are whole blocks starting on one.
    pub fn whole_blocks_at(&self, len: usize, offset: u64) -> bool {
        let block = self.block as usize;
        !self.direct || (len % block == 0 && offset % block as u64 == 0)
    }

    /// Whether a read or write of `len` bytes at `offset`, into or out of
    /// memory at `at`, can go to the disk as it is.
    fn as_it_is(&self, at: *const u8, len: usize, offset: u64) -> bool {
        let block = self.block as usize;
        !self.direct || (at as usize % block == 0 && len % block == 0 && offset % block as u64 == 0)
    }

    fn whole_blocks(&self, len: usize, offset: u64) -> std::io::Result<usize> {
        if offset % self.block as u64 != 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("offset {offset} is not on a block of {} bytes", self.block)));
        }
        Ok(len.next_multiple_of(self.block as usize))
    }

    pub fn read_at(&self, into: &mut [u8], offset: u64) -> std::io::Result<()> {
        if self.as_it_is(into.as_ptr(), into.len(), offset) {
            return self.file.read_exact_at(into, offset);
        }
        let mut whole = Aligned::new(self.whole_blocks(into.len(), offset)?);
        self.file.read_exact_at(&mut whole, offset)?;
        into.copy_from_slice(&whole[..into.len()]);
        Ok(())
    }

    /// Note a write about to be made, for the next backup. False when
    /// the machine is over and its disks take nothing more: the write
    /// must not be made. Whoever writes through [`raw_fd`] asks this
    /// first; [`write_at`] does by itself.
    ///
    /// [`raw_fd`]: Backing::raw_fd
    /// [`write_at`]: Backing::write_at
    pub fn note_write(&self, offset: u64, len: u64) -> bool {
        self.changed.as_ref().is_none_or(|changed| changed.mark(offset, len))
    }

    #[cfg(test)]
    pub fn changed(&self) -> Option<&std::sync::Arc<crate::changed::Changed>> {
        self.changed.as_ref()
    }

    pub fn write_at(&self, from: &[u8], offset: u64) -> std::io::Result<()> {
        if !self.note_write(offset, from.len() as u64) {
            return Err(std::io::Error::other("the machine is over and its disks take no more writes"));
        }
        if self.as_it_is(from.as_ptr(), from.len(), offset) {
            return self.file.write_all_at(from, offset);
        }
        let mut whole = Aligned::new(self.whole_blocks(from.len(), offset)?);
        if whole.len() != from.len() {
            // Part of a block: what is on the disk around it stays.
            let last = whole.len() - self.block as usize;
            let (_, tail) = whole.split_at_mut(last);
            self.file.read_exact_at(tail, offset + last as u64)?;
        }
        whole[..from.len()].copy_from_slice(from);
        self.file.write_all_at(&whole, offset)
    }

    /// Have what was written put on the disk itself.
    pub fn flush(&self) -> std::io::Result<()> {
        self.file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Somewhere that takes direct reads and writes, which a temporary
    /// directory kept in memory does not.
    fn on_a_real_disk(name: &str, bytes: usize) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/disk-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}", std::process::id()));
        let mut file = File::create(&path).unwrap();
        let pattern: Vec<u8> = (0..bytes).map(|i| (i / 512) as u8 ^ (i as u8)).collect();
        file.write_all(&pattern).unwrap();
        file.sync_all().unwrap();
        path
    }

    #[test]
    fn a_disk_is_asked_for_with_a_path_and_what_differs() {
        assert_eq!("d.img".parse::<Spec>().unwrap(), Spec::file("d.img", false));
        let full: Spec = "/dev/vg/data,cache=host,ro,serial=vol-7".parse().unwrap();
        assert_eq!(full, Spec { path: "/dev/vg/data".into(), cache: Some(Cache::Host), read_only: true, serial: Some("vol-7".into()) });
        assert_eq!("d.img,cache=direct".parse::<Spec>().unwrap().cache, Some(Cache::Direct));
        for wrong in ["", ",ro", "d.img,cache=fast", "d.img,rw", "d.img,serial=", "d.img,serial=one-that-is-longer-than-twenty"] {
            assert!(wrong.parse::<Spec>().is_err(), "{wrong:?} was taken");
        }
    }

    #[test]
    fn a_file_goes_through_the_cache_unless_told_otherwise() {
        let path = on_a_real_disk("cached", 64 * 1024 + 100);
        let disk = Backing::open(&Spec::file(path.to_str().unwrap(), false)).unwrap();
        assert!(!disk.direct && !disk.is_device);
        assert_eq!(disk.block, 512);
        // Whole blocks only: the odd 100 bytes are not the guest's.
        assert_eq!(disk.bytes, 64 * 1024);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn past_the_cache_anything_is_read_and_written_whole_blocks_at_a_time() {
        let path = on_a_real_disk("direct", 256 * 1024);
        let spec: Spec = format!("{},cache=direct", path.display()).parse().unwrap();
        let disk = match Backing::open(&spec) {
            Ok(disk) => disk,
            // The one case with no direct I/O to test: say so, loudly.
            Err(e) if format!("{e:#}").contains("takes no direct") => {
                eprintln!("SKIPPED, this directory takes no direct I/O: {e:#}");
                return;
            }
            Err(e) => panic!("{e:#}"),
        };
        assert!(disk.direct);
        let block = disk.block as usize;

        // Memory that is not aligned, and a length that is not blocks.
        let mut odd = vec![0u8; 3 * block + 1];
        let odd = &mut odd[1..];
        disk.read_at(&mut odd[..block + 7], 2 * block as u64).unwrap();
        let expected: Vec<u8> = (2 * block..3 * block + 7).map(|i| (i / 512) as u8 ^ (i as u8)).collect();
        assert_eq!(&odd[..block + 7], &expected[..]);

        // A write of part of a block leaves the rest of the block alone.
        disk.write_at(&[0xAB; 10], 4 * block as u64).unwrap();
        let mut back = Aligned::new(block);
        disk.read_at(&mut back, 4 * block as u64).unwrap();
        assert_eq!(&back[..10], &[0xAB; 10]);
        let rest: Vec<u8> = (4 * block + 10..5 * block).map(|i| (i / 512) as u8 ^ (i as u8)).collect();
        assert_eq!(&back[10..], &rest[..]);

        // Aligned memory goes as it is.
        let mut whole = Aligned::new(2 * block);
        whole.fill(0x5A);
        disk.write_at(&whole, 8 * block as u64).unwrap();
        disk.flush().unwrap();
        let mut seen = Aligned::new(2 * block);
        disk.read_at(&mut seen, 8 * block as u64).unwrap();
        assert!(seen.iter().all(|b| *b == 0x5A));

        // Not on a block: refused, not rounded.
        assert!(disk.read_at(&mut back, 100).is_err());
        let _ = std::fs::remove_file(path);
    }

    /// Needs a block device nobody minds losing, so it runs only where
    /// one is named: CAIMAN_TEST_BLOCK_DEVICE=/dev/loop0.
    #[test]
    fn a_block_device_says_its_size_and_is_read_past_the_cache() {
        let Ok(path) = std::env::var("CAIMAN_TEST_BLOCK_DEVICE") else {
            eprintln!("SKIPPED: no CAIMAN_TEST_BLOCK_DEVICE");
            return;
        };
        let disk = Backing::open(&Spec::file(&path, false)).unwrap();
        assert!(disk.is_device && disk.direct, "a block device is opened past the cache unless told otherwise");
        assert!(disk.bytes > 0 && disk.bytes % disk.block as u64 == 0, "{} bytes in blocks of {}", disk.bytes, disk.block);
        let block = disk.block as usize;
        let mut written = Aligned::new(block);
        written.fill(0xC7);
        disk.write_at(&written, disk.bytes - block as u64).unwrap();
        disk.flush().unwrap();
        let mut odd = vec![0u8; block + 1];
        disk.read_at(&mut odd[1..], disk.bytes - block as u64).unwrap();
        assert!(odd[1..].iter().all(|b| *b == 0xC7));
        // Through the cache when asked.
        let cached = Backing::open(&format!("{path},cache=host").parse().unwrap()).unwrap();
        assert!(cached.is_device && !cached.direct);
        assert_eq!(cached.bytes, disk.bytes);
    }

    #[test]
    fn only_files_and_block_devices_are_disks() {
        let refused = Backing::open(&Spec::file("/dev/null", false)).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(refused.contains("neither a file nor a block device"), "{refused}");
    }

    #[test]
    fn a_write_is_noted_for_the_next_backup_and_a_disk_only_read_keeps_no_note() {
        let dir = std::env::temp_dir().join(format!("caiman-disk-noted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("disk.img");
        std::fs::File::create(&path).unwrap().set_len(16 << 20).unwrap();
        let disk = Backing::open(&Spec::file(path.to_str().unwrap(), false)).unwrap();
        let changed = disk.changed().unwrap();
        changed.cut("s").unwrap();
        changed.keep("s", "bk-1").unwrap();
        disk.write_at(&[1u8; 512], (4 << 20) - 512).unwrap();
        disk.write_at(&[1u8; 1024], (12 << 20) - 512).unwrap();
        let mut seen = [0u8; 512];
        disk.read_at(&mut seen, 9 << 20).unwrap();
        assert_eq!(changed.cut("s").unwrap().since.unwrap().1[0], 0b1101);

        changed.seal();
        assert!(disk.write_at(&[2u8; 512], 0).is_err());
        disk.read_at(&mut seen, 0).unwrap();
        assert_eq!(seen, [0u8; 512], "a write after the end is not made");

        let only_read = Backing::open(&Spec::file(path.to_str().unwrap(), true)).unwrap();
        assert!(only_read.changed().is_none());
        std::fs::remove_dir_all(dir).ok();
    }
}
