//! Where a node keeps its part of the cluster on disk.
//!
//! ```text
//! <dir>/vote.json        the vote this node last gave
//! <dir>/committed.json   the last entry it knows to be committed
//! <dir>/purged.json      the last entry removed from the log
//! <dir>/log/<index>.json one file per log entry
//! <dir>/snapshot.json    the state as of some entry, with what the log needs to know about it
//! ```
//!
//! Every write is made durable before it is reported done: written to a
//! temporary file, synced, renamed into place, and the directory synced. The
//! consensus protocol is only correct on top of that. Cluster state changes
//! a few times a minute at most, so a file per entry costs nothing that
//! matters and keeps the format readable with `cat`.
//!
//! The state machine lives in memory. It starts from the snapshot file, and
//! the library replays the committed entries that came after it.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::io::Cursor;
use std::ops::RangeBounds;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::Stream;
use openraft::alias::{EntryOf, LogIdOf, SnapshotMetaOf, SnapshotOf, StoredMembershipOf, VoteOf};
use openraft::entry::RaftEntry;
use openraft::storage::{
    EntryResponder, IOFlushed, LogState, RaftLogReader, RaftLogStorage, RaftSnapshotBuilder, RaftStateMachine,
};
use openraft::{EntryPayload, OptionalSend};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::types::{apply, Data, Reply, TypeConfig};

fn invalid(e: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

/// Write `bytes` to `path` so that after a crash the file holds either the
/// old content or the new, never a mixture, and the new once this returns.
fn write_durably(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    write_durably(path, &serde_json::to_vec(value).map_err(invalid)?)
}

fn load<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| invalid(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// ---- log --------------------------------------------------------------------

struct LogInner {
    dir: PathBuf,
    /// Entries by index, serialized, as they are on disk.
    entries: BTreeMap<u64, String>,
    vote: Option<VoteOf<TypeConfig>>,
    committed: Option<LogIdOf<TypeConfig>>,
    purged: Option<LogIdOf<TypeConfig>>,
}

impl LogInner {
    fn entry_path(&self, index: u64) -> PathBuf {
        self.dir.join("log").join(format!("{index:020}.json"))
    }
}

/// The node's log, vote and commit marker.
#[derive(Clone)]
pub struct LogStore {
    inner: Arc<RwLock<LogInner>>,
}

impl LogStore {
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir.join("log"))?;
        let mut entries = BTreeMap::new();
        for file in std::fs::read_dir(dir.join("log"))? {
            let path = file?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                let _ = std::fs::remove_file(&path); // a write that never finished
                continue;
            }
            let index: u64 = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| invalid(format!("unexpected file in the log: {}", path.display())))?;
            entries.insert(index, std::fs::read_to_string(&path)?);
        }
        Ok(LogStore {
            inner: Arc::new(RwLock::new(LogInner {
                vote: load(&dir.join("vote.json"))?,
                committed: load(&dir.join("committed.json"))?,
                purged: load(&dir.join("purged.json"))?,
                dir: dir.to_path_buf(),
                entries,
            })),
        })
    }
}

