//! Tenants: closed spaces inside one cluster.
//!
//! A tenant has its machines, its volumes, its users and the tokens of
//! its programs. Whoever signs in as a user of a tenant sees and touches
//! what is the tenant's, and nothing else: what is another's answers as
//! what does not exist. Everything that has no tenant is the provider's,
//! which is how everything was before there were tenants, and the
//! provider's accounts go on seeing all of it.
//!
//! Three things are decided here, at the one door every request passes
//! (`auth::require_auth`), and nowhere else:
//!
//! - which tenant a request is within: the tenant of the account, or for
//!   an account of the provider the one it names in `X-Caiman-Tenant`;
//! - what an account of a tenant may ask for at all ([`is_theirs`]): a
//!   list of what is known to be answered tenant by tenant. A route that
//!   is added is the provider's until it is named there;
//! - whether what a path names is of that tenant ([`holds`]).
//!
//! The handlers that list or make things ask [`within`] which tenant
//! they are answering for.
//!
//! The users and tokens of tenants are kept under entries of their own,
//! apart from the provider's. A node that runs a version from before
//! there were tenants does not read them, so it lets none of them in:
//! on such a node an account of a tenant would otherwise be taken for
//! one of the provider with the same role.
//!
//! What is not here yet: quotas, the networks of a tenant, and what a
//! tenant sees of backups, alerts and the audit. Until the networks are,
//! an account of a tenant does not make machines; the provider makes
//! them for it.

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::Duration;

use axum::extract::Path;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caiman_cluster::types::Command;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::Claims;
use crate::events::{note, Level};

pub const PREFIX: &str = "tenants/";
/// Where the users of tenants are kept, apart from the provider's.
pub const USERS: &str = "auth/tenants/users/";
/// And the tokens of their programs.
pub const TOKENS: &str = "auth/tenants/tokens/";
/// How an account of the provider says which tenant it asks within.
pub const HEADER: &str = "x-caiman-tenant";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tenant {
    /// `tn-` and sixteen random hexadecimal characters. Drawn once and
    /// never changed: it is how two linked clusters will know one tenant.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Off: nobody of it comes in, and the provider makes nothing in it.
    pub active: bool,
    pub created: DateTime<Utc>,
    /// The most it may be given. Absent: no limit of any kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<Quota>,
    /// Its first network, `default`, was made for it. Once: a tenant
    /// that removes it is not given another.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub networked: bool,
}

/// The most a tenant may be given of each thing, counted by what its
/// machines and volumes were given and not by what they use. A limit
/// that is absent is no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machines: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mib: Option<u64>,
    /// The disks of its machines, as they were asked, and its volumes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gib: Option<u64>,
    /// Internal networks of its own. The cluster has so many in all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub networks: Option<u64>,
    /// What its backups may add to the stores in all, in GiB: counted
    /// by what each added when it was taken. With that much kept, no
    /// more are taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_gib: Option<u64>,
}

impl Quota {
    fn is_none(&self) -> bool {
        *self == Quota::default()
    }
}

/// So much of each thing: what a tenant has, or what is asked for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Amount {
    #[serde(default)]
    pub machines: u64,
    #[serde(default)]
    pub cpus: u64,
    #[serde(default)]
    pub mem_mib: u64,
    #[serde(default)]
    pub disk_gib: u64,
    #[serde(default)]
    pub networks: u64,
}

impl Amount {
    fn with(self, more: Amount) -> Amount {
        Amount {
            machines: self.machines + more.machines,
            cpus: self.cpus + more.cpus,
            mem_mib: self.mem_mib + more.mem_mib,
            disk_gib: self.disk_gib + more.disk_gib,
            networks: self.networks + more.networks,
        }
    }
    fn is_nothing(&self) -> bool {
        *self == Amount::default()
    }
}

/// What stands in the way of giving `ask` to a tenant that has `used`
/// and may have `quota`: only what is asked for is looked at, so that a
/// tenant over a limit that was lowered can still be given of the rest.
pub fn over(tenant: &str, quota: &Quota, used: Amount, ask: Amount) -> Option<String> {
    let all = [
        ("machines", "", quota.machines, used.machines, ask.machines),
        ("processors", "", quota.cpus, used.cpus, ask.cpus),
        ("memory", " MiB", quota.mem_mib, used.mem_mib, ask.mem_mib),
        ("disk", " GiB", quota.disk_gib, used.disk_gib, ask.disk_gib),
        ("networks", "", quota.networks, used.networks, ask.networks),
    ];
    let short: Vec<String> = all
        .into_iter()
        .filter_map(|(what, unit, most, used, ask)| match most {
            Some(most) if ask > 0 && used + ask > most => Some(format!("{what}: {ask}{unit} asked, {used} of {most}{unit} given already")),
            _ => None,
        })
        .collect();
    if short.is_empty() {
        None
    } else {
        Some(format!("the tenant {tenant} is not allowed that much ({})", short.join("; ")))
    }
}

// ---- what a tenant was given, and what is being made for it ------------------------------

const HELD: &str = "tenants-held/";
/// A making that has not said it ended is forgotten after this long.
const HELD_LASTS: i64 = 15 * 60;

/// What the machines and volumes of a tenant were given, as the record
/// has them now.
pub async fn given(cluster: &caiman_cluster::Cluster, name: &str) -> Amount {
    let mut given = Amount::default();
    for record in crate::registry::records(cluster).await {
        if record.tenant.as_deref() == Some(name) {
            given.machines += 1;
            given.cpus += record.cpus as u64;
            given.mem_mib += record.mem_mib;
            given.disk_gib += record.disk_gib.unwrap_or(0);
        }
    }
    for volume in crate::volumes::book::Book::here().await.all().await {
        if of_volume(&volume).await.as_deref() == Some(name) {
            given.disk_gib += volume.bytes.div_ceil(1 << 30);
        }
    }
    given.networks = crate::networks::all().await.iter().filter(|n| n.tenant.as_deref() == Some(name)).count() as u64;
    given
}

/// What is being made for a tenant and may not be in the record yet.
fn being_made(held: &Option<Value>) -> Vec<(String, Amount, DateTime<Utc>)> {
    let now = Utc::now();
    held.as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|one| {
            let at: DateTime<Utc> = serde_json::from_value(one["at"].clone()).ok()?;
            let amount: Amount = serde_json::from_value(one["amount"].clone()).ok()?;
            ((now - at).num_seconds() < HELD_LASTS).then(|| (one["id"].as_str().unwrap_or_default().to_string(), amount, at))
        })
        .collect()
}

fn written(held: &[(String, Amount, DateTime<Utc>)]) -> Option<Value> {
    (!held.is_empty()).then(|| json!(held.iter().map(|(id, amount, at)| json!({ "id": id, "amount": amount, "at": at })).collect::<Vec<_>>()))
}

