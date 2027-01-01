//! Backups: a machine kept whole outside the stores it lives on, and
//! made again from what was kept.
//!
//! They go to a store of backups: a directory an NFS server exports,
//! which is not a store of machines, entered once under
//! `backup/store/<id>` and mounted by every member by itself at
//! `/var/lib/caiman/backups/<id>`. What such a directory holds, and how a
//! disk goes into it, is in [`crate::backup_repo`]. A node that is in no
//! cluster keeps its entries in its own file, and backs up the same.
//!
//! A backup is taken by the node that has the machine. Of a stopped one,
//! its disks as they are, files or volumes on a LUN. Of a running one,
//! where its store shares blocks between files, copies of its disks made
//! at one moment while its monitor held it stopped: see [`at_a_moment`].
//! It can be listed, read again and restored by any member, since all of
//! them mount the store. A restore makes a new machine, which starts as
//! any new machine does, and the one the backup was taken of is not
//! touched; or, asked to, it puts the disks of that one back as the
//! backup has them: see [`over_to_the_end`].
//!
//! What is going on is listed with how far it has gone, and can be
//! called off, from any member: see [`going`] and [`call_off`].
//!
//! Not here yet: plans that take backups by themselves, giving back the
//! room of backups that were deleted (their pieces stay until then), and
//! a restore to a store on a LUN.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use axum::extract::{Path as UrlPath, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::alerts::{keep, kept};
use crate::backup_repo::{Backup, Going, Of, Repo, Source, There};
use crate::backup_vault::{self, Far, VaultAt};
use crate::events::{note, Level};
use crate::registry::{self, Refusal};
use crate::vm::runner::{CloneDisk, CreateVmRequest};
use crate::vm::state::VmState;

const KEY: &str = "backup/store/";
const LOOK_LIMIT: Duration = Duration::from_secs(8);

/// One store of backups.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// `bs-1a2b3c4d`.
    pub id: String,
    pub name: String,
    pub server: String,
    pub export: String,
    pub options: String,
    /// What its directory must hold for a member to use it.
    pub mark: String,
    pub created_at: DateTime<Utc>,
    /// The key its pieces are sealed with, when it is encrypted: so from
    /// its first day, and for good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// A vault, on a machine of its own, and not a directory every node
    /// mounts: `server`, `export` and `options` say nothing then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<VaultAt>,
    /// The tenants whose backups may be taken to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
}

impl Entry {
    fn source(&self) -> String {
        match &self.vault {
            Some(vault) => format!("the vault at {}", vault.url),
            None => format!("{}:{}", self.server, self.export),
        }
    }
}

/// The vaults this node has a way to: one for each store, kept for as
/// long as the store is entered as it was.
static FAR: Mutex<BTreeMap<String, (VaultAt, Arc<Far>)>> = Mutex::new(BTreeMap::new());

fn far_of(entry: &Entry, at: &VaultAt) -> Result<Arc<Far>> {
    if let Some((was, far)) = FAR.lock().unwrap().get(&entry.id) {
        if was == at {
            return Ok(far.clone());
        }
    }
    let far = Far::to(at)?;
    FAR.lock().unwrap().insert(entry.id.clone(), (at.clone(), far.clone()));
    Ok(far)
}

/// How often a node asks a vault what it holds.
const FAR_EVERY: Duration = Duration::from_secs(20);

/// Where the stores of backups are mounted.
fn root() -> PathBuf {
    std::env::var_os("CAIMAN_BACKUPS_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/backups"))
}

fn dir_of(id: &str) -> PathBuf {
    root().join(id)
}

/// Whether the store called or known as `store` is encrypted.
pub async fn is_encrypted(store: &str) -> bool {
    entered().await.iter().any(|s| (s.id == store || s.name == store) && s.key.is_some())
}

/// Every store of backups, the oldest first.
/// Whether the store of this id is a vault.
pub async fn is_a_vault(id: &str) -> bool {
    entered().await.iter().any(|s| s.id == id && s.vault.is_some())
}

pub async fn entered() -> Vec<Entry> {
    let mut all: Vec<Entry> = kept(KEY).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect();
    all.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    all
}

/// The one asked for by its name or its id; the only one when none is
/// asked for.
async fn called(asked: Option<&str>) -> Result<Entry> {
    let all = entered().await;
    let invalid = |why: String| -> anyhow::Error { Refusal::Invalid(why).into() };
    let names = || all.iter().map(|s| s.name.clone()).collect::<Vec<_>>().join(", ");
    match asked.map(str::trim).filter(|a| !a.is_empty()) {
        Some(asked) => all.iter().find(|s| s.id == asked).or_else(|| all.iter().find(|s| s.name == asked)).cloned().ok_or_else(|| match all.is_empty() {
            true => invalid(format!("there is no store of backups called {asked}: none has been added yet (caimanos backup store add)")),
            false => invalid(format!("there is no store of backups called {asked}; there are {}", names())),
        }),
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(invalid("there is no store of backups yet: add one first (caimanos backup store add NAME --nfs SERVER:/EXPORT)".into())),
        None => Err(invalid(format!("there are {} stores of backups; say which one: {}", all.len(), names()))),
    }
}

/// The stores of backups there are: (id, name).
pub(crate) async fn stores_named() -> Vec<(String, String)> {
    entered().await.into_iter().map(|s| (s.id, s.name)).collect()
}

// ---- whose a backup is ----------------------------------------------------------------

/// Whether whoever asks may see it: within a tenant, only what is the
/// tenant's; the provider, all of it.
fn theirs(backup: &Backup) -> bool {
    match crate::tenants::within() {
        Some(tenant) => backup.tenant.as_deref() == Some(tenant.as_str()),
        None => true,
    }
}

/// The store a backup asked within a tenant goes to: one the tenant was
/// let on, the only one when none is named.
async fn let_on(tenant: &str, asked: Option<&str>) -> Result<Entry> {
    let open: Vec<Entry> = entered().await.into_iter().filter(|s| s.vault.is_none() && s.allowed.iter().any(|t| t == tenant)).collect();
    let invalid = |why: String| -> anyhow::Error { Refusal::Invalid(why).into() };
    let names = || open.iter().map(|s| s.name.clone()).collect::<Vec<_>>().join(", ");
    match asked.map(str::trim).filter(|a| !a.is_empty()) {
        Some(asked) => open.iter().find(|s| s.name == asked).cloned().ok_or_else(|| match open.is_empty() {
            true => invalid(format!("the tenant {tenant} has no store of backups: the provider lets it on one (caimanos tenant backups allow {tenant} STORE)")),
            false => invalid(format!("there is no store of backups called {asked}; there are {}", names())),
        }),
        None if open.len() == 1 => Ok(open[0].clone()),
        None if open.is_empty() => Err(invalid(format!("the tenant {tenant} has no store of backups: the provider lets it on one (caimanos tenant backups allow {tenant} STORE)"))),
        None => Err(invalid(format!("there are {} stores of backups; say which one: {}", open.len(), names()))),
    }
}

/// How many backups each tenant has, and what they added to the stores
/// when they were taken: what counts against what a tenant may keep. A
/// copy of a backup in a second store is the provider's doing and is
/// not counted. Read from the stores, and remembered for a moment.
/// For each tenant: how many backups, and the bytes they added.
type Kept = std::collections::HashMap<String, (u64, u64)>;
static LAST: Mutex<Option<(std::time::Instant, Kept)>> = Mutex::new(None);

pub async fn of_tenants() -> std::collections::HashMap<String, (u64, u64)> {
    if let Some((at, all)) = LAST.lock().unwrap().as_ref() {
        if at.elapsed() < Duration::from_secs(20) {
            return all.clone();
        }
    }
    let mut all: std::collections::HashMap<String, (u64, u64)> = Default::default();
    for entry in entered().await {
        let Ok(repo) = ready(&entry).await else { continue };
        let read = tokio::time::timeout(Duration::from_secs(30), tokio::task::spawn_blocking(move || repo.list(None))).await;
        for backup in read.ok().and_then(|r| r.ok()).unwrap_or_default() {
            if let (Some(tenant), None) = (backup.tenant, backup.copied_from) {
                let of = all.entry(tenant).or_default();
                of.0 += 1;
                of.1 += backup.stored_bytes;
            }
        }
    }
    *LAST.lock().unwrap() = Some((std::time::Instant::now(), all.clone()));
    all
}

/// A backup was taken or deleted: what was remembered no longer holds.
fn counted_again() {
    *LAST.lock().unwrap() = None;
}

/// Let a tenant on a store of backups, or no longer. One it still has
/// backups in is not taken from it.
pub async fn allow(store: &str, tenant: &str, yes: bool) -> std::result::Result<Entry, (StatusCode, String)> {
    let mut entry = called(Some(store)).await.map_err(|e| (StatusCode::NOT_FOUND, format!("{e:#}")))?;
    if yes && entry.vault.is_some() {
        return Err((StatusCode::BAD_REQUEST, format!("{} is a vault: a backup is taken to a store of the cluster and copied to the vault from there, which is the provider's to do", entry.name)));
    }
    if !yes {
        if let Ok(repo) = ready(&entry).await {
            let all = tokio::task::spawn_blocking(move || repo.list(None)).await.unwrap_or_default();
            let has = all.iter().filter(|b| b.tenant.as_deref() == Some(tenant)).count();
            if has > 0 {
                return Err((StatusCode::CONFLICT, format!("the tenant {tenant} has {has} backup(s) in the store {}; delete them first", entry.name)));
            }
        }
    }
    let before = entry.allowed.clone();
    entry.allowed.retain(|t| t != tenant);
    if yes {
        entry.allowed.push(tenant.to_string());
        entry.allowed.sort();
    }
    if entry.allowed != before && !keep(&format!("{KEY}{}", entry.id), serde_json::to_value(&entry).ok()).await {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "the store of backups could not be changed: the cluster has no majority right now, or this node's disk refused".into()));
    }
    Ok(entry)
}

const OWNED: &str = "tenants-backups-owned";

/// Once in the life of a cluster, by its leader, when every node knows
/// that a backup has an owner: the backups there were before that, of
/// machines that are a tenant's now, are that tenant's. From then on a
/// backup is of whose its machine was when it was taken.
pub async fn own_what_was_taken(cluster: &caiman_cluster::Cluster) {
    if cluster.get(OWNED).await.is_some() {
        return;
    }
    let of: std::collections::HashMap<String, String> = registry::records(cluster).await.into_iter().filter_map(|r| r.tenant.map(|t| (r.id, t))).collect();
    let mut given = 0;
    for entry in entered().await.into_iter().filter(|s| s.vault.is_none()) {
        // Another round, when a store cannot be read now.
        let Ok(repo) = ready(&entry).await else { return };
        let of = of.clone();
        let done = off(move || {
            let mut given = 0;
            for backup in repo.list(None).into_iter().filter(|b| b.tenant.is_none() && b.sealed.is_none()) {
                if let (Some(tenant), Some((_, dir))) = (of.get(&backup.machine_id), repo.find(&backup.id)) {
                    repo.owned(&dir, tenant)?;
                    given += 1;
                }
            }
            Ok(given)
        })
        .await;
        match done {
            Ok(n) => given += n,
            Err(e) => {
                warn!("backups: the backups in {} could not be given their owner, and it is tried again: {e:#}", entry.name);
                return;
            }
        }
    }
    if cluster.write(caiman_cluster::types::Command::Put { key: OWNED.into(), value: json!(Utc::now()) }).await.is_ok() && given > 0 {
        counted_again();
        note(Level::Info, None, format!("{given} backup(s) taken before backups had an owner are of the tenant their machine is of now."));
    }
}

/// A tenant is removed: no store is open to it any more.
pub async fn forget_tenant(tenant: &str) {
    for mut entry in entered().await.into_iter().filter(|s| s.allowed.iter().any(|t| t == tenant)) {
        entry.allowed.retain(|t| t != tenant);
        let _ = keep(&format!("{KEY}{}", entry.id), serde_json::to_value(&entry).ok()).await;
    }
}

