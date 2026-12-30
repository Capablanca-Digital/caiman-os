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
pub const NOT_YET: &str = "An account of a tenant does not make machines yet: the provider makes them for the tenant until tenants have networks and quotas of their own";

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
        ["users"] | ["users", ..] => true,
        ["auth", "tokens"] | ["auth", "tokens", _] => true,
        ["events"] | ["images"] => reads,
        ["usage", "vms", ..] => reads,
        ["volumes"] | ["volumes", _] | ["volumes", _, "attach" | "detach"] => parts.get(1) != Some(&"space"),
        ["vms"] if reads => true,
        ["vms"] => return Err(NOT_YET),
        ["vms", _] => true,
        ["vms", _, what] => match *what {
            "clone" => return Err(NOT_YET),
            "start" | "stop" | "force-stop" | "reboot" | "reset" | "pause" | "continue" | "suspend" | "console" | "disks" | "snapshots" => true,
            // Which networks a machine is on is not the tenant's to say
            // until it has networks.
            "nics" => reads,
            // Where a machine is, what it is sent to, what it carries
            // and where it is copied are the provider's.
            _ => false,
        },
        ["vms", _, "disks", _] | ["vms", _, "snapshots", _] | ["vms", _, "snapshots", _, "revert"] => true,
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
            for hidden in ["node", "nodeName", "ownerId", "ownerAddr", "takenFrom", "onlyOn", "apart", "placedBecause", "zone", "hypervisor"] {
                fields.remove(hidden);
            }
        }
    }
    vm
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
    json!({ "machines": machines, "volumes": volumes, "users": users, "tokens": tokens })
}

async fn shown(cluster: &caiman_cluster::Cluster, tenant: &Tenant) -> Value {
    let mut shown = json!(tenant);
    shown["has"] = holdings(cluster, &tenant.name).await;
    shown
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
    if let Some(behind) = members_that_do_not_know(&cluster).await {
        return refuse(StatusCode::CONFLICT, format!("{behind} does not run a version that knows of tenants, or does not answer: every node of the cluster must before the first tenant is made"));
    }
    let tenant = Tenant { id: fresh_id(), name: new.name, description, active: true, created: Utc::now() };
    let put = Command::Swap { key: format!("{PREFIX}{}", tenant.name), expect: None, value: Some(json!(tenant)) };
    match cluster.write(put).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return refuse(StatusCode::CONFLICT, format!("there is already a tenant named {}", tenant.name)),
        Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}")),
    }
    known().write().unwrap().insert(tenant.name.clone(), tenant.clone());
    note(Level::Info, None, format!("{} made the tenant {} ({}).", me.sub, tenant.name, tenant.id));
    (StatusCode::CREATED, Json(shown(&cluster, &tenant).await)).into_response()
}

/// Where a member says that it knows of tenants.
fn knows_key(node: u64) -> String {
    format!("node/{node}/tenants")
}