/// Room kept for something that is being made for a tenant, so that two
/// makings at once do not both count on the same room. Given back with
/// `let_go` when the making ended, well or not.
pub struct Held(Option<(String, String)>);

/// Keep room for `ask` in the tenant the request is within, or say why
/// there is none. Nothing is kept for the provider, nor for a tenant
/// with no limit.
pub async fn hold(tenant: Option<&str>, ask: Amount) -> Result<Held, Response> {
    let (Some(name), false) = (tenant, ask.is_nothing()) else {
        return Ok(Held(None));
    };
    let Some(cluster) = crate::cluster::current().await else {
        return Ok(Held(None));
    };
    for _ in 0..20 {
        // Read from the record as this node has it, and not from what
        // it remembers of tenants: a limit set on another node counts as
        // soon as the record reaches this one, which is a moment.
        let quota = match as_it_stands(&cluster, name).await {
            Some((_, tenant)) => tenant.quota.unwrap_or_default(),
            None => return Err(refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}"))),
        };
        if quota.is_none() {
            return Ok(Held(None));
        }
        let key = format!("{HELD}{name}");
        let before = cluster.get(&key).await;
        let mut held = being_made(&before);
        let used = held.iter().fold(given(&cluster, name).await, |sum, (_, amount, _)| sum.with(*amount));
        if let Some(why) = over(name, &quota, used, ask) {
            return Err(refuse(StatusCode::FORBIDDEN, why));
        }
        let id = fresh_id();
        held.push((id.clone(), ask, Utc::now()));
        match cluster.write(Command::Swap { key, expect: before, value: written(&held) }).await {
            Ok(reply) if reply.applied => return Ok(Held(Some((name.to_string(), id)))),
            Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            Err(e) => return Err(refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"))),
        }
    }
    Err(refuse(StatusCode::CONFLICT, format!("too much is being made for the tenant {name} at once; try again")))
}

/// The making ended: what it made is in the record, or it made nothing.
pub async fn let_go(held: Held) {
    let Held(Some((name, id))) = held else { return };
    let Some(cluster) = crate::cluster::current().await else { return };
    let key = format!("{HELD}{name}");
    for _ in 0..20 {
        let before = cluster.get(&key).await;
        let mut held = being_made(&before);
        held.retain(|(one, _, _)| *one != id);
        match cluster.write(Command::Swap { key: key.clone(), expect: before, value: written(&held) }).await {
            Ok(reply) if reply.applied => return,
            Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            Err(_) => return,
        }
    }
}

/// The most GiB the backups of `tenant` may add to the stores, when it
/// has such a limit: read from the record as this node has it.
pub async fn backups_most(tenant: &str) -> Option<u64> {
    let cluster = crate::cluster::current().await?;
    as_it_stands(&cluster, tenant).await?.1.quota?.backup_gib
}

/// What the machine `id` was given, with its disks: what a tenant that
/// receives it must have room for.
pub async fn of_the_machine(cluster: &caiman_cluster::Cluster, id: &str) -> Amount {
    let mut amount = Amount::default();
    if let Some(record) = crate::registry::record(cluster, id).await {
        amount = Amount { machines: 1, cpus: record.cpus as u64, mem_mib: record.mem_mib, disk_gib: record.disk_gib.unwrap_or(0), networks: 0 };
    }
    for volume in crate::volumes::book::Book::here().await.all().await {
        if volume.with_machine && volume.attached_to.as_deref() == Some(id) {
            amount.disk_gib += volume.bytes.div_ceil(1 << 30);
        }
    }
    amount
}

// ---- the networks of a tenant ---------------------------------------------------------------

/// The name a thing of a tenant is kept by: `web@acme`.
pub fn full(name: &str, tenant: &str) -> String {
    format!("{name}@{tenant}")
}

/// The name a tenant calls it by: `web` for `web@acme`.
pub fn plain(name: &str) -> &str {
    name.split_once('@').map_or(name, |(plain, _)| plain)
}

/// The network a card of a machine of `tenant` goes on when `asked` is
/// what was said: one of the tenant's own, or one of the site it was let
/// on, and never the machines' own network, which is the provider's. For
/// a machine of the provider: never a network of a tenant.
pub async fn network_for(tenant: Option<&str>, asked: Option<&str>) -> Result<Option<String>, String> {
    let asked = asked.map(str::trim).filter(|n| !n.is_empty());
    let Some(tenant) = tenant else {
        return match asked {
            Some(name) if name.contains('@') => Err(format!("{name} is a network of a tenant: a machine of the provider is not put on it")),
            other => Ok(other.map(str::to_string)),
        };
    };
    let name = asked.unwrap_or("default");
    if let Some((_, other)) = name.split_once('@') {
        if other != tenant {
            return Err(format!("there is no network named {name}"));
        }
    }
    let own = full(plain(name), tenant);
    if crate::networks::find(&own).await.is_some_and(|n| n.tenant.as_deref() == Some(tenant)) {
        return Ok(Some(own));
    }
    match crate::networks::find(name).await {
        Some(network) if network.allowed.iter().any(|t| t == tenant) => Ok(Some(network.name)),
        _ if asked.is_none() => Err(format!("the tenant {tenant} has no network named default, so say which of its networks the machine goes on (caimanos network list)")),
        _ => Err(format!("there is no network named {name}")),
    }
}

/// Whether networks can be made for `tenant` now: it is on, and every
/// node knows that a network may be a tenant's.
pub async fn may_have_networks(tenant: &str) -> Result<(), Response> {
    if !is_open(tenant) {
        return Err(refuse(StatusCode::CONFLICT, "that tenant is switched off: nothing is made in it"));
    }
    if let Some(cluster) = crate::cluster::current().await {
        if let Some(node) = members_that_do_not_know(&cluster, 2).await {
            return Err(refuse(StatusCode::CONFLICT, format!("{node} runs a version that does not know the networks of tenants: update it first")));
        }
    }
    Ok(())
}

// ---- which tenant a request is within ---------------------------------------------------

/// The tenant a request is answered within.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    /// The account is the tenant's own, and not one of the provider
    /// looking into it.
    pub own: bool,
}

tokio::task_local! {
    static WITHIN: Option<Scope>;
}

/// Answer `answering` within `scope`.
pub async fn inside<F: std::future::Future>(scope: Option<Scope>, answering: F) -> F::Output {
    WITHIN.scope(scope, answering).await
}

fn scope() -> Option<Scope> {
    WITHIN.try_with(|scope| scope.clone()).ok().flatten()
}

/// The tenant what is being answered is within, if it is within one.
pub fn within() -> Option<String> {
    scope().map(|scope| scope.name)
}

