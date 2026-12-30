//! The cluster's stores: every place, seen by all members, where the disks
//! of machines that any member may run are kept.
//!
//! There was one, `/var/lib/caiman/shared`, which the administrator mounts
//! by hand on every member (see [`crate::shared`]). It stays as it is, and
//! is the store called `shared`. The others are entered once, in the
//! cluster's record under `stores/<id>`, and every member mounts them by
//! itself at `/var/lib/caiman/stores/<id>`: when it sees the entry, and
//! again whenever it finds the directory unmounted, as after a restart.
//!
//! A store carries a mark, a file holding an identifier that the member
//! that entered the store wrote there and in the record. A member uses its
//! directory only if it holds that mark, so that a mount that failed, or
//! that reached something else, is never written to under a path that
//! says it is the store.
//!
//! Which store a disk is on is told by its path, and by nothing else.
//!
//! The one protocol here is NFS. A store on a LUN is another kind, and
//! comes with what it needs to keep two nodes from writing one disk.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::extract::Path as UrlPath;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::registry::{self, Refusal};

/// The store the administrator mounts by hand.
pub const DEFAULT: &str = "shared";
const KEY: &str = "stores/";
/// What a mount is asked for when nothing is said: what the hand-mounted
/// store has always been used with.
pub const DEFAULT_OPTIONS: &str = "vers=4.2,hard,noatime";

/// One store that the members mount themselves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Store {
    /// `st-1a2b3c4d`.
    pub id: String,
    pub name: String,
    /// "nfs", or "lun" for a volume group on a LUN (see [`crate::lvm`]).
    pub protocol: String,
    /// Of an NFS store; empty for one on a LUN.
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub export: String,
    #[serde(default)]
    pub options: String,
    /// Of a store on a LUN: the LUN, as every node knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wwid: Option<String>,
    /// What its directory must hold for a member to use it.
    pub mark: String,
    pub created_at: DateTime<Utc>,
}

impl Store {
    /// What is mounted: `server:/export`, or the LUN.
    pub fn source(&self) -> String {
        match &self.wwid {
            Some(wwid) => format!("LUN {wwid}"),
            None => format!("{}:{}", self.server, self.export),
        }
    }

    /// A volume group on a LUN: nothing is mounted, and there are no files.
    pub fn is_lun(&self) -> bool {
        self.protocol == "lun"
    }
}

/// Where the stores that members mount themselves are.
pub fn root() -> PathBuf {
    std::env::var_os("CAIMAN_STORES_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/stores"))
}

/// A store's directory on every member.
pub fn dir_of(id: &str) -> PathBuf {
    if id == DEFAULT {
        crate::shared::dir()
    } else {
        root().join(id)
    }
}

/// Which store `path` is in, by where it is. Looks at nothing.
pub fn id_of_path(path: &str) -> Option<String> {
    if let Some((store, _)) = crate::lvm::of_path(path).or_else(|| crate::replicated::of_path(path)) {
        return Some(store);
    }
    let path = Path::new(path);
    if path.starts_with(crate::shared::dir()) {
        return Some(DEFAULT.to_string());
    }
    let inside = path.strip_prefix(root()).ok()?;
    let mut parts = inside.components();
    let id = parts.next()?.as_os_str().to_str()?.to_string();
    // The directory itself is not in the store.
    parts.next()?;
    Some(id)
}

/// The store a machine's disk is on, if it is on one.
pub fn of_machine(disk: Option<&str>) -> Option<String> {
    disk.and_then(id_of_path)
}

/// Every store a machine keeps something on: the one its first disk is
/// on, first, and those of its other disks.
pub fn used_by<'a>(first: Option<&'a str>, others: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut used = Vec::new();
    for path in first.into_iter().chain(others) {
        if let Some(id) = id_of_path(path) {
            if !used.contains(&id) {
                used.push(id);
            }
        }
    }
    used
}

pub fn used_by_state(state: &crate::vm::state::VmState) -> Vec<String> {
    used_by(state.disk_path.as_deref(), state.disks.iter().filter(|d| !d.device).map(|d| d.path.as_str()))
}

/// The same, of a machine as the cluster's record describes it.
pub fn used_by_definition(definition: Option<&Value>) -> Vec<String> {
    let Some(definition) = definition else { return Vec::new() };
    let first = definition.get("diskPath").and_then(Value::as_str);
    let others = definition.get("disks").and_then(Value::as_array).map(|d| d.as_slice()).unwrap_or(&[]);
    used_by(first, others.iter().filter(|d| d.get("device").and_then(Value::as_bool) != Some(true)).filter_map(|d| d.get("path").and_then(Value::as_str)))
}

