//! Which pieces of a disk were written since its last backup.
//!
//! A backup cuts a disk into pieces of 4 MiB and keeps each once. Without
//! this it reads the whole disk every time to find the few that changed.
//! Here the monitor notes, for every write, the pieces it touches: a bit
//! a piece, in memory. A backup then asks for the map and reads only what
//! it marks.
//!
//! A map counts from the last good backup to one store of backups, and
//! carries the id of that backup: what a backup skips reading must
//! already be in that store. So a disk has a map for each store it is
//! backed up to, [`MOST`] at most.
//!
//! A map that might miss a write is worse than none: the backup made
//! with it would be wrong and nobody would know. Whenever it cannot be
//! trusted it is thrown away, and the next backup reads the disk whole:
//!
//! - The maps live in memory and are written beside the disk
//!   (`<disk>.changed`) only when the machine ends in good order. While
//!   the machine runs, that file says "in use" and holds nothing. A
//!   monitor that finds it so, because the one before was killed or its
//!   node lost power, starts with no maps.
//! - Once the maps are written at the end, the disk takes no more writes
//!   from this monitor ([`Changed::seal`]).
//! - A monitor that no longer holds the disks, because the machine moved
//!   to another, writes nothing: the file is the other monitor's.
//!
//! A backup takes the map with the machine stopped (`changed cut`): the
//! map so far is set aside and a new one begins. If the backup ends well
//! the one set aside is dropped (`changed keep`); if not it is added to
//! the new one (`changed back`), so nothing written is ever forgotten.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

/// The piece a store of backups keeps: `CHUNK` in the API's
/// `backup_repo.rs`. The two must be the same.
pub const PIECE: u64 = 4 * 1024 * 1024;
/// Maps a disk keeps: one for each store of backups it goes to.
pub const MOST: usize = 4;

/// One bit a piece.
struct Bits(Vec<AtomicU64>);

impl Bits {
    fn new(pieces: u64) -> Self {
        Self((0..pieces.div_ceil(64)).map(|_| AtomicU64::new(0)).collect())
    }
    fn set(&self, piece: u64) {
        self.0[(piece / 64) as usize].fetch_or(1 << (piece % 64), SeqCst);
    }
    /// What is set, leaving nothing set.
    fn take(&self) -> Vec<u64> {
        self.0.iter().map(|word| word.swap(0, SeqCst)).collect()
    }
    fn read(&self) -> Vec<u64> {
        self.0.iter().map(|word| word.load(SeqCst)).collect()
    }
    fn add(&self, words: &[u64]) {
        for (word, more) in self.0.iter().zip(words) {
            word.fetch_or(*more, SeqCst);
        }
    }
    fn clear(&self) {
        self.0.iter().for_each(|word| word.store(0, SeqCst));
    }
}

