//! What the API does with volumes: the routes, and the changes behind them.
//!
//! Who does what: a volume of one node is made and deleted by that node;
//! attaching and detaching are done by the node that has the machine, with
//! the machine stopped. Any node passes a request on to the one it is for,
//! as with machines.

use std::path::{Path as FsPath, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::warn;

use super::backend::{self, Source};
use super::book::Book;
use super::{Kind, Volume};
use crate::events::{note, Level};
use crate::registry::{self, Refusal};
use crate::vm::state::VmState;

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn invalid(why: impl Into<String>) -> Response {
    refused(Refusal::Invalid(why.into()).into())
}

fn not_now(why: impl Into<String>) -> Response {
    refused(Refusal::NotNow(why.into()).into())
}

fn not_found(id: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": format!("there is no volume {id}") }))).into_response()
}

/// Run file work off the threads that serve requests.
async fn off<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.context("the work on the volume ended badly")?
}

/// The address of a member, by its number.
fn addr_of(book: &Book, member: u64) -> Option<String> {
    book.cluster()?.status().members.into_iter().find(|m| m.id == member).map(|m| m.addr)
}

/// A volume of one node that is not this one: that node's address, or why
/// it cannot be reached. None when this node is the one.
fn elsewhere(book: &Book, volume: &Volume) -> Option<std::result::Result<String, Response>> {
    if !volume.backend.of_one_node() || volume.node == book.me() {
        return None;
    }
    let member = volume.node?;
    Some(addr_of(book, member).ok_or_else(|| not_now(format!("{} is on member {member}, which is no longer in the cluster", volume.name))))
}

/// The store a shared volume is on, or is to be made on, when it is to
/// be touched.
async fn store_ready(book: &Book, store: &str) -> Result<()> {
    match book.cluster() {
        Some(cluster) if store == crate::stores::DEFAULT => crate::shared::ready(cluster).await.map(|_| ()).context("this node cannot use the shared store"),
        Some(cluster) => crate::stores::ready(cluster, store).await.map(|_| ()),
        None => Err(Refusal::Invalid("this node is in no cluster, so it has no shared store".into()).into()),
    }
}

async fn shown(book: &Book, volume: &Volume) -> Value {
    let mut v = serde_json::to_value(volume).unwrap_or_default();
    let node = match (book.cluster(), volume.node) {
        (Some(cluster), Some(id)) => Some(registry::node_name(cluster, id).await),
        (None, _) if volume.backend.of_one_node() => sysinfo::System::host_name(),
        _ => None,
    };
    v["nodeName"] = json!(node);
    let machine = match (&volume.attached_to, book.cluster()) {
        (Some(vm), Some(cluster)) => registry::record(cluster, vm).await.map(|r| r.name),
        (Some(vm), None) => VmState::load(vm).ok().map(|s| s.name),
        (None, _) => None,
    };
    v["attachedName"] = json!(machine);
    if matches!(volume.backend, Kind::Shared | Kind::Lun) {
        let store = backend::store_of(&volume.path);
        v["storeName"] = json!(match book.cluster() {
            Some(cluster) => crate::stores::name_of(cluster, &store).await,
            None => store.clone(),
        });
        v["store"] = json!(store);
    }
    // Which nodes keep the copies is the provider's to know.
    if let (Kind::Replicated, Some(cluster), false) = (volume.backend, book.cluster(), crate::tenants::own()) {
        if let Value::Object(more) = crate::replicated::shown_of(cluster, volume, false).await {
            for (key, value) in more {
                v[key] = value;
            }
        }
    }
    v
}

// ---- reading -----------------------------------------------------------------

/// `GET /api/volumes`
pub async fn list() -> Response {
    let book = Book::here().await;
    let mut all = Vec::new();
    let within = crate::tenants::within();
    for volume in book.all().await {
        let whose = crate::tenants::of_volume(&volume).await;
        if within.is_some() && whose != within {
            continue;
        }
        let mut shown = shown(&book, &volume).await;
        shown["tenant"] = json!(whose);
        all.push(shown);
    }
    Json(json!(all)).into_response()
}

/// `GET /api/volumes/:id`
pub async fn get(Path(id): Path<String>) -> Response {
    let book = Book::here().await;
    match book.get(&id).await {
        Some((_, volume)) => {
            let mut v = shown(&book, &volume).await;
            // How each copy stands, asked of the volume's nodes.
            if let (Kind::Replicated, Some(cluster), false) = (volume.backend, book.cluster(), crate::tenants::own()) {
                v["copies"] = crate::replicated::shown_of(cluster, &volume, true).await["copies"].take();
            }
            Json(v).into_response()
        }
        None => not_found(&id),
    }
}