fn fresh_id() -> String {
    format!("st-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
}

/// Every store the members mount themselves, by id.
pub async fn entered(cluster: &Cluster) -> Vec<Store> {
    let mut all: Vec<Store> = cluster.list(KEY).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect();
    all.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    all
}

pub async fn find(cluster: &Cluster, id: &str) -> Option<Store> {
    cluster.get(&format!("{KEY}{id}")).await.and_then(|v| serde_json::from_value(v).ok())
}

/// The id of the store asked for by its name or its id.
pub async fn id_called(cluster: &Cluster, asked: &str) -> Result<String> {
    if asked == DEFAULT {
        return Ok(DEFAULT.to_string());
    }
    let all = entered(cluster).await;
    if let Some(store) = all.iter().find(|s| s.id == asked).or_else(|| all.iter().find(|s| s.name == asked)) {
        return Ok(store.id.clone());
    }
    // One kept on the nodes' own disks: a machine is made on it as on any.
    let replicated = crate::replicated::stores(cluster).await;
    if let Some(store) = replicated.iter().find(|s| s.id == asked).or_else(|| replicated.iter().find(|s| s.name == asked)) {
        return Ok(store.id.clone());
    }
    let mut known: Vec<&str> = vec![DEFAULT];
    known.extend(all.iter().map(|s| s.name.as_str()));
    known.extend(replicated.iter().map(|s| s.name.as_str()));
    Err(Refusal::Invalid(format!("there is no store called {asked}; there are {}", known.join(", "))).into())
}

/// What a person calls a store.
pub async fn name_of(cluster: &Cluster, id: &str) -> String {
    if id == DEFAULT {
        return DEFAULT.to_string();
    }
    if id.starts_with("rs-") {
        return crate::replicated::stores(cluster).await.into_iter().find(|s| s.id == id).map(|s| s.name).unwrap_or_else(|| id.to_string());
    }
    find(cluster, id).await.map(|s| s.name).unwrap_or_else(|| id.to_string())
}

/// The marks of every store this member should be writing its beat to: the
/// hand-mounted one's, when the cluster has it, and each entered one's.
pub async fn marks(cluster: &Cluster) -> BTreeMap<String, String> {
    let mut marks = BTreeMap::new();
    if let Some(mark) = cluster.get("store/shared").await.and_then(|m| m.as_str().map(str::to_string)) {
        marks.insert(DEFAULT.to_string(), mark);
    }
    // A store on a LUN has no files, so no beat is kept on it.
    for store in entered(cluster).await.into_iter().filter(|s| !s.is_lun()) {
        marks.insert(store.id, store.mark);
    }
    marks
}

/// The directory of a store, if this member may use it: it is mounted and
/// holds the mark the cluster knows.
pub async fn ready(cluster: &Cluster, id: &str) -> Result<PathBuf> {
    if id == DEFAULT {
        return crate::shared::ready(cluster).await;
    }
    if id.starts_with("rs-") {
        return crate::replicated::ready_here(cluster, id).await;
    }
    let Some(store) = find(cluster, id).await else { bail!("the cluster has no store {id}") };
    let name = store.name.clone();
    if store.is_lun() {
        // Its volume group, read from the LUN now, must be the one that
        // was made for the store.
        let (id, mark) = (id.to_string(), store.mark.clone());
        let read = tokio::time::timeout(Duration::from_secs(25), tokio::task::spawn_blocking(move || crate::lvm::vg_uuid(&id).map(|uuid| (uuid == mark, id)))).await;
        return match read {
            Ok(Ok(Ok((true, id)))) => Ok(PathBuf::from(format!("/dev/{}", crate::lvm::vg_of(&id)))),
            Ok(Ok(Ok((false, _)))) => bail!("the store {name} cannot be used here: the volume group this node finds under its name is not the one made for it"),
            Ok(Ok(Err(why))) => bail!("the store {name} cannot be used here: its volume group cannot be read from the LUN ({why})"),
            _ => bail!("the store {name} cannot be used here: LVM did not answer in 25 s"),
        };
    }
    let dir = dir_of(id);
    // Off the threads that serve requests, and one look at a time: a store
    // whose server stopped answering holds a look for as long as it likes.
    // Whoever asks meanwhile is told so at once, and waits for nothing.
    if !LOOKING.lock().unwrap().insert(id.to_string()) {
        bail!("the store {name} cannot be used here: its server has not answered the last look at it yet");
    }
    let looked = {
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            let seen = looked_at(&dir, &store);
            LOOKING.lock().unwrap().remove(&id);
            seen
        })
    };
    match tokio::time::timeout(LOOK_LIMIT, looked).await {
        Ok(seen) => seen.context("looking at the store")?.map_err(|why| anyhow::anyhow!("the store {name} cannot be used here: {why}")),
        Err(_) => bail!("the store {name} cannot be used here: its server did not answer in {} s", LOOK_LIMIT.as_secs()),
    }
}

/// The stores being looked at right now.
static LOOKING: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());
/// How long a look at a store is waited for.
const LOOK_LIMIT: Duration = Duration::from_secs(8);

pub(crate) fn must_be_mounted() -> bool {
    // Only for trying things out on one machine, where there is no export.
    std::env::var_os("CAIMAN_SHARED_UNMOUNTED").is_none()
}

/// Whether something is mounted at `dir`: it is on another device than the
/// directory that holds it.
pub(crate) fn is_mounted(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let parent = dir.parent().unwrap_or(Path::new("/"));
    match (std::fs::metadata(dir), std::fs::metadata(parent)) {
        (Ok(here), Ok(above)) => here.dev() != above.dev(),
        _ => false,
    }
}

/// Whether the kernel lists something mounted at `dir`, asking nothing of
/// whoever serves it.
pub(crate) fn in_the_mount_table(dir: &Path) -> bool {
    let wanted = dir.to_string_lossy();
    std::fs::read_to_string("/proc/self/mounts")
        .map(|all| all.lines().any(|line| line.split(' ').nth(1) == Some(wanted.as_ref())))
        .unwrap_or(false)
}

/// The store's directory, if it is mounted and holds the store's mark.
fn looked_at(dir: &Path, store: &Store) -> std::result::Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err(format!("there is no directory {}; it is mounted within half a minute of being entered", dir.display()));
    }
    if must_be_mounted() && !is_mounted(dir) {
        return Err(match last_failure(&store.id) {
            Some(why) => format!("{} could not be mounted at {}: {why}", store.source(), dir.display()),
            None => format!("{} is not mounted at {} yet", store.source(), dir.display()),
        });
    }
    match crate::shared::mark_at(dir) {
        Some(mark) if mark == store.mark => Ok(dir.to_path_buf()),
        Some(mark) => Err(format!("{} holds store {mark}, and this one is {}: something else is mounted there", dir.display(), store.mark)),
        None => Err(format!("{} holds no mark: what is mounted there is not this store", dir.display())),
    }
}

// ---- mounting ----------------------------------------------------------------------

/// Why the last try at mounting each store failed, for whoever asks.
static FAILED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

fn last_failure(id: &str) -> Option<String> {
    FAILED.lock().unwrap().get(id).cloned()
}