/// Why no more backups are taken of the machines of `tenant`, when it
/// has as much in backups as it may keep.
pub async fn full_for(tenant: &str) -> Option<String> {
    let most = crate::tenants::backups_most(tenant).await?;
    let (_, bytes) = of_tenants().await.get(tenant).copied().unwrap_or_default();
    (bytes >= most << 30).then(|| format!("the tenant {tenant} is not allowed that much (backups: {} kept, of {most} GiB): delete some, or ask for more", size(bytes)))
}

/// The store with this id, if this node may use it now.
pub(crate) async fn repo_of(id: &str) -> Result<Repo> {
    ready(&called(Some(id)).await?).await
}

// ---- mounting ----------------------------------------------------------------------

/// Why the last try at mounting each store failed.
static FAILED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// What is being mounted or unmounted right now: one try at a time for
/// each, as a server that stopped answering holds a try as long as it likes.
static TRYING: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());
static NEWS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

fn mount(entry: &Entry) -> std::result::Result<(), String> {
    let dir = dir_of(&entry.id);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Err(match crate::stores::in_the_mount_table(&dir) {
            true => format!("it is mounted at {} and the server refuses or does not answer: {e}", dir.display()),
            false => format!("{} cannot be made: {e}", dir.display()),
        });
    }
    if !crate::stores::must_be_mounted() || crate::stores::is_mounted(&dir) {
        return Ok(());
    }
    let options = seeing_what_comes_back(crate::stores::options_for(&entry.options)?);
    let mut command = std::process::Command::new("mount");
    command.args(["-t", "nfs", "-o", &options, "--", &entry.source()]).arg(&dir);
    crate::stores::run_for(command, Duration::from_secs(45))
}

/// A node that looked for a piece and did not find it must not go on saying
/// so from memory once the piece is there, written by another node or put
/// back on the server by hand: only what was found is remembered, unless
/// whoever added the store said otherwise.
fn seeing_what_comes_back(options: String) -> String {
    match options.split(',').any(|o| o == "noac" || o.starts_with("lookupcache")) {
        true => options,
        false => format!("lookupcache=positive,{options}"),
    }
}

fn unmount(dir: &Path) -> std::result::Result<(), String> {
    if !dir.starts_with(root()) || dir == root() {
        return Err(format!("{} is not a store of backups this node mounted", dir.display()));
    }
    // The table of mounts is asked too: a store whose server no longer
    // answers for it cannot be looked at, and is mounted all the same.
    if crate::stores::is_mounted(dir) || crate::stores::in_the_mount_table(dir) {
        let mut command = std::process::Command::new("umount");
        command.arg("--").arg(dir);
        if let Err(why) = crate::stores::run_for(command, Duration::from_secs(45)) {
            // Nothing of ours is open in a store that is entered no longer:
            // what the server will not let go of is let go of here.
            let mut command = std::process::Command::new("umount");
            command.arg("-f").arg("-l").arg("--").arg(dir);
            crate::stores::run_for(command, Duration::from_secs(45)).map_err(|then| format!("{why}; and forced: {then}"))?;
        }
    } else if crate::stores::must_be_mounted() {
        // Nothing is mounted: only an empty directory goes.
        return std::fs::remove_dir(dir).map_err(|e| format!("{} could not be removed: {e}", dir.display()));
    } else {
        // Tried out with no server: the directory was the store itself,
        // and is left as a server's export would be.
        return Ok(());
    }
    std::fs::remove_dir(dir).map_err(|e| format!("{} was unmounted and could not be removed: {e}", dir.display()))
}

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

/// Mount what is entered and not mounted, unmount what is entered no longer.
async fn round() {
    let all = entered().await;
    let known: Vec<String> = all.iter().map(|s| s.id.clone()).collect();
    // What this node kept of a vault that is entered no longer goes: it
    // is a copy of lists, and the vault has its own.
    FAR.lock().unwrap().retain(|id, _| known.contains(id));
    for kept in std::fs::read_dir(backup_vault::root()).into_iter().flatten().flatten() {
        if !known.contains(&kept.file_name().to_string_lossy().into_owned()) {
            let _ = std::fs::remove_dir_all(kept.path());
        }
    }
    for entry in all.into_iter().filter(|s| s.vault.is_none()) {
        let id = entry.id.clone();
        try_for(&id, move || {
            let was = FAILED.lock().unwrap().get(&entry.id).cloned();
            match mount(&entry) {
                Ok(()) => {
                    if FAILED.lock().unwrap().remove(&entry.id).is_some() {
                        NEWS.lock().unwrap().push((Level::Info, format!("The store of backups {} ({}) is mounted here now.", entry.name, entry.source())));
                    }
                }
                Err(why) => {
                    if was.as_deref() != Some(why.as_str()) {
                        NEWS.lock().unwrap().push((
                            Level::Error,
                            format!("The store of backups {} ({}) could not be mounted on this node: {why}. It is tried again every half minute; no backup is taken from here meanwhile.", entry.name, entry.source()),
                        ));
                    }
                    FAILED.lock().unwrap().insert(entry.id.clone(), why);
                }
            }
        });
    }
    if crate::stores::must_be_mounted() {
        let left: Vec<String> = std::fs::read_dir(root())
            .map(|dirs| dirs.flatten().map(|d| d.file_name().to_string_lossy().into_owned()).filter(|id| id.starts_with("bs-") && !known.contains(id)).collect())
            .unwrap_or_default();
        for id in left {
            let dir = dir_of(&id);
            try_for(&id.clone(), move || {
                if let Err(why) = unmount(&dir) {
                    warn!("backups: the store {id} is no longer entered and is still here: {why}");
                }
            });
        }
    }
    for (level, text) in std::mem::take(&mut *NEWS.lock().unwrap()) {
        note(level, None, text);
    }
    FAILED.lock().unwrap().retain(|id, _| known.contains(id));
}

/// Runs for the life of the API.
pub async fn run() {
    loop {
        round().await;
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
}

fn looked_at(dir: &Path, entry: &Entry) -> std::result::Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err(format!("there is no directory {}; it is mounted within half a minute of being added", dir.display()));
    }
    if crate::stores::must_be_mounted() && !crate::stores::is_mounted(dir) {
        return Err(match FAILED.lock().unwrap().get(&entry.id) {
            Some(why) => format!("{} could not be mounted at {}: {why}", entry.source(), dir.display()),
            None => format!("{} is not mounted at {} yet", entry.source(), dir.display()),
        });
    }
    match Repo::mark_at(dir) {
        Some(mark) if mark == entry.mark && Repo::key_at(dir) != entry.key => Err(format!("{} does not say it is sealed with the key this store was added with: it was changed", dir.display())),
        Some(mark) if mark == entry.mark => Ok(dir.to_path_buf()),
        Some(_) => Err(format!("{} holds another store of backups than this one: something else is mounted there", dir.display())),
        None => Err(format!("{} does not say it is a store of backups: what is mounted there is not this one", dir.display())),
    }
}

/// What an encrypted store that was begun with the key `id` is used
/// with: the key new backups are sealed with and those before it, if
/// the cluster has that one among them.
async fn sealing_for(id: &str) -> Option<(std::sync::Arc<crate::backup_key::Sealing>, Vec<std::sync::Arc<crate::backup_key::Sealing>>)> {
    let (key, older) = crate::backup_key::ring().await?;
    (key.id == id || older.iter().any(|k| k.id == id)).then_some((key, older))
}

/// The store, if this member may use it now: mounted, and holding the
/// mark it was entered with.
async fn ready(entry: &Entry) -> Result<Repo> {
    if let Some(at) = &entry.vault {
        let far = far_of(entry, at)?;
        let cache = backup_vault::root().join(&entry.id);
        far.sync(&cache, FAR_EVERY).await.map_err(|e| match e.downcast_ref::<Refusal>() {
            Some(_) => e,
            None => anyhow::anyhow!("asking the vault {} what it holds: {e:#}", entry.name),
        })?;
        return match &entry.key {
            None => Ok(Repo::far(cache, far)),
            Some(id) => match sealing_for(id).await {
                Some((key, older)) => Ok(Repo::far(cache, far).sealed_with(key).opening(older)),
                None => Err(Refusal::NotNow(format!("the store of backups {} is encrypted with the key {id}, which this cluster does not have: take it in with `caimanos backup key import FILE`", entry.name)).into()),
            },
        };
    }
    let (dir, looked) = (dir_of(&entry.id), entry.clone());
    let look = tokio::task::spawn_blocking(move || looked_at(&dir, &looked));
    let name = &entry.name;
    match tokio::time::timeout(LOOK_LIMIT, look).await {
        Ok(Ok(Ok(dir))) => match &entry.key {
            None => Ok(Repo::at(dir)),
            Some(id) => match sealing_for(id).await {
                Some((key, older)) => Ok(Repo::at(dir).sealed_with(key).opening(older)),
                None => Err(Refusal::NotNow(format!("the store of backups {name} is encrypted with the key {id}, which this cluster does not have: take it in with `caimanos backup key import FILE`")).into()),
            },
        },
        Ok(Ok(Err(why))) => Err(Refusal::NotNow(format!("the store of backups {name} cannot be used here: {why}")).into()),
        Ok(Err(e)) => Err(anyhow::anyhow!("looking at the store of backups {name}: {e}")),
        Err(_) => Err(Refusal::NotNow(format!("the store of backups {name} cannot be used here: its server did not answer in {} s", LOOK_LIMIT.as_secs())).into()),
    }
}

/// Off the threads that serve requests.
async fn off<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| anyhow::anyhow!("it ended badly: {e}"))?
}

// ---- words -------------------------------------------------------------------------

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn invalid(why: impl Into<String>) -> Response {
    refused(Refusal::Invalid(why.into()).into())
}

fn not_now(why: impl Into<String>) -> Response {
    refused(Refusal::NotNow(why.into()).into())
}

/// "1.5 GiB", "340 MiB".
fn size(bytes: u64) -> String {
    const GIB: f64 = (1u64 << 30) as f64;
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GiB", b as f64 / GIB),
        b if b >= 1 << 20 => format!("{} MiB", b >> 20),
        b => format!("{} KiB", b.div_ceil(1024)),
    }
}

fn shown(backup: &Backup, entry: &Entry) -> Value {
    let mut shown = serde_json::to_value(backup).unwrap_or(json!({}));
    shown["store"] = json!(entry.name);
    shown["storeId"] = json!(entry.id);
    shown["locked"] = json!(backup.locked(Utc::now()).is_some());
    shown["encrypted"] = json!(entry.key.is_some());
    // Sealed with a key the cluster does not have: told of, and not read.
    shown["keyMissing"] = json!(backup.sealed.is_some());
    if let Some(all) = shown.as_object_mut() {
        all.remove("sealed");
    }
    shown
}

// ---- the stores, over HTTP ---------------------------------------------------------

async fn store_shown(entry: &Entry) -> Value {
    let mut shown = json!({
        "id": entry.id, "name": entry.name, "protocol": "nfs", "server": entry.server, "export": entry.export, "options": entry.options,
        "path": dir_of(&entry.id), "createdAt": entry.created_at, "node": crate::alerts::this_node(),
        "encrypted": entry.key.is_some(), "key": entry.key, "allowed": entry.allowed,
    });
    if let Some(at) = &entry.vault {
        // The token is never given back.
        shown["protocol"] = json!("vault");
        shown["url"] = json!(at.url);
        shown["fingerprint"] = json!(at.fingerprint);
        shown["path"] = json!(backup_vault::root().join(&entry.id));
        let asked = async {
            let far = far_of(entry, at)?;
            let hello = far.hello().await?;
            Ok::<_, anyhow::Error>((hello, ready(entry).await?))
        };
        match tokio::time::timeout(Duration::from_secs(25), asked).await {
            Ok(Ok((hello, repo))) => {
                let all = tokio::task::spawn_blocking(move || repo.list(None)).await.unwrap_or_default();
                shown["available"] = json!(true);
                shown["totalBytes"] = hello["totalBytes"].clone();
                shown["freeBytes"] = hello["freeBytes"].clone();
                shown["minLockDays"] = hello["minLockDays"].clone();
                shown["immutable"] = hello["immutable"].clone();
                shown["knownAs"] = hello["cluster"].clone();
                shown["backups"] = json!(all.len());
                shown["machines"] = json!(all.iter().map(|b| b.machine_id.as_str()).collect::<std::collections::BTreeSet<_>>().len());
            }
            Ok(Err(e)) => {
                shown["available"] = json!(false);
                shown["reason"] = json!(format!("{e:#}"));
            }
            Err(_) => {
                shown["available"] = json!(false);
                shown["reason"] = json!("the vault did not answer in 25 s");
            }
        }
        return shown;
    }
    match ready(entry).await {
        Ok(repo) => {
            let counted = tokio::time::timeout(Duration::from_secs(20), tokio::task::spawn_blocking(move || (crate::stores::space(repo.root()), repo.list(None)))).await;
            shown["available"] = json!(true);
            if let Ok(Ok((room, all))) = counted {
                let (total, free) = room.unwrap_or((0, 0));
                shown["totalBytes"] = json!(total);
                shown["freeBytes"] = json!(free);
                shown["backups"] = json!(all.len());
                shown["machines"] = json!(all.iter().map(|b| b.machine_id.as_str()).collect::<std::collections::BTreeSet<_>>().len());
            }
        }
        Err(e) => {
            shown["available"] = json!(false);
            shown["reason"] = json!(format!("{e:#}"));
        }
    }
    shown
}

