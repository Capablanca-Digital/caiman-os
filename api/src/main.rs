//! caiman-api v1.3.0 -- REST API (production + Railway demo mode)
//!
//! DEMO_MODE=true  -> in-memory simulation, no KVM required (Railway)
//! DEMO_MODE=false -> real VMs via caiman-vmm (bare metal)
//!
//! Auth: JWT via CAIMAN_JWT_SECRET env var
//!   Public:    GET /health, POST /auth/bootstrap
//!   Protected: POST /auth/token  (admin only), all /api/*

use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use axum::{
    Router,
    routing::{get, post, delete},
    extract::{Path, Json, State, WebSocketUpgrade},
    http::StatusCode,
    response::IntoResponse,
    middleware,
};
use serde_json::{json, Value};
use tower_http::cors::CorsLayer;
use tracing::info;

mod address;
mod audit;
mod alerts;
mod clock;
mod alerts_out;
mod screen;
mod gpu;
mod backup_repo;
mod backup_vault;
mod changed;
mod backup_plans;
mod backup_key;
mod backups;
mod auth;
mod cluster;
mod identity;
mod everywhere;
mod moving;
mod links;
mod passes;
mod dhcp;
mod drain;
mod power;
mod drs;
mod import;
mod vm;
mod node;
mod demo;
mod disks;
mod nics;
mod uplink;
mod rewire;
mod snapshots;
mod snapshots_lun;
mod volumes;
mod space;
mod logs;
mod lvm;
mod pr;
mod san;
mod stood;
mod replicated;
mod stores;
mod events;
mod firewall;
mod images;
mod guard;
mod monitor;
mod networks;
mod overlay;
mod crypt;
mod inner;
mod placement;
mod reach;
mod registry;
mod shared;
mod tenants;
mod timing;
mod capture;
mod limits;
mod mirrors;
mod traffic;
mod usage;
mod usage_history;
mod vmnet;
mod ui;

use demo::state::{DemoStore, SharedDemo};
use vm::state::{VmState, VmStatus};
use vm::runner::{CreateVmRequest, spawn_vm, restart_vm, kill_vm, delete_vm};
use node::metrics::NodeMetrics;

fn is_demo() -> bool {
    std::env::var("DEMO_MODE").map(|v| v == "true" || v == "1").unwrap_or(false)
        || !std::path::Path::new("/dev/kvm").exists()
}

fn err(code: StatusCode, msg: impl ToString) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "error": msg.to_string() })))
}
fn ok(v: impl serde::Serialize) -> Json<Value> {
    Json(serde_json::to_value(v).unwrap_or(json!({})))
}

// - Demo mode handlers -

async fn demo_create_vm(State(store): State<SharedDemo>, Json(req): Json<CreateVmRequest>)
    -> impl IntoResponse
{
    let vm = store.write().unwrap().create_vm(
        req.name.clone(),
        req.cpus.unwrap_or(1),
        req.mem_mib.unwrap_or(256),
    );
    (StatusCode::CREATED, ok(vm)).into_response()
}

async fn demo_list_vms(State(store): State<SharedDemo>) -> Json<Value> {
    store.write().unwrap().transition_booting();
    let vms = store.read().unwrap().list_vms();
    Json(json!(vms))
}

async fn demo_get_vm(State(store): State<SharedDemo>, Path(id): Path<String>)
    -> impl IntoResponse
{
    store.write().unwrap().transition_booting();
    match store.read().unwrap().get_vm(&id) {
        Some(vm) => ok(vm).into_response(),
        None     => err(StatusCode::NOT_FOUND, format!("VM {id} not found")).into_response(),
    }
}

