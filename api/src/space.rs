//! Disk space: how much has been promised, and whether more may be.
//!
//! Two places hold the disks of machines: the disk of each node (under
//! `/var/lib/caiman`) and the shared store, which is one for every node.
//! A place is counted by what was promised of it, not by what is written
//! this minute: the files are made empty and fill as the guests write,
//! and what was promised will be asked for.
//!
//! Promised: the size of every file volume and of the disk every machine
//! starts from. Not counted: block devices of a node, whose room is not
//! ours to give; base images, suspended machines and logs, which take
//! room all the same. So the limit keeps the cluster from promising more
//! disk than there is, and does not by itself keep a disk from filling.
//!
//! The limit is `diskPct` among the cluster's limits (see `drs`): 100
//! never promises more than the place holds. It is looked at when a
//! volume is made, when a machine is given a disk and when a machine is
//! made. The older check stays beside it: a new file is refused when the
//! file system has not that much free right now.
//!
//! Two requests at the same moment are each counted without the other:
//! together they can pass the limit by one of them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::registry::Refusal;
use crate::vm::state::{VmState, STATE_DIR};
use crate::volumes::book::Book;
use crate::volumes::Kind;

/// One place: how large it is and how much of it is promised.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Use {
    pub total_bytes: u64,
    pub promised_bytes: u64,
}

impl Use {
    /// What may be promised of it in all.
    pub fn for_disks(&self, pct: u32) -> u64 {
        (self.total_bytes as u128 * pct as u128 / 100).min(u64::MAX as u128) as u64
    }

    pub fn left(&self, pct: u32) -> u64 {
        self.for_disks(pct).saturating_sub(self.promised_bytes)
    }
}

fn gib(bytes: u64) -> String {
    let whole = bytes >> 30;
    if whole << 30 == bytes {
        format!("{whole} GiB")
    } else {
        format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
    }
}

/// Why `more` bytes cannot be promised of `place`, if they cannot.
pub fn refused(place: &str, has: &Use, more: u64, pct: u32) -> Option<String> {
    (more > has.left(pct)).then(|| {
        format!(
            "{} were asked for, and {place} has {} left to promise: {} of its {} are for disks (diskPct is {pct}), and {} are promised already",
            gib(more),
            gib(has.left(pct)),
            gib(has.for_disks(pct)),
            gib(has.total_bytes),
            gib(has.promised_bytes)
        )
    })
}

fn total_of(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some(stat.f_blocks as u64 * stat.f_frsize as u64)
}

fn len(path: &str) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// What a machine's own disks promise, apart from its volumes: the one it
/// starts from, when it is a file made for it, and any disk given before
/// volumes that its node has not entered as one yet.
fn of_machine(state: &VmState, dirs: &[PathBuf]) -> u64 {
    let first = state.disk_path.as_deref().filter(|p| dirs.iter().any(|d| Path::new(p).starts_with(d))).map(len).unwrap_or(0);
    let not_entered: u64 = state.disks.iter().filter(|d| d.volume.is_none() && !d.device).map(|d| d.size_gib.map(|g| g << 30).unwrap_or_else(|| len(&d.path))).sum();
    first + not_entered
}

/// The disk of this node.
pub async fn of_this_node(book: &Book) -> Option<Use> {
    let me = book.me();
    let volumes: u64 = book.all().await.iter().filter(|v| v.backend == Kind::Local && v.node == me).map(|v| v.bytes).sum();
    tokio::task::spawn_blocking(move || {
        let total_bytes = total_of(Path::new("/var/lib/caiman"))?;
        let machines: u64 = VmState::list_all().iter().filter(|s| s.storage.as_deref() != Some("shared")).map(|s| of_machine(s, &[PathBuf::from(STATE_DIR)])).sum();
        Some(Use { total_bytes, promised_bytes: volumes + machines })
    })
    .await
    .ok()
    .flatten()
}