// ---- making --------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRequest {
    pub name: String,
    /// shared, local or device.
    pub backend: String,
    /// A new empty volume of this size: shared and local.
    pub size_gib: Option<u64>,
    /// A block device of the node: device.
    pub device: Option<String>,
    /// "host" or "direct"; as the backend has it when absent.
    pub cache: Option<String>,
    /// For a volume of one node: which. This node when absent.
    pub node: Option<String>,
    /// For a shared volume: the store it is kept on, by name or id. The
    /// hand-mounted one when absent.
    #[serde(default)]
    pub store: Option<String>,
    /// For a volume on a store that is on a LUN: false leaves in it what
    /// the LUN held there. Absent, the volume is zeroed whole.
    #[serde(default)]
    pub erase: Option<bool>,
    /// The tenant it is made for. Set by the node that was asked, from
    /// who asked and never from what they sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    /// For a replicated volume: 2 copies, or 3. Two when absent.
    #[serde(default)]
    pub copies: Option<u8>,
}

/// `POST /api/volumes`
pub async fn create(Json(mut req): Json<CreateRequest>) -> Response {
    req.tenant = crate::tenants::within();
    if req.tenant.as_deref().is_some_and(|tenant| !crate::tenants::is_open(tenant)) {
        return not_now("that tenant is switched off: nothing is made in it");
    }
    // Where a volume is kept is the provider's to say.
    if crate::tenants::own() && (req.node.is_some() || req.device.is_some() || req.backend == "device") {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "an account of a tenant does not name a node or a device of a node for a volume" }))).into_response();
    }
    // Room for it in what the tenant may have, kept until it is made.
    let held = match crate::tenants::hold(req.tenant.as_deref(), crate::tenants::Amount { disk_gib: req.size_gib.unwrap_or(0), ..Default::default() }).await {
        Ok(held) => held,
        Err(no) => return no,
    };
    let answer = create_asked(req).await;
    crate::tenants::let_go(held).await;
    answer
}

async fn create_asked(req: CreateRequest) -> Response {
    let book = Book::here().await;
    let kind = match Kind::parse(&req.backend) {
        Ok(kind) => kind,
        Err(e) => return invalid(e.to_string()),
    };
    if kind == Kind::Replicated {
        return match crate::events::spawn_for_who_asked(async move { create_replicated(&book, req).await }).await {
            Ok(answer) => answer,
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("making the volume: {e}") }))).into_response(),
        };
    }
    match (&req.node, kind.of_one_node(), book.cluster()) {
        (None, _, _) => {}
        (Some(_), false, _) => return invalid("a shared volume is on the store, not on one node: do not name a node"),
        (Some(_), true, None) => return invalid("this node is in no cluster, so a volume cannot be made on another one"),
        (Some(node), true, Some(cluster)) => match registry::member_called(cluster, node).await {
            Err(e) => return refused(e),
            Ok((id, _)) if id == cluster.id() => {}
            Ok((_, addr)) => {
                let mut there = req.clone();
                there.node = None;
                return registry::relay(&addr, reqwest::Method::POST, "/cluster/volumes", serde_json::to_value(there).ok()).await;
            }
        },
    }
    to_the_end(book, req, kind).await
}

/// Make the volume whether or not whoever asked is still there for the
/// answer: zeroing a volume on a LUN takes long, and one left halfway
/// would be a logical volume nobody knows of.
async fn to_the_end(book: Book, req: CreateRequest, kind: Kind) -> Response {
    match crate::events::spawn_for_who_asked(async move { create_here(&book, req, kind).await }).await {
        Ok(answer) => answer,
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("making the volume: {e}") }))).into_response(),
    }
}

/// `POST /cluster/volumes`: make one here, for the member that was asked.
pub async fn create_for_peers(headers: HeaderMap, Json(req): Json<CreateRequest>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let kind = match Kind::parse(&req.backend) {
        Ok(kind) => kind,
        Err(e) => return invalid(e.to_string()),
    };
    to_the_end(Book::here().await, req, kind).await
}

