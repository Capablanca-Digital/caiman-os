//! What the monitor notes of a disk between backups, as the API reads it.
//!
//! The monitor (`vmm/src/changed.rs`) keeps, for every disk it writes and
//! every store of backups the disk goes to, one bit a piece: set when the
//! piece was written since the backup the map counts from. A backup reads
//! only the pieces that are set and takes the others from that backup.
//!
//! A running machine's monitor gives the maps when asked (`changed cut`).
//! A machine that was shut down in order left them in `<disk>.changed`,
//! and this is what reads that file and writes it again once a backup of
//! the stopped machine is whole.
//!
//! Nothing here is gone by unless it is certainly in good order: a file
//! that says it is in use (its monitor did not end well), one for a disk
//! of another size, or one for another file than the disk is now, gives
//! no map, and the backup reads the disk whole.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The piece a map counts in: `CHUNK` of the store, `PIECE` of the monitor.
pub const PIECE: u64 = crate::backup_repo::CHUNK;
/// Maps a disk keeps, as the monitor does.
const MOST: usize = 4;

/// What changed on a disk since a backup: one bit a piece, set when the
/// piece was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Since {
    /// The backup the map counts from.
    pub base: String,
    pub words: Vec<u64>,
}

impl Since {
    pub fn has(&self, piece: u64) -> bool {
        self.words.get((piece / 64) as usize).is_none_or(|w| w >> (piece % 64) & 1 == 1)
    }

    #[cfg(test)]
    pub fn count(&self) -> u64 {
        self.words.iter().map(|w| w.count_ones() as u64).sum()
    }
}

pub fn file_of(disk: &Path) -> PathBuf {
    PathBuf::from(format!("{}.changed", disk.display()))
}

fn words_for(bytes: u64) -> usize {
    bytes.div_ceil(PIECE).div_ceil(64) as usize
}

fn hex(words: &[u64]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(words.len() * 16);
    for word in words {
        for byte in word.to_le_bytes() {
            let _ = write!(text, "{byte:02x}");
        }
    }
    text
}

fn from_hex(text: &str, words: usize) -> Option<Vec<u64>> {
    if text.len() != words * 16 || !text.is_ascii() {
        return None;
    }
    (0..words)
        .map(|w| {
            let mut bytes = [0u8; 8];
            for (b, byte) in bytes.iter_mut().enumerate() {
                let at = w * 16 + b * 2;
                *byte = u8::from_str_radix(&text[at..at + 2], 16).ok()?;
            }
            Some(u64::from_le_bytes(bytes))
        })
        .collect()
}

fn ino(disk: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(disk).ok().map(|m| m.ino())
}

/// Every map the file beside a disk holds, when it holds them in good
/// order for the disk as it is: store, backup, bits.
fn left(disk: &Path, bytes: u64) -> Option<Vec<(String, String, Vec<u64>)>> {
    let said: Value = serde_json::from_str(&std::fs::read_to_string(file_of(disk)).ok()?).ok()?;
    if said["version"] != 1 || said["inUse"] != false || said["bytes"] != bytes || said["piece"] != PIECE {
        return None;
    }
    if said["ino"] != json!(ino(disk)) {
        return None;
    }
    said["maps"]
        .as_array()?
        .iter()
        .map(|map| {
            let store = map["store"].as_str().filter(|s| !s.is_empty())?;
            Some((store.to_string(), map["base"].as_str()?.to_string(), from_hex(map["bits"].as_str()?, words_for(bytes))?))
        })
        .collect()
}

/// What changed on the disk of a stopped machine since its last backup
/// to `store`, if its monitor left that in good order. The caller holds
/// the disk, so no monitor has it.
pub fn of_stopped(disk: &Path, bytes: u64, store: &str) -> Option<Since> {
    left(disk, bytes)?.into_iter().find(|(s, _, _)| s == store).map(|(_, base, words)| Since { base, words })
}

/// A backup of the stopped machine to `store` is whole: nothing changed
/// since it, and the monitor that runs the machine next counts from it.
/// What the file says of other stores stays. Only with the disk held.
pub fn count_from(disk: &Path, bytes: u64, store: &str, backup: &str) -> Result<()> {
    let mut maps: Vec<(String, String, Vec<u64>)> = left(disk, bytes).unwrap_or_default().into_iter().filter(|(s, _, _)| s != store).collect();
    maps.truncate(MOST - 1);
    maps.push((store.to_string(), backup.to_string(), vec![0; words_for(bytes)]));
    let maps: Vec<Value> = maps.iter().map(|(store, base, words)| json!({ "store": store, "base": base, "bits": hex(words) })).collect();
    let said = json!({ "version": 1, "inUse": false, "bytes": bytes, "piece": PIECE, "ino": ino(disk), "maps": maps });
    let path = file_of(disk);
    let partial = PathBuf::from(format!("{}.partial", path.display()));
    (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&partial)?;
        file.write_all(said.to_string().as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&partial, &path)?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    })()
    .with_context(|| format!("writing {}", path.display()))
}