/// `GET /api/backups/stores`: each as this node has it.
pub async fn stores() -> Response {
    // Within a tenant: the ones it was let on, and only what it needs
    // to name them. Where they are is the provider's.
    if let Some(tenant) = crate::tenants::within() {
        let open: Vec<Value> = entered().await.into_iter().filter(|s| s.allowed.contains(&tenant)).map(|s| json!({ "name": s.name, "encrypted": s.key.is_some(), "available": FAILED.lock().unwrap().get(&s.id).is_none() })).collect();
        return Json(json!({ "stores": open })).into_response();
    }
    let mut all = Vec::new();
    for entry in entered().await {
        all.push(store_shown(&entry).await);
    }
    Json(json!({ "stores": all })).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRequest {
    pub name: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub export: String,
    #[serde(default)]
    pub options: Option<String>,
    /// A vault instead of a directory to mount: its address, the
    /// fingerprint of its certificate and this cluster's token there.
    #[serde(default)]
    pub vault: Option<VaultAt>,
    /// Encrypted: its pieces are sealed with the cluster's key of backups.
    #[serde(default)]
    pub encrypted: bool,
}

/// Enter a vault as a store of backups, once it has answered as one to
/// this cluster's token.
async fn add_vault(name: String, at: VaultAt, key: Option<(std::sync::Arc<crate::backup_key::Sealing>, Vec<std::sync::Arc<crate::backup_key::Sealing>>)>) -> Response {
    let at = VaultAt { url: at.url.trim().trim_end_matches('/').to_string(), fingerprint: at.fingerprint.trim().to_lowercase().replace(':', ""), token: at.token.trim().to_string() };
    if let Some(why) = backup_vault::refused(&at.url, &at.fingerprint) {
        return invalid(why);
    }
    if at.token.is_empty() || at.token.len() > 200 || at.token.contains(char::is_whitespace) {
        return invalid("the token is what `caiman-vault token add CLUSTER` printed on the vault's machine, as it is");
    }
    let all = entered().await;
    if all.iter().any(|s| s.name == name) {
        return invalid(format!("there is a store of backups called {name} already"));
    }
    if let Some(same) = all.iter().find(|s| s.vault.as_ref().is_some_and(|v| v.url == at.url)) {
        return invalid(format!("the vault at {} is the store of backups {} already", at.url, same.name));
    }
    if let Some(cluster) = crate::cluster::current().await {
        if !cluster.status().has_quorum {
            return refused(Refusal::NoMajority.into());
        }
    }
    let hello = match Far::to(&at) {
        Ok(far) => match far.hello().await {
            // A vault is encrypted from its first day, as any store: what
            // it holds of this cluster already says which it is.
            Ok(hello) => far.sealed_with().await.map(|held| (hello, held)),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    };
    let (hello, sealed_with) = match hello {
        Ok(hello) => hello,
        Err(e) => return refused(e.context(format!("the vault at {} was not added as a store of backups", at.url))),
    };
    let wrong = match &key {
        Some(_) if sealed_with.contains(&None) => Some("the vault holds backups of this cluster that are not encrypted: a store is encrypted from its first day, so add it without --encrypted, or give this cluster another name in another vault".to_string()),
        Some((key, older)) => sealed_with.iter().flatten().find(|id| **id != key.id && !older.iter().any(|k| k.id == **id)).map(|id| format!("the vault holds backups of this cluster sealed with the key {id}, which is not a key of this cluster: take that key in first with `caimanos backup key import FILE`")),
        None => sealed_with.iter().flatten().next().map(|_| "the vault holds encrypted backups of this cluster: add it with --encrypted".to_string()),
    };
    if let Some(why) = wrong {
        return invalid(format!("the vault at {} was not added as a store of backups: {why}", at.url));
    }
    let entry = Entry { id: format!("bs-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]), name, server: String::new(), export: String::new(), options: String::new(), mark: String::new(), created_at: Utc::now(), key: key.as_ref().map(|(k, _)| k.id.clone()), vault: Some(at), allowed: Vec::new() };
    if !keep(&format!("{KEY}{}", entry.id), serde_json::to_value(&entry).ok()).await {
        return not_now("the store of backups could not be written down: the cluster has no majority right now, or this node's disk refused");
    }
    info!("backups: {} entered as {} ({})", entry.source(), entry.name, entry.id);
    note(
        Level::Info,
        None,
        format!(
            "The vault at {} was added as the store of backups {}. It knows this cluster as {}, and keeps each backup for {} days at the least. Backups are copied to it; nothing in Caimanos deletes from it.",
            entry.vault.as_ref().map(|v| v.url.as_str()).unwrap_or_default(),
            entry.name,
            hello["cluster"].as_str().unwrap_or("?"),
            hello["minLockDays"]
        ),
    );
    (StatusCode::CREATED, Json(store_shown(&entry).await)).into_response()
}

/// `POST /api/backups/stores`: this member mounts it first, and only a
/// directory that is empty, or was a store of backups before, is entered.
pub async fn add(Json(req): Json<AddRequest>) -> Response {
    let name = req.name.trim().to_string();
    if let Some(why) = crate::volumes::name_refused(&name).map(|w| w.replace("a volume's name", "the name of a store of backups")) {
        return invalid(why);
    }
    let key = match req.encrypted {
        true => {
            if let Some(why) = crate::backup_key::not_ready().await {
                return invalid(format!("{name} was not added as an encrypted store of backups: {why}"));
            }
            crate::backup_key::ring().await
        }
        false => None,
    };
    if let Some(at) = req.vault {
        return add_vault(name, at, key).await;
    }
    let (server, export) = (req.server.trim().to_string(), req.export.trim().trim_end_matches('/').to_string());
    if let Some(why) = crate::stores::server_refused(&server).or_else(|| crate::stores::export_refused(&export)) {
        return invalid(why);
    }
    let options = req.options.as_deref().map(str::trim).filter(|o| !o.is_empty()).unwrap_or(crate::stores::DEFAULT_OPTIONS).to_string();
    if let Err(why) = crate::stores::options_for(&options) {
        return invalid(why);
    }
    let all = entered().await;
    if all.iter().any(|s| s.name == name) {
        return invalid(format!("there is a store of backups called {name} already"));
    }
    if let Some(same) = all.iter().find(|s| s.server == server && s.export == export) {
        return invalid(format!("{server}:{export} is the store of backups {} already", same.name));
    }
    if let Some(cluster) = crate::cluster::current().await {
        if !cluster.status().has_quorum {
            return refused(Refusal::NoMajority.into());
        }
        // Backups beside the disks they are of would be lost with them.
        if let Some(same) = crate::stores::entered(&cluster).await.iter().find(|s| s.server == server && s.export == export) {
            return invalid(format!("{server}:{export} is the store {}, where machines keep their disks: backups go somewhere else, so that losing one does not lose the other", same.name));
        }
    }
    let mut entry = Entry { id: format!("bs-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]), name, server, export, options, mark: String::new(), created_at: Utc::now(), key: key.as_ref().map(|(k, _)| k.id.clone()), vault: None, allowed: Vec::new() };
    let tried = {
        let entry = entry.clone();
        tokio::task::spawn_blocking(move || -> std::result::Result<(String, Option<String>), String> {
            let dir = dir_of(&entry.id);
            let made = mount(&entry).and_then(|()| {
                if dir.join(crate::shared::MARK).exists() {
                    return Err("it is a store where machines keep their disks".to_string());
                }
                // A store that was begun with a key the cluster had before
                // is its own, and stays called by that key.
                let older: Vec<String> = key.iter().flat_map(|(_, older)| older.iter().map(|k| k.id.clone())).collect();
                Repo::begin_knowing(&dir, key.as_ref().map(|(k, _)| &**k), &older).map(|mark| (mark, Repo::key_at(&dir))).map_err(|e| format!("{e:#}"))
            });
            if made.is_err() {
                let _ = unmount(&dir);
            }
            made
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
    };
    (entry.mark, entry.key) = match tried {
        Ok(found) => found,
        Err(why) => return not_now(format!("{} was not added as a store of backups: {why}", entry.source())),
    };
    if all.iter().any(|s| s.vault.is_none() && s.mark == entry.mark) {
        let dir = dir_of(&entry.id);
        let _ = tokio::task::spawn_blocking(move || unmount(&dir)).await;
        return invalid(format!("{} is a store of backups here already, under another name or address", entry.source()));
    }
    if !keep(&format!("{KEY}{}", entry.id), serde_json::to_value(&entry).ok()).await {
        let dir = dir_of(&entry.id);
        let _ = tokio::task::spawn_blocking(move || unmount(&dir)).await;
        return not_now("the store of backups could not be written down: the cluster has no majority right now, or this node's disk refused");
    }
    info!("backups: the store {} ({}) entered as {}", entry.name, entry.source(), entry.id);
    note(Level::Info, None, format!("The store of backups {} ({}) was added. Every node mounts it by itself within half a minute.", entry.name, entry.source()));
    (StatusCode::CREATED, Json(store_shown(&entry).await)).into_response()
}

/// `DELETE /api/backups/stores/:id`: the entry goes and each member
/// unmounts it. What is on the server stays as it is, and the same
/// directory can be added again with its backups.
pub async fn remove(UrlPath(asked): UrlPath<String>) -> Response {
    let entry = match called(Some(&asked)).await {
        Ok(entry) => entry,
        Err(e) => return refused(e),
    };
    if BUSY.lock().unwrap().iter().any(|(_, store)| store == &entry.id) {
        return not_now(format!("a backup is being taken to {} or restored from it on this node right now: wait for it to end", entry.name));
    }
    if !keep(&format!("{KEY}{}", entry.id), None).await {
        return not_now("the store of backups could not be taken off the list: the cluster has no majority right now, or this node's disk refused");
    }
    let what = match entry.vault {
        Some(_) => "The vault keeps what it holds until its day, and it comes back if the vault is added again.",
        None => "Every node unmounts it by itself; the backups on the server stay as they are, and come back if it is added again.",
    };
    note(Level::Info, None, format!("The store of backups {} ({}) was removed. {what}", entry.name, entry.source()));
    Json(json!({ "removed": entry.name, "id": entry.id })).into_response()
}

// ---- taking ------------------------------------------------------------------------

/// What is being backed up or restored on this node, and with which
/// store: a machine's id or a backup's, one thing at a time for each.
static BUSY: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

struct Held(String);

impl Drop for Held {
    fn drop(&mut self) {
        BUSY.lock().unwrap().retain(|(what, _)| what != &self.0);
    }
}

fn hold(what: &str, store: &str) -> Option<Held> {
    let mut busy = BUSY.lock().unwrap();
    if busy.iter().any(|(held, _)| held == what) {
        return None;
    }
    busy.push((what.to_string(), store.to_string()));
    Some(Held(what.to_string()))
}

// ---- what is going on ---------------------------------------------------------------

/// A backup, a restore or a reading again that this node is doing now.
struct Job {
    id: String,
    what: &'static str,
    machine: String,
    backup: Option<String>,
    store: String,
    began: DateTime<Utc>,
    by: Option<String>,
    going: Arc<Going>,
}

static JOBS: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());

/// A job for as long as this is held.
pub(crate) struct Doing(Arc<Job>);

impl Doing {
    pub(crate) fn going(&self) -> Arc<Going> {
        self.0.going.clone()
    }
}

impl Drop for Doing {
    fn drop(&mut self) {
        JOBS.lock().unwrap().retain(|job| job.id != self.0.id);
    }
}

pub(crate) fn begin(what: &'static str, machine: &str, backup: Option<&str>, store: &str) -> Doing {
    let job = Arc::new(Job {
        id: format!("job-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
        what,
        machine: machine.to_string(),
        backup: backup.map(str::to_string),
        store: store.to_string(),
        began: Utc::now(),
        by: crate::events::asking(),
        going: Arc::new(Going::default()),
    });
    JOBS.lock().unwrap().push(job.clone());
    Doing(job)
}

fn going_here() -> Vec<Value> {
    use std::sync::atomic::Ordering::Relaxed;
    let node = crate::alerts::this_node();
    JOBS.lock()
        .unwrap()
        .iter()
        .map(|job| {
            // A reading again counts pieces; the others count bytes.
            let unit = if job.what == "verify" || job.what == "copy" { "pieces" } else { "bytes" };
            json!({
                "id": job.id, "what": job.what, "machine": job.machine, "backup": job.backup, "store": job.store, "node": node,
                "startedAt": job.began, "by": job.by, "done": job.going.done.load(Relaxed), "total": job.going.total.load(Relaxed), "unit": unit,
                "calledOff": job.going.called_off(),
            })
        })
        .collect()
}

fn call_off_here(id: &str) -> Option<Value> {
    let job = JOBS.lock().unwrap().iter().find(|job| job.id == id).cloned()?;
    job.going.call_off();
    Some(json!({ "calledOff": job.id, "what": job.what, "machine": job.machine, "node": crate::alerts::this_node() }))
}

/// The other members, and what is needed to ask them.
async fn others() -> Option<(caiman_cluster::Cluster, String, Vec<caiman_cluster::node::Member>)> {
    let cluster = crate::cluster::current().await?;
    let secret = std::fs::read_to_string(crate::cluster::secret_file()).unwrap_or_default().trim().to_string();
    let members = cluster.status().members.into_iter().filter(|m| m.id != cluster.id()).collect();
    Some((cluster, secret, members))
}

pub async fn going_for_peers(headers: HeaderMap) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(json!({ "running": going_here() })).into_response()
}

/// `GET /api/backups/running`: every backup, restore and reading again
/// that any node is doing now, how far each has gone, and the nodes that
/// did not answer.
pub async fn going() -> Json<Value> {
    let mut all = going_here();
    let mut missing = Vec::new();
    if let Some((cluster, secret, members)) = others().await {
        let asked = futures::future::join_all(members.iter().map(|member| {
            cluster.http().get(format!("{}/cluster/backups/running", cluster.reach(&member.addr))).header(caiman_cluster::node::SECRET_HEADER, &secret).timeout(Duration::from_secs(3)).send()
        }))
        .await;
        for (member, answer) in members.iter().zip(asked) {
            let said = match answer {
                Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
                _ => None,
            };
            match said.and_then(|said| said["running"].as_array().cloned()) {
                Some(theirs) => all.extend(theirs),
                None => missing.push(crate::timing::name_of(&cluster, member.id).await),
            }
        }
    }
    all.sort_by(|a, b| a["startedAt"].as_str().cmp(&b["startedAt"].as_str()));
    Json(json!({ "running": all, "missing": missing }))
}

pub async fn call_off_for_peers(headers: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match call_off_here(&id) {
        Some(said) => Json(said).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `DELETE /api/backups/running/:id`: call it off, on whichever node does
/// it. It stops at its next piece and nothing of it is kept; whoever
/// asked for it is told so.
pub async fn call_off(UrlPath(id): UrlPath<String>) -> Response {
    let said = match call_off_here(&id) {
        Some(said) => Some(said),
        None => match others().await {
            Some((cluster, secret, members)) => {
                let asked = futures::future::join_all(members.iter().map(|member| {
                    cluster
                        .http()
                        .delete(format!("{}/cluster/backups/running/{id}", cluster.reach(&member.addr)))
                        .header(caiman_cluster::node::SECRET_HEADER, &secret)
                        .timeout(Duration::from_secs(5))
                        .send()
                }))
                .await;
                let mut said = None;
                for answer in asked.into_iter().flatten().filter(|r| r.status().is_success()) {
                    said = answer.json::<Value>().await.ok().or(said);
                }
                said
            }
            None => None,
        },
    };
    match said {
        Some(said) => {
            note(Level::Info, None, format!("The {} of {} that {} was doing was called off: nothing of it is kept.", said["what"].as_str().unwrap_or("work"), said["machine"].as_str().unwrap_or("a machine"), said["node"].as_str().unwrap_or("a node")));
            Json(said).into_response()
        }
        None => invalid(format!("nothing called {id} is going on; see what is with: caimanos backup running")),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeRequest {
    /// The store of backups, when there is more than one.
    #[serde(default)]
    pub store: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// The plan that asks, when one does. Only the cluster says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Read every disk whole, whatever its monitor noted as written.
    #[serde(default)]
    pub whole: bool,
}

/// The most backups one node takes at a time: each reads a disk whole.
const AT_A_TIME: usize = 2;

/// `POST /api/vms/:id/backups`: take a backup of the machine now. It
/// answers when the backup is whole, which takes as long as reading
/// every disk of the machine does.
pub async fn take(UrlPath(id): UrlPath<String>, body: Option<Json<TakeRequest>>) -> Response {
    // Which plan a backup is of is not for whoever asks to say.
    let mut req = TakeRequest { plan: None, ..body.map(|Json(b)| b).unwrap_or_default() };
    // Asked within a tenant: to a store the tenant was let on.
    if let Some(tenant) = crate::tenants::within() {
        match let_on(&tenant, req.store.as_deref()).await {
            Ok(entry) => req.store = Some(entry.id),
            Err(e) => return refused(e),
        }
    }
    take_wherever(id, req).await
}

/// Take a backup of a machine on the node that has it.
pub(crate) async fn take_wherever(id: String, req: TakeRequest) -> Response {
    // A tenant that keeps as much as it may is taken no more backups,
    // whoever asks: nothing of what it has is deleted for it.
    if let Some(tenant) = crate::tenants::of_machine(&id).await.flatten() {
        if let Some(why) = full_for(&tenant).await {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": why }))).into_response();
        }
    }
    if let Some(answer) = registry::pass_on_with(&id, "backups", serde_json::to_value(&req).ok()).await {
        return answer;
    }
    take_here(id, req).await
}

pub async fn take_for_peers(headers: HeaderMap, UrlPath(id): UrlPath<String>, Json(req): Json<TakeRequest>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    take_here(id, req).await
}

async fn take_here(id: String, req: TakeRequest) -> Response {
    // To the end, whoever asked or not: a backup cut short when its
    // caller goes away would be work thrown away.
    match crate::events::spawn_for_who_asked(async move { take_to_the_end(&id, req).await }).await {
        Ok(Ok(taken)) => (StatusCode::CREATED, Json(taken)).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("the backup ended badly: {e}") }))).into_response(),
    }
}

/// Why a machine as it is cannot be backed up, if it cannot. `alive` is
/// whether its monitor runs.
fn cannot_be_taken(s: &VmState, suspended: bool, alive: bool) -> Option<String> {
    let name = &s.name;
    if suspended {
        return Some(format!("{name} is suspended: part of what it had is in memory and not on its disks. Start it and shut it down first"));
    }
    let Some(boot) = s.disk_path.as_deref() else {
        return Some(format!("{name} has no disk of its own to back up"));
    };
    if crate::replicated::of_path(boot).is_some() {
        return Some(format!("{name} is on a replicated store, and a machine there is not backed up yet"));
    }
    if let Some(d) = s.disks.iter().find(|d| d.device) {
        return Some(format!("the disk {} of {name} is a device of its node, and only disks that Caimanos made are backed up", d.id));
    }
    if !alive {
        return None;
    }
    if std::iter::once(boot).chain(s.disks.iter().map(|d| d.path.as_str())).any(|p| crate::lvm::of_path(p).is_some()) {
        return Some(format!(
            "{name} is running and has a disk on a store on a LUN, where nothing shares blocks: a copy of it would take as long as the disk is large, with the machine stopped all that time. Shut it down first (caimanos vm stop {name})"
        ));
    }
    if s.disk_bus.is_some() || s.net_model.is_some() || s.nested_virt {
        return Some(format!(
            "{name} is running with an emulated NVMe disk, an e1000 card or virtual machines of its own, and such a machine has not been stopped for a moment and let go on yet: shut it down first (caimanos vm stop {name})"
        ));
    }
    None
}

/// Every disk of a machine: what it calls it and where it is.
fn disks_of(s: &VmState) -> Vec<Source> {
    let mut sources = vec![Source::read_whole("boot", PathBuf::from(s.disk_path.clone().unwrap_or_default()))];
    sources.extend(s.disks.iter().map(|d| Source::read_whole(d.id.clone(), PathBuf::from(&d.path))));
    sources
}

const BACKING_UP: &str = ".backing-up-";

/// A copy of `from` that shares its blocks, or why there is none.
fn shared_copy(from: &Path, to: &Path) -> std::result::Result<(), String> {
    let done = std::process::Command::new("cp").arg("--reflink=always").arg("--").arg(from).arg(to).output().map_err(|e| format!("running cp: {e}"))?;
    if done.status.success() {
        return Ok(());
    }
    let _ = std::fs::remove_file(to);
    Err(String::from_utf8_lossy(&done.stderr).trim().to_string())
}

/// The disks of a running machine as they were at one moment: its monitor
/// stops it, each disk's blocks are shared with a copy beside the first
/// disk, and it goes on. The directory of the copies, the copies, and for
/// how many milliseconds the machine was stopped. The directory is the
/// caller's to remove.
///
/// With the copies made and the machine still stopped, its monitor is
/// asked what it noted as written since the last backup to `store`, and
/// starts noting afresh: nothing is written between the two. `true` when
/// it answered: it is then owed a word on how the backup ended.
async fn at_a_moment(id: &str, s: &VmState, store: &str) -> Result<(PathBuf, Vec<Source>, Option<u128>, bool)> {
    let not_now = |why: String| -> anyhow::Error { Refusal::NotNow(why).into() };
    let disks = disks_of(s);
    let home = disks[0].path.parent().map(Path::to_path_buf).ok_or_else(|| anyhow::anyhow!("the first disk of {} is in no directory", s.name))?;
    let dir = home.join(format!("{BACKING_UP}{}", &uuid::Uuid::new_v4().simple().to_string()[..6]));
    let name = s.name.clone();
    {
        let (home, dir) = (home.clone(), dir.clone());
        off(move || {
            // What a backup that this node did not end left behind.
            for entry in std::fs::read_dir(&home).into_iter().flatten().flatten() {
                if entry.file_name().to_string_lossy().starts_with(BACKING_UP) {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
            std::fs::create_dir(&dir).map_err(|e| anyhow::anyhow!("{} cannot be made: {e}", dir.display()))?;
            let (one, other) = (dir.join(".shares"), dir.join(".shares.b"));
            let shares = std::fs::write(&one, b"caimanos").is_ok() && shared_copy(&one, &other).is_ok();
            let _ = (std::fs::remove_file(&one), std::fs::remove_file(&other));
            if !shares {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(Refusal::NotNow(format!(
                    "{name} is running, and the file system its disks are on does not share blocks between files: a copy would take as long as its disks are large, with the machine stopped all that time. Shut it down first (caimanos vm stop {name})"
                ))
                .into());
            }
            Ok(())
        })
        .await?;
    }
    let gone = |dir: PathBuf| async move {
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
    };
    let paused = s.power_state == "Paused";
    let began = std::time::Instant::now();
    if !paused {
        if let Err(e) = crate::stood::still(id, "a backup", "pause", Duration::from_secs(30)).await {
            // Whether or not it stopped: it is not left stopped for this.
            let _ = crate::stood::go_on(id, Duration::from_secs(30)).await;
            gone(dir).await;
            return Err(e.context(format!("{} could not be stopped for the backup, and goes on as it was", s.name)));
        }
    }
    let copied = {
        let (disks, dir, name) = (disks.clone(), dir.clone(), s.name.clone());
        off(move || {
            let mut copies = Vec::new();
            for disk in &disks {
                // What the monitor wrote through the node's cache.
                std::fs::File::open(&disk.path).and_then(|f| f.sync_all()).map_err(|e| anyhow::anyhow!("putting what was written to {} on the disk: {e}", disk.path.display()))?;
                let to = dir.join(format!("{}.img", disk.id));
                shared_copy(&disk.path, &to).map_err(|why| -> anyhow::Error {
                    Refusal::NotNow(format!(
                        "the disk {} of {name} shares no blocks with a copy beside its first disk ({why}): it is on another store, or on one that cannot. Shut {name} down first (caimanos vm stop {name})",
                        disk.id
                    ))
                    .into()
                })?;
                copies.push(Source::read_whole(disk.id.clone(), to));
            }
            Ok(copies)
        })
        .await
    };
    // A monitor that does not note (one started before it could), or one
    // that is not stopped as it takes, gives nothing: the disks are read
    // whole.
    let mut asked = false;
    let copied = match copied {
        Ok(mut copies) => {
            if let Ok(answer) = crate::vm::runner::order(id, &format!("changed cut {store}"), Duration::from_secs(30)).await {
                asked = true;
                let noted = crate::changed::cut(&answer);
                for (disk, copy) in disks.iter().zip(copies.iter_mut()) {
                    copy.since = noted.iter().find(|(path, _)| Path::new(path) == disk.path).map(|(_, since)| since.clone());
                }
            }
            Ok(copies)
        }
        failed => failed,
    };
    // Whatever came of it, the machine goes on, unless it was paused before.
    if !paused {
        if let Err(e) = crate::stood::go_on(id, Duration::from_secs(30)).await {
            let mut left = s.clone();
            left.power_state = "Paused".to_string();
            let _ = left.update();
            if asked {
                let _ = crate::vm::runner::order(id, &format!("changed back {store}"), Duration::from_secs(30)).await;
            }
            gone(dir).await;
            note(Level::Error, Some((id, &s.name)), format!("Stopped for a backup and could not be let go on: {e}. It is paused: caimanos vm continue {}.", s.name));
            return Err(not_now(format!("the backup was not taken, and {} could not be let go on ({e}). It is paused: caimanos vm continue {}", s.name, s.name)));
        }
    }
    let stopped = (!paused).then(|| began.elapsed().as_millis());
    match copied {
        Ok(copies) => Ok((dir, copies, stopped, asked)),
        Err(e) => {
            gone(dir).await;
            Err(e)
        }
    }
}

async fn take_to_the_end(id: &str, req: TakeRequest) -> Result<Value> {
    crate::on_this_node(id, None).await?;
    let s = VmState::load(id).map_err(|_| Refusal::Invalid(format!("there is no machine {id} on this node")))?;
    let alive = s.is_alive();
    if let Some(why) = cannot_be_taken(&s, crate::vm::runner::is_suspended(id), alive) {
        return Err(Refusal::NotNow(why).into());
    }
    let note_given = req.note.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    if note_given.as_ref().is_some_and(|n| n.chars().count() > 500) {
        return Err(Refusal::Invalid("the note of a backup is at most 500 characters".into()).into());
    }
    let entry = called(req.store.as_deref()).await?;
    if entry.vault.is_some() {
        return Err(Refusal::Invalid(format!("{} is a vault: a backup is taken to a store of the cluster and copied to the vault from there (caimanos backup copy, or --also-to on a plan)", entry.name)).into());
    }
    let repo = ready(&entry).await?;
    let busy = || -> anyhow::Error { Refusal::NotNow(format!("something is being done with {} right now, a backup or a snapshot: wait for it to end", s.name)).into() };
    let _held = hold(id, &entry.id).ok_or_else(busy)?;
    // Nor a snapshot taken, put back or deleted meanwhile.
    if !crate::snapshots_busy().lock().unwrap().insert(id.to_string()) {
        return Err(busy());
    }
    if JOBS.lock().unwrap().iter().filter(|job| job.what == "backup").count() >= AT_A_TIME {
        crate::snapshots_busy().lock().unwrap().remove(id);
        return Err(Refusal::NotNow(format!("this node is taking {AT_A_TIME} backups already, and each reads a disk whole: wait for one to end (caimanos backup running)")).into());
    }
    let job = begin("backup", &s.name, None, &entry.name);
    let taken = take_holding(id, &s, alive, repo, &entry.id, req.whole, note_given, req.plan.clone(), job.going()).await;
    crate::snapshots_busy().lock().unwrap().remove(id);
    drop(job);
    let (backup, stopped) = match taken {
        Ok(taken) => taken,
        Err(e) => {
            if registry::status_of(&e) == StatusCode::INTERNAL_SERVER_ERROR {
                note(Level::Error, Some((id, &s.name)), format!("A backup to the store {} failed, and nothing of it is kept: {e:#}.", entry.name));
            }
            return Err(e);
        }
    };
    let read = match (backup.disks.iter().any(|d| d.since.is_some()), backup.compared) {
        (true, _) => format!(" Only what was written since the backup before was read: {} of {}.", size(backup.read_bytes), size(backup.bytes)),
        (false, Some(pieces)) if backup.missed == 0 => format!(" The disks were read whole, and the {pieces} piece(s) noted as not written were as the backup before has them."),
        _ => String::new(),
    };
    if backup.missed > 0 {
        note(
            Level::Error,
            Some((id, &s.name)),
            format!(
                "The backup {} read the disks whole and found {} piece(s) that were written without being noted. The backup itself is whole. What is noted of {} is not gone by again for the store {}: its backups there read its disks whole. This is a fault of Caimanos: report it.",
                backup.id, backup.missed, s.name, entry.name
            ),
        );
    }
    let how = match (alive, stopped) {
        (false, _) => String::new(),
        (true, Some(ms)) => format!(" It was taken while the machine ran, which was stopped for {ms} ms."),
        (true, None) => " It was taken while the machine was paused, and it still is.".to_string(),
    };
    note(
        Level::Info,
        Some((id, &s.name)),
        format!(
            "Backed up to the store {}: {} disk(s) of {} in all, {} new in the store, in {} s.{read}{how}",
            entry.name,
            backup.disks.len(),
            size(backup.bytes),
            size(backup.stored_bytes),
            backup.seconds.round()
        ),
    );
    counted_again();
    let mut answer = shown(&backup, &entry);
    if let Some(ms) = stopped {
        answer["stoppedMs"] = json!(ms);
    }
    Ok(answer)
}

/// The backup itself, with the machine held: where its disks are read
/// from depends on whether it runs and on what they are.
#[allow(clippy::too_many_arguments)]
async fn take_holding(id: &str, s: &VmState, alive: bool, repo: Repo, store: &str, whole: bool, note_given: Option<String>, plan: Option<String>, going: Arc<Going>) -> Result<(Backup, Option<u128>)> {
    let cluster = crate::cluster::current().await;
    let groups = match &cluster {
        Some(cluster) => registry::record(cluster, id).await.map(|r| r.groups).unwrap_or_default(),
        None => Vec::new(),
    };
    let of = Of {
        machine_id: s.id.clone(),
        machine_name: s.name.clone(),
        cpus: s.cpus,
        mem_mib: s.mem_mib,
        by: crate::events::asking(),
        note: note_given,
        node: Some(crate::alerts::this_node()),
        plan,
        store: store.to_string(),
        whole,
        running: alive,
        machine: json!({ "state": s, "groups": groups }),
        // Of whose the machine is, as this node has it.
        tenant: s.tenant.clone(),
    };
    if alive {
        let (dir, copies, stopped, asked) = at_a_moment(id, s, store).await?;
        let taken = off(move || repo.take(of, &copies, &going)).await;
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
        // The monitor counts from this backup now, or takes back what it
        // gave: a backup that failed loses nothing of what was noted. If
        // it hears neither, it takes the backup as failed.
        if asked {
            let word = match &taken {
                Ok(backup) if !backup.notes_off => format!("changed keep {store} {}", backup.id),
                Ok(_) => format!("changed forget {store}"),
                Err(_) => format!("changed back {store}"),
            };
            let _ = crate::vm::runner::order(id, &word, Duration::from_secs(30)).await;
        }
        return taken.map(|backup| (backup, stopped));
    }
    let mut sources = disks_of(s);
    // What the monitor left noted beside each disk when it shut the
    // machine down. A disk on a LUN has none: it is read whole.
    {
        let store = store.to_string();
        sources = off(move || {
            for source in sources.iter_mut().filter(|d| crate::lvm::of_path(&d.path.to_string_lossy()).is_none()) {
                source.count_from_it = true;
                if let Ok(meta) = std::fs::metadata(&source.path) {
                    source.since = crate::changed::of_stopped(&source.path, meta.len(), &store);
                }
            }
            Ok(sources)
        })
        .await?;
    }
    // A disk on a LUN is a volume no node has active while its machine is
    // stopped: it is here for as long as it is read.
    let volumes: Vec<(String, String)> = sources.iter().filter_map(|d| crate::lvm::of_path(&d.path.to_string_lossy())).collect();
    let active = match (volumes.is_empty(), &cluster) {
        (true, _) => None,
        (false, Some(cluster)) => Some(crate::lvm::activate_all(cluster, &volumes).await?),
        (false, None) => return Err(Refusal::NotNow(format!("{} has a disk on a store on a LUN, and this node is in no cluster", s.name)).into()),
    };
    let taken = off(move || repo.take(of, &sources, &going)).await;
    if let Some(active) = active {
        active.let_go().await;
    }
    taken.map(|backup| (backup, None))
}

// ---- listing, reading again, deleting ----------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// A machine, by its id or by the name it had.
    #[serde(default)]
    pub vm: Option<String>,
    #[serde(default)]
    pub store: Option<String>,
}

/// `GET /api/backups`: every backup in every store this node can read,
/// the newest first, and the stores it could not read.
pub async fn list(Query(q): Query<ListQuery>) -> Response {
    let stores = match q.store.as_deref() {
        Some(asked) => match called(Some(asked)).await {
            Ok(entry) => vec![entry],
            Err(e) => return refused(e),
        },
        None => entered().await,
    };
    let within = crate::tenants::within();
    let (mut all, mut unread) = (Vec::new(), Vec::new());
    for entry in stores {
        match ready(&entry).await {
            Ok(repo) => {
                let read = tokio::time::timeout(Duration::from_secs(60), tokio::task::spawn_blocking(move || repo.list(None))).await;
                match read {
                    Ok(Ok(found)) => all.extend(found.into_iter().filter(theirs).map(|b| (b.taken_at, shown(&b, &entry)))),
                    _ => unread.push(json!({ "store": entry.name, "reason": "its server did not answer in 60 s" })),
                }
            }
            Err(e) => unread.push(json!({ "store": entry.name, "reason": format!("{e:#}") })),
        }
    }
    if let Some(vm) = q.vm.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        all.retain(|(_, b)| b["machineId"] == json!(vm) || b["machineName"] == json!(vm));
    }
    // Within a tenant, only of the stores it was let on, and not why.
    if let Some(tenant) = &within {
        let open: Vec<String> = entered().await.into_iter().filter(|s| s.allowed.iter().any(|t| t == tenant)).map(|s| s.name).collect();
        unread.retain(|u| u["store"].as_str().is_some_and(|name| open.iter().any(|o| o == name)));
        for one in unread.iter_mut() {
            one["reason"] = json!("it cannot be read right now");
        }
    }
    all.sort_by_key(|b| std::cmp::Reverse(b.0));
    Json(json!({ "backups": all.into_iter().map(|(_, b)| b).collect::<Vec<_>>(), "unread": unread })).into_response()
}

/// Which store, where a backup is in more than one.
#[derive(Debug, Default, Deserialize)]
pub struct Where {
    #[serde(default)]
    pub store: Option<String>,
}

/// The backup called `id`: in the store called `store`, or wherever it
/// is. One that is in more than one store is not guessed at.
async fn found(id: &str, store: Option<&str>) -> Result<(Backup, PathBuf, Repo, Entry)> {
    let stores = match store.map(str::trim).filter(|s| !s.is_empty()) {
        Some(asked) => vec![called(Some(asked)).await?],
        None => entered().await,
    };
    let named = store.is_some();
    let (mut unread, mut here) = (Vec::new(), Vec::new());
    for entry in stores {
        match ready(&entry).await {
            Ok(repo) => {
                let (looked, id) = (repo.clone(), id.to_string());
                // One that is another's is not there, for whoever asks.
                if let Some((backup, dir)) = off(move || Ok(looked.find(&id))).await?.filter(|(backup, _)| theirs(backup)) {
                    here.push((backup, dir, repo, entry));
                }
            }
            Err(e) if named => return Err(e),
            Err(_) => unread.push(entry.name),
        }
    }
    if here.len() > 1 {
        let names: Vec<&str> = here.iter().map(|(.., entry)| entry.name.as_str()).collect();
        return Err(Refusal::Invalid(format!("the backup {id} is in the stores {}: say which (--from NAME)", names.join(" and "))).into());
    }
    if let Some(one) = here.pop() {
        return Ok(one);
    }
    Err(match (named, unread.is_empty()) {
        (true, _) => Refusal::Invalid(format!("there is no backup {id} in the store {}; see them with: caimanos backup list", store.unwrap_or_default().trim())).into(),
        (false, true) => Refusal::Invalid(format!("there is no backup {id}; see them with: caimanos backup list")).into(),
        (false, false) => Refusal::NotNow(format!("there is no backup {id} in the stores this node can read, and it cannot read {} now", unread.join(", "))).into(),
    })
}

#[derive(Debug, Deserialize)]
pub struct CopyRequest {
    /// The store it is copied to, by name or id.
    pub to: String,
    /// The store it is copied from, where it is in more than one.
    #[serde(default)]
    pub from: Option<String>,
}

/// `POST /api/backups/:id/copy`: the same backup in another store too.
/// Only the pieces that store does not have are sent. It answers when
/// all of it is there.
pub async fn copy(UrlPath(id): UrlPath<String>, Json(req): Json<CopyRequest>) -> Response {
    let work = crate::events::spawn_for_who_asked(async move { copied(&id, req.from.as_deref(), req.to.trim(), There::default()).await });
    match work.await {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("copying the backup ended badly: {e}") }))).into_response(),
    }
}

/// Copy the backup `id` to the store `to`, on this node, and say so in
/// the events. `given` is what the copy is given there.
pub(crate) async fn copied(id: &str, from: Option<&str>, to: &str, given: There) -> Result<Value> {
    {
        let (backup, dir, repo, entry) = found(id, from).await?;
        let to = called(Some(to)).await?;
        if to.id == entry.id {
            return Err(Refusal::Invalid(format!("the backup {} is in the store {} already: give another store to copy it to", backup.id, entry.name)).into());
        }
        let there = ready(&to).await?;
        let _held = hold(&format!("{}>{}", backup.id, to.id), &to.id)
            .ok_or_else(|| -> anyhow::Error { Refusal::NotNow(format!("the backup {} is being copied to the store {} on this node already: wait for it to end", backup.id, to.name)).into() })?;
        let job = begin("copy", &backup.machine_name, Some(&backup.id), &to.name);
        let going = job.going();
        let (sent, from) = (backup.clone(), entry.name.clone());
        let done = off(move || repo.copy_to(&sent, &dir, &there, &from, &given, &going)).await;
        drop(job);
        let about = (backup.machine_id.as_str(), backup.machine_name.as_str());
        let when = backup.taken_at.format("%Y-%m-%d %H:%M UTC");
        match done {
            Ok((copy, copied)) => {
                note(
                    Level::Info,
                    Some(about),
                    format!("Its backup of {when} in the store {} was copied to the store {}: {} of its {} pieces were sent, {}, in {} s.", entry.name, to.name, copied.sent_chunks, copied.chunks, size(copied.sent_bytes), copied.seconds),
                );
                let mut answer = serde_json::to_value(&copied)?;
                answer["backup"] = shown(&copy, &to);
                answer["from"] = json!(entry.name);
                Ok::<Value, anyhow::Error>(answer)
            }
            Err(e) => {
                if !matches!(e.downcast_ref::<Refusal>(), Some(Refusal::Invalid(_))) {
                    note(Level::Warn, Some(about), format!("Its backup of {when} in the store {} was not copied to the store {}: {e:#}. What had arrived stays, and asking again sends the rest.", entry.name, to.name));
                }
                Err(e)
            }
        }
    }
}

/// `GET /api/backups/:id`.
pub async fn show(UrlPath(id): UrlPath<String>, Query(at): Query<Where>) -> Response {
    match found(&id, at.store.as_deref()).await {
        Ok((backup, _, _, entry)) => Json(shown(&backup, &entry)).into_response(),
        Err(e) => refused(e),
    }
}

/// `POST /api/backups/:id/verify`: read every piece of it again. It
/// answers when all were read.
pub async fn verify(UrlPath(id): UrlPath<String>, Query(at): Query<Where>) -> Response {
    let work = crate::events::spawn_for_who_asked(async move {
        let (backup, dir, repo, entry) = found(&id, at.store.as_deref()).await?;
        let read = backup.clone();
        let job = begin("verify", &backup.machine_name, Some(&backup.id), &entry.name);
        let going = job.going();
        let verified = off(move || repo.verify(&read, &dir, &going)).await?;
        drop(job);
        let about = (backup.machine_id.as_str(), backup.machine_name.as_str());
        let when = backup.taken_at.format("%Y-%m-%d %H:%M UTC");
        if verified.whole() {
            note(Level::Info, Some(about), format!("Its backup of {when} in the store {} was read again and is whole: {} pieces, {}.", entry.name, verified.chunks, size(verified.bytes)));
        } else {
            note(
                Level::Error,
                Some(about),
                format!(
                    "Its backup of {when} ({}) in the store {} is damaged: {} piece(s) missing, {} changed{}. It cannot be restored whole.",
                    backup.id,
                    entry.name,
                    verified.missing_count,
                    verified.damaged_count,
                    if verified.lists_changed.is_empty() { String::new() } else { format!(", and the list of pieces of {} is not the one it was taken with", verified.lists_changed.join(", ")) }
                ),
            );
        }
        let mut answer = serde_json::to_value(&verified)?;
        answer["whole"] = json!(verified.whole());
        answer["backup"] = shown(&backup, &entry);
        Ok::<Value, anyhow::Error>(answer)
    });
    match work.await {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("reading the backup again ended badly: {e}") }))).into_response(),
    }
}