fn count(words: &[u64]) -> u64 {
    words.iter().map(|w| w.count_ones() as u64).sum()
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

/// What a map is of: writes since which backup, to which store.
#[derive(Default)]
struct Of {
    /// The store of backups, by its id. Empty: the place is free.
    store: String,
    /// The backup the map counts from. None until the first backup taken
    /// with this map in place ends well.
    base: Option<String>,
    /// The map as it was when a backup took it, until that backup says
    /// how it ended.
    aside: Option<Vec<u64>>,
    /// Used last, the highest: the one used longest ago makes room.
    used: u64,
}

/// The maps of one disk.
pub struct Changed {
    disk: String,
    bytes: u64,
    pieces: u64,
    /// One for each place, written to by every write whether the place
    /// is taken or not: a write never waits to learn which are.
    live: Vec<Bits>,
    of: Mutex<Vec<Of>>,
    /// The disk's file is this monitor's to write, and was looked at.
    begun: AtomicBool,
    /// The maps were written for good: no write passes any more.
    sealed: AtomicBool,
}

/// What a backup is given for one disk.
pub struct Cut {
    pub disk: String,
    pub bytes: u64,
    pub pieces: u64,
    /// The backup the map counts from, and the map: none when this disk
    /// had no map for that store, and must be read whole.
    pub since: Option<(String, Vec<u64>)>,
}

impl Changed {
    pub fn new(disk: &str, bytes: u64) -> Self {
        let pieces = bytes.div_ceil(PIECE);
        Self {
            disk: disk.to_string(),
            bytes,
            pieces,
            live: (0..MOST).map(|_| Bits::new(pieces)).collect(),
            of: Mutex::new((0..MOST).map(|_| Of::default()).collect()),
            begun: AtomicBool::new(false),
            sealed: AtomicBool::new(false),
        }
    }

    fn file(&self) -> PathBuf {
        PathBuf::from(format!("{}.changed", self.disk))
    }

    /// Note a write of `len` bytes at `offset`, before it is made. False
    /// when the disk takes no more writes: the write must not be made.
    ///
    /// The bits are set first and the seal looked at after, and whoever
    /// seals does it the other way round: so a write either finds the
    /// seal and is not made, or its bits are there when the maps are read.
    pub fn mark(&self, offset: u64, len: u64) -> bool {
        if len > 0 && offset < self.bytes {
            let last = (offset.saturating_add(len) - 1).min(self.bytes - 1) / PIECE;
            for piece in offset / PIECE..=last {
                for bits in &self.live {
                    bits.set(piece);
                }
            }
        }
        !self.sealed.load(SeqCst)
    }

    /// Take up the maps the monitor before this one left, if it left them
    /// in good order, and say on the disk that they are in use.
    pub fn begin(&self) -> Result<()> {
        let path = self.file();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.begun.store(true, SeqCst);
                return Ok(());
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let left = self.read_file(&text);
        if let Some(maps) = &left {
            let mut of = self.of.lock().unwrap();
            for (at, (store, base, words)) in maps.iter().take(MOST).enumerate() {
                // What was written before this point is in `live` already
                // (nothing, in practice): the map left is added to it.
                self.live[at].add(words);
                of[at] = Of { store: store.clone(), base: Some(base.clone()), aside: None, used: at as u64 + 1 };
            }
        } else {
            tracing::warn!("{}: the note of what changed on the disk was not left in good order; the next backup reads it whole", self.disk);
        }
        // From here until the end the file holds nothing to go by.
        write_whole(&path, &json!({ "version": 1, "inUse": true }))?;
        self.begun.store(true, SeqCst);
        Ok(())
    }

    /// The maps a file holds, when it holds them in good order for this
    /// disk: store, backup, bits.
    fn read_file(&self, text: &str) -> Option<Vec<(String, String, Vec<u64>)>> {
        let said: Value = serde_json::from_str(text).ok()?;
        if said["version"] != 1 || said["inUse"] != false || said["bytes"] != self.bytes || said["piece"] != PIECE {
            return None;
        }
        // A file put in the disk's place (a snapshot put back, a backup
        // restored over it) is another file, and what was noted of the
        // one before says nothing of it.
        if said["ino"] != json!(self.ino()) {
            return None;
        }
        let words = self.live[0].0.len();
        said["maps"]
            .as_array()?
            .iter()
            .map(|map| {
                let store = map["store"].as_str().filter(|s| !s.is_empty())?;
                Some((store.to_string(), map["base"].as_str()?.to_string(), from_hex(map["bits"].as_str()?, words)?))
            })
            .collect()
    }

    fn place_of(of: &[Of], store: &str) -> Option<usize> {
        of.iter().position(|o| o.store == store)
    }

    fn next_use(of: &[Of]) -> u64 {
        of.iter().map(|o| o.used).max().unwrap_or(0) + 1
    }

    /// With the machine stopped: hand the map for `store` to a backup and
    /// begin a new one. A disk with no map for that store gets one from
    /// now, and the backup reads it whole.
    pub fn cut(&self, store: &str) -> Result<Cut> {
        let mut of = self.of.lock().unwrap();
        let used = Self::next_use(&of);
        let since = match Self::place_of(&of, store) {
            Some(at) => {
                let mut words = self.live[at].take();
                // A backup before this one never said how it ended: what
                // it set aside is still to be backed up.
                if let Some(older) = of[at].aside.take() {
                    words.iter_mut().zip(&older).for_each(|(w, o)| *w |= o);
                }
                of[at].aside = Some(words.clone());
                of[at].used = used;
                of[at].base.clone().map(|base| (base, words))
            }
            None => {
                let at = of.iter().position(|o| o.store.is_empty())
                    .unwrap_or_else(|| (0..of.len()).min_by_key(|at| of[*at].used).expect("a disk has places"));
                self.live[at].clear();
                of[at] = Of { store: store.to_string(), base: None, aside: None, used };
                None
            }
        };
        drop(of);
        if self.begun.load(SeqCst) && !self.file().exists() {
            // From the first map on, the disk says they are in use.
            write_whole(&self.file(), &json!({ "version": 1, "inUse": true }))?;
        }
        Ok(Cut { disk: self.disk.clone(), bytes: self.bytes, pieces: self.pieces, since })
    }

    /// The backup that took the map for `store` ended well, and is
    /// `backup`: the map now counts from it.
    pub fn keep(&self, store: &str, backup: &str) -> Result<()> {
        let mut of = self.of.lock().unwrap();
        let Some(at) = Self::place_of(&of, store) else { bail!("{} has no map for the store {store}", self.disk) };
        of[at].aside = None;
        of[at].base = Some(backup.to_string());
        Ok(())
    }

    /// The backup that took the map for `store` did not end well: what it
    /// was given is still to be backed up.
    pub fn back(&self, store: &str) {
        let mut of = self.of.lock().unwrap();
        let Some(at) = Self::place_of(&of, store) else { return };
        if let Some(aside) = of[at].aside.take() {
            self.live[at].add(&aside);
        }
        if of[at].base.is_none() {
            // It never had a backup to count from.
            of[at] = Of::default();
        }
    }

    /// Forget the map for `store`.
    pub fn forget(&self, store: &str) {
        let mut of = self.of.lock().unwrap();
        if let Some(at) = Self::place_of(&of, store) {
            of[at] = Of::default();
        }
    }

    pub fn status(&self) -> Value {
        let of = self.of.lock().unwrap();
        let maps: Vec<Value> = of
            .iter()
            .enumerate()
            .filter(|(_, o)| !o.store.is_empty())
            .map(|(at, o)| {
                json!({
                    "store": o.store, "base": o.base, "changed": count(&self.live[at].read()),
                    "aside": o.aside.as_ref().map(|a| count(a)),
                })
            })
            .collect();
        json!({ "disk": self.disk, "bytes": self.bytes, "pieces": self.pieces, "maps": maps })
    }

    /// No write passes from here on.
    pub fn seal(&self) {
        self.sealed.store(true, SeqCst);
    }

    /// At the machine's end, sealed: leave the maps beside the disk for
    /// the monitor that runs it next. `ours` says whether the disk is
    /// still this monitor's; if not, nothing is touched.
    pub fn leave(&self, ours: bool) -> Result<()> {
        assert!(self.sealed.load(SeqCst), "the maps are left once no write can follow");
        if !ours || !self.begun.load(SeqCst) {
            return Ok(());
        }
        let mut of = self.of.lock().unwrap();
        let mut maps = Vec::new();
        for (at, o) in of.iter_mut().enumerate() {
            // A map with no backup to count from says nothing.
            let (false, Some(base)) = (o.store.is_empty(), o.base.clone()) else { continue };
            let mut words = self.live[at].read();
            // A backup still to say how it ended is taken as not ended.
            if let Some(aside) = &o.aside {
                words.iter_mut().zip(aside).for_each(|(w, a)| *w |= a);
            }
            maps.push(json!({ "store": o.store, "base": base, "bits": hex(&words) }));
        }
        let path = self.file();
        if maps.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| format!("removing {}", path.display())),
                _ => Ok(()),
            };
        }
        write_whole(&path, &json!({ "version": 1, "inUse": false, "bytes": self.bytes, "piece": PIECE, "ino": self.ino(), "maps": maps }))
    }

    /// The maps as they go with a machine that moves to another monitor
    /// while it runs, taken with the machine stopped: what was written
    /// since each backup, a backup still to say how it ended taken as not
    /// ended. Nothing here changes: if the move fails, this monitor goes
    /// on with what it has.
    pub fn carried(&self) -> Value {
        let of = self.of.lock().unwrap();
        let mut maps = Vec::new();
        for (at, o) in of.iter().enumerate() {
            let (false, Some(base)) = (o.store.is_empty(), o.base.clone()) else { continue };
            let mut words = self.live[at].read();
            if let Some(aside) = &o.aside {
                words.iter_mut().zip(aside).for_each(|(w, a)| *w |= a);
            }
            maps.push(json!({ "store": o.store, "base": base, "bits": hex(&words) }));
        }
        json!({ "disk": self.disk, "bytes": self.bytes, "piece": PIECE, "maps": maps })
    }

    /// The disk is this monitor's from now, and the machine arrived from
    /// another that sent `said` with it (`carried`, of every disk): its
    /// maps are taken up in place of anything a file says. The file says
    /// "in use" from here, as after `begin`.
    pub fn arrive(&self, said: &Value) -> Result<()> {
        let mine = said.as_array().and_then(|all| all.iter().find(|d| d["disk"] == self.disk.as_str() && d["bytes"] == self.bytes && d["piece"] == PIECE));
        let words = self.live[0].0.len();
        let maps: Option<Vec<(String, String, Vec<u64>)>> = mine.and_then(|d| d["maps"].as_array()).and_then(|maps| {
            maps.iter()
                .map(|map| {
                    let store = map["store"].as_str().filter(|s| !s.is_empty())?;
                    Some((store.to_string(), map["base"].as_str()?.to_string(), from_hex(map["bits"].as_str()?, words)?))
                })
                .collect()
        });
        let mut taken = 0;
        if let Some(maps) = &maps {
            let mut of = self.of.lock().unwrap();
            for (at, (store, base, words)) in maps.iter().take(MOST).enumerate() {
                self.live[at].add(words);
                of[at] = Of { store: store.clone(), base: Some(base.clone()), aside: None, used: at as u64 + 1 };
                taken += 1;
            }
        }
        // Whatever a file says was the sender's, and is no longer so.
        let path = self.file();
        if taken > 0 || path.exists() {
            write_whole(&path, &json!({ "version": 1, "inUse": true }))?;
        }
        self.begun.store(true, SeqCst);
        Ok(())
    }

    /// Which file the disk is, as its file system numbers it.
    fn ino(&self) -> Option<u64> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&self.disk).ok().map(|m| m.ino())
    }
}