/// Letters, digits, dots, hyphens and colons: a host name or an address.
pub(crate) fn server_refused(server: &str) -> Option<String> {
    let fine = !server.is_empty()
        && server.len() <= 253
        && !server.starts_with('-')
        && server.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
    (!fine).then(|| format!("server is a host name or an address, not {server:?}"))
}

pub(crate) fn export_refused(export: &str) -> Option<String> {
    let fine = export.starts_with('/')
        && export.len() <= 1024
        && !export.split('/').any(|part| part == "..")
        && export.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '+' | '@'));
    (!fine).then(|| format!("export is the path the server exports, such as /srv/store, not {export:?}"))
}

/// The options a mount is given: those asked for, which may only be ones
/// that say how to talk to the server, and always no devices and no
/// programs that run as someone else.
pub(crate) fn options_for(asked: &str) -> std::result::Result<String, String> {
    const ALLOWED: [&str; 21] = [
        "vers", "nfsvers", "minorversion", "proto", "port", "hard", "timeo", "retrans", "rsize", "wsize", "noatime", "relatime", "nodiratime",
        "actimeo", "acregmin", "acregmax", "nconnect", "sec", "tcp", "lookupcache", "noac",
    ];
    if asked.split(',').any(|o| o.trim() == "soft") {
        return Err("a store is not mounted soft: a write that gives up half way leaves a machine's disk damaged".into());
    }
    let mut options = Vec::new();
    for option in asked.split(',').map(str::trim).filter(|o| !o.is_empty()) {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        let fine = ALLOWED.contains(&name) && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '.');
        if !fine {
            return Err(format!("the option {option:?} is not one a store may be mounted with; those are {}", ALLOWED.join(", ")));
        }
        options.push(option.to_string());
    }
    options.extend(["nosuid".to_string(), "nodev".to_string()]);
    Ok(options.join(","))
}

/// Run a command that may never return, and give up on it after `limit`.
pub(crate) fn run_for(mut command: std::process::Command, limit: Duration) -> std::result::Result<(), String> {
    use std::io::Read;
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{} could not be run: {e}", command.get_program().to_string_lossy()))?;
    let began = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut said = String::new();
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut said);
                }
                return if status.success() { Ok(()) } else { Err(said.trim().lines().last().unwrap_or("it failed and said nothing").to_string()) };
            }
            Ok(None) if began.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer in {} s", limit.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Mount `store` at its directory, if it is not mounted there already.
fn mount(store: &Store) -> std::result::Result<(), String> {
    let dir = dir_of(&store.id);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        // A mount whose server has stopped answering for it cannot be
        // looked at, and making its directory again fails with "exists".
        return Err(match in_the_mount_table(&dir) {
            true => format!("it is mounted at {} and the server refuses or does not answer: {e}", dir.display()),
            false => format!("{} cannot be made: {e}", dir.display()),
        });
    }
    if !must_be_mounted() || is_mounted(&dir) {
        return Ok(());
    }
    let options = options_for(&store.options)?;
    let mut command = std::process::Command::new("mount");
    command.args(["-t", "nfs", "-o", &options, "--", &store.source()]).arg(&dir);
    run_for(command, Duration::from_secs(45))
}

/// Unmount a store that is no longer the cluster's and remove its
/// directory. Only ever under [`root`]: the hand-mounted store is its
/// administrator's.
fn unmount(dir: &Path) -> std::result::Result<(), String> {
    if !dir.starts_with(root()) || dir == root() {
        return Err(format!("{} is not a store this node mounted", dir.display()));
    }
    if is_mounted(dir) {
        let mut command = std::process::Command::new("umount");
        command.arg("--").arg(dir);
        run_for(command, Duration::from_secs(45))?;
    }
    // Only an empty directory goes: if the unmount left files there, they
    // are this node's own and are not touched.
    std::fs::remove_dir(dir).map_err(|e| format!("{} was unmounted and could not be removed: {e}", dir.display()))
}

/// What is being mounted or unmounted right now, by store: one try at a
/// time for each, because a server that stopped answering can hold a try
/// for as long as it likes, and tries must not pile up behind it. Each
/// store is tried on its own, so that one such server holds up no other.
static TRYING: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());
/// What those tries have to tell, said as events on the next round.
static NEWS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

/// Do `work` for the store `id` off the loop, unless the last one for it
/// has not come back.
fn try_for(id: &str, work: impl FnOnce() + Send + 'static) {
    if !TRYING.lock().unwrap().insert(id.to_string()) {
        return;
    }
    let id = id.to_string();
    tokio::task::spawn_blocking(move || {
        work();
        TRYING.lock().unwrap().remove(&id);
    });
}