/// Whether who asks is an account of a tenant.
pub fn own() -> bool {
    scope().is_some_and(|scope| scope.own)
}

/// What is started to outlive the request keeps the tenant it is for.
pub fn spawn_within<F>(work: F) -> impl std::future::Future<Output = F::Output>
where
    F: std::future::Future,
{
    inside(scope(), work)
}

/// The tenant of the user or token called `name`: what follows its `@`.
pub fn of_name(name: &str) -> Option<&str> {
    name.split_once('@').map(|(_, tenant)| tenant)
}

pub const NOT_THEIRS: &str = "This is the provider's: an account of a tenant sees and changes what is the tenant's";

/// Which tenant `claims` ask within, with `headers` as they came.
pub fn scope_of(claims: &Claims, headers: &HeaderMap) -> Result<Option<Scope>, (StatusCode, String)> {
    if let Some(name) = &claims.tenant {
        // Sessions are checked against the tenant already; a token of a
        // program comes here with its tenant and nothing more.
        return match find(name) {
            Some(tenant) if tenant.active => Ok(Some(Scope { name: tenant.name, own: true })),
            _ => Err((StatusCode::UNAUTHORIZED, "Missing or invalid token".into())),
        };
    }
    let Some(named) = headers.get(HEADER) else { return Ok(None) };
    let named = named.to_str().unwrap_or("").trim();
    match find(named) {
        Some(tenant) => Ok(Some(Scope { name: tenant.name, own: false })),
        None => Err((StatusCode::NOT_FOUND, format!("there is no tenant {named}"))),
    }
}

/// What an account of a tenant may ask for at all. Its role decides the
/// rest, as it does for the provider's accounts.
pub fn is_theirs(method: &Method, path: &str) -> Result<(), &'static str> {
    let reads = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    let parts: Vec<&str> = path.strip_prefix("/api/").unwrap_or("").split('/').collect();
    let yes = match parts.as_slice() {
        ["auth", "me"] | ["auth", "password"] => true,
        ["tenant"] => reads,
        ["users"] | ["users", ..] => true,
        ["auth", "tokens"] | ["auth", "tokens", _] => true,
        ["events"] | ["images"] => reads,
        ["usage", "vms", ..] => reads,
        ["volumes"] | ["volumes", _] | ["volumes", _, "attach" | "detach"] => parts.get(1) != Some(&"space"),
        // Its own internal networks: made and removed by its administrator.
        ["networks"] => reads || *method == Method::POST,
        ["networks", _] => *method == Method::DELETE,
        // What reaches its machines: its own groups and their rules, and
        // which of them each machine is in.
        ["firewall"] => reads,
        ["firewall", "groups"] => *method == Method::POST,
        ["firewall", "groups", _] | ["firewall", "groups", _, "rules"] | ["firewall", "groups", _, "rules", _] => !reads,
        ["firewall", "machines", _] => *method == Method::PUT,
        ["firewall", "machines", _, "dropped"] => reads,
        // The backups of its machines: taken to the stores it was let
        // on, seen, read again, protected, deleted and restored. The
        // stores themselves, plans, the key, copies to a second store
        // and locks are the provider's.
        ["backups"] | ["backups", "stores"] => reads,
        ["backups", "stores" | "plans" | "key" | "running", ..] => false,
        ["backups", _] => true,
        ["backups", _, "verify" | "restore" | "restore-over"] => *method == Method::POST,
        ["vms"] | ["vms", _] => true,
        ["vms", _, what] => match *what {
            "backups" => *method == Method::POST,
            "clone" | "start" | "stop" | "force-stop" | "reboot" | "reset" | "pause" | "continue" | "suspend" | "console" | "disks" | "snapshots" => true,
            // One more card, on one of its networks.
            "nics" => reads || *method == Method::POST,
            // Where a machine is, what it is sent to, what it carries
            // and where it is copied are the provider's.
            _ => false,
        },
        ["vms", _, "disks", _] | ["vms", _, "snapshots", _] | ["vms", _, "snapshots", _, "revert"] => true,
        // A card taken away. How fast it goes, what it is copied to and
        // what is captured of it are the provider's.
        ["vms", _, "nics", n] => *method == Method::DELETE && *n != "trunk",
        _ => false,
    };
    if yes {
        Ok(())
    } else {
        Err(NOT_THEIRS)
    }
}

/// The tenant of the machine `id`, as the record has it: `Some(None)`
/// for a machine of the provider, `None` when there is no such machine.
pub async fn of_machine(id: &str) -> Option<Option<String>> {
    match crate::cluster::current().await {
        Some(cluster) => crate::registry::record(&cluster, id).await.map(|record| record.tenant),
        None => crate::vm::state::VmState::load(id).ok().map(|state| state.tenant),
    }
}

/// The tenant a volume is of: its machine's, for a disk that goes with
/// a machine, and its own otherwise.
pub async fn of_volume(volume: &crate::volumes::Volume) -> Option<String> {
    match (&volume.attached_to, volume.with_machine) {
        (Some(machine), true) => of_machine(machine).await.flatten(),
        _ => volume.tenant.clone(),
    }
}

/// Whether what `path` names is of `tenant`. A path that names nothing
/// that has an owner is.
pub async fn holds(tenant: &str, path: &str) -> bool {
    let parts: Vec<&str> = path.strip_prefix("/api/").unwrap_or("").split('/').collect();
    match parts.as_slice() {
        ["vms", id, ..] | ["usage", "vms", id, ..] | ["firewall", "machines", id, ..] => of_machine(id).await.flatten().as_deref() == Some(tenant),
        ["volumes", "space"] => true,
        ["volumes", id, ..] => match crate::volumes::book::Book::here().await.get(id).await {
            Some((_, volume)) => of_volume(&volume).await.as_deref() == Some(tenant),
            None => false,
        },
        ["users", name, ..] => of_name(name) == Some(tenant),
        _ => true,
    }
}

/// What an account of a tenant is told of a machine: not where it is.
pub fn seen(mut vm: Value) -> Value {
    if own() {
        if let Some(fields) = vm.as_object_mut() {
            for hidden in HIDDEN {
                fields.remove(hidden);
            }
            // Its networks by the names it gives them.
            if let Some(Value::String(network)) = fields.get_mut("network") {
                *network = plain(network).to_string();
            }
            for nic in fields.get_mut("nics").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(Value::String(network)) = nic.get_mut("network") {
                    *network = plain(network).to_string();
                }
            }
        }
    }
    vm
}

const HIDDEN: [&str; 10] = ["node", "nodeName", "ownerId", "ownerAddr", "takenFrom", "onlyOn", "apart", "placedBecause", "zone", "hypervisor"];