/// One store of the cluster, if this node can use it: what it holds and
/// what is promised of it, to machines and to volumes kept there.
pub async fn of_the_store(cluster: &Cluster, id: &str) -> Option<Use> {
    let store = crate::stores::ready(cluster, id).await.ok()?;
    let here = |path: &str| crate::stores::id_of_path(path).as_deref() == Some(id);
    let volumes: u64 = Book::Cluster(cluster.clone()).all().await.iter().filter(|v| matches!(v.backend, Kind::Shared | Kind::Lun) && here(&v.path)).map(|v| v.bytes).sum();
    // A store on a LUN is as large as its volume group, and what is
    // promised of it is what its logical volumes take: every one has its
    // whole size from the start, a machine's disk as much as a volume.
    if crate::stores::find(cluster, id).await.is_some_and(|s| s.is_lun()) {
        let id = id.to_string();
        let (total_bytes, free) = tokio::task::spawn_blocking(move || crate::lvm::sizes(&id)).await.ok().flatten()?;
        return Some(Use { total_bytes, promised_bytes: total_bytes.saturating_sub(free).max(volumes) });
    }
    let machines: Vec<VmState> = crate::registry::records(cluster)
        .await
        .into_iter()
        .filter(|r| r.storage.as_deref() == Some("shared"))
        .filter_map(|r| r.definition.and_then(|d| serde_json::from_value::<VmState>(d).ok()))
        // A machine of another store promises nothing here.
        .filter(|s| crate::stores::of_machine(s.disk_path.as_deref()).as_deref() == Some(id))
        .collect();
    // Asking the store can wait: off the threads that serve requests.
    tokio::task::spawn_blocking(move || {
        let total_bytes = total_of(&store)?;
        let machines: u64 = machines.iter().map(|s| of_machine(s, std::slice::from_ref(&store))).sum();
        Some(Use { total_bytes, promised_bytes: volumes + machines })
    })
    .await
    .ok()
    .flatten()
}

async fn disk_pct(book: &Book) -> u32 {
    match book.cluster() {
        Some(cluster) => crate::drs::limits(cluster).await.disk_pct,
        None => crate::placement::Limits::default().disk_pct,
    }
}

/// Before `more` bytes are promised: of a store of the cluster, by its
/// id, or of this node. A place whose size cannot be read is not counted
/// against.
pub async fn may_promise(store: Option<&str>, more: u64) -> Result<()> {
    let book = Book::here().await;
    let (place, has) = match (store, book.cluster()) {
        (Some(id), Some(cluster)) if id == crate::stores::DEFAULT => ("the shared store".to_string(), of_the_store(cluster, id).await),
        (Some(id), Some(cluster)) => (format!("the store {}", crate::stores::name_of(cluster, id).await), of_the_store(cluster, id).await),
        (Some(_), None) => return Ok(()),
        (None, _) => ("this node".to_string(), of_this_node(&book).await),
    };
    let Some(has) = has else { return Ok(()) };
    match refused(&place, &has, more, disk_pct(&book).await) {
        Some(why) => Err(Refusal::NotNow(why).into()),
        None => Ok(()),
    }
}

/// Where in the record a node says how its own disk stands.
fn key(id: u64) -> String {
    format!("node/{id}/disk")
}