/// Mount what is entered and not mounted, unmount what was mounted and is
/// entered no longer, and say in the record how each stands here.
async fn round(cluster: &Cluster, said: &mut Option<Value>) {
    let stores = entered(cluster).await;
    let known: Vec<String> = stores.iter().map(|s| s.id.clone()).collect();
    for store in stores.into_iter().filter(|s| !s.is_lun()) {
        let id = store.id.clone();
        try_for(&id, move || {
            let was = last_failure(&store.id);
            match mount(&store) {
                Ok(()) => {
                    if FAILED.lock().unwrap().remove(&store.id).is_some() {
                        NEWS.lock().unwrap().push((Level::Info, format!("The store {} ({}) is mounted here now.", store.name, store.source())));
                    }
                }
                Err(why) => {
                    if was.as_deref() != Some(why.as_str()) {
                        NEWS.lock().unwrap().push((
                            Level::Error,
                            format!("The store {} ({}) could not be mounted on this node: {why}. It is tried again every half minute.", store.name, store.source()),
                        ));
                    }
                    FAILED.lock().unwrap().insert(store.id.clone(), why);
                }
            }
        });
    }
    // What this node mounted for an entry that is gone. Reading the names
    // in the stores' own directory asks nothing of any server.
    let left: Vec<String> = std::fs::read_dir(root())
        .map(|dirs| dirs.flatten().map(|d| d.file_name().to_string_lossy().into_owned()).filter(|id| id.starts_with("st-") && !known.contains(id)).collect())
        .unwrap_or_default();
    for id in left {
        let dir = root().join(&id);
        try_for(&id.clone(), move || match unmount(&dir) {
            Ok(()) => NEWS.lock().unwrap().push((Level::Info, format!("The store {id} is no longer the cluster's and was unmounted here."))),
            Err(why) => warn!("stores: {id} is no longer the cluster's and is still here: {why}"),
        });
    }
    for (level, text) in std::mem::take(&mut *NEWS.lock().unwrap()) {
        note(level, None, text);
    }
    FAILED.lock().unwrap().retain(|id, _| known.contains(id));

    let mut mine = serde_json::Map::new();
    for id in std::iter::once(DEFAULT.to_string()).chain(known) {
        if id == DEFAULT && cluster.get("store/shared").await.is_none() {
            continue;
        }
        mine.insert(id.clone(), standing(cluster, &id).await);
    }
    // Those kept on the nodes' own disks: usable where the node gave one.
    for store in crate::replicated::stores(cluster).await {
        mine.insert(store.id.clone(), standing(cluster, &store.id).await);
    }
    // A store on a LUN is not mounted, so nothing above says when this
    // node loses it or has it back.
    static LOST: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    for store in entered(cluster).await.into_iter().filter(|s| s.is_lun()) {
        let Some(stands) = mine.get(&store.id) else { continue };
        if stands["available"] == json!(true) {
            if LOST.lock().unwrap().remove(&store.id).is_some() {
                note(Level::Info, None, format!("This node can use the store {} ({}) again.", store.name, store.source()));
            }
        } else {
            let why = stands["reason"].as_str().unwrap_or("it did not say why").to_string();
            if LOST.lock().unwrap().insert(store.id.clone(), why.clone()).is_none() {
                note(Level::Error, None, format!("This node cannot use the store {} ({}): {why}. What it runs from that store is killed if this lasts, and started again here when the store is back unless another node takes it first.", store.name, store.source()));
            }
        }
    }
    let mine = Value::Object(mine);
    // Sizes move all the time: the record is written when what a person
    // would read changed, which the free room rounded to a GiB is part of.
    let coarse = coarse(&mine);
    if said.as_ref() != Some(&coarse) && cluster.write(Command::Put { key: format!("node/{}/stores", cluster.id()), value: mine }).await.is_ok() {
        *said = Some(coarse);
    }
}

fn coarse(mine: &Value) -> Value {
    let mut coarse = mine.clone();
    if let Some(stores) = coarse.as_object_mut() {
        for store in stores.values_mut() {
            if let Some(free) = store.get("freeBytes").and_then(Value::as_u64) {
                store["freeBytes"] = json!(free >> 30);
            }
        }
    }
    coarse
}

pub(crate) fn space(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some((stat.f_blocks as u64 * stat.f_frsize as u64, stat.f_bavail as u64 * stat.f_frsize as u64))
}

/// How a store stands on this member: usable or why not, and its room.
pub async fn standing(cluster: &Cluster, id: &str) -> Value {
    if id.starts_with("rs-") {
        return crate::replicated::standing(cluster, id).await;
    }
    let path = dir_of(id);
    if find(cluster, id).await.is_some_and(|s| s.is_lun()) {
        return match ready(cluster, id).await {
            Ok(device) => {
                let id = id.to_string();
                let sized = id.clone();
                let (total, free) = tokio::task::spawn_blocking(move || crate::lvm::sizes(&sized)).await.ok().flatten().unwrap_or((0, 0));
                json!({ "available": true, "path": device, "totalBytes": total, "freeBytes": free, "reservation": crate::pr::said(&id) })
            }
            Err(e) => json!({ "available": false, "reason": format!("{e:#}"), "reservation": crate::pr::said(id) }),
        };
    }
    match ready(cluster, id).await {
        Ok(dir) => {
            let (total, free) = tokio::time::timeout(LOOK_LIMIT, tokio::task::spawn_blocking(move || space(&dir))).await.ok().and_then(|sized| sized.ok()).flatten().unwrap_or((0, 0));
            json!({ "available": true, "path": path, "totalBytes": total, "freeBytes": free })
        }
        Err(e) => json!({ "available": false, "path": path, "reason": format!("{e:#}") }),
    }
}

/// Runs for the life of the API.
pub async fn run() {
    let mut said = None;
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            round(&cluster, &mut said).await;
        } else {
            said = None;
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
}

// ---- over HTTP ---------------------------------------------------------------------

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn invalid(why: impl Into<String>) -> Response {
    refused(Refusal::Invalid(why.into()).into())
}

fn not_now(why: impl Into<String>) -> Response {
    refused(Refusal::NotNow(why.into()).into())
}

/// How every member last said a store stood with it.
async fn on_the_nodes(cluster: &Cluster, id: &str) -> Vec<Value> {
    let mut nodes = Vec::new();
    for member in cluster.status().members {
        let stands = if member.id == cluster.id() {
            Some(standing(cluster, id).await)
        } else {
            cluster.get(&format!("node/{}/stores", member.id)).await.and_then(|all| all.get(id).cloned())
        };
        let mut shown = stands.unwrap_or_else(|| json!({ "available": false, "reason": "the node has not said yet" }));
        shown["node"] = json!(registry::node_name(cluster, member.id).await);
        shown["nodeId"] = json!(member.id.to_string());
        nodes.push(shown);
    }
    nodes
}