/// The same through all of an answer, whatever its shape: what is said
/// of a machine when it is made, changed, started or given a card.
fn seen_through(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for hidden in HIDDEN {
                fields.remove(hidden);
            }
            // The groups it is in, by the names its tenant gives them.
            for name in fields.get_mut("groups").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Value::String(group) = name {
                    *group = plain(group).to_string();
                }
            }
            if let Some(Value::String(network)) = fields.get_mut("network") {
                *network = plain(network).to_string();
            }
            for name in fields.get_mut("networks").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Value::String(network) = name {
                    *network = plain(network).to_string();
                }
            }
            fields.values_mut().for_each(seen_through);
        }
        Value::Array(all) => all.iter_mut().for_each(seen_through),
        _ => {}
    }
}

fn said_plainly(value: &mut Value, suffix: &str) {
    match value {
        Value::String(text) if text.contains(suffix) => *text = text.replace(suffix, ""),
        Value::Object(fields) => fields.values_mut().for_each(|v| said_plainly(v, suffix)),
        Value::Array(all) => all.iter_mut().for_each(|v| said_plainly(v, suffix)),
        _ => {}
    }
}

/// An answer about machines, as an account of a tenant is given it:
/// every handler's answer goes through here, so that none tells where a
/// machine is or the provider's name for a network.
pub async fn answered(path: &str, answer: Response) -> Response {
    let json = answer.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/json"));
    let firewall = path.starts_with("/api/firewall");
    if !own() || !json || !(path.starts_with("/api/vms") || path.starts_with("/api/backups") || firewall) {
        return answer;
    }
    let (mut parts, body) = answer.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 16 << 20).await else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "the answer could not be read");
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    seen_through(&mut value);
    if let (true, Some(tenant)) = (firewall, within()) {
        // Groups are named in rules and in what is said of them: every
        // name there is the tenant's own, said as the tenant says it.
        said_plainly(&mut value, &format!("@{tenant}"));
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(value.to_string()))
}

/// The machines of a list that whoever asks may see.
pub fn of_the_list(vms: Vec<Value>) -> Vec<Value> {
    match within() {
        Some(tenant) => vms.into_iter().filter(|vm| vm["tenant"].as_str() == Some(tenant.as_str())).map(seen).collect(),
        None => vms,
    }
}

// ---- what this node knows of the tenants ------------------------------------------------

fn known() -> &'static RwLock<HashMap<String, Tenant>> {
    static KNOWN: std::sync::OnceLock<RwLock<HashMap<String, Tenant>>> = std::sync::OnceLock::new();
    KNOWN.get_or_init(Default::default)
}

pub fn find(name: &str) -> Option<Tenant> {
    known().read().unwrap().get(name).cloned()
}

/// Whether accounts of `name` come in: it exists and is not switched off.
pub fn is_open(name: &str) -> bool {
    find(name).is_some_and(|tenant| tenant.active)
}

fn all() -> Vec<Tenant> {
    let mut all: Vec<Tenant> = known().read().unwrap().values().cloned().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// Runs for the life of the API: keeps what this node knows of the
/// tenants as the cluster's record has them.
pub async fn run() {
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            let read: HashMap<String, Tenant> = cluster.list(PREFIX).await.into_iter().filter_map(|(_, value)| serde_json::from_value::<Tenant>(value).ok()).map(|tenant| (tenant.name.clone(), tenant)).collect();
            *known().write().unwrap() = read;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

// ---- the API ----------------------------------------------------------------------------

fn refuse(status: StatusCode, why: impl Into<String>) -> Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

/// Why `name` cannot be a tenant's, if it cannot. As a user's, and
/// shorter: it is said after every name of the tenant's.
pub fn wrong_with_name(name: &str) -> Option<&'static str> {
    if !(2..=24).contains(&name.chars().count()) {
        return Some("the name of a tenant has from 2 to 24 characters");
    }
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !name.chars().all(|c| plain(c) || c == '-') || !name.chars().next().is_some_and(plain) {
        return Some("the name of a tenant is made of lowercase letters, digits and '-', and starts with a letter or a digit");
    }
    None
}

async fn the_cluster() -> Result<caiman_cluster::Cluster, Response> {
    crate::cluster::current().await.ok_or_else(|| refuse(StatusCode::CONFLICT, "tenants are kept in the cluster's record: this node is in no cluster"))
}

/// What a tenant has, counted: what stands in the way of removing it.
async fn holdings(cluster: &caiman_cluster::Cluster, name: &str) -> Value {
    let machines = crate::registry::records(cluster).await.into_iter().filter(|r| r.tenant.as_deref() == Some(name)).count();
    let mut volumes = 0;
    for volume in crate::volumes::book::Book::here().await.all().await {
        if !volume.with_machine && volume.tenant.as_deref() == Some(name) {
            volumes += 1;
        }
    }
    let users = cluster.list(USERS).await.into_iter().filter(|(_, v)| v["tenant"].as_str() == Some(name)).count();
    let tokens = cluster.list(TOKENS).await.into_iter().filter(|(_, v)| v["tenant"].as_str() == Some(name)).count();
    let networks = crate::networks::all().await.iter().filter(|n| n.tenant.as_deref() == Some(name)).count();
    let groups = crate::firewall::count_of(cluster, name).await;
    let (backups, backup_bytes) = crate::backups::of_tenants().await.get(name).copied().unwrap_or_default();
    json!({ "machines": machines, "volumes": volumes, "users": users, "tokens": tokens, "networks": networks, "groups": groups, "backups": backups, "backupBytes": backup_bytes })
}

/// What the backups of a tenant added to the stores, in GiB, any part
/// of one counted as one.
async fn kept_in_backups(tenant: &str) -> u64 {
    crate::backups::of_tenants().await.get(tenant).map(|of| of.1.div_ceil(1 << 30)).unwrap_or(0)
}

async fn shown(cluster: &caiman_cluster::Cluster, tenant: &Tenant) -> Value {
    let mut shown = json!(tenant);
    shown["has"] = holdings(cluster, &tenant.name).await;
    shown["given"] = json!(given(cluster, &tenant.name).await);
    shown["given"]["backupGib"] = json!(kept_in_backups(&tenant.name).await);
    shown
}

/// `GET /api/tenant` -- the tenant the request is within: what it may
/// be given and what it was given. For its own accounts, and for the
/// provider looking into it.
pub async fn mine() -> Response {
    let Some(name) = within() else {
        return refuse(StatusCode::NOT_FOUND, "this account is of no tenant: name one with X-Caiman-Tenant (caimanos --tenant NAME), or see /api/tenants");
    };
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    match as_it_stands(&cluster, &name).await {
        Some((_, tenant)) => {
            let mut mine = json!({ "id": tenant.id, "name": tenant.name, "description": tenant.description, "quota": tenant.quota, "given": given(&cluster, &name).await });
            mine["given"]["backupGib"] = json!(kept_in_backups(&name).await);
            Json(mine).into_response()
        }
        None => refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}")),
    }
}

