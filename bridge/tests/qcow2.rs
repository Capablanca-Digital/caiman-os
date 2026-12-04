//! The reader against images made by qemu-img.
//!
//! tests/fixtures/make.sh builds the images and prints, for each, the
//! checksum of the raw disk qemu-img itself converts it to. Those checksums
//! are the expectations below: our output has to be the same bytes.

use caiman_bridge::{Qcow2Error, Qcow2Reader};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const DISK: &str = "146ce5dd39bf3a560111d496a77d388a63c46f08d16650b1426ed4560d0a3301";
const SIZE: u64 = 2 * 1024 * 1024;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// A directory of its own for one test, removed when the test ends.
struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Scratch {
        // Tests run in parallel and two of them convert the same fixture, so
        // the name alone is not enough to keep their directories apart.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("caiman-bridge-{}-{n}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap();
    Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn convert(name: &str) -> (String, caiman_bridge::ConvertStats) {
    let scratch = Scratch::new(name);
    let out = scratch.path("out.raw");
    let mut reader = Qcow2Reader::open(fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    let stats = reader.convert_to_raw(&out).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(std::fs::metadata(&out).unwrap().len(), stats.virtual_size);
    (sha(&out), stats)
}

#[test]
fn every_variant_converts_to_the_bytes_qemu_img_produces() {
    for (name, expected) in [
        ("plain.qcow2", DISK),
        ("v2.qcow2", DISK),
        ("zlib.qcow2", DISK),
        ("zstd.qcow2", DISK),
        ("zlib-4k.qcow2", DISK),
        ("small-512.qcow2", DISK),
        ("extl2.qcow2", DISK),
    ] {
        let (got, stats) = convert(name);
        assert_eq!(got, expected, "{name}");
        assert_eq!(stats.virtual_size, SIZE, "{name}");
    }
}

#[test]
fn a_chain_of_three_images_is_followed_down_to_a_raw_base() {
    // top.qcow2 over mid.qcow2 over base.raw; the base is half the size of
    // the disk, and both overlays wrote over parts of it.
    let mut reader = Qcow2Reader::open(fixture("top.qcow2")).unwrap();
    assert_eq!(reader.chain_len(), 3);
    drop(reader.read_at(0, &mut [0u8; 16]));
    let (got, _) = convert("top.qcow2");
    assert_eq!(got, "d3ac5dd034bf39c17057d6654f9001356277a93fb3b7f8a47950c8373db35155");
}

#[test]
fn subclusters_take_each_piece_from_the_right_place() {
    // sub.qcow2 has extended L2 entries and was written in pieces smaller
    // than a cluster: within one cluster some subclusters are its own, some
    // are zero and the rest come from the backing image.
    let (got, _) = convert("sub.qcow2");
    assert_eq!(got, "f18fedfe808e639ca53fbfbd4672098f10c8e7a14ab5950ad8032d8c6154eee7");
}

#[test]
fn zeroes_are_left_as_holes() {
    let (_, stats) = convert("plain.qcow2");
    // The fixture holds about 250 kB of data in a 2 MiB disk.
    assert!(stats.written < SIZE / 2, "wrote {} of {}", stats.written, SIZE);
    assert!(stats.written > 200_000);
}

#[test]
fn read_at_returns_the_same_bytes_as_a_conversion() {
    let scratch = Scratch::new("read-at");
    let out = scratch.path("out.raw");
    Qcow2Reader::open(fixture("zstd.qcow2")).unwrap().convert_to_raw(&out).unwrap();
    let whole = std::fs::read(&out).unwrap();
    let mut reader = Qcow2Reader::open(fixture("zstd.qcow2")).unwrap();
    for (offset, len) in [(0u64, 512usize), (65_530, 20), (1_048_576 + 12_000, 70_500), (SIZE - 512, 512), (SIZE - 10, 10)] {
        let mut buf = vec![0xEEu8; len];
        reader.read_at(offset, &mut buf).unwrap();
        assert_eq!(buf, whole[offset as usize..offset as usize + len], "offset {offset}");
    }
    // Past the end of the disk there is nothing but zeroes.
    let mut tail = vec![0xEEu8; 64];
    reader.read_at(SIZE - 32, &mut tail).unwrap();
    assert_eq!(&tail[32..], &[0u8; 32]);
}

#[test]
fn progress_ends_at_the_full_size() {
    let scratch = Scratch::new("progress");
    let mut last = (0, 0);
    let mut calls = 0;
    Qcow2Reader::open(fixture("zlib-4k.qcow2"))
        .unwrap()
        .convert_to_raw_with(scratch.path("out.raw"), |done, total| {
            assert!(done >= last.0 && done <= total);
            last = (done, total);
            calls += 1;
        })
        .unwrap();
    assert_eq!(last, (SIZE, SIZE));
    assert!(calls > 50 && calls < 200, "{calls} calls");
}

// ── What an import must refuse ────────────────────────────────────────────

fn open_err(path: &Path) -> Qcow2Error {
    match Qcow2Reader::open(path) {
        Ok(_) => panic!("{} opened", path.display()),
        Err(e) => e,
    }
}

/// A backing file is named by the image, and the image comes from someone
/// else. Following the name anywhere would let a crafted image copy any file
/// of the node into the new virtual machine.
#[test]
fn a_backing_file_outside_the_image_directory_is_refused() {
    let scratch = Scratch::new("escape");
    std::fs::create_dir_all(scratch.path("in")).unwrap();
    std::fs::write(scratch.path("outside.raw"), b"a secret of the node").unwrap();

    // "../outside.raw"
    let image = scratch.path("in/escape-relative.qcow2");
    std::fs::copy(fixture("escape-relative.qcow2"), &image).unwrap();
    assert!(matches!(open_err(&image), Qcow2Error::BackingOutsideDirectory(_)), "relative path");

    // "/etc/hostname"
    let image = scratch.path("in/escape-absolute.qcow2");
    std::fs::copy(fixture("escape-absolute.qcow2"), &image).unwrap();
    let err = open_err(&image);
    assert!(matches!(err, Qcow2Error::BackingOutsideDirectory(_) | Qcow2Error::BackingMissing(_)), "absolute path: {err}");

    // "link.raw", a link in the directory that points out of it
    let image = scratch.path("in/escape-link.qcow2");
    std::fs::copy(fixture("escape-link.qcow2"), &image).unwrap();
    std::os::unix::fs::symlink(scratch.path("outside.raw"), scratch.path("in/link.raw")).unwrap();
    assert!(matches!(open_err(&image), Qcow2Error::BackingOutsideDirectory(_)), "link");
}

#[test]
fn a_missing_backing_file_is_named_in_the_error() {
    let scratch = Scratch::new("missing");
    let image = scratch.path("top.qcow2");
    std::fs::copy(fixture("top.qcow2"), &image).unwrap();
    let err = open_err(&image);
    assert!(matches!(err, Qcow2Error::BackingMissing(_)), "{err}");
    assert!(err.to_string().contains("mid.qcow2"), "{err}");
}

/// Copies plain.qcow2 with some bytes of it replaced.
fn damaged(scratch: &Scratch, edit: impl FnOnce(&mut Vec<u8>)) -> PathBuf {
    let mut bytes = std::fs::read(fixture("plain.qcow2")).unwrap();
    edit(&mut bytes);
    let path = scratch.path("damaged.qcow2");
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn damaged_and_hostile_headers_are_refused_not_followed() {
    let s = Scratch::new("headers");
    assert!(matches!(open_err(&damaged(&s, |b| b[0] = b'X')), Qcow2Error::BadMagic(_)));
    assert!(matches!(open_err(&damaged(&s, |b| b[7] = 9)), Qcow2Error::UnsupportedVersion(9)));
    assert!(matches!(open_err(&damaged(&s, |b| b.truncate(40))), Qcow2Error::TruncatedHeader));
    assert!(matches!(open_err(&damaged(&s, |b| b[23] = 40)), Qcow2Error::BadClusterBits(40)));
    assert!(matches!(open_err(&damaged(&s, |b| b[35] = 1)), Qcow2Error::Encrypted(1)));
    // incompatible features: corrupt, external data file, one from the future
    assert!(matches!(open_err(&damaged(&s, |b| b[79] |= 0x02)), Qcow2Error::Corrupt));
    assert!(matches!(open_err(&damaged(&s, |b| b[79] |= 0x04)), Qcow2Error::ExternalDataFile));
    assert!(matches!(open_err(&damaged(&s, |b| b[72] |= 0x80)), Qcow2Error::UnsupportedIncompatibleFeatures(_)));
    // an L1 table of four billion entries, and one that starts past the end
    assert!(matches!(open_err(&damaged(&s, |b| b[36..40].fill(0xFF))), Qcow2Error::TableTooLarge(_)));
    assert!(matches!(open_err(&damaged(&s, |b| b[40..48].copy_from_slice(&u64::MAX.to_be_bytes()))), Qcow2Error::OffsetOutOfRange(_)));
}

#[test]
fn a_truncated_image_fails_instead_of_inventing_data() {
    let s = Scratch::new("truncated");
    let path = damaged(&s, |b| b.truncate(b.len() / 2));
    // The header and tables may still be there; the data is not.
    let outcome = Qcow2Reader::open(&path).and_then(|mut r| r.convert_to_raw(s.path("out.raw")));
    assert!(matches!(outcome, Err(Qcow2Error::OffsetOutOfRange(_))), "{outcome:?}");
}

#[test]
fn garbage_in_a_compressed_cluster_is_an_error() {
    let s = Scratch::new("garbage");
    let mut bytes = std::fs::read(fixture("zlib.qcow2")).unwrap();
    // In this fixture the compressed clusters start at 0x50000, after the
    // tables (make.sh keeps the layout stable). Spoil the first one.
    bytes[0x50000..0x500c0].fill(0xFF);
    let path = s.path("garbage.qcow2");
    std::fs::write(&path, bytes).unwrap();
    let outcome = Qcow2Reader::open(&path).and_then(|mut r| r.convert_to_raw(s.path("out.raw")));
    assert!(matches!(outcome, Err(Qcow2Error::BadCompressedCluster(_))), "{outcome:?}");
}

// ── Any image, whatever its format ────────────────────────────────────────

#[test]
fn the_format_comes_from_the_file_not_from_its_name() {
    use caiman_bridge::{import_disk, inspect, DiskFormat};
    let s = Scratch::new("formats");

    // A qcow2 image under a misleading name is still read as qcow2.
    let lying = s.path("disk.raw");
    std::fs::copy(fixture("zstd.qcow2"), &lying).unwrap();
    let info = inspect(&lying).unwrap();
    assert_eq!((info.format, info.virtual_size), (DiskFormat::Qcow2, SIZE));
    let (format, stats) = import_disk(&lying, s.path("a.raw"), |_, _| {}).unwrap();
    assert_eq!(format, DiskFormat::Qcow2);
    assert_eq!(sha(&s.path("a.raw")), DISK);
    assert!(stats.written < SIZE / 2);

    // A raw disk is copied, and its zeroes become holes too.
    let (format, stats) = import_disk(s.path("a.raw"), s.path("b.raw"), |_, _| {}).unwrap();
    assert_eq!(format, DiskFormat::Raw);
    assert_eq!(sha(&s.path("b.raw")), DISK);
    assert_eq!(stats.virtual_size, SIZE);
    assert!(stats.written <= SIZE / 2, "wrote {}", stats.written);
}

#[test]
fn formats_we_cannot_read_are_named_not_copied_as_if_raw() {
    let s = Scratch::new("foreign");
    for (magic, name) in [(&b"KDMV\x01\x00\x00\x00"[..], "VMDK"), (&b"vhdxfile"[..], "VHDX"), (&b"conectix"[..], "VHD")] {
        let path = s.path("image");
        let mut bytes = magic.to_vec();
        bytes.resize(4096, 0);
        std::fs::write(&path, bytes).unwrap();
        let err = caiman_bridge::inspect(&path).unwrap_err().to_string();
        assert!(err.contains(name), "{name}: {err}");
    }
}
