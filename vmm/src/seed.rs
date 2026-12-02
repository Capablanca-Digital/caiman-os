//! Cloud-init seed disk.
//!
//! Imported guests carry no credentials and no network settings of ours.
//! cloud-init's "NoCloud" source solves both without a network: at first
//! boot it looks for a filesystem labelled `CIDATA` holding `meta-data`,
//! `user-data` and optionally `network-config`. This module builds that
//! filesystem as a small FAT12 image, which the VMM attaches as a second,
//! read-only disk. Linux distributions and FreeBSD both read it.
//!
//! The image has the geometry of a 1.44 MB floppy: one sector per cluster,
//! two FATs, a fixed root directory. File names such as `meta-data` do not
//! fit the 8.3 scheme, so each file gets VFAT long-name entries.

use anyhow::{bail, Context, Result};
use std::path::Path;

const SECTOR: usize = 512;
const TOTAL_SECTORS: usize = 2880;
const RESERVED_SECTORS: usize = 1;
const FAT_COUNT: usize = 2;
const FAT_SECTORS: usize = 9;
const ROOT_ENTRIES: usize = 112;
const ROOT_SECTORS: usize = ROOT_ENTRIES * 32 / SECTOR;
const DATA_START: usize = RESERVED_SECTORS + FAT_COUNT * FAT_SECTORS + ROOT_SECTORS;
const CLUSTERS: usize = TOTAL_SECTORS - DATA_START;
const VOLUME_LABEL: &[u8; 11] = b"CIDATA     ";

const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LONG_NAME: u8 = 0x0F;
const FAT12_END: u16 = 0xFFF;
const FAT_EPOCH_DATE: u16 = (1 << 5) | 1; // month 1, day 1, year 1980

/// Files cloud-init reads from a NoCloud seed. Anything else in the
/// directory is left out.
const SEED_FILES: [&str; 4] = ["meta-data", "user-data", "network-config", "vendor-data"];

/// Build the seed image from the cloud-init files found in `dir`.
pub fn build_from_dir(dir: &Path) -> Result<Vec<u8>> {
    let mut files = Vec::new();
    for name in SEED_FILES {
        let path = dir.join(name);
        if path.is_file() {
            let data = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            files.push((name, data));
        }
    }
    // cloud-init ignores a seed that lacks either of these two.
    for required in ["meta-data", "user-data"] {
        if !files.iter().any(|(n, _)| *n == required) {
            bail!("cloud-init seed {}: missing {required}", dir.display());
        }
    }
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    build(&refs)
}

