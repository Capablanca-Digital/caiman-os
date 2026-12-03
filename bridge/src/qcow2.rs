// caiman-qcow2: read-only qcow2 reader for cold import.
//
// Walks a qcow2 image and writes its virtual disk out as a sparse raw file,
// which is what the VMM takes. Read-only on purpose: importing never needs
// the allocation and write machinery (refcounts, snapshots), which is where
// most of the format's complexity lives.
//
// Handled, and checked against images made by qemu-img (tests/fixtures):
//   - versions 2 and 3
//   - standard, zero and unallocated clusters
//   - compressed clusters, deflate and zstd
//   - backing files, to any depth up to MAX_CHAIN, qcow2 or raw
//   - extended L2 entries (subclusters)
//   - any cluster size the format allows
//
// Refused with an error that says why:
//   - encrypted images
//   - images with an external data file
//   - images flagged corrupt
//   - a backing file outside the directory of the image (see open_chain)
//
// An image is untrusted input: it comes from another system. Every offset
// read from it is checked against the file before use, table sizes are
// bounded, and a decompressor is never asked for more than one cluster.
//
// Reference: QEMU docs/interop/qcow2.txt.
//
// Threading: synchronous std::fs I/O. From async code, call it through
// tokio::task::spawn_blocking.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const QCOW2_MAGIC: u32 = 0x5146_49fb; // "QFI\xfb"

// Bits 9..55 of an L1/L2 entry hold the host offset.
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const L2_COMPRESSED: u64 = 1 << 62;
const L2_ZERO: u64 = 1; // "reads as zeroes", standard clusters without extended L2

// Incompatible feature bits.
const INCOMPAT_DIRTY: u64 = 1 << 0; // harmless when only reading
const INCOMPAT_CORRUPT: u64 = 1 << 1;
const INCOMPAT_DATA_FILE: u64 = 1 << 2;
const INCOMPAT_COMPRESSION: u64 = 1 << 3;
const INCOMPAT_EXT_L2: u64 = 1 << 4;
const INCOMPAT_KNOWN: u64 = INCOMPAT_DIRTY | INCOMPAT_CORRUPT | INCOMPAT_DATA_FILE | INCOMPAT_COMPRESSION | INCOMPAT_EXT_L2;

const EXT_BACKING_FORMAT: u32 = 0xe279_2aca;

/// Longest backing chain followed. Real chains are a handful of links; a
/// longer one is a mistake or an image built to waste our time.
pub const MAX_CHAIN: usize = 16;
/// Upper bound for the L1 table, in entries (256 MiB of table).
const MAX_L1_ENTRIES: u64 = 32 * 1024 * 1024;

#[derive(Debug)]
pub enum Qcow2Error {
    Io(io::Error),
    BadMagic(u32),
    UnsupportedVersion(u32),
    TruncatedHeader,
    BadClusterBits(u32),
    Encrypted(u32),
    Corrupt,
    ExternalDataFile,
    UnsupportedCompression(u8),
    UnsupportedIncompatibleFeatures(u64),
    OffsetOutOfRange(u64),
    TableTooLarge(u64),
    BadCompressedCluster(u64),
    BackingOutsideDirectory(String),
    BackingMissing(String),
    ChainTooLong,
    /// An image in a format that is recognised but not read.
    UnsupportedFormat(&'static str),
}

impl From<io::Error> for Qcow2Error {
    fn from(e: io::Error) -> Self {
        Qcow2Error::Io(e)
    }
}

impl std::fmt::Display for Qcow2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Qcow2Error::Io(e) => write!(f, "I/O error: {e}"),
            Qcow2Error::BadMagic(m) => write!(f, "not a qcow2 image (magic {m:#010x})"),
            Qcow2Error::UnsupportedVersion(v) => write!(f, "unsupported qcow2 version {v}"),
            Qcow2Error::TruncatedHeader => write!(f, "the image is too short to hold a qcow2 header"),
            Qcow2Error::BadClusterBits(b) => write!(f, "invalid cluster size (2^{b} bytes)"),
            Qcow2Error::Encrypted(m) => write!(f, "the image is encrypted (method {m}); decrypt it on the source first"),
            Qcow2Error::Corrupt => write!(f, "the image is flagged as corrupt; repair it on the source with qemu-img check -r all"),
            Qcow2Error::ExternalDataFile => write!(f, "the image keeps its data in an external file, which is not supported"),
            Qcow2Error::UnsupportedCompression(t) => write!(f, "unsupported compression type {t}"),
            Qcow2Error::UnsupportedIncompatibleFeatures(b) => write!(f, "the image uses features this reader does not know (bits {b:#x})"),
            Qcow2Error::OffsetOutOfRange(o) => write!(f, "the image points outside itself (offset {o:#x}); it is truncated or damaged"),
            Qcow2Error::TableTooLarge(n) => write!(f, "the image declares an implausible table size ({n} entries)"),
            Qcow2Error::BadCompressedCluster(c) => write!(f, "compressed cluster {c} could not be decompressed; the image is damaged"),
            Qcow2Error::BackingOutsideDirectory(p) => write!(f, "the image depends on a backing file outside its own directory ({p}); copy the whole chain into one directory"),
            Qcow2Error::BackingMissing(p) => write!(f, "the image depends on a backing file that is not there ({p})"),
            Qcow2Error::UnsupportedFormat(name) => write!(f, "this is a {name} image, which cannot be read yet; convert it to qcow2 or raw on the source"),
            Qcow2Error::ChainTooLong => write!(f, "the backing chain is longer than {MAX_CHAIN} images"),
        }
    }
}

