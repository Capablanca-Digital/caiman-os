//! What a store of backups holds, and how a machine goes into it and
//! comes back out.
//!
//! A backup is of a whole machine: what it was made of and every one of
//! its disks at one moment. It stands alone: it is restored from itself,
//! whatever became of the backups taken before and after it.
//!
//! A disk is kept in pieces of 4 MiB. Each piece is a file named by the
//! SHA-256 of what it holds, packed with zstd, under `chunks/`; a disk in
//! a backup is the list of its pieces' names in order. A piece that is
//! there already, from an earlier backup or from another machine, is not
//! written again, so a backup takes the room of what changed. A piece
//! that is all zeros is not kept at all.
//!
//! ```text
//! caimanos-backups.json                         what this directory is
//! chunks/ab/cd/abcd…                            one piece
//! backups/<machine id>/<taken at>-<backup id>/
//!     meta.json                                 the backup: see [`Backup`]
//!     machine.json                              the machine as it was
//!     <disk id>.idx                             that disk's pieces, in order
//! ```
//!
//! Nothing says which blocks of a disk changed, so every backup reads
//! the whole disk to name its pieces, less the holes the file system
//! tells of. A backup is built in a directory whose name begins with a
//! dot and is given its name when it is whole: one that was cut short is
//! never in the list.
//!
//! Everything here reads and writes whole disks: call it off the threads
//! that serve requests.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::unix::fs::{FileExt, FileTypeExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::registry::Refusal;

/// The size of a piece.
pub const CHUNK: u64 = 4 << 20;
/// The file that says a directory is a store of backups.
pub const MARKER: &str = "caimanos-backups.json";
const FORMAT: u32 = 1;
const INDEX_HEAD: &str = "caimanos-disk-index 1";
/// How a piece of zeros is written in a disk's list.
const ZEROS: &str = "-";
const ZSTD_LEVEL: i32 = 3;

/// One disk as a backup has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptDisk {
    /// "boot", or "disk-1"... as the machine names them.
    pub id: String,
    pub bytes: u64,
    /// How many pieces hold something, and how many of those this backup
    /// was the first to keep.
    pub chunks: u64,
    pub new_chunks: u64,
    /// The SHA-256 of the disk's list of pieces.
    pub index_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    /// `bk-1a2b3c4d`.
    pub id: String,
    pub format: u32,
    pub machine_id: String,
    pub machine_name: String,
    pub taken_at: DateTime<Utc>,
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// The node that took it.
    #[serde(default)]
    pub node: Option<String>,
    pub cpus: u8,
    pub mem_mib: u64,
    /// Whether the machine was running when it was taken.
    #[serde(default)]
    pub running: bool,
    pub disks: Vec<KeptDisk>,
    /// What the disks hold in all, what of it was read (the rest was
    /// holes), and what this backup added to the store, packed.
    pub bytes: u64,
    pub read_bytes: u64,
    pub stored_bytes: u64,
    pub seconds: f64,
    /// The plan that took it, if one did: what a plan keeps and deletes
    /// is its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Kept whatever a plan says, and not deleted until this is taken off.
    #[serde(default)]
    pub protected: bool,
}

/// What cleaning a store found, and took away unless it was only asked.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cleaned {
    /// Pieces no backup names any more, old enough to go, and their room.
    pub pieces: u64,
    pub bytes: u64,
    /// Pieces no backup names that are too new to be sure of.
    pub too_new: u64,
    /// Pieces that some backup names.
    pub in_use: u64,
    /// Backups half made that nobody is making any more.
    pub half_made: u64,
    /// Only asked: nothing was taken away.
    pub dry: bool,
    pub seconds: f64,
}