/// A volume of a replicated store: the node asked sees to it, and has
/// each node that is to keep it do its part.
async fn create_replicated(book: &Book, req: CreateRequest) -> Response {
    let Some(cluster) = book.cluster() else {
        return invalid("this node is in no cluster, and a replicated volume is kept on several nodes");
    };
    if let Some(why) = super::name_refused(&req.name) {
        return invalid(why);
    }
    if req.node.is_some() || req.device.is_some() || req.cache.is_some() {
        return invalid("a replicated volume is given by its store and its size: its nodes are chosen among those with a disk in the store, and it is always written past the node's cache");
    }
    let (Some(store), Some(gib)) = (req.store.as_deref(), req.size_gib) else {
        return invalid("a replicated volume is given by store, a replicated store of the cluster, and sizeGib");
    };
    if let Err(e) = book.may_write() {
        return refused(e);
    }
    let volume = match crate::replicated::create(cluster, req.name.clone(), store, gib, req.copies.unwrap_or(2) as usize, req.tenant.clone()).await {
        Ok(volume) => volume,
        Err(e) => return refused(e),
    };
    let mut v = shown(book, &volume).await;
    let copies = crate::replicated::shown_of(cluster, &volume, true).await["copies"].take();
    if !crate::tenants::own() {
        v["copies"] = copies.clone();
    }
    let nodes: Vec<String> = copies.as_array().into_iter().flatten().map(|c| format!("{}{}", c["node"].as_str().unwrap_or("?"), if c["copy"] == json!(true) { "" } else { " (breaks the tie)" })).collect();
    // What a tenant reads of its events names no node.
    match &volume.tenant {
        Some(_) => note(Level::Info, None, format!("Volume {} ({}) made: {} GiB, replicated.", volume.name, volume.id, volume.bytes >> 30)),
        None => note(Level::Info, None, format!("Volume {} ({}) made: {} GiB, replicated on {}.", volume.name, volume.id, volume.bytes >> 30, nodes.join(", "))),
    }
    (StatusCode::CREATED, Json(v)).into_response()
}

async fn create_here(book: &Book, req: CreateRequest, mut kind: Kind) -> Response {
    if kind == Kind::Replicated {
        return invalid("a replicated volume is asked of the member that makes it, not of one of its nodes");
    }
    if let Some(why) = super::name_refused(&req.name) {
        return invalid(why);
    }
    if let Some(cache) = req.cache.as_deref().filter(|c| !matches!(*c, "host" | "direct")) {
        return invalid(format!("cache is host or direct, not {cache}"));
    }
    if let Err(e) = book.may_write() {
        return refused(e);
    }
    let source = match (kind, req.size_gib, req.device.clone()) {
        (Kind::Device, None, Some(device)) => Source::Device(device),
        (Kind::Device, _, _) => return invalid("a device volume is given by device, the path of a block device of the node, and no size"),
        (_, Some(gib), None) => Source::Size(gib),
        (_, _, _) => return invalid(format!("a {} volume is given by sizeGib, and no device", kind.name())),
    };
    let asked_store = req.store.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let erase = req.erase.unwrap_or(true);
    let store = match (kind, asked_store, book.cluster()) {
        (Kind::Shared | Kind::Lun, Some(asked), Some(cluster)) => match crate::stores::id_called(cluster, asked).await {
            Ok(id) => id,
            Err(e) => return refused(e),
        },
        (Kind::Lun, _, _) => return invalid("a volume on a LUN is made on a store of the cluster that is on one: name the store"),
        (Kind::Shared, _, _) => crate::stores::DEFAULT.to_string(),
        (_, Some(_), _) => return invalid(format!("store is where a shared volume is kept; a {} volume is on its node", kind.name())),
        (_, None, _) => String::new(),
    };
    // A shared volume asked for on a store that is on a LUN is a logical
    // volume there, which is another backend.
    let on_a_lun = match book.cluster() {
        Some(cluster) if kind != Kind::Local && kind != Kind::Device => crate::stores::find(cluster, &store).await.is_some_and(|s| s.is_lun()),
        _ => false,
    };
    match (kind, on_a_lun) {
        (Kind::Shared, true) => kind = Kind::Lun,
        (Kind::Lun, false) => return invalid("that store keeps files, not logical volumes: a volume on it is a shared one"),
        _ => {}
    }
    let shared = matches!(kind, Kind::Shared | Kind::Lun);
    if shared {
        if let Err(e) = store_ready(book, &store).await {
            return refused(e);
        }
    }
    if let Source::Device(asked) = &source {
        let me = book.me();
        if let Some(other) = book.all().await.into_iter().find(|v| v.backend == Kind::Device && v.node == me && backend::same_device(&v.path, asked)) {
            return invalid(format!("{asked} is the volume {} already", other.name));
        }
        // A disk given before volumes, and not entered as one yet.
        if let Some(vm) = VmState::list_all().into_iter().find(|s| s.disks.iter().any(|d| d.device && backend::same_device(&d.path, asked))) {
            return invalid(format!("{asked} is a disk of {} already", vm.name));
        }
    }

    if let Source::Size(gib) = &source {
        if let Err(e) = crate::space::may_promise(shared.then_some(store.as_str()), gib.saturating_mul(1 << 30)).await {
            return refused(e);
        }
    }
    let id = super::fresh_id();
    // The volume group of a store on a LUN is changed by one node at a time.
    let held = match (kind, book.cluster()) {
        (Kind::Lun, Some(cluster)) => match crate::lvm::lock(cluster, &store).await {
            Ok(held) => Some(held),
            Err(e) => return refused(e),
        },
        _ => None,
    };
    let made = {
        let (id, store) = (id.clone(), store.clone());
        off(move || {
            match kind {
                Kind::Shared => backend::shared_on(&store),
                Kind::Lun => backend::on_a_lun(&store),
                _ => backend::of(kind),
            }
            .create(&id, source)
        })
        .await
    };
    if let (Some(held), Some(cluster)) = (held, book.cluster()) {
        crate::lvm::unlock(cluster, &store, held).await;
    }
    let made = match made {
        Ok(made) => made,
        Err(e) => return invalid(format!("{e:#}")),
    };
    // A new volume on a LUN holds what a deleted one left there. It is
    // zeroed whole, unless that was asked not to be done.
    if let (Kind::Lun, Some(cluster), true) = (kind, book.cluster(), erase) {
        if let Err(e) = crate::lvm::erase_new(cluster, &store, &id).await {
            let undone = match crate::lvm::lock(cluster, &store).await {
                Ok(held) => {
                    let (store_, id_) = (store.clone(), id.clone());
                    let undone = off(move || crate::lvm::remove(&store_, &id_).map_err(|why| anyhow::anyhow!(why))).await;
                    crate::lvm::unlock(cluster, &store, held).await;
                    undone
                }
                Err(e) => Err(e),
            };
            return match undone {
                Ok(()) => refused(e.context("the volume was not made")),
                Err(why) => refused(e.context(format!("the volume was not made, and its logical volume {id} could not be removed ({why:#})"))),
            };
        }
    }
    let volume = Volume {
        id: id.clone(),
        name: req.name,
        backend: kind,
        node: if kind.of_one_node() { book.me() } else { None },
        path: made.path,
        bytes: made.bytes,
        cache: req.cache,
        serial: id.clone(),
        attached_to: None,
        with_machine: false,
        created_at: chrono::Utc::now(),
        tenant: req.tenant,
    };
    match book.swap(&id, None, Some(&volume)).await {
        Ok(true) => {}
        failed => {
            let undo = volume.clone();
            let _ = off(move || backend::for_volume(&undo).delete(&undo)).await;
            return match failed {
                Err(e) => refused(e.context("the volume could not be written down, and was not made")),
                _ => not_now("a volume with the same id was made meanwhile; try again"),
            };
        }
    }
    let what = match volume.backend {
        Kind::Device => format!("the device {}", volume.path),
        _ => format!("{} GiB, {}", volume.bytes >> 30, volume.backend.name()),
    };
    note(Level::Info, None, format!("Volume {} ({}) made: {what}.", volume.name, volume.id));
    (StatusCode::CREATED, Json(shown(book, &volume).await)).into_response()
}