impl std::error::Error for Qcow2Error {}

pub type Result<T> = std::result::Result<T, Qcow2Error>;

fn be_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_be_bytes(buf[off..off + 4].try_into().unwrap())
}

fn be_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_be_bytes(buf[off..off + 8].try_into().unwrap())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Compression {
    Deflate,
    Zstd,
}

/// What stands behind an image for the parts it does not hold itself.
enum Backing {
    None,
    Qcow2(Box<Layer>),
    Raw { file: File, len: u64 },
}

/// One qcow2 file of a chain.
struct Layer {
    file: File,
    file_len: u64,
    cluster_bits: u32,
    cluster_size: u64,
    virtual_size: u64,
    l1_table: Vec<u64>,
    l2_entries: u64,
    l2_entry_size: usize, // 8, or 16 with extended L2
    subcluster_size: u64, // cluster_size / 32 with extended L2
    compression: Compression,
    l2_cache_offset: u64,
    l2_cache: Vec<u8>,
    scratch: Vec<u8>,
    backing: Backing,
}

/// A qcow2 image opened for reading, with its backing chain.
pub struct Qcow2Reader {
    top: Layer,
}

/// What converting an image did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConvertStats {
    pub virtual_size: u64,
    /// Bytes actually written. The rest of the output is holes.
    pub written: u64,
}

struct Header {
    cluster_bits: u32,
    virtual_size: u64,
    l1_size: u64,
    l1_table_offset: u64,
    extended_l2: bool,
    compression: Compression,
    backing_name: Option<String>,
    backing_format: Option<String>,
}