/// The store held against being cleaned while a backup is taken, or
/// against a backup being taken while it is cleaned, for as long as this
/// is kept. Every node sees it: it is a lock on a file of the store.
pub struct StoreHeld(#[allow(dead_code)] std::fs::File);

/// A disk to take: what the machine calls it and where it is.
#[derive(Debug, Clone)]
pub struct Source {
    pub id: String,
    pub path: PathBuf,
}

/// What is said of a machine when it is taken.
#[derive(Debug, Clone)]
pub struct Of {
    pub machine_id: String,
    pub machine_name: String,
    pub cpus: u8,
    pub mem_mib: u64,
    pub by: Option<String>,
    pub note: Option<String>,
    pub node: Option<String>,
    /// The plan that asks for it, if one does.
    pub plan: Option<String>,
    /// Whether its disks were taken as they were at a moment while it ran.
    pub running: bool,
    /// The machine as it is, for whoever restores it.
    pub machine: Value,
}

/// How far something long has gone, and whether it was called off.
/// Whoever does the work tells it of every piece; anyone may read it or
/// call the work off, and the work stops at its next piece.
#[derive(Debug, Default)]
pub struct Going {
    pub done: std::sync::atomic::AtomicU64,
    pub total: std::sync::atomic::AtomicU64,
    off: std::sync::atomic::AtomicBool,
}

impl Going {
    pub fn call_off(&self) {
        self.off.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn called_off(&self) -> bool {
        self.off.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn more(&self, bytes: u64) {
        self.total.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// `bytes` more are done. An error once it was called off.
    fn step(&self, bytes: u64) -> Result<()> {
        if self.called_off() {
            return Err(Refusal::NotNow(CALLED_OFF.into()).into());
        }
        self.done.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

/// What work that was called off ends with.
pub const CALLED_OFF: &str = "it was called off, and nothing of it is kept";

/// What reading a backup again found.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verified {
    pub chunks: u64,
    pub bytes: u64,
    /// Pieces that are not there, and pieces that do not hold what their
    /// name says. The first twenty of each.
    pub missing: Vec<String>,
    pub damaged: Vec<String>,
    pub missing_count: u64,
    pub damaged_count: u64,
    /// Disks whose list of pieces is not the one the backup was taken with.
    pub lists_changed: Vec<String>,
    pub seconds: f64,
}

impl Verified {
    pub fn whole(&self) -> bool {
        self.missing_count == 0 && self.damaged_count == 0 && self.lists_changed.is_empty()
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn sha256(data: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, data).as_ref())
}

fn is_a_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
}

/// A store of backups, at the directory it is mounted on.
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
}

impl Repo {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Repo { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The mark of the store at `dir`, if it is one.
    pub fn mark_at(dir: &Path) -> Option<String> {
        let text = std::fs::read_to_string(dir.join(MARKER)).ok()?;
        let said: Value = serde_json::from_str(&text).ok()?;
        said.get("mark").and_then(Value::as_str).map(str::to_string)
    }

    /// Make `dir` a store of backups, or take it for the one it already
    /// is: its mark. A directory that holds anything else is refused, so
    /// that backups are never mixed with what someone keeps there.
    pub fn begin(dir: &Path) -> Result<String> {
        if let Some(mark) = Self::mark_at(dir) {
            return Ok(mark);
        }
        let holds: Vec<String> = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "lost+found")
            .take(4)
            .collect();
        if !holds.is_empty() {
            bail!("it holds {} and is not a store of backups: give an empty directory, or one that was a store of backups before", holds.join(", "));
        }
        let mark = uuid::Uuid::new_v4().to_string();
        let said = serde_json::json!({ "what": "A store of backups of Caimanos machines.", "format": FORMAT, "mark": mark, "chunkBytes": CHUNK, "since": Utc::now() });
        std::fs::create_dir_all(dir.join("chunks"))?;
        std::fs::create_dir_all(dir.join("backups"))?;
        let tmp = dir.join(format!(".{MARKER}.{}", std::process::id()));
        {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(serde_json::to_string_pretty(&said)?.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, dir.join(MARKER))?;
        Ok(mark)
    }

    fn chunk_path(&self, name: &str) -> PathBuf {
        self.root.join("chunks").join(&name[..2]).join(&name[2..4]).join(name)
    }

    /// Keep one piece. What it added to the store, packed; nothing when
    /// the piece was there already.
    fn keep(&self, name: &str, data: &[u8]) -> Result<u64> {
        let path = self.chunk_path(name);
        if path.is_file() {
            return Ok(0);
        }
        let dir = path.parent().expect("a piece is in a directory");
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let packed = zstd::bulk::compress(data, ZSTD_LEVEL).context("packing a piece")?;
        let tmp = dir.join(format!(".{name}.{}", fresh("w")));
        let written = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&packed)?;
            file.sync_all()
        })();
        if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("writing the piece {name} to the store of backups"));
        }
        Ok(packed.len() as u64)
    }

    /// One piece as it was: read, unpacked, and held to its name.
    fn piece(&self, name: &str, into: &mut Vec<u8>) -> std::result::Result<(), Wrong> {
        let packed = match std::fs::read(self.chunk_path(name)) {
            Ok(packed) => packed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Wrong::Missing),
            Err(_) => return Err(Wrong::Damaged),
        };
        into.clear();
        let mut unpacker = zstd::stream::read::Decoder::new(&packed[..]).map_err(|_| Wrong::Damaged)?;
        // Never more than a piece: a file that unpacks to more is not one.
        if (&mut unpacker).take(CHUNK + 1).read_to_end(into).is_err() || into.len() as u64 > CHUNK || sha256(into) != name {
            return Err(Wrong::Damaged);
        }
        Ok(())
    }

    fn dir_of_machine(&self, machine_id: &str) -> PathBuf {
        self.root.join("backups").join(machine_id)
    }

    /// Take the disks at `sources` as a backup. Each is held for as long
    /// as it is read the way a monitor holds it, so its machine cannot be
    /// started half way through; one that is in use is refused.
    /// Hold the store: `alone` to clean it, with others to take a backup.
    /// Refused at once when it is held the other way.
    pub fn hold(&self, alone: bool) -> Result<StoreHeld> {
        let path = self.root.join(".lock");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).with_context(|| format!("opening {}", path.display()))?;
        let how = if alone { libc::LOCK_EX } else { libc::LOCK_SH };
        if unsafe { libc::flock(file.as_raw_fd(), how | libc::LOCK_NB) } != 0 {
            return Err(Refusal::NotNow(match alone {
                true => "a backup is being taken to this store right now, and it is not cleaned meanwhile: wait for it to end".into(),
                false => "this store of backups is being cleaned right now, and nothing is taken to it meanwhile: wait for it to end".into(),
            })
            .into());
        }
        Ok(StoreHeld(file))
    }

    /// Mark a backup as protected, or take the mark off.
    pub fn protect(&self, dir: &Path, protected: bool) -> Result<Backup> {
        let meta = dir.join("meta.json");
        let mut backup: Backup = serde_json::from_str(&std::fs::read_to_string(&meta).with_context(|| format!("reading {}", meta.display()))?)?;
        backup.protected = protected;
        let tmp = dir.join(".meta.json.new");
        write_whole(&tmp, serde_json::to_string_pretty(&backup)?.as_bytes())?;
        std::fs::rename(&tmp, &meta).with_context(|| format!("writing {}", meta.display()))?;
        sync_dir(dir);
        Ok(backup)
    }

    /// Take away the pieces no backup names any more, and so give their
    /// room back. Only those older than `settled`: a piece that new may
    /// be of something this node does not see whole yet. With `dry`
    /// nothing is taken away. The store is held alone meanwhile.
    pub fn clean(&self, settled: std::time::Duration, dry: bool, going: &Going) -> Result<Cleaned> {
        let began = std::time::Instant::now();
        let _held = self.hold(true)?;
        let old = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age >= settled);
        let mut found = Cleaned { dry, ..Default::default() };
        // Every piece that any backup names. One list that cannot be read
        // and nothing is taken away: its pieces would go.
        let mut named = BTreeSet::new();
        for machine in std::fs::read_dir(self.root.join("backups")).into_iter().flatten().flatten() {
            for dir in std::fs::read_dir(machine.path()).into_iter().flatten().flatten() {
                let name = dir.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    // Half made, or half deleted: nobody is at it, as the
                    // store is held alone.
                    if old(&dir.path()) {
                        found.half_made += 1;
                        if !dry {
                            let _ = std::fs::remove_dir_all(dir.path());
                        }
                    }
                    continue;
                }
                for file in std::fs::read_dir(dir.path()).with_context(|| format!("reading {}", dir.path().display()))?.flatten() {
                    if file.path().extension().is_none_or(|e| e != "idx") {
                        continue;
                    }
                    let list = std::fs::read_to_string(file.path()).with_context(|| format!("reading the list of pieces {}", file.path().display()))?;
                    named.extend(list.lines().skip(1).filter(|l| *l != ZEROS && !l.is_empty()).map(str::to_string));
                }
            }
        }
        going.more(named.len() as u64);
        for first in std::fs::read_dir(self.root.join("chunks")).into_iter().flatten().flatten() {
            for second in std::fs::read_dir(first.path()).into_iter().flatten().flatten() {
                for piece in std::fs::read_dir(second.path()).into_iter().flatten().flatten() {
                    let name = piece.file_name().to_string_lossy().into_owned();
                    if named.contains(&name) {
                        found.in_use += 1;
                        going.step(1)?;
                        continue;
                    }
                    if going.called_off() {
                        return Err(Refusal::NotNow(CALLED_OFF.into()).into());
                    }
                    if !old(&piece.path()) {
                        found.too_new += 1;
                        continue;
                    }
                    found.pieces += 1;
                    found.bytes += piece.metadata().map(|m| m.len()).unwrap_or(0);
                    if !dry {
                        std::fs::remove_file(piece.path()).with_context(|| format!("removing the piece {name}"))?;
                    }
                }
            }
        }
        found.seconds = (began.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        Ok(found)
    }

    pub fn take(&self, of: Of, sources: &[Source], going: &Going) -> Result<Backup> {
        let began = std::time::Instant::now();
        // Not while the store is cleaned: a piece this backup finds there
        // already could be one that is on its way out.
        let _store = self.hold(false)?;
        let mut held = Vec::new();
        for source in sources {
            let file = std::fs::OpenOptions::new().read(true).write(true).open(&source.path).with_context(|| format!("opening the disk {}", source.path.display()))?;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(Refusal::NotNow(format!("the disk {} of {} is in use: its machine is running, or something else is being done with it", source.id, of.machine_name)).into());
            }
            going.more(size_of(&file)?);
            held.push(file);
        }
        let id = fresh("bk");
        let taken_at = Utc::now();
        let home = self.dir_of_machine(&of.machine_id);
        let building = home.join(format!(".{id}.building"));
        std::fs::create_dir_all(&building).with_context(|| format!("creating {}", building.display()))?;
        let built = (|| -> Result<Backup> {
            let (mut disks, mut read_bytes, mut stored_bytes) = (Vec::new(), 0u64, 0u64);
            for (source, file) in sources.iter().zip(&held) {
                let (kept, read, stored) = self.take_disk(&source.id, file, &building, going).with_context(|| format!("taking the disk {} ({})", source.id, source.path.display()))?;
                read_bytes += read;
                stored_bytes += stored;
                disks.push(kept);
            }
            let backup = Backup {
                id: id.clone(),
                format: FORMAT,
                machine_id: of.machine_id.clone(),
                machine_name: of.machine_name.clone(),
                taken_at,
                by: of.by.clone(),
                note: of.note.clone(),
                node: of.node.clone(),
                cpus: of.cpus,
                mem_mib: of.mem_mib,
                running: of.running,
                bytes: disks.iter().map(|d| d.bytes).sum(),
                disks,
                read_bytes,
                stored_bytes,
                seconds: (began.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                plan: of.plan.clone(),
                protected: false,
            };
            write_whole(&building.join("machine.json"), serde_json::to_string_pretty(&of.machine)?.as_bytes())?;
            write_whole(&building.join("meta.json"), serde_json::to_string_pretty(&backup)?.as_bytes())?;
            sync_dir(&building);
            let named = home.join(format!("{}-{id}", taken_at.format("%Y%m%dT%H%M%SZ")));
            std::fs::rename(&building, &named).context("giving the backup its name")?;
            sync_dir(&home);
            Ok(backup)
        })();
        if built.is_err() {
            let _ = std::fs::remove_dir_all(&building);
        }
        built
    }

    /// One disk: its list written in `dir`, what was read of it and what
    /// it added to the store.
    fn take_disk(&self, id: &str, file: &std::fs::File, dir: &Path, going: &Going) -> Result<(KeptDisk, u64, u64)> {
        let bytes = size_of(file)?;
        let mut list = format!("{INDEX_HEAD} {bytes} {CHUNK}\n");
        let mut buf = vec![0u8; CHUNK as usize];
        let (mut chunks, mut new_chunks, mut read, mut stored) = (0u64, 0u64, 0u64, 0u64);
        let mut at = 0u64;
        while at < bytes {
            let len = CHUNK.min(bytes - at) as usize;
            let piece = &mut buf[..len];
            if is_a_hole(file, at, len as u64) {
                list.push_str(ZEROS);
            } else {
                file.read_exact_at(piece, at).with_context(|| format!("reading at {at}"))?;
                read += len as u64;
                if piece.iter().all(|b| *b == 0) {
                    list.push_str(ZEROS);
                } else {
                    let name = sha256(piece);
                    let added = self.keep(&name, piece)?;
                    chunks += 1;
                    if added > 0 {
                        new_chunks += 1;
                        stored += added;
                    }
                    list.push_str(&name);
                }
            }
            list.push('\n');
            at += len as u64;
            going.step(len as u64)?;
        }
        write_whole(&dir.join(format!("{id}.idx")), list.as_bytes())?;
        Ok((KeptDisk { id: id.to_string(), bytes, chunks, new_chunks, index_sha256: sha256(list.as_bytes()) }, read, stored))
    }

    /// Every backup in the store, the newest first; of one machine when
    /// `machine_id` is given.
    pub fn list(&self, machine_id: Option<&str>) -> Vec<Backup> {
        let mut all = Vec::new();
        let machines: Vec<PathBuf> = match machine_id {
            Some(id) => vec![self.dir_of_machine(id)],
            None => std::fs::read_dir(self.root.join("backups")).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default(),
        };
        for machine in machines {
            let Ok(dirs) = std::fs::read_dir(&machine) else { continue };
            for dir in dirs.flatten() {
                if dir.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                if let Some(backup) = std::fs::read_to_string(dir.path().join("meta.json")).ok().and_then(|t| serde_json::from_str::<Backup>(&t).ok()) {
                    all.push(backup);
                }
            }
        }
        all.sort_by(|a, b| b.taken_at.cmp(&a.taken_at).then_with(|| a.id.cmp(&b.id)));
        all
    }

    /// The backup called `id`, and its directory.
    pub fn find(&self, id: &str) -> Option<(Backup, PathBuf)> {
        if !id.starts_with("bk-") || !id[3..].bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let ending = format!("-{id}");
        for machine in std::fs::read_dir(self.root.join("backups")).ok()?.flatten() {
            let Ok(dirs) = std::fs::read_dir(machine.path()) else { continue };
            for dir in dirs.flatten() {
                let name = dir.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || !name.ends_with(&ending) {
                    continue;
                }
                let backup: Backup = serde_json::from_str(&std::fs::read_to_string(dir.path().join("meta.json")).ok()?).ok()?;
                return (backup.id == id).then(|| (backup, dir.path()));
            }
        }
        None
    }

    /// The machine as the backup has it.
    pub fn machine_of(&self, dir: &Path) -> Result<Value> {
        Ok(serde_json::from_str(&std::fs::read_to_string(dir.join("machine.json")).context("reading the machine the backup is of")?)?)
    }

    /// A disk's pieces in order, `None` for one of zeros, and its size.
    fn listed(&self, dir: &Path, disk: &KeptDisk) -> Result<(u64, Vec<Option<String>>)> {
        let text = std::fs::read_to_string(dir.join(format!("{}.idx", disk.id))).with_context(|| format!("reading the list of pieces of the disk {}", disk.id))?;
        if sha256(text.as_bytes()) != disk.index_sha256 {
            bail!("the list of pieces of the disk {} is not the one the backup was taken with", disk.id);
        }
        let mut lines = text.lines();
        let head = lines.next().unwrap_or_default();
        let said: Vec<&str> = head.strip_prefix(INDEX_HEAD).unwrap_or_default().split_whitespace().collect();
        let (Some(bytes), Some(chunk)) = (said.first().and_then(|b| b.parse::<u64>().ok()), said.get(1).and_then(|c| c.parse::<u64>().ok())) else {
            bail!("the list of pieces of the disk {} does not begin as one does", disk.id);
        };
        if chunk != CHUNK || bytes != disk.bytes {
            bail!("the list of pieces of the disk {} is of another size than the backup says", disk.id);
        }
        let mut pieces = Vec::new();
        for line in lines {
            match line {
                ZEROS => pieces.push(None),
                name if is_a_name(name) => pieces.push(Some(name.to_string())),
                other => bail!("the list of pieces of the disk {} holds {other:?}, which names no piece", disk.id),
            }
        }
        if pieces.len() as u64 != bytes.div_ceil(CHUNK) {
            bail!("the list of pieces of the disk {} is {} long, and a disk of its size has {}", disk.id, pieces.len(), bytes.div_ceil(CHUNK));
        }
        Ok((bytes, pieces))
    }

    /// Read every piece of a backup again and hold it to its name.
    pub fn verify(&self, backup: &Backup, dir: &Path, going: &Going) -> Result<Verified> {
        let began = std::time::Instant::now();
        going.more(backup.disks.iter().map(|d| d.chunks).sum());
        let mut found = Verified::default();
        let mut seen = BTreeSet::new();
        let mut buf = Vec::with_capacity(CHUNK as usize);
        for disk in &backup.disks {
            let Ok((_, pieces)) = self.listed(dir, disk) else {
                found.lists_changed.push(disk.id.clone());
                continue;
            };
            for name in pieces.into_iter().flatten() {
                going.step(1)?;
                if !seen.insert(name.clone()) {
                    continue;
                }
                found.chunks += 1;
                match self.piece(&name, &mut buf) {
                    Ok(()) => found.bytes += buf.len() as u64,
                    Err(Wrong::Missing) => {
                        found.missing_count += 1;
                        if found.missing.len() < 20 {
                            found.missing.push(name);
                        }
                    }
                    Err(Wrong::Damaged) => {
                        found.damaged_count += 1;
                        if found.damaged.len() < 20 {
                            found.damaged.push(name);
                        }
                    }
                }
            }
        }
        found.seconds = (began.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        Ok(found)
    }

    /// Write a disk of a backup out as the file `to`, which must not be
    /// there. Each piece is held to its name on its way; the zeros are
    /// left as holes. What was written.
    pub fn restore_disk(&self, backup: &Backup, dir: &Path, disk_id: &str, to: &Path, going: &Going) -> Result<u64> {
        let Some(disk) = backup.disks.iter().find(|d| d.id == disk_id) else { bail!("the backup has no disk {disk_id}") };
        let (bytes, pieces) = self.listed(dir, disk)?;
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(to).with_context(|| format!("creating {}", to.display()))?;
        let done = (|| -> Result<u64> {
            file.set_len(bytes)?;
            let mut buf = Vec::with_capacity(CHUNK as usize);
            let mut written = 0u64;
            for (n, name) in pieces.iter().enumerate() {
                going.step(CHUNK.min(bytes - n as u64 * CHUNK))?;
                let Some(name) = name else { continue };
                match self.piece(name, &mut buf) {
                    Ok(()) => {}
                    Err(Wrong::Missing) => bail!("the piece {name} of the disk {disk_id} is not in the store of backups"),
                    Err(Wrong::Damaged) => bail!("the piece {name} of the disk {disk_id} does not hold what it did when the backup was taken"),
                }
                let at = n as u64 * CHUNK;
                if buf.len() as u64 != CHUNK.min(bytes - at) {
                    bail!("the piece {name} of the disk {disk_id} is not of the size its place asks");
                }
                file.write_all_at(&buf, at)?;
                written += buf.len() as u64;
            }
            file.sync_all()?;
            Ok(written)
        })();
        if done.is_err() {
            let _ = std::fs::remove_file(to);
        }
        done.with_context(|| format!("writing the disk {disk_id} out to {}", to.display()))
    }

    /// Take a backup out of the list. Its pieces stay: others may be
    /// made of them too.
    pub fn delete(&self, dir: &Path) -> Result<()> {
        if !dir.starts_with(self.root.join("backups")) {
            bail!("{} is not a backup of this store", dir.display());
        }
        // Out of the list first, in one step, and then away.
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let going = dir.with_file_name(format!(".{name}.going"));
        std::fs::rename(dir, &going).with_context(|| format!("taking {} out of the list", dir.display()))?;
        std::fs::remove_dir_all(&going).with_context(|| format!("removing {}", going.display()))?;
        if let Some(machine) = dir.parent() {
            // The machine's directory goes with its last backup.
            let _ = std::fs::remove_dir(machine);
        }
        Ok(())
    }
}