// ---- deleting ------------------------------------------------------------------

/// `DELETE /api/volumes/:id`: only a volume attached to nothing. A file is
/// deleted with what it holds; a device is forgotten and left as it is.
pub async fn delete(Path(id): Path<String>) -> Response {
    let book = Book::here().await;
    let Some((_, volume)) = book.get(&id).await else { return not_found(&id) };
    if let Some(vm) = &volume.attached_to {
        return not_now(format!("{} is attached to {vm}: detach it first", volume.name));
    }
    // Only the node that has the file can delete it.
    if volume.backend == Kind::Local {
        match elsewhere(&book, &volume) {
            Some(Ok(addr)) => return registry::relay(&addr, reqwest::Method::POST, &format!("/cluster/volumes/{id}/delete"), None).await,
            Some(Err(answer)) => return answer,
            None => {}
        }
    }
    delete_here(&book, &id).await
}

/// `POST /cluster/volumes/:id/delete`
pub async fn delete_for_peers(headers: HeaderMap, Path(id): Path<String>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    delete_here(&Book::here().await, &id).await
}

async fn delete_here(book: &Book, id: &str) -> Response {
    let Some((kept, volume)) = book.get(id).await else { return not_found(id) };
    if let Some(vm) = &volume.attached_to {
        return not_now(format!("{} is attached to {vm}: detach it first", volume.name));
    }
    if volume.backend == Kind::Local && volume.node != book.me() {
        return not_now(format!("{} is a file of another node, and only that node can delete it", volume.name));
    }
    if matches!(volume.backend, Kind::Shared | Kind::Lun) {
        if let Err(e) = store_ready(book, &backend::store_of(&volume.path)).await {
            return refused(e);
        }
    }
    // A logical volume is removed when no node has it active, by a node
    // that holds its store's lock.
    let mut held = None;
    if let (Kind::Lun, Some(cluster), Some((store, lv))) = (volume.backend, book.cluster(), crate::lvm::of_path(&volume.path)) {
        if let Some(node) = crate::lvm::active_on(cluster, &store, &lv).await {
            return not_now(format!(
                "{} is still active on {}, which lets go of it a few seconds after its machine stops; try again",
                volume.name,
                registry::node_name(cluster, node).await
            ));
        }
        held = match crate::lvm::lock(cluster, &store).await {
            Ok(held) => Some((store, held)),
            Err(e) => return refused(e),
        };
    }
    let give_back = |held: Option<(String, Value)>| async {
        if let (Some((store, held)), Some(cluster)) = (held, book.cluster()) {
            crate::lvm::unlock(cluster, &store, held).await;
        }
    };
    // Out of the record first: from here nobody can attach it.
    match book.swap(id, Some(&kept), None).await {
        Ok(true) => {}
        Ok(false) => {
            give_back(held).await;
            return not_now(format!("{} changed meanwhile; try again", volume.name));
        }
        Err(e) => {
            give_back(held).await;
            return refused(e);
        }
    }
    // Each node of a replicated volume takes its part of it down.
    if let (Kind::Replicated, Some(cluster)) = (volume.backend, book.cluster()) {
        crate::replicated::delete(cluster, &volume).await;
    }
    let gone = volume.clone();
    let deleted = off(move || backend::for_volume(&gone).delete(&gone)).await;
    give_back(held).await;
    if let Err(e) = deleted {
        warn!("volumes: {} was forgotten and its file could not be deleted: {e:#}", volume.id);
        return refused(e.context(format!("{} was forgotten, and {} is still there", volume.name, volume.path)));
    }
    note(Level::Info, None, match volume.backend {
        Kind::Device => format!("Volume {} ({}) forgotten; the device {} was left as it is.", volume.name, volume.id, volume.path),
        _ => format!("Volume {} ({}) deleted.", volume.name, volume.id),
    });
    StatusCode::NO_CONTENT.into_response()
}