/// `GET /api/volumes/space`: every place, with what is promised of it.
pub async fn get() -> axum::Json<Value> {
    let book = Book::here().await;
    let pct = disk_pct(&book).await;
    let shown = |name: String, has: Use| json!({ "place": name, "totalBytes": has.total_bytes, "forDisksBytes": has.for_disks(pct), "promisedBytes": has.promised_bytes, "leftBytes": has.left(pct) });
    let mut places = Vec::new();
    match book.cluster() {
        None => {
            if let Some(has) = of_this_node(&book).await {
                places.push(shown(sysinfo::System::host_name().unwrap_or_else(|| "this node".into()), has));
            }
        }
        Some(cluster) => {
            if let Some(has) = of_the_store(cluster, crate::stores::DEFAULT).await {
                places.push(shown("shared store".into(), has));
            }
            for store in crate::stores::entered(cluster).await {
                if let Some(has) = of_the_store(cluster, &store.id).await {
                    places.push(shown(format!("store {}", store.name), has));
                }
            }
            for member in cluster.status().members {
                // This node's as it is now; the others' as each last said.
                let has = if member.id == cluster.id() { of_this_node(&book).await } else { cluster.get(&key(member.id)).await.and_then(|v| serde_json::from_value(v).ok()) };
                if let Some(has) = has {
                    places.push(shown(crate::registry::node_name(cluster, member.id).await, has));
                }
            }
        }
    }
    axum::Json(json!({ "diskPct": pct, "places": places }))
}

/// Runs for the life of the API: says in the record how this node's disk
/// stands, for the other nodes to show.
pub async fn run() {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let book = Book::here().await;
        let Some(cluster) = book.cluster() else { continue };
        if !cluster.status().has_quorum {
            continue;
        }
        let Some(has) = of_this_node(&book).await else { continue };
        let key = key(cluster.id());
        if cluster.get(&key).await != Some(json!(has)) {
            let _ = cluster.write(Command::Put { key, value: json!(has) }).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1 << 30;

    #[test]
    fn what_is_promised_stays_within_the_limit() {
        let has = Use { total_bytes: 100 * G, promised_bytes: 90 * G };
        assert_eq!((has.for_disks(100), has.left(100)), (100 * G, 10 * G));
        assert!(refused("this node", &has, 10 * G, 100).is_none());
        let why = refused("this node", &has, 11 * G, 100).unwrap();
        assert!(why.contains("11 GiB were asked for") && why.contains("this node has 10 GiB left") && why.contains("90 GiB are promised already"), "{why}");
        // A higher limit promises more than there is; a lower one, less.
        assert!(refused("x", &has, 60 * G, 150).is_none());
        assert!(refused("x", &has, 61 * G, 150).is_some());
        assert!(refused("x", &has, 1, 50).is_some());
        // Already past the limit: nothing more, and nothing breaks.
        let over = Use { total_bytes: 10 * G, promised_bytes: 30 * G };
        assert_eq!(over.left(100), 0);
        assert!(refused("x", &over, 1, 100).is_some());
        assert!(refused("x", &over, 0, 100).is_none());
        assert_eq!(gib(3 * G / 2), "1.5 GiB");
    }

    #[test]
    fn a_machine_promises_its_first_disk_and_what_is_not_a_volume_yet() {
        let dir = std::env::temp_dir().join(format!("caiman-space-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("vm-a")).unwrap();
        let first = dir.join("vm-a/disk.img");
        std::fs::File::create(&first).unwrap().set_len(3 * G).unwrap();
        let mut state: VmState = serde_json::from_value(crate::vm::state::tests_support::minimal("a")).unwrap();
        state.disk_path = Some(first.to_string_lossy().into_owned());
        let dirs = [dir.clone()];
        assert_eq!(of_machine(&state, &dirs), 3 * G);
        let disk = |id: &str, volume: Option<&str>, device: bool| crate::vm::state::ExtraDisk { id: id.into(), path: "/nowhere".into(), size_gib: Some(2), device, cache: None, volume: volume.map(str::to_string) };
        // A volume is counted with the volumes; a device not at all.
        state.disks = vec![disk("disk-1", None, false), disk("disk-2", Some("vol-1"), false), disk("disk-3", None, true)];
        assert_eq!(of_machine(&state, &dirs), 5 * G);
        // A first disk that is not the machine's own (a path it was given) is not ours to count.
        assert_eq!(of_machine(&state, &[PathBuf::from("/elsewhere")]), 2 * G);
        let _ = std::fs::remove_dir_all(dir);
    }
}