/// `DELETE /api/backups/:id`: out of the list for good. The room its
/// pieces take comes back when the store is cleaned.
pub async fn delete(UrlPath(id): UrlPath<String>, Query(at): Query<Where>) -> Response {
    let (backup, dir, repo, entry) = match found(&id, at.store.as_deref()).await {
        Ok(found) => found,
        Err(e) => return refused(e),
    };
    if backup.protected {
        return not_now(format!("the backup {} is protected, and is not deleted while it is: take that off first (caimanos backup unprotect {})", backup.id, backup.id));
    }
    let Some(_held) = hold(&backup.id, &entry.id) else {
        return not_now(format!("the backup {} is being restored on this node right now: wait for it to end", backup.id));
    };
    if let Err(e) = off(move || repo.delete(&dir)).await {
        return refused(e);
    }
    counted_again();
    note(
        Level::Info,
        Some((&backup.machine_id, &backup.machine_name)),
        format!("Its backup of {} in the store {} was deleted.", backup.taken_at.format("%Y-%m-%d %H:%M UTC"), entry.name),
    );
    Json(json!({ "deleted": backup.id, "machine": backup.machine_name, "store": entry.name })).into_response()
}

#[derive(Debug, Deserialize)]
pub struct ProtectRequest {
    pub protected: bool,
}

