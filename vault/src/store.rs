//! What the vault keeps, on its own disk.
//!
//! One directory per cluster, laid out as a store of backups is:
//!
//! ```text
//! clusters/<cluster>/chunks/ab/cd/<sha256>            a piece, packed
//! clusters/<cluster>/backups/<machine>/<backup>/      meta.json, machine.json, <disk>.idx
//!                                              vault.json   until when the vault keeps it
//! ```
//!
//! Nothing here deletes because it was asked to: there is no such
//! function. A backup goes when the day the vault itself wrote down for
//! it has passed, by the vault's own clock, and a piece goes when no
//! backup that is left names it. What is kept is marked immutable on
//! disk, so that the vault's own user cannot change it either.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::Context;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// The size of a piece, unpacked: the same as in a store of backups.
pub const CHUNK: u64 = 4 << 20;
/// How a piece of zeros is written in a disk's list.
const ZEROS: &str = "-";
/// The longest a backup is kept for, from now, whoever asks: ten years.
pub const LONGEST_DAYS: i64 = 3650;
/// A piece that no backup names is left alone until it is this old: it
/// may be of a backup that is still arriving.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
/// What the vault writes of its own beside a backup.
const OURS: &str = "vault.json";

/// Why something was not done, and so what the caller is told.
#[derive(Debug)]
pub enum Wrong {
    /// What was sent is not what it says it is.
    Bad(String),
    /// It is here already, and nothing here is written over.
    Exists(String),
    Missing(String),
    Full(String),
    Inside(anyhow::Error),
}

impl From<anyhow::Error> for Wrong {
    fn from(e: anyhow::Error) -> Self {
        Wrong::Inside(e)
    }
}

impl From<std::io::Error> for Wrong {
    fn from(e: std::io::Error) -> Self {
        Wrong::Inside(e.into())
    }
}

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Wrong::Bad(why) | Wrong::Exists(why) | Wrong::Missing(why) | Wrong::Full(why) => write!(f, "{why}"),
            Wrong::Inside(e) => write!(f, "{e:#}"),
        }
    }
}

type Done<T> = Result<T, Wrong>;

/// What the vault wrote down of a backup when it took it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    #[serde(default)]
    pub machine: String,
    #[serde(default)]
    pub backup: String,
    /// The vault keeps it until then, and deletes it after.
    pub locked_until: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
    #[serde(default)]
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verified {
    pub chunks: u64,
    pub bytes: u64,
    pub missing_count: u64,
    pub damaged_count: u64,
    pub missing: Vec<String>,
    pub damaged: Vec<String>,
    pub seconds: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Swept {
    pub backups: u64,
    pub pieces: u64,
    pub bytes: u64,
}

pub struct Vault {
    root: PathBuf,
    /// Mark what is kept as immutable on disk.
    immutable: bool,
    /// The fewest days a backup is kept for, whatever is asked.
    min_days: i64,
    /// Nothing more is taken with less room than this left.
    keep_free: u64,
    /// Sweeping holds it alone; giving a backup its name holds it shared.
    gate: RwLock<()>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256(data: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, data).as_ref())
}

/// How the file of a sealed piece begins: one of an encrypted store,
/// which the vault cannot open and does not need to.
const SEALED: &[u8] = b"CMNSEAL1";

/// What a piece holds, unpacked, if the file is the piece it is named
/// as. A piece in the clear is unpacked and held to its name. A sealed
/// one ends with the SHA-256 of all that comes before, which says that
/// it is as it was written; that it is the piece of that name, only the
/// cluster that has the key can tell, and does when it reads it.
fn held(name: &str, packed: &[u8]) -> Option<u64> {
    if packed.starts_with(SEALED) {
        let at = packed.len().checked_sub(32).filter(|at| *at >= SEALED.len() + 16)?;
        return (ring::digest::digest(&ring::digest::SHA256, &packed[..at]).as_ref() == &packed[at..]).then_some(packed.len() as u64);
    }
    let mut whole = Vec::new();
    let unpacked = zstd::stream::read::Decoder::new(packed).and_then(|mut unpacker| (&mut unpacker).take(CHUNK + 1).read_to_end(&mut whole));
    (unpacked.is_ok() && whole.len() as u64 <= CHUNK && sha256(&whole) == name).then_some(whole.len() as u64)
}