enum Wrong {
    Missing,
    Damaged,
}

fn size_of(file: &std::fs::File) -> Result<u64> {
    let meta = file.metadata().context("asking the disk its size")?;
    if !meta.file_type().is_block_device() {
        return Ok(meta.len());
    }
    // A device says its size where it ends.
    let end = unsafe { libc::lseek(file.as_raw_fd(), 0, libc::SEEK_END) };
    if end < 0 {
        bail!("asking the device its size: {}", std::io::Error::last_os_error());
    }
    Ok(end as u64)
}

/// Whether the file system says nothing was ever written in these bytes.
/// One that cannot say is taken to hold something, and is read.
fn is_a_hole(file: &std::fs::File, at: u64, len: u64) -> bool {
    let data = unsafe { libc::lseek(file.as_raw_fd(), at as libc::off_t, libc::SEEK_DATA) };
    if data < 0 {
        // Past the last of the data there is none to seek to.
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO);
    }
    data as u64 >= at + len
}

fn write_whole(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    file.write_all(data)?;
    file.sync_all().with_context(|| format!("writing {}", path.display()))
}

fn sync_dir(dir: &Path) {
    if let Ok(dir) = std::fs::File::open(dir) {
        let _ = dir.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-backup-repo-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn of(id: &str) -> Of {
        Of { machine_id: id.into(), machine_name: "web".into(), cpus: 2, mem_mib: 1024, by: Some("admin".into()), note: None, node: Some("n1".into()), plan: None, running: false, machine: serde_json::json!({ "name": "web" }) }
    }

    /// A disk of `mib` MiB: noise at the start, a hole, a little at the end.
    fn disk(path: &Path, mib: u64, seed: u8) {
        let file = std::fs::File::create(path).unwrap();
        file.set_len(mib << 20).unwrap();
        let noise: Vec<u8> = (0..(5u32 << 20)).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8 ^ seed).collect();
        file.write_all_at(&noise, 0).unwrap();
        file.write_all_at(b"the end", (mib << 20) - 7).unwrap();
    }

    fn files_under(dir: &Path) -> usize {
        std::fs::read_dir(dir).map(|d| d.flatten().map(|e| if e.path().is_dir() { files_under(&e.path()) } else { 1 }).sum()).unwrap_or(0)
    }

    #[test]
    fn a_disk_comes_back_as_it_went_in_and_a_second_backup_adds_only_what_changed() {
        let root = scratch("round");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let mark = Repo::begin(&store).unwrap();
        assert_eq!(Repo::begin(&store).unwrap(), mark, "a store is taken for the one it is");
        let repo = Repo::at(&store);
        // 21 MiB and 7 bytes short of it: the last piece is not a whole one.
        let boot = root.join("disk.img");
        disk(&boot, 21, 0);
        std::fs::OpenOptions::new().write(true).open(&boot).unwrap().set_len((21 << 20) - 7).unwrap();
        let sources = [Source { id: "boot".into(), path: boot.clone() }];

        let first = repo.take(of("vm-1"), &sources, &Going::default()).unwrap();
        assert_eq!(first.disks[0].bytes, (21 << 20) - 7);
        // Two pieces of noise; the hole and the cut-off end are zeros.
        assert_eq!((first.disks[0].chunks, first.disks[0].new_chunks), (2, 2));
        assert_eq!(files_under(&store.join("chunks")), 2);
        assert!(first.read_bytes < first.bytes, "the hole was not read");

        let out = root.join("out.img");
        let (_, dir) = repo.find(&first.id).unwrap();
        repo.restore_disk(&first, &dir, "boot", &out, &Going::default()).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&boot).unwrap());
        assert!(repo.restore_disk(&first, &dir, "boot", &out, &Going::default()).is_err(), "a file that is there is not written over");

        // One byte changes in the second piece.
        std::fs::OpenOptions::new().write(true).open(&boot).unwrap().write_all_at(b"X", (4 << 20) + 9).unwrap();
        let second = repo.take(of("vm-1"), &sources, &Going::default()).unwrap();
        assert_eq!((second.disks[0].chunks, second.disks[0].new_chunks), (2, 1));
        assert_eq!(files_under(&store.join("chunks")), 3);
        assert_eq!(repo.list(Some("vm-1")).iter().map(|b| b.id.clone()).collect::<Vec<_>>(), vec![second.id.clone(), first.id.clone()]);
        assert_eq!(repo.list(None).len(), 2);

        // The first is still what it was, and stays so when the second goes.
        let (_, second_dir) = repo.find(&second.id).unwrap();
        repo.delete(&second_dir).unwrap();
        assert!(repo.find(&second.id).is_none());
        assert!(repo.verify(&first, &dir, &Going::default()).unwrap().whole());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn work_that_is_called_off_stops_and_leaves_nothing() {
        let root = scratch("off");
        let repo = Repo::at(root.join("store"));
        std::fs::create_dir_all(repo.root()).unwrap();
        Repo::begin(repo.root()).unwrap();
        let boot = root.join("boot.img");
        disk(&boot, 12, 9);
        let sources = [Source { id: "boot".into(), path: boot }];
        let off = Going::default();
        off.call_off();
        let refused = repo.take(of("vm-9"), &sources, &off).unwrap_err();
        assert!(format!("{refused:#}").contains("called off"), "{refused:#}");
        assert_eq!(crate::registry::status_of(&refused), axum::http::StatusCode::CONFLICT);
        assert!(repo.list(None).is_empty());
        assert_eq!(files_under(&repo.root().join("backups")), 0, "nothing half made is left");

        let going = Going::default();
        let backup = repo.take(of("vm-9"), &sources, &going).unwrap();
        assert_eq!(going.done.load(std::sync::atomic::Ordering::Relaxed), 12 << 20);
        assert_eq!(going.total.load(std::sync::atomic::Ordering::Relaxed), 12 << 20);
        let (_, dir) = repo.find(&backup.id).unwrap();
        let out = root.join("out.img");
        assert!(repo.restore_disk(&backup, &dir, "boot", &out, &off).is_err());
        assert!(!out.exists(), "a disk half written is not left");
        assert!(repo.verify(&backup, &dir, &off).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cleaning_takes_away_only_what_no_backup_names() {
        let root = scratch("clean");
        let repo = Repo::at(root.join("store"));
        std::fs::create_dir_all(repo.root()).unwrap();
        Repo::begin(repo.root()).unwrap();
        let boot = root.join("boot.img");
        let sources = [Source { id: "boot".into(), path: boot.clone() }];
        disk(&boot, 16, 1);
        let first = repo.take(of("vm-1"), &sources, &Going::default()).unwrap();
        disk(&boot, 16, 2);
        let second = repo.take(of("vm-1"), &sources, &Going::default()).unwrap();
        let pieces = files_under(&repo.root().join("chunks"));
        let now = std::time::Duration::ZERO;

        // Nothing to take away while both are there; nor while one is held.
        let none = repo.clean(now, false, &Going::default()).unwrap();
        assert_eq!((none.pieces, none.in_use as usize), (0, pieces));
        let taking = repo.hold(false).unwrap();
        assert!(repo.clean(now, false, &Going::default()).unwrap_err().to_string().contains("being taken"));
        drop(taking);

        // Protected, and said so in what is listed.
        let (_, dir) = repo.find(&second.id).unwrap();
        assert!(repo.protect(&dir, true).unwrap().protected);
        assert!(repo.find(&second.id).unwrap().0.protected);

        // The first goes: what only it named is found, and stays when only
        // asked, or when it is too new to be sure of.
        let (_, dir) = repo.find(&first.id).unwrap();
        repo.delete(&dir).unwrap();
        let asked = repo.clean(now, true, &Going::default()).unwrap();
        assert!(asked.dry && asked.pieces >= 1 && asked.bytes > 0, "{asked:?}");
        assert_eq!(files_under(&repo.root().join("chunks")), pieces);
        let young = repo.clean(std::time::Duration::from_secs(86400), false, &Going::default()).unwrap();
        assert_eq!((young.pieces, young.too_new), (0, asked.pieces));
        let done = repo.clean(now, false, &Going::default()).unwrap();
        assert_eq!((done.pieces, done.bytes), (asked.pieces, asked.bytes));
        assert_eq!(files_under(&repo.root().join("chunks")) as u64, pieces as u64 - done.pieces);

        // What is left is whole, and while cleaning nothing is taken.
        let (kept, dir) = repo.find(&second.id).unwrap();
        assert!(repo.verify(&kept, &dir, &Going::default()).unwrap().whole());
        let cleaning = repo.hold(true).unwrap();
        assert!(repo.take(of("vm-1"), &sources, &Going::default()).unwrap_err().to_string().contains("being cleaned"));
        drop(cleaning);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_piece_that_is_gone_or_changed_is_found_and_not_restored() {
        let root = scratch("verify");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        Repo::begin(&store).unwrap();
        let repo = Repo::at(&store);
        let boot = root.join("disk.img");
        disk(&boot, 12, 3);
        let backup = repo.take(of("vm-2"), &[Source { id: "boot".into(), path: boot }], &Going::default()).unwrap();
        let (_, dir) = repo.find(&backup.id).unwrap();
        let whole = repo.verify(&backup, &dir, &Going::default()).unwrap();
        assert!(whole.whole());
        assert_eq!(whole.chunks, 3);

        let (_, pieces) = repo.listed(&dir, &backup.disks[0]).unwrap();
        let names: Vec<String> = pieces.into_iter().flatten().collect();
        // One piece is changed for another that unpacks well, one is gone.
        std::fs::copy(repo.chunk_path(&names[1]), repo.chunk_path(&names[0])).unwrap();
        std::fs::remove_file(repo.chunk_path(&names[2])).unwrap();
        let found = repo.verify(&backup, &dir, &Going::default()).unwrap();
        assert!(!found.whole());
        assert_eq!((found.damaged.clone(), found.missing.clone()), (vec![names[0].clone()], vec![names[2].clone()]));
        let out = root.join("out.img");
        assert!(repo.restore_disk(&backup, &dir, "boot", &out, &Going::default()).is_err());
        assert!(!out.exists(), "half a disk is not left behind");

        // A list that was touched is not believed.
        let list = dir.join("boot.idx");
        let text = std::fs::read_to_string(&list).unwrap();
        std::fs::write(&list, text.replacen(&names[1], &names[0], 1)).unwrap();
        assert_eq!(repo.verify(&backup, &dir, &Going::default()).unwrap().lists_changed, vec!["boot".to_string()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_directory_that_holds_something_else_is_not_made_a_store_and_a_disk_in_use_is_not_taken() {
        let root = scratch("refusals");
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("disk.img"), b"a machine's").unwrap();
        assert!(Repo::begin(&other).is_err());
        assert!(!other.join(MARKER).exists());

        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        Repo::begin(&store).unwrap();
        let repo = Repo::at(&store);
        let boot = root.join("disk.img");
        disk(&boot, 8, 1);
        let held = std::fs::File::open(&boot).unwrap();
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        let refused = repo.take(of("vm-3"), &[Source { id: "boot".into(), path: boot.clone() }], &Going::default()).unwrap_err();
        assert!(refused.to_string().contains("in use"), "{refused}");
        drop(held);
        // A disk that is not there leaves no backup half made.
        assert!(repo.take(of("vm-3"), &[Source { id: "boot".into(), path: boot.clone() }, Source { id: "disk-1".into(), path: root.join("none.img") }], &Going::default()).is_err());
        assert!(repo.list(None).is_empty());
        assert!(repo.find("bk-../../x").is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