impl RaftLogReader<TypeConfig> for LogStore {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<TypeConfig>>, io::Error> {
        let inner = self.inner.read().await;
        inner.entries.range(range).map(|(_, text)| serde_json::from_str(text).map_err(invalid)).collect()
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<TypeConfig>>, io::Error> {
        Ok(self.inner.read().await.vote)
    }
}

impl RaftLogStorage<TypeConfig> for LogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let inner = self.inner.read().await;
        let last = match inner.entries.values().next_back() {
            Some(text) => Some(serde_json::from_str::<EntryOf<TypeConfig>>(text).map_err(invalid)?.log_id()),
            None => inner.purged,
        };
        Ok(LogState { last_purged_log_id: inner.purged, last_log_id: last })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
        let mut inner = self.inner.write().await;
        save(&inner.dir.join("vote.json"), vote)?;
        inner.vote = Some(*vote);
        Ok(())
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        let mut inner = self.inner.write().await;
        save(&inner.dir.join("committed.json"), &committed)?;
        inner.committed = committed;
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<TypeConfig>>, io::Error> {
        Ok(self.inner.read().await.committed)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend {
        let mut inner = self.inner.write().await;
        for entry in entries {
            let text = serde_json::to_string(&entry).map_err(invalid)?;
            write_durably(&inner.entry_path(entry.index()), text.as_bytes())?;
            inner.entries.insert(entry.index(), text);
        }
        callback.io_completed(Ok(()));
        Ok(())
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        let from = last_log_id.map_or(0, |id| id.index() + 1);
        let mut inner = self.inner.write().await;
        let gone: Vec<u64> = inner.entries.range(from..).map(|(i, _)| *i).collect();
        // Highest first: a crash part way leaves a log without a hole.
        for index in gone.into_iter().rev() {
            std::fs::remove_file(inner.entry_path(index))?;
            inner.entries.remove(&index);
        }
        sync_dir(&inner.dir.join("log"))
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        let mut inner = self.inner.write().await;
        // The marker first: entries below it that survive a crash are ignored
        // garbage, entries missing above it would be a hole.
        save(&inner.dir.join("purged.json"), &Some(log_id))?;
        let gone: Vec<u64> = inner.entries.range(..=log_id.index()).map(|(i, _)| *i).collect();
        for index in gone {
            std::fs::remove_file(inner.entry_path(index))?;
            inner.entries.remove(&index);
        }
        inner.purged = Some(log_id);
        sync_dir(&inner.dir.join("log"))
    }
}

// ---- state machine --------------------------------------------------------------

/// The shared state with what the log needs to know about it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub last_applied: Option<LogIdOf<TypeConfig>>,
    pub membership: StoredMembershipOf<TypeConfig>,
    pub data: Data,
}

/// A snapshot as kept on disk: the serialized [`State`] and its description.
#[derive(Clone, Serialize, Deserialize)]
struct SnapshotFile {
    meta: SnapshotMetaOf<TypeConfig>,
    state: Vec<u8>,
}

struct MachineInner {
    path: PathBuf,
    state: State,
    snapshot: Option<SnapshotFile>,
}

#[derive(Clone)]
pub struct StateMachine {
    inner: Arc<RwLock<MachineInner>>,
}

impl StateMachine {
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("snapshot.json");
        let snapshot: Option<SnapshotFile> = load(&path)?;
        let state = match &snapshot {
            Some(file) => serde_json::from_slice(&file.state).map_err(invalid)?,
            None => State::default(),
        };
        Ok(StateMachine { inner: Arc::new(RwLock::new(MachineInner { path, state, snapshot })) })
    }

    /// Read from the state as this node has it.
    pub async fn read<T>(&self, f: impl FnOnce(&Data) -> T) -> T {
        f(&self.inner.read().await.state.data)
    }
}

impl RaftSnapshotBuilder<TypeConfig> for StateMachine {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, Cursor<Vec<u8>>>, io::Error> {
        let mut inner = self.inner.write().await;
        let state = serde_json::to_vec(&inner.state).map_err(invalid)?;
        let meta = SnapshotMetaOf::<TypeConfig> {
            last_log_id: inner.state.last_applied,
            last_membership: inner.state.membership.clone(),
        };
        let file = SnapshotFile { meta: meta.clone(), state: state.clone() };
        save(&inner.path, &file)?;
        inner.snapshot = Some(file);
        Ok(SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> { meta, snapshot: Cursor::new(state) })
    }
}