/// `PUT /api/tenants/:name/networks/:network` -- let the machines of a
/// tenant on a network of the site.
pub async fn allow_network(Extension(me): Extension<Claims>, Path((name, network)): Path<(String, String)>) -> Response {
    allowed(me, name, network, true).await
}

/// `DELETE /api/tenants/:name/networks/:network` -- no longer.
pub async fn disallow_network(Extension(me): Extension<Claims>, Path((name, network)): Path<(String, String)>) -> Response {
    allowed(me, name, network, false).await
}

async fn allowed(me: Claims, name: String, network: String, yes: bool) -> Response {
    if find(&name).is_none() {
        return refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}"));
    }
    if let (true, Err(no)) = (yes, may_have_networks(&name).await) {
        return no;
    }
    match crate::networks::allow(&network, &name, yes).await {
        Ok(now) => {
            note(Level::Info, None, if yes { format!("{} let the tenant {name} on the network {network}.", me.sub) } else { format!("{} took the network {network} from the tenant {name}.", me.sub) });
            Json(json!({ "network": now.name, "allowed": now.allowed })).into_response()
        }
        Err((status, why)) => refuse(status, why),
    }
}

/// `PUT /api/tenants/:name/backup-stores/:store` -- let the backups of
/// a tenant's machines be taken to a store of backups by the tenant.
pub async fn allow_store(Extension(me): Extension<Claims>, Path((name, store)): Path<(String, String)>) -> Response {
    store_allowed(me, name, store, true).await
}

/// `DELETE /api/tenants/:name/backup-stores/:store` -- no longer.
pub async fn disallow_store(Extension(me): Extension<Claims>, Path((name, store)): Path<(String, String)>) -> Response {
    store_allowed(me, name, store, false).await
}

async fn store_allowed(me: Claims, name: String, store: String, yes: bool) -> Response {
    if find(&name).is_none() {
        return refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}"));
    }
    if yes {
        if !is_open(&name) {
            return refuse(StatusCode::CONFLICT, "that tenant is switched off: nothing is made in it");
        }
        if let Some(cluster) = crate::cluster::current().await {
            if let Some(node) = members_that_do_not_know(&cluster, 3).await {
                return refuse(StatusCode::CONFLICT, format!("{node} runs a version that does not know the backups of tenants: update it first"));
            }
        }
    }
    match crate::backups::allow(&store, &name, yes).await {
        Ok(now) => {
            note(Level::Info, None, if yes { format!("{} let the tenant {name} on the store of backups {}.", me.sub, now.name) } else { format!("{} took the store of backups {} from the tenant {name}.", me.sub, now.name) });
            Json(json!({ "store": now.name, "allowed": now.allowed })).into_response()
        }
        Err((status, why)) => refuse(status, why),
    }
}

/// `GET /api/tenants`
pub async fn list() -> Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let mut tenants = Vec::new();
    for tenant in all() {
        tenants.push(shown(&cluster, &tenant).await);
    }
    Json(json!({ "tenants": tenants })).into_response()
}

/// `GET /api/tenants/:name`
pub async fn get(Path(name): Path<String>) -> Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    match as_it_stands(&cluster, &name).await {
        Some((_, tenant)) => Json(shown(&cluster, &tenant).await).into_response(),
        None => refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}")),
    }
}

async fn as_it_stands(cluster: &caiman_cluster::Cluster, name: &str) -> Option<(Value, Tenant)> {
    let value = cluster.get(&format!("{PREFIX}{name}")).await?;
    serde_json::from_value::<Tenant>(value.clone()).ok().map(|tenant| (value, tenant))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct New {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

fn fresh_id() -> String {
    use rand::RngCore;
    let mut random = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut random);
    format!("tn-{}", random.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn described(said: Option<String>) -> Result<Option<String>, Response> {
    let said = said.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
    if said.as_ref().is_some_and(|d| d.chars().count() > 200) {
        return Err(refuse(StatusCode::BAD_REQUEST, "the description of a tenant has 200 characters at most"));
    }
    Ok(said)
}

/// `POST /api/tenants`
pub async fn create(Extension(me): Extension<Claims>, Json(new): Json<New>) -> Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    if let Some(why) = wrong_with_name(&new.name) {
        return refuse(StatusCode::BAD_REQUEST, why);
    }
    let description = match described(new.description) {
        Ok(description) => description,
        Err(no) => return no,
    };
    // Every member must know what a tenant is before there is one: a
    // node that does not would answer for the tenant's machines to
    // anyone it lets in.
    if let Some(behind) = members_that_do_not_know(&cluster, 1).await {
        return refuse(StatusCode::CONFLICT, format!("{behind} does not run a version that knows of tenants, or does not answer: every node of the cluster must before the first tenant is made"));
    }
    let tenant = Tenant { id: fresh_id(), name: new.name, description, active: true, created: Utc::now(), quota: None, networked: false };
    let put = Command::Swap { key: format!("{PREFIX}{}", tenant.name), expect: None, value: Some(json!(tenant)) };
    match cluster.write(put).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return refuse(StatusCode::CONFLICT, format!("there is already a tenant named {}", tenant.name)),
        Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}")),
    }
    known().write().unwrap().insert(tenant.name.clone(), tenant.clone());
    note(Level::Info, None, format!("{} made the tenant {} ({}).", me.sub, tenant.name, tenant.id));
    // As it was just written: this node may not read it back yet.
    first_network_of(&cluster, json!(tenant), tenant.clone()).await;
    let tenant = known().read().unwrap().get(&tenant.name).cloned().unwrap_or(tenant);
    (StatusCode::CREATED, Json(shown(&cluster, &tenant).await)).into_response()
}

/// Where a member says that it knows of tenants.
/// Give a tenant its first network, `default`, if it was never given
/// one and every node knows the networks of tenants. A tenant made
/// before tenants had networks gets it from the leader, which looks now
/// and then.
async fn first_network(cluster: &caiman_cluster::Cluster, name: &str) {
    let Some((was, tenant)) = as_it_stands(cluster, name).await else { return };
    first_network_of(cluster, was, tenant).await
}

async fn first_network_of(cluster: &caiman_cluster::Cluster, was: Value, tenant: Tenant) {
    let name = tenant.name.as_str();
    if tenant.networked || !tenant.active || members_that_do_not_know(cluster, 2).await.is_some() {
        return;
    }
    if let Err(why) = crate::networks::make_default(name).await {
        tracing::warn!("tenants: {why}");
        return;
    }
    let mut now = tenant.clone();
    now.networked = true;
    if let Ok(reply) = cluster.write(Command::Swap { key: format!("{PREFIX}{name}"), expect: Some(was), value: Some(json!(now)) }).await {
        if reply.applied {
            known().write().unwrap().insert(now.name.clone(), now);
        }
    }
}