fn is_a_piece(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A cluster's, a machine's or a backup's name: nothing that leaves its
/// directory, and nothing hidden.
pub fn is_a_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 80 && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.') && !name.contains("..")
}

fn is_a_file_of_a_backup(name: &str) -> bool {
    name == "meta.json" || name == "machine.json" || name.strip_suffix(".idx").is_some_and(|disk| is_a_name(disk) && !disk.contains('.'))
}

const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
const FS_IOC_SETFLAGS: libc::c_ulong = 0x4008_6602;
const FS_IMMUTABLE_FL: libc::c_long = 0x10;

/// Set or clear the immutable mark of a file or a directory.
pub fn mark(path: &Path, immutable: bool) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(path)?;
    let mut flags: libc::c_long = 0;
    // SAFETY: the descriptor is open for the whole call, and `flags` is a
    // long that lives through it, which is what both requests take.
    if unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_GETFLAGS as _, &mut flags) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let wanted = if immutable { flags | FS_IMMUTABLE_FL } else { flags & !FS_IMMUTABLE_FL };
    if wanted == flags {
        return Ok(());
    }
    // SAFETY: as above.
    if unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_SETFLAGS as _, &wanted) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Whether files under `dir` can be marked immutable by this process:
/// tried on a file made for it.
pub fn can_mark(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".probe-{}", std::process::id()));
    std::fs::write(&probe, b"caiman-vault")?;
    let tried = mark(&probe, true).and_then(|()| match std::fs::write(&probe, b"x") {
        Ok(()) => Err(std::io::Error::other("a file marked immutable could still be written")),
        Err(_) => Ok(()),
    });
    let _ = mark(&probe, false);
    let _ = std::fs::remove_file(&probe);
    tried
}