// ---- attaching and detaching -----------------------------------------------------

/// What is asked of the node that has a machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Ask {
    Attach { volume: String },
    Detach { volume: String },
}

#[derive(Deserialize)]
pub struct AttachRequest {
    /// The machine, by its id.
    pub vm: String,
}

/// `POST /api/volumes/:id/attach`
pub async fn attach(Path(id): Path<String>, Json(req): Json<AttachRequest>) -> Response {
    // A volume goes on a machine of whose it is: the tenant's on the
    // tenant's, the provider's on the provider's.
    let book = Book::here().await;
    let Some((_, volume)) = book.get(&id).await else { return not_found(&id) };
    let whose = crate::tenants::of_volume(&volume).await;
    match crate::tenants::of_machine(&req.vm).await {
        Some(machine) if machine == whose => {}
        Some(_) if crate::tenants::own() => return (StatusCode::NOT_FOUND, Json(json!({ "error": format!("there is no machine {}", req.vm) }))).into_response(),
        Some(machine) => {
            let of = |tenant: &Option<String>| tenant.clone().map(|t| format!("of the tenant {t}")).unwrap_or_else(|| "the provider's".into());
            return invalid(format!("the volume is {} and the machine is {}: a volume goes on a machine of whose it is", of(&whose), of(&machine)));
        }
        // Not in the record, so nobody's that can be told: not yet.
        None => return (StatusCode::NOT_FOUND, Json(json!({ "error": format!("there is no machine {}", req.vm) }))).into_response(),
    }
    asked_of_machine(&req.vm, Ask::Attach { volume: id }).await
}

/// `POST /api/volumes/:id/detach`: from the machine it is attached to.
pub async fn detach(Path(id): Path<String>) -> Response {
    let book = Book::here().await;
    let Some((_, volume)) = book.get(&id).await else { return not_found(&id) };
    let Some(vm) = volume.attached_to else { return not_now(format!("{} is attached to nothing", volume.name)) };
    asked_of_machine(&vm, Ask::Detach { volume: id }).await
}

async fn asked_of_machine(vm: &str, ask: Ask) -> Response {
    if let Some(answer) = registry::pass_on_with(vm, "volumes", serde_json::to_value(&ask).ok()).await {
        return answer;
    }
    machine_here(vm, ask).await
}

/// `POST /cluster/vms/:id/volumes`
pub async fn machine_for_peers(headers: HeaderMap, Path(vm): Path<String>, Json(ask): Json<Ask>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    machine_here(&vm, ask).await
}

async fn machine_here(vm: &str, ask: Ask) -> Response {
    let Ok(mut state) = VmState::load(vm) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": format!("there is no machine {vm}") }))).into_response();
    };
    if let Err(e) = registry::may_change(vm).await {
        return refused(e);
    }
    if state.is_alive() {
        return not_now(format!("{} is running: shut it down first. Volumes are attached and detached with the machine stopped", state.name));
    }
    if crate::vm::runner::is_suspended(vm) {
        return not_now(format!("{} is suspended, and could not go on from where it was with other disks: start it and shut it down first", state.name));
    }
    let book = Book::here().await;
    if let Err(e) = book.may_write() {
        return refused(e);
    }
    match ask {
        Ask::Attach { volume } => attach_here(&book, &mut state, &volume).await,
        Ask::Detach { volume } => detach_here(&book, &mut state, &volume).await,
    }
}