/// The file whole or not at all, and on the disk itself before it counts.
fn write_whole(path: &Path, what: &Value) -> Result<()> {
    use std::io::Write;
    let partial = PathBuf::from(format!("{}.partial", path.display()));
    let done = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&partial)?;
        file.write_all(what.to_string().as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&partial, path)?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    })();
    done.with_context(|| format!("writing {}", path.display()))
}

// -- Every disk of this machine ---------------------------------------------

static ALL: Mutex<Vec<Arc<Changed>>> = Mutex::new(Vec::new());

/// The maps of a disk this machine may write, which is a file.
pub fn of_disk(path: &str, bytes: u64) -> Arc<Changed> {
    let changed = Arc::new(Changed::new(path, bytes));
    ALL.lock().unwrap().push(Arc::clone(&changed));
    changed
}

fn all() -> Vec<Arc<Changed>> {
    ALL.lock().unwrap().clone()
}

/// The disks are this monitor's from now.
pub fn begin() -> Result<()> {
    all().iter().try_for_each(|changed| changed.begin())
}

/// What goes with the machine to the monitor it moves to: the maps of
/// every disk. Asked with the machine stopped.
pub fn carried() -> Value {
    Value::Array(all().iter().map(|changed| changed.carried()).collect())
}

/// The disks are this monitor's from now, and the machine came from
/// another monitor that sent `said` with it. A sender that sent nothing
/// (one of before) leaves every disk with no map.
pub fn arrive(said: &Value) -> Result<()> {
    all().iter().try_for_each(|changed| changed.arrive(said))
}