fn read_header(file: &mut File, file_len: u64) -> Result<Header> {
    if file_len < 72 {
        return Err(Qcow2Error::TruncatedHeader);
    }
    let mut hdr = vec![0u8; 112.min(file_len as usize)];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut hdr)?;

    let magic = be_u32(&hdr, 0);
    if magic != QCOW2_MAGIC {
        return Err(Qcow2Error::BadMagic(magic));
    }
    let version = be_u32(&hdr, 4);
    if version != 2 && version != 3 {
        return Err(Qcow2Error::UnsupportedVersion(version));
    }
    let backing_file_offset = be_u64(&hdr, 8);
    let backing_file_size = be_u32(&hdr, 16) as u64;
    let cluster_bits = be_u32(&hdr, 20);
    if !(9..=21).contains(&cluster_bits) {
        return Err(Qcow2Error::BadClusterBits(cluster_bits));
    }
    let virtual_size = be_u64(&hdr, 24);
    let crypt_method = be_u32(&hdr, 32);
    if crypt_method != 0 {
        return Err(Qcow2Error::Encrypted(crypt_method));
    }
    let l1_size = be_u32(&hdr, 36) as u64;
    let l1_table_offset = be_u64(&hdr, 40);

    let (mut incompat, mut header_length) = (0u64, 72u64);
    if version == 3 {
        if hdr.len() < 104 {
            return Err(Qcow2Error::TruncatedHeader);
        }
        incompat = be_u64(&hdr, 72);
        header_length = be_u32(&hdr, 100) as u64;
    }
    if incompat & INCOMPAT_CORRUPT != 0 {
        return Err(Qcow2Error::Corrupt);
    }
    if incompat & INCOMPAT_DATA_FILE != 0 {
        return Err(Qcow2Error::ExternalDataFile);
    }
    if incompat & !INCOMPAT_KNOWN != 0 {
        return Err(Qcow2Error::UnsupportedIncompatibleFeatures(incompat & !INCOMPAT_KNOWN));
    }
    let mut compression = Compression::Deflate;
    if incompat & INCOMPAT_COMPRESSION != 0 {
        let kind = if header_length > 104 && hdr.len() > 104 { hdr[104] } else { 0 };
        compression = match kind {
            0 => Compression::Deflate,
            1 => Compression::Zstd,
            other => return Err(Qcow2Error::UnsupportedCompression(other)),
        };
    }

    // The backing file name sits anywhere in the first cluster.
    let mut backing_name = None;
    if backing_file_offset != 0 {
        if backing_file_size == 0 || backing_file_size > 1023 || backing_file_offset + backing_file_size > file_len {
            return Err(Qcow2Error::OffsetOutOfRange(backing_file_offset));
        }
        let mut name = vec![0u8; backing_file_size as usize];
        file.seek(SeekFrom::Start(backing_file_offset))?;
        file.read_exact(&mut name)?;
        backing_name = Some(String::from_utf8_lossy(&name).into_owned());
    }

    // Header extensions follow the header. Only the backing format matters.
    let mut backing_format = None;
    let mut pos = header_length.max(72);
    let limit = (1u64 << cluster_bits).min(file_len);
    while pos + 8 <= limit {
        let mut ext = [0u8; 8];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut ext)?;
        let (kind, len) = (be_u32(&ext, 0), be_u32(&ext, 4) as u64);
        if kind == 0 {
            break;
        }
        if kind == EXT_BACKING_FORMAT && len <= 64 && pos + 8 + len <= limit {
            let mut fmt = vec![0u8; len as usize];
            file.read_exact(&mut fmt)?;
            backing_format = Some(String::from_utf8_lossy(&fmt).into_owned());
        }
        pos += 8 + ((len + 7) & !7);
    }

    Ok(Header {
        cluster_bits,
        virtual_size,
        l1_size,
        l1_table_offset,
        extended_l2: incompat & INCOMPAT_EXT_L2 != 0,
        compression,
        backing_name,
        backing_format,
    })
}

/// Where a backing file may be: next to the image that names it, and
/// nowhere else.
///
/// The name is whatever the image says. Followed blindly, an image built
/// for the purpose could name any file on the node (a key, another tenant's
/// disk) and the import would copy it into the new virtual machine, where
/// the sender can read it. So the name is reduced to a file in the image's
/// own directory, and links are resolved before the check.
fn locate_backing(image: &Path, name: &str) -> Result<PathBuf> {
    let dir = image.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = dir.canonicalize()?;
    let name = name.strip_prefix("file:").unwrap_or(name);
    let candidate = dir.join(name);
    let resolved = candidate
        .canonicalize()
        .map_err(|_| Qcow2Error::BackingMissing(name.to_string()))?;
    if resolved.parent() != Some(dir.as_path()) {
        return Err(Qcow2Error::BackingOutsideDirectory(name.to_string()));
    }
    Ok(resolved)
}