/// `PUT /api/backups/:id`: protect a backup, or take that off. A
/// protected one is deleted by no plan and by nobody.
pub async fn protect(UrlPath(id): UrlPath<String>, Query(at): Query<Where>, Json(req): Json<ProtectRequest>) -> Response {
    let (backup, dir, repo, entry) = match found(&id, at.store.as_deref()).await {
        Ok(found) => found,
        Err(e) => return refused(e),
    };
    if let (false, Some(until)) = (req.protected, backup.locked(Utc::now()).filter(|_| backup.protected)) {
        return not_now(format!("the backup {} is locked until {}: it stays protected until then", backup.id, until.format("%Y-%m-%d %H:%M UTC")));
    }
    let changed = match off(move || repo.protect(&dir, req.protected)).await {
        Ok(changed) => changed,
        Err(e) => return refused(e),
    };
    if changed.protected != backup.protected {
        let what = if changed.protected { "is protected now: no plan deletes it, and nobody does until that is taken off" } else { "is protected no longer" };
        note(Level::Info, Some((&backup.machine_id, &backup.machine_name)), format!("Its backup of {} in the store {} {what}.", backup.taken_at.format("%Y-%m-%d %H:%M UTC"), entry.name));
    }
    Json(shown(&changed, &entry)).into_response()
}