/// Runs for the life of the API: this node says, in the cluster's
/// record, that it knows what a tenant is.
pub async fn say_so() {
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            let key = knows_key(cluster.id());
            if cluster.get(&key).await != Some(json!(1)) {
                let _ = cluster.write(Command::Put { key, value: json!(1) }).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// The first member that has not said it knows of tenants, by its address.
async fn members_that_do_not_know(cluster: &caiman_cluster::Cluster) -> Option<String> {
    for member in cluster.status().members {
        if member.id != cluster.id() && cluster.get(&knows_key(member.id)).await != Some(json!(1)) {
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
    if tenant != before {
        let put = Command::Swap { key: format!("{PREFIX}{name}"), expect: Some(was), value: Some(json!(tenant)) };
        match cluster.write(put).await {
            Ok(reply) if reply.applied => {}
            Ok(_) => return refuse(StatusCode::CONFLICT, "that tenant was changed meanwhile; look again"),
            Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}")),
        }
        known().write().unwrap().insert(tenant.name.clone(), tenant.clone());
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
    let left: Vec<String> = ["machines", "volumes", "users", "tokens"].iter().filter(|what| has[**what].as_u64().unwrap_or(0) > 0).map(|what| format!("{} {what}", has[*what])).collect();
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
    note(Level::Info, None, format!("{} removed the tenant {} ({}).", me.sub, tenant.name, tenant.id));
    Json(json!({ "removed": tenant.name, "id": tenant.id })).into_response()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Given {
    /// Give it back to the provider instead.
    #[serde(default)]
    back: bool,
}

/// `PUT /api/tenants/:name/machines/:id` -- a machine becomes the
/// tenant's, with the disks and snapshots that go with it; or, with
/// `back`, the provider's again.
pub async fn give_machine(Extension(me): Extension<Claims>, Path((name, id)): Path<(String, String)>, given: Option<Json<Given>>) -> Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let back = given.is_some_and(|Json(given)| given.back);
    match find(&name) {
        Some(tenant) if tenant.active || back => {}
        Some(_) => return refuse(StatusCode::CONFLICT, format!("the tenant {name} is switched off: nothing is given to it")),
        None => return refuse(StatusCode::NOT_FOUND, format!("there is no tenant {name}")),
    }
    let to = if back { None } else { Some(name.clone()) };
    match crate::registry::set_tenant(&cluster, &id, to.clone(), back.then_some(name.as_str())).await {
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
        for path in ["/api/vms/vm-1/start", "/api/vms/vm-1/stop", "/api/vms/vm-1/snapshots", "/api/vms/vm-1/snapshots/s/revert", "/api/vms/vm-1/disks", "/api/volumes", "/api/volumes/vol-1/attach", "/api/users", "/api/auth/tokens"] {
            assert!(may(Method::POST, path), "{path}");
        }
        for (method, path) in [(Method::GET, "/api/replicated/stores"), (Method::POST, "/api/replicated/stores"), (Method::GET, "/api/replicated/stores/st-1"), (Method::DELETE, "/api/replicated/stores/st-1"), (Method::POST, "/api/replicated/stores/st-1/pools"), (Method::DELETE, "/api/replicated/stores/st-1/pools/one")] {
            assert!(!may(method, path), "{path}");
        }
        assert!(may(Method::DELETE, "/api/vms/vm-1"));
        assert!(may(Method::PUT, "/api/vms/vm-1"));
        assert!(may(Method::PUT, "/api/auth/password"));
        // The platform, and everything that reaches beyond the tenant.
        for path in [
            "/api/nodes", "/api/cluster", "/api/cluster/token", "/api/stores", "/api/san/luns", "/api/drs", "/api/networks", "/api/firewall", "/api/firewall/machines/vm-1", "/api/backups", "/api/backups/stores", "/api/alerts", "/api/audit", "/api/logs", "/api/links", "/api/at/other/api/vms",
            "/api/everywhere/vms", "/api/tenants", "/api/tenants/acme", "/api/gpus", "/api/imports", "/api/arrivals", "/api/volumes/space", "/api/usage/cluster", "/api/usage/nodes/n1", "/api/auth/sources", "/api/auth/admin-password", "/api/vms/vm-1/placement", "/api/vms/vm-1/backups",
            "/api/vms/vm-1/nics/0/capture", "/api/vms/vm-1/nics/0/mirror", "/api/vms/vm-1/nics/0", "/api/some/route/of/tomorrow",
        ] {
            assert!(!may(Method::GET, path), "{path}");
        }
        for path in ["/api/vms/vm-1/move", "/api/vms/vm-1/migrate", "/api/vms/vm-1/send", "/api/vms/vm-1/nics", "/api/vms/vm-1/nics/trunk", "/api/images/x/share", "/api/events"] {
            assert!(!may(Method::POST, path), "{path}");
        }
        // Not yet, and told so.
        assert_eq!(is_theirs(&Method::POST, "/api/vms"), Err(NOT_YET));
        assert_eq!(is_theirs(&Method::POST, "/api/vms/vm-1/clone"), Err(NOT_YET));
    }
}