impl Layer {
    fn open(path: &Path, depth: usize) -> Result<Layer> {
        if depth >= MAX_CHAIN {
            return Err(Qcow2Error::ChainTooLong);
        }
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let h = read_header(&mut file, file_len)?;

        let cluster_size = 1u64 << h.cluster_bits;
        let l2_entry_size = if h.extended_l2 { 16 } else { 8 };
        let l2_entries = cluster_size / l2_entry_size as u64;

        if h.l1_size > MAX_L1_ENTRIES {
            return Err(Qcow2Error::TableTooLarge(h.l1_size));
        }
        let l1_bytes = h.l1_size * 8;
        if h.l1_size > 0 {
            match h.l1_table_offset.checked_add(l1_bytes) {
                Some(end) if end <= file_len => {}
                _ => return Err(Qcow2Error::OffsetOutOfRange(h.l1_table_offset)),
            }
        }
        let mut raw = vec![0u8; l1_bytes as usize];
        if h.l1_size > 0 {
            file.seek(SeekFrom::Start(h.l1_table_offset))?;
            file.read_exact(&mut raw)?;
        }
        let l1_table = raw.chunks_exact(8).map(|c| be_u64(c, 0)).collect();

        let backing = match &h.backing_name {
            None => Backing::None,
            Some(name) => {
                let target = locate_backing(path, name)?;
                let mut probe = File::open(&target)?;
                let mut magic = [0u8; 4];
                let is_qcow2 = match h.backing_format.as_deref() {
                    Some("raw") => false,
                    Some("qcow2") => true,
                    // No declared format: look. A raw disk that happens to
                    // start with the qcow2 magic is not a case worth serving.
                    _ => probe.read_exact(&mut magic).is_ok() && u32::from_be_bytes(magic) == QCOW2_MAGIC,
                };
                if is_qcow2 {
                    Backing::Qcow2(Box::new(Layer::open(&target, depth + 1)?))
                } else {
                    let len = probe.metadata()?.len();
                    Backing::Raw { file: probe, len }
                }
            }
        };

        Ok(Layer {
            file,
            file_len,
            cluster_bits: h.cluster_bits,
            cluster_size,
            virtual_size: h.virtual_size,
            l1_table,
            l2_entries,
            l2_entry_size,
            subcluster_size: cluster_size / 32,
            compression: h.compression,
            l2_cache_offset: 0,
            l2_cache: Vec::new(),
            scratch: Vec::new(),
            backing,
        })
    }

    fn check(&self, offset: u64, len: u64) -> Result<()> {
        match offset.checked_add(len) {
            Some(end) if end <= self.file_len => Ok(()),
            _ => Err(Qcow2Error::OffsetOutOfRange(offset)),
        }
    }

    /// The L2 entry for a cluster of this layer, and its bitmap when the
    /// image uses extended L2 entries. `None` when no L2 table covers it.
    fn l2_entry(&mut self, cluster: u64) -> Result<Option<(u64, u64)>> {
        let l1_index = (cluster / self.l2_entries) as usize;
        let l2_index = (cluster % self.l2_entries) as usize;
        let Some(l1) = self.l1_table.get(l1_index) else { return Ok(None) };
        let l2_offset = l1 & OFFSET_MASK;
        if l2_offset == 0 {
            return Ok(None);
        }
        if l2_offset != self.l2_cache_offset || self.l2_cache.is_empty() {
            self.check(l2_offset, self.cluster_size)?;
            let mut raw = vec![0u8; self.cluster_size as usize];
            self.file.seek(SeekFrom::Start(l2_offset))?;
            self.file.read_exact(&mut raw)?;
            self.l2_cache = raw;
            self.l2_cache_offset = l2_offset;
        }
        let at = l2_index * self.l2_entry_size;
        let entry = be_u64(&self.l2_cache, at);
        let bitmap = if self.l2_entry_size == 16 { be_u64(&self.l2_cache, at + 8) } else { 0 };
        Ok(Some((entry, bitmap)))
    }

    /// Fill `buf` with what this layer's backing holds at a byte offset.
    fn read_backing(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        match &mut self.backing {
            Backing::None => buf.fill(0),
            Backing::Qcow2(layer) => layer.read_bytes(offset, buf)?,
            Backing::Raw { file, len } => {
                buf.fill(0);
                if offset < *len {
                    let take = ((*len - offset) as usize).min(buf.len());
                    file.seek(SeekFrom::Start(offset))?;
                    file.read_exact(&mut buf[..take])?;
                }
            }
        }
        Ok(())
    }