#[derive(Debug, Deserialize)]
pub struct LockRequest {
    pub days: u32,
}

/// The most days a lock is asked for at once: ten years.
pub(crate) const LOCK_AT_MOST_DAYS: u32 = 3650;

/// `POST /api/backups/:id/lock`: nobody deletes it from here for that
/// many days from now, whatever their role and whatever a plan keeps. A
/// lock is made longer and never shorter, and there is nothing that
/// takes it off.
pub async fn lock(UrlPath(id): UrlPath<String>, Query(at): Query<Where>, Json(req): Json<LockRequest>) -> Response {
    if req.days == 0 || req.days > LOCK_AT_MOST_DAYS {
        return refused(Refusal::Invalid(format!("a backup is locked for 1 to {LOCK_AT_MOST_DAYS} days")).into());
    }
    let (backup, dir, repo, entry) = match found(&id, at.store.as_deref()).await {
        Ok(found) => found,
        Err(e) => return refused(e),
    };
    let until = Utc::now() + chrono::Duration::days(req.days as i64);
    let changed = match off(move || repo.lock(&dir, until)).await {
        Ok(changed) => changed,
        Err(e) => return refused(e),
    };
    note(
        Level::Info,
        Some((&backup.machine_id, &backup.machine_name)),
        format!(
            "Its backup of {} in the store {} is locked until {}: nobody deletes it from Caimanos before, and that cannot be taken back.",
            backup.taken_at.format("%Y-%m-%d %H:%M UTC"),
            entry.name,
            until.format("%Y-%m-%d %H:%M UTC")
        ),
    );
    Json(shown(&changed, &entry)).into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanRequest {
    /// Only say what would go.
    #[serde(default)]
    pub dry: bool,
    /// Leave alone the pieces newer than this many hours: 24 when not said.
    #[serde(default)]
    pub older_than_hours: Option<f64>,
}

/// `POST /api/backups/stores/:id/clean`: take away the pieces that no
/// backup names any more, which is what gives back the room of the
/// backups that were deleted.
pub async fn clean(UrlPath(asked): UrlPath<String>, body: Option<Json<CleanRequest>>) -> Response {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let hours = req.older_than_hours.unwrap_or(24.0);
    if !(0.0..=24.0 * 365.0).contains(&hours) {
        return invalid("how old a piece must be to go is said in hours, from 0 to a year");
    }
    let entry = match called(Some(&asked)).await {
        Ok(entry) => entry,
        Err(e) => return refused(e),
    };
    let repo = match ready(&entry).await {
        Ok(repo) => repo,
        Err(e) => return refused(e),
    };
    let job = begin("clean", "", None, &entry.name);
    let going = job.going();
    let found = match off(move || repo.clean(Duration::from_secs_f64(hours * 3600.0), req.dry, &going)).await {
        Ok(found) => found,
        Err(e) => return refused(e),
    };
    if !req.dry && (found.pieces > 0 || found.half_made > 0) {
        note(Level::Info, None, format!("The store of backups {} was cleaned: {} piece(s) that no backup names were taken away, {} given back.", entry.name, found.pieces, size(found.bytes)));
    }
    let mut said = serde_json::to_value(&found).unwrap_or(json!({}));
    said["store"] = json!(entry.name);
    Json(said).into_response()
}

// ---- restoring ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRequest {
    /// The name of the machine that is made.
    #[serde(default)]
    pub name: String,
    /// Instead of a new machine: put the disks of the machine the backup
    /// was taken of back as the backup has them.
    #[serde(default)]
    pub over: bool,
    /// With `over`, the one disk that is put back.
    #[serde(default)]
    pub disk: Option<String>,
    /// The store its disks go to; `local` for the node's own disk. As a
    /// new machine when nothing is said.
    #[serde(default)]
    pub storage: Option<String>,
    /// The node that makes it. This one when nothing is said.
    #[serde(default)]
    pub node: Option<String>,
    /// The store of backups it is read from, where the backup is in
    /// more than one.
    #[serde(default)]
    pub from: Option<String>,
}