impl RaftStateMachine<TypeConfig> for StateMachine {
    type SnapshotData = Cursor<Vec<u8>>;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<(Option<LogIdOf<TypeConfig>>, StoredMembershipOf<TypeConfig>), io::Error> {
        let inner = self.inner.read().await;
        Ok((inner.state.last_applied, inner.state.membership.clone()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        use futures::TryStreamExt;
        let mut inner = self.inner.write().await;
        while let Some((entry, responder)) = entries.try_next().await? {
            inner.state.last_applied = Some(entry.log_id);
            let reply = match entry.payload {
                EntryPayload::Blank => Reply { applied: true, previous: None },
                EntryPayload::Normal(ref command) => apply(&mut inner.state.data, command),
                EntryPayload::Membership(ref membership) => {
                    inner.state.membership =
                        StoredMembershipOf::<TypeConfig>::new(Some(entry.log_id), membership.clone());
                    Reply { applied: true, previous: None }
                }
            };
            if let Some(responder) = responder {
                responder.send(reply);
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<TypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let bytes = snapshot.into_inner();
        // Decode before touching anything: a snapshot that does not parse
        // must leave the node as it was.
        let state: State = serde_json::from_slice(&bytes).map_err(invalid)?;
        let file = SnapshotFile { meta: meta.clone(), state: bytes };
        let mut inner = self.inner.write().await;
        save(&inner.path, &file)?;
        inner.state = state;
        inner.snapshot = Some(file);
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>, io::Error> {
        Ok(self.inner.read().await.snapshot.as_ref().map(|file| SnapshotOf::<TypeConfig, Self::SnapshotData> {
            meta: file.meta.clone(),
            snapshot: Cursor::new(file.state.clone()),
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use openraft::testing::log::{StoreBuilder, Suite};
    use openraft::type_config::TypeConfigExt;
    use openraft::StorageError;

    use super::*;

    /// A directory that goes away with the test.
    pub struct Scratch(pub PathBuf);

    impl Scratch {
        pub fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "caiman-cluster-store-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Builder;

    impl StoreBuilder<TypeConfig, LogStore, StateMachine, Scratch> for Builder {
        async fn build(&self) -> Result<(Scratch, LogStore, StateMachine), StorageError<TypeConfig>> {
            let scratch = Scratch::new();
            let failed = |e: io::Error| StorageError::read(TypeConfig::err_from_error(&e));
            let log = LogStore::open(&scratch.0).map_err(failed)?;
            let machine = StateMachine::open(&scratch.0).map_err(failed)?;
            Ok((scratch, log, machine))
        }
    }

    /// The library's own checks of what a store must guarantee.
    #[test]
    fn the_store_passes_the_conformance_suite() {
        TypeConfig::run(async {
            Suite::test_all(Builder).await.unwrap();
        });
    }

    #[test]
    fn what_was_written_is_there_after_reopening() {
        TypeConfig::run(async {
            let scratch = Scratch::new();
            let entry = |index: u64| -> EntryOf<TypeConfig> {
                serde_json::from_value(serde_json::json!({
                    "log_id": {"leader_id": {"term": 1, "node_id": 1}, "index": index},
                    "payload": {"Normal": {"put": {"key": format!("k{index}"), "value": index}}}
                }))
                .unwrap()
            };
            {
                let mut log = LogStore::open(&scratch.0).unwrap();
                use openraft::storage::RaftLogStorageExt;
                log.blocking_append([entry(1), entry(2), entry(3)]).await.unwrap();
                log.truncate_after(Some(entry(2).log_id())).await.unwrap();
                log.save_committed(Some(entry(2).log_id())).await.unwrap();
            }
            // A write cut short by a crash leaves a temporary file behind.
            std::fs::write(scratch.0.join("log").join("00000000000000000009.tmp"), b"{half").unwrap();

            let mut log = LogStore::open(&scratch.0).unwrap();
            let got = log.try_get_log_entries(0..).await.unwrap();
            assert_eq!(got.iter().map(|e| e.index()).collect::<Vec<_>>(), [1, 2]);
            assert_eq!(log.read_committed().await.unwrap(), Some(entry(2).log_id()));
            assert_eq!(log.get_log_state().await.unwrap().last_log_id, Some(entry(2).log_id()));
        });
    }
}