    /// Fill `buf` (one cluster, or the tail of the disk) with the contents
    /// of a cluster. Returns false when the whole cluster is known to be
    /// zeroes without having been read, so the caller can leave a hole.
    fn read_cluster(&mut self, cluster: u64, buf: &mut [u8]) -> Result<bool> {
        let start = cluster << self.cluster_bits;
        if start >= self.virtual_size {
            buf.fill(0);
            return Ok(false);
        }
        let Some((entry, bitmap)) = self.l2_entry(cluster)? else {
            return self.backing_or_zeroes(start, buf);
        };

        if entry & L2_COMPRESSED != 0 {
            self.read_compressed(cluster, entry, buf)?;
            return Ok(true);
        }

        let host = entry & OFFSET_MASK;
        if self.l2_entry_size == 8 {
            if entry & L2_ZERO != 0 {
                buf.fill(0);
                return Ok(false);
            }
            if host == 0 {
                return self.backing_or_zeroes(start, buf);
            }
            self.check(host, buf.len() as u64)?;
            self.file.seek(SeekFrom::Start(host))?;
            self.file.read_exact(buf)?;
            return Ok(true);
        }

        // Extended L2: each of the 32 subclusters is allocated here, zero,
        // or left to the backing file. Low half of the bitmap: allocated.
        // High half: reads as zeroes.
        let (alloc, zero) = (bitmap as u32, (bitmap >> 32) as u32);
        if alloc == 0 && zero == u32::MAX {
            buf.fill(0);
            return Ok(false);
        }
        if alloc == 0 && zero == 0 {
            return self.backing_or_zeroes(start, buf);
        }
        let sub = self.subcluster_size as usize;
        let mut any = false;
        for i in 0..32usize {
            let from = i * sub;
            if from >= buf.len() {
                break;
            }
            let to = (from + sub).min(buf.len());
            let piece = &mut buf[from..to];
            if zero >> i & 1 == 1 {
                piece.fill(0);
            } else if alloc >> i & 1 == 1 {
                if host == 0 {
                    return Err(Qcow2Error::OffsetOutOfRange(0));
                }
                let at = host + from as u64;
                match at.checked_add(piece.len() as u64) {
                    Some(end) if end <= self.file_len => {}
                    _ => return Err(Qcow2Error::OffsetOutOfRange(at)),
                }
                self.file.seek(SeekFrom::Start(at))?;
                self.file.read_exact(piece)?;
                any = true;
            } else {
                any |= match &self.backing {
                    Backing::None => {
                        piece.fill(0);
                        false
                    }
                    _ => {
                        self.read_backing(start + from as u64, piece)?;
                        true
                    }
                };
            }
        }
        Ok(any)
    }

    fn backing_or_zeroes(&mut self, start: u64, buf: &mut [u8]) -> Result<bool> {
        if let Backing::None = self.backing {
            buf.fill(0);
            return Ok(false);
        }
        self.read_backing(start, buf)?;
        Ok(true)
    }

    fn read_compressed(&mut self, cluster: u64, entry: u64, buf: &mut [u8]) -> Result<()> {
        // The descriptor packs a byte offset and a sector count. How many
        // bits each gets depends on the cluster size.
        let offset_bits = 62 - (self.cluster_bits - 8);
        let host = entry & ((1u64 << offset_bits) - 1);
        let sectors = (entry >> offset_bits) & ((1u64 << (62 - offset_bits)) - 1);
        let mut len = (sectors + 1) * 512 - (host & 511);
        if host >= self.file_len {
            return Err(Qcow2Error::OffsetOutOfRange(host));
        }
        // The count is rounded up to sectors and may run past the end of
        // the file for the last cluster written.
        len = len.min(self.file_len - host);

        self.scratch.resize(len as usize, 0);
        self.file.seek(SeekFrom::Start(host))?;
        self.file.read_exact(&mut self.scratch)?;

        // A compressed cluster always expands to one whole cluster. The
        // output is decoded into a cluster-sized buffer, never more.
        let mut full = vec![0u8; self.cluster_size as usize];
        let ok = match self.compression {
            Compression::Deflate => {
                let mut d = flate2::Decompress::new(false);
                matches!(
                    d.decompress(&self.scratch, &mut full, flate2::FlushDecompress::Finish),
                    Ok(flate2::Status::StreamEnd) | Ok(flate2::Status::Ok) | Ok(flate2::Status::BufError)
                ) && d.total_out() == self.cluster_size
            }
            Compression::Zstd => match ruzstd::StreamingDecoder::new(&self.scratch[..]) {
                Ok(mut d) => d.read_exact(&mut full).is_ok(),
                Err(_) => false,
            },
        };
        if !ok {
            return Err(Qcow2Error::BadCompressedCluster(cluster));
        }
        buf.copy_from_slice(&full[..buf.len()]);
        Ok(())
    }