/// Build a FAT12 image labelled `CIDATA` holding `files` in its root.
pub fn build(files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let mut img = vec![0u8; TOTAL_SECTORS * SECTOR];
    write_boot_sector(&mut img);

    let mut fat = vec![0u8; FAT_SECTORS * SECTOR];
    set_fat(&mut fat, 0, 0xFF0); // media descriptor
    set_fat(&mut fat, 1, FAT12_END);

    let mut root: Vec<[u8; 32]> = Vec::new();
    let mut label = [0u8; 32];
    label[..11].copy_from_slice(VOLUME_LABEL);
    label[11] = ATTR_VOLUME_ID;
    root.push(label);

    let mut next_cluster = 2usize;
    for (index, (name, data)) in files.iter().enumerate() {
        let clusters = data.len().div_ceil(SECTOR);
        if next_cluster + clusters > CLUSTERS + 2 {
            bail!("cloud-init seed: files do not fit in {} KiB", CLUSTERS * SECTOR / 1024);
        }
        let first = if clusters == 0 { 0 } else { next_cluster };
        for i in 0..clusters {
            let c = next_cluster + i;
            let link = if i + 1 == clusters { FAT12_END } else { (c + 1) as u16 };
            set_fat(&mut fat, c, link);
            let start = (DATA_START + c - 2) * SECTOR;
            let chunk = &data[i * SECTOR..data.len().min((i + 1) * SECTOR)];
            img[start..start + chunk.len()].copy_from_slice(chunk);
        }
        next_cluster += clusters;

        let short = short_name(name, index + 1);
        root.extend(long_name_entries(name, &short)?);
        let mut entry = [0u8; 32];
        entry[..11].copy_from_slice(&short);
        entry[11] = ATTR_ARCHIVE;
        // A zero date is not a valid FAT date; use the epoch, 1980-01-01.
        entry[16..18].copy_from_slice(&FAT_EPOCH_DATE.to_le_bytes());
        entry[24..26].copy_from_slice(&FAT_EPOCH_DATE.to_le_bytes());
        entry[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        entry[28..32].copy_from_slice(&(data.len() as u32).to_le_bytes());
        root.push(entry);
    }
    if root.len() > ROOT_ENTRIES {
        bail!("cloud-init seed: too many files");
    }

    for copy in 0..FAT_COUNT {
        let start = (RESERVED_SECTORS + copy * FAT_SECTORS) * SECTOR;
        img[start..start + fat.len()].copy_from_slice(&fat);
    }
    let root_start = (RESERVED_SECTORS + FAT_COUNT * FAT_SECTORS) * SECTOR;
    for (i, entry) in root.iter().enumerate() {
        img[root_start + i * 32..root_start + (i + 1) * 32].copy_from_slice(entry);
    }
    Ok(img)
}

fn write_boot_sector(img: &mut [u8]) {
    let b = &mut img[..SECTOR];
    b[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    b[3..11].copy_from_slice(b"CAIMAN  ");
    b[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    b[13] = 1; // sectors per cluster
    b[14..16].copy_from_slice(&(RESERVED_SECTORS as u16).to_le_bytes());
    b[16] = FAT_COUNT as u8;
    b[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
    b[19..21].copy_from_slice(&(TOTAL_SECTORS as u16).to_le_bytes());
    b[21] = 0xF0; // media descriptor, repeated in FAT[0]
    b[22..24].copy_from_slice(&(FAT_SECTORS as u16).to_le_bytes());
    b[24..26].copy_from_slice(&18u16.to_le_bytes()); // sectors per track
    b[26..28].copy_from_slice(&2u16.to_le_bytes()); // heads
    b[38] = 0x29; // extended boot signature: the three fields below are valid
    b[39..43].copy_from_slice(&0xCA1D_A7A0u32.to_le_bytes()); // volume id
    b[43..54].copy_from_slice(VOLUME_LABEL);
    b[54..62].copy_from_slice(b"FAT12   ");
    b[510] = 0x55;
    b[511] = 0xAA;
}

/// FAT12 packs two 12-bit entries into three bytes.
fn set_fat(fat: &mut [u8], cluster: usize, value: u16) {
    let i = cluster * 3 / 2;
    if cluster % 2 == 0 {
        fat[i] = value as u8;
        fat[i + 1] = (fat[i + 1] & 0xF0) | ((value >> 8) as u8 & 0x0F);
    } else {
        fat[i] = (fat[i] & 0x0F) | ((value << 4) as u8);
        fat[i + 1] = (value >> 4) as u8;
    }
}

/// The 8.3 alias that accompanies a long name: `META-D~1`, no extension.
fn short_name(name: &str, ordinal: usize) -> [u8; 11] {
    let mut short = [b' '; 11];
    let tail = format!("~{ordinal}");
    let base: Vec<u8> = name
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
        .map(|b| b.to_ascii_uppercase())
        .take(8 - tail.len())
        .collect();
    short[..base.len()].copy_from_slice(&base);
    short[base.len()..base.len() + tail.len()].copy_from_slice(tail.as_bytes());
    short
}

fn short_name_checksum(short: &[u8; 11]) -> u8 {
    short.iter().fold(0u8, |sum, &c| (sum >> 1 | sum << 7).wrapping_add(c))
}

/// VFAT long-name entries for `name`, in on-disk order (last piece first).
fn long_name_entries(name: &str, short: &[u8; 11]) -> Result<Vec<[u8; 32]>> {
    let mut units: Vec<u16> = name.encode_utf16().collect();
    if units.is_empty() || units.len() > 255 {
        bail!("cloud-init seed: bad file name {name:?}");
    }
    // A name that does not fill its last entry is NUL-terminated and the
    // rest of that entry is padded with 0xFFFF.
    if units.len() % 13 != 0 {
        units.push(0);
        while units.len() % 13 != 0 {
            units.push(0xFFFF);
        }
    }
    let checksum = short_name_checksum(short);
    let pieces = units.len() / 13;
    let mut entries = Vec::with_capacity(pieces);
    for seq in (1..=pieces).rev() {
        let chunk = &units[(seq - 1) * 13..seq * 13];
        let mut e = [0u8; 32];
        e[0] = seq as u8 | if seq == pieces { 0x40 } else { 0 };
        e[11] = ATTR_LONG_NAME;
        e[13] = checksum;
        for (i, unit) in chunk.iter().enumerate() {
            let at = match i {
                0..=4 => 1 + i * 2,
                5..=10 => 14 + (i - 5) * 2,
                _ => 28 + (i - 11) * 2,
            };
            e[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        entries.push(e);
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fat_entry(img: &[u8], cluster: usize) -> u16 {
        let fat = &img[RESERVED_SECTORS * SECTOR..];
        let i = cluster * 3 / 2;
        let pair = u16::from_le_bytes([fat[i], fat[i + 1]]);
        if cluster % 2 == 0 { pair & 0xFFF } else { pair >> 4 }
    }

    /// Read the image back the way a FAT driver would: long names from the
    /// root directory, contents by following the cluster chain.
    fn read_back(img: &[u8]) -> Vec<(String, Vec<u8>)> {
        let root = (RESERVED_SECTORS + FAT_COUNT * FAT_SECTORS) * SECTOR;
        let mut out = Vec::new();
        let mut long: Vec<u16> = Vec::new();
        let mut long_sum = None;
        for i in 0..ROOT_ENTRIES {
            let e = &img[root + i * 32..root + (i + 1) * 32];
            if e[0] == 0 {
                break;
            }
            if e[11] == ATTR_LONG_NAME {
                let mut piece = Vec::new();
                for at in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30] {
                    piece.push(u16::from_le_bytes([e[at], e[at + 1]]));
                }
                piece.extend(long.drain(..));
                long = piece;
                long_sum = Some(e[13]);
                continue;
            }
            if e[11] & ATTR_VOLUME_ID != 0 {
                continue;
            }
            let short: [u8; 11] = e[..11].try_into().unwrap();
            assert_eq!(long_sum.take(), Some(short_name_checksum(&short)), "long name bound to its 8.3 entry");
            let name: Vec<u16> = long.drain(..).take_while(|&u| u != 0).collect();
            let size = u32::from_le_bytes(e[28..32].try_into().unwrap()) as usize;
            let mut cluster = u16::from_le_bytes([e[26], e[27]]) as usize;
            let mut data = Vec::new();
            while (2..0xFF8).contains(&cluster) {
                let start = (DATA_START + cluster - 2) * SECTOR;
                data.extend_from_slice(&img[start..start + SECTOR]);
                cluster = fat_entry(img, cluster) as usize;
            }
            data.truncate(size);
            out.push((String::from_utf16(&name).unwrap(), data));
        }
        out
    }

    #[test]
    fn files_come_back_with_their_long_names_and_contents() {
        let user_data: Vec<u8> = (0..1500u32).map(|i| b'a' + (i % 26) as u8).collect();
        let files: [(&str, &[u8]); 3] = [
            ("meta-data", b"instance-id: vm-1\n"),
            ("user-data", &user_data),
            ("network-config", b"version: 2\n"),
        ];
        let img = build(&files).unwrap();
        let got = read_back(&img);
        assert_eq!(got.len(), 3);
        for ((name, data), (got_name, got_data)) in files.iter().zip(&got) {
            assert_eq!(got_name, name);
            assert_eq!(got_data.as_slice(), *data);
        }
    }

    #[test]
    fn the_volume_is_a_fat12_floppy_labelled_cidata() {
        let img = build(&[("meta-data", b"x"), ("user-data", b"y")]).unwrap();
        assert_eq!(img.len(), 1_474_560);
        assert_eq!(&img[510..512], &[0x55, 0xAA]);
        assert_eq!(&img[43..54], b"CIDATA     ");
        assert_eq!(&img[54..62], b"FAT12   ");
        let root = (RESERVED_SECTORS + FAT_COUNT * FAT_SECTORS) * SECTOR;
        assert_eq!(&img[root..root + 11], b"CIDATA     ");
        assert_eq!(img[root + 11], ATTR_VOLUME_ID);
        // Both FAT copies are identical.
        let fat = RESERVED_SECTORS * SECTOR;
        let len = FAT_SECTORS * SECTOR;
        assert_eq!(img[fat..fat + len], img[fat + len..fat + 2 * len]);
        assert_eq!(fat_entry(&img, 0), 0xFF0);
    }

    #[test]
    fn short_names_are_valid_and_distinct() {
        let a = short_name("meta-data", 1);
        let b = short_name("network-config", 3);
        assert_eq!(&a, b"META-D~1   ");
        assert_eq!(&b, b"NETWOR~3   ");
    }

    #[test]
    fn an_empty_file_has_no_cluster() {
        let img = build(&[("meta-data", b""), ("user-data", b"z")]).unwrap();
        let got = read_back(&img);
        assert_eq!(got[0], ("meta-data".to_string(), vec![]));
        assert_eq!(got[1].1, b"z");
    }

    #[test]
    fn files_too_big_for_the_image_are_refused() {
        let big = vec![0u8; 2 * 1024 * 1024];
        assert!(build(&[("user-data", &big)]).is_err());
    }

    #[test]
    fn a_directory_without_user_data_is_refused() {
        let dir = std::env::temp_dir().join(format!("caiman-seed-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meta-data"), "instance-id: x\n").unwrap();
        assert!(build_from_dir(&dir).is_err());
        std::fs::write(dir.join("user-data"), "#cloud-config\n").unwrap();
        assert!(build_from_dir(&dir).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Writes an image for inspection with external tools:
    /// CAIMAN_SEED_OUT=/tmp/seed.img cargo test -p caiman-vmm dump_seed -- --ignored
    #[test]
    #[ignore]
    fn dump_seed() {
        let out = std::env::var("CAIMAN_SEED_OUT").expect("CAIMAN_SEED_OUT");
        let user: Vec<u8> = b"#cloud-config\npassword: caiman\n".iter().copied().cycle().take(3000).collect();
        let img = build(&[("meta-data", b"instance-id: vm-1\n"), ("user-data", &user), ("network-config", b"version: 2\n")]).unwrap();
        std::fs::write(out, img).unwrap();
    }
}