async fn demo_stop_vm(State(store): State<SharedDemo>, Path(id): Path<String>)
    -> impl IntoResponse
{
    store.write().unwrap().stop_vm(&id);
    match store.read().unwrap().get_vm(&id) {
        Some(vm) => ok(vm).into_response(),
        None     => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn demo_start_vm(State(store): State<SharedDemo>, Path(id): Path<String>)
    -> impl IntoResponse
{
    store.write().unwrap().start_vm(&id);
    match store.read().unwrap().get_vm(&id) {
        Some(vm) => ok(vm).into_response(),
        None     => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn demo_delete_vm(State(store): State<SharedDemo>, Path(id): Path<String>)
    -> impl IntoResponse
{
    store.write().unwrap().delete_vm(&id);
    (StatusCode::NO_CONTENT, "").into_response()
}

async fn demo_nodes(State(store): State<SharedDemo>) -> Json<Value> {
    store.write().unwrap().transition_booting();
    let node = store.read().unwrap().node_metrics();
    Json(json!([node]))
}

async fn demo_cluster(State(store): State<SharedDemo>) -> Json<Value> {
    store.write().unwrap().transition_booting();
    let vms  = store.read().unwrap().list_vms();
    let node = store.read().unwrap().node_metrics();
    let sigma = (node.cpu_usage_pct / 100.0 - 0.5).abs() * 0.2;
    Json(json!({
        "nodes": [node], "vms": vms,
        "balanceSigma": sigma, "drsMode": "FullyAutomated",
        "totalCpuPct": node.cpu_usage_pct, "xdpThroughputGbps": 0.0,
        "xdpDropsTotal": 0
    }))
}

// - Real mode handlers -

/// Past the cluster's limits by force is for its administrator to say:
/// not an operator, and not the administrator of a tenant. The answer to
/// anyone else who asks for it.
pub(crate) fn may_not_force(me: Option<&auth::Claims>) -> Option<axum::response::Response> {
    let me = me?;
    (me.role != auth::ROLE_ADMIN || me.tenant.is_some())
        .then(|| err(StatusCode::FORBIDDEN, "only an administrator of the cluster may pass its limits with force").into_response())
}

async fn create_vm(me: Option<axum::Extension<auth::Claims>>, Json(mut req): Json<CreateVmRequest>) -> axum::response::Response {
    if let Some(no) = req.force.then(|| may_not_force(me.as_ref().map(|me| &me.0))).flatten() {
        return no;
    }
    // Whose it will be is said by who asks, never by what they sent.
    req.tenant = tenants::within();
    if req.tenant.as_deref().is_some_and(|tenant| !tenants::is_open(tenant)) {
        return err(StatusCode::CONFLICT, "that tenant is switched off: nothing is made in it").into_response();
    }
    // How a machine reaches the network other than by a network with a
    // name would take one of a tenant past the tenant's networks.
    if req.tenant.is_some() && (req.net_mode.is_some() || req.uplink.is_some()) {
        return err(StatusCode::BAD_REQUEST, "a machine of a tenant is put on a network by its name (network), and in no other way").into_response();
    }
    // Where a machine is kept and what it starts from on the node are
    // the provider's to say.
    if tenants::own() {
        let named: Vec<&str> = [
            ("node", req.node.is_some()), ("storage", req.storage.is_some()), ("kernel", req.kernel.is_some()), ("initrd", req.initrd.is_some()), ("disk", req.disk.is_some()), ("cmdline", req.cmdline.is_some()),
            ("nestedVirt", req.nested_virt.is_some()), ("copies", req.copies.is_some()), ("firmware, other than default", req.firmware.as_deref().is_some_and(|f| !matches!(f, "" | "default" | "compat"))), ("cloneOf", req.clone_of.is_some() || !req.clone_disks.is_empty() || req.clone_takes), ("groups", !req.groups.is_empty()), ("arriving", req.arriving.is_some()), ("placedBecause", req.placed_because.is_some()),
        ]
        .into_iter()
        .filter_map(|(what, said)| said.then_some(what))
        .collect();
        if !named.is_empty() {
            return err(StatusCode::FORBIDDEN, format!("an account of a tenant makes a machine from an image, with its size and its networks: {} is the provider's to say", named.join(", "))).into_response();
        }
    }
    // A machine of a tenant goes on the tenant's networks, by the names
    // the tenant gives them; one of the provider, on none of a tenant's.
    match tenants::network_for(req.tenant.as_deref(), req.network.as_deref()).await {
        Ok(network) => req.network = network,
        Err(why) => return err(StatusCode::BAD_REQUEST, why).into_response(),
    }
    for more in req.more_networks.iter_mut() {
        match tenants::network_for(req.tenant.as_deref(), Some(more.as_str())).await {
            Ok(Some(network)) => *more = network,
            Ok(None) => {}
            Err(why) => return err(StatusCode::BAD_REQUEST, why).into_response(),
        }
    }
    // Room for it in what the tenant may have, kept until it is made.
    let ask = tenants::Amount { machines: 1, cpus: req.cpus.unwrap_or(1) as u64, mem_mib: req.mem_mib.unwrap_or(256), disk_gib: req.disk_gib.unwrap_or(0), networks: 0 };
    let held = match tenants::hold(req.tenant.as_deref(), ask).await {
        Ok(held) => held,
        Err(no) => return no,
    };
    let answer = create_asked(req).await;
    tenants::let_go(held).await;
    answer
}

async fn create_asked(req: CreateVmRequest) -> axum::response::Response {
    // A request that names another member of the cluster is that member's.
    let mut passed = req.clone();
    passed.node = None;
    let passed = serde_json::to_value(&passed).unwrap_or_default();
    match registry::pass_create_on(req.node.as_deref(), passed).await {
        Ok(Some(answer)) => return answer,
        Ok(None) => {}
        Err(e) => return refused(e),
    }
    // Nobody said where: where there is most room for it, if it can be
    // made on any node.
    let mut req = req;
    if req.node.is_none() {
        match registry::place_new(&req).await {
            Ok(registry::Placed::There { addr, why }) => {
                req.placed_because = Some(why);
                return registry::pass_create_to(&addr, serde_json::to_value(&req).unwrap_or_default()).await;
            }
            Ok(registry::Placed::Here(why)) => req.placed_because = why,
            Err(e) => return refused(e),
        }
    }
    create_here(req).await
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct RulesRequest {
    /// A group whose machines are kept on different nodes. Empty: none.
    apart: Option<String>,
    /// The only nodes it may be on, by name. Empty: any.
    nodes: Option<Vec<String>>,
}

/// `PUT /api/vms/:id/placement`: the rules of where a machine may be.
/// What is named changes; the rest stays.
async fn vm_rules(Path(id): Path<String>, Json(req): Json<RulesRequest>) -> axum::response::Response {
    match registry::set_rules(&id, req.apart, req.nodes).await {
        Ok(now) => Json(now).into_response(),
        Err(e) => refused(e),
    }
}

/// `GET /api/cluster/placement`: what each node has, what its machines
/// were given, and what is left: what is looked at to decide where a
/// machine goes.
async fn placement_h() -> axum::response::Response {
    match registry::placement().await {
        Some(picture) => Json(picture).into_response(),
        None => err(StatusCode::CONFLICT, "this node is in no cluster").into_response(),
    }
}

async fn create_here(req: CreateVmRequest) -> axum::response::Response {
    // On a task of its own: a caller that gives up waiting must not leave a
    // machine half made, with a disk copied and an address claimed.
    match events::spawn_for_who_asked(create_to_the_end(req)).await {
        Ok(answer) => answer,
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("creating the machine: {e}")).into_response(),
    }
}

async fn create_to_the_end(req: CreateVmRequest) -> axum::response::Response {
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    let placed_because = req.placed_because.clone();
    // On this node because somebody named it, or because what it is made
    // of is here: it must fit all the same. One that arrives from another
    // cluster is made stopped, and is counted when it is started.
    if req.arriving.is_none() {
        let what = format!("{} is being made", req.name);
        if let Err(e) = registry::room_here(req.cpus.unwrap_or(1) as u32, req.mem_mib.unwrap_or(256), None, req.force, &what).await {
            return refused(e);
        }
    }
    match spawn_vm(req, &hostname).await {
        Ok(mut s)  => {
            // The other disks a clone was given are volumes that go with
            // it, as a disk added to a machine is.
            if !s.disks.is_empty() && volumes::http::enter_disks_of(&volumes::book::Book::here().await, &mut s).await {
                let _ = s.update();
            }
            if let Some(why) = placed_because {
                events::note(events::Level::Info, Some((&s.id, &s.name)), format!("Made on this node: {why}."));
            }
            // Which store its disk went to, by the name people gave it, as
            // the list of machines says it: `storage` only says "shared".
            let mut made = serde_json::to_value(&s).unwrap_or(json!({}));
            // And where it was made, under the name the list of machines
            // uses for it.
            if made["node"].is_null() {
                made["node"] = json!(hostname);
            }
            if let (Some(store), Some(cluster)) = (stores::of_machine(s.disk_path.as_deref()), cluster::current().await) {
                made["storeName"] = json!(stores::name_of(&cluster, &store).await);
                made["store"] = json!(store);
            }
            (StatusCode::CREATED, Json(made)).into_response()
        }
        Err(e) => refused(e),
    }
}

/// A change that was not made, with the status its reason deserves: the
/// machine is another node's, this node has no majority, or it just failed.
fn refused(e: anyhow::Error) -> axum::response::Response {
    err(registry::status_of(&e), format!("{e:#}")).into_response()
}

async fn list_vms() -> Json<Value> {
    // In a cluster: every machine of the cluster, whichever node is asked.
    if let Some(vms) = registry::list().await {
        return Json(json!(tenants::of_the_list(vms)));
    }
    let mut vms = VmState::list_all();
    for vm in &mut vms { vm.reconcile(); }
    Json(json!(vms))
}

async fn get_vm(Path(id): Path<String>) -> impl IntoResponse {
    if let Some(vms) = registry::list().await {
        return match vms.into_iter().find(|vm| vm["id"] == json!(id)) {
            Some(mut vm) => {
                // Of one on a replicated store: where its copies are, and
                // how each stands. Which nodes keep them is the
                // provider's to know.
                if let (Some((_, volume)), Some(cluster), false) = (vm["diskPath"].as_str().and_then(replicated::of_path), cluster::current().await, tenants::own()) {
                    vm["copies"] = replicated::copies_of(&cluster, &volume, true).await["copies"].take();
                }
                ok(tenants::seen(vm)).into_response()
            }
            None     => err(StatusCode::NOT_FOUND, "not found").into_response(),
        };
    }
    match VmState::load(&id) {
        Ok(mut s) => { s.reconcile(); ok(s).into_response() }
        Err(_)    => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn stop_vm_h(Path(id): Path<String>) -> axum::response::Response {
    // A machine of another member of the cluster: that member does it.
    if let Some(answer) = registry::pass_on(&id, "stop").await {
        return answer;
    }
    stop_here(&id).await
}

/// `POST /api/vms/:id/stop`: ask the guest to shut down. It decides, and
/// the machine shows as stopped once it has switched itself off; until
/// then it is running. `force-stop` is the one that ends it at once.
async fn stop_here(id: &str) -> axum::response::Response {
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    match VmState::load(id) {
        Ok(s) => match vm::runner::ask_to_shut_down(&s).await {
            Ok(()) => {
                events::note(events::Level::Info, Some((id, &s.name)), "Asked to shut down.");
                ok(s).into_response()
            }
            Err(e) => refused(e),
        },
        Err(_) => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// `POST /api/vms/:id/reboot`: ask the guest to shut down and start the
/// machine again once it has. Answers when it has asked.
async fn reboot_vm_h(Path(id): Path<String>) -> axum::response::Response {
    if let Some(answer) = registry::pass_on(&id, "reboot").await {
        return answer;
    }
    reboot_here(&id).await
}

async fn reboot_here(id: &str) -> axum::response::Response {
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    let s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    if let Err(e) = vm::runner::ask_to_shut_down(&s).await {
        return refused(e);
    }
    events::note(events::Level::Info, Some((id, &s.name)), "Asked to shut down, to be started again.");
    let (id, name) = (id.to_string(), s.name.clone());
    tokio::spawn(async move {
        if !vm::runner::gone_within(&id, std::time::Duration::from_secs(180)).await {
            events::note(events::Level::Warn, Some((&id, &name)), "Did not shut down within 3 minutes of being asked, so it was not started again. It is still running.");
            return;
        }
        let started = async {
            on_this_node(&id, Some(registry::Desired::Running)).await?;
            monitor::started_by_hand(&id);
            let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
            restart_vm(&id, &hostname).await
        };
        match started.await {
            Ok(_) => events::note(events::Level::Info, Some((&id, &name)), "Started again after shutting down."),
            Err(e) => events::note(events::Level::Error, Some((&id, &name)), format!("Shut down, and could not be started again: {e:#}")),
        }
    });
    ok(s).into_response()
}

/// `POST /api/vms/:id/reset`: end the machine at once and start it again,
/// as the reset button does. What the guest had not written is lost.
async fn reset_vm_h(Path(id): Path<String>) -> axum::response::Response {
    if let Some(answer) = registry::pass_on(&id, "reset").await {
        return answer;
    }
    reset_here(&id).await
}

async fn reset_here(id: &str) -> axum::response::Response {
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    let mut s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    if !s.is_alive() {
        return refused(registry::Refusal::NotNow(format!("{} is not running: start it", s.name)).into());
    }
    if let Err(e) = kill_vm(&mut s) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
    }
    if !vm::runner::gone_within(id, std::time::Duration::from_secs(10)).await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{} did not end", s.name)).into_response();
    }
    if let Err(e) = on_this_node(id, Some(registry::Desired::Running)).await {
        return refused(e);
    }
    monitor::started_by_hand(id);
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    match restart_vm(id, &hostname).await {
        Ok(s) => {
            events::note(events::Level::Info, Some((id, &s.name)), "Reset: ended at once and started again.");
            ok(s).into_response()
        }
        Err(e) => refused(e),
    }
}

/// `POST /api/vms/:id/pause` and `/continue`: hold the machine in memory
/// where it is, and let it go on.
async fn pause_vm_h(Path(id): Path<String>) -> axum::response::Response {
    if let Some(answer) = registry::pass_on(&id, "pause").await {
        return answer;
    }
    hold_here(&id, true).await
}

async fn continue_vm_h(Path(id): Path<String>) -> axum::response::Response {
    if let Some(answer) = registry::pass_on(&id, "continue").await {
        return answer;
    }
    hold_here(&id, false).await
}

async fn hold_here(id: &str, pause: bool) -> axum::response::Response {
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    let mut s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    let done = if pause { vm::runner::pause_vm(&mut s).await } else { vm::runner::continue_vm(&mut s).await };
    match done {
        Ok(()) => {
            events::note(events::Level::Info, Some((id, &s.name)), if pause { "Paused: held in memory where it was." } else { "Continued from where it was paused." });
            ok(s).into_response()
        }
        Err(e) => refused(e),
    }
}

/// What can be changed in a machine that is stopped.
#[derive(serde::Deserialize, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct ResizeRequest {
    cpus: Option<u8>,
    mem_mib: Option<u64>,
    /// Another name. Only what Caimanos calls it: the name its system
    /// gave itself when it was made is the system's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// "virtio" or "e1000". Other than virtio only for a machine that
    /// starts from its own disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    net_model: Option<String>,
    /// "virtio" or "nvme", with the same condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk_bus: Option<String>,
    /// The network it is on: a named network of the site, or "default"
    /// (or empty) for the internal one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network: Option<String>,
    /// Its address there, or "auto" (or empty): one of the cluster's
    /// range on the internal network, the site's DHCP on a named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ip: Option<String>,
    /// Whether it has a screen. Only for a machine that starts from its
    /// own disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<bool>,
    /// What the clock on its board shows: "utc" or a time zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clock: Option<String>,
}

/// What a request to change the network or the address of a machine
/// comes to, given where it is now: the network and the address to
/// connect it with, or nothing when it asks for what it already has.
/// Another network without an address is that network's own choice;
/// "auto" on the internal network keeps the address it has.
fn wiring_asked(now_net: Option<&str>, now_ip: Option<&str>, network: Option<&str>, ip: Option<&str>) -> Option<(Option<String>, Option<String>)> {
    let named = |n: &str| Some(n.trim()).filter(|n| !n.is_empty() && *n != "default").map(str::to_string);
    let given = |ip: &str| Some(ip.trim()).filter(|ip| !ip.is_empty() && *ip != "auto").map(str::to_string);
    let to_net = match network {
        Some(n) => named(n),
        None => now_net.map(str::to_string),
    };
    let moved = to_net.as_deref() != now_net;
    let to_ip = match ip {
        Some(ip) => given(ip),
        None if moved => None,
        None => return None,
    };
    if !moved && (to_ip.as_deref() == now_ip || (to_ip.is_none() && to_net.is_none())) {
        return None;
    }
    Some((to_net, to_ip))
}

/// `PUT /api/vms/:id`: other processors or memory, another name, or
/// another kind of network card or disk, for a stopped machine.
async fn resize_vm_h(Path(id): Path<String>, Json(mut req): Json<ResizeRequest>) -> axum::response::Response {
    // Another network for its first card: one its tenant may use.
    if req.network.is_some() {
        match tenants::network_for(tenants::of_machine(&id).await.flatten().as_deref(), req.network.as_deref()).await {
            Ok(Some(network)) => req.network = Some(network),
            Ok(None) => {}
            Err(why) => return err(StatusCode::BAD_REQUEST, why).into_response(),
        }
    }
    // What it grows by counts against what its tenant may have.
    let mut held = None;
    if let (Some(cluster), true) = (cluster::current().await, req.cpus.is_some() || req.mem_mib.is_some()) {
        if let Some(record) = registry::record(&cluster, &id).await {
            let more = tenants::Amount {
                cpus: (req.cpus.unwrap_or(record.cpus) as u64).saturating_sub(record.cpus as u64),
                mem_mib: req.mem_mib.unwrap_or(record.mem_mib).saturating_sub(record.mem_mib),
                ..Default::default()
            };
            held = match tenants::hold(record.tenant.as_deref(), more).await {
                Ok(held) => Some(held),
                Err(no) => return no,
            };
        }
    }
    let answer = resize_asked(id, req).await;
    if let Some(held) = held {
        tenants::let_go(held).await;
    }
    answer
}

/// `PUT /api/tenants/:name/machines/:id`: give a machine of the provider
/// to a tenant, or take it back. With a network named, its first card
/// goes on it as the machine changes hands: a machine of a tenant is on
/// the tenant's networks, and one of the provider on none of them.
async fn give_machine_h(axum::Extension(me): axum::Extension<auth::Claims>, Path((name, id)): Path<(String, String)>, given: Option<Json<tenants::Given>>) -> axum::response::Response {
    let (back, network) = given.map(|Json(given)| (given.back, given.network)).unwrap_or((false, None));
    let Some(asked) = network else {
        return tenants::give_machine(me, name, id, back, false).await;
    };
    // Where it goes, as its owner to be may use it.
    let to = if back { None } else { Some(name.as_str()) };
    let network = match tenants::network_for(to, Some(asked.as_str())).await {
        Ok(Some(network)) => network,
        Ok(None) => "default".to_string(),
        Err(why) => return err(StatusCode::BAD_REQUEST, why).into_response(),
    };
    // Asked first, so that a running machine is never another's for a
    // moment on a network that is not its owner's.
    if let Some(cluster) = cluster::current().await {
        if registry::record(&cluster, &id).await.is_some_and(|r| r.desired == registry::Desired::Running) {
            return err(StatusCode::CONFLICT, "the machine is running: stop it first, its card goes on another network").into_response();
        }
    }
    let given = tenants::give_machine(me.clone(), name.clone(), id.clone(), back, true).await;
    if !given.status().is_success() {
        return given;
    }
    let moved = resize_asked(id.clone(), ResizeRequest { network: Some(network), ..Default::default() }).await;
    if moved.status().is_success() {
        return given;
    }
    // It could not be put there (it is running, the network is not on
    // its node): it goes back to whose it was, where it was.
    // This node may not read its new owner yet: asked again until it does.
    for _ in 0..20 {
        if tenants::give_machine(me.clone(), name.clone(), id.clone(), !back, true).await.status().is_success() {
            return moved;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    tracing::warn!("tenants: {id} could not be put on the network asked and could not be returned to whose it was");
    moved
}

async fn resize_asked(id: String, req: ResizeRequest) -> axum::response::Response {
    if let Some(answer) = registry::pass_on_with(&id, "resize", serde_json::to_value(&req).ok()).await {
        return answer;
    }
    resize_here(&id, req).await
}

async fn vm_resize_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(req): Json<ResizeRequest>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    resize_here(&id, req).await
}

/// What is wrong with a new size, if anything.
fn size_refused(cpus: Option<u8>, mem_mib: Option<u64>) -> Option<String> {
    if cpus.is_some_and(|n| !(1..=64).contains(&n)) {
        return Some("cpus must be between 1 and 64".into());
    }
    if mem_mib.is_some_and(|m| !(128..=1_048_576).contains(&m)) {
        return Some("memMib must be between 128 and 1048576".into());
    }
    None
}

/// What is wrong with a new name, if anything. Names are for people:
/// two machines may share one, and are then told apart by their ids.
fn name_refused(name: &str) -> Option<String> {
    if name.trim().is_empty() {
        return Some("a machine needs a name".into());
    }
    if name.chars().count() > 64 {
        return Some("a name has 64 characters at most".into());
    }
    if name.chars().any(char::is_control) {
        return Some("a name is written in one line, with no control characters".into());
    }
    None
}

async fn resize_here(id: &str, req: ResizeRequest) -> axum::response::Response {
    if req.cpus.is_none() && req.mem_mib.is_none() && req.name.is_none() && req.net_model.is_none() && req.disk_bus.is_none() && req.network.is_none() && req.ip.is_none() && req.display.is_none() && req.clock.is_none() {
        return refused(registry::Refusal::Invalid("give cpus, memMib, name, netModel, diskBus, network, ip, display or clock".into()).into());
    }
    let name = req.name.as_deref().map(str::trim);
    if let Some(why) = size_refused(req.cpus, req.mem_mib).or_else(|| name.and_then(name_refused)) {
        return refused(registry::Refusal::Invalid(why).into());
    }
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    let mut s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    if s.is_alive() {
        return refused(registry::Refusal::NotNow(format!("{} is running: stop it first", s.name)).into());
    }
    if vm::runner::is_suspended(id) {
        return refused(registry::Refusal::NotNow(format!("{} is suspended, and could not go on from where it was in a machine of another size: start it and shut it down first", s.name)).into());
    }
    // The devices its system finds at its next start. Checked against
    // how it starts before anything is changed.
    let devices = match vm::runner::devices_for(req.disk_bus.as_deref(), req.net_model.as_deref(), s.firmware.is_some()) {
        Ok(devices) => devices,
        Err(e) => return refused(registry::Refusal::Invalid(format!("{e:#}")).into()),
    };
    if let Some(why) = vm::runner::display_refused(req.display.unwrap_or(false), s.firmware.is_some()) {
        return refused(registry::Refusal::Invalid(why).into());
    }
    let clock = match req.clock.as_deref().map(|word| vm::runner::clock_of(Some(word))) {
        Some(Ok(clock)) => Some(clock),
        Some(Err(e)) => return refused(registry::Refusal::Invalid(format!("{e:#}")).into()),
        None => None,
    };
    let before = s.clone();
    s.display = req.display.unwrap_or(s.display);
    if let Some(clock) = clock {
        s.clock = clock;
    }
    s.cpus = req.cpus.unwrap_or(s.cpus);
    s.mem_mib = req.mem_mib.unwrap_or(s.mem_mib);
    if let Some(name) = name {
        s.name = name.to_string();
    }
    if req.disk_bus.is_some() {
        s.disk_bus = devices.0;
    }
    if req.net_model.is_some() {
        s.net_model = devices.1;
    }
    let mut told = None;
    // Last, because it is the one change that is made outside the
    // machine's description: its address in the record, its connection.
    if let Some((network, ip)) = wiring_asked(s.network.as_deref(), s.ip.as_deref(), req.network.as_deref(), req.ip.as_deref()) {
        match vm::runner::connect_anew(&mut s, network.as_deref(), ip.as_deref()).await {
            Ok(taken) => told = taken,
            Err(e) => return refused(e),
        }
    }
    let mut said = changes_said(&before, &s);
    match told {
        Some(vm::seed::Taken::SetUpAgain) => said.push("its system is set up again at its next start, which is how it takes this: new SSH host keys, and the root password, keys and host name it was made with".into()),
        Some(vm::seed::Taken::AtNextStart) => said.push("its system takes this at its next start".into()),
        None => {}
    }
    if said.is_empty() {
        return ok(s).into_response();
    }
    if let Err(e) = s.save() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
    }
    if let Err(e) = registry::redefined(&s).await {
        return refused(e.context("changed on this node, but the cluster's record still has it as it was"));
    }
    events::note(events::Level::Info, Some((id, &s.name)), format!("Changed: {}.", said.join("; ")));
    ok(s).into_response()
}

/// What changed between two descriptions of a machine, in words, for
/// its history. Empty when nothing did.
fn changes_said(before: &VmState, after: &VmState) -> Vec<String> {
    let kind = |k: &Option<String>| k.clone().unwrap_or_else(|| "virtio".into());
    let mut said = Vec::new();
    if before.name != after.name {
        said.push(format!("called {} instead of {} (the name its own system uses is not touched)", after.name, before.name));
    }
    if (before.cpus, before.mem_mib) != (after.cpus, after.mem_mib) {
        said.push(format!("from {} vCPU and {} MiB to {} vCPU and {} MiB", before.cpus, before.mem_mib, after.cpus, after.mem_mib));
    }
    if before.net_model != after.net_model {
        said.push(format!("network card {} instead of {}", kind(&after.net_model), kind(&before.net_model)));
    }
    let (net, addr) = (|n: &Option<String>| n.clone().unwrap_or_else(|| "the internal network".into()), |a: &Option<String>| a.clone().unwrap_or_else(|| "an address from the site's DHCP".into()));
    if before.network != after.network {
        said.push(format!("on {} instead of {}, with {}", net(&after.network), net(&before.network), addr(&after.ip)));
    } else if before.ip != after.ip {
        said.push(format!("{} instead of {}", addr(&after.ip), addr(&before.ip)));
    }
    if before.disk_bus != after.disk_bus {
        said.push(format!("disks on {} instead of {}", kind(&after.disk_bus), kind(&before.disk_bus)));
    }
    if before.display != after.display {
        said.push(if after.display { "with a screen" } else { "without a screen" }.into());
    }
    if before.clock != after.clock {
        let shows = |c: &Option<String>| c.clone().unwrap_or_else(|| "UTC".into());
        said.push(format!("its clock in {} instead of {}", shows(&after.clock), shows(&before.clock)));
    }
    said
}

/// `GET /api/vms/:id/disks`: the machine's disks, the one it starts from first.
async fn list_disks_h(Path(id): Path<String>) -> axum::response::Response {
    disks_asked(&id, disks::Ask::List).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddDiskRequest {
    size_gib: Option<u64>,
    device: Option<String>,
    cache: Option<String>,
}

/// `POST /api/vms/:id/disks`: one more disk for a stopped machine, a new
/// empty one by its size or a block device of its node.
async fn add_disk_h(Path(id): Path<String>, Json(req): Json<AddDiskRequest>) -> axum::response::Response {
    let held = match tenants::hold(tenants::of_machine(&id).await.flatten().as_deref(), tenants::Amount { disk_gib: req.size_gib.unwrap_or(0), ..Default::default() }).await {
        Ok(held) => held,
        Err(no) => return no,
    };
    let answer = disks_asked(&id, disks::Ask::Add { size_gib: req.size_gib, device: req.device, cache: req.cache }).await;
    tenants::let_go(held).await;
    answer
}

/// `DELETE /api/vms/:id/disks/:disk`: take a disk away from a stopped
/// machine. A file made for it is deleted; a device of the node is not touched.
async fn remove_disk_h(Path((id, disk)): Path<(String, String)>) -> axum::response::Response {
    disks_asked(&id, disks::Ask::Remove { disk }).await
}

async fn disks_asked(id: &str, ask: disks::Ask) -> axum::response::Response {
    if let Some(answer) = registry::pass_on_with(id, "disks", serde_json::to_value(&ask).ok()).await {
        return answer;
    }
    disks_here(id, ask).await
}

async fn vm_disks_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(ask): Json<disks::Ask>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    disks_here(&id, ask).await
}

async fn disks_here(id: &str, ask: disks::Ask) -> axum::response::Response {
    let mut s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    if matches!(ask, disks::Ask::List) {
        return ok(disks::list(&s)).into_response();
    }
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    if let disks::Ask::Add { size_gib: Some(_), device: None, .. } = &ask {
        // A disk made this way is a file beside the machine's own, and a
        // machine on a LUN has no directory to put one in.
        if let Some((store, _)) = replicated::boot_of(&s) {
            let name = match cluster::current().await {
                Some(cluster) => stores::name_of(&cluster, &store).await,
                None => store,
            };
            return refused(registry::Refusal::Invalid(format!(
                "{} is on the replicated store {name}: make a volume there and attach it (caimanos volume create NAME --backend replicated --store {name} --size 10G, caimanos volume attach NAME --to {})",
                s.name, s.name
            )).into());
        }
        if let Some((store, _)) = lvm::boot_of(&s) {
            let name = match cluster::current().await {
                Some(cluster) => stores::name_of(&cluster, &store).await,
                None => store,
            };
            return refused(registry::Refusal::Invalid(format!(
                "{} is on the store {name}, which is on a LUN: make a volume there and attach it (caimanos volume create NAME --backend shared --store {name} --size 10G, caimanos volume attach NAME --to {})",
                s.name, s.name
            )).into());
        }
    }
    if s.is_alive() {
        return refused(registry::Refusal::NotNow(format!("{} is running: shut it down first. Disks are given and taken away with the machine stopped", s.name)).into());
    }
    if vm::runner::is_suspended(id) {
        return refused(registry::Refusal::NotNow(format!("{} is suspended, and could not go on from where it was with other disks: start it and shut it down first", s.name)).into());
    }
    if let disks::Ask::Remove { disk } = &ask {
        if let Err(why) = volumes::http::may_remove_disk(&s, disk).await {
            return refused(registry::Refusal::NotNow(why).into());
        }
    }
    if let disks::Ask::Add { size_gib: Some(gib), device: None, .. } = &ask {
        if let Err(e) = space::may_promise(stores::of_machine(s.disk_path.as_deref()).as_deref(), gib.saturating_mul(1 << 30)).await {
            return refused(e);
        }
    }
    let done = match ask {
        disks::Ask::Add { size_gib, device, cache } => {
            let others = VmState::list_all();
            disks::add(&mut s, size_gib, device, cache, &others).map(|d| (d, true))
        }
        disks::Ask::Remove { disk } => disks::remove(&mut s, &disk).map(|d| (d, false)),
        disks::Ask::List => unreachable!("answered above"),
    };
    let (disk, added) = match done {
        Ok(done) => done,
        Err(e) => return refused(registry::Refusal::Invalid(format!("{e:#}")).into()),
    };
    // A disk given is a volume that goes with the machine; one taken away
    // is forgotten as a volume too.
    if added {
        volumes::http::enter_disks_of(&volumes::book::Book::here().await, &mut s).await;
    } else {
        volumes::http::disk_removed(disk.volume.as_deref()).await;
    }
    if let Err(e) = s.save() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
    }
    if let Err(e) = registry::redefined(&s).await {
        return refused(e.context("changed on this node, but the cluster's record still has the disks as they were"));
    }
    let what = match (&disk.size_gib, disk.device) {
        (_, true) => format!("the device {}", disk.path),
        (Some(gib), _) => format!("a new one of {gib} GiB"),
        _ => disk.path.clone(),
    };
    events::note(events::Level::Info, Some((id, &s.name)), if added {
        format!("Given a disk, {}: {what}.", disk.id)
    } else if disk.device {
        format!("Disk {} taken away: {what}, which was left as it is.", disk.id)
    } else {
        format!("Disk {} taken away and deleted.", disk.id)
    });
    ok(disks::list(&s)).into_response()
}

#[derive(serde::Deserialize)]
struct AddNicRequest {
    /// A network of the site, by name.
    network: String,
    /// A fixed address on it; without one the guest asks the site's DHCP.
    #[serde(default)]
    ip: Option<String>,
}

#[derive(serde::Deserialize)]
struct AddTrunkRequest {
    /// The networks of the site it carries with their VLAN tags, by name.
    networks: Vec<String>,
    /// The one it carries without a tag, if any.
    #[serde(default)]
    native: Option<String>,
}

/// `POST /api/vms/:id/nics/trunk`: a card that carries several networks
/// of the site at once, for a stopped machine. An administrator's.
async fn add_trunk_h(Path(id): Path<String>, Json(req): Json<AddTrunkRequest>) -> axum::response::Response {
    nics_asked(&id, nics::Ask::AddTrunk { networks: req.networks, native: req.native }).await
}

/// `GET /api/vms/:id/nics`: the machine's network cards, its first one first.
async fn list_nics_h(Path(id): Path<String>) -> axum::response::Response {
    nics_asked(&id, nics::Ask::List).await
}

/// `POST /api/vms/:id/nics`: one more network card for a stopped
/// machine, on a network of the site.
async fn add_nic_h(Path(id): Path<String>, Json(req): Json<AddNicRequest>) -> axum::response::Response {
    nics_asked(&id, nics::Ask::Add { network: req.network, ip: req.ip }).await
}

/// `DELETE /api/vms/:id/nics/:n`: take a card away from a stopped
/// machine. Never its first one.
async fn remove_nic_h(Path((id, n)): Path<(String, u8)>) -> axum::response::Response {
    nics_asked(&id, nics::Ask::Remove { n }).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LimitNicRequest {
    /// What the machine may receive through the card: `200M`, `1G`,
    /// `none`. Left as it is when not given.
    #[serde(default)]
    limit_in: Option<String>,
    /// What it may send.
    #[serde(default)]
    limit_out: Option<String>,
}

/// `PUT /api/vms/:id/nics/:n`: how fast a card may go, the first one
/// (0) included, with the machine running or stopped.
async fn limit_nic_h(Path((id, n)): Path<(String, u8)>, Json(req): Json<LimitNicRequest>) -> axum::response::Response {
    nics_asked(&id, nics::Ask::Limit { n, limit_in: req.limit_in, limit_out: req.limit_out }).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct MirrorNicRequest {
    /// The machine that receives the copy, by its id.
    to: String,
    /// Its card; the first one when not given.
    #[serde(default)]
    to_card: Option<u8>,
}

/// `PUT /api/vms/:id/nics/:n/mirror`: copy what a card carries to a card
/// of another machine of the same node.
async fn mirror_nic_h(Path((id, n)): Path<(String, u8)>, Json(req): Json<MirrorNicRequest>) -> axum::response::Response {
    nics_asked(&id, nics::Ask::Mirror { n, to: Some(req.to), to_card: req.to_card }).await
}

/// `DELETE /api/vms/:id/nics/:n/mirror`: stop copying it.
async fn unmirror_nic_h(Path((id, n)): Path<(String, u8)>) -> axum::response::Response {
    nics_asked(&id, nics::Ask::Mirror { n, to: None, to_card: None }).await
}

/// The networks a request for a card names, as the machine's tenant may
/// use them.
async fn nics_asked(id: &str, mut ask: nics::Ask) -> axum::response::Response {
    let tenant = tenants::of_machine(id).await.flatten();
    let named = |name: String| {
        let tenant = tenant.clone();
        async move { tenants::network_for(tenant.as_deref(), Some(name.as_str())).await.map(|n| n.unwrap_or(name)) }
    };
    let mapped: Result<(), String> = async {
        match &mut ask {
            nics::Ask::Add { network, .. } => *network = named(network.clone()).await?,
            nics::Ask::AddTrunk { networks, native } => {
                if tenant.is_some() {
                    return Err("a card that carries several networks of the site is the provider's to give".to_string());
                }
                for network in networks.iter_mut() {
                    *network = named(network.clone()).await?;
                }
                if let Some(one) = native {
                    *one = named(one.clone()).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    .await;
    if let Err(why) = mapped {
        return err(StatusCode::BAD_REQUEST, why).into_response();
    }
    nics_passed(id, ask).await
}

async fn nics_passed(id: &str, ask: nics::Ask) -> axum::response::Response {
    if let Some(answer) = registry::pass_on_with(id, "nics", serde_json::to_value(&ask).ok()).await {
        return answer;
    }
    nics_here(id, ask).await
}

async fn vm_nics_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(ask): Json<nics::Ask>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    nics_here(&id, ask).await
}

async fn nics_here(id: &str, ask: nics::Ask) -> axum::response::Response {
    let mut s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    if matches!(ask, nics::Ask::List) {
        return ok(nics::list(&s)).into_response();
    }
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    // How fast a card may go is changed with the machine running or not.
    if let nics::Ask::Limit { n, limit_in, limit_out } = &ask {
        let now = match nics::limit(&mut s, *n, limit_in.as_deref(), limit_out.as_deref()) {
            Ok(now) => now,
            Err(e) => return refused(registry::Refusal::Invalid(format!("{e:#}")).into()),
        };
        if let Err(e) = s.save() {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
        }
        if let Err(e) = registry::redefined(&s).await {
            return refused(e.context("changed on this node, but the cluster's record still has the card as it was"));
        }
        // A running machine is held to it now, not at the next look.
        let mut held = true;
        if s.is_alive() {
            let cards = limits::of(&s);
            held = tokio::task::spawn_blocking(move || limits::keep_now(&cards)).await.unwrap_or(false);
        }
        let word = |k: Option<u64>| k.map(limits::shown).unwrap_or_else(|| "no limit".into());
        events::note(events::Level::Info, Some((id, &s.name)), format!("The card {n} is held to {} into the machine and {} out of it.", word(now.in_kbps), word(now.out_kbps)));
        return Json(json!({ "cards": nics::list(&s), "card": n, "limit": now, "running": s.is_alive(), "held": held })).into_response();
    }
    // A mirror too is set and taken away with the machine running or not.
    if let nics::Ask::Mirror { n, to, to_card } = &ask {
        let now = match nics::mirror(&mut s, *n, to.as_deref().map(|to| (to, to_card.unwrap_or(0)))) {
            Ok(now) => now,
            Err(e) => return refused(registry::Refusal::Invalid(format!("{e:#}")).into()),
        };
        if let Err(e) = s.save() {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
        }
        if let Err(e) = registry::redefined(&s).await {
            return refused(e.context("changed on this node, but the cluster's record still has the card as it was"));
        }
        // Set now, not at the next look.
        let _ = tokio::task::spawn_blocking(|| {
            let here = VmState::list_all();
            let running: Vec<VmState> = here.iter().filter(|v| v.status == vm::state::VmStatus::Active).cloned().collect();
            mirrors::keep(&running, &here);
        })
        .await;
        match &now {
            Some(mirror) => {
                let other = VmState::load(&mirror.to).map(|v| v.name).unwrap_or_else(|_| mirror.to.clone());
                events::note(events::Level::Warn, Some((id, &s.name)), format!("What the card {n} carries is copied to the card {} of {other} from now on.", mirror.card));
            }
            None => events::note(events::Level::Info, Some((id, &s.name)), format!("What the card {n} carries is no longer copied to another machine.")),
        }
        return Json(json!({ "cards": nics::list(&s), "card": n, "mirror": now, "running": s.is_alive() })).into_response();
    }
    if s.is_alive() {
        return refused(registry::Refusal::NotNow(format!("{} is running: shut it down first. Network cards are given and taken away with the machine stopped", s.name)).into());
    }
    if vm::runner::is_suspended(id) {
        return refused(registry::Refusal::NotNow(format!("{} is suspended, and could not go on from where it was with other cards: start it and shut it down first", s.name)).into());
    }
    let done = match ask {
        nics::Ask::Add { network, ip } => {
            let others = registry::ids_with_cards().await;
            nics::add(&mut s, &network, ip.as_deref(), &others).await.map(|nic| (nic, true))
        }
        nics::Ask::AddTrunk { networks, native } => {
            let others = registry::ids_with_cards().await;
            nics::add_trunk(&mut s, &networks, native.as_deref(), &others).await.map(|nic| (nic, true))
        }
        nics::Ask::Remove { n } => nics::remove(&mut s, n).await.map(|nic| (nic, false)),
        nics::Ask::List | nics::Ask::Limit { .. } | nics::Ask::Mirror { .. } => unreachable!("answered above"),
    };
    let (nic, added) = match done {
        Ok(done) => done,
        // What the record refused keeps its own answer; the rest is a
        // request that cannot be met as it was made.
        Err(e) if e.downcast_ref::<registry::Refusal>().is_some() => return refused(e),
        Err(e) => return refused(registry::Refusal::Invalid(format!("{e:#}")).into()),
    };
    if let Err(e) = s.save() {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
    }
    // What its system is told of its cards: said to whoever asked, since
    // a seed of before may set the system up again.
    let told = match nics::write_seed(&s).await {
        Ok(told) => told,
        Err(e) => return refused(e.context("the card is noted, but the machine's seed could not be written again, so its system does not know of the change")),
    };
    if let Err(e) = registry::redefined(&s).await {
        return refused(e.context("changed on this node, but the cluster's record still has the cards as they were"));
    }
    let how = match told {
        Some(vm::seed::Taken::SetUpAgain) => " Its system is set up again at its next start, which is how it takes this: new SSH host keys, and the root password, keys and host name it was made with.",
        Some(vm::seed::Taken::AtNextStart) => " Its system takes this at its next start.",
        None => " It reads no seed: the card is set up from inside the machine.",
    };
    let address = nic.ip.as_deref().map(|ip| format!("with the address {ip}")).unwrap_or_else(|| "asking that network's DHCP".into());
    let how = if nic.trunk.is_some() && !added { "" } else if nic.trunk.is_some() { " A trunk is set up from inside the machine, and the machines' firewall does not look into it." } else { how };
    events::note(if nic.trunk.is_some() && added { events::Level::Warn } else { events::Level::Info }, Some((id, &s.name)), match (&nic.trunk, added) {
        (Some(trunk), true) => format!(
            "Given a trunk, the card {}, carrying {} with their VLAN tags{}.{how}",
            nic.n,
            trunk.networks.join(", "),
            if nic.network.is_empty() { String::new() } else { format!(" and {} without one", nic.network) }
        ),
        (Some(trunk), false) => format!("The card {} taken away, a trunk that carried {}.", nic.n, trunk.networks.join(", ")),
        (None, true) => format!("Given a network card, the card {} on the network {}, {address}.{how}", nic.n, nic.network),
        (None, false) => format!("The card {} taken away, which was on the network {}.{how}", nic.n, nic.network),
    });
    Json(json!({ "cards": nics::list(&s), "card": nic, "added": added, "said": how.trim() })).into_response()
}

#[derive(serde::Deserialize, serde::Serialize)]
struct CloneRequest {
    /// The name of the new machine.
    name: String,
    /// Make it from this snapshot of the machine, by id or name, instead
    /// of from the machine as it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot: Option<String>,
    /// Make it even if its node is left past the cluster's limits. The
    /// cluster's administrator's to say.
    #[serde(default)]
    force: bool,
}

/// `POST /api/vms/:id/clone`: a new machine with a copy of every disk
/// of this one, on the same node and the same store. The original must
/// be stopped, unless the copy is made from one of its snapshots
/// (`snapshot`): then it is the snapshot's disks that are copied, and
/// the original is not touched. The copy starts, as any new machine does.
async fn clone_vm_h(me: Option<axum::Extension<auth::Claims>>, Path(id): Path<String>, Json(req): Json<CloneRequest>) -> axum::response::Response {
    if let Some(no) = req.force.then(|| may_not_force(me.as_ref().map(|me| &me.0))).flatten() {
        return no;
    }
    // A copy is of the tenant of what it copies, and counts as much.
    let held = match cluster::current().await {
        Some(cluster) => match tenants::hold(tenants::of_machine(&id).await.flatten().as_deref(), tenants::of_the_machine(&cluster, &id).await).await {
            Ok(held) => Some(held),
            Err(no) => return no,
        },
        None => None,
    };
    let answer = clone_asked(id, req).await;
    if let Some(held) = held {
        tenants::let_go(held).await;
    }
    answer
}

async fn clone_asked(id: String, req: CloneRequest) -> axum::response::Response {
    if let Some(answer) = registry::pass_on_with(&id, "clone", serde_json::to_value(&req).ok()).await {
        return answer;
    }
    clone_here(&id, req).await
}

async fn vm_clone_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(req): Json<CloneRequest>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    clone_here(&id, req).await
}

/// The id a clone has a disk as: the one it had, when that is one of
/// disk-1, disk-2...; the first of those not taken for a volume made
/// apart, whose id is its own and stays with it.
fn clone_disk_ids(had: &[String]) -> Vec<String> {
    let numbered = |id: &str| id.strip_prefix("disk-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let mut taken: Vec<String> = had.iter().filter(|id| numbered(id)).cloned().collect();
    had.iter()
        .map(|id| {
            if numbered(id) {
                return id.clone();
            }
            let free = (1..).map(|n| format!("disk-{n}")).find(|c| !taken.contains(c)).expect("a number not taken");
            taken.push(free.clone());
            free
        })
        .collect()
}

async fn clone_here(id: &str, req: CloneRequest) -> axum::response::Response {
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    let s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    let not_now = |why: String| refused(registry::Refusal::NotNow(why).into());
    if replicated::boot_of(&s).is_some() {
        return not_now(format!("{} is on a replicated store, and a machine there is not cloned yet", s.name));
    }
    // What is copied: the machine's disks as they are, or a snapshot's.
    let (first, others, cpus, mem_mib, from) = match req.snapshot.as_deref() {
        None => {
            if s.is_alive() {
                return not_now(format!("{} is running: stop it first, so that its disks are copied whole. Or take a snapshot of it and clone from that: caimanos vm clone {} --name NAME --snapshot SNAPSHOT", s.name, s.name));
            }
            if vm::runner::is_suspended(id) {
                return not_now(format!("{} is suspended: part of what it had is in memory and not on its disks. Start it and shut it down first", s.name));
            }
            let Some(disk) = s.disk_path.clone() else {
                return not_now(format!("{} has no disk of its own to copy", s.name));
            };
            if let Some(d) = s.disks.iter().find(|d| d.device || lvm::of_path(&d.path).is_some()) {
                return not_now(format!("the disk {} of {} is a device or is on a LUN, and a clone copies only disks that are files", d.id, s.name));
            }
            let ids = clone_disk_ids(&s.disks.iter().map(|d| d.id.clone()).collect::<Vec<_>>());
            let others: Vec<_> = s.disks.iter().zip(ids).map(|(d, id)| (d.path.clone(), id, d.cache.clone())).collect();
            (disk, others, s.cpus, s.mem_mib, None)
        }
        Some(_) if snapshots_lun::on_a_lun(&s) => {
            return not_now(format!("{} is on a store on a LUN, and a clone is not made from a snapshot there yet: go back to the snapshot and clone the machine, or clone it as it is", s.name));
        }
        Some(asked) => {
            let found = {
                let (s, asked) = (s.clone(), asked.to_string());
                tokio::task::spawn_blocking(move || snapshots::files_of(&s, &asked)).await
            };
            let (snapshot, boot, kept) = match found {
                Ok(Ok(found)) => found,
                Ok(Err(e)) => return refused(e),
                Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("reading the snapshot: {e}")).into_response(),
            };
            let ids = clone_disk_ids(&kept.iter().map(|(d, _)| d.id.clone()).collect::<Vec<_>>());
            // How the node's cache is used for a disk is the machine's
            // say, not the snapshot's: as the disk of that name has it now.
            let cache = |was: &str| s.disks.iter().find(|d| d.id == was).and_then(|d| d.cache.clone());
            let others: Vec<_> = kept.iter().zip(ids).map(|((d, path), id)| (path.to_string_lossy().into_owned(), id, cache(&d.id))).collect();
            (boot.to_string_lossy().into_owned(), others, snapshot.cpus, snapshot.mem_mib, Some(snapshot))
        }
    };
    if !others.is_empty() && s.disk_path.as_deref().is_some_and(|d| lvm::of_path(d).is_some()) {
        return not_now(format!("{} starts from a store on a LUN and has more than one disk: a clone of such a machine is not made yet", s.name));
    }
    // The copy starts, on this node: asked before the disks are copied,
    // and again when it is made.
    if !req.force {
        if let Err(e) = registry::room_here(cpus as u32, mem_mib, None, false, "").await {
            return refused(e);
        }
    }
    let mut clone_disks = Vec::new();
    for (source, disk_id, cache) in others {
        let bytes = {
            let source = source.clone();
            tokio::task::spawn_blocking(move || std::fs::metadata(source).map(|m| m.len())).await
        };
        match bytes {
            Ok(Ok(bytes)) => clone_disks.push(vm::runner::CloneDisk { source, id: disk_id, bytes, cache }),
            _ => return not_now(format!("the disk {source} cannot be read, so there is nothing to copy of it")),
        }
    }
    // While it is copied from, a snapshot is not deleted.
    let holding = from.is_some();
    if holding && !snapshots_busy().lock().unwrap().insert(id.to_string()) {
        return not_now(format!("something is being done with the snapshots of {} right now: wait for it to end", s.name));
    }
    let copied = 1 + clone_disks.len();
    let request = CreateVmRequest {
        copies: None,
        node: None,
        // A clone goes where the machine it is made from is: the same
        // store, or this node.
        storage: Some(stores::of_machine(s.disk_path.as_deref()).unwrap_or_else(|| "local".into())),
        name: req.name,
        cpus: Some(cpus),
        mem_mib: Some(mem_mib),
        kernel: Some(s.kernel.clone()),
        initrd: s.initrd.clone(),
        firmware: s.firmware.clone(),
        disk_bus: s.disk_bus.clone(),
        net_model: s.net_model.clone(),
        root_password: None,
        ssh_keys: None,
        disk: None,
        base_image: None,
        uplink: None,
        cmdline: None,
        labels: Some(s.labels.clone()),
        net_mode: s.net_mode.clone(),
        network: s.network.clone(),
        ip: None,
        more_networks: vec![],
        nested_virt: Some(s.nested_virt),
        display: Some(s.display),
        clock: s.clock.clone(),
        disk_gib: None,
        clone_of: Some(first),
        clone_disks,
        clone_takes: false,
        groups: match cluster::current().await {
            Some(cluster) => registry::record(&cluster, id).await.map(|r| r.groups).unwrap_or_default(),
            None => Vec::new(),
        },
        placed_because: None,
        // A clone is of whose the machine it is made from is.
        tenant: tenants::of_machine(id).await.flatten(),
        force: req.force,
        arriving: None,
    };
    let answer = create_here(request).await;
    if holding {
        snapshots_busy().lock().unwrap().remove(id);
    }
    if answer.status().is_success() {
        let of = match &from {
            Some(snapshot) => format!(" as its snapshot {} has them", snapshot.name),
            None => String::new(),
        };
        events::note(events::Level::Info, Some((id, &s.name)), format!("Cloned: a new machine was made with a copy of its {copied} disk(s){of}."));
    }
    answer
}

/// `GET /api/vms/:id/snapshots`: the machine's snapshots, the oldest first.
async fn list_snapshots_h(Path(id): Path<String>) -> axum::response::Response {
    snapshots_asked(&id, snapshots::Ask::List).await
}

#[derive(serde::Deserialize)]
struct TakeSnapshotRequest {
    name: String,
    description: Option<String>,
    /// The memory of a running machine too: going back to the snapshot
    /// leaves the machine as it was at that moment, running.
    #[serde(default)]
    memory: bool,
}

/// `POST /api/vms/:id/snapshots`: keep a machine as it is now, every
/// disk of it, under a name. A running machine is stopped for the moment
/// that takes, and only where its disks' blocks can be shared.
async fn take_snapshot_h(Path(id): Path<String>, Json(req): Json<TakeSnapshotRequest>) -> axum::response::Response {
    snapshots_asked(&id, snapshots::Ask::Take { name: req.name, description: req.description, memory: req.memory }).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevertSnapshotQuery {
    /// Of a snapshot that holds memory, go back to its disks alone.
    #[serde(default)]
    disks_only: bool,
}

/// `POST /api/vms/:id/snapshots/:snap/revert`: put a stopped machine's
/// disks, processors and memory size back as the snapshot has them. What
/// the disks hold now is lost. The snapshot stays. One that holds the
/// machine's memory leaves it suspended at that moment, unless
/// `?disksOnly=true`.
async fn revert_snapshot_h(Path((id, snapshot)): Path<(String, String)>, axum::extract::Query(how): axum::extract::Query<RevertSnapshotQuery>) -> axum::response::Response {
    snapshots_asked(&id, snapshots::Ask::Revert { snapshot, disks_only: how.disks_only }).await
}

/// `DELETE /api/vms/:id/snapshots/:snap`: delete one snapshot. The
/// machine is not touched.
async fn delete_snapshot_h(Path((id, snapshot)): Path<(String, String)>) -> axum::response::Response {
    snapshots_asked(&id, snapshots::Ask::Delete { snapshot }).await
}

async fn snapshots_asked(id: &str, ask: snapshots::Ask) -> axum::response::Response {
    if let Some(answer) = registry::pass_on_with(id, "snapshots", serde_json::to_value(&ask).ok()).await {
        return answer;
    }
    snapshots_here(id, ask).await
}

async fn vm_snapshots_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(ask): Json<snapshots::Ask>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    snapshots_here(&id, ask).await
}

/// A snapshot as it is shown: what is kept of it, and what it holds in all.
fn snapshot_shown(snapshot: &snapshots::Snapshot) -> Value {
    let mut shown = serde_json::to_value(snapshot).unwrap_or(json!({}));
    shown["bytes"] = json!(snapshot.bytes());
    shown["sharedBlocks"] = json!(snapshot.disks.iter().all(|d| d.shared_blocks));
    shown
}

async fn snapshots_here(id: &str, ask: snapshots::Ask) -> axum::response::Response {
    let s = match VmState::load(id) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    if matches!(ask, snapshots::Ask::List) {
        // Of a machine on a store on a LUN, the record has them.
        let all = match cluster::current().await.filter(|_| snapshots_lun::on_a_lun(&s)) {
            Some(cluster) => snapshots_lun::list(&cluster, &s.id).await,
            // On a shared store that stopped answering this waits.
            None => tokio::task::spawn_blocking(move || snapshots::list(&s)).await.unwrap_or_default(),
        };
        return ok(all.iter().map(snapshot_shown).collect::<Vec<_>>()).into_response();
    }
    // To the end, whoever asked or not: a copy of a whole disk takes long,
    // and one cut short when its caller goes away would be work thrown away.
    let id = id.to_string();
    match events::spawn_for_who_asked(async move { snapshots_changed(&id, s, ask).await }).await {
        Ok(answer) => answer,
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("the snapshot ended badly: {e}")).into_response(),
    }
}

/// The machines a snapshot is being taken of, put back or deleted right
/// now on this node: one thing at a time for each.
fn snapshots_busy() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static BUSY: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    BUSY.get_or_init(Default::default)
}

async fn snapshots_changed(id: &str, s: VmState, ask: snapshots::Ask) -> axum::response::Response {
    if let Err(e) = on_this_node(id, None).await {
        return refused(e);
    }
    if !snapshots_busy().lock().unwrap().insert(id.to_string()) {
        return refused(registry::Refusal::NotNow(format!("something is being done with the snapshots of {} right now: wait for it to end", s.name)).into());
    }
    let about = (id.to_string(), s.name.clone());
    let done = snapshots_changed_now(id, s, ask).await;
    snapshots_busy().lock().unwrap().remove(id);
    match done {
        Ok((answer, said)) => {
            events::note(events::Level::Info, Some((&about.0, &about.1)), said);
            if answer.is_null() {
                StatusCode::NO_CONTENT.into_response()
            } else {
                ok(answer).into_response()
            }
        }
        Err(e) => refused(e),
    }
}

/// Off the threads that serve requests, with what went wrong there told
/// as it would be here.
async fn off_the_threads<T: Send + 'static>(work: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| anyhow::anyhow!("the snapshot ended badly: {e}"))?
}

/// What was done, as it is answered, and as it is noted.
async fn snapshots_changed_now(id: &str, mut s: VmState, ask: snapshots::Ask) -> anyhow::Result<(Value, String)> {
    let (name, who) = (s.name.clone(), events::asking());
    let not_now = |why: String| -> anyhow::Error { registry::Refusal::NotNow(why).into() };
    if replicated::boot_of(&s).is_some() || s.disks.iter().any(|d| d.path.starts_with("/dev/drbd")) {
        return Err(not_now(format!("{name} has a disk on a replicated store, and snapshots are not taken there yet")));
    }
    // A machine with a disk on a store on a LUN has its snapshots kept
    // another way, by the cluster.
    let on_a_lun = match snapshots_lun::on_a_lun(&s) {
        false => None,
        true => Some(cluster::current().await.ok_or_else(|| not_now(format!("{name} has a disk on a store of a cluster, and this node is in none")))?),
    };
    match ask {
        snapshots::Ask::List => unreachable!("answered before"),
        snapshots::Ask::Take { .. } if s.is_alive() && on_a_lun.is_some() => Err(not_now(format!(
            "{name} is running, and its disks are on a store on a LUN, where nothing shares blocks: a snapshot there is a whole copy of each disk, with the machine stopped all that time. Shut it down and take the snapshot then"
        ))),
        snapshots::Ask::Take { name: called, description, memory } if s.is_alive() => take_running(id, s, called, description, memory, who).await,
        snapshots::Ask::Take { name: called, description, memory } => {
            if vm::runner::is_suspended(id) {
                return Err(not_now(format!("{name} is suspended: part of what it had is in memory and not on its disks. Start it and shut it down first")));
            }
            if memory {
                return Err(registry::Refusal::Invalid(format!("{name} is not running, so it has nothing in memory to keep: take the snapshot without it")).into());
            }
            let started = std::time::Instant::now();
            let taken = match on_a_lun {
                Some(cluster) => snapshots_lun::take(&cluster, &s, &called, description, who).await?,
                None => off_the_threads(move || snapshots::take(&s, &called, description, who)).await?,
            };
            let how = if taken.disks.iter().all(|d| d.shared_blocks) { "sharing blocks with them" } else { "as whole copies" };
            Ok((snapshot_shown(&taken), format!("Snapshot {} taken: {} disk(s), {how}, in {:.1} s.", taken.name, taken.disks.len(), started.elapsed().as_secs_f64())))
        }
        snapshots::Ask::Revert { snapshot, disks_only } => {
            if s.is_alive() {
                return Err(not_now(format!("{name} is running: stop it first. Going back replaces its disks, which it is using")));
            }
            // A suspended machine goes back as a stopped one does: what it
            // had in memory goes the way of what its disks hold now.
            let was_suspended = vm::runner::is_suspended(id);
            let saved = std::path::PathBuf::from(vm::runner::saved_path(id));
            let (back, mut s) = match on_a_lun {
                Some(cluster) => {
                    let back = snapshots_lun::revert(&cluster, &mut s, &snapshot).await?;
                    (back, s)
                }
                None => {
                    off_the_threads(move || {
                        let back = snapshots::revert_with(&mut s, &snapshot, (!disks_only).then_some(saved.as_path()))?;
                        Ok((back, s))
                    })
                    .await?
                }
            };
            let with_memory = back.memory && !disks_only;
            if with_memory {
                // What a suspended machine is: `start` goes on from its memory.
                s.status = VmStatus::ShutOff;
                s.power_state = "Suspended".to_string();
                s.pid = None;
            } else if was_suspended {
                // Its memory was of disks that are no longer there.
                tokio::fs::remove_file(vm::runner::saved_path(id)).await.map_err(|e| anyhow::anyhow!("its disks are as the snapshot has them, but what it had in memory when it was suspended could not be removed ({e}): delete {} before starting it", vm::runner::saved_path(id)))?;
                s.power_state = "Stopped".to_string();
            }
            // The disks are as the snapshot has them already; if this
            // is not written the machine only keeps its size of now.
            s.update().map_err(|e| e.context("its disks are as the snapshot has them, but its processors and memory could not be written down"))?;
            let memory = match (back.memory, disks_only) {
                (true, false) => " It is suspended at that moment: starting it goes on from there.",
                (true, true) => " The memory the snapshot holds was left out, as asked: it starts afresh from those disks.",
                _ => "",
            };
            let mut answer = serde_json::to_value(&s).unwrap_or(json!({}));
            answer["wentBackWithMemory"] = json!(with_memory);
            Ok((answer, format!("Gone back to the snapshot {} of {}: {} disk(s) put back as they were, with {} processor(s) and {} MiB.{memory}", back.name, back.taken_at.format("%Y-%m-%d %H:%M UTC"), back.disks.len(), back.cpus, back.mem_mib)))
        }
        snapshots::Ask::Delete { snapshot } => {
            let gone = match on_a_lun {
                Some(cluster) => snapshots_lun::delete(&cluster, &s, &snapshot).await?,
                None => off_the_threads(move || snapshots::delete(&s, &snapshot)).await?,
            };
            Ok((Value::Null, format!("Snapshot {} deleted.", gone.name)))
        }
    }
}

/// A snapshot of a running machine: its monitor stops it, each disk's
/// blocks are shared with a copy, and it goes on. With `memory` the
/// monitor writes the machine out first, as it does to suspend it, and
/// then it is not ended but let go on.
async fn take_running(id: &str, s: VmState, called: String, description: Option<String>, memory: bool, who: Option<String>) -> anyhow::Result<(Value, String)> {
    use std::time::Duration;
    let not_now = |why: String| -> anyhow::Error { registry::Refusal::NotNow(why).into() };
    if s.nested_virt {
        return Err(not_now(format!(
            "{} may run virtual machines of its own, and a snapshot of such a machine while it runs has not been tried yet: shut it down and take it then",
            s.name
        )));
    }
    let paused = s.power_state == "Paused";
    if memory && paused {
        return Err(not_now(format!("{} is paused: continue it first, or take the snapshot without its memory", s.name)));
    }
    // Everything that can be refused is, before the machine is disturbed.
    let taking = {
        let s = s.clone();
        off_the_threads(move || snapshots::begin(&s, &called, description, true)).await?
    };
    let started = std::time::Instant::now();
    let stopped = if memory {
        // Stops the machine and writes it out. If it cannot, the monitor
        // lets the machine go on by itself.
        let save = format!("save {}", taking.memory_path().display());
        // One a person paused stays so after it: it is not noted as stopped for this.
        if paused { vm::runner::order(id, &save, Duration::from_secs(600)).await.map(Some) } else { stood::still(id, "a snapshot", &save, Duration::from_secs(600)).await.map(Some) }
    } else if paused {
        Ok(None)
    } else {
        stood::still(id, "a snapshot", "pause", Duration::from_secs(30)).await.map(|_| None)
    };
    let wrote = match stopped {
        Ok(wrote) => wrote,
        Err(e) => {
            // Whether or not it stopped: it is not left stopped for this.
            if !paused {
                let _ = stood::go_on(id, Duration::from_secs(30)).await;
            }
            let _ = tokio::task::spawn_blocking(move || taking.abandon()).await;
            return Err(e.context(format!("{} could not be stopped for the snapshot, and goes on as it was", s.name)));
        }
    };
    let made = {
        let s = s.clone();
        off_the_threads(move || taking.finish(&s, who, memory)).await
    };
    // Whatever came of it, the machine goes on, unless it was paused before.
    if !paused {
        if let Err(e) = stood::go_on(id, Duration::from_secs(30)).await {
            let mut left = s.clone();
            left.power_state = "Paused".to_string();
            let _ = left.update();
            let outcome = if made.is_ok() { "was taken" } else { "was not taken" };
            events::note(events::Level::Error, Some((id, &s.name)), format!("Stopped for a snapshot and could not be let go on: {e}. It is paused: caimanos vm continue {}.", s.name));
            anyhow::bail!("the snapshot {outcome}, but {} could not be let go on ({e}). It is paused: caimanos vm continue {}", s.name, s.name);
        }
    }
    let stopped_ms = started.elapsed().as_millis();
    let taken = made?;
    let mut shown = snapshot_shown(&taken);
    if !paused {
        shown["stoppedMs"] = json!(stopped_ms);
    }
    let with = match &wrote {
        Some(said) => format!(", and its memory ({said})"),
        None => String::new(),
    };
    let away = if paused { "It was paused and still is".to_string() } else { format!("It was stopped for {stopped_ms} ms") };
    Ok((shown, format!("Snapshot {} taken while running: {} disk(s), sharing blocks with them{with}. {away}.", taken.name, taken.disks.len())))
}

/// `POST /api/vms/:id/suspend`: save the machine to disk and end it.
/// Starting it goes on from where it was.
async fn suspend_vm_h(Path(id): Path<String>) -> axum::response::Response {
    if let Some(answer) = registry::pass_on(&id, "suspend").await {
        return answer;
    }
    suspend_here(&id).await
}

async fn suspend_here(id: &str) -> axum::response::Response {
    // To the end, whoever asked or not: between the monitor writing the
    // machine out and its being noted as suspended, a caller that goes
    // away must not leave a machine that looks running and is stopped.
    let id = id.to_string();
    match events::spawn_for_who_asked(async move { suspend_to_the_end(&id).await }).await {
        Ok(answer) => answer,
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("suspending ended badly: {e}")).into_response(),
    }
}

async fn suspend_to_the_end(id: &str) -> axum::response::Response {
    // For the cluster a suspended machine is a stopped one: nobody starts
    // it until asked.
    if let Err(e) = on_this_node(id, Some(registry::Desired::Stopped)).await {
        return refused(e);
    }
    match VmState::load(id) {
        Ok(mut s) => match vm::runner::suspend_vm(&mut s).await {
            Ok(said) => {
                events::note(events::Level::Info, Some((id, &s.name)), format!("Suspended to disk on this node: {said}. Starting it goes on from here."));
                ok(s).into_response()
            }
            Err(e) => {
                // Not suspended, so still meant to run.
                let _ = on_this_node(id, Some(registry::Desired::Running)).await;
                refused(e)
            }
        },
        Err(_) => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

#[derive(serde::Deserialize, serde::Serialize, Default)]
#[serde(default)]
struct StartRequest {
    /// Start it even if its node is left past the cluster's limits.
    force: bool,
}

/// `POST /api/vms/:id/start`. With `{"force": true}`, even where its node
/// has no room for it under the cluster's limits.
async fn start_vm_h(me: Option<axum::Extension<auth::Claims>>, Path(id): Path<String>, body: Option<Json<StartRequest>>) -> axum::response::Response {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    if let Some(no) = req.force.then(|| may_not_force(me.as_ref().map(|me| &me.0))).flatten() {
        return no;
    }
    // A machine of another member of the cluster: that member does it.
    if let Some(answer) = registry::pass_on_with(&id, "start", serde_json::to_value(&req).ok()).await {
        return answer;
    }
    start_here(&id, req.force).await
}

async fn start_here(id: &str, force: bool) -> axum::response::Response {
    let id = id.to_string();
    // A machine that is off takes no room in the count, so this is where
    // it is asked whether its node has room for it. One that is wanted
    // running already (it ended badly, or is being started twice) is
    // counted there and is not asked again.
    if let (Ok(s), Some(cluster)) = (VmState::load(&id), cluster::current().await) {
        let counted = registry::record(&cluster, &id).await.is_some_and(|r| r.desired == registry::Desired::Running);
        if !counted {
            if let Err(e) = registry::room_here(s.cpus as u32, s.mem_mib, Some(&id), force, "Being started").await {
                return refused(e);
            }
        }
    }
    if let Err(e) = on_this_node(&id, Some(registry::Desired::Running)).await {
        return refused(e);
    }
    monitor::started_by_hand(&id);
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    match restart_vm(&id, &hostname).await {
        Ok(s)  => ok(s).into_response(),
        Err(e) => refused(e),
    }
}

async fn force_stop_h(Path(id): Path<String>) -> axum::response::Response {
    // A machine of another member of the cluster: that member does it.
    if let Some(answer) = registry::pass_on(&id, "force-stop").await {
        return answer;
    }
    force_stop_here(&id).await
}

async fn force_stop_here(id: &str) -> axum::response::Response {
    let id = id.to_string();
    if let Err(e) = on_this_node(&id, Some(registry::Desired::Stopped)).await {
        return refused(e);
    }
    match VmState::load(&id) {
        Ok(mut s) => match kill_vm(&mut s) {
            Ok(_)  => ok(s).into_response(),
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        },
        Err(_) => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn delete_vm_h(Path(id): Path<String>) -> axum::response::Response {
    // A machine of another member of the cluster: that member does it.
    if let Some(answer) = registry::pass_on(&id, "delete").await {
        return answer;
    }
    delete_here(&id).await
}

async fn delete_here(id: &str) -> axum::response::Response {
    let id = id.to_string();
    if let Err(e) = on_this_node(&id, None).await {
        return refused(e);
    }
    if let Ok(mut s) = VmState::load(&id) {
        if s.status == VmStatus::Active { let _ = kill_vm(&mut s); }
    }
    // Its volumes made apart are detached and kept; those that go with it
    // are forgotten once it is gone.
    let going = match VmState::load(&id) {
        Ok(s) => match volumes::http::machine_going(&s).await {
            Ok(going) => going,
            Err(e) => return refused(e.context("nothing was deleted")),
        },
        Err(_) => vec![],
    };
    // One that starts from a volume on a LUN: that volume and the one of
    // its seed go first, and if they cannot the machine stays whole.
    if let Ok(s) = VmState::load(&id) {
        // Its snapshots there before it, for the same reason.
        if let Some(cluster) = cluster::current().await {
            if let Err(e) = snapshots_lun::remove_all(&cluster, &s).await {
                return refused(e.context("the machine was not deleted"));
            }
        }
        if let Err(e) = lvm::remove_boot_of(&s).await {
            return refused(e.context("the machine was not deleted"));
        }
        if let Err(e) = replicated::remove_boot_of(&s).await {
            return refused(e.context("the machine was not deleted"));
        }
    }
    // Removing a disk from the shared store crosses the network.
    let removed = {
        let id = id.clone();
        tokio::task::spawn_blocking(move || delete_vm(&id)).await
    };
    match removed {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("deleting the machine: {e}")).into_response(),
    }
    volumes::http::machine_gone(going).await;
    usage_history::forget_everywhere(&id).await;
    capture::forget(&id);
    alerts::forget(&id);
    // Its tap and its address on this node. They used to stay behind.
    vm::runner::cni_del(&id).await;
    // Gone from this node; now from the cluster's record, with its address.
    match registry::deleted(&id).await {
        Ok(_)  => (StatusCode::NO_CONTENT, "").into_response(),
        Err(e) => refused(e.context(format!("{id} was deleted here, but the cluster's record still lists it"))),
    }
}

/// What another member passes on to this one: a change to one of this
/// node's machines. Shown the cluster's secret, not a user's token.
async fn vm_action_for_peers(headers: axum::http::HeaderMap, Path((id, action)): Path<(String, String)>, body: Option<Json<Value>>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match action.as_str() {
        "stop" => stop_here(&id).await,
        "suspend" => suspend_here(&id).await,
        "reboot" => reboot_here(&id).await,
        "reset" => reset_here(&id).await,
        "pause" => hold_here(&id, true).await,
        "continue" => hold_here(&id, false).await,
        "start" => start_here(&id, body.is_some_and(|Json(b)| b["force"] == true)).await,
        "force-stop" => force_stop_here(&id).await,
        "delete" => delete_here(&id).await,
        // A machine that was just moved here.
        "arrive" => match registry::arrive_now(&id).await {
            Ok(_) => StatusCode::NO_CONTENT.into_response(),
            Err(e) => refused(e),
        },
        _ => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct MoveRequest {
    /// The member to move the machine to: its address or the host in it.
    node: String,
    /// For a running machine: how to move it.
    #[serde(flatten)]
    how: registry::HowToMove,
}

/// `POST /api/vms/:id/move`: hand a stopped machine to another member.
async fn move_vm_h(me: Option<axum::Extension<auth::Claims>>, Path(id): Path<String>, Json(req): Json<MoveRequest>) -> axum::response::Response {
    if let Some(no) = req.how.force.then(|| may_not_force(me.as_ref().map(|me| &me.0))).flatten() {
        return no;
    }
    // Only its owner can give it away.
    if let Some(answer) = registry::pass_on_with(&id, "move", serde_json::to_value(&req).ok()).await {
        return answer;
    }
    move_here(&id, &req.node, &req.how).await
}

async fn move_here(id: &str, to: &str, how: &registry::HowToMove) -> axum::response::Response {
    // In a task of its own, to the end: whoever asked may stop listening
    // (another node that asked for it and lost the link, a client that
    // gave up), and a move left in the middle with nobody running it is
    // a machine noted as going somewhere that nobody is taking there.
    let (id, to, how) = (id.to_string(), to.to_string(), how.clone());
    match events::spawn_for_who_asked(async move { registry::move_away(&id, &to, &how).await }).await {
        Ok(Ok(moved)) => ok(moved).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &format!("the move ended badly: {e}")).into_response(),
    }
}

/// Between members, for carrying a running machine from one to another:
/// what this node can take, the saved machine as it comes, the order to
/// go on from it, and the order to drop it.
async fn fit_for_peers(headers: axum::http::HeaderMap) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(registry::fit_here()).into_response()
}

async fn vm_saved_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, body: axum::body::Body) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match registry::receive_saved(&id, body).await {
        Ok(came) => Json(came).into_response(),
        Err(e) => refused(e),
    }
}

async fn vm_resume_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match registry::resume_arrived(&id).await {
        Ok(state) => {
            events::note(events::Level::Info, Some((&id, &state.name)), "Arrived running from another node, and went on from where it was.");
            ok(state).into_response()
        }
        Err(e) => refused(e),
    }
}

/// And for moving one without stopping it: get ready to receive it, the
/// two directions of what its monitors say to each other, and the word
/// that it has landed.
async fn vm_expect_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(expected): Json<registry::Expect>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match registry::expect(&id, expected).await {
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Ok(Some(direct)) => Json(json!({ "direct": direct })).into_response(),
        Err(e) => refused(e),
    }
}

async fn vm_conduit_in_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, body: axum::body::Body) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match registry::conduit_in(&id, body).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refused(e),
    }
}

