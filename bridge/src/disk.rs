// One entry point for "a disk image arrived, make it a disk the VMM takes".
//
// The format is read from the file, never from its name: a name is whatever
// the sender chose. A file that does not start with the qcow2 magic is taken
// as a raw disk, which is what every other format looks like to us for now
// (VMDK and VHDX are not read yet and would be copied as they are, so they
// are named and refused).

use crate::qcow2::{ConvertStats, Qcow2Error, Qcow2Reader, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskFormat {
    Qcow2,
    Raw,
}

impl DiskFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            DiskFormat::Qcow2 => "qcow2",
            DiskFormat::Raw => "raw",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskInfo {
    pub format: DiskFormat,
    /// Size of the disk the guest will see.
    pub virtual_size: u64,
}

/// Formats we recognise only to say we cannot read them.
fn foreign_format(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"KDMV") || head.starts_with(b"# Disk DescriptorFile") {
        Some("VMDK")
    } else if head.starts_with(b"vhdxfile") {
        Some("VHDX")
    } else if head.starts_with(b"conectix") {
        Some("VHD")
    } else if head.starts_with(b"<<< Oracle VM VirtualBox Disk Image >>>") || head.get(64..68) == Some(&[0x7f, 0x10, 0xda, 0xbe]) {
        Some("VDI")
    } else {
        None
    }
}

/// What an image is and how large a disk it holds, without converting it.
pub fn inspect<P: AsRef<Path>>(path: P) -> Result<DiskInfo> {
    let path = path.as_ref();
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = [0u8; 68];
    let got = file.read(&mut head)?;
    if head[..got].starts_with(b"QFI\xfb") {
        let reader = Qcow2Reader::open(path)?;
        return Ok(DiskInfo { format: DiskFormat::Qcow2, virtual_size: reader.virtual_size() });
    }
    if let Some(name) = foreign_format(&head[..got]) {
        return Err(Qcow2Error::UnsupportedFormat(name));
    }
    Ok(DiskInfo { format: DiskFormat::Raw, virtual_size: len })
}

/// Turn an image into a raw disk at `out`. Zeroes become holes whatever the
/// source format. `progress` gets bytes done and bytes in all.
pub fn import_disk<P: AsRef<Path>, Q: AsRef<Path>>(src: P, out: Q, mut progress: impl FnMut(u64, u64)) -> Result<(DiskFormat, ConvertStats)> {
    let info = inspect(&src)?;
    match info.format {
        DiskFormat::Qcow2 => {
            let stats = Qcow2Reader::open(&src)?.convert_to_raw_with(out, progress)?;
            Ok((DiskFormat::Qcow2, stats))
        }
        DiskFormat::Raw => {
            const CHUNK: usize = 1 << 20;
            const BLOCK: usize = 64 * 1024;
            let mut input = File::open(&src)?;
            let mut output = OpenOptions::new().create(true).write(true).truncate(true).open(out)?;
            let size = info.virtual_size;
            let mut buf = vec![0u8; CHUNK];
            let (mut pos, mut written) = (0u64, 0u64);
            let step = (size / CHUNK as u64 / 100).max(1);
            let mut n = 0u64;
            while pos < size {
                let len = (size - pos).min(CHUNK as u64) as usize;
                input.read_exact(&mut buf[..len])?;
                // Holes are decided in 64 KiB pieces, the grain of a default
                // qcow2 cluster, so both formats import equally sparse.
                for (i, piece) in buf[..len].chunks(BLOCK).enumerate() {
                    if piece.iter().any(|&b| b != 0) {
                        output.seek(SeekFrom::Start(pos + (i * BLOCK) as u64))?;
                        output.write_all(piece)?;
                        written += piece.len() as u64;
                    }
                }
                if n % step == 0 {
                    progress(pos, size);
                }
                pos += len as u64;
                n += 1;
            }
            output.set_len(size)?;
            output.sync_all()?;
            progress(size, size);
            Ok((DiskFormat::Raw, ConvertStats { virtual_size: size, written }))
        }
    }
}