/// The disk is no longer what was noted: it was put back from a snapshot
/// or a backup, or grown. Whatever was noted of it is thrown away.
pub fn forget(disk: &Path) {
    let _ = std::fs::remove_file(file_of(disk));
}

/// What a monitor answered to `changed cut`: for each disk it writes, by
/// its path, what changed since the last backup to the store. A disk with
/// no map yet is not in it.
pub fn cut(answer: &str) -> Vec<(String, Since)> {
    let Ok(Value::Array(disks)) = serde_json::from_str::<Value>(answer) else { return Vec::new() };
    disks
        .iter()
        .filter_map(|d| {
            if d["piece"] != PIECE {
                return None;
            }
            let words = from_hex(d["bits"].as_str()?, words_for(d["bytes"].as_u64()?))?;
            Some((d["disk"].as_str()?.to_string(), Since { base: d["base"].as_str()?.to_string(), words }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(name: &str, mib: u64) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-api-changed-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("disk.img");
        std::fs::File::create(&path).unwrap().set_len(mib << 20).unwrap();
        path
    }

    #[test]
    fn a_stopped_machine_counts_from_its_backup_and_each_store_has_its_own() {
        let disk = disk("count", 300);
        assert_eq!(of_stopped(&disk, 300 << 20, "bs-a"), None, "no file, no map");
        count_from(&disk, 300 << 20, "bs-a", "bk-1").unwrap();
        count_from(&disk, 300 << 20, "bs-b", "bk-2").unwrap();
        let a = of_stopped(&disk, 300 << 20, "bs-a").unwrap();
        assert_eq!((a.base.as_str(), a.count(), a.words.len()), ("bk-1", 0, 2));
        assert_eq!(of_stopped(&disk, 300 << 20, "bs-b").unwrap().base, "bk-2");
        count_from(&disk, 300 << 20, "bs-a", "bk-3").unwrap();
        assert_eq!(of_stopped(&disk, 300 << 20, "bs-a").unwrap().base, "bk-3");
        assert_eq!(of_stopped(&disk, 300 << 20, "bs-b").unwrap().base, "bk-2");
        assert_eq!(of_stopped(&disk, 300 << 20, "bs-c"), None);
    }

    #[test]
    fn a_file_in_use_or_for_another_disk_gives_no_map() {
        let disk = disk("order", 64);
        count_from(&disk, 64 << 20, "bs-a", "bk-1").unwrap();
        // Grown.
        assert_eq!(of_stopped(&disk, 128 << 20, "bs-a"), None);
        // Another file in its place.
        let other = disk.with_extension("other");
        std::fs::File::create(&other).unwrap().set_len(64 << 20).unwrap();
        std::fs::rename(&other, &disk).unwrap();
        assert_eq!(of_stopped(&disk, 64 << 20, "bs-a"), None);
        // Its monitor did not end well.
        count_from(&disk, 64 << 20, "bs-a", "bk-1").unwrap();
        assert!(of_stopped(&disk, 64 << 20, "bs-a").is_some());
        std::fs::write(file_of(&disk), r#"{"version":1,"inUse":true}"#).unwrap();
        assert_eq!(of_stopped(&disk, 64 << 20, "bs-a"), None);
        // Thrown away.
        count_from(&disk, 64 << 20, "bs-a", "bk-1").unwrap();
        forget(&disk);
        assert_eq!(of_stopped(&disk, 64 << 20, "bs-a"), None);
    }

    #[test]
    fn what_a_monitor_answers_is_read_and_a_piece_beyond_the_map_counts_as_written() {
        let answer = r#"[{"base":"bk-9","bits":"0500000000000000","bytes":67108864,"changed":2,"disk":"/d/boot.img","piece":4194304,"pieces":16},{"base":null,"bits":null,"bytes":67108864,"changed":null,"disk":"/d/disk-1.img","piece":4194304,"pieces":16}]"#;
        let maps = cut(answer);
        assert_eq!(maps.len(), 1);
        let (path, since) = &maps[0];
        assert_eq!((path.as_str(), since.base.as_str(), since.count()), ("/d/boot.img", "bk-9", 2));
        assert!(since.has(0) && !since.has(1) && since.has(2) && !since.has(15));
        assert!(since.has(64), "what the map does not reach is read");
        assert!(cut("not json").is_empty());
    }
}