/// What this version knows of tenants: 1, that there are tenants; 2,
/// that a network may be a tenant's; 3, that a backup may be.
const KNOWS: u64 = 3;

fn knows_key(node: u64) -> String {
    format!("node/{node}/tenants")
}

/// Runs for the life of the API: this node says, in the cluster's
/// record, that it knows what a tenant is.
pub async fn say_so() {
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            let key = knows_key(cluster.id());
            if cluster.get(&key).await != Some(json!(KNOWS)) {
                let _ = cluster.write(Command::Put { key, value: json!(KNOWS) }).await;
            }
            if cluster.status().role == "leader" {
                for tenant in all().into_iter().filter(|t| !t.networked) {
                    first_network(&cluster, &tenant.name).await;
                }
                if members_that_do_not_know(&cluster, 3).await.is_none() {
                    crate::backups::own_what_was_taken(&cluster).await;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// The first member that has not said it knows of tenants, by its address.
async fn members_that_do_not_know(cluster: &caiman_cluster::Cluster, what: u64) -> Option<String> {
    for member in cluster.status().members {
        if member.id != cluster.id() && cluster.get(&knows_key(member.id)).await.and_then(|v| v.as_u64()).is_none_or(|knows| knows < what) {
            return Some(crate::registry::node_name(cluster, member.id).await);
        }
    }
    None
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    active: Option<bool>,
    /// The limits, whole: one that is not named is no limit.
    #[serde(default)]
    quota: Option<Quota>,
}

/// `PUT /api/tenants/:name` -- another description, or switched off or on.
pub async fn change(Extension(me): Extension<Claims>, Path(name): Path<String>, Json(change): Json<Change>) -> Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let Some((was, before)) = as_it_stands(&cluster, &name).await else {
        return refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}"));
    };
    let mut tenant = before.clone();
    if let Some(said) = change.description {
        tenant.description = match described(Some(said)) {
            Ok(description) => description,
            Err(no) => return no,
        };
    }
    if let Some(active) = change.active {
        tenant.active = active;
    }
    if let Some(quota) = change.quota {
        if quota.backup_gib.is_some() {
            if let Some(node) = members_that_do_not_know(&cluster, 3).await {
                return refuse(StatusCode::CONFLICT, format!("{node} runs a version that does not know the backups of tenants: update it first"));
            }
        }
        tenant.quota = (!quota.is_none()).then_some(quota);
    }
    if tenant != before {
        let put = Command::Swap { key: format!("{PREFIX}{name}"), expect: Some(was), value: Some(json!(tenant)) };
        match cluster.write(put).await {
            Ok(reply) if reply.applied => {}
            Ok(_) => return refuse(StatusCode::CONFLICT, "that tenant was changed meanwhile; look again"),
            Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}")),
        }
        known().write().unwrap().insert(tenant.name.clone(), tenant.clone());
        if tenant.quota != before.quota {
            let said = |quota: &Option<Quota>| match quota {
                None => "no limit".to_string(),
                Some(q) => {
                    let one = |what: &str, most: Option<u64>| most.map(|n| format!("{what} {n}")).unwrap_or_else(|| format!("{what} any"));
                    format!("{}, {}, {}, {}, {}", one("machines", q.machines), one("processors", q.cpus), one("memory MiB", q.mem_mib), one("disk GiB", q.disk_gib), one("networks", q.networks)) + &format!(", {}", one("backups GiB", q.backup_gib))
                }
            };
            note(Level::Info, None, format!("{} set what the tenant {} may be given: {} (it was: {}).", me.sub, tenant.name, said(&tenant.quota), said(&before.quota)));
        }
        if tenant.active != before.active {
            let what = if tenant.active { "switched on the tenant" } else { "switched off the tenant" };
            let then = if tenant.active { "its accounts come in again" } else { "its accounts and the tokens of its programs are out, on every node. Its machines go on as they are" };
            note(Level::Warn, None, format!("{} {what} {}: {then}.", me.sub, tenant.name));
        }
    }
    Json(shown(&cluster, &tenant).await).into_response()
}

/// `DELETE /api/tenants/:name` -- only one that has nothing.
pub async fn remove(Extension(me): Extension<Claims>, Path(name): Path<String>) -> Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let Some((was, tenant)) = as_it_stands(&cluster, &name).await else {
        return refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}"));
    };
    let has = holdings(&cluster, &name).await;
    let left: Vec<String> = ["machines", "volumes", "users", "tokens", "backups"].iter().filter(|what| has[**what].as_u64().unwrap_or(0) > 0).map(|what| format!("{} {what}", has[*what])).collect();
    if !left.is_empty() {
        return refuse(StatusCode::CONFLICT, format!("the tenant {name} still has {}: a tenant is removed when it has nothing", left.join(", ")));
    }
    let gone = Command::Swap { key: format!("{PREFIX}{name}"), expect: Some(was), value: None };
    match cluster.write(gone).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return refuse(StatusCode::CONFLICT, "that tenant was changed meanwhile; look again"),
        Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}")),
    }
    known().write().unwrap().remove(&name);
    crate::networks::forget_those_of(&name).await;
    crate::firewall::forget_those_of(&name).await;
    crate::backups::forget_tenant(&name).await;
    note(Level::Info, None, format!("{} removed the tenant {} ({}).", me.sub, tenant.name, tenant.id));
    Json(json!({ "removed": tenant.name, "id": tenant.id })).into_response()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Given {
    /// Give it back to the provider instead.
    #[serde(default)]
    pub back: bool,
    /// The network its first card goes on as it changes hands: one of
    /// the tenant's when it is given, one of the provider's (or
    /// `default`) when it is taken back. The machine must be stopped.
    #[serde(default)]
    pub network: Option<String>,
}