async fn attach_here(book: &Book, state: &mut VmState, id: &str) -> Response {
    let Some((kept, volume)) = book.get(id).await else { return not_found(id) };
    if let Some(other) = &volume.attached_to {
        return not_now(format!("{} is attached to {other} already", volume.name));
    }
    if volume.backend.of_one_node() && volume.node != book.me() {
        return invalid(format!(
            "{} is on another node than {}: a machine is attached volumes of its own node, or shared ones",
            volume.name, state.name
        ));
    }
    if matches!(volume.backend, Kind::Shared | Kind::Lun) {
        if let Err(e) = store_ready(book, &backend::store_of(&volume.path)).await {
            return refused(e);
        }
    }
    // Whether it can be, before anything is written.
    let mut claimed = volume.clone();
    claimed.attached_to = Some(state.id.clone());
    if let Err(e) = super::plug(&mut state.clone(), &claimed, &claimed.path) {
        return invalid(format!("{e:#}"));
    }
    // Claimed in the record: of two machines that want it, one gets it.
    match book.swap(id, Some(&kept), Some(&claimed)).await {
        Ok(true) => {}
        Ok(false) => return not_now(format!("{} changed meanwhile; try again", volume.name)),
        Err(e) => return refused(e),
    }
    let vm = state.id.clone();
    let undo = |why: anyhow::Error| async {
        if let Ok(claimed_value) = serde_json::to_value(&claimed) {
            if !matches!(book.swap(id, Some(&claimed_value), Some(&volume)).await, Ok(true)) {
                warn!("volumes: {id} stays noted as attached to {vm}, which it is not");
            }
        }
        why
    };
    let connected = {
        let v = claimed.clone();
        off(move || backend::for_volume(&v).connect(&v)).await
    };
    let path = match connected {
        Ok(c) => c.path,
        Err(e) => return refused(undo(Refusal::NotNow(format!("{e:#}")).into()).await),
    };
    if let Err(e) = super::plug(state, &claimed, &path) {
        return refused(undo(Refusal::Invalid(format!("{e:#}")).into()).await);
    }
    if let Err(e) = state.save() {
        return refused(undo(e).await);
    }
    if let Err(e) = registry::redefined(state).await {
        return refused(e.context("attached on this node, but the cluster's record of the machine still has the disks as they were"));
    }
    note(Level::Info, Some((&state.id, &state.name)), format!("Attached the volume {} ({}). The guest finds it as {}.", volume.name, volume.id, claimed.serial));
    Json(json!(crate::disks::list(state))).into_response()
}

async fn detach_here(book: &Book, state: &mut VmState, id: &str) -> Response {
    let Some(disk) = state.disks.iter().find(|d| d.volume.as_deref() == Some(id)).cloned() else {
        return not_now(format!("{} has no volume {id} attached", state.name));
    };
    let record = book.get(id).await;
    let Some((_, volume)) = record else {
        return not_now(format!("{id} is attached to {} and is not in the record: it will be entered again in a moment; try then", state.name));
    };
    if volume.backend == Kind::Shared {
        if let Err(e) = store_ready(book, &backend::store_of(&volume.path)).await {
            return refused(e);
        }
    }
    // A disk given before volumes is in a directory of its machine, which
    // goes when the machine does: kept, it moves beside the other volumes.
    let dirs = super::machine_dirs(&state.id, &crate::stores::dir_of(&backend::store_of(state.disk_path.as_deref().unwrap_or(""))));
    let volumes_dir = match volume.backend {
        Kind::Shared => backend::shared_dir_of(&volume.path),
        _ => backend::local_dir(),
    };
    let way_out = super::way_out(&volume, &dirs, &volumes_dir);
    if let Some(to) = way_out.clone() {
        let (from, dir) = (PathBuf::from(&disk.path), volumes_dir.clone());
        let moved = off(move || {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            if to.exists() {
                anyhow::bail!("{} is there already", to.display());
            }
            std::fs::rename(&from, &to).with_context(|| format!("moving {} to {}", from.display(), to.display()))
        })
        .await;
        if let Err(e) = moved {
            return not_now(format!("{} lives in a directory of {}, and could not be moved out of it to be kept: {e:#}", volume.name, state.name));
        }
    }
    let put_back = |way_out: Option<PathBuf>, disk_path: String| async move {
        if let Some(to) = way_out {
            let _ = off(move || std::fs::rename(&to, &disk_path).map_err(anyhow::Error::from)).await;
        }
    };
    if let Err(e) = super::unplug(state, id) {
        put_back(way_out, disk.path.clone()).await;
        return not_now(format!("{e:#}"));
    }
    if let Err(e) = state.save() {
        put_back(way_out, disk.path.clone()).await;
        return refused(e);
    }
    let disconnected = {
        let v = volume.clone();
        off(move || backend::for_volume(&v).disconnect(&v)).await
    };
    if let Err(e) = disconnected {
        warn!("volumes: {id} was detached from {} and its backend could not let go of it: {e:#}", state.id);
    }
    let path = way_out.map(|p| p.to_string_lossy().into_owned());
    if let Err(e) = noted_detached(book, id, path.as_deref()).await {
        warn!("volumes: {id} was detached from {} and the record could not be told: {e:#}", state.id);
    }
    if let Err(e) = registry::redefined(state).await {
        return refused(e.context("detached on this node, but the cluster's record of the machine still has the disks as they were"));
    }
    note(Level::Info, Some((&state.id, &state.name)), format!("Detached the volume {} ({}). It is kept.", volume.name, volume.id));
    Json(json!(crate::disks::list(state))).into_response()
}