/// `POST /api/backups/:id/restore`: a new machine, made of what the
/// backup holds, under another name. It starts, as any new machine
/// does. It answers when the machine is made, which takes as long as
/// writing its disks.
pub async fn restore(UrlPath(id): UrlPath<String>, Json(req): Json<RestoreRequest>) -> Response {
    if req.over || req.disk.is_some() {
        return invalid("a backup is put back over the machine it was taken of, all of it or one disk, with POST /api/backups/:id/restore-over, which is the administrator's (caimanos backup restore ID --over)");
    }
    // Where a machine goes is the provider's to say.
    if crate::tenants::own() && (req.node.is_some() || req.storage.is_some()) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "an account of a tenant restores a backup as a new machine with a name: its node and its store are the provider's to say" }))).into_response();
    }
    // Asked within a tenant: a backup of the tenant, looked at here,
    // since the node that restores it is not told who asked.
    if crate::tenants::within().is_some() {
        if let Err(e) = found(&id, req.from.as_deref()).await {
            return refused(e);
        }
    }
    if let Some(node) = req.node.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let Some(cluster) = crate::cluster::current().await else {
            return invalid("this node is in no cluster, so a backup cannot be restored on another one");
        };
        match registry::member_called(&cluster, node).await {
            Ok((member, addr)) if member != cluster.id() => {
                let body = serde_json::to_value(RestoreRequest { node: None, ..req.clone() }).ok();
                return registry::relay(&addr, reqwest::Method::POST, &format!("/cluster/backups/{id}/restore"), body).await;
            }
            Ok(_) => {}
            Err(e) => return refused(e),
        }
    }
    restore_here(id, req).await
}

pub async fn restore_for_peers(headers: HeaderMap, UrlPath(id): UrlPath<String>, Json(req): Json<RestoreRequest>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    restore_here(id, req).await
}

/// `POST /api/backups/:id/restore-over`: put the disks of the machine the
/// backup was taken of back as the backup has them. The administrator's:
/// what those disks hold now is lost.
pub async fn restore_over(UrlPath(id): UrlPath<String>, body: Option<Json<RestoreRequest>>) -> Response {
    let req = RestoreRequest { over: true, ..body.map(|Json(b)| b).unwrap_or_default() };
    if !req.name.trim().is_empty() || req.storage.is_some() || req.node.is_some() {
        return invalid("a backup is put back over the machine it was taken of, where that machine is: a name, a store or a node go with a new machine");
    }
    // Where the machine is: only its node has its disks to hand.
    let machine = match found(&id, req.from.as_deref()).await {
        // Within a tenant, only over a machine that is still the tenant's.
        Ok((backup, ..)) if crate::tenants::within().is_some() && crate::tenants::of_machine(&backup.machine_id).await.flatten() != backup.tenant => {
            return invalid(format!("the machine {} is no longer of the tenant this backup is of: restore it as a new machine", backup.machine_name));
        }
        Ok((backup, ..)) => backup.machine_id,
        Err(e) => return refused(e),
    };
    if let Some(answer) = registry::pass_on_with(&machine, &format!("backups/{id}/over"), serde_json::to_value(&req).ok()).await {
        return answer;
    }
    over_here(id, req).await
}

pub async fn over_for_peers(headers: HeaderMap, UrlPath((_, id)): UrlPath<(String, String)>, Json(req): Json<RestoreRequest>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    over_here(id, req).await
}

async fn over_here(id: String, req: RestoreRequest) -> Response {
    match crate::events::spawn_for_who_asked(async move { over_to_the_end(&id, req).await }).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(e)) => refused(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("the restore ended badly: {e}") }))).into_response(),
    }
}

async fn restore_here(id: String, req: RestoreRequest) -> Response {
    match crate::events::spawn_for_who_asked(async move { restore_to_the_end(&id, req).await }).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(e)) => refused(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("the restore ended badly: {e}") }))).into_response(),
    }
}