/// `PUT /api/tenants/:name/machines/:id` -- a machine becomes the
/// tenant's, with the disks and snapshots that go with it; or, with
/// `back`, the provider's again.
pub async fn give_machine(me: Claims, name: String, id: String, back: bool, moves: bool) -> Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    match find(&name) {
        Some(tenant) if tenant.active || back => {}
        Some(_) => return refuse(StatusCode::CONFLICT, format!("the tenant {name} is switched off: nothing is given to it")),
        None => return refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}")),
    }
    let to = if back { None } else { Some(name.clone()) };
    // Whose it is comes before where it is: what is another's is not
    // told on which network it is.
    if let Some(record) = crate::registry::record(&cluster, &id).await {
        if back && record.tenant.as_deref() != Some(name.as_str()) {
            return refuse(StatusCode::NOT_FOUND, format!("there is no machine {id}"));
        }
        if let (false, Some(other)) = (back, record.tenant.as_deref().filter(|other| *other != name)) {
            return refuse(StatusCode::BAD_REQUEST, format!("{} is of the tenant {other}: it is taken back from it before it is given to another", record.name));
        }
    }
    // A machine of a tenant is on the tenant's networks and no others, so
    // one that is given, or taken back, is first put where it may be.
    if let Some((first, more)) = crate::registry::networks_of_machine(&cluster, &id).await {
        let wrong = match &to {
            Some(tenant) => {
                let mut wrong = None;
                for network in first.clone().into_iter().filter(|_| !moves).chain(more.clone()) {
                    if !crate::networks::find(&network).await.is_some_and(|n| n.tenant.as_deref() == Some(tenant.as_str()) || n.allowed.iter().any(|t| t == tenant)) {
                        wrong = Some(format!("it is on the network {network}, which the tenant {tenant} may not use"));
                    }
                }
                if first.is_none() && !moves {
                    wrong = Some("its first card is on the machines' own network, which is the provider's".to_string());
                }
                wrong.map(|why| format!("{why}: stop it and give it with the network of the tenant it goes on (caimanos tenant give MACHINE --to {tenant} --network default)"))
            }
            // Taken back: its first card moves with it when a network is said.
            None => first.into_iter().filter(|_| !moves).chain(more).find(|n| n.contains('@')).map(|network| format!("it is on the network {network}, which is the tenant's: stop it and take it with the network of the provider it goes on (caimanos tenant take MACHINE --from {name} --network default)")),
        };
        if let Some(why) = wrong {
            return refuse(StatusCode::CONFLICT, format!("the machine is not given: {why}"));
        }
    }
    // A machine that is given counts, whole, against what the tenant may have.
    let held = match hold(to.as_deref(), of_the_machine(&cluster, &id).await).await {
        Ok(held) => held,
        Err(no) => return no,
    };
    let done = crate::registry::set_tenant(&cluster, &id, to.clone(), back.then_some(name.as_str())).await;
    let_go(held).await;
    match done {
        Ok(Some(record)) => {
            let text = match &to {
                Some(tenant) => format!("{} gave this machine to the tenant {tenant}.", me.sub),
                None => format!("{} took this machine back from the tenant {name}: it is the provider's.", me.sub),
            };
            note(Level::Info, Some((&record.id, &record.name)), text);
            Json(json!({ "id": record.id, "name": record.name, "tenant": record.tenant })).into_response()
        }
        Ok(None) => refuse(StatusCode::NOT_FOUND, format!("there is no machine {id}")),
        Err(e) => refuse(crate::registry::status_of(&e), format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_answer_about_a_machine_is_gone_through_whole() {
        let mut answer = json!({ "vm": { "name": "a", "nodeName": "nodo-1", "network": "web@acme", "nics": [{ "network": "default@acme", "node": 3 }] }, "networks": ["web@acme", "dmz"] });
        seen_through(&mut answer);
        assert_eq!(answer, json!({ "vm": { "name": "a", "network": "web", "nics": [{ "network": "default" }] }, "networks": ["web", "dmz"] }));
    }

    use super::*;

    #[test]
    fn a_name_says_its_tenant() {
        assert_eq!(of_name("ana@acme"), Some("acme"));
        assert_eq!(of_name("ana"), None);
    }

    #[test]
    fn the_name_of_a_tenant_is_plain() {
        for good in ["acme", "a1", "north-1", "0day"] {
            assert_eq!(wrong_with_name(good), None, "{good}");
        }
        for bad in ["a", "Acme", "acme/x", "ac me", "-acme", "acme@x", "a.b", &"x".repeat(25)] {
            assert!(wrong_with_name(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn an_account_of_a_tenant_asks_only_for_what_is_answered_by_tenant() {
        let may = |method: Method, path: &str| is_theirs(&method, path).is_ok();
        for path in ["/api/vms", "/api/vms/vm-1", "/api/vms/vm-1/disks", "/api/vms/vm-1/snapshots", "/api/vms/vm-1/nics", "/api/volumes", "/api/volumes/vol-1", "/api/events", "/api/images", "/api/usage/vms/vm-1", "/api/usage/vms/vm-1/network", "/api/users", "/api/auth/tokens", "/api/auth/me"] {
            assert!(may(Method::GET, path), "{path}");
        }
        // Its networks and the cards of its machines.
        assert!(may(Method::GET, "/api/networks") && may(Method::POST, "/api/networks") && may(Method::DELETE, "/api/networks/web"));
        assert!(!may(Method::POST, "/api/networks/web/check") && !may(Method::PUT, "/api/networks/web"));
        assert!(may(Method::POST, "/api/vms") && may(Method::POST, "/api/vms/vm-1/clone") && may(Method::POST, "/api/vms/vm-1/nics") && may(Method::DELETE, "/api/vms/vm-1/nics/2"));
        assert!(!may(Method::POST, "/api/vms/vm-1/nics/trunk") && !may(Method::DELETE, "/api/vms/vm-1/nics/trunk") && !may(Method::PUT, "/api/vms/vm-1/nics/1") && !may(Method::PUT, "/api/vms/vm-1/nics/1/mirror"));
        for path in ["/api/vms/vm-1/start", "/api/vms/vm-1/stop", "/api/vms/vm-1/snapshots", "/api/vms/vm-1/snapshots/s/revert", "/api/vms/vm-1/disks", "/api/volumes", "/api/volumes/vol-1/attach", "/api/users", "/api/auth/tokens"] {
            assert!(may(Method::POST, path), "{path}");
        }
        for (method, path) in [(Method::GET, "/api/replicated/stores"), (Method::POST, "/api/replicated/stores"), (Method::GET, "/api/replicated/stores/st-1"), (Method::DELETE, "/api/replicated/stores/st-1"), (Method::POST, "/api/replicated/stores/st-1/pools"), (Method::DELETE, "/api/replicated/stores/st-1/pools/one")] {
            assert!(!may(method, path), "{path}");
        }
        assert!(may(Method::GET, "/api/tenant") && !may(Method::PUT, "/api/tenant"));
        // What reaches its machines: its groups, their rules, which machine is in which, what was dropped.
        assert!(may(Method::GET, "/api/firewall") && may(Method::POST, "/api/firewall/groups") && may(Method::DELETE, "/api/firewall/groups/web") && may(Method::PUT, "/api/firewall/groups/web"));
        assert!(may(Method::POST, "/api/firewall/groups/web/rules") && may(Method::PUT, "/api/firewall/groups/web/rules") && may(Method::DELETE, "/api/firewall/groups/web/rules/r-1"));
        assert!(may(Method::PUT, "/api/firewall/machines/vm-1") && may(Method::GET, "/api/firewall/machines/vm-1/dropped") && !may(Method::POST, "/api/firewall"));
        // The backups of its machines; not where they go, nor plans, the key, copies or locks.
        assert!(may(Method::GET, "/api/backups") && may(Method::GET, "/api/backups/stores") && may(Method::POST, "/api/vms/vm-1/backups"));
        assert!(may(Method::GET, "/api/backups/bk-1") && may(Method::PUT, "/api/backups/bk-1") && may(Method::DELETE, "/api/backups/bk-1"));
        assert!(may(Method::POST, "/api/backups/bk-1/verify") && may(Method::POST, "/api/backups/bk-1/restore") && may(Method::POST, "/api/backups/bk-1/restore-over"));
        for (method, path) in [(Method::POST, "/api/backups/stores"), (Method::DELETE, "/api/backups/stores/bs-1"), (Method::POST, "/api/backups/stores/bs-1/clean"), (Method::POST, "/api/backups/plans"), (Method::POST, "/api/backups/plans/bp-1/run"), (Method::POST, "/api/backups/key"), (Method::DELETE, "/api/backups/running/job-1"), (Method::POST, "/api/backups/bk-1/copy"), (Method::POST, "/api/backups/bk-1/lock"), (Method::POST, "/api/backups")] {
            assert!(!may(method, path), "{path}");
        }
        assert!(may(Method::DELETE, "/api/vms/vm-1"));
        assert!(may(Method::PUT, "/api/vms/vm-1"));
        assert!(may(Method::PUT, "/api/auth/password"));
        // The platform, and everything that reaches beyond the tenant.
        for path in [
            "/api/nodes", "/api/cluster", "/api/cluster/token", "/api/stores", "/api/san/luns", "/api/drs", "/api/networks/web", "/api/networks/web/check", "/api/firewall/groups", "/api/firewall/groups/web", "/api/firewall/machines/vm-1", "/api/firewall/status", "/api/backups/plans", "/api/backups/key", "/api/backups/running", "/api/backups/stores/bs-1", "/api/alerts", "/api/audit", "/api/logs", "/api/links", "/api/at/other/api/vms",
            "/api/everywhere/vms", "/api/tenants", "/api/tenants/acme", "/api/gpus", "/api/imports", "/api/arrivals", "/api/volumes/space", "/api/usage/cluster", "/api/usage/nodes/n1", "/api/auth/sources", "/api/auth/admin-password", "/api/vms/vm-1/placement", "/api/vms/vm-1/backups",
            "/api/vms/vm-1/nics/0/capture", "/api/vms/vm-1/nics/0/mirror", "/api/vms/vm-1/nics/0", "/api/some/route/of/tomorrow",
        ] {
            assert!(!may(Method::GET, path), "{path}");
        }
        for path in ["/api/vms/vm-1/move", "/api/vms/vm-1/migrate", "/api/vms/vm-1/send", "/api/vms/vm-1/nics/trunk", "/api/images/x/share", "/api/events"] {
            assert!(!may(Method::POST, path), "{path}");
        }
    }

    #[test]
    fn what_is_asked_is_held_against_what_the_tenant_may_have() {
        let quota = Quota { machines: Some(2), cpus: Some(4), mem_mib: None, disk_gib: Some(10), networks: Some(1), backup_gib: None };
        let used = Amount { machines: 1, cpus: 3, mem_mib: 4096, disk_gib: 10, networks: 1 };
        // Fits: one machine more, one processor more, any memory.
        assert_eq!(over("acme", &quota, used, Amount { machines: 1, cpus: 1, mem_mib: 1 << 20, disk_gib: 0, networks: 0 }), None);
        // One processor too many, and it says how many there are.
        let why = over("acme", &quota, used, Amount { machines: 1, cpus: 2, ..Default::default() }).unwrap();
        assert!(why.contains("acme") && why.contains("processors: 2 asked, 3 of 4 given already") && !why.contains("machines:"), "{why}");
        // The disk is full to the last GiB.
        assert!(over("acme", &quota, used, Amount { disk_gib: 1, ..Default::default() }).unwrap().contains("disk: 1 GiB asked, 10 of 10 GiB"));
        assert!(over("acme", &quota, used, Amount { networks: 1, ..Default::default() }).unwrap().contains("networks: 1 asked, 1 of 1 given already"));
        // Over a limit that was lowered: the rest can still be given.
        let lowered = Quota { machines: Some(1), cpus: Some(1), ..Default::default() };
        assert_eq!(over("acme", &lowered, used, Amount { mem_mib: 512, disk_gib: 5, ..Default::default() }), None);
        assert!(over("acme", &lowered, used, Amount { machines: 1, ..Default::default() }).is_some());
        // No limit at all.
        assert_eq!(over("acme", &Quota::default(), used, Amount { machines: 100, cpus: 100, mem_mib: 1 << 30, disk_gib: 1 << 20, networks: 500 }), None);
    }

    #[test]
    fn a_making_that_never_said_it_ended_is_forgotten() {
        let old = Utc::now() - chrono::Duration::seconds(HELD_LASTS + 5);
        let held = Some(json!([
            { "id": "a", "amount": Amount { machines: 1, ..Default::default() }, "at": Utc::now() },
            { "id": "b", "amount": Amount { machines: 1, ..Default::default() }, "at": old },
            { "id": "c" },
        ]));
        let still: Vec<String> = being_made(&held).into_iter().map(|(id, _, _)| id).collect();
        assert_eq!(still, ["a"]);
        assert_eq!(written(&[]), None);
    }

    #[test]
    fn a_tenant_written_before_quotas_reads_as_one_with_no_limit() {
        let tenant: Tenant = serde_json::from_value(json!({ "id": "tn-0", "name": "acme", "active": true, "created": Utc::now() })).unwrap();
        assert_eq!(tenant.quota, None);
        assert!(json!(tenant).get("quota").is_none());
    }

    #[test]
    fn a_thing_of_a_tenant_is_kept_by_its_name_and_the_tenant() {
        assert_eq!(full("web", "acme"), "web@acme");
        assert_eq!(plain("web@acme"), "web");
        assert_eq!(plain("lab"), "lab");
    }

    #[tokio::test]
    async fn a_machine_of_the_provider_goes_on_no_network_of_a_tenant() {
        assert_eq!(network_for(None, None).await, Ok(None));
        assert_eq!(network_for(None, Some("lab")).await, Ok(Some("lab".into())));
        assert!(network_for(None, Some("web@acme")).await.unwrap_err().contains("network of a tenant"));
    }
}
