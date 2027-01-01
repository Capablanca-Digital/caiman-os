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

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::unix::fs::{FileExt, FileTypeExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::changed::Since;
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
    /// The backup the pieces that were not read are taken from: those the
    /// machine's monitor says were not written since it. None when the
    /// disk was read whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// How many backups in a row took this disk by what its monitor
    /// noted, this one counted: 0 when it was read whole.
    #[serde(default)]
    pub run: u32,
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
    /// The disks were read whole although their monitor had noted what
    /// changed, and every piece it said was not written was held against
    /// the backup before: how many pieces that was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared: Option<u64>,
    /// Of those, the pieces that had changed: written without being
    /// noted. Any at all means the notes cannot be gone by.
    #[serde(default)]
    pub missed: u64,
    /// What the monitor notes is not gone by for this machine in this
    /// store, from a backup that found a piece missed onwards: its disks
    /// are read whole.
    #[serde(default)]
    pub notes_off: bool,
    /// The store this one was copied from, by its name then, and when:
    /// none for a backup taken of the machine's disks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_at: Option<DateTime<Utc>>,
    /// Until then nobody deletes it from here, whatever their role and
    /// whatever a plan keeps. It is made later and never sooner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_until: Option<DateTime<Utc>>,
    /// In an encrypted store: the key it is sealed with, and on disk the
    /// machine's name, the note and who took it, sealed. `sealed` is
    /// still there once read only when this cluster has not that key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<String>,
    /// The tenant it is of: the one its machine was of when it was
    /// taken, for good, whatever becomes of the machine. None: the
    /// provider's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

impl Backup {
    /// Whether it is locked at `now`, and until when.
    pub fn locked(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.locked_until.filter(|until| *until > now)
    }
}

/// What a copy of a backup in another store is given that the one it is
/// copied from may not have: the plan it is kept by there, and a lock.
#[derive(Debug, Clone, Default)]
pub struct There {
    pub plan: Option<String>,
    pub locked_until: Option<DateTime<Utc>>,
}

/// What copying a backup to another store took.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Copied {
    /// The pieces the backup is made of, and those the other store did
    /// not have yet: only they were sent.
    pub chunks: u64,
    pub sent_chunks: u64,
    /// What was sent, as the disks hold it, and what it added there, packed.
    pub sent_bytes: u64,
    pub stored_bytes: u64,
    pub seconds: f64,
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
    /// What its monitor noted as written since a backup to this store,
    /// when it did and the note is in good order.
    pub since: Option<Since>,
    /// The machine is stopped and this is its disk itself, a file: once
    /// the backup is whole, the note beside it counts from the backup.
    pub count_from_it: bool,
}

impl Source {
    pub fn read_whole(id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Source { id: id.into(), path: path.into(), since: None, count_from_it: false }
    }
}

/// How many backups in a row take a disk by what its monitor noted,
/// before one reads it whole and holds the notes to what it reads.
pub const RUN: u32 = 6;

/// A disk as taken: what the backup says of it, what was read and what
/// was added to the store, and when it was held to the backup before,
/// how many pieces were and how many were not as that one has them.
type TakenDisk = (KeptDisk, u64, u64, Option<(u64, u64)>);

/// A backup a disk is taken from where it was not written.
struct Based {
    since: Since,
    pieces: Vec<Option<String>>,
    run: u32,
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
    /// The store's id, as the notes of what changed name it.
    pub store: String,
    /// Read every disk whole, whatever was noted.
    pub whole: bool,
    /// Whether its disks were taken as they were at a moment while it ran.
    pub running: bool,
    /// The machine as it is, for whoever restores it.
    pub machine: Value,
    /// The tenant the machine is of.
    pub tenant: Option<String>,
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
    /// A vault: the pieces are there and are asked for, and under `root`
    /// is only what this node keeps of the vault's lists.
    far: Option<std::sync::Arc<crate::backup_vault::Far>>,
    /// An encrypted store, and the key its pieces are named and sealed with.
    key: Option<std::sync::Arc<crate::backup_key::Sealing>>,
    /// The keys before that one, which open what was sealed with them.
    older: Vec<std::sync::Arc<crate::backup_key::Sealing>>,
}

/// What a backup in an encrypted store says of its machine, sealed.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Words {
    machine_name: String,
    by: Option<String>,
    note: Option<String>,
    node: Option<String>,
}

/// What is said when a vault is asked for what it does not do.
fn not_of_a_vault(what: &str) -> anyhow::Error {
    Refusal::Invalid(format!("{what}: a vault keeps each backup until its day and lets go of it by itself, and has no order to delete, to write over or to keep for less")).into()
}