async fn shown(cluster: &Cluster, id: &str, store: Option<&Store>) -> Value {
    let nodes = on_the_nodes(cluster, id).await;
    let ready = nodes.iter().filter(|n| n["available"] == json!(true)).count();
    let sized = nodes.iter().find(|n| n["available"] == json!(true));
    let mut shown = match store {
        Some(s) if s.is_lun() => json!({ "id": s.id, "name": s.name, "protocol": s.protocol, "wwid": s.wwid, "mountedBy": "caimanos", "createdAt": s.created_at }),
        Some(s) => json!({
            "id": s.id, "name": s.name, "protocol": s.protocol, "server": s.server, "export": s.export, "options": s.options,
            "mountedBy": "caimanos", "createdAt": s.created_at,
        }),
        None => json!({ "id": DEFAULT, "name": DEFAULT, "protocol": "nfs", "mountedBy": "administrator" }),
    };
    shown["path"] = match store {
        Some(s) if s.is_lun() => json!(format!("/dev/{}", crate::lvm::vg_of(&s.id))),
        _ => json!(dir_of(id)),
    };
    shown["readyOn"] = json!(ready);
    shown["nodes"] = json!(nodes.len());
    shown["totalBytes"] = sized.map(|n| n["totalBytes"].clone()).unwrap_or(Value::Null);
    shown["freeBytes"] = sized.map(|n| n["freeBytes"].clone()).unwrap_or(Value::Null);
    if store.is_some_and(Store::is_lun) {
        shown["reservation"] = reservation(cluster, id, &nodes).await;
    }
    shown["onNodes"] = json!(nodes);
    shown
}

/// Who may write to the LUN of a store, from what each node last read of
/// it and from the record of who was put out.
async fn reservation(cluster: &Cluster, id: &str, nodes: &[Value]) -> Value {
    let said = |node: &Value, what: &str| node["reservation"][what].clone();
    let reserved = if nodes.iter().any(|n| said(n, "reserved") == json!(true)) {
        json!(true)
    } else if nodes.iter().any(|n| said(n, "reserved") == json!(false)) {
        json!(false)
    } else {
        Value::Null
    };
    let holder = nodes.iter().find_map(|n| said(n, "holder").as_str().and_then(|h| h.parse::<u64>().ok()));
    let mut out = Vec::new();
    for (key, put) in cluster.list(&format!("lun/out/{id}/")).await {
        let Some(node) = key.rsplit('/').next().and_then(|n| n.parse::<u64>().ok()) else { continue };
        let by = match put["by"].as_u64() {
            Some(by) => json!(registry::node_name(cluster, by).await),
            None => Value::Null,
        };
        out.push(json!({ "node": registry::node_name(cluster, node).await, "nodeId": node.to_string(), "by": by, "at": put["at"] }));
    }
    json!({
        "reserved": reserved,
        "holder": match holder {
            Some(holder) => json!(registry::node_name(cluster, holder).await),
            None => Value::Null,
        },
        "registered": nodes.iter().filter(|n| said(n, "registered") == json!(true)).count(),
        "nodes": nodes.len(),
        "out": out,
    })
}

/// `GET /api/stores`.
pub async fn list() -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return Json(json!({ "clustered": false, "stores": [] })).into_response();
    };
    let mut stores = Vec::new();
    if cluster.get("store/shared").await.is_some() {
        stores.push(shown(&cluster, DEFAULT, None).await);
    }
    for store in entered(&cluster).await {
        stores.push(shown(&cluster, &store.id, Some(&store)).await);
    }
    Json(json!({ "clustered": true, "stores": stores })).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRequest {
    pub name: String,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub export: String,
    #[serde(default)]
    pub options: Option<String>,
    /// For a store on a LUN: the LUN, by its WWID.
    #[serde(default)]
    pub wwid: Option<String>,
    /// For a store on a LUN that holds something: its WWID again, to say
    /// that what it holds may be destroyed.
    #[serde(default)]
    pub erase: Option<String>,
}