/// The machine is over. `ours`: its disks are still this monitor's.
pub fn end(ours: bool) {
    let all = all();
    all.iter().for_each(|changed| changed.seal());
    for changed in all {
        if let Err(e) = changed.leave(ours) {
            // Left "in use": the next backup reads the disk whole.
            tracing::warn!("{}: the note of what changed could not be left: {e:#}", changed.disk);
        }
    }
}

/// `changed <what> ...`, as the control socket takes it. `stopped` says
/// whether the machine is stopped with nothing on its way to a disk.
pub fn obey(rest: &str, stopped: bool) -> Result<String> {
    let mut words = rest.split_whitespace();
    let (what, store, more) = (words.next().unwrap_or(""), words.next(), words.next());
    fn named(store: Option<&str>) -> Result<&str> {
        store.filter(|s| !s.is_empty()).context("which store of backups? give its id")
    }
    let all = all();
    match what {
        "status" => Ok(Value::Array(all.iter().map(|c| c.status()).collect()).to_string()),
        "cut" => {
            let store = named(store)?;
            anyhow::ensure!(stopped, "the machine is running: `pause` it first, so that nothing is written between its disks being copied and their maps being taken");
            let cuts = all.iter().map(|c| c.cut(store)).collect::<Result<Vec<_>>>()?;
            let said: Vec<Value> = cuts
                .iter()
                .map(|cut| {
                    json!({
                        "disk": cut.disk, "bytes": cut.bytes, "pieces": cut.pieces, "piece": PIECE,
                        "base": cut.since.as_ref().map(|(base, _)| base),
                        "changed": cut.since.as_ref().map(|(_, words)| count(words)),
                        "bits": cut.since.as_ref().map(|(_, words)| hex(words)),
                    })
                })
                .collect();
            Ok(Value::Array(said).to_string())
        }
        "keep" => {
            let (store, backup) = (named(store)?, more.context("which backup do the maps count from now? give its id")?);
            all.iter().try_for_each(|c| c.keep(store, backup))?;
            Ok("kept".into())
        }
        "back" => {
            let store = named(store)?;
            all.iter().for_each(|c| c.back(store));
            Ok("put back".into())
        }
        "forget" => {
            let store = named(store)?;
            all.iter().for_each(|c| c.forget(store));
            Ok("forgotten".into())
        }
        other => bail!("unknown order \"changed {other}\" (status, cut <store>, keep <store> <backup>, back <store>, forget <store>)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn set(words: &[u64]) -> Vec<u64> {
        (0..words.len() as u64 * 64).filter(|p| words[(p / 64) as usize] >> (p % 64) & 1 == 1).collect()
    }

    fn beside(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("caiman-changed-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("disk.img").to_str().unwrap().to_string()
    }

    /// A disk with a map for the store "s" that counts from a backup.
    fn with_a_map(disk: &str, bytes: u64) -> Changed {
        let changed = Changed::new(disk, bytes);
        changed.begin().unwrap();
        assert!(changed.cut("s").unwrap().since.is_none(), "the first backup reads the disk whole");
        changed.keep("s", "bk-1").unwrap();
        changed
    }

    #[test]
    fn a_write_marks_every_piece_it_touches_and_no_other() {
        let changed = with_a_map(&beside("pieces"), 100 * MIB);
        assert_eq!(changed.pieces, 25);
        changed.mark(0, 1);
        changed.mark(8 * MIB - 1, 2); // the last byte of piece 1 and the first of piece 2
        changed.mark(40 * MIB, 4 * MIB); // piece 10, whole, and not 11
        changed.mark(99 * MIB, 512); // the last piece
        changed.mark(50 * MIB, 0); // nothing
        let (base, words) = changed.cut("s").unwrap().since.unwrap();
        assert_eq!(base, "bk-1");
        assert_eq!(set(&words), vec![0, 1, 2, 10, 24]);
    }

    #[test]
    fn a_disk_that_is_not_whole_pieces_has_a_last_short_one() {
        let changed = with_a_map(&beside("short"), 10 * MIB + 512);
        assert_eq!(changed.pieces, 3);
        changed.mark(10 * MIB, 512);
        // A write past the end marks nothing past it.
        changed.mark(10 * MIB + 256, 4096);
        changed.mark(64 * MIB, 512);
        assert_eq!(set(&changed.cut("s").unwrap().since.unwrap().1), vec![2]);
    }

    #[test]
    fn a_backup_that_ends_well_starts_the_count_again() {
        let changed = with_a_map(&beside("keep"), 64 * MIB);
        changed.mark(5 * MIB, 512);
        assert_eq!(set(&changed.cut("s").unwrap().since.unwrap().1), vec![1]);
        // Written while the backup reads: for the next one.
        changed.mark(21 * MIB, 512);
        changed.keep("s", "bk-2").unwrap();
        let (base, words) = changed.cut("s").unwrap().since.unwrap();
        assert_eq!((base.as_str(), set(&words)), ("bk-2", vec![5]));
    }

    #[test]
    fn a_backup_that_fails_loses_nothing_of_what_it_was_given() {
        let changed = with_a_map(&beside("back"), 64 * MIB);
        changed.mark(5 * MIB, 512);
        changed.cut("s").unwrap();
        changed.mark(21 * MIB, 512);
        changed.back("s");
        let (base, words) = changed.cut("s").unwrap().since.unwrap();
        assert_eq!((base.as_str(), set(&words)), ("bk-1", vec![1, 5]));
        // And one that never says how it ended is taken as failed.
        changed.mark(33 * MIB, 512);
        assert_eq!(set(&changed.cut("s").unwrap().since.unwrap().1), vec![1, 5, 8]);
    }

    #[test]
    fn a_first_backup_that_fails_leaves_no_map() {
        let changed = Changed::new(&beside("first"), 64 * MIB);
        changed.begin().unwrap();
        assert!(changed.cut("s").unwrap().since.is_none());
        changed.back("s");
        assert_eq!(changed.status()["maps"].as_array().unwrap().len(), 0);
        assert!(changed.cut("s").unwrap().since.is_none(), "and the next one reads whole again");
    }

    #[test]
    fn each_store_has_its_own_count() {
        let changed = with_a_map(&beside("stores"), 64 * MIB);
        changed.mark(MIB, 512);
        assert!(changed.cut("t").unwrap().since.is_none());
        changed.keep("t", "bk-t1").unwrap();
        changed.mark(9 * MIB, 512);
        assert_eq!(set(&changed.cut("t").unwrap().since.unwrap().1), vec![2]);
        assert_eq!(set(&changed.cut("s").unwrap().since.unwrap().1), vec![0, 2]);
    }

    #[test]
    fn a_fifth_store_takes_the_place_of_the_one_used_longest_ago() {
        let changed = with_a_map(&beside("fifth"), 64 * MIB);
        for store in ["t", "u", "v"] {
            changed.cut(store).unwrap();
            changed.keep(store, "bk").unwrap();
        }
        changed.cut("s").unwrap();
        changed.keep("s", "bk-2").unwrap();
        changed.mark(MIB, 512);
        assert!(changed.cut("w").unwrap().since.is_none());
        changed.keep("w", "bk-w").unwrap();
        assert!(changed.cut("t").unwrap().since.is_none(), "t was used longest ago, and reads whole again");
        assert_eq!(set(&changed.cut("s").unwrap().since.unwrap().1), vec![0], "s kept its count");
        assert!(set(&changed.cut("w").unwrap().since.unwrap().1).is_empty(), "w counts from when it began");
    }

    #[test]
    fn the_maps_are_left_at_a_good_end_and_taken_up_by_the_next_monitor() {
        let disk = beside("left");
        let changed = with_a_map(&disk, 64 * MIB);
        changed.mark(5 * MIB, 512);
        let file = changed.file();
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"inUse\":true"));
        changed.seal();
        changed.leave(true).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"inUse\":false"));

        let next = Changed::new(&disk, 64 * MIB);
        next.begin().unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"inUse\":true"), "while it runs the file holds nothing");
        next.mark(21 * MIB, 512);
        let (base, words) = next.cut("s").unwrap().since.unwrap();
        assert_eq!((base.as_str(), set(&words)), ("bk-1", vec![1, 5]));
    }

    #[test]
    fn a_monitor_that_was_killed_leaves_no_map_to_go_by() {
        let disk = beside("killed");
        let changed = with_a_map(&disk, 64 * MIB);
        changed.mark(5 * MIB, 512);
        drop(changed); // killed: nothing is left in good order

        let next = Changed::new(&disk, 64 * MIB);
        next.begin().unwrap();
        assert!(next.cut("s").unwrap().since.is_none(), "the next backup reads the disk whole");
        // And a good end with no map leaves no file.
        next.back("s");
        next.seal();
        next.leave(true).unwrap();
        assert!(!next.file().exists());
    }

    #[test]
    fn a_backup_under_way_at_the_end_is_taken_as_not_ended() {
        let disk = beside("underway");
        let changed = with_a_map(&disk, 64 * MIB);
        changed.mark(5 * MIB, 512);
        changed.cut("s").unwrap();
        changed.mark(21 * MIB, 512);
        changed.seal();
        changed.leave(true).unwrap();
        let next = Changed::new(&disk, 64 * MIB);
        next.begin().unwrap();
        assert_eq!(set(&next.cut("s").unwrap().since.unwrap().1), vec![1, 5]);
    }

    #[test]
    fn a_disk_that_moved_to_another_monitor_is_not_written_about() {
        let disk = beside("moved");
        let changed = with_a_map(&disk, 64 * MIB);
        changed.seal();
        changed.leave(false).unwrap();
        assert!(std::fs::read_to_string(changed.file()).unwrap().contains("\"inUse\":true"), "the file is the other monitor's");
    }

    #[test]
    fn the_maps_go_with_a_machine_that_moves_and_the_one_it_left_writes_nothing() {
        let disk = beside("travel");
        let here = with_a_map(&disk, 64 * MIB);
        assert!(here.mark(5 * MIB, 512));
        // A backup under way when it moves: taken as not ended.
        assert_eq!(set(&here.cut("s").unwrap().since.unwrap().1), vec![1]);
        assert!(here.mark(40 * MIB, 512));
        let sent = Value::Array(vec![here.carried()]);
        // What it left goes on as it was if the move fails...
        here.back("s");
        assert_eq!(set(&here.cut("s").unwrap().since.unwrap().1), vec![1, 10]);
        here.back("s");
        // ...and if it does not, ends without writing about a disk that is not its own.
        here.seal();
        here.leave(false).unwrap();

        let there = Changed::new(&disk, 64 * MIB);
        there.arrive(&sent).unwrap();
        assert!(std::fs::read_to_string(there.file()).unwrap().contains("\"inUse\":true"));
        assert!(there.mark(50 * MIB, 512));
        let cut = there.cut("s").unwrap().since.unwrap();
        assert_eq!((cut.0.as_str(), set(&cut.1)), ("bk-1", vec![1, 10, 12]));
        // A store it had no map for has none there either.
        assert!(there.cut("other").unwrap().since.is_none());
    }

    #[test]
    fn a_machine_that_arrives_with_nothing_or_with_another_disks_maps_has_none() {
        let disk = beside("bare");
        let sender = with_a_map(&disk, 64 * MIB);
        sender.seal();
        sender.leave(true).unwrap();
        assert!(std::fs::read_to_string(sender.file()).unwrap().contains("\"inUse\":false"));
        // From a monitor of before: nothing sent. The file is not gone by, and says so.
        let there = Changed::new(&disk, 64 * MIB);
        there.arrive(&Value::Null).unwrap();
        assert!(there.cut("s").unwrap().since.is_none());
        assert!(std::fs::read_to_string(there.file()).unwrap().contains("\"inUse\":true"));
        // Maps of a disk of another size, or of another disk.
        let sent = Value::Array(vec![with_a_map(&beside("else"), 64 * MIB).carried(), with_a_map(&disk, 128 * MIB).carried()]);
        let there = Changed::new(&disk, 64 * MIB);
        there.arrive(&sent).unwrap();
        assert!(there.cut("s").unwrap().since.is_none());
    }

    #[test]
    fn a_file_for_a_disk_of_another_size_or_a_damaged_one_is_not_gone_by() {
        let disk = beside("size");
        let changed = with_a_map(&disk, 64 * MIB);
        changed.seal();
        changed.leave(true).unwrap();
        let grown = Changed::new(&disk, 128 * MIB);
        grown.begin().unwrap();
        assert!(grown.cut("s").unwrap().since.is_none());

        let disk = beside("damaged");
        let changed = with_a_map(&disk, 64 * MIB);
        changed.seal();
        changed.leave(true).unwrap();
        let text = std::fs::read_to_string(changed.file()).unwrap();
        std::fs::write(changed.file(), &text[..text.len() - 9]).unwrap();
        let next = Changed::new(&disk, 64 * MIB);
        next.begin().unwrap();
        assert!(next.cut("s").unwrap().since.is_none());
    }

    #[test]
    fn a_file_put_in_the_disks_place_is_not_the_disk_that_was_noted() {
        let disk = beside("replaced");
        std::fs::write(&disk, b"as it was").unwrap();
        let changed = with_a_map(&disk, 64 * MIB);
        changed.seal();
        changed.leave(true).unwrap();
        // The same file is gone by.
        let same = Changed::new(&disk, 64 * MIB);
        same.begin().unwrap();
        assert!(same.cut("s").unwrap().since.is_some());
        same.back("s");
        same.seal();
        same.leave(true).unwrap();
        // Another file with its name is not.
        let other = format!("{disk}.other");
        std::fs::write(&other, b"put back").unwrap();
        std::fs::rename(&other, &disk).unwrap();
        let next = Changed::new(&disk, 64 * MIB);
        next.begin().unwrap();
        assert!(next.cut("s").unwrap().since.is_none());
    }

    #[test]
    fn once_sealed_no_write_passes_and_one_that_was_noted_first_is_in_the_map() {
        let changed = with_a_map(&beside("sealed"), 64 * MIB);
        assert!(changed.mark(5 * MIB, 512));
        changed.seal();
        assert!(!changed.mark(21 * MIB, 512), "the write must not be made");
        // Many writers against one seal: every write that was let pass
        // is in the map read after the seal.
        let changed = Arc::new(with_a_map(&beside("race"), 4096 * MIB));
        let writers: Vec<_> = (0..4u64)
            .map(|w| {
                let changed = Arc::clone(&changed);
                std::thread::spawn(move || {
                    let mut passed = Vec::new();
                    for n in 0..256u64 {
                        let piece = w * 256 + n;
                        if changed.mark(piece * PIECE, 512) {
                            passed.push(piece);
                        }
                    }
                    passed
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_micros(200));
        changed.seal();
        let at_the_seal = set(&changed.live[0].read());
        for writer in writers {
            for piece in writer.join().unwrap() {
                assert!(at_the_seal.contains(&piece), "piece {piece} was written and is not in the map");
            }
        }
    }

    #[test]
    fn bits_go_to_text_and_back() {
        let words = vec![0x0123_4567_89ab_cdef, 0, u64::MAX];
        assert_eq!(from_hex(&hex(&words), 3), Some(words));
        assert_eq!(from_hex("zz", 1), None);
        assert_eq!(from_hex(&hex(&[1, 2]), 3), None);
    }
}