    /// Read any byte range of the virtual disk of this layer. Past its end
    /// it reads as zeroes, which is what a larger overlay expects of a
    /// smaller backing image.
    fn read_bytes(&mut self, mut offset: u64, dst: &mut [u8]) -> Result<()> {
        let mut done = 0usize;
        let mut cluster_buf = vec![0u8; self.cluster_size as usize];
        while done < dst.len() {
            if offset >= self.virtual_size {
                dst[done..].fill(0);
                break;
            }
            let cluster = offset >> self.cluster_bits;
            let within = (offset & (self.cluster_size - 1)) as usize;
            let valid = (self.virtual_size - (cluster << self.cluster_bits)).min(self.cluster_size) as usize;
            self.read_cluster(cluster, &mut cluster_buf[..valid])?;
            let take = (valid - within).min(dst.len() - done);
            dst[done..done + take].copy_from_slice(&cluster_buf[within..within + take]);
            done += take;
            offset += take as u64;
        }
        Ok(())
    }
}

impl Qcow2Reader {
    /// Open an image and every image it depends on.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        Ok(Qcow2Reader { top: Layer::open(path.as_ref(), 0)? })
    }

    pub fn virtual_size(&self) -> u64 {
        self.top.virtual_size
    }

    pub fn cluster_size(&self) -> u64 {
        self.top.cluster_size
    }

    /// How many images the chain has, this one included.
    pub fn chain_len(&self) -> usize {
        let (mut n, mut layer) = (1, &self.top);
        loop {
            match &layer.backing {
                Backing::None => return n,
                Backing::Raw { .. } => return n + 1,
                Backing::Qcow2(next) => {
                    n += 1;
                    layer = next;
                }
            }
        }
    }

    /// Write the whole virtual disk to a raw file. Clusters that read as
    /// zeroes are left as holes, so the output takes the space of the data
    /// and no more. `progress` is called with bytes done and bytes in all.
    pub fn convert_to_raw_with<P: AsRef<Path>>(&mut self, out_path: P, mut progress: impl FnMut(u64, u64)) -> Result<ConvertStats> {
        let mut out = OpenOptions::new().create(true).write(true).truncate(true).open(out_path)?;
        let size = self.top.virtual_size;
        let cluster_size = self.top.cluster_size;
        let clusters = size.div_ceil(cluster_size);
        let mut buf = vec![0u8; cluster_size as usize];
        let mut written = 0u64;
        // Announce progress about a hundred times, whatever the size.
        let step = (clusters / 100).max(1);

        for c in 0..clusters {
            let pos = c * cluster_size;
            let len = cluster_size.min(size - pos) as usize;
            let has_data = self.top.read_cluster(c, &mut buf[..len])?;
            // Data that turns out to be all zeroes becomes a hole too: an
            // image filled by dd if=/dev/zero should not import at full size.
            if has_data && buf[..len].iter().any(|&b| b != 0) {
                out.seek(SeekFrom::Start(pos))?;
                out.write_all(&buf[..len])?;
                written += len as u64;
            }
            if c % step == 0 {
                progress(pos, size);
            }
        }
        out.set_len(size)?;
        out.flush()?;
        out.sync_all()?;
        progress(size, size);
        Ok(ConvertStats { virtual_size: size, written })
    }

    pub fn convert_to_raw<P: AsRef<Path>>(&mut self, out_path: P) -> Result<ConvertStats> {
        self.convert_to_raw_with(out_path, |_, _| {})
    }

    /// Read bytes at an offset of the virtual disk, for looking at an image
    /// (its partition table, say) without converting it.
    pub fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<()> {
        self.top.read_bytes(offset, dst)
    }
}