/// `POST /api/stores`: this member mounts it first. Only a store that
/// could be mounted and written to is entered, so the others are never
/// asked to mount something that was mistyped.
pub async fn add(Json(req): Json<AddRequest>) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return invalid("this node is in no cluster, so it has no stores: its machines' disks are on its own disk");
    };
    if !matches!(req.protocol.as_deref(), None | Some("nfs") | Some("lun")) {
        return invalid("the protocol of a store is nfs, or lun for one on a LUN that every node sees by iSCSI or Fibre Channel");
    }
    let name = req.name.trim().to_string();
    if let Some(why) = crate::volumes::name_refused(&name).map(|w| w.replace("a volume's name", "a store's name")) {
        return invalid(why);
    }
    if req.protocol.as_deref() == Some("lun") {
        return add_on_a_lun(&cluster, name, req).await;
    }
    let (server, export) = (req.server.trim().to_string(), req.export.trim().trim_end_matches('/').to_string());
    if let Some(why) = server_refused(&server).or_else(|| export_refused(&export)) {
        return invalid(why);
    }
    let options = req.options.as_deref().map(str::trim).filter(|o| !o.is_empty()).unwrap_or(DEFAULT_OPTIONS).to_string();
    if let Err(why) = options_for(&options) {
        return invalid(why);
    }
    let all = entered(&cluster).await;
    if name == DEFAULT || all.iter().any(|s| s.name == name) || crate::replicated::store_called(&cluster, &name).await.is_some() {
        return invalid(format!("there is a store called {name} already"));
    }
    if let Some(same) = all.iter().find(|s| s.server == server && s.export == export) {
        return invalid(format!("{server}:{export} is the store {} already", same.name));
    }
    // Machines beside their backups would be lost with them.
    if let Some(same) = crate::backups::entered().await.iter().find(|s| s.server == server && s.export == export) {
        return invalid(format!("{server}:{export} is the store of backups {}: machines keep their disks somewhere else, so that losing one does not lose the other", same.name));
    }
    let mut store = Store { id: fresh_id(), name, protocol: "nfs".into(), server, export, options, wwid: None, mark: String::new(), created_at: Utc::now() };
    let tried = {
        let store = store.clone();
        tokio::task::spawn_blocking(move || -> std::result::Result<String, String> {
            let dir = dir_of(&store.id);
            let made = mount(&store).and_then(|()| {
                if dir.join(crate::backup_repo::MARKER).exists() {
                    return Err("it is a store of backups".to_string());
                }
                crate::shared::mark_of(&dir).map_err(|e| format!("it was mounted, and cannot be written to: {e:#}"))
            });
            if made.is_err() {
                let _ = unmount(&dir);
            }
            made
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
    };
    store.mark = match tried {
        Ok(mark) => mark,
        Err(why) => return not_now(format!("{} could not be mounted on this node, and was not entered: {why}", store.source())),
    };
    // The same export under two entries would be one store with two names,
    // and its room counted twice: its mark says whether it is one already.
    if cluster.get("store/shared").await.and_then(|m| m.as_str().map(str::to_string)).as_deref() == Some(store.mark.as_str())
        || all.iter().any(|s| s.mark == store.mark)
    {
        let dir = dir_of(&store.id);
        let _ = tokio::task::spawn_blocking(move || unmount(&dir)).await;
        return invalid(format!("{} is a store of this cluster already, under another name or address", store.source()));
    }
    let Ok(value) = serde_json::to_value(&store) else { return refused(anyhow::anyhow!("the store cannot be written down")) };
    match cluster.write(Command::Swap { key: format!("{KEY}{}", store.id), expect: None, value: Some(value) }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return not_now("the store was entered by someone else meanwhile; look at the list"),
        Err(e) => return refused(e.into()),
    }
    info!("stores: {} ({}) entered as {}", store.name, store.source(), store.id);
    note(Level::Info, None, format!("The store {} ({}) was added. Every node mounts it by itself within half a minute.", store.name, store.source()));
    // This member may not have read its own entry back yet, and would say
    // of the store it has just mounted that the cluster has none such.
    for _ in 0..20 {
        if find(&cluster, &store.id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (axum::http::StatusCode::CREATED, Json(shown(&cluster, &store.id, Some(&store)).await)).into_response()
}

/// `POST /api/stores` with the protocol `lun`: a volume group is made on
/// a LUN that every node sees and none uses, by this member.
async fn add_on_a_lun(cluster: &Cluster, name: String, req: AddRequest) -> Response {
    let wwid = req.wwid.as_deref().map(str::trim).unwrap_or("").to_string();
    let plain = !wwid.is_empty() && wwid.len() <= 128 && !wwid.starts_with('-') && wwid.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !plain {
        return invalid("a store on a LUN is given the LUN's WWID, as caimanos san luns shows it");
    }
    let all = entered(cluster).await;
    if name == DEFAULT || all.iter().any(|s| s.name == name) || crate::replicated::store_called(&cluster, &name).await.is_some() {
        return invalid(format!("there is a store called {name} already"));
    }
    if let Some(same) = all.iter().find(|s| s.wwid.as_deref() == Some(wwid.as_str())) {
        return invalid(format!("the LUN {wwid} is the store {} already", same.name));
    }
    // Every node must see it, by a path that answers, and none may be
    // using it: asked of what each node says of the SAN.
    let nodes = crate::san::on_the_nodes(cluster).await;
    let mut here = None;
    let mut wrong = Vec::new();
    for node in &nodes {
        let called = node["node"].as_str().unwrap_or("a node");
        let Some(lun) = node["luns"].as_array().into_iter().flatten().find(|l| l["wwid"] == json!(wwid)) else {
            wrong.push(format!("{called} does not see it"));
            continue;
        };
        if lun["pathsAlive"].as_u64().unwrap_or(0) == 0 {
            wrong.push(format!("{called} has no path to it that answers"));
        } else if lun["inUse"] != json!(false) {
            wrong.push(format!("{called} is using it"));
        }
        if node["nodeId"] == json!(cluster.id().to_string()) {
            here = lun["device"].as_str().map(str::to_string);
        }
    }
    if !wrong.is_empty() {
        return not_now(format!("the LUN {wwid} cannot be a store of the cluster: {} (see: caimanos san luns)", wrong.join(", ")));
    }
    let Some(device) = here else { return not_now(format!("this node does not see the LUN {wwid}")) };
    let found = {
        let device = device.clone();
        tokio::task::spawn_blocking(move || crate::lvm::found_on(&device)).await.unwrap_or_else(|e| Err(e.to_string()))
    };
    let erase = match (found, req.erase.as_deref()) {
        (Err(why), _) => return not_now(format!("the LUN {wwid} could not be looked at on this node: {why}")),
        (Ok(None), _) => false,
        (Ok(Some(_)), Some(again)) if again == wwid => true,
        (Ok(Some(what)), _) => {
            return invalid(format!(
                "the LUN {wwid} holds {what}, and making a store on it destroys that. If it is to be destroyed, say so: erase, with the WWID again"
            ))
        }
    };
    let mut store = Store {
        id: fresh_id(),
        name,
        protocol: "lun".into(),
        server: String::new(),
        export: String::new(),
        options: String::new(),
        wwid: Some(wwid.clone()),
        mark: String::new(),
        created_at: Utc::now(),
    };
    let made = {
        let (id, device) = (store.id.clone(), device.clone());
        tokio::task::spawn_blocking(move || crate::lvm::make(&id, &device, erase)).await.unwrap_or_else(|e| Err(e.to_string()))
    };
    store.mark = match made {
        Ok(uuid) => uuid,
        Err(why) => return not_now(format!("a volume group could not be made on the LUN {wwid} ({device}), and the store was not entered: {why}")),
    };
    let Ok(value) = serde_json::to_value(&store) else { return refused(anyhow::anyhow!("the store cannot be written down")) };
    match cluster.write(Command::Swap { key: format!("{KEY}{}", store.id), expect: None, value: Some(value) }).await {
        Ok(reply) if reply.applied => {}
        failed => {
            let id = store.id.clone();
            let _ = tokio::task::spawn_blocking(move || crate::lvm::unmake(&id)).await;
            return match failed {
                Err(e) => refused(e.into()),
                _ => not_now("the store was entered by someone else meanwhile; look at the list"),
            };
        }
    }
    info!("stores: {} (LUN {wwid}) entered as {}", store.name, store.id);
    note(Level::Info, None, format!("The store {} was added on the LUN {wwid}{}. Its volumes are logical volumes, active only where their machine runs.", store.name, if erase { ", and what the LUN held was erased" } else { "" }));
    for _ in 0..20 {
        if find(cluster, &store.id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (axum::http::StatusCode::CREATED, Json(shown(cluster, &store.id, Some(&store)).await)).into_response()
}

/// What is kept on a store, in a person's words; empty when nothing is.
async fn kept_on(cluster: &Cluster, id: &str) -> Vec<String> {
    let mut kept = Vec::new();
    for record in registry::records(cluster).await {
        let disk = record.definition.as_ref().and_then(|d| d.get("diskPath")).and_then(Value::as_str);
        if of_machine(disk).as_deref() == Some(id) {
            kept.push(format!("the machine {}", record.name));
        }
    }
    for volume in crate::volumes::book::Book::Cluster(cluster.clone()).all().await {
        if id_of_path(&volume.path).as_deref() == Some(id) {
            kept.push(format!("the volume {}", volume.name));
        }
    }
    kept.extend(crate::snapshots_lun::kept_on(cluster, id).await);
    kept
}

/// `DELETE /api/stores/:id`: only an empty one. The entry goes, and each
/// member unmounts it by itself.
pub async fn remove(UrlPath(asked): UrlPath<String>) -> Response {
    let Some(cluster) = crate::cluster::current().await else { return invalid("this node is in no cluster") };
    let id = match id_called(&cluster, &asked).await {
        Ok(id) => id,
        Err(e) => return refused(e),
    };
    if id == DEFAULT {
        return invalid("the store shared is mounted by the administrator, not by Caimanos, and is not removed from here");
    }
    let Some(store) = find(&cluster, &id).await else { return invalid(format!("there is no store {asked}")) };
    let kept = kept_on(&cluster, &id).await;
    if !kept.is_empty() {
        let more = if kept.len() > 5 { format!(" and {} more", kept.len() - 5) } else { String::new() };
        return not_now(format!("{} still holds {}{more}. A store is removed when nothing is kept on it", store.name, kept[..kept.len().min(5)].join(", ")));
    }
    let Ok(value) = serde_json::to_value(&store) else { return refused(anyhow::anyhow!("the store cannot be read")) };
    if store.is_lun() {
        // Its volume group goes first, by this member and under the
        // store's lock: with no entry nobody would know what to remove.
        let held = match crate::lvm::lock(&cluster, &id).await {
            Ok(held) => held,
            Err(e) => return refused(e),
        };
        let gone = {
            let id = id.clone();
            tokio::task::spawn_blocking(move || crate::lvm::unmake(&id)).await.unwrap_or_else(|e| Err(e.to_string()))
        };
        crate::lvm::unlock(&cluster, &id, held).await;
        if let Err(why) = gone {
            return not_now(format!("the volume group of {} could not be taken off its LUN, and the store stays: {why}", store.name));
        }
    }
    match cluster.write(Command::Swap { key: format!("{KEY}{id}"), expect: Some(value), value: None }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return not_now("the store changed meanwhile; try again"),
        Err(e) => return refused(e.into()),
    }
    if let Some(wwid) = store.wwid.clone() {
        // The LUN is left as it was found: with no key on it and not
        // reserved, for whatever it is used for next. A moment first, for
        // the other nodes to have stopped looking after their keys.
        let me = cluster.id();
        tokio::time::sleep(Duration::from_secs(6)).await;
        let _ = tokio::task::spawn_blocking(move || crate::pr::clear(&wwid, me)).await;
        for (key, _) in cluster.list(&format!("lun/out/{id}/")).await {
            let _ = cluster.write(Command::Delete { key }).await;
        }
    }
    if store.is_lun() {
        note(Level::Info, None, format!("The store {} ({}) was removed, and its volume group taken off the LUN, which is free again.", store.name, store.source()));
        return Json(json!({ "removed": store.name, "id": id })).into_response();
    }
    note(Level::Info, None, format!("The store {} ({}) was removed. Every node unmounts it by itself; what is on the server stays as it is.", store.name, store.source()));
    Json(json!({ "removed": store.name, "id": id })).into_response()
}

/// `GET /cluster/storage`, for a member about to hand this one a machine:
/// the hand-mounted store as it always answered, and every other one.
pub async fn for_peers(headers: HeaderMap) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    status().await.into_response()
}

/// `GET /api/cluster/storage`.
pub async fn status() -> Json<Value> {
    let Json(mut status) = crate::shared::status().await;
    if let Some(cluster) = crate::cluster::current().await {
        let mut stores = serde_json::Map::new();
        for store in entered(&cluster).await {
            let mut stands = standing(&cluster, &store.id).await;
            stands["name"] = json!(store.name);
            stores.insert(store.id, stands);
        }
        for store in crate::replicated::stores(&cluster).await {
            let mut stands = standing(&cluster, &store.id).await;
            stands["name"] = json!(store.name);
            stores.insert(store.id, stands);
        }
        status["stores"] = Value::Object(stores);
    }
    Json(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_tells_its_store() {
        assert_eq!(id_of_path("/var/lib/caiman/shared/vm-1/disk.img").as_deref(), Some("shared"));
        assert_eq!(id_of_path("/var/lib/caiman/shared/volumes/vol-1.img").as_deref(), Some("shared"));
        assert_eq!(id_of_path("/var/lib/caiman/stores/st-0000abcd/vm-1/disk.img").as_deref(), Some("st-0000abcd"));
        // A node's own disk, a device, and the directories themselves.
        assert_eq!(id_of_path("/var/lib/caiman/vms/vm-1/disk.img"), None);
        assert_eq!(id_of_path("/dev/sdb"), None);
        assert_eq!(id_of_path("/var/lib/caiman/stores"), None);
        assert_eq!(id_of_path("/var/lib/caiman/stores/st-0000abcd"), None);
        assert_eq!(id_of_path("/var/lib/caiman/shared-other/x"), None);
        assert_eq!(of_machine(None), None);
        // A machine uses the store of each of its disks, the first one's first.
        let definition = json!({ "diskPath": "/var/lib/caiman/stores/st-0000abcd/vm-1/disk.img", "disks": [
            { "id": "disk-1", "path": "/var/lib/caiman/shared/volumes/vol-1.img" },
            { "id": "disk-2", "path": "/var/lib/caiman/stores/st-0000abcd/volumes/vol-2.img" },
            { "id": "disk-3", "path": "/var/lib/caiman/stores/st-ffff0000/x", "device": true },
        ] });
        assert_eq!(used_by_definition(Some(&definition)), vec!["st-0000abcd".to_string(), "shared".to_string()]);
        assert!(used_by_definition(None).is_empty());
        assert!(used_by_definition(Some(&json!({ "diskPath": "/var/lib/caiman/vms/vm-1/disk.img" }))).is_empty());
        assert_eq!(dir_of("shared"), PathBuf::from("/var/lib/caiman/shared"));
        assert_eq!(dir_of("st-0000abcd"), PathBuf::from("/var/lib/caiman/stores/st-0000abcd"));
    }

    #[test]
    fn only_a_server_an_export_and_options_that_are_what_they_say() {
        assert_eq!(server_refused("10.100.0.1"), None);
        assert_eq!(server_refused("nas-1.lab.example"), None);
        assert_eq!(server_refused("[fd00::1]"), None);
        for bad in ["", "-o", "a b", "a;b", "a/b", "$(x)"] {
            assert!(server_refused(bad).is_some(), "{bad}");
        }
        assert_eq!(export_refused("/srv/caiman-shared"), None);
        for bad in ["", "srv", "/srv/../etc", "/srv/a b", "/srv/a,b", "/srv/$x"] {
            assert!(export_refused(bad).is_some(), "{bad}");
        }
        assert_eq!(options_for(DEFAULT_OPTIONS).unwrap(), "vers=4.2,hard,noatime,nosuid,nodev");
        assert_eq!(options_for(" vers=3 , proto=tcp ").unwrap(), "vers=3,proto=tcp,nosuid,nodev");
        assert_eq!(options_for("").unwrap(), "nosuid,nodev");
        for bad in ["suid", "exec,dev", "vers=4.2 -o suid", "context=x", "vers=$(x)", "soft"] {
            assert!(options_for(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_directory_is_the_store_only_with_its_mark() {
        std::env::set_var("CAIMAN_SHARED_UNMOUNTED", "1");
        let dir = std::env::temp_dir().join(format!("caiman-stores-{}", uuid::Uuid::new_v4()));
        let store = Store {
            id: "st-0000abcd".into(),
            name: "second".into(),
            protocol: "nfs".into(),
            server: "10.0.0.1".into(),
            export: "/srv/second".into(),
            options: DEFAULT_OPTIONS.into(),
            wwid: None,
            mark: "the-mark".into(),
            created_at: Utc::now(),
        };
        // A store on a LUN is read back whole, an old entry has no WWID,
        // and a volume on one is told by its path like any other.
        let on_a_lun: Store = serde_json::from_value(json!({ "id": "st-0000ffff", "name": "cabina", "protocol": "lun", "wwid": "36001405aaaa", "mark": "uuid", "createdAt": Utc::now() })).unwrap();
        assert!(on_a_lun.is_lun() && on_a_lun.source() == "LUN 36001405aaaa" && on_a_lun.server.is_empty());
        assert!(!store.is_lun() && !serde_json::to_string(&store).unwrap().contains("wwid"));
        assert_eq!(id_of_path("/dev/caiman-st-0000ffff/vol-1").as_deref(), Some("st-0000ffff"));
        assert!(looked_at(&dir, &store).unwrap_err().contains("no directory"));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(looked_at(&dir, &store).unwrap_err().contains("holds no mark"));
        std::fs::write(dir.join(".caiman-store"), "another").unwrap();
        assert!(looked_at(&dir, &store).unwrap_err().contains("something else is mounted"));
        std::fs::write(dir.join(".caiman-store"), "the-mark\n").unwrap();
        assert_eq!(looked_at(&dir, &store).unwrap(), dir);
        // Nothing outside the stores' own directory is ever unmounted or removed.
        assert!(unmount(&dir).unwrap_err().contains("not a store this node mounted"));
        assert!(dir.exists());
        assert!(unmount(&root()).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_command_that_does_not_come_back_is_given_up_on() {
        let mut forever = std::process::Command::new("sleep");
        forever.arg("30");
        let began = std::time::Instant::now();
        assert!(run_for(forever, Duration::from_millis(300)).unwrap_err().contains("no answer"));
        assert!(began.elapsed() < Duration::from_secs(5));
        assert_eq!(run_for(std::process::Command::new("true"), Duration::from_secs(5)), Ok(()));
        let mut fails = std::process::Command::new("sh");
        fails.args(["-c", "echo why >&2; exit 3"]);
        assert_eq!(run_for(fails, Duration::from_secs(5)), Err("why".to_string()));
        assert!(run_for(std::process::Command::new("/no/such/program"), Duration::from_secs(1)).unwrap_err().contains("could not be run"));
    }

    #[test]
    fn what_is_said_of_a_store_changes_with_its_room_by_the_gib() {
        let at = |free: u64| json!({ "shared": { "available": true, "totalBytes": 100u64 << 30, "freeBytes": free } });
        assert_eq!(coarse(&at((5 << 30) + 1)), coarse(&at((5 << 30) + 999)));
        assert_ne!(coarse(&at(5 << 30)), coarse(&at(6 << 30)));
        assert_ne!(coarse(&at(5 << 30)), coarse(&json!({ "shared": { "available": false, "reason": "x" } })));
    }
}