/// Where a machine restored to `home` has its disks written first:
/// beside where they will be, so that they are moved and not copied.
fn staging(home: Option<&Path>, backup: &str) -> PathBuf {
    let called = format!(".restoring-{backup}-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
    match home {
        Some(store) => store.join(called),
        // Not among the machines' own directories, each of which is taken
        // for a machine.
        None => VmState::dir("x").parent().and_then(Path::parent).map(|d| d.join("restoring")).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/restoring")).join(called),
    }
}

/// `POST /api/backups/:id/restore` with `over`: the disks of the machine
/// the backup was taken of are put back as the backup has them. The
/// machine is stopped and stays so; its processors, memory and networks
/// stay what they are now. Each disk is written whole beside the one it
/// replaces and takes its place only when every one is written, so a
/// restore that fails or is called off leaves the machine as it was.
async fn over_to_the_end(id: &str, req: RestoreRequest) -> Result<Response> {
    let invalid = |why: String| -> anyhow::Error { Refusal::Invalid(why).into() };
    let not_now = |why: String| -> anyhow::Error { Refusal::NotNow(why).into() };
    let (backup, dir, repo, entry) = found(id, req.from.as_deref()).await?;
    let (vm, name) = (backup.machine_id.clone(), backup.machine_name.clone());
    crate::on_this_node(&vm, None).await?;
    let s = VmState::load(&vm).map_err(|_| invalid(format!("{name}, the machine the backup was taken of, is not there any more: restore it as a new machine, with a name")))?;
    if s.is_alive() {
        return Err(not_now(format!("{} is running: shut it down first (caimanos vm stop {})", s.name, s.name)));
    }
    if crate::vm::runner::is_suspended(&vm) {
        return Err(not_now(format!("{} is suspended, and what it has in memory would not go with the disks of the backup: start it and shut it down first", s.name)));
    }
    let asked = req.disk.as_deref().map(str::trim).filter(|d| !d.is_empty());
    let wanted: Vec<_> = backup.disks.iter().filter(|d| asked.is_none_or(|a| a == d.id)).cloned().collect();
    if wanted.is_empty() {
        return Err(invalid(format!("the backup {} has no disk {}; it has {}", backup.id, asked.unwrap_or(""), backup.disks.iter().map(|d| d.id.as_str()).collect::<Vec<_>>().join(", "))));
    }
    let mut targets = Vec::new();
    for disk in &wanted {
        let now = match disk.id.as_str() {
            "boot" => s.disk_path.clone(),
            other => s.disks.iter().find(|d| d.id == other).filter(|d| !d.device).map(|d| d.path.clone()),
        };
        let Some(path) = now else {
            return Err(not_now(format!("{} has no disk {} of its own now, and the backup has one: restore it as a new machine, with a name", s.name, disk.id)));
        };
        if crate::lvm::of_path(&path).is_some() {
            return Err(not_now(format!("the disk {} of {} is on a store on a LUN now, and a backup is not put back over one yet: restore it as a new machine, with a name", disk.id, s.name)));
        }
        targets.push((disk.clone(), PathBuf::from(path)));
    }
    let busy = || -> anyhow::Error { Refusal::NotNow(format!("something is being done with {} right now, a backup or a snapshot: wait for it to end", s.name)).into() };
    let _held = hold(&vm, &entry.id).ok_or_else(busy)?;
    if !crate::snapshots_busy().lock().unwrap().insert(vm.clone()) {
        return Err(busy());
    }
    let job = begin("restore", &s.name, Some(&backup.id), &entry.name);
    let going = job.going();
    let written = {
        let (backup, machine) = (backup.clone(), s.name.clone());
        off(move || put_back(&repo, &backup, &dir, &machine, &targets, &going))
    }
    .await;
    crate::snapshots_busy().lock().unwrap().remove(&vm);
    drop(job);
    let written = match written {
        Ok(written) => written,
        Err(e) => return Err(e),
    };
    let ids: Vec<&str> = wanted.iter().map(|d| d.id.as_str()).collect();
    note(
        Level::Info,
        Some((&vm, &s.name)),
        format!(
            "Its disk(s) {} were put back as its backup of {} in the store {} has them: {} written. It is stopped, and what those disks held since is gone.",
            ids.join(", "),
            backup.taken_at.format("%Y-%m-%d %H:%M UTC"),
            entry.name,
            size(written)
        ),
    );
    Ok(Json(json!({ "restoredOver": s.name, "machineId": vm, "backup": backup.id, "disks": ids, "writtenBytes": written })).into_response())
}

/// Write each disk of `targets` out beside the one it replaces, and when
/// all are written give each its place. What was written.
fn put_back(repo: &Repo, backup: &Backup, dir: &Path, machine: &str, targets: &[(crate::backup_repo::KeptDisk, PathBuf)], going: &Going) -> Result<u64> {
    use std::os::unix::io::AsRawFd;
    let mut held = Vec::new();
    for (disk, path) in targets {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|e| anyhow::anyhow!("opening the disk {} of {machine} ({}): {e}", disk.id, path.display()))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(Refusal::NotNow(format!("the disk {} of {machine} is in use: its machine is running, or something else is being done with it", disk.id)).into());
        }
        let now = file.metadata()?.len();
        if now != disk.bytes {
            return Err(Refusal::NotNow(format!(
                "the disk {} of {machine} was {} when the backup was taken and is {} now: restore the backup as a new machine, with a name",
                disk.id,
                size(disk.bytes),
                size(now)
            ))
            .into());
        }
        held.push(file);
        going.more(disk.bytes);
    }
    // Both are there for a moment: what the backup holds must fit.
    for (disk, path) in targets {
        let needed = (disk.chunks * crate::backup_repo::CHUNK).min(disk.bytes);
        if let Some((_, free)) = path.parent().and_then(crate::stores::space) {
            if free < needed {
                return Err(Refusal::NotNow(format!("the disk {} of the backup holds up to {} and there is room for {} where it goes", disk.id, size(needed), size(free))).into());
            }
        }
    }
    let beside = |path: &Path| path.with_file_name(format!(".{}.restoring-{}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), backup.id));
    let clear = || {
        for (_, path) in targets {
            let _ = std::fs::remove_file(beside(path));
        }
    };
    clear();
    let mut written = 0;
    for (disk, path) in targets {
        match repo.restore_disk(backup, dir, &disk.id, &beside(path), going) {
            Ok(bytes) => written += bytes,
            Err(e) => {
                clear();
                return Err(e);
            }
        }
    }
    for (n, (disk, path)) in targets.iter().enumerate() {
        // Whatever was noted as written since a backup was of the disk
        // that is about to go.
        crate::changed::forget(path);
        if let Err(e) = std::fs::rename(beside(path), path) {
            clear();
            anyhow::bail!(
                "the disk {} could not take its place ({e}): {} of the {} disks of {machine} are as the backup has them and the others as they were",
                disk.id,
                n,
                targets.len()
            );
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::File::open(parent).and_then(|d| d.sync_all());
        }
    }
    Ok(written)
}

async fn restore_to_the_end(id: &str, req: RestoreRequest) -> Result<Response> {
    let invalid = |why: String| -> anyhow::Error { Refusal::Invalid(why).into() };
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(invalid("a restored machine is given a name: the one the backup was taken of is not touched".into()));
    }
    let (backup, dir, repo, entry) = found(id, req.from.as_deref()).await?;
    let _held = hold(&backup.id, &entry.id).ok_or_else(|| -> anyhow::Error { Refusal::NotNow(format!("the backup {} is being restored on this node already: wait for it to end", backup.id)).into() })?;
    let machine = {
        let (repo, dir) = (repo.clone(), dir.clone());
        off(move || repo.machine_of(&dir)).await?
    };
    let was: VmState = serde_json::from_value(machine["state"].clone()).map_err(|e| anyhow::anyhow!("the backup does not say what its machine was made of in a way this version reads: {e}"))?;
    let groups: Vec<String> = serde_json::from_value(machine["groups"].clone()).unwrap_or_default();
    if backup.disks.first().map(|d| d.id.as_str()) != Some("boot") {
        return Err(anyhow::anyhow!("the backup has no disk to start a machine from"));
    }
    // Where it goes, asked the way a new machine's place is.
    let home = crate::shared::home_for_new(req.storage.as_deref(), false).await?;
    if home.as_deref().and_then(crate::lvm::store_of_home).is_some() {
        return Err(Refusal::NotNow("a backup is not restored to a store on a LUN yet: name a store of files, or local".into()).into());
    }
    let storage = match (&home, req.storage.as_deref().map(str::trim).filter(|s| !s.is_empty())) {
        (None, _) => "local".to_string(),
        (Some(_), Some(asked)) => asked.to_string(),
        (Some(_), None) => crate::stores::DEFAULT.to_string(),
    };
    let stage = staging(home.as_deref(), &backup.id);
    let job = begin("restore", &name, Some(&backup.id), &entry.name);
    let written = {
        let (repo, backup, dir, stage, going) = (repo.clone(), backup.clone(), dir.clone(), stage.clone(), job.going());
        off(move || {
            going.more(backup.disks.iter().map(|d| d.bytes).sum());
            std::fs::create_dir_all(&stage).map_err(|e| anyhow::anyhow!("{} cannot be made: {e}", stage.display()))?;
            // What the disks hold must fit before any of it is written.
            let needed: u64 = backup.disks.iter().map(|d| (d.chunks * crate::backup_repo::CHUNK).min(d.bytes)).sum();
            if let Some((_, free)) = crate::stores::space(&stage) {
                if free < needed {
                    return Err(Refusal::NotNow(format!("the disks of the backup hold up to {} and there is room for {} where they would go", size(needed), size(free))).into());
                }
            }
            let mut written = 0;
            for disk in &backup.disks {
                written += repo.restore_disk(&backup, &dir, &disk.id, &stage.join(format!("{}.img", disk.id)), &going)?;
            }
            Ok(written)
        })
        .await
    };
    let cleared = |stage: PathBuf| async move {
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(stage)).await;
    };
    drop(job);
    let written = match written {
        Ok(written) => written,
        Err(e) => {
            cleared(stage).await;
            return Err(e);
        }
    };
    let path_of = |disk: &str| stage.join(format!("{disk}.img")).to_string_lossy().into_owned();
    let clone_disks = backup
        .disks
        .iter()
        .skip(1)
        .map(|d| CloneDisk { source: path_of(&d.id), id: d.id.clone(), bytes: d.bytes, cache: was.disks.iter().find(|x| x.id == d.id).and_then(|x| x.cache.clone()) })
        .collect();
    let mut labels = was.labels.clone();
    labels.insert("caiman.restored-from".into(), backup.id.clone());
    // A backup of a tenant comes back as a machine of that tenant: on
    // a network of its own, the one it was on if that is still there and
    // its first one if not; in the groups it was in that are still its
    // own; and within what the tenant may have.
    let (mut network, mut groups, mut held) = (was.network.clone(), groups, None);
    if let Some(tenant) = backup.tenant.as_deref() {
        if !crate::tenants::is_open(tenant) {
            cleared(stage).await;
            return Err(Refusal::NotNow(format!("the backup is of the tenant {tenant}, which is switched off or is no more: nothing is made in it")).into());
        }
        network = match crate::tenants::network_for(Some(tenant), was.network.as_deref()).await {
            Ok(network) => network,
            Err(_) => match crate::tenants::network_for(Some(tenant), None).await {
                Ok(network) => network,
                Err(why) => {
                    cleared(stage).await;
                    return Err(invalid(why));
                }
            },
        };
        let there: Vec<String> = match crate::cluster::current().await {
            Some(cluster) => crate::firewall::groups(&cluster).await.into_iter().map(|g| g.name).collect(),
            None => Vec::new(),
        };
        groups.retain(|g| crate::firewall::owner_of(g) == Some(tenant) && there.contains(g));
        let ask = crate::tenants::Amount { machines: 1, cpus: backup.cpus as u64, mem_mib: backup.mem_mib, disk_gib: backup.disks.iter().map(|d| d.bytes.div_ceil(1 << 30)).sum(), networks: 0 };
        match crate::tenants::hold(Some(tenant), ask).await {
            Ok(kept) => held = Some(kept),
            Err(no) => {
                cleared(stage).await;
                return Ok(no);
            }
        }
    }
    let request = CreateVmRequest {
        copies: None,
        node: None,
        storage: Some(storage),
        name: name.clone(),
        cpus: Some(backup.cpus),
        mem_mib: Some(backup.mem_mib),
        kernel: Some(was.kernel.clone()),
        initrd: was.initrd.clone(),
        firmware: was.firmware.clone(),
        disk_bus: was.disk_bus.clone(),
        net_model: was.net_model.clone(),
        root_password: None,
        ssh_keys: None,
        disk: None,
        base_image: None,
        uplink: None,
        cmdline: None,
        labels: Some(labels),
        net_mode: was.net_mode.clone(),
        network,
        ip: None,
        more_networks: vec![],
        nested_virt: Some(was.nested_virt),
        display: Some(was.display),
        disk_gib: None,
        clone_of: Some(path_of("boot")),
        clone_disks,
        clone_takes: true,
        groups,
        placed_because: None,
        tenant: backup.tenant.clone(),
        arriving: None,
    };
    let answer = crate::create_here(request).await;
    if let Some(held) = held {
        crate::tenants::let_go(held).await;
    }
    cleared(stage).await;
    if answer.status().is_success() {
        note(
            Level::Info,
            Some((&backup.machine_id, &backup.machine_name)),
            format!("Its backup of {} in the store {} was restored as the new machine {name}, which was started: {} written.", backup.taken_at.format("%Y-%m-%d %H:%M UTC"), entry.name, size(written)),
        );
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks_are_put_back_all_or_none() {
        let root = std::env::temp_dir().join(format!("caiman-backups-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("vm")).unwrap();
        let repo = Repo::at(root.join("store"));
        std::fs::create_dir_all(repo.root()).unwrap();
        Repo::begin(repo.root(), None).unwrap();
        let (boot, data) = (root.join("vm/disk.img"), root.join("vm/disk-1.img"));
        let noise = |seed: u8| -> Vec<u8> { (0..(6u32 << 20)).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8 ^ seed).collect() };
        std::fs::write(&boot, noise(1)).unwrap();
        std::fs::write(&data, noise(2)).unwrap();
        let of = Of { machine_id: "vm-1".into(), machine_name: "web".into(), cpus: 1, mem_mib: 512, by: None, note: None, node: None, plan: None, store: "bs-test".into(), whole: false, running: false, machine: json!({}), tenant: None };
        let sources = [Source::read_whole("boot", boot.clone()), Source::read_whole("disk-1", data.clone())];
        let backup = repo.take(of, &sources, &Going::default()).unwrap();
        let (_, dir) = repo.find(&backup.id).unwrap();
        let targets: Vec<_> = backup.disks.iter().cloned().zip([boot.clone(), data.clone()]).collect();

        // Changed since; called off half way, both stay as they are.
        std::fs::write(&boot, noise(3)).unwrap();
        std::fs::write(&data, noise(4)).unwrap();
        let off = Going::default();
        off.call_off();
        assert!(put_back(&repo, &backup, &dir, "web", &targets, &off).is_err());
        assert_eq!(std::fs::read(&boot).unwrap(), noise(3));
        assert_eq!(std::fs::read(&data).unwrap(), noise(4));
        assert_eq!(std::fs::read_dir(root.join("vm")).unwrap().count(), 2, "nothing is left beside them");

        // One disk alone.
        let going = Going::default();
        assert_eq!(put_back(&repo, &backup, &dir, "web", &targets[1..], &going).unwrap(), 6 << 20);
        assert_eq!(std::fs::read(&boot).unwrap(), noise(3));
        assert_eq!(std::fs::read(&data).unwrap(), noise(2));
        assert_eq!(going.done.load(std::sync::atomic::Ordering::Relaxed), 6 << 20);

        // All of them.
        put_back(&repo, &backup, &dir, "web", &targets, &Going::default()).unwrap();
        assert_eq!(std::fs::read(&boot).unwrap(), noise(1));
        assert_eq!(std::fs::read_dir(root.join("vm")).unwrap().count(), 2);

        // A disk that is not the size it was is not written over.
        std::fs::OpenOptions::new().write(true).open(&boot).unwrap().set_len(8 << 20).unwrap();
        let refused = put_back(&repo, &backup, &dir, "web", &targets, &Going::default()).unwrap_err();
        assert!(refused.to_string().contains("as a new machine"), "{refused}");
        assert_eq!(std::fs::read(&data).unwrap(), noise(2));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_job_is_listed_while_it_goes_and_can_be_called_off() {
        let job = begin("backup", "web", None, "copias");
        let id = job.0.id.clone();
        job.going().more(100);
        let listed = going_here().into_iter().find(|j| j["id"] == json!(id)).unwrap();
        assert_eq!((listed["what"].as_str(), listed["total"].as_u64(), listed["calledOff"].as_bool()), (Some("backup"), Some(100), Some(false)));
        assert!(call_off_here("job-none").is_none());
        assert!(call_off_here(&id).is_some());
        assert!(job.going().called_off());
        drop(job);
        assert!(!going_here().iter().any(|j| j["id"] == json!(id)));
    }

    #[test]
    fn a_piece_that_comes_back_is_seen_unless_the_admin_said_otherwise() {
        assert_eq!(seeing_what_comes_back("nosuid,nodev".into()), "lookupcache=positive,nosuid,nodev");
        assert_eq!(seeing_what_comes_back("lookupcache=all,nosuid,nodev".into()), "lookupcache=all,nosuid,nodev");
        assert_eq!(seeing_what_comes_back("noac,nosuid,nodev".into()), "noac,nosuid,nodev");
    }

    #[test]
    fn sizes_read_as_a_person_says_them() {
        assert_eq!(size(3 << 30), "3.0 GiB");
        assert_eq!(size((3 << 30) + (512 << 20)), "3.5 GiB");
        assert_eq!(size(340 << 20), "340 MiB");
        assert_eq!(size(10), "1 KiB");
    }

    #[test]
    fn one_thing_at_a_time_with_a_machine_or_a_backup() {
        let first = hold("vm-held-1", "bs-1").expect("free");
        assert!(hold("vm-held-1", "bs-1").is_none());
        assert!(hold("vm-held-2", "bs-1").is_some(), "another machine is not in its way, and is let go at once");
        drop(first);
        assert!(hold("vm-held-1", "bs-2").is_some());
    }

    #[test]
    fn a_restored_disk_is_first_written_beside_where_it_goes() {
        let on_a_store = staging(Some(Path::new("/var/lib/caiman/stores/st-1")), "bk-12345678");
        assert!(on_a_store.starts_with("/var/lib/caiman/stores/st-1"));
        assert!(on_a_store.file_name().unwrap().to_string_lossy().starts_with(".restoring-bk-12345678-"));
        let local = staging(None, "bk-12345678");
        assert!(!local.starts_with(VmState::dir("x").parent().unwrap()), "{}", local.display());
    }
}