impl Repo {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Repo { root: root.into(), far: None, key: None, older: Vec::new() }
    }

    /// A vault, with what this node keeps of its lists under `root`.
    pub fn far(root: impl Into<PathBuf>, far: std::sync::Arc<crate::backup_vault::Far>) -> Self {
        Repo { root: root.into(), far: Some(far), key: None, older: Vec::new() }
    }

    /// The same store, encrypted: its pieces are named and sealed with `key`.
    pub fn sealed_with(mut self, key: std::sync::Arc<crate::backup_key::Sealing>) -> Self {
        self.key = Some(key);
        self
    }

    /// The same store, which opens too what was sealed with the keys
    /// the cluster had before.
    pub fn opening(mut self, older: Vec<std::sync::Arc<crate::backup_key::Sealing>>) -> Self {
        self.older = older;
        self
    }

    /// The key called `id`, of those this store is read with.
    fn key_called(&self, id: &str) -> Option<&std::sync::Arc<crate::backup_key::Sealing>> {
        self.key.iter().chain(&self.older).find(|k| k.id == id)
    }

    /// The key a backup is sealed with: its own if it says one that is
    /// had, and otherwise the one new backups are sealed with.
    fn key_of(&self, backup: &Backup) -> Option<&std::sync::Arc<crate::backup_key::Sealing>> {
        backup.key.as_deref().and_then(|id| self.key_called(id)).or(self.key.as_ref())
    }

    /// Refused when the backup is sealed with a key that is not had:
    /// said as that, and not as pieces that changed.
    fn opened(&self, backup: &Backup) -> Result<()> {
        match (&backup.sealed, &backup.key) {
            (Some(_), key) => Err(Refusal::NotNow(format!(
                "the backup {} is sealed with the key {}, which this cluster does not have: take it in with `caimanos backup key import FILE`",
                backup.id,
                key.as_deref().unwrap_or("of another cluster")
            ))
            .into()),
            _ => Ok(()),
        }
    }

    /// The name of a piece that holds `data`: its SHA-256, or in an
    /// encrypted store what only the key gives.
    fn name_of(&self, data: &[u8]) -> String {
        match &self.key {
            Some(key) => key.name(data),
            None => sha256(data),
        }
    }

    /// A piece packed, as its file is in this store.
    fn packed(&self, name: &str, data: &[u8], key: Option<&crate::backup_key::Sealing>) -> Result<Vec<u8>> {
        let packed = zstd::bulk::compress(data, ZSTD_LEVEL).context("packing a piece")?;
        Ok(match key {
            Some(key) => key.seal(name, &packed),
            None => packed,
        })
    }

    /// The backup as its `meta.json` says it here: in an encrypted store
    /// the machine's name, the note and who took it are sealed.
    fn to_write(&self, backup: &Backup) -> Result<String> {
        // What could not be opened here stays sealed as it is.
        // And a backup stays with the key its pieces are sealed with.
        let Some(key) = self.key_of(backup).filter(|_| backup.sealed.is_none()) else { return Ok(serde_json::to_string_pretty(backup)?) };
        let mut said = backup.clone();
        let words = Words { machine_name: std::mem::take(&mut said.machine_name), by: said.by.take(), note: said.note.take(), node: said.node.take() };
        said.sealed = Some(key.seal_words(&said.id, &serde_json::to_vec(&words)?)?);
        said.key = Some(key.id.clone());
        Ok(serde_json::to_string_pretty(&said)?)
    }

    /// The backup that a `meta.json` of this store says, with what was
    /// sealed opened. Without its key the backup is still told of, with
    /// no name.
    fn as_read(&self, text: &str) -> Option<Backup> {
        let mut backup: Backup = serde_json::from_str(text).ok()?;
        if let (Some(sealed), Some(key)) = (backup.sealed.as_ref(), self.key_of(&backup)) {
            if let Some(words) = key.open_words(&backup.id, sealed).and_then(|w| serde_json::from_slice::<Words>(&w).ok()) {
                (backup.machine_name, backup.by, backup.note, backup.node) = (words.machine_name, words.by, words.note, words.node);
                backup.sealed = None;
            }
        }
        Some(backup)
    }

    pub fn is_far(&self) -> bool {
        self.far.is_some()
    }

    /// Of `names`, the pieces this store does not hold.
    fn lacking(&self, names: &BTreeSet<&String>) -> Result<BTreeSet<String>> {
        match &self.far {
            Some(far) => far.lacking(&names.iter().map(|n| (*n).clone()).collect::<Vec<_>>()),
            None => Ok(names.iter().filter(|n| !self.chunk_path(n).is_file()).map(|n| (*n).clone()).collect()),
        }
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn begin(dir: &Path, key: Option<&crate::backup_key::Sealing>) -> Result<String> {
        Self::begin_knowing(dir, key, &[])
    }

    /// As `begin`, by a cluster that has the keys called `older` too: a
    /// store that was begun with one of them is its own.
    pub fn begin_knowing(dir: &Path, key: Option<&crate::backup_key::Sealing>, older: &[String]) -> Result<String> {
        if let Some(mark) = Self::mark_at(dir) {
            match (Self::key_at(dir), key) {
                (None, None) => {}
                (Some(theirs), Some(key)) if theirs == key.id || older.contains(&theirs) => {}
                (Some(theirs), Some(_)) => bail!("it is an encrypted store of backups sealed with the key {theirs}, which is not a key of this cluster: take that key in first with `caimanos backup key import FILE`"),
                (Some(_), None) => bail!("it is an encrypted store of backups: add it with --encrypted"),
                (None, Some(_)) => bail!("it is a store of backups that is not encrypted, and holds backups as they are: a store is encrypted from its first day, so give an empty directory"),
            }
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
        let mut said = serde_json::json!({ "what": "A store of backups of Caimanos machines.", "format": FORMAT, "mark": mark, "chunkBytes": CHUNK, "since": Utc::now() });
        if let Some(key) = key {
            said["encrypted"] = Value::Bool(true);
            said["key"] = Value::String(key.id.clone());
            said["what"] = Value::String("An encrypted store of backups of Caimanos machines. Its pieces open only with the key of the cluster that made it.".into());
        }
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

    /// The key the store at `dir` says it is sealed with, if it is encrypted.
    pub fn key_at(dir: &Path) -> Option<String> {
        let said: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(MARKER)).ok()?).ok()?;
        said.get("key").and_then(Value::as_str).map(str::to_string)
    }

    fn chunk_path(&self, name: &str) -> PathBuf {
        self.root.join("chunks").join(&name[..2]).join(&name[2..4]).join(name)
    }

    /// Keep one piece. What it added to the store, packed; nothing when
    /// the piece was there already.
    fn keep(&self, name: &str, data: &[u8]) -> Result<u64> {
        self.keep_sealed(name, data, self.key.as_deref())
    }

    /// Keep one piece sealed with `key`, which is not always the one new
    /// backups are sealed with: a backup copied here stays with its own.
    fn keep_sealed(&self, name: &str, data: &[u8], key: Option<&crate::backup_key::Sealing>) -> Result<u64> {
        if let Some(far) = &self.far {
            let packed = self.packed(name, data, key)?;
            let bytes = packed.len() as u64;
            return Ok(if far.keep(name, packed)? { bytes } else { 0 });
        }
        let path = self.chunk_path(name);
        if path.is_file() {
            return Ok(0);
        }
        let dir = path.parent().expect("a piece is in a directory");
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let packed = self.packed(name, data, key)?;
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
        let packed = match &self.far {
            // A vault that does not answer is not a piece that changed:
            // it is said as missing, and asking again may find it.
            Some(far) => match far.chunk(name) {
                Ok(Some(packed)) => packed,
                Ok(None) | Err(_) => return Err(Wrong::Missing),
            },
            None => match std::fs::read(self.chunk_path(name)) {
                Ok(packed) => packed,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Wrong::Missing),
                Err(_) => return Err(Wrong::Damaged),
            },
        };
        // A piece opens with the key it was sealed with and no other:
        // the one in use is tried first, then those before it.
        let (packed, key) = match &self.key {
            Some(_) => self.key.iter().chain(&self.older).find_map(|key| key.open(name, &packed).map(|opened| (opened, Some(key)))).ok_or(Wrong::Damaged)?,
            None => (packed, None),
        };
        into.clear();
        let mut unpacker = zstd::stream::read::Decoder::new(&packed[..]).map_err(|_| Wrong::Damaged)?;
        // Never more than a piece: a file that unpacks to more is not one.
        if (&mut unpacker).take(CHUNK + 1).read_to_end(into).is_err() || into.len() as u64 > CHUNK {
            return Err(Wrong::Damaged);
        }
        let named = match key {
            Some(key) => key.name(into),
            None => sha256(into),
        };
        if named != name {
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
        if self.is_far() {
            return Err(not_of_a_vault("protection is of the stores Caimanos deletes from"));
        }
        self.written_again(dir, |backup| {
            backup.protected = protected;
            Ok(())
        })
    }

    /// Lock a backup until `until`: later than it was locked, or it is
    /// refused. A lock is made longer and never shorter.
    pub fn lock(&self, dir: &Path, until: DateTime<Utc>) -> Result<Backup> {
        if let Some(far) = &self.far {
            // The vault's word is what holds: what it answers is written
            // in what this node keeps of it.
            let (machine, name) = far_names(dir)?;
            let kept = far.lock(&machine, &name, until)?;
            crate::backup_vault::said_here(dir, kept)?;
            return Ok(serde_json::from_str(&std::fs::read_to_string(dir.join("meta.json"))?)?);
        }
        self.written_again(dir, |backup| match backup.locked_until {
            Some(was) if until < was => Err(Refusal::Invalid(format!(
                "the backup {} is locked until {}: a lock is made longer, never shorter",
                backup.id,
                was.format("%Y-%m-%d %H:%M UTC")
            ))
            .into()),
            _ => {
                backup.locked_until = Some(until);
                Ok(())
            }
        })
    }

    /// Say whose a backup is, where it does not say: one taken before
    /// backups had an owner.
    pub fn owned(&self, dir: &Path, tenant: &str) -> Result<Backup> {
        if self.is_far() {
            return Err(not_of_a_vault("whose a backup is"));
        }
        self.written_again(dir, |backup| {
            backup.tenant.get_or_insert_with(|| tenant.to_string());
            Ok(())
        })
    }

    fn written_again(&self, dir: &Path, change: impl FnOnce(&mut Backup) -> Result<()>) -> Result<Backup> {
        let meta = dir.join("meta.json");
        let mut backup = self.as_read(&std::fs::read_to_string(&meta).with_context(|| format!("reading {}", meta.display()))?).ok_or_else(|| anyhow::anyhow!("{} is not what a backup says of itself", meta.display()))?;
        change(&mut backup)?;
        let tmp = dir.join(".meta.json.new");
        write_whole(&tmp, self.to_write(&backup)?.as_bytes())?;
        std::fs::rename(&tmp, &meta).with_context(|| format!("writing {}", meta.display()))?;
        sync_dir(dir);
        Ok(backup)
    }

    /// Take away the pieces no backup names any more, and so give their
    /// room back. Only those older than `settled`: a piece that new may
    /// be of something this node does not see whole yet. With `dry`
    /// nothing is taken away. The store is held alone meanwhile.
    pub fn clean(&self, settled: std::time::Duration, dry: bool, going: &Going) -> Result<Cleaned> {
        if self.is_far() {
            return Err(not_of_a_vault("a vault is not cleaned from here"));
        }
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
        if self.is_far() {
            return Err(Refusal::Invalid("a backup is taken to a store of the cluster and copied to a vault from there (caimanos backup copy, or --also-to on a plan)".into()).into());
        }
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
        // Once a backup of this machine found a written piece that was
        // not noted, the notes are not gone by again.
        let notes_off = self.list(Some(&of.machine_id)).first().is_some_and(|last| last.notes_off);
        let id = fresh("bk");
        let taken_at = Utc::now();
        let home = self.dir_of_machine(&of.machine_id);
        let building = home.join(format!(".{id}.building"));
        std::fs::create_dir_all(&building).with_context(|| format!("creating {}", building.display()))?;
        let built = (|| -> Result<Backup> {
            let (mut disks, mut read_bytes, mut stored_bytes) = (Vec::new(), 0u64, 0u64);
            let (mut compared, mut missed) = (None::<u64>, 0u64);
            for (source, file) in sources.iter().zip(&held) {
                let based = self.based(&of, source, size_of(file)?);
                let whole = of.whole || notes_off || based.as_ref().is_some_and(|b| b.run >= RUN);
                let (kept, read, stored, held_to) =
                    self.take_disk(&source.id, file, &building, going, based.as_ref(), whole).with_context(|| format!("taking the disk {} ({})", source.id, source.path.display()))?;
                read_bytes += read;
                stored_bytes += stored;
                if let Some((looked, wrong)) = held_to {
                    compared = Some(compared.unwrap_or(0) + looked);
                    missed += wrong;
                }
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
                tenant: of.tenant.clone(),
                protected: false,
                locked_until: None,
                compared,
                missed,
                notes_off: notes_off || missed > 0,
                copied_from: None,
                copied_at: None,
                key: self.key.as_ref().map(|k| k.id.clone()),
                sealed: None,
            };
            let machine = serde_json::to_string_pretty(&of.machine)?;
            let machine = match &self.key {
                Some(key) => key.seal_words(&format!("{id} machine"), machine.as_bytes())?,
                None => machine,
            };
            write_whole(&building.join("machine.json"), machine.as_bytes())?;
            write_whole(&building.join("meta.json"), self.to_write(&backup)?.as_bytes())?;
            sync_dir(&building);
            let named = home.join(format!("{}-{id}", taken_at.format("%Y%m%dT%H%M%SZ")));
            std::fs::rename(&building, &named).context("giving the backup its name")?;
            sync_dir(&home);
            // The disks of a stopped machine are still held: what is noted
            // beside each now counts from this backup. One that cannot be
            // written is taken away, and the next backup reads whole.
            for (source, file) in sources.iter().zip(&held).filter(|(s, _)| s.count_from_it) {
                let noted = size_of(file).and_then(|bytes| crate::changed::count_from(&source.path, bytes, &of.store, &id));
                if noted.is_err() || backup.notes_off {
                    crate::changed::forget(&source.path);
                }
            }
            Ok(backup)
        })();
        if built.is_err() {
            let _ = std::fs::remove_dir_all(&building);
        }
        built
    }

    /// The backup a disk can be taken from where it was not written, if
    /// what was noted of the disk counts from one that is here, of this
    /// machine, with this disk at this size and its list in good order.
    fn based(&self, of: &Of, source: &Source, bytes: u64) -> Option<Based> {
        let since = source.since.clone()?;
        let (base, dir) = self.find(&since.base)?;
        if base.machine_id != of.machine_id || base.notes_off {
            return None;
        }
        // Pieces sealed with a key before this one are not reused: after
        // the key is changed, the disk is read whole and stored again.
        if base.key != self.key.as_ref().map(|k| k.id.clone()) {
            return None;
        }
        let disk = base.disks.iter().find(|d| d.id == source.id && d.bytes == bytes)?;
        let (_, pieces) = self.listed(&dir, disk).ok()?;
        if (since.words.len() as u64) < bytes.div_ceil(CHUNK).div_ceil(64) {
            return None;
        }
        Some(Based { since, pieces, run: disk.run })
    }

    /// One disk: its list written in `dir`, what was read of it and what
    /// it added to the store. With a backup to go by, the pieces that
    /// were not written since it are taken from its list and not read;
    /// when `whole`, they are read all the same and held against that
    /// list: how many were, and how many were not as it says.
    fn take_disk(&self, id: &str, file: &std::fs::File, dir: &Path, going: &Going, based: Option<&Based>, whole: bool) -> Result<TakenDisk> {
        let bytes = size_of(file)?;
        let mut list = format!("{INDEX_HEAD} {bytes} {CHUNK}\n");
        let mut buf = vec![0u8; CHUNK as usize];
        let (mut chunks, mut new_chunks, mut read, mut stored) = (0u64, 0u64, 0u64, 0u64);
        let (mut looked, mut wrong, mut spared) = (0u64, 0u64, 0u64);
        let mut at = 0u64;
        while at < bytes {
            let len = CHUNK.min(bytes - at) as usize;
            let piece = &mut buf[..len];
            // What the backup before has here, when nothing was written
            // here since.
            let before = based.filter(|b| !b.since.has(at / CHUNK)).and_then(|b| b.pieces.get((at / CHUNK) as usize));
            let as_before = match before {
                Some(None) if !whole => true,
                // A piece the store has lost is read again.
                Some(Some(name)) if !whole => self.chunk_path(name).is_file(),
                _ => false,
            };
            let now: Option<String> = if as_before {
                spared += 1;
                let name = before.cloned().flatten();
                chunks += name.is_some() as u64;
                name
            } else if is_a_hole(file, at, len as u64) {
                None
            } else {
                file.read_exact_at(piece, at).with_context(|| format!("reading at {at}"))?;
                read += len as u64;
                if piece.iter().all(|b| *b == 0) {
                    None
                } else {
                    let name = self.name_of(piece);
                    let added = self.keep(&name, piece)?;
                    chunks += 1;
                    if added > 0 {
                        new_chunks += 1;
                        stored += added;
                    }
                    Some(name)
                }
            };
            if let (Some(before), false) = (before, as_before) {
                if whole {
                    looked += 1;
                    wrong += (*before != now) as u64;
                }
            }
            list.push_str(now.as_deref().unwrap_or(ZEROS));
            list.push('\n');
            at += len as u64;
            going.step(len as u64)?;
        }
        write_whole(&dir.join(format!("{id}.idx")), list.as_bytes())?;
        let by_notes = based.filter(|_| !whole && spared > 0);
        let kept = KeptDisk {
            id: id.to_string(),
            bytes,
            chunks,
            new_chunks,
            index_sha256: sha256(list.as_bytes()),
            since: by_notes.map(|b| b.since.base.clone()),
            run: by_notes.map_or(0, |b| b.run + 1),
        };
        Ok((kept, read, stored, based.filter(|_| whole).map(|_| (looked, wrong))))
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
                if let Some(backup) = std::fs::read_to_string(dir.path().join("meta.json")).ok().and_then(|t| self.as_read(&t)) {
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
                let backup = self.as_read(&std::fs::read_to_string(dir.path().join("meta.json")).ok()?)?;
                return (backup.id == id).then(|| (backup, dir.path()));
            }
        }
        None
    }

    /// The machine as the backup has it.
    pub fn machine_of(&self, dir: &Path) -> Result<Value> {
        let text = std::fs::read_to_string(dir.join("machine.json")).context("reading the machine the backup is of")?;
        if self.key.is_none() {
            return Ok(serde_json::from_str(&text)?);
        }
        let id = dir.file_name().and_then(|n| n.to_str()).and_then(|n| n.rfind("-bk-").map(|at| &n[at + 1..])).unwrap_or_default();
        let opened = self.key.iter().chain(&self.older).find_map(|key| key.open_words(&format!("{id} machine"), &text)).ok_or_else(|| anyhow::anyhow!("what the backup says of its machine does not open with the key of this cluster"))?;
        Ok(serde_json::from_slice(&opened)?)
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
        self.opened(backup)?;
        // In an encrypted vault only the cluster can hold a piece to its
        // name, so there every piece is fetched and opened here.
        if let Some(far) = self.far.as_ref().filter(|_| self.key.is_none()) {
            // Read where it is: the vault reads its own pieces again.
            let (machine, name) = far_names(dir)?;
            let said = far.verify(&machine, &name)?;
            let count = |key: &str| said[key].as_u64().unwrap_or(0);
            let names = |key: &str| said[key].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect()).unwrap_or_default();
            going.more(count("chunks"));
            return Ok(Verified {
                chunks: count("chunks"),
                bytes: count("bytes"),
                missing_count: count("missingCount"),
                damaged_count: count("damagedCount"),
                missing: names("missing"),
                damaged: names("damaged"),
                seconds: said["seconds"].as_f64().unwrap_or(0.0),
                ..Verified::default()
            });
        }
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
        self.opened(backup)?;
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

    /// Copy a backup of this store to the store `to`, where it is the
    /// same backup, under the same id. Only the pieces `to` does not
    /// have are sent, each held to its name as it leaves and kept there
    /// as any piece is; the backup shows there when all of it has
    /// arrived, and not before. Stopped half way, what arrived stays,
    /// and asking again sends the rest. `from` is this store's name.
    pub fn copy_to(&self, backup: &Backup, dir: &Path, to: &Repo, from: &str, given: &There, going: &Going) -> Result<(Backup, Copied)> {
        let began = std::time::Instant::now();
        self.opened(backup)?;
        // Sealed on the way when only the other store is encrypted; as
        // they are when both are; and never out of an encrypted store
        // into the clear.
        let sealing = match (&self.key, &to.key) {
            (Some(_), None) => return Err(Refusal::Invalid("a backup of an encrypted store is not copied to one that is not: it would leave there, for anyone to read, what was sealed here".into()).into()),
            (None, Some(_)) => true,
            _ => false,
        };
        // A backup that is sealed stays sealed with its own key, which
        // the other store has to be read with too.
        let own = match (&self.key, backup.key.as_deref()) {
            (Some(_), Some(id)) => match to.key_called(id) {
                Some(key) => Some(key.clone()),
                None => return Err(Refusal::Invalid(format!("the two stores are sealed with different keys: the backup is sealed with {id}, which the store it would go to is not read with")).into()),
            },
            _ => None,
        };
        let seal_with = if sealing { to.key.clone() } else { own };
        if to.find(&backup.id).is_some() {
            return Err(Refusal::Invalid(format!("the backup {} is in that store already", backup.id)).into());
        }
        // Neither store is cleaned meanwhile.
        let (_here, _there) = (self.hold(false)?, to.hold(false)?);
        let mut lists = Vec::new();
        for disk in &backup.disks {
            let (_, pieces) = self.listed(dir, disk)?;
            lists.push(pieces);
        }
        let names: BTreeSet<&String> = lists.iter().flatten().flatten().collect();
        going.more(names.len() as u64);
        let mut copied = Copied { chunks: names.len() as u64, ..Copied::default() };
        let mut buf = Vec::with_capacity(CHUNK as usize);
        // In an encrypted store a piece is called by another name, which
        // only its content and the key say: so every piece is read here,
        // and those the other store has are not sent again.
        let mut called: BTreeMap<String, String> = BTreeMap::new();
        let lacking = if sealing { BTreeSet::new() } else { to.lacking(&names)? };
        for name in names {
            going.step(1)?;
            if !sealing && !lacking.contains(name) {
                continue;
            }
            match self.piece(name, &mut buf) {
                Ok(()) => {}
                Err(Wrong::Missing) => bail!("the piece {name} is not in the store the backup is copied from: nothing of the backup shows in the other"),
                Err(Wrong::Damaged) => bail!("the piece {name} does not hold what it did when the backup was taken: nothing of the backup shows in the other store"),
            }
            let there = if sealing { to.name_of(&buf) } else { name.clone() };
            if !sealing || to.lacking(&BTreeSet::from([&there]))?.contains(&there) {
                copied.stored_bytes += to.keep_sealed(&there, &buf, seal_with.as_deref())?;
                copied.sent_chunks += 1;
                copied.sent_bytes += buf.len() as u64;
            }
            if sealing {
                called.insert(name.clone(), there);
            }
        }
        // The files of the backup as the other store keeps them.
        let mut there = Backup { plan: given.plan.clone(), protected: false, locked_until: given.locked_until, copied_from: Some(from.to_string()), copied_at: Some(Utc::now()), key: seal_with.as_ref().map(|k| k.id.clone()), ..backup.clone() };
        let mut files = BTreeMap::new();
        for disk in there.disks.iter_mut() {
            let list = format!("{}.idx", disk.id);
            let mut text = std::fs::read_to_string(dir.join(&list)).with_context(|| format!("reading the list of pieces of the disk {}", disk.id))?;
            if sealing {
                let mut lines = text.lines();
                let mut renamed = format!("{}\n", lines.next().unwrap_or_default());
                for line in lines {
                    renamed.push_str(called.get(line).map(String::as_str).unwrap_or(line));
                    renamed.push('\n');
                }
                text = renamed;
                disk.index_sha256 = sha256(text.as_bytes());
            }
            files.insert(list, text);
        }
        let machine = std::fs::read_to_string(dir.join("machine.json")).context("reading what the machine was")?;
        let machine = match (&to.key, sealing) {
            (Some(key), true) => key.seal_words(&format!("{} machine", backup.id), machine.as_bytes())?,
            _ => machine,
        };
        files.insert("machine.json".to_string(), machine);
        let kept_names: BTreeSet<String> = if sealing { called.values().cloned().collect() } else { lists.iter().flatten().flatten().cloned().collect() };
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let home = to.dir_of_machine(&backup.machine_id);
        if let Some(far) = &to.far {
            // The vault takes the backup whole or not at all, once it has
            // seen that it holds every piece; and it is the vault that
            // says until when it keeps it.
            files.insert("meta.json".to_string(), to.to_write(&there)?);
            there.locked_until = Some(far.put_backup(&backup.machine_id, &name, &files, given.locked_until)?);
            // Shown here at once, as the vault has it.
            let kept = home.join(&name);
            let written = std::fs::create_dir_all(&kept).map_err(anyhow::Error::from).and_then(|()| {
                for (file, text) in &files {
                    write_whole(&kept.join(file), text.as_bytes())?;
                }
                write_whole(&kept.join("meta.json"), to.to_write(&there)?.as_bytes())
            });
            if written.is_err() {
                let _ = std::fs::remove_dir_all(&kept);
            }
            copied.seconds = (began.elapsed().as_secs_f64() * 10.0).round() / 10.0;
            return Ok((there, copied));
        }
        let building = home.join(format!(".{}.building", backup.id));
        let _ = std::fs::remove_dir_all(&building);
        std::fs::create_dir_all(&building).with_context(|| format!("creating {}", building.display()))?;
        let built = (|| -> Result<Backup> {
            for (file, text) in &files {
                write_whole(&building.join(file), text.as_bytes())?;
            }
            // What a plan keeps and what is protected is said store by store.
            write_whole(&building.join("meta.json"), to.to_write(&there)?.as_bytes())?;
            sync_dir(&building);
            // Every piece is there now, as it was written: seen again
            // before the backup is given its name.
            for name in &kept_names {
                if !to.chunk_path(name).is_file() {
                    bail!("the piece {name} did not stay in the store it was copied to");
                }
            }
            std::fs::rename(&building, home.join(&name)).context("giving the backup its name")?;
            sync_dir(&home);
            Ok(there)
        })();
        if built.is_err() {
            let _ = std::fs::remove_dir_all(&building);
        }
        copied.seconds = (began.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        Ok((built?, copied))
    }

    /// Take a backup out of the list. Its pieces stay: others may be
    /// made of them too.
    pub fn delete(&self, dir: &Path) -> Result<()> {
        if self.is_far() {
            return Err(not_of_a_vault("a backup in a vault is not deleted from Caimanos"));
        }
        if !dir.starts_with(self.root.join("backups")) {
            bail!("{} is not a backup of this store", dir.display());
        }
        // Asked here and not only of who asks: whatever deletes a backup
        // comes through this.
        if let Ok(backup) = std::fs::read_to_string(dir.join("meta.json")).map_err(anyhow::Error::from).and_then(|t| Ok(serde_json::from_str::<Backup>(&t)?)) {
            if let Some(until) = backup.locked(Utc::now()) {
                return Err(Refusal::NotNow(format!("the backup {} is locked until {}: nobody deletes it before", backup.id, until.format("%Y-%m-%d %H:%M UTC"))).into());
            }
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

/// The machine and the backup a directory of what this node keeps of a
/// vault is of, as the vault names them.
fn far_names(dir: &Path) -> Result<(String, String)> {
    let name = |p: Option<&Path>| p.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    match (name(dir.parent()), name(Some(dir))) {
        (Some(machine), Some(backup)) => Ok((machine, backup)),
        _ => bail!("{} is not a backup of a vault", dir.display()),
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
        Of { machine_id: id.into(), machine_name: "web".into(), cpus: 2, mem_mib: 1024, by: Some("admin".into()), note: None, node: Some("n1".into()), plan: None, store: "bs-test".into(), whole: false, running: false, machine: serde_json::json!({ "name": "web" }), tenant: None }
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

    /// Every file under `dir`, read whole.
    fn all_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            match entry.path().is_dir() {
                true => all.extend(all_under(&entry.path())),
                false => all.push((entry.path(), std::fs::read(entry.path()).unwrap())),
            }
        }
        all
    }

    #[test]
    fn in_an_encrypted_store_nothing_of_the_machine_is_to_be_read_and_it_comes_back_with_the_key_only() {
        use crate::backup_key::Sealing;
        let root = scratch("sealed");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let (ours, theirs) = (std::sync::Arc::new(Sealing::of(&[3; 32])), std::sync::Arc::new(Sealing::of(&[4; 32])));
        let mark = Repo::begin(&store, Some(&ours)).unwrap();
        assert_eq!(Repo::key_at(&store).as_deref(), Some(ours.id.as_str()));
        assert_eq!(Repo::begin(&store, Some(&ours)).unwrap(), mark, "taken for the one it is, with its key");
        assert!(format!("{:#}", Repo::begin(&store, None).unwrap_err()).contains("--encrypted"), "not as a store that is not encrypted");
        assert!(format!("{:#}", Repo::begin(&store, Some(&theirs)).unwrap_err()).contains("not a key of this cluster"), "nor with another key");
        let repo = Repo::at(&store).sealed_with(ours.clone());

        // A disk that holds a line anyone would know, in a piece that packs to almost nothing.
        let boot = root.join("disk.img");
        disk(&boot, 21, 0);
        let known = b"root:x:0:0:root:/root:/bin/bash\n".repeat(1000);
        std::fs::OpenOptions::new().write(true).open(&boot).unwrap().write_all_at(&known, 8 << 20).unwrap();
        let sources = [Source::read_whole("boot", boot.clone())];
        let mut of_it = of("vm-1");
        (of_it.machine_name, of_it.note, of_it.machine) = ("payroll-db".into(), Some("before the audit".into()), serde_json::json!({ "name": "payroll-db", "sshKey": "ssh-ed25519 AAAAsecretkey" }));
        let first = repo.take(of_it, &sources, &Going::default()).unwrap();
        assert_eq!((first.machine_name.as_str(), first.key.as_deref()), ("payroll-db", Some(ours.id.as_str())));

        // Nothing under the store says the machine's name, the note, its key, or what its disk holds.
        let piece = std::fs::read(&boot).unwrap()[8 << 20..12 << 20].to_vec();
        let (plain_name, packed) = (sha256(&piece), zstd::bulk::compress(&piece, ZSTD_LEVEL).unwrap());
        for (path, bytes) in all_under(&store) {
            for secret in [&b"payroll-db"[..], b"before the audit", b"AAAAsecretkey", b"root:x:0:0", &packed[..]] {
                assert!(!bytes.windows(secret.len()).any(|w| w == secret), "{} says {:?}", path.display(), String::from_utf8_lossy(&secret[..secret.len().min(20)]));
            }
            assert!(!path.to_string_lossy().contains(&plain_name), "a piece is not called by the SHA-256 of what it holds");
        }
        for (path, bytes) in all_under(&store.join("chunks")) {
            assert!(crate::backup_key::whole(&bytes), "{} is told whole without the key", path.display());
        }

        // It comes back as it went in, is found and listed by name, and verifies.
        let (found, dir) = repo.find(&first.id).unwrap();
        assert_eq!((found.machine_name.as_str(), found.note.as_deref(), found.by.as_deref()), ("payroll-db", Some("before the audit"), Some("admin")));
        assert_eq!(repo.machine_of(&dir).unwrap()["sshKey"], "ssh-ed25519 AAAAsecretkey");
        let out = root.join("out.img");
        repo.restore_disk(&first, &dir, "boot", &out, &Going::default()).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&boot).unwrap());
        assert!(repo.verify(&first, &dir, &Going::default()).unwrap().whole());

        // A second backup adds only what changed, and protecting one keeps its name.
        std::fs::OpenOptions::new().write(true).open(&boot).unwrap().write_all_at(b"X", (4 << 20) + 9).unwrap();
        let second = repo.take(of("vm-1"), &sources, &Going::default()).unwrap();
        assert_eq!((second.disks[0].chunks, second.disks[0].new_chunks), (4, 1));
        assert_eq!(repo.protect(&dir, true).unwrap().machine_name, "payroll-db");
        let again = repo.list(Some("vm-1")).into_iter().find(|b| b.id == first.id).unwrap();
        assert!(again.protected && again.machine_name == "payroll-db" && again.sealed.is_none());

        // Without the key, or with another: it is told of with no name, and nothing of it opens.
        for blind in [Repo::at(&store), Repo::at(&store).sealed_with(theirs.clone())] {
            let (told, dir) = blind.find(&first.id).unwrap();
            assert!(told.machine_name.is_empty() && told.note.is_none() && told.sealed.is_some() && told.taken_at == first.taken_at);
            let _ = std::fs::remove_file(&out);
            assert!(blind.restore_disk(&told, &dir, "boot", &out, &Going::default()).is_err());
            assert!(format!("{:#}", blind.verify(&told, &dir, &Going::default()).unwrap_err()).contains("does not have"));
        }
        // And what it says of itself is left sealed as it was by whoever cannot open it.
        Repo::at(&store).sealed_with(theirs.clone()).protect(&dir, false).unwrap();
        assert_eq!(repo.find(&first.id).unwrap().0.machine_name, "payroll-db");

        // A piece changed on the store's disk is found, by the key and without it.
        let (path, mut bytes) = all_under(&store.join("chunks")).remove(0);
        let at = bytes.len() / 2;
        bytes[at] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(!crate::backup_key::whole(&bytes));
        let (_, second_dir) = repo.find(&second.id).unwrap();
        assert!(!repo.verify(&second, &second_dir, &Going::default()).unwrap().whole() || !repo.verify(&first, &dir, &Going::default()).unwrap().whole());

        bytes[at] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        // Never out of an encrypted store into one that is not.
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        Repo::begin(&plain, None).unwrap();
        let clear = Repo::at(&plain);
        assert!(format!("{:#}", repo.copy_to(&first, &dir, &clear, "sealed", &There::default(), &Going::default()).unwrap_err()).contains("is not copied to one that is not"));
        assert!(format!("{:#}", Repo::begin(&plain, Some(&ours)).unwrap_err()).contains("from its first day"));
        // Nor between stores sealed with different keys.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        Repo::begin(&other, Some(&theirs)).unwrap();
        assert!(format!("{:#}", repo.copy_to(&first, &dir, &Repo::at(&other).sealed_with(theirs.clone()), "sealed", &There::default(), &Going::default()).unwrap_err()).contains("different keys"));

        // From one encrypted store to another of the same key the pieces
        // go as they are: the same names, the same files.
        let twin = root.join("twin");
        std::fs::create_dir_all(&twin).unwrap();
        Repo::begin(&twin, Some(&ours)).unwrap();
        let twin_repo = Repo::at(&twin).sealed_with(ours.clone());
        let (there, copied) = repo.copy_to(&first, &dir, &twin_repo, "sealed", &There::default(), &Going::default()).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks, there.machine_name.as_str()), (4, 4, "payroll-db"));
        for (path, bytes) in all_under(&twin.join("chunks")) {
            assert_eq!(std::fs::read(store.join(path.strip_prefix(&twin).unwrap())).unwrap(), bytes, "the piece is the same file in both");
        }
        let (kept, kept_at) = twin_repo.find(&first.id).unwrap();
        assert_eq!((kept.note.as_deref(), kept.copied_from.as_deref()), (Some("before the audit"), Some("sealed")));
        assert!(twin_repo.verify(&kept, &kept_at, &Going::default()).unwrap().whole());
        assert_eq!(twin_repo.machine_of(&kept_at).unwrap()["sshKey"], "ssh-ed25519 AAAAsecretkey");

        // From a store in the clear to an encrypted one, it is sealed on
        // the way: pieces under their sealed names, nothing readable, and
        // those the other store has are not kept twice.
        let third = clear.take({ let mut o = of("vm-1"); (o.machine_name, o.note, o.machine) = ("payroll-db".into(), Some("before the audit".into()), serde_json::json!({ "name": "payroll-db", "sshKey": "ssh-ed25519 AAAAsecretkey" })); o }, &sources, &Going::default()).unwrap();
        let (_, third_at) = clear.find(&third.id).unwrap();
        let before = all_under(&twin.join("chunks")).len();
        let (there, copied) = clear.copy_to(&third, &third_at, &twin_repo, "plain", &There::default(), &Going::default()).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks), (4, 1), "the disk changed by one piece since the first backup");
        assert_eq!(all_under(&twin.join("chunks")).len(), before + 1);
        assert_eq!(there.key.as_deref(), Some(ours.id.as_str()));
        let (kept, kept_at) = twin_repo.find(&third.id).unwrap();
        assert_eq!((kept.machine_name.as_str(), kept.note.as_deref()), ("payroll-db", Some("before the audit")));
        assert_ne!(kept.disks[0].index_sha256, third.disks[0].index_sha256, "the list names the pieces as this store calls them");
        assert!(twin_repo.verify(&kept, &kept_at, &Going::default()).unwrap().whole());
        let out = root.join("out3.img");
        twin_repo.restore_disk(&kept, &kept_at, "boot", &out, &Going::default()).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&boot).unwrap());
        assert_eq!(twin_repo.machine_of(&kept_at).unwrap()["sshKey"], "ssh-ed25519 AAAAsecretkey");
        for (path, bytes) in all_under(&twin) {
            for secret in [&b"payroll-db"[..], b"before the audit", b"AAAAsecretkey", b"root:x:0:0"] {
                assert!(!bytes.windows(secret.len()).any(|w| w == secret), "{} says {:?}", path.display(), String::from_utf8_lossy(secret));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn after_the_key_is_changed_what_the_old_one_sealed_still_opens_and_nothing_of_it_is_reused() {
        use crate::backup_key::Sealing;
        use std::sync::Arc;
        let root = scratch("rekeyed");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let (first_key, second_key) = (Arc::new(Sealing::of(&[5; 32])), Arc::new(Sealing::of(&[6; 32])));
        Repo::begin(&store, Some(&first_key)).unwrap();
        let before = Repo::at(&store).sealed_with(first_key.clone());
        let boot = root.join("disk.img");
        disk(&boot, 21, 0);
        let sources = [Source::read_whole("boot", boot.clone())];
        let mut of_it = of("vm-1");
        of_it.machine_name = "payroll-db".into();
        let old = before.take(of_it, &sources, &Going::default()).unwrap();
        let pieces_before = all_under(&store.join("chunks")).len();

        // The cluster changes its key: the store is its own still, by the key it had.
        assert!(Repo::begin(&store, Some(&second_key)).is_err());
        Repo::begin_knowing(&store, Some(&second_key), &[first_key.id.clone()]).unwrap();
        assert_eq!(Repo::key_at(&store).as_deref(), Some(first_key.id.as_str()), "and is still called by the key it was begun with");
        let after = Repo::at(&store).sealed_with(second_key.clone()).opening(vec![first_key.clone()]);

        // What the old key sealed is listed by name, verifies and comes back.
        let (found, dir) = after.find(&old.id).unwrap();
        assert_eq!((found.machine_name.as_str(), found.key.as_deref()), ("payroll-db", Some(first_key.id.as_str())));
        assert!(after.verify(&found, &dir, &Going::default()).unwrap().whole());
        let out = root.join("out.img");
        after.restore_disk(&found, &dir, "boot", &out, &Going::default()).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&boot).unwrap());
        // Protected now, it stays with its key, and is read again.
        assert_eq!(after.protect(&dir, true).unwrap().key.as_deref(), Some(first_key.id.as_str()));
        assert_eq!(after.find(&old.id).unwrap().0.machine_name, "payroll-db");

        // A new backup of the same disk is sealed with the new key, whole: no piece of before is reused.
        let mut of_it = of("vm-1");
        of_it.machine_name = "payroll-db".into();
        let new = after.take(of_it, &sources, &Going::default()).unwrap();
        assert_eq!((new.key.as_deref(), new.disks[0].new_chunks), (Some(second_key.id.as_str()), new.disks[0].chunks));
        assert_eq!(all_under(&store.join("chunks")).len(), pieces_before * 2);
        let (_, new_dir) = after.find(&new.id).unwrap();
        assert!(after.verify(&new, &new_dir, &Going::default()).unwrap().whole());

        // Copied to another encrypted store, the old backup stays with its own key: the same files.
        let twin = root.join("twin");
        std::fs::create_dir_all(&twin).unwrap();
        Repo::begin(&twin, Some(&second_key)).unwrap();
        let twin_repo = Repo::at(&twin).sealed_with(second_key.clone()).opening(vec![first_key.clone()]);
        let (there, copied) = after.copy_to(&found, &dir, &twin_repo, "store", &There::default(), &Going::default()).unwrap();
        assert_eq!((there.key.as_deref(), copied.sent_chunks), (Some(first_key.id.as_str()), pieces_before as u64));
        for (path, bytes) in all_under(&twin.join("chunks")) {
            assert_eq!(std::fs::read(store.join(path.strip_prefix(&twin).unwrap())).unwrap(), bytes);
        }
        let (kept, kept_at) = twin_repo.find(&old.id).unwrap();
        assert!(twin_repo.verify(&kept, &kept_at, &Going::default()).unwrap().whole());

        // Whoever has the new key alone is told of the old backup, and opens nothing of it.
        let blind = Repo::at(&store).sealed_with(second_key.clone());
        let (told, _) = blind.find(&old.id).unwrap();
        assert!(told.machine_name.is_empty() && told.sealed.is_some());
        assert!(format!("{:#}", blind.verify(&told, &dir, &Going::default()).unwrap_err()).contains(&first_key.id));
        assert_eq!(blind.find(&new.id).unwrap().0.machine_name, "payroll-db");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_disk_comes_back_as_it_went_in_and_a_second_backup_adds_only_what_changed() {
        let root = scratch("round");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let mark = Repo::begin(&store, None).unwrap();
        assert_eq!(Repo::begin(&store, None).unwrap(), mark, "a store is taken for the one it is");
        let repo = Repo::at(&store);
        // 21 MiB and 7 bytes short of it: the last piece is not a whole one.
        let boot = root.join("disk.img");
        disk(&boot, 21, 0);
        std::fs::OpenOptions::new().write(true).open(&boot).unwrap().set_len((21 << 20) - 7).unwrap();
        let sources = [Source::read_whole("boot", boot.clone())];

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

    /// The disk of a stopped machine, with what is noted beside it.
    fn stopped(boot: &Path) -> [Source; 1] {
        let bytes = std::fs::metadata(boot).unwrap().len();
        [Source { id: "boot".into(), path: boot.to_path_buf(), since: crate::changed::of_stopped(boot, bytes, "bs-test"), count_from_it: true }]
    }

    /// Write at a piece as a monitor would: noting it. Or, as nothing
    /// should, without.
    fn write_at_piece(boot: &Path, piece: u64, what: &[u8], noting: bool) {
        std::fs::OpenOptions::new().write(true).open(boot).unwrap().write_all_at(what, piece * CHUNK + 11).unwrap();
        if noting {
            let path = crate::changed::file_of(boot);
            let mut said: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let bits = said["maps"][0]["bits"].as_str().unwrap().to_string();
            let mut bytes: Vec<u8> = (0..bits.len() / 2).map(|i| u8::from_str_radix(&bits[i * 2..i * 2 + 2], 16).unwrap()).collect();
            bytes[(piece / 8) as usize] |= 1 << (piece % 8);
            said["maps"][0]["bits"] = serde_json::json!(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
            std::fs::write(&path, said.to_string()).unwrap();
        }
    }

    fn same_as(repo: &Repo, backup: &Backup, boot: &Path, out: &Path) -> bool {
        let _ = std::fs::remove_file(out);
        let (_, dir) = repo.find(&backup.id).unwrap();
        repo.restore_disk(backup, &dir, "boot", out, &Going::default()).unwrap();
        std::fs::read(out).unwrap() == std::fs::read(boot).unwrap()
    }

    #[test]
    fn only_what_was_noted_as_written_is_read_and_the_backup_is_the_disk_all_the_same() {
        let root = scratch("noted");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        Repo::begin(&store, None).unwrap();
        let repo = Repo::at(&store);
        let (boot, out) = (root.join("disk.img"), root.join("out.img"));
        disk(&boot, 21, 0);

        // The first reads whole: nothing is noted yet. It leaves the note
        // counting from itself.
        let first = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((first.disks[0].since.clone(), first.disks[0].run, first.compared), (None, 0, None));
        assert_eq!(crate::changed::of_stopped(&boot, 21 << 20, "bs-test").unwrap().base, first.id);

        // Nothing written: nothing read.
        let second = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((second.read_bytes, second.disks[0].since.clone(), second.disks[0].run), (0, Some(first.id.clone()), 1));
        assert_eq!(second.disks[0].chunks, first.disks[0].chunks);
        assert!(same_as(&repo, &second, &boot, &out));

        // One piece written, in what was a hole: one piece read.
        write_at_piece(&boot, 3, b"written", true);
        let third = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((third.read_bytes, third.disks[0].since.clone(), third.disks[0].run), (CHUNK, Some(second.id.clone()), 2));
        assert_eq!((third.disks[0].chunks, third.disks[0].new_chunks), (first.disks[0].chunks + 1, 1));
        assert!(same_as(&repo, &third, &boot, &out));
        let (_, dir) = repo.find(&third.id).unwrap();
        assert!(repo.verify(&third, &dir, &Going::default()).unwrap().whole());

        // A piece the store lost is read again, noted or not.
        let lost = repo.listed(&dir, &third.disks[0]).unwrap().1[0].clone().unwrap();
        std::fs::remove_file(repo.chunk_path(&lost)).unwrap();
        let fourth = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((fourth.read_bytes, fourth.disks[0].new_chunks), (CHUNK, 1));
        assert!(same_as(&repo, &fourth, &boot, &out));

        // What is noted counts from a backup that is gone, or is of
        // another machine: the disk is read whole.
        let (_, fourth_dir) = repo.find(&fourth.id).unwrap();
        repo.delete(&fourth_dir).unwrap();
        let fifth = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((fifth.disks[0].since.clone(), fifth.disks[0].run), (None, 0));
        assert!(fifth.read_bytes > CHUNK);
        let other = repo.take(of("vm-2"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!(other.disks[0].since, None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn after_a_run_by_the_notes_a_backup_reads_whole_and_holds_them_to_it() {
        let root = scratch("run");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        Repo::begin(&store, None).unwrap();
        let repo = Repo::at(&store);
        let (boot, out) = (root.join("disk.img"), root.join("out.img"));
        disk(&boot, 21, 0);
        repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        for run in 1..=RUN {
            write_at_piece(&boot, 2, &[run as u8], true);
            let taken = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
            assert_eq!((taken.disks[0].run, taken.read_bytes, taken.compared), (run, CHUNK, None));
        }
        // The seventh reads whole. Five of the six pieces were noted as
        // not written, and they are as they were.
        write_at_piece(&boot, 2, b"7", true);
        let seventh = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((seventh.disks[0].run, seventh.disks[0].since.clone(), seventh.compared, seventh.missed, seventh.notes_off), (0, None, Some(5), 0, false));
        assert!(same_as(&repo, &seventh, &boot, &out));
        // And the run starts again.
        let eighth = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((eighth.disks[0].run, eighth.read_bytes), (1, 0));
        // Asked for whole: the same.
        let asked = repo.take(Of { whole: true, ..of("vm-1") }, &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((asked.disks[0].run, asked.compared, asked.missed), (0, Some(6), 0));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_piece_written_without_being_noted_is_found_and_the_notes_are_gone_by_no_more() {
        let root = scratch("missed");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        Repo::begin(&store, None).unwrap();
        let repo = Repo::at(&store);
        let (boot, out) = (root.join("disk.img"), root.join("out.img"));
        disk(&boot, 21, 0);
        repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        // What must never happen: a write nothing noted. A backup by the
        // notes does not see it, and is not the disk.
        write_at_piece(&boot, 1, b"not noted", false);
        let blind = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!(blind.read_bytes, 0);
        assert!(!same_as(&repo, &blind, &boot, &out));
        // One that reads whole finds it, is the disk, and says so.
        write_at_piece(&boot, 1, b"nor this", false);
        let whole = repo.take(Of { whole: true, ..of("vm-1") }, &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((whole.compared, whole.missed, whole.notes_off), (Some(6), 1, true));
        assert!(same_as(&repo, &whole, &boot, &out));
        assert!(!crate::changed::file_of(&boot).exists(), "the notes are thrown away");
        // From then on every backup of the machine here reads whole.
        let after = repo.take(of("vm-1"), &stopped(&boot), &Going::default()).unwrap();
        assert_eq!((after.disks[0].since.clone(), after.notes_off), (None, true));
        assert!(after.read_bytes > CHUNK);
        assert!(!crate::changed::file_of(&boot).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_backup_copied_to_another_store_sends_only_what_is_missing_there_and_comes_back_whole() {
        let dir = scratch("copy");
        let (near, far) = (Repo::at(dir.join("near")), Repo::at(dir.join("far")));
        for repo in [&near, &far] {
            std::fs::create_dir_all(repo.root()).unwrap();
            Repo::begin(repo.root(), None).unwrap();
        }
        let boot = dir.join("boot.img");
        disk(&boot, 21, 1);
        let going = Going::default();
        let first = near.take(of("vm-1"), &[Source::read_whole("boot", &boot)], &going).unwrap();
        let (_, at) = near.find(&first.id).unwrap();
        let (there, copied) = near.copy_to(&first, &at, &far, "near", &There::default(), &going).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks), (3, 3), "five MiB of noise are two pieces, and the end is one");
        assert_eq!((there.id.as_str(), there.copied_from.as_deref(), there.protected), (first.id.as_str(), Some("near"), false));
        assert!(far.verify(&there, &far.find(&first.id).unwrap().1, &going).unwrap().whole());
        // It is there once.
        assert!(near.copy_to(&first, &at, &far, "near", &There::default(), &going).is_err());

        // A second backup with one piece changed: one piece is sent.
        std::fs::File::options().write(true).open(&boot).unwrap().write_all_at(b"changed", 100).unwrap();
        let second = near.take(of("vm-1"), &[Source::read_whole("boot", &boot)], &going).unwrap();
        let (_, at) = near.find(&second.id).unwrap();
        let (there, copied) = near.copy_to(&second, &at, &far, "near", &There::default(), &going).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks), (3, 1));
        // The store it came from can go: what is in the other is the disk.
        std::fs::remove_dir_all(near.root()).unwrap();
        let back = dir.join("back.img");
        far.restore_disk(&there, &far.find(&second.id).unwrap().1, "boot", &back, &going).unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), std::fs::read(&boot).unwrap());
        assert_eq!(far.list(Some("vm-1")).len(), 2);
    }

    #[test]
    fn a_locked_backup_is_not_deleted_before_its_day_and_a_lock_is_only_made_longer() {
        let dir = scratch("lock");
        let (near, far) = (Repo::at(dir.join("near")), Repo::at(dir.join("far")));
        for repo in [&near, &far] {
            std::fs::create_dir_all(repo.root()).unwrap();
            Repo::begin(repo.root(), None).unwrap();
        }
        let boot = dir.join("boot.img");
        disk(&boot, 9, 1);
        let going = Going::default();
        let backup = near.take(of("vm-1"), &[Source::read_whole("boot", &boot)], &going).unwrap();
        let (_, at) = near.find(&backup.id).unwrap();
        let now = Utc::now();
        // The copy is given a plan and a lock that the one here has not.
        let given = There { plan: Some("bp-1".into()), locked_until: Some(now + chrono::Duration::days(14)) };
        let (there, _) = near.copy_to(&backup, &at, &far, "near", &given, &going).unwrap();
        assert_eq!((there.plan.as_deref(), there.locked(now).is_some()), (Some("bp-1"), true));
        assert_eq!((backup.plan.as_deref(), near.find(&backup.id).unwrap().0.locked_until), (None, None));
        let (_, far_at) = far.find(&backup.id).unwrap();
        let why = format!("{:#}", far.delete(&far_at).unwrap_err());
        assert!(why.contains("is locked until"), "{why}");
        assert!(far.find(&backup.id).is_some(), "it is still in the list");
        // Longer, yes; shorter, no; and what it said stays.
        assert!(far.lock(&far_at, now + chrono::Duration::days(30)).is_ok());
        let why = format!("{:#}", far.lock(&far_at, now + chrono::Duration::days(20)).unwrap_err());
        assert!(why.contains("never shorter"), "{why}");
        assert!(far.find(&backup.id).unwrap().0.locked_until.unwrap() > now + chrono::Duration::days(29));
        // The one here has no lock and goes; one whose day has passed goes too.
        near.lock(&at, now - chrono::Duration::seconds(1)).unwrap();
        assert!(near.find(&backup.id).unwrap().0.locked(Utc::now()).is_none());
        near.delete(&at).unwrap();
        assert!(near.find(&backup.id).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_backup_with_a_piece_gone_or_changed_is_not_copied_and_asking_again_sends_the_rest() {
        let dir = scratch("copy-bad");
        let (near, far) = (Repo::at(dir.join("near")), Repo::at(dir.join("far")));
        for repo in [&near, &far] {
            std::fs::create_dir_all(repo.root()).unwrap();
            Repo::begin(repo.root(), None).unwrap();
        }
        let boot = dir.join("boot.img");
        disk(&boot, 21, 2);
        let going = Going::default();
        let backup = near.take(of("vm-1"), &[Source::read_whole("boot", &boot)], &going).unwrap();
        let (_, at) = near.find(&backup.id).unwrap();
        // The last piece by name is put away: those before it arrive, the backup does not.
        let (_, pieces) = near.listed(&at, &backup.disks[0]).unwrap();
        let last = pieces.iter().flatten().max().unwrap().clone();
        let (kept, away) = (near.chunk_path(&last), dir.join("away"));
        std::fs::rename(&kept, &away).unwrap();
        assert!(format!("{:#}", near.copy_to(&backup, &at, &far, "near", &There::default(), &going).unwrap_err()).contains("is not in the store"));
        assert!(far.find(&backup.id).is_none() && far.list(None).is_empty());
        assert_eq!(files_under(&far.root().join("backups")), 0, "nothing half made is left");
        // Changed instead of gone: the same.
        std::fs::write(&kept, b"not a piece").unwrap();
        assert!(format!("{:#}", near.copy_to(&backup, &at, &far, "near", &There::default(), &going).unwrap_err()).contains("does not hold what it did"));
        // Back as it was: only what had not arrived is sent.
        std::fs::rename(&away, &kept).unwrap();
        let (_, copied) = near.copy_to(&backup, &at, &far, "near", &There::default(), &going).unwrap();
        assert_eq!((copied.chunks, copied.sent_chunks), (3, 1));
    }

    #[test]
    fn work_that_is_called_off_stops_and_leaves_nothing() {
        let root = scratch("off");
        let repo = Repo::at(root.join("store"));
        std::fs::create_dir_all(repo.root()).unwrap();
        Repo::begin(repo.root(), None).unwrap();
        let boot = root.join("boot.img");
        disk(&boot, 12, 9);
        let sources = [Source::read_whole("boot", boot)];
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
        Repo::begin(repo.root(), None).unwrap();
        let boot = root.join("boot.img");
        let sources = [Source::read_whole("boot", boot.clone())];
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
        Repo::begin(&store, None).unwrap();
        let repo = Repo::at(&store);
        let boot = root.join("disk.img");
        disk(&boot, 12, 3);
        let backup = repo.take(of("vm-2"), &[Source::read_whole("boot", boot)], &Going::default()).unwrap();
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
        assert!(Repo::begin(&other, None).is_err());
        assert!(!other.join(MARKER).exists());

        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        Repo::begin(&store, None).unwrap();
        let repo = Repo::at(&store);
        let boot = root.join("disk.img");
        disk(&boot, 8, 1);
        let held = std::fs::File::open(&boot).unwrap();
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        let refused = repo.take(of("vm-3"), &[Source::read_whole("boot", boot.clone())], &Going::default()).unwrap_err();
        assert!(refused.to_string().contains("in use"), "{refused}");
        drop(held);
        // A disk that is not there leaves no backup half made.
        assert!(repo.take(of("vm-3"), &[Source::read_whole("boot", boot.clone()), Source::read_whole("disk-1", root.join("none.img"))], &Going::default()).is_err());
        assert!(repo.list(None).is_empty());
        assert!(repo.find("bk-../../x").is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