fn room(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` is a C string that lives through the call and `stat`
    // is zeroed room of the type the call fills.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some((stat.f_blocks as u64 * stat.f_frsize as u64, stat.f_bavail as u64 * stat.f_frsize as u64))
}

fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(data)?;
    file.sync_all()
}

fn sync_dir(dir: &Path) {
    if let Ok(dir) = std::fs::File::open(dir) {
        let _ = dir.sync_all();
    }
}

impl Vault {
    pub fn open(root: impl Into<PathBuf>, immutable: bool, min_days: i64, keep_free: u64) -> anyhow::Result<Self> {
        let root = root.into();
        std::fs::create_dir_all(root.join("clusters")).with_context(|| format!("creating {}", root.display()))?;
        Ok(Vault { root, immutable, min_days: min_days.clamp(0, LONGEST_DAYS), keep_free, gate: RwLock::new(()) })
    }

    pub fn immutable(&self) -> bool {
        self.immutable
    }

    pub fn min_days(&self) -> i64 {
        self.min_days
    }

    /// The whole room of the disk and what of it is free.
    pub fn room(&self) -> (u64, u64) {
        room(&self.root).unwrap_or((0, 0))
    }

    fn of(&self, cluster: &str) -> PathBuf {
        self.root.join("clusters").join(cluster)
    }

    fn chunk_path(&self, cluster: &str, name: &str) -> PathBuf {
        self.of(cluster).join("chunks").join(&name[..2]).join(&name[2..4]).join(name)
    }

    fn backup_dir(&self, cluster: &str, machine: &str, backup: &str) -> Done<PathBuf> {
        if !is_a_name(machine) || !is_a_name(backup) {
            return Err(Wrong::Bad("a machine and a backup are named with letters, digits, hyphens, underscores and dots".into()));
        }
        Ok(self.of(cluster).join("backups").join(machine).join(backup))
    }

    fn marked(&self, path: &Path) {
        if self.immutable {
            if let Err(e) = mark(path, true) {
                tracing::warn!("vault: {} could not be marked immutable: {e}", path.display());
            }
        }
    }

    /// Of `names`, those the vault does not hold.
    pub fn lacking(&self, cluster: &str, names: &[String]) -> Done<Vec<String>> {
        if let Some(wrong) = names.iter().find(|n| !is_a_piece(n)) {
            return Err(Wrong::Bad(format!("{wrong:?} names no piece")));
        }
        Ok(names.iter().filter(|n| !self.chunk_path(cluster, n).is_file()).cloned().collect())
    }

    /// Keep a piece, packed as it came, once it has been unpacked and held
    /// to its name. Whether it was new: one that is here is left as it is.
    pub fn keep(&self, cluster: &str, name: &str, packed: &[u8]) -> Done<bool> {
        if !is_a_piece(name) {
            return Err(Wrong::Bad(format!("{name:?} names no piece")));
        }
        let path = self.chunk_path(cluster, name);
        if path.is_file() {
            return Ok(false);
        }
        if held(name, packed).is_none() {
            return Err(Wrong::Bad(format!("what was sent as the piece {name} is not that piece")));
        }
        let (_, free) = self.room();
        if free < self.keep_free + packed.len() as u64 {
            return Err(Wrong::Full(format!("the vault has {} MiB free and keeps {} MiB so: nothing more is taken", free >> 20, self.keep_free >> 20)));
        }
        let dir = path.parent().expect("a piece is in a directory");
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".{name}.{}.{:x}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0)));
        if let Err(e) = write_whole(&tmp, packed).and_then(|()| std::fs::rename(&tmp, &path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        self.marked(&path);
        Ok(true)
    }

    /// A piece, packed as it is kept.
    pub fn chunk(&self, cluster: &str, name: &str) -> Done<Vec<u8>> {
        if !is_a_piece(name) {
            return Err(Wrong::Bad(format!("{name:?} names no piece")));
        }
        std::fs::read(self.chunk_path(cluster, name)).map_err(|_| Wrong::Missing(format!("the vault does not hold the piece {name}")))
    }

    fn pieces_of(list: &str) -> Done<Vec<&str>> {
        let mut pieces = Vec::new();
        for line in list.lines().skip(1) {
            match line {
                ZEROS => {}
                name if is_a_piece(name) => pieces.push(name),
                other => return Err(Wrong::Bad(format!("a list of pieces holds {other:?}, which names no piece"))),
            }
        }
        Ok(pieces)
    }

    /// Until when a backup asked to be kept until `asked` is kept.
    fn until(&self, asked: Option<DateTime<Utc>>, now: DateTime<Utc>) -> DateTime<Utc> {
        let least = now + Duration::days(self.min_days);
        asked.unwrap_or(least).max(least).min(now + Duration::days(LONGEST_DAYS))
    }

    /// Take a backup: its files as they came, once every piece they name
    /// is here. One that is here already is not taken again.
    pub fn put_backup(&self, cluster: &str, machine: &str, backup: &str, files: &BTreeMap<String, String>, asked: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Done<Kept> {
        let dir = self.backup_dir(cluster, machine, backup)?;
        if let Some(wrong) = files.keys().find(|f| !is_a_file_of_a_backup(f)) {
            return Err(Wrong::Bad(format!("{wrong:?} is not a file of a backup: those are meta.json, machine.json and one list of pieces for each disk")));
        }
        if !files.contains_key("meta.json") || !files.contains_key("machine.json") || !files.keys().any(|f| f.ends_with(".idx")) {
            return Err(Wrong::Bad("a backup comes with meta.json, machine.json and one list of pieces for each disk".into()));
        }
        if serde_json::from_str::<serde_json::Value>(&files["meta.json"]).ok().and_then(|m| m.get("id").and_then(|id| id.as_str()).map(str::to_string)).is_none() {
            return Err(Wrong::Bad("meta.json does not say which backup it is".into()));
        }
        let _open = self.gate.read().unwrap();
        if dir.exists() {
            return Err(Wrong::Exists(format!("the vault holds the backup {backup} of {machine} already, and nothing here is written over")));
        }
        for (name, list) in files.iter().filter(|(name, _)| name.ends_with(".idx")) {
            for piece in Self::pieces_of(list)? {
                if !self.chunk_path(cluster, piece).is_file() {
                    return Err(Wrong::Missing(format!("the piece {piece} that {name} names is not in the vault: send it first")));
                }
            }
        }
        let home = dir.parent().expect("a backup is in its machine's directory");
        std::fs::create_dir_all(home)?;
        let building = home.join(format!(".{backup}.building"));
        let _ = std::fs::remove_dir_all(&building);
        std::fs::create_dir_all(&building)?;
        let kept = Kept { machine: machine.into(), backup: backup.into(), locked_until: self.until(asked, now), received_at: now, files: files.keys().cloned().collect() };
        let built = (|| -> std::io::Result<()> {
            for (name, text) in files {
                write_whole(&building.join(name), text.as_bytes())?;
            }
            write_whole(&building.join(OURS), serde_json::to_string_pretty(&kept).map_err(std::io::Error::other)?.as_bytes())?;
            sync_dir(&building);
            // Two that arrive together: the second finds the name taken.
            std::fs::rename(&building, &dir)
        })();
        if let Err(e) = built {
            let _ = std::fs::remove_dir_all(&building);
            return Err(e.into());
        }
        sync_dir(home);
        for name in files.keys().map(String::as_str).chain([OURS]) {
            self.marked(&dir.join(name));
        }
        self.marked(&dir);
        Ok(kept)
    }

    fn kept_at(dir: &Path) -> Option<Kept> {
        let mut kept: Kept = serde_json::from_str(&std::fs::read_to_string(dir.join(OURS)).ok()?).ok()?;
        kept.backup = dir.file_name()?.to_string_lossy().into_owned();
        kept.machine = dir.parent()?.file_name()?.to_string_lossy().into_owned();
        Some(kept)
    }

    /// Every backup the vault holds of a cluster.
    pub fn list(&self, cluster: &str) -> Vec<Kept> {
        let mut all = Vec::new();
        for machine in std::fs::read_dir(self.of(cluster).join("backups")).into_iter().flatten().flatten() {
            for dir in std::fs::read_dir(machine.path()).into_iter().flatten().flatten() {
                if !dir.file_name().to_string_lossy().starts_with('.') {
                    all.extend(Self::kept_at(&dir.path()));
                }
            }
        }
        all.sort_by(|a, b| (&a.machine, &a.backup).cmp(&(&b.machine, &b.backup)));
        all
    }

    /// One file of a backup, as it came.
    pub fn file(&self, cluster: &str, machine: &str, backup: &str, file: &str) -> Done<String> {
        let dir = self.backup_dir(cluster, machine, backup)?;
        if !is_a_file_of_a_backup(file) {
            return Err(Wrong::Bad(format!("{file:?} is not a file of a backup")));
        }
        std::fs::read_to_string(dir.join(file)).map_err(|_| Wrong::Missing(format!("the vault holds no {file} of the backup {backup} of {machine}")))
    }

    /// Keep a backup for longer. Never for less: asking for an earlier
    /// day than it has is refused.
    pub fn lock(&self, cluster: &str, machine: &str, backup: &str, until: DateTime<Utc>, now: DateTime<Utc>) -> Done<Kept> {
        let dir = self.backup_dir(cluster, machine, backup)?;
        let _open = self.gate.read().unwrap();
        let mut kept = Self::kept_at(&dir).ok_or_else(|| Wrong::Missing(format!("the vault holds no backup {backup} of {machine}")))?;
        if until < kept.locked_until {
            return Err(Wrong::Bad(format!("the vault keeps that backup until {}: it is kept for longer, never for less", kept.locked_until.format("%Y-%m-%d %H:%M UTC"))));
        }
        kept.locked_until = until.min(now + Duration::days(LONGEST_DAYS)).max(kept.locked_until);
        let (ours, new) = (dir.join(OURS), dir.join(format!(".{OURS}.new")));
        if self.immutable {
            mark(&dir, false)?;
            mark(&ours, false)?;
        }
        let written = write_whole(&new, serde_json::to_string_pretty(&kept).map_err(std::io::Error::other)?.as_bytes()).and_then(|()| std::fs::rename(&new, &ours));
        self.marked(&ours);
        self.marked(&dir);
        written?;
        Ok(kept)
    }

    /// Read every piece of a backup again and hold it to its name.
    pub fn verify(&self, cluster: &str, machine: &str, backup: &str) -> Done<Verified> {
        let began = std::time::Instant::now();
        let dir = self.backup_dir(cluster, machine, backup)?;
        let kept = Self::kept_at(&dir).ok_or_else(|| Wrong::Missing(format!("the vault holds no backup {backup} of {machine}")))?;
        let mut found = Verified::default();
        let mut seen = BTreeSet::new();
        for list in kept.files.iter().filter(|f| f.ends_with(".idx")) {
            let text = std::fs::read_to_string(dir.join(list))?;
            for name in Self::pieces_of(&text)? {
                if !seen.insert(name.to_string()) {
                    continue;
                }
                found.chunks += 1;
                let read = std::fs::read(self.chunk_path(cluster, name));
                let Ok(packed) = read else {
                    found.missing_count += 1;
                    if found.missing.len() < 20 {
                        found.missing.push(name.to_string());
                    }
                    continue;
                };
                match held(name, &packed) {
                    Some(bytes) => found.bytes += bytes,
                    None => {
                        found.damaged_count += 1;
                        if found.damaged.len() < 20 {
                            found.damaged.push(name.to_string());
                        }
                    }
                }
            }
        }
        found.seconds = (began.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        Ok(found)
    }

    fn remove_backup(&self, dir: &Path) -> std::io::Result<()> {
        if self.immutable {
            let _ = mark(dir, false);
            for file in std::fs::read_dir(dir)?.flatten() {
                let _ = mark(&file.path(), false);
            }
        }
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let going = if name.starts_with('.') { dir.to_path_buf() } else { dir.with_file_name(format!(".{name}.going")) };
        if going != dir {
            std::fs::rename(dir, &going)?;
        }
        std::fs::remove_dir_all(&going)
    }

    /// What only the vault does, by its own clock: let go of the backups
    /// whose day has passed, and of the pieces that none that is left
    /// names.
    pub fn sweep(&self, now: DateTime<Utc>) -> Swept {
        let _alone = self.gate.write().unwrap();
        let mut swept = Swept::default();
        let old = |path: &Path, age: std::time::Duration| std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|a| a >= age);
        for cluster in std::fs::read_dir(self.root.join("clusters")).into_iter().flatten().flatten() {
            let cluster = cluster.path();
            let mut named = BTreeSet::new();
            let mut all_read = true;
            for machine in std::fs::read_dir(cluster.join("backups")).into_iter().flatten().flatten() {
                for dir in std::fs::read_dir(machine.path()).into_iter().flatten().flatten() {
                    let dir = dir.path();
                    let hidden = dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
                    if hidden {
                        // Half made or half gone, and nobody is at it.
                        if old(&dir, std::time::Duration::from_secs(3600)) {
                            let _ = self.remove_backup(&dir);
                        }
                        continue;
                    }
                    match Self::kept_at(&dir) {
                        Some(kept) if kept.locked_until <= now => match self.remove_backup(&dir) {
                            Ok(()) => {
                                swept.backups += 1;
                                tracing::info!("vault: the backup {} of {} was kept until {} and is let go of", kept.backup, kept.machine, kept.locked_until);
                                continue;
                            }
                            Err(e) => tracing::warn!("vault: {} could not be removed: {e}", dir.display()),
                        },
                        Some(_) => {}
                        // One the vault cannot read is not let go of, and
                        // neither is any piece while it is there.
                        None => all_read = false,
                    }
                    for file in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                        if file.path().extension().is_some_and(|e| e == "idx") {
                            match std::fs::read_to_string(file.path()).ok().and_then(|text| Self::pieces_of(&text).ok().map(|p| p.into_iter().map(str::to_string).collect::<Vec<_>>())) {
                                Some(pieces) => named.extend(pieces),
                                None => all_read = false,
                            }
                        }
                    }
                }
                let _ = std::fs::remove_dir(machine.path());
            }
            if !all_read {
                tracing::warn!("vault: a backup under {} could not be read: none of its pieces is let go of", cluster.display());
                continue;
            }
            for first in std::fs::read_dir(cluster.join("chunks")).into_iter().flatten().flatten() {
                for second in std::fs::read_dir(first.path()).into_iter().flatten().flatten() {
                    for piece in std::fs::read_dir(second.path()).into_iter().flatten().flatten() {
                        let name = piece.file_name().to_string_lossy().into_owned();
                        if named.contains(&name) || !old(&piece.path(), SETTLED) {
                            continue;
                        }
                        let bytes = piece.metadata().map(|m| m.len()).unwrap_or(0);
                        if self.immutable {
                            let _ = mark(&piece.path(), false);
                        }
                        if std::fs::remove_file(piece.path()).is_ok() {
                            swept.pieces += 1;
                            swept.bytes += bytes;
                        }
                    }
                }
            }
        }
        swept
    }

    /// For the tests and for nothing else: make every piece look old.
    #[cfg(test)]
    fn age_pieces(&self, cluster: &str) {
        let long_ago = std::time::SystemTime::now() - 2 * SETTLED;
        for first in std::fs::read_dir(self.of(cluster).join("chunks")).into_iter().flatten().flatten() {
            for second in std::fs::read_dir(first.path()).into_iter().flatten().flatten() {
                for piece in std::fs::read_dir(second.path()).into_iter().flatten().flatten() {
                    std::fs::File::options().write(true).open(piece.path()).unwrap().set_modified(long_ago).unwrap();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-vault-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn piece(seed: u8) -> (String, Vec<u8>) {
        let whole: Vec<u8> = (0..70_000u32).map(|i| (i as u8).wrapping_mul(seed).wrapping_add(seed)).collect();
        (sha256(&whole), zstd::bulk::compress(&whole, 3).unwrap())
    }

    fn backup(names: &[&str]) -> BTreeMap<String, String> {
        let list = format!("caimanos-disk-index 1 {} {}\n{}\n-\n", 3 * CHUNK, CHUNK, names.join("\n"));
        [("meta.json".to_string(), r#"{"id":"bk-1"}"#.to_string()), ("machine.json".to_string(), "{}".to_string()), ("boot.idx".to_string(), list)].into()
    }

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    #[test]
    fn a_piece_is_kept_only_if_it_is_what_it_says_and_a_backup_only_with_all_its_pieces() {
        let dir = scratch("keep");
        let vault = Vault::open(&dir, false, 14, 0).unwrap();
        let ((a, packed_a), (b, packed_b)) = (piece(3), piece(7));
        assert!(vault.keep("lab", &a, &packed_a).unwrap());
        assert!(!vault.keep("lab", &a, &packed_a).unwrap(), "one that is here is not written again");
        assert!(matches!(vault.keep("lab", &b, &packed_a), Err(Wrong::Bad(_))), "another piece under its name");
        assert!(matches!(vault.keep("lab", &b, b"not packed"), Err(Wrong::Bad(_))));
        assert!(matches!(vault.keep("lab", "../../etc/passwd", &packed_a), Err(Wrong::Bad(_))));
        assert_eq!(vault.lacking("lab", &[a.clone(), b.clone()]).unwrap(), vec![b.clone()]);
        // Another cluster's pieces are not this one's.
        assert_eq!(vault.lacking("other", &[a.clone()]).unwrap(), vec![a.clone()]);
        let now = at("2026-12-25T10:00:00Z");
        let files = backup(&[&a, &b]);
        assert!(matches!(vault.put_backup("lab", "vm-1", "20261225T100000Z-bk-1", &files, None, now), Err(Wrong::Missing(_))));
        assert!(vault.list("lab").is_empty(), "nothing shows of a backup that was not taken");
        vault.keep("lab", &b, &packed_b).unwrap();
        let kept = vault.put_backup("lab", "vm-1", "20261225T100000Z-bk-1", &files, None, now).unwrap();
        assert_eq!(kept.locked_until, at("2027-01-08T10:00:00Z"), "kept for the fewest days when none is asked");
        assert!(matches!(vault.put_backup("lab", "vm-1", "20261225T100000Z-bk-1", &files, None, now), Err(Wrong::Exists(_))), "and never written over");
        assert_eq!(vault.list("lab").len(), 1);
        assert_eq!(vault.file("lab", "vm-1", "20261225T100000Z-bk-1", "meta.json").unwrap(), r#"{"id":"bk-1"}"#);
        assert!(matches!(vault.file("lab", "vm-1", "20261225T100000Z-bk-1", "vault.json"), Err(Wrong::Bad(_))));
        assert!(matches!(vault.file("lab", "..", "x", "meta.json"), Err(Wrong::Bad(_))));
        let whole = vault.verify("lab", "vm-1", "20261225T100000Z-bk-1").unwrap();
        assert_eq!((whole.chunks, whole.bytes, whole.missing_count, whole.damaged_count), (2, 140_000, 0, 0));
        // What is not a file of a backup is not taken as one.
        let mut odd = files.clone();
        odd.insert("../evil".into(), "x".into());
        assert!(matches!(vault.put_backup("lab", "vm-1", "other", &odd, None, now), Err(Wrong::Bad(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_backup_is_kept_until_its_day_by_the_vault_s_clock_and_only_ever_for_longer() {
        let dir = scratch("lock");
        let vault = Vault::open(&dir, false, 14, 0).unwrap();
        let ((a, packed_a), (b, packed_b)) = (piece(3), piece(7));
        vault.keep("lab", &a, &packed_a).unwrap();
        vault.keep("lab", &b, &packed_b).unwrap();
        let now = at("2026-12-25T10:00:00Z");
        // Asked for less than the fewest, for more, and for a hundred years.
        let short = vault.put_backup("lab", "vm-1", "one", &backup(&[&a]), Some(at("2026-12-26T00:00:00Z")), now).unwrap();
        assert_eq!(short.locked_until, at("2027-01-08T10:00:00Z"));
        let long = vault.put_backup("lab", "vm-1", "two", &backup(&[&a, &b]), Some(at("2027-03-01T00:00:00Z")), now).unwrap();
        assert_eq!(long.locked_until, at("2027-03-01T00:00:00Z"));
        let ever = vault.put_backup("lab", "vm-2", "three", &backup(&[&a]), Some(at("2126-01-01T00:00:00Z")), now).unwrap();
        assert_eq!(ever.locked_until, now + Duration::days(LONGEST_DAYS));
        assert!(matches!(vault.lock("lab", "vm-1", "one", at("2027-01-01T00:00:00Z"), now), Err(Wrong::Bad(_))), "never for less");
        assert_eq!(vault.lock("lab", "vm-1", "one", at("2027-02-01T00:00:00Z"), now).unwrap().locked_until, at("2027-02-01T00:00:00Z"));
        // Before any day has passed nothing goes, however old the pieces.
        vault.age_pieces("lab");
        assert_eq!(vault.sweep(at("2027-01-20T00:00:00Z")), Swept::default());
        // The first one's day passes: it goes, and its piece stays, as the
        // others name it.
        let swept = vault.sweep(at("2027-02-02T00:00:00Z"));
        assert_eq!((swept.backups, swept.pieces), (1, 0));
        assert_eq!(vault.list("lab").iter().map(|k| k.backup.as_str()).collect::<Vec<_>>(), ["two", "three"]);
        // The second's day: the piece only it named goes with it.
        let swept = vault.sweep(at("2027-03-02T00:00:00Z"));
        assert_eq!((swept.backups, swept.pieces), (1, 1));
        assert_eq!(vault.lacking("lab", &[a.clone(), b.clone()]).unwrap(), vec![b]);
        assert_eq!(vault.verify("lab", "vm-2", "three").unwrap().missing_count, 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