/// Write down that a volume is attached to nothing and kept, at `path` if
/// it moved. Read again if someone changed it in between.
async fn noted_detached(book: &Book, id: &str, path: Option<&str>) -> Result<()> {
    for _ in 0..5 {
        let Some((kept, mut volume)) = book.get(id).await else { return Ok(()) };
        volume.attached_to = None;
        volume.with_machine = false;
        if let Some(path) = path {
            volume.path = path.to_string();
        }
        if book.swap(id, Some(&kept), Some(&volume)).await? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("the record of {id} kept changing")
}

// ---- with machines being deleted, and disks given before volumes -------------------

/// Before `state` is deleted: its volumes made apart are detached and kept.
/// The ids of those that go with it, to forget once it is gone.
pub async fn machine_going(state: &VmState) -> Result<Vec<String>> {
    let book = Book::here().await;
    let mut going = Vec::new();
    for disk in &state.disks {
        let Some(id) = &disk.volume else { continue };
        let Some((_, volume)) = book.get(id).await else { continue };
        if volume.with_machine {
            going.push(id.clone());
            continue;
        }
        let dirs = super::machine_dirs(&state.id, &crate::stores::dir_of(&backend::store_of(state.disk_path.as_deref().unwrap_or(""))));
        let volumes_dir = if volume.backend == Kind::Shared { backend::shared_dir_of(&volume.path) } else { backend::local_dir() };
        let mut moved_to = None;
        if let Some(to) = super::way_out(&volume, &dirs, &volumes_dir) {
            let (from, dir, target) = (PathBuf::from(&volume.path), volumes_dir.clone(), to.clone());
            off(move || {
                std::fs::create_dir_all(&dir)?;
                std::fs::rename(&from, &target).map_err(anyhow::Error::from)
            })
            .await
            .with_context(|| format!("{} would go with {}, and could not be moved out of its directory", volume.name, state.name))?;
            moved_to = Some(to.to_string_lossy().into_owned());
        }
        noted_detached(&book, id, moved_to.as_deref()).await?;
        note(Level::Info, None, format!("Volume {} ({}) detached from {}, which is being deleted. It is kept.", volume.name, volume.id, state.name));
    }
    Ok(going)
}

/// After the machine is gone: forget the volumes that went with it. Their
/// files went with its directories; a device is left as it is.
pub async fn machine_gone(going: Vec<String>) {
    let book = Book::here().await;
    for id in going {
        let Some((kept, volume)) = book.get(&id).await else { continue };
        if let Err(e) = book.swap(&id, Some(&kept), None).await {
            warn!("volumes: {id} went with its machine and stays in the record: {e:#}");
            continue;
        }
        // One that was not in a directory of the machine is deleted here;
        // deleting one that went with them does nothing.
        let v = volume.clone();
        if let Err(e) = off(move || backend::for_volume(&v).delete(&v)).await {
            warn!("volumes: {id} went with its machine and its file stays: {e:#}");
        }
    }
}

/// Before a disk is taken away with `vm disk remove`: refused if it is a
/// volume made apart, which that would delete.
pub async fn may_remove_disk(state: &VmState, disk: &str) -> std::result::Result<(), String> {
    let Some(id) = state.disks.iter().find(|d| d.id == disk).and_then(|d| d.volume.clone()) else { return Ok(()) };
    match Book::here().await.get(&id).await {
        Some((_, v)) if !v.with_machine => Err(format!("{disk} is the volume {} ({id}), made apart from {}: detach it with `caimanos volume detach`, and it is kept", v.name, state.name)),
        _ => Ok(()),
    }
}

/// After a disk was taken away with `vm disk remove`: its volume, which
/// went with it, is forgotten.
pub async fn disk_removed(volume: Option<&str>) {
    let Some(id) = volume else { return };
    let book = Book::here().await;
    if let Some((kept, _)) = book.get(id).await {
        if let Err(e) = book.swap(id, Some(&kept), None).await {
            warn!("volumes: {id} was taken away from its machine and stays in the record: {e:#}");
        }
    }
}

/// Whether the node `lost`, which had the machine of `record`, can no
/// longer be writing to any of its volumes: each volume's backend is
/// asked. A disk that is no volume yet is asked as the volume it would be.
pub async fn let_go_by(cluster: &caiman_cluster::Cluster, record: &registry::VmRecord, lost: u64) -> bool {
    let Some(state) = record.definition.clone().and_then(|d| serde_json::from_value::<VmState>(d).ok()) else { return true };
    let book = Book::Cluster(cluster.clone());
    let mut answers = Vec::new();
    for disk in &state.disks {
        let known = match &disk.volume {
            Some(id) => book.get(id).await.map(|(_, v)| v),
            None => None,
        };
        let volume = known.unwrap_or_else(|| super::of_disk(&state, disk, super::kind_of_disk(disk, crate::shared::holds), Some(lost), 0));
        let answer = backend::for_volume(&volume).previous_may_write(&volume, lost);
        if answer != backend::StillWriting::No {
            warn!("volumes: {} of {} may still be written to by member {lost} ({answer:?}): the machine waits", volume.id, record.id);
        }
        answers.push(answer);
    }
    backend::all_let_go(&answers)
}

/// Enter as volumes the disks of `state` given before volumes existed:
/// attached to it, with the serial they have, going with it. True if any
/// disk of `state` was changed; the caller saves it.
pub async fn enter_disks_of(book: &Book, state: &mut VmState) -> bool {
    let mut changed = false;
    for at in 0..state.disks.len() {
        let disk = state.disks[at].clone();
        if disk.volume.is_some() {
            continue;
        }
        let kind = super::kind_of_disk(&disk, crate::shared::holds);
        let bytes = match disk.size_gib {
            Some(gib) => gib << 30,
            None => {
                let (path, device) = (disk.path.clone(), disk.device);
                off(move || Ok(crate::disks::size_of(FsPath::new(&path), device))).await.ok().flatten().unwrap_or(0)
            }
        };
        let mut volume = super::of_disk(state, &disk, kind, book.me(), bytes);
        // Entered already by a pass that stopped before saving the machine.
        let this_one = |v: &Volume| v.attached_to.as_deref() == Some(state.id.as_str()) && v.serial == disk.id && v.path == disk.path;
        let entered = match book.all().await.into_iter().find(|v| this_one(v)) {
            Some(found) => Some(found.id),
            None => {
                // The usual id is taken when a disk of this number was
                // detached and kept, and the machine was given another.
                if book.get(&volume.id).await.is_some() {
                    volume.id = super::fresh_id();
                }
                matches!(book.swap(&volume.id, None, Some(&volume)).await, Ok(true)).then(|| volume.id.clone())
            }
        };
        match entered {
            Some(id) => {
                state.disks[at].volume = Some(id);
                changed = true;
            }
            None => warn!("volumes: disk {} of {} could not be entered as a volume", disk.id, state.id),
        }
    }
    changed
}

/// Runs for the life of the API: enters the disks of this node's machines
/// that were given before volumes existed.
pub async fn run() {
    loop {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let book = Book::here().await;
        if book.may_write().is_err() {
            continue;
        }
        for state in VmState::list_all() {
            if state.disks.iter().all(|d| d.volume.is_some()) {
                continue;
            }
            if let Some(cluster) = book.cluster() {
                // Only this node's, and not one on its way somewhere.
                match registry::record(cluster, &state.id).await {
                    Some(r) if r.owner == cluster.id() && r.moving_to.is_none() => {}
                    _ => continue,
                }
            }
            let mut fresh = state.clone();
            if !enter_disks_of(&book, &mut fresh).await {
                continue;
            }
            // Read again just before writing, and only the volumes changed:
            // what else the node wrote of the machine meanwhile stays.
            let Ok(mut now) = VmState::load(&state.id) else { continue };
            for disk in &mut now.disks {
                if disk.volume.is_none() {
                    disk.volume = fresh.disks.iter().find(|d| d.id == disk.id && d.path == disk.path).and_then(|d| d.volume.clone());
                }
            }
            if let Err(e) = now.save() {
                warn!("volumes: the disks of {} were entered and the machine could not be saved: {e:#}", state.id);
                continue;
            }
            if let Err(e) = registry::redefined(&now).await {
                warn!("volumes: the disks of {} were entered and its record could not be told: {e:#}", state.id);
            }
        }
    }
}