async fn vm_conduit_out_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match registry::conduit_out(&id).await {
        Ok(body) => axum::response::Response::new(body),
        Err(e) => refused(e),
    }
}

/// Whether a machine runs on this node right now, for a member that was
/// moving it here and has to know.
async fn vm_here_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let state = registry::presence(&id).await;
    Json(serde_json::json!({ "state": state, "running": state == "running" })).into_response()
}

async fn vm_landed_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match registry::landed(&id).await {
        Ok(state) => {
            events::note(events::Level::Info, Some((&id, &state.name)), "Arrived from another node without stopping, and runs here now.");
            ok(state).into_response()
        }
        Err(e) => refused(e),
    }
}

async fn vm_discard_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    registry::discard_saved(&id).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn vm_move_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(req): Json<MoveRequest>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    move_here(&id, &req.node, &req.how).await
}


/// What another member reads from one of this node's machines.
async fn vm_read_for_peers(headers: axum::http::HeaderMap, Path((id, what)): Path<(String, String)>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match what.as_str() {
        "console" => logs_here(&id),
        "screen" => screen::here(&id).await,
        _ => err(StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// A machine another member was asked to create on this node.
async fn vm_create_for_peers(headers: axum::http::HeaderMap, Json(req): Json<CreateVmRequest>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    create_here(req).await
}

/// Before changing a machine: in a cluster it must be this node's and this
/// node must be with the majority; `desired` is then written to the record
/// before anything is done, so the record never says less than was asked.
async fn on_this_node(id: &str, desired: Option<registry::Desired>) -> anyhow::Result<()> {
    registry::may_change(id).await?;
    match desired {
        Some(desired) => registry::wanted(id, desired).await,
        None => Ok(()),
    }
}

/// The end of the serial console log the VMM keeps, oldest line first.
async fn vm_logs(Path(id): Path<String>) -> axum::response::Response {
    // The text is on the node that runs the machine.
    if let Some(answer) = registry::pass_on(&id, "console").await {
        return answer;
    }
    logs_here(&id)
}

/// `GET /api/vms/:id/console/screen`: what is on the machine's screen, as
/// a PNG. Under `/console` because it is one: whoever may not read the
/// serial console may not look at the screen either.
async fn vm_screen(Path(id): Path<String>) -> axum::response::Response {
    if let Some(answer) = registry::pass_on(&id, "screen").await {
        return answer;
    }
    screen::here(&id).await
}

/// `POST /api/vms/:id/console/input`: keys pressed and the mouse moved,
/// for a machine with a screen. What was typed is not kept anywhere: the
/// audit has who did it and to which machine, as for any change.
async fn vm_input(Path(id): Path<String>, Json(input): Json<screen::Input>) -> axum::response::Response {
    if let Some(answer) = registry::pass_on_with(&id, "input", serde_json::to_value(&input).ok()).await {
        return answer;
    }
    screen::input_here(&id, input).await
}

async fn vm_input_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, Json(input): Json<screen::Input>) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    screen::input_here(&id, input).await
}

fn logs_here(id: &str) -> axum::response::Response {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 64 * 1024;
    if id.contains('/') || id.contains("..") {
        return ok(Vec::<String>::new()).into_response();
    }
    let mut tail = Vec::new();
    if let Ok(mut file) = std::fs::File::open(format!("/var/lib/caiman/vms/{id}/console.log")) {
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = file.seek(SeekFrom::Start(len.saturating_sub(TAIL)));
        let _ = file.take(TAIL).read_to_end(&mut tail);
    }
    let text = String::from_utf8_lossy(&tail);
    let mut lines: Vec<&str> = text.lines().collect();
    if tail.len() as u64 == TAIL && !lines.is_empty() {
        lines.remove(0); // cut mid-line
    }
    let from = lines.len().saturating_sub(200);
    ok(lines[from..].to_vec()).into_response()
}

async fn get_cluster_real() -> Json<Value> {
    let mut vms = VmState::list_all();
    for vm in &mut vms { vm.reconcile(); }
    let m = NodeMetrics::collect(vms.len());
    let sigma = (m.cpu_usage_pct / 100.0 - 0.5).abs() * 0.2;
    Json(json!({
        "nodes": [m], "vms": vms,
        "balanceSigma": sigma, "drsMode": "FullyAutomated",
        "totalCpuPct": m.cpu_usage_pct, "xdpThroughputGbps": 0.0
    }))
}

/// `POST /api/vms/:id/migrate`: moving a running machine to another node
/// without stopping it. Not there yet, and said so: this route used to
/// call a program that does not exist.
async fn migrate_vm(Path(_id): Path<String>) -> impl IntoResponse {
    err(StatusCode::NOT_IMPLEMENTED, "Moving a running machine is not there yet. Stop it and use move, on a machine of the shared store.")
}

async fn health() -> Json<Value> {
    let demo = is_demo();
    Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION"), "demo": demo }))
}

async fn drs() -> Json<Value> {
    Json(json!({ "recommendations": [], "balanceSigma": 0.0 }))
}

// - Main -

#[tokio::main]
async fn main() {
    // Without this, "--version" was ignored and the server started.
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("caiman-api {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // The guard of a change to the node's network: no server, no runtime
    // of the API's, nothing that needs the network.
    if std::env::args().nth(1).as_deref() == Some("net-guard") {
        let dir = std::env::args().nth(2).unwrap_or_default();
        std::process::exit(tokio::task::spawn_blocking(move || rewire::guard(&dir)).await.unwrap_or(1));
    }
    if std::env::args().nth(1).as_deref() == Some("set-admin-password") {
        // On a thread of its own: it waits for the API, and must not do so
        // on the runtime.
        let done = std::thread::spawn(auth::set_admin_password_from_stdin).join().unwrap_or_else(|_| Err(std::io::Error::other("it stopped unexpectedly")));
        if let Err(e) = done {
            eprintln!("caiman-api: {e}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("cluster") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        if let Err(e) = cluster::command(&args).await {
            eprintln!("caiman-api: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let demo_mode = is_demo();
    auth::anyone_may_look(demo_mode);
    info!("caiman-api v{} -- demo_mode={}", env!("CARGO_PKG_VERSION"), demo_mode);

    let cors = CorsLayer::permissive();
    // CAIMAN_API_LISTEN moves the listener, e.g. "127.0.0.1:8765" to keep the
    // API off the network, or another port to run a second instance.
    let listen = std::env::var("CAIMAN_API_LISTEN").unwrap_or_else(|_| "0.0.0.0:8765".into());
    let addr: SocketAddr = match listen.parse() {
        Ok(addr) => addr,
        Err(e) => { eprintln!("CAIMAN_API_LISTEN={listen}: {e}"); std::process::exit(1); }
    };

    // - Public routes (no token needed) -
    let public = Router::new()
        .route("/health",          get(health))
        .route("/auth/bootstrap",  post(auth::bootstrap_token))
        .route("/auth/token",      post(auth::generate_token))
        .route("/api/vms/:id/console/ws", get(vm_console_ws))
        .route("/api/vms/:id/console/screen/ws", get(vm_screen_ws));

    if demo_mode {
        let store: SharedDemo = Arc::new(RwLock::new(DemoStore::new()));

        let protected = Router::new()
            .route("/api/vms",                        get(demo_list_vms).post(demo_create_vm))
            .route("/api/vms/:id",                    get(demo_get_vm).delete(demo_delete_vm))
            .route("/api/vms/:id/start",              post(demo_start_vm))
            .route("/api/vms/:id/stop",               post(demo_stop_vm))
            .route("/api/vms/:id/force-stop",         post(demo_stop_vm))
            .route("/api/nodes",                      get(demo_nodes))
            .route("/api/cluster",                    get(demo_cluster))
            .route("/api/drs/recommendations",        get(drs))
            .route("/api/import/discover",                post(import::discover))
            .route("/api/import/vm",                      post(import::import_vm))
            .layer(middleware::from_fn(auth::require_auth))
            .with_state(store);

        let app = Router::new()
            .merge(public)
            .merge(protected)
            .fallback(ui::serve)
            .layer(cors);

        tokio::spawn(auth::local::run());
        info!("DEMO MODE -- listening on {addr}");
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => { eprintln!("Failed to bind {addr}: {e}"); std::process::exit(1); }
        };
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();

    } else {
        let _ = std::fs::create_dir_all("/var/run/caiman");
        // Somewhere for the administrator to put images to import.
        let _ = std::fs::create_dir_all(import::local::IMPORTS_DIR);
        // Guests that do not read cloud-init get their reserved address this way.
        dhcp::spawn();
        // A node that is a member of a cluster takes its place again.
        cluster::resume().await;
        // In a cluster: start what should be running, enter what is not
        // in the record yet.
        tokio::spawn(registry::run());
        // What happened, written where every node can read it.
        tokio::spawn(events::run());
        tokio::spawn(audit::run());
        // The cluster's times, before the guard acts on them.
        tokio::spawn(timing::run());
        // A cluster founded before clusters had an identifier gets one.
        tokio::spawn(identity::run());
        tokio::spawn(tenants::run());
        tokio::spawn(tenants::say_so());
        // And the clusters linked with this one are asked how they are.
        tokio::spawn(links::run());
        tokio::spawn(usage::run());
        // What each card of each machine carries.
        tokio::spawn(traffic::run());
        // What is too much for too long, said once and until it is over.
        tokio::spawn(alerts::run());
        // And told outside, to whoever is not looking at the console.
        tokio::spawn(alerts_out::run());
        tokio::spawn(backups::run());
        tokio::spawn(moving::run());
        tokio::spawn(stood::run());
        tokio::spawn(backup_plans::run());
        // Sessions and the administrator password, the cluster's when there is one.
        tokio::spawn(auth::run());
        tokio::spawn(auth::sources::run());
        // The cluster's address, on this node while it leads.
        tokio::spawn(address::run());
        // What this node has for external networks, for the cluster to know.
        tokio::spawn(networks::run());
        tokio::spawn(reach::run());
        tokio::spawn(uplink::run());
        tokio::spawn(rewire::run());
        // The machines' own network, joined to the other nodes'.
        tokio::spawn(overlay::run());
        tokio::spawn(inner::run());
        tokio::spawn(crypt::run());
        // What may reach each machine: the table of rules, as the record says.
        tokio::spawn(firewall::run());
        // A machine whose monitor died on a healthy node is started again.
        tokio::spawn(monitor::run());
        // What keeps two nodes from running one machine: see guard.rs.
        tokio::spawn(guard::run());
        // Disks given before volumes existed, entered as volumes.
        tokio::spawn(volumes::http::run());
        // How this node's disk stands, for the other nodes to show.
        tokio::spawn(space::run());
        tokio::spawn(stores::run());
        // What this node sees of a SAN, and its sessions to the cluster's targets.
        tokio::spawn(san::run());
        // Volumes on a LUN are active only where their machine runs.
        tokio::spawn(lvm::run());
        // This node's part of every replicated volume stays up.
        tokio::spawn(replicated::run());
        // Stopped on purpose (systemctl stop, an update): say so before going.
        tokio::spawn(async {
            use tokio::signal::unix::{signal, SignalKind};
            if let Ok(mut term) = signal(SignalKind::terminate()) {
                term.recv().await;
                // First, and fast: the next leader takes the address at once.
                address::let_go().await;
                guard::going_down().await;
                std::process::exit(0);
            }
        });

        let protected = Router::new()
            .route("/api/vms",                        get(list_vms).post(create_vm))
            .route("/api/vms/:id",                    get(get_vm).put(resize_vm_h).delete(delete_vm_h))
            .route("/api/vms/:id/start",              post(start_vm_h))
            .route("/api/vms/:id/stop",               post(stop_vm_h))
            .route("/api/vms/:id/reboot",             post(reboot_vm_h))
            .route("/api/vms/:id/reset",              post(reset_vm_h))
            .route("/api/vms/:id/pause",              post(pause_vm_h))
            .route("/api/vms/:id/continue",           post(continue_vm_h))
            .route("/api/vms/:id/clone",              post(clone_vm_h))
            .route("/api/vms/:id/disks",              get(list_disks_h).post(add_disk_h))
            .route("/api/vms/:id/disks/:disk",        delete(remove_disk_h))
            .route("/api/vms/:id/nics",               get(list_nics_h).post(add_nic_h))
            .route("/api/vms/:id/nics/:n",            delete(remove_nic_h).put(limit_nic_h))
            .route("/api/vms/:id/nics/trunk",         post(add_trunk_h))
            .route("/api/vms/:id/nics/:n/mirror",     axum::routing::put(mirror_nic_h).delete(unmirror_nic_h))
            .route("/api/vms/:id/nics/:n/capture",    post(capture::start_h).get(capture::look_h).delete(capture::stop_h))
            .route("/api/vms/:id/nics/:n/capture/file", get(capture::file_h))
            .route("/api/vms/:id/snapshots",          get(list_snapshots_h).post(take_snapshot_h))
            .route("/api/vms/:id/snapshots/:snap",    delete(delete_snapshot_h))
            .route("/api/vms/:id/snapshots/:snap/revert", post(revert_snapshot_h))
            .route("/api/volumes",                    get(volumes::http::list).post(volumes::http::create))
            .route("/api/volumes/space",              get(space::get))
            .route("/api/volumes/:id",                get(volumes::http::get).delete(volumes::http::delete))
            .route("/api/volumes/:id/attach",         post(volumes::http::attach))
            .route("/api/volumes/:id/detach",         post(volumes::http::detach))
            .route("/api/vms/:id/suspend",            post(suspend_vm_h))
            .route("/api/vms/:id/force-stop",         post(force_stop_h))
            .route("/api/vms/:id/move",               post(move_vm_h))
            .route("/api/vms/:id/send",               post(moving::send))
            .route("/api/arrivals",                   post(moving::begin))
            .route("/api/arrivals/:id",               delete(moving::give_up))
            .route("/api/arrivals/:id/finish",        post(moving::finish))
            .route("/api/arrivals/:id/receive",       post(moving::receive))
            .route("/api/arrivals/:id/landed",        post(moving::landed))
            .route("/api/arrivals/:id/disks/:disk/:n", axum::routing::put(moving::put_piece).layer(axum::extract::DefaultBodyLimit::max(moving::PIECE_BODY)))
            .route("/api/vms/:id/console",            get(vm_logs))
            .route("/api/vms/:id/console/screen",     get(vm_screen))
            .route("/api/vms/:id/console/input",      post(vm_input))
            .route("/api/vms/:id/migrate",            post(migrate_vm))
            .route("/api/nodes",                      get(cluster::nodes))
            .route("/api/nodes/network",              get(uplink::list))
            .route("/api/nodes/:node/drain",          get(drain::status).post(drain::drain))
            .route("/api/nodes/:node/drain/stop",     post(drain::stop))
            .route("/api/nodes/:node/resume",         post(drain::resume))
            .route("/api/nodes/:node/bridge",         get(rewire::show).post(rewire::make))
            .route("/api/nodes/:node/bridge/keep",    post(rewire::keep))
            .route("/api/nodes/:node/bridge/back",    post(rewire::back))
            .route("/api/nodes/:node/bond",           get(rewire::show_bond).post(rewire::make_bond))
            .route("/api/nodes/:node/mtu",            get(rewire::show_mtu).post(rewire::make_mtu))
            .route("/api/nodes/:node/restart",        post(power::restart))
            .route("/api/nodes/:node/shutdown",       post(power::shutdown))
            .route("/api/nodes/:node",                axum::routing::delete(power::remove))
            .route("/api/cluster",                    get(get_cluster_real))
            .route("/api/cluster/members",            get(cluster::members))
            .route("/api/cluster/storage",            get(stores::status))
            .route("/api/stores",                     get(stores::list).post(stores::add))
            .route("/api/stores/:id",                 delete(stores::remove))
            .route("/api/replicated/stores",          get(replicated::list).post(replicated::add))
            .route("/api/replicated/stores/:id",      get(replicated::get).delete(replicated::remove))
            .route("/api/replicated/stores/:id/pools", post(replicated::pool_add))
            .route("/api/replicated/stores/:id/pools/:node", delete(replicated::pool_remove))
            .route("/api/san/nodes",                  get(san::nodes))
            .route("/api/san/luns",                   get(san::all_luns))
            .route("/api/san/targets",                get(san::list_targets).post(san::add_target))
            .route("/api/san/targets/:id",            delete(san::remove_target))
            .route("/api/san/rescan",                 post(san::rescan_all))
            .route("/api/events",                     get(events::list))
            .route("/api/usage/nodes/:node",          get(usage_history::node))
            .route("/api/usage/vms/:id",              get(usage_history::vm))
            .route("/api/usage/vms/:id/network",      get(usage_history::vm_network))
            .route("/api/usage/cluster",              get(usage_history::cluster))
            .route("/api/alerts",                     get(alerts::list))
            .route("/api/alerts/seen",                post(alerts::mark_seen))
            .route("/api/alerts/rules",               get(alerts::list_rules).post(alerts::add_rule))
            .route("/api/alerts/rules/:id",           axum::routing::put(alerts::change_rule).delete(alerts::remove_rule))
            .route("/api/alerts/notice",              get(alerts_out::show).put(alerts_out::set).delete(alerts_out::remove))
            .route("/api/alerts/notice/test",         post(alerts_out::test))
            .route("/api/gpus",                       get(gpu::list))
            .route("/api/audit",                      get(audit::list))
            .route("/api/audit/verify",               get(audit::check))
            .route("/api/logs",                       get(logs::list))
            .route("/api/vms/:id/backups",            post(backups::take))
            .route("/api/backups",                    get(backups::list))
            .route("/api/backups/stores",             get(backups::stores).post(backups::add))
            .route("/api/backups/stores/:id",         delete(backups::remove))
            .route("/api/backups/stores/:id/clean",   post(backups::clean))
            .route("/api/backups/plans",              get(backup_plans::list).post(backup_plans::add))
            .route("/api/backups/plans/:id",          axum::routing::put(backup_plans::change).delete(backup_plans::remove))
            .route("/api/backups/plans/:id/run",      post(backup_plans::run_now))
            .route("/api/backups/key",                get(backup_key::show).post(backup_key::make))
            .route("/api/backups/key/export",         post(backup_key::export))
            .route("/api/backups/key/import",         post(backup_key::import))
            .route("/api/backups/running",            get(backups::going))
            .route("/api/backups/running/:id",        delete(backups::call_off))
            .route("/api/backups/:id",                get(backups::show).put(backups::protect).delete(backups::delete))
            .route("/api/backups/:id/verify",         post(backups::verify))
            .route("/api/backups/:id/copy",           post(backups::copy))
            .route("/api/backups/:id/lock",           post(backups::lock))
            .route("/api/backups/:id/restore",        post(backups::restore))
            .route("/api/backups/:id/restore-over",   post(backups::restore_over))
            .route("/api/cluster/timing",             get(timing::get).put(timing::put))
            .route("/api/cluster/identity",           get(identity::get).put(identity::put))
            .route("/api/links",                      get(links::list).post(links::make))
            .route("/api/links/invitation",           post(links::invite))
            .route("/api/links/:cluster",             axum::routing::put(links::grant).delete(links::undo))
            .route("/api/links/:cluster/refresh",     post(links::refresh))
            // This cluster and the linked ones, in one answer.
            .route("/api/everywhere/clusters",        get(everywhere::clusters))
            .route("/api/everywhere/:what",           get(everywhere::list))
            // Something of a linked cluster, asked through this one.
            .route("/api/at/:cluster/*rest",          axum::routing::any(passes::through))
            .route("/api/networks",                   get(networks::list).post(networks::create))
            .route("/api/networks/:name",             axum::routing::delete(networks::delete))
            .route("/api/networks/:name/check",       post(reach::check))
            .route("/api/firewall",                   get(firewall::list))
            .route("/api/firewall/groups",            post(firewall::create_group))
            .route("/api/firewall/groups/:name",      axum::routing::delete(firewall::delete_group).put(firewall::update_group))
            .route("/api/firewall/groups/:name/rules", post(firewall::add_rule).put(firewall::set_rules))
            .route("/api/firewall/groups/:name/rules/:id", axum::routing::delete(firewall::remove_rule).put(firewall::change_rule))
            .route("/api/firewall/machines/:id",      axum::routing::put(firewall::set_machine))
            .route("/api/firewall/machines/:id/dropped", get(firewall::dropped))
            .route("/api/cluster/security",           get(cluster::security).put(cluster::make_secure))
            .route("/api/cluster/overlay",            get(overlay::get))
            .route("/api/cluster/encryption",         get(crypt::get).put(crypt::put))
            .route("/api/cluster/placement",          get(placement_h))
            .route("/api/drs",                        get(drs::get).put(drs::put))
            .route("/api/drs/apply",                  post(drs::apply))
            .route("/api/vms/:id/placement",          axum::routing::put(vm_rules))
            .route("/api/images",                     get(images::list))
            .route("/api/images/:name/share",         post(images::share))
            .route("/api/cluster/address",            get(address::get).put(address::put))
            .route("/api/auth/admin-password",        axum::routing::put(auth::set_admin_password))
            .route("/api/auth/me",                    get(auth::users::me))
            .route("/api/auth/password",              axum::routing::put(auth::users::change_mine))
            .route("/api/auth/sources",               get(auth::sources::list).post(auth::sources::create))
            .route("/api/auth/sources/:name",         axum::routing::put(auth::sources::change).delete(auth::sources::remove))
            .route("/api/auth/sources/:name/test",    post(auth::sources::test))
            .route("/api/auth/sources/:name/recheck", post(auth::sources::recheck))
            .route("/api/auth/tokens",                get(auth::tokens::list).post(auth::tokens::create))
            .route("/api/auth/tokens/:which",         axum::routing::put(auth::tokens::change).delete(auth::tokens::remove))
            .route("/api/tenant",                     get(tenants::mine))
            .route("/api/tenants",                    get(tenants::list).post(tenants::create))
            .route("/api/tenants/:name",              get(tenants::get).put(tenants::change).delete(tenants::remove))
            .route("/api/tenants/:name/machines/:id", axum::routing::put(give_machine_h))
            .route("/api/tenants/:name/networks/:network", axum::routing::put(tenants::allow_network).delete(tenants::disallow_network))
            .route("/api/users",                      get(auth::users::list).post(auth::users::create))
            .route("/api/users/:name",                axum::routing::put(auth::users::change).delete(auth::users::remove))
            .route("/api/users/:name/password",       axum::routing::put(auth::users::give_password))
            .route("/api/cluster/init",               post(cluster::init))
            .route("/api/cluster/join",               post(cluster::join))
            .route("/api/cluster/token",              get(cluster::join_token))
            .route("/api/drs/recommendations",        get(drs))
            .route("/api/import/discover",                post(import::discover))
            .route("/api/import/vm",                      post(import::import_vm))
            .route("/api/imports",                    get(import::local::list_jobs).post(import::local::start))
            .route("/api/imports/files",              get(import::local::list_files))
            .route("/api/imports/:id",                get(import::local::get_job));
        // The same API attends whoever comes from a linked cluster with a
        // pass, past the door that asks for a session of this one.
        passes::serve(protected.clone());
        let protected = protected.layer(middleware::from_fn(auth::require_auth));

        // The members' own routes: guarded by the cluster secret, not by a
        // user's token.
        let peers = Router::new()
            .route("/cluster/raft/*call", axum::routing::any(cluster::peers))
            .route("/cluster/node", get(cluster::node_for_peers))
            .route("/cluster/gpus", get(gpu::for_peers))
            .route("/cluster/audit", get(audit::for_peers))
            .route("/cluster/audit/verify", get(audit::check_for_peers))
            .route("/cluster/logs", get(logs::for_peers))
            .route("/cluster/usage/:key", get(usage_history::for_peers).delete(usage_history::forget_for_peers))
            .route("/cluster/vms", get(registry::vms_for_peers).post(vm_create_for_peers))
            .route("/cluster/vms/:id/:action", post(vm_action_for_peers).get(vm_read_for_peers))
            .route("/cluster/vms/:id/console/ws", get(vm_console_ws_for_peers))
            .route("/cluster/vms/:id/console/screen/ws", get(vm_screen_ws_for_peers))
            .route("/cluster/vms/:id/move", post(vm_move_for_peers))
            .route("/cluster/vms/:id/send", post(moving::send_for_peers))
            .route("/cluster/drain/:action", post(drain::for_peers))
            .route("/cluster/power/:how", post(power::for_peers))
            .route("/cluster/bridge/:what", post(rewire::for_older_peers))
            .route("/cluster/rewire/:kind/:what", post(rewire::for_peers))
            .route("/cluster/vms/:id/resize", post(vm_resize_for_peers))
            .route("/cluster/fit", get(fit_for_peers))
            .route("/cluster/vms/:id/saved", post(vm_saved_for_peers))
            .route("/cluster/vms/:id/resume", post(vm_resume_for_peers))
            .route("/cluster/vms/:id/discard", post(vm_discard_for_peers))
            .route("/cluster/vms/:id/expect", post(vm_expect_for_peers))
            .route("/cluster/vms/:id/conduit", post(vm_conduit_in_for_peers).get(vm_conduit_out_for_peers))
            .route("/cluster/vms/:id/landed", post(vm_landed_for_peers))
            .route("/cluster/vms/:id/here", get(vm_here_for_peers))
            .route("/cluster/vms/:id/clone", post(vm_clone_for_peers))
            .route("/cluster/vms/:id/disks", post(vm_disks_for_peers))
            .route("/cluster/vms/:id/nics", post(vm_nics_for_peers))
            .route("/cluster/vms/:id/capture", post(capture::for_peers))
            .route("/cluster/vms/:id/input", post(vm_input_for_peers))
            .route("/cluster/vms/:id/capture/:n/file", get(capture::file_for_peers))
            .route("/cluster/vms/:id/snapshots", post(vm_snapshots_for_peers))
            .route("/cluster/vms/:id/backups", post(backups::take_for_peers))
            .route("/cluster/backups/:id/restore", post(backups::restore_for_peers))
            .route("/cluster/vms/:id/backups/:backup/over", post(backups::over_for_peers))
            .route("/cluster/backups/running", get(backups::going_for_peers))
            .route("/cluster/backups/running/:id", delete(backups::call_off_for_peers))
            .route("/cluster/vms/:id/volumes", post(volumes::http::machine_for_peers))
            .route("/cluster/volumes", post(volumes::http::create_for_peers))
            .route("/cluster/volumes/:id/delete", post(volumes::http::delete_for_peers))
            .route("/cluster/storage", get(stores::for_peers))
            .route("/cluster/replicated/here", get(replicated::here_for_peers))
            .route("/cluster/replicated/volumes/:id", get(replicated::volume_for_peers))
            .route("/cluster/replicated/stores/:id/pools", post(replicated::pool_add_for_peers))
            .route("/cluster/replicated/stores/:id/pools/remove", post(replicated::pool_remove_for_peers))
            .route("/cluster/replicated/:part", post(replicated::part_for_peers))
            .route("/cluster/firewall/dropped/:id", get(firewall::dropped_for_peers))
            .route("/cluster/firewall/changed", post(firewall::changed_for_peers))
            .route("/cluster/firewall/carried/:id", post(firewall::carried_for_peers))
            .route("/cluster/firewall/forget/:ip", post(firewall::forget_for_peers))
            .route("/cluster/firewall/own/:id", get(firewall::own_for_peers))
            .layer(middleware::from_fn(events::asked_through_a_member));

        // What a cluster linked with this one asks of it. Each decides,
        // by the key the caller showed, whether to answer; none is given
        // the cluster's secret, so nothing here passes for a member's call.
        let linked = Router::new()
            .route("/link/make", post(links::make_for_peers))
            .route("/link/hello", post(links::hello_for_peers))
            .route("/link/again", post(links::again_for_peers))
            .route("/link/bye", post(links::bye_for_peers))
            .route(&format!("{}/*rest", passes::FOR_PEERS), axum::routing::any(passes::for_peers))
            .layer(axum::middleware::from_fn(links::secure_port_only));

        // The members' own port serves what members ask of each other,
        // what linked clusters ask, and nothing else.
        cluster::serve_members(peers.clone().merge(linked.clone()));

        let app = Router::new()
            .merge(public)
            .merge(protected)
            .merge(peers)
            .merge(linked)
            // Whatever is not the API is Havana, the console.
            .fallback(ui::serve)
            .layer(cors)
            // Once the cluster has moved to its secure port, members are
            // heard there and not here.
            .layer(middleware::from_fn(cluster::members_only_at_their_port));

        tokio::spawn(auth::local::run());
        info!("PRODUCTION MODE -- listening on {addr}");
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => { eprintln!("Failed to bind {addr}: {e}"); std::process::exit(1); }
        };
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
    }
}

// - WebSocket console handler -
/// The console is a root shell on the VM. Browsers cannot put a header on a
/// WebSocket request, so the token travels as `?token=`; it must be an
/// administrator's or an operator's.
async fn vm_console_ws(
    Path(id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    from: Option<axum::extract::ConnectInfo<SocketAddr>>,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    const REFUSAL: &str = "console access needs the token of an administrator or an operator";
    let claims = query.get("token").and_then(|t| auth::session_of(t));
    let is_admin = claims.as_ref().is_some_and(|claims| auth::is_allowed(&claims.role, &axum::http::Method::GET, "/api/vms/-/console/ws"));
    // An account of a tenant opens the console of the tenant's machines
    // and of no other: this door is not behind the one that checks it.
    let is_admin = is_admin
        && match claims.as_ref().and_then(|claims| claims.tenant.clone()) {
            Some(tenant) => tenants::is_open(&tenant) && tenants::of_machine(&id).await.flatten().as_deref() == Some(tenant.as_str()),
            None => true,
        };
    // Who opens a root shell on a machine is in the audit, and who tried.
    let from = from.map(|from| from.0);
    let about = audit::machine_named(&id).await;
    if !is_admin {
        audit::console(from, &id, about, claims.as_ref(), StatusCode::UNAUTHORIZED, Some(REFUSAL));
        return (StatusCode::UNAUTHORIZED, REFUSAL).into_response();
    }
    audit::console(from, &id, about, claims.as_ref(), StatusCode::SWITCHING_PROTOCOLS, None);
    // A machine of another member: its console is there, so this node
    // stands between the browser and that member.
    if let Some(addr) = registry::owner_elsewhere(&id).await {
        return ws.on_upgrade(move |socket| console_through(socket, addr, id, "console/ws"));
    }
    ws.on_upgrade(move |socket| handle_console(socket, id))
}

/// `GET /api/vms/:id/console/screen/ws`: the machine's screen as it
/// changes, and its keyboard and mouse (see `screen.rs`). The same door
/// as the serial console, with the same people let through it and the
/// same line in the audit: it is a console.
async fn vm_screen_ws(
    Path(id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    from: Option<axum::extract::ConnectInfo<SocketAddr>>,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    const REFUSAL: &str = "console access needs the token of an administrator or an operator";
    let claims = query.get("token").and_then(|t| auth::session_of(t));
    let allowed = claims.as_ref().is_some_and(|claims| auth::is_allowed(&claims.role, &axum::http::Method::GET, "/api/vms/-/console/screen/ws"))
        && match claims.as_ref().and_then(|claims| claims.tenant.clone()) {
            Some(tenant) => tenants::is_open(&tenant) && tenants::of_machine(&id).await.flatten().as_deref() == Some(tenant.as_str()),
            None => true,
        };
    let from = from.map(|from| from.0);
    let about = audit::machine_named(&id).await;
    if !allowed {
        audit::console(from, &id, about, claims.as_ref(), StatusCode::UNAUTHORIZED, Some(REFUSAL));
        return (StatusCode::UNAUTHORIZED, REFUSAL).into_response();
    }
    audit::console(from, &id, about, claims.as_ref(), StatusCode::SWITCHING_PROTOCOLS, None);
    if let Some(addr) = registry::owner_elsewhere(&id).await {
        return ws.on_upgrade(move |socket| console_through(socket, addr, id, "console/screen/ws"));
    }
    ws.on_upgrade(move |socket| screen::watched(socket, id))
}

async fn vm_screen_ws_for_peers(headers: axum::http::HeaderMap, Path(id): Path<String>, ws: WebSocketUpgrade) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.on_upgrade(move |socket| screen::watched(socket, id))
}

/// The console of one of this node's machines, for another member that has
/// a browser waiting. Shown the cluster's secret; the browser's token was
/// checked by the member it reached.
async fn vm_console_ws_for_peers(
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.on_upgrade(move |socket| handle_console(socket, id))
}

/// A connection to a member, in clear or over TLS.
trait Line: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Line for T {}

/// Carry a console between a browser and the member that runs the machine.
async fn console_through(mut browser: axum::extract::ws::WebSocket, addr: String, id: String, what: &'static str) {
    use axum::extract::ws::Message;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as Far};

    // The member's secure port once the cluster has moved there.
    let (_, at) = cluster::to(&addr).await;
    let url = format!("{}/cluster/vms/{id}/{what}", at.replacen("http", "ws", 1));
    let connected = async {
        let mut request = url.as_str().into_client_request().map_err(|e| e.to_string())?;
        let secret = cluster::secret().parse().map_err(|_| "the cluster secret is not usable".to_string())?;
        request.headers_mut().insert(caiman_cluster::node::SECRET_HEADER, secret);
        let rest = at.split_once("://").map(|(_, r)| r).unwrap_or(&at);
        let host = rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest).to_string();
        let open = async {
            let tcp = tokio::net::TcpStream::connect(rest).await.map_err(|e| e.to_string())?;
            // One kind of line for both, so what follows does not care.
            let line: Box<dyn Line> = if at.starts_with("https://") {
                let member = cluster::current().await.ok_or("this node is in no cluster")?;
                let config = member.tls_client().map_err(|e| format!("{e:#}"))?;
                let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host).map_err(|e| e.to_string())?;
                Box::new(tokio_rustls::TlsConnector::from(std::sync::Arc::new(config)).connect(name, tcp).await.map_err(|e| e.to_string())?)
            } else {
                Box::new(tcp)
            };
            tokio_tungstenite::client_async(request, line).await.map_err(|e| e.to_string())
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), open).await.map_err(|_| "it does not answer".to_string())?
    };
    let (mut owner, _) = match connected.await {
        Ok(owner) => owner,
        Err(why) => {
            let _ = browser
                .send(Message::Text(format!("[console] not available: the node at {addr} runs this machine: {why}").into()))
                .await;
            return;
        }
    };
    loop {
        tokio::select! {
            from_owner = owner.next() => match from_owner {
                Some(Ok(Far::Binary(data))) => {
                    if browser.send(Message::Binary(data.to_vec().into())).await.is_err() { break; }
                }
                Some(Ok(Far::Text(text))) => {
                    if browser.send(Message::Text(text.to_string().into())).await.is_err() { break; }
                }
                Some(Ok(Far::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            from_browser = browser.recv() => match from_browser {
                Some(Ok(Message::Binary(data))) => {
                    if owner.send(Far::Binary(data.to_vec().into())).await.is_err() { break; }
                }
                Some(Ok(Message::Text(text))) => {
                    if owner.send(Far::Text(text.to_string().into())).await.is_err() { break; }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let _ = owner.close(None).await;
}

async fn handle_console(mut socket: axum::extract::ws::WebSocket, id: String) {
    use axum::extract::ws::Message;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let sock_path = vm::runner::console_sock_path(&id);

    let stream = match tokio::net::UnixStream::connect(&sock_path).await {
        Ok(s) => s,
        Err(e) => {
            let _ = socket.send(Message::Text(
                format!("[console] not available: {e}").into()
            )).await;
            return;
        }
    };

    let (mut unix_rx, mut unix_tx) = tokio::io::split(stream);
    let mut buf = [0u8; 1024];

    loop {
        tokio::select! {
            result = unix_rx.read(&mut buf) => {
                match result {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if socket.send(Message::Binary(buf[..n].to_vec().into())).await.is_err() { break; }
                    }
                }
            }
            msg = socket.recv() => {
                match msg {
                    None => break,
                    Some(Ok(Message::Binary(data))) => {
                        if unix_tx.write_all(&data).await.is_err() { break; }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if unix_tx.write_all(text.as_bytes()).await.is_err() { break; }
                    }
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod size_tests {
    use super::{name_refused, size_refused, wiring_asked};

    #[test]
    fn a_change_of_network_or_address_is_only_what_differs() {
        let some = |n: Option<&str>, ip: Option<&str>| Some((n.map(str::to_string), ip.map(str::to_string)));
        // Nothing asked, or what it has already.
        assert_eq!(wiring_asked(None, Some("10.100.0.5"), None, None), None);
        assert_eq!(wiring_asked(None, Some("10.100.0.5"), Some("default"), Some("10.100.0.5")), None);
        assert_eq!(wiring_asked(Some("lab"), None, Some("lab"), Some("auto")), None);
        // On the internal network "auto" keeps the address it has.
        assert_eq!(wiring_asked(None, Some("10.100.0.5"), None, Some("auto")), None);
        // Another address where it is.
        assert_eq!(wiring_asked(None, Some("10.100.0.5"), None, Some(" 10.100.0.9 ")), some(None, Some("10.100.0.9")));
        assert_eq!(wiring_asked(Some("lab"), Some("10.9.0.5"), None, Some("")), some(Some("lab"), None));
        // Another network: with the address named, or that network's own.
        assert_eq!(wiring_asked(None, Some("10.100.0.5"), Some("lab"), None), some(Some("lab"), None));
        assert_eq!(wiring_asked(None, Some("10.100.0.5"), Some("lab"), Some("10.9.0.7")), some(Some("lab"), Some("10.9.0.7")));
        assert_eq!(wiring_asked(Some("lab"), Some("10.9.0.5"), Some(""), None), some(None, None));
    }

    #[test]
    fn a_new_size_is_checked_before_anything_is_touched() {
        assert_eq!(name_refused("web 2"), None);
        assert!(name_refused("   ").is_some());
        assert!(name_refused(&"a".repeat(65)).is_some());
        assert!(name_refused("two\nlines").is_some());
        assert!(size_refused(Some(0), None).is_some());
        assert!(size_refused(Some(65), None).is_some());
        assert!(size_refused(None, Some(64)).is_some());
        assert_eq!(size_refused(Some(4), None), None);
        assert_eq!(size_refused(None, Some(2048)), None);
        assert_eq!(size_refused(Some(1), Some(128)), None);
    }
}

#[cfg(test)]
mod clone_tests {

    #[test]
    fn past_the_limits_by_force_is_for_the_administrator_of_the_cluster() {
        let me = |role: &str, tenant: Option<&str>| super::auth::Claims { sub: "ana".into(), role: role.into(), provider: "local".into(), gen: 0, tenant: tenant.map(str::to_string), exp: 0, iat: 0 };
        assert!(super::may_not_force(Some(&me(super::auth::ROLE_ADMIN, None))).is_none());
        assert_eq!(super::may_not_force(Some(&me(super::auth::ROLE_OPERATOR, None))).map(|no| no.status()), Some(axum::http::StatusCode::FORBIDDEN));
        // The administrator of a tenant is not the cluster's.
        assert_eq!(super::may_not_force(Some(&me(super::auth::ROLE_ADMIN, Some("acme")))).map(|no| no.status()), Some(axum::http::StatusCode::FORBIDDEN));
        // What a member passes on was judged where it was asked.
        assert!(super::may_not_force(None).is_none());
    }

    use super::clone_disk_ids;

    #[test]
    fn a_clone_keeps_the_numbers_of_its_disks_and_gives_one_to_a_volume_made_apart() {
        let ids = |had: &[&str]| clone_disk_ids(&had.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(ids(&["disk-1", "disk-2"]), ["disk-1", "disk-2"]);
        assert_eq!(ids(&["disk-2", "vol-0000abcd", "vol-0000beef"]), ["disk-2", "disk-1", "disk-3"]);
        assert!(ids(&[]).is_empty());
    }
}
