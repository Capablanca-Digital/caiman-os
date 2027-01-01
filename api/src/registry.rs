//! The cluster's record of virtual machines.
//!
//! In a cluster, what a virtual machine *is* lives in the shared record:
//! its definition, the node that owns it, whether it should be running, and
//! its address. What it is *doing* stays on the owner: the process, the tap,
//! the console, the disk file, the figures. Nobody but the owner knows
//! whether a machine is running right now, so that is asked of the owner
//! each time and never copied into the record, where it could go stale.
//!
//! Keys: `vm/<id>` holds a [`VmRecord`]; `ip/<address>` holds the id of the
//! machine the address belongs to. Both are claimed with a conditional
//! write, so of two nodes that want the same identifier or address exactly
//! one gets it.
//!
//! A node that is in no cluster uses none of this: its `state.json` files
//! are the whole truth, as before.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::node::SECRET_HEADER;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::vm::state::{VmState, VmStatus};

const VM: &str = "vm/";
const IP: &str = "ip/";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Desired {
    Running,
    Stopped,
}

/// One virtual machine, as the whole cluster knows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmRecord {
    pub id: String,
    pub name: String,
    /// The member that runs it and holds its disk.
    pub owner: u64,
    pub desired: Desired,
    pub cpus: u8,
    pub mem_mib: u64,
    pub disk_gib: Option<u64>,
    pub firmware: Option<String>,
    pub disk_bus: Option<String>,
    pub net_model: Option<String>,
    pub nested_virt: bool,
    pub mac: String,
    /// None for a machine that came with an address another one already
    /// holds in the cluster: it keeps its own on its node's network.
    pub ip: Option<String>,
    pub uuid: String,
    pub created_at: DateTime<Utc>,
    /// "shared" when its disk is on the cluster's shared store.
    #[serde(default)]
    pub storage: Option<String>,
    /// The external network it is on, which not every node may carry.
    #[serde(default)]
    pub network: Option<String>,
    /// Everything a member needs to run the machine without asking the one
    /// that had it: its whole description, with nothing of the moment in it
    /// (no process, no tap, no figures). Absent in records written before
    /// this existed; their owner adds it.
    #[serde(default)]
    pub definition: Option<Value>,
    /// Set when the machine was taken from a node that was lost: the node
    /// it was on. Its new owner starts it once it knows that node is not
    /// running it, and then clears this.
    #[serde(default)]
    pub taken_from: Option<u64>,
    /// Set while the machine is being moved, running, to another member:
    /// that member. Written before the machine is stopped, so that the
    /// stop need not wait for the record. While it stands, the machine
    /// runs on its owner or on this member, never both, and which one is
    /// told by where its monitor is (see `settle`).
    #[serde(default)]
    pub moving_to: Option<u64>,
    /// A group whose machines are kept on different nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apart: Option<String>,
    /// The only members it may be on, if it is tied to some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_on: Option<Vec<u64>>,
    /// The groups it is in, for what may reach it: see `firewall.rs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// The tenant it is of: see `tenants.rs`. None: the provider's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

/// The stores a machine in the record keeps disks on. One that is on a
/// store and whose disks do not say which is on the hand-mounted one.
pub fn stores_of(r: &VmRecord) -> Vec<String> {
    match crate::stores::used_by_definition(r.definition.as_ref()) {
        used if used.is_empty() && r.storage.as_deref() == Some("shared") => vec![crate::stores::DEFAULT.to_string()],
        used => used,
    }
}

/// Every store a node must be able to use to run the machine: those of
/// [`stores_of`], and the stores on a LUN its volumes are on.
pub fn needs_of(r: &VmRecord) -> Vec<String> {
    let mut needs = stores_of(r);
    let volumes = r.definition.as_ref().and_then(|d| d.get("disks")).and_then(Value::as_array).map(|d| d.as_slice()).unwrap_or(&[]);
    for (store, _) in volumes.iter().filter_map(|d| d.get("path").and_then(Value::as_str)).filter_map(crate::lvm::of_path) {
        if !needs.contains(&store) {
            needs.push(store);
        }
    }
    needs
}

/// Whether a machine that needs `store` was taken from `node` and is not
/// yet running where it was given.
pub async fn being_taken_from(cluster: &Cluster, node: u64, store: &str) -> bool {
    stored(cluster).await.iter().any(|(_, r)| r.taken_from == Some(node) && needs_of(r).iter().any(|s| s == store))
}

/// What placement needs to know of a machine in the record.
fn to_place(r: &VmRecord) -> Wanted<'_> {
    Wanted { vcpus: r.cpus as u32, mem_mib: r.mem_mib, apart: r.apart.as_deref(), only_on: r.only_on.as_deref() }
}

/// A machine's description with what belongs to the moment taken out.
pub fn definition_of(state: &VmState) -> Value {
    let mut d = state.clone();
    d.status = VmStatus::ShutOff;
    d.power_state = "Stopped".into();
    d.fault = None;
    d.task_state = None;
    d.pid = None;
    d.tap = None;
    d.pty = None;
    d.console_log = None;
    d.node_name = String::new();
    d.uplink = String::new();
    d.started_at = None;
    d.launched_at = None;
    d.terminated_at = None;
    d.cpu_usage_pct = 0.0;
    d.mem_used_mib = 0;
    d.net_rx_mbps = 0.0;
    d.net_tx_mbps = 0.0;
    d.uptime_secs = 0;
    serde_json::to_value(d).unwrap_or(Value::Null)
}

impl VmRecord {
    pub fn of(state: &VmState, owner: u64, desired: Desired, ip: Option<String>) -> Self {
        Self {
            id: state.id.clone(),
            name: state.name.clone(),
            owner,
            desired,
            cpus: state.cpus,
            mem_mib: state.mem_mib,
            disk_gib: state.disk_size_gib,
            firmware: state.firmware.clone(),
            disk_bus: state.disk_bus.clone(),
            net_model: state.net_model.clone(),
            nested_virt: state.nested_virt,
            mac: state.mac.clone(),
            ip,
            uuid: state.uuid.clone(),
            created_at: state.created_at,
            storage: state.storage.clone(),
            network: state.network.clone(),
            definition: Some(definition_of(state)),
            taken_from: None,
            moving_to: None,
            apart: None,
            only_on: None,
            groups: Vec::new(),
            tenant: state.tenant.clone(),
        }
    }
}

/// Why a change was not made. Each has its own answer to the caller.
#[derive(Debug)]
pub enum Refusal {
    /// The machine belongs to another member.
    Elsewhere { id: String, owner: u64, addr: Option<String> },
    /// This node cannot reach a majority, so it must not change anything:
    /// the rest of the cluster may be deciding otherwise right now.
    NoMajority,
    /// The request itself is wrong.
    Invalid(String),
    /// The machine is not in a state where this can be done.
    NotNow(String),
    /// The owner of the machine, or the member named, does not answer.
    Silent { addr: String },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Elsewhere { id, owner, addr } => match addr {
                Some(addr) => write!(f, "{id} runs on another node of the cluster ({addr}); ask that node"),
                None => write!(f, "{id} runs on another node of the cluster (member {owner}); ask that node"),
            },
            Refusal::NoMajority => write!(
                f,
                "this node cannot reach a majority of the cluster, so it changes nothing; running machines keep running"
            ),
            Refusal::Invalid(why) | Refusal::NotNow(why) => write!(f, "{why}"),
            Refusal::Silent { addr } => write!(f, "the node at {addr} does not answer, and only it can do this"),
        }
    }
}

impl std::error::Error for Refusal {}

/// The status a failed change is answered with.
pub fn status_of(error: &anyhow::Error) -> StatusCode {
    match error.downcast_ref::<Refusal>() {
        Some(Refusal::Elsewhere { .. }) | Some(Refusal::NotNow(_)) => StatusCode::CONFLICT,
        Some(Refusal::NoMajority) | Some(Refusal::Silent { .. }) => StatusCode::SERVICE_UNAVAILABLE,
        Some(Refusal::Invalid(_)) => StatusCode::BAD_REQUEST,
        None => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

// ---- the record itself ----------------------------------------------------------

fn parse(value: Value) -> Option<VmRecord> {
    serde_json::from_value(value).ok()
}

pub async fn record(cluster: &Cluster, id: &str) -> Option<VmRecord> {
    cluster.get(&format!("{VM}{id}")).await.and_then(parse)
}

/// Every record with the exact value the cluster holds for it.
///
/// A change to a record is a conditional write: "replace this value". The
/// value named has to be the stored one as it is stored, not this
/// program's reading of it written out again. A record written by an older
/// version lacks the fields added since, and written out again it would
/// have them, empty: not the same value, and the write would do nothing.
async fn stored(cluster: &Cluster) -> Vec<(Value, VmRecord)> {
    cluster.list(VM).await.into_iter().filter_map(|(_, v)| parse(v.clone()).map(|r| (v, r))).collect()
}

/// Replace a record, if it still is what was read. True if it was replaced.
async fn replace(cluster: &Cluster, was: Value, new: &VmRecord) -> Result<bool> {
    let reply = cluster
        .write(Command::Swap { key: format!("{VM}{}", new.id), expect: Some(was), value: Some(serde_json::to_value(new)?) })
        .await?;
    Ok(reply.applied)
}

pub async fn records(cluster: &Cluster) -> Vec<VmRecord> {
    cluster.list(VM).await.into_iter().filter_map(|(_, v)| parse(v)).collect()
}

/// Claim an address for `id`: `prefer` if given, the lowest free one
/// otherwise. Claiming one the machine already holds succeeds.
pub async fn claim_ip(cluster: &Cluster, id: &str, prefer: Option<&str>) -> Result<String> {
    let mine = json!(id);
    let take = |ip: String| {
        let (cluster, mine) = (cluster.clone(), mine.clone());
        async move {
            let reply = cluster
                .write(Command::Swap { key: format!("{IP}{ip}"), expect: None, value: Some(mine.clone()) })
                .await?;
            Ok::<bool, anyhow::Error>(reply.applied || reply.previous.as_ref() == Some(&mine))
        }
    };
    if let Some(ip) = prefer {
        let n = u32::from(ip.parse::<Ipv4Addr>().with_context(|| format!("{ip} is not an address"))?);
        let (first, last) = crate::vmnet::pool();
        if !(first..=last).contains(&n) {
            bail!("{ip} is outside the machines' network");
        }
        if take(ip.to_string()).await? {
            return Ok(ip.to_string());
        }
        bail!("{ip} belongs to another machine of the cluster");
    }
    let held = cluster.list(IP).await;
    if let Some((key, _)) = held.iter().find(|(_, holder)| *holder == mine) {
        return Ok(key.trim_start_matches(IP).to_string());
    }
    let used: BTreeSet<u32> = held
        .iter()
        .filter_map(|(key, _)| key.trim_start_matches(IP).parse::<Ipv4Addr>().ok())
        .map(u32::from)
        .collect();
    // The same pool caiman-cni hands out from when the node is alone.
    let (first, last) = crate::vmnet::pool();
    for n in (first..=last).filter(|n| !used.contains(n)) {
        let ip = Ipv4Addr::from(n).to_string();
        // Lost to another node between the look and the claim: next one.
        if take(ip.clone()).await? {
            return Ok(ip);
        }
    }
    bail!("the cluster has no free address left for a machine")
}

/// Give an address back, if `id` is the one that holds it.
pub async fn release_ip(cluster: &Cluster, id: &str, ip: &str) -> Result<()> {
    cluster.write(Command::Swap { key: format!("{IP}{ip}"), expect: Some(json!(id)), value: None }).await?;
    Ok(())
}

/// Enter a new machine. Fails if the identifier is taken.
pub async fn enter(cluster: &Cluster, record: &VmRecord) -> Result<()> {
    let reply = cluster
        .write(Command::Swap {
            key: format!("{VM}{}", record.id),
            expect: None,
            value: Some(serde_json::to_value(record)?),
        })
        .await?;
    if !reply.applied {
        bail!("the cluster already has a machine called {}", record.id);
    }
    Ok(())
}

/// Say whether a machine should be running. Returns false if the cluster
/// has no such machine.
pub async fn want(cluster: &Cluster, id: &str, desired: Desired) -> Result<bool> {
    let key = format!("{VM}{id}");
    // Someone else may change the record between the read and the write;
    // the write then does nothing and it is read again.
    for _ in 0..5 {
        let Some(current) = cluster.get(&key).await else { return Ok(false) };
        let Some(mut record) = parse(current.clone()) else { return Ok(false) };
        if record.desired == desired {
            return Ok(true);
        }
        record.desired = desired;
        let reply = cluster
            .write(Command::Swap { key: key.clone(), expect: Some(current), value: Some(serde_json::to_value(&record)?) })
            .await?;
        if reply.applied {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the record of {id} kept changing; try again")
}

/// Take a machine out of the record and free its address.
pub async fn forget(cluster: &Cluster, id: &str) -> Result<()> {
    // The IPv6 addresses it took itself: only the node that runs it
    // knows them, and only while the machine is in the record.
    let own = crate::firewall::own_of(cluster, id).await;
    let reply = cluster.write(Command::Delete { key: format!("{VM}{id}") }).await?;
    let was = reply.previous.and_then(parse);
    // The addresses kept for its other cards, each in its card's name.
    for card in crate::nics::cards_in(was.as_ref().and_then(|r| r.definition.as_ref())) {
        if let Some(ip) = &card.ip {
            release_ip(cluster, &crate::nics::card_id(id, card.n), ip).await?;
        }
    }
    let ip = was.and_then(|r| r.ip);
    if let Some(ip) = &ip {
        release_ip(cluster, id, ip).await?;
    }
    // And no node goes on following what it had open.
    if ip.is_some() || !own.is_empty() {
        crate::firewall::forget_everywhere(cluster, ip.as_deref().unwrap_or(""), own).await;
    }
    Ok(())
}

// ---- what the rest of the API calls ---------------------------------------------

fn must_have_majority(cluster: &Cluster) -> Result<()> {
    if cluster.status().has_quorum {
        Ok(())
    } else {
        Err(Refusal::NoMajority.into())
    }
}

/// Before a machine is created. In a cluster: an address for it, claimed in
/// the record. Alone: nothing, the node picks the address itself.
pub async fn reserve(id: &str) -> Result<Option<String>> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(None) };
    must_have_majority(&cluster)?;
    Ok(Some(claim_ip(&cluster, id, None).await?))
}

/// Whether no machine of this cluster has `ip`; with `ours`, also
/// whether it is of the machines' own network here.
pub async fn address_is_free(cluster: &Cluster, ip: &str, ours: bool) -> std::result::Result<(), String> {
    let Ok(parsed) = ip.parse::<Ipv4Addr>() else { return Err(format!("{ip} is not an address")) };
    if ours {
        let (first, last) = crate::vmnet::pool();
        if !(first..=last).contains(&u32::from(parsed)) {
            return Err(format!("{ip} is not of the machines' network of this cluster, which is {}", crate::vmnet::cidr()));
        }
    }
    match cluster.get(&format!("{IP}{ip}")).await {
        Some(_) => Err(format!("{ip} belongs to another machine of this cluster")),
        None => Ok(()),
    }
}

/// Claim, on the machines' own network, the address a machine had in
/// the cluster it comes from.
pub async fn reserve_this(id: &str, ip: &str) -> Result<Option<String>> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(None) };
    must_have_majority(&cluster)?;
    Ok(Some(claim_ip(&cluster, id, Some(ip)).await.map_err(|e| Refusal::Invalid(format!("{e:#}")))?))
}

/// Claim the address asked for a machine of an external network: any
/// address, but one that no other machine of the cluster has.
pub async fn reserve_given(id: &str, ip: &str) -> Result<Option<String>> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(Some(ip.to_string())) };
    must_have_majority(&cluster)?;
    let mine = json!(id);
    let reply = cluster.write(Command::Swap { key: format!("{IP}{ip}"), expect: None, value: Some(mine.clone()) }).await?;
    if reply.applied || reply.previous.as_ref() == Some(&mine) {
        Ok(Some(ip.to_string()))
    } else {
        Err(Refusal::Invalid(format!("{ip} belongs to another machine of the cluster")).into())
    }
}

/// A stopped machine is given another address. The new one is claimed
/// before the old one is let go, so a refusal leaves it as it was. `new`
/// None on the internal network is one from the cluster's range; on an
/// external network it is none at all (the site's DHCP). Alone, the node
/// keeps no record and the address asked for is the answer.
pub async fn readdress(id: &str, old: Option<&str>, new: Option<&str>, internal: bool) -> Result<Option<String>> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(new.map(str::to_string)) };
    must_have_majority(&cluster)?;
    match new {
        Some(ip) => {
            let got = if internal {
                claim_ip(&cluster, id, Some(ip)).await.map_err(|e| Refusal::Invalid(format!("{e:#}")))?
            } else {
                reserve_given(id, ip).await?.unwrap_or_else(|| ip.to_string())
            };
            if let Some(old) = old.filter(|old| *old != got) {
                release_ip(&cluster, id, old).await?;
            }
            Ok(Some(got))
        }
        None => {
            // Let go first: asked for any address, the record would hand
            // back the one this machine still held.
            if let Some(old) = old {
                release_ip(&cluster, id, old).await?;
            }
            if internal {
                Ok(Some(claim_ip(&cluster, id, None).await?))
            } else {
                Ok(None)
            }
        }
    }
}

/// The external network of every machine that is on one, for counting:
/// once for each card a machine has on it.
pub async fn networks_in_use() -> Vec<String> {
    match crate::cluster::current().await {
        Some(cluster) => stored(&cluster).await.into_iter().flat_map(|(_, r)| crate::nics::networks_in(r.definition.as_ref()).into_iter().chain(r.network)).collect(),
        None => VmState::list_all().into_iter().flat_map(|s| s.nics.iter().flat_map(crate::nics::networks_of).chain(s.network).collect::<Vec<_>>()).collect(),
    }
}

/// Every network the machines of `tenant` are on, once for each card.
pub async fn networks_of_tenant(tenant: &str) -> Vec<String> {
    match crate::cluster::current().await {
        Some(cluster) => stored(&cluster).await.into_iter().filter(|(_, r)| r.tenant.as_deref() == Some(tenant)).flat_map(|(_, r)| crate::nics::networks_in(r.definition.as_ref()).into_iter().chain(r.network)).collect(),
        None => Vec::new(),
    }
}

/// The networks the machine `id` is on: its first card's (none for the
/// machines' own network) and those of its other cards.
pub async fn networks_of_machine(cluster: &Cluster, id: &str) -> Option<(Option<String>, Vec<String>)> {
    record(cluster, id).await.map(|r| (r.network.clone().filter(|n| !n.is_empty() && n != "default"), crate::nics::networks_in(r.definition.as_ref())))
}

/// Every address a machine of the cluster holds, as numbers.
pub async fn addresses_held(cluster: &Cluster) -> BTreeSet<u32> {
    cluster.list(IP).await.iter().filter_map(|(key, _)| key.trim_start_matches(IP).parse::<Ipv4Addr>().ok()).map(u32::from).collect()
}

/// The machines that have cards beyond the first, by their ids: two of
/// them must not name those cards' taps alike (see nics.rs).
pub async fn ids_with_cards() -> Vec<String> {
    match crate::cluster::current().await {
        Some(cluster) => stored(&cluster).await.into_iter().filter(|(_, r)| !crate::nics::networks_in(r.definition.as_ref()).is_empty()).map(|(_, r)| r.id).collect(),
        None => VmState::list_all().into_iter().filter(|s| !s.nics.is_empty()).map(|s| s.id).collect(),
    }
}

/// For each of a machine's cards beyond the first, the members its
/// network truly reaches. A network that is no longer there holds
/// nothing back here: the machine is refused where it starts, with the
/// card named.
async fn carriers_of_cards(cluster: &Cluster, r: &VmRecord) -> Vec<BTreeSet<u64>> {
    let mut all = Vec::new();
    for name in crate::nics::networks_in(r.definition.as_ref()) {
        if let Some(network) = crate::networks::find(&name).await {
            all.push(crate::networks::carriers(cluster, &network).await);
        }
    }
    all
}

/// After a machine was created here and is running.
pub async fn created(state: &VmState, reserved: Option<&str>, stopped: bool) {
    let Some(cluster) = crate::cluster::current().await else { return };
    // The address in the record is the one claimed for it, whatever the
    // node's network set-up reported back.
    let ip = reserved.map(str::to_string).or_else(|| state.ip.clone());
    let mut record = VmRecord::of(state, cluster.id(), if stopped { Desired::Stopped } else { Desired::Running }, ip);
    // A clone is born in the groups of the machine it was made from.
    record.groups = crate::firewall::born_in(&state.id);
    // Not fatal: the machine runs, and the next pass of `run` enters it.
    if let Err(e) = enter(&cluster, &record).await {
        warn!("cluster: {} runs here but is not in the record yet: {e:#}", state.id);
    }
}

/// A machine that was reserved for and then could not be created.
pub async fn abandoned(id: &str, ip: Option<&str>) {
    let (Some(cluster), Some(ip)) = (crate::cluster::current().await, ip) else { return };
    if let Err(e) = release_ip(&cluster, id, ip).await {
        warn!("cluster: could not give {ip} back after {id} failed to start: {e:#}");
    }
}

/// Before starting, stopping or deleting `id` on this node: it must be this
/// node's, and this node must be with the majority.
pub async fn may_change(id: &str) -> Result<()> {
    // Being sent to another cluster: it is as it is until that ends.
    if let Some(to) = crate::moving::leaving(id) {
        return Err(Refusal::NotNow(format!("{id} is being sent to the cluster {to}: nothing else is done with it until that ends")).into());
    }
    let Some(cluster) = crate::cluster::current().await else { return Ok(()) };
    if let Some(record) = record(&cluster, id).await {
        if record.owner != cluster.id() {
            let addr = cluster.status().members.into_iter().find(|m| m.id == record.owner).map(|m| m.addr);
            return Err(Refusal::Elsewhere { id: id.to_string(), owner: record.owner, addr }.into());
        }
    }
    must_have_majority(&cluster)
}

/// Record whether a machine of this node should be running.
pub async fn wanted(id: &str, desired: Desired) -> Result<()> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(()) };
    want(&cluster, id, desired).await.map(|_| ())
}

/// A machine of this node was given other processors or memory: the
/// record says so too, for whichever member runs it next.
pub async fn redefined(state: &VmState) -> Result<()> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(()) };
    let key = format!("{VM}{}", state.id);
    for _ in 0..5 {
        let Some(current) = cluster.get(&key).await else { return Ok(()) };
        let Some(mut record) = parse(current.clone()) else { return Ok(()) };
        record.name = state.name.clone();
        record.cpus = state.cpus;
        record.mem_mib = state.mem_mib;
        record.disk_bus = state.disk_bus.clone();
        record.net_model = state.net_model.clone();
        record.ip = state.ip.clone();
        record.network = state.network.clone();
        record.definition = Some(definition_of(state));
        let reply = cluster
            .write(Command::Swap { key: key.clone(), expect: Some(current), value: Some(serde_json::to_value(&record)?) })
            .await?;
        if reply.applied {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the record of {} kept changing; try again", state.id)
}

/// A machine of this node was deleted.
pub async fn deleted(id: &str) -> Result<()> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(()) };
    forget(&cluster, id).await
}

/// Whether this node owns the machine, it should be running, and it is not
/// one being brought back from a lost node.
pub async fn wanted_running_here(cluster: &Cluster, id: &str) -> bool {
    match record(cluster, id).await {
        Some(r) => r.owner == cluster.id() && r.desired == Desired::Running && r.taken_from.is_none(),
        // Not in the record yet: it is this node's until the record says otherwise.
        None => true,
    }
}

/// A machine's process ended by itself. If it ended well the guest switched
/// itself off: it is no longer wanted running, or the next start of this
/// API would bring back a machine its user switched off. If it ended badly
/// the monitor failed, and the machine is still wanted: writing "stopped"
/// for it would be the record saying something nobody asked for.
pub async fn exited(id: &str, ended_well: bool) {
    if !ended_well {
        warn!("cluster: the monitor of {id} ended badly; the machine is still wanted running");
        return;
    }
    // Killed because this node lost the store: still wanted running, and
    // another node will take it.
    if crate::guard::killed_by_the_guard(id) {
        return;
    }
    // Shut down because its node is being restarted or switched off: it
    // is still wanted running, and is started when the node is back.
    if crate::power::going_off() {
        return;
    }
    let Some(cluster) = crate::cluster::current().await else { return };
    match record(&cluster, id).await {
        Some(r) if r.owner == cluster.id() && r.desired == Desired::Running => {}
        _ => return,
    }
    if let Err(e) = want(&cluster, id, Desired::Stopped).await {
        warn!("cluster: {id} stopped by itself and the record could not be told: {e:#}");
    }
}

// ---- passing a request on to the member it is for --------------------------------

/// Send a request to another member and hand back its answer as it came.
pub(crate) async fn relay(addr: &str, method: reqwest::Method, path: &str, body: Option<Value>) -> Response {
    let (http, addr) = crate::cluster::to(addr).await;
    let mut request = http
        .request(method, format!("{addr}{path}"))
        .header(SECRET_HEADER, crate::cluster::secret())
        // The member that does it notes who asked for it.
        .header(crate::events::ASKED_BY_HEADER, crate::events::asking().unwrap_or_default())
        // Stopping a machine waits for its guest; creating one copies a disk,
        // across the network if it goes to the shared store.
        // Making one on a LUN writes its whole disk, which takes longer.
        // A snapshot copies every disk of a machine, whole where the file
        // system cannot share blocks. A backup reads every disk whole, and
        // restoring one writes them. Sending one to another cluster sends
        // every disk there.
        .timeout(Duration::from_secs(if path == "/cluster/vms" || path.ends_with("/snapshots") || path.contains("/backups") || path.ends_with("/send") { 6 * 3600 } else { 600 }));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let answer = match request.send().await {
        Ok(answer) => answer,
        Err(_) => {
            let e: anyhow::Error = Refusal::Silent { addr: addr.to_string() }.into();
            return (status_of(&e), Json(json!({ "error": e.to_string() }))).into_response();
        }
    };
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let bytes = answer.bytes().await.unwrap_or_default();
    if bytes.is_empty() {
        return status.into_response();
    }
    (status, [(axum::http::header::CONTENT_TYPE, "application/json")], bytes).into_response()
}

/// A change to a machine of another member: pass it on and return what that
/// member said. None if the machine is this node's, or there is no cluster.
pub async fn pass_on(id: &str, action: &str) -> Option<Response> {
    pass_on_with(id, action, None).await
}

pub async fn pass_on_with(id: &str, action: &str, body: Option<Value>) -> Option<Response> {
    let cluster = crate::cluster::current().await?;
    let record = record(&cluster, id).await?;
    if record.owner == cluster.id() {
        return None;
    }
    let addr = cluster.status().members.into_iter().find(|m| m.id == record.owner).map(|m| m.addr);
    // Reading (the console's text) is a GET; everything else changes something.
    let method = if matches!(action, "console" | "screen") { reqwest::Method::GET } else { reqwest::Method::POST };
    Some(match addr {
        Some(addr) => relay(&addr, method, &format!("/cluster/vms/{id}/{action}"), body).await,
        // Its owner is no longer a member: nobody can act on it.
        None => {
            let e: anyhow::Error = Refusal::Elsewhere { id: id.to_string(), owner: record.owner, addr: None }.into();
            (status_of(&e), Json(json!({ "error": e.to_string() }))).into_response()
        }
    })
}

/// Where the member that owns `id` is, if that is not this node.
pub async fn owner_elsewhere(id: &str) -> Option<String> {
    let cluster = crate::cluster::current().await?;
    let record = record(&cluster, id).await?;
    if record.owner == cluster.id() {
        return None;
    }
    cluster.status().members.into_iter().find(|m| m.id == record.owner).map(|m| m.addr)
}

/// Which member `name` means: its address, the host in its address, or its
/// number. Ok(None) is this node.
pub fn member_named(name: &str, me: u64, members: &[(u64, String)]) -> Result<Option<String>> {
    let without_scheme = |addr: &str| addr.split_once("://").map(|(_, rest)| rest.to_string()).unwrap_or_else(|| addr.to_string());
    let found = members
        .iter()
        .find(|(id, addr)| addr == name || without_scheme(addr) == name || host_of(addr) == name || id.to_string() == name);
    match found {
        Some((id, _)) if *id == me => Ok(None),
        Some((_, addr)) => Ok(Some(addr.clone())),
        None => {
            let known: Vec<String> = members.iter().map(|(_, addr)| host_of(addr)).collect();
            Err(Refusal::Invalid(format!("no node called {name} in this cluster; there are {}", known.join(", "))).into())
        }
    }
}

/// A create that names a node: pass it on if the node is another member.
/// None means create it here.
pub async fn pass_create_on(node: Option<&str>, request: Value) -> Result<Option<Response>> {
    let Some(name) = node else { return Ok(None) };
    let Some(cluster) = crate::cluster::current().await else {
        return Err(Refusal::Invalid("this node is in no cluster, so a machine cannot be placed on another one".into()).into());
    };
    // By the name people call the node, too, as everything else that
    // names a node takes it.
    let (id, addr) = member_called(&cluster, name).await?;
    if id == cluster.id() {
        return Ok(None);
    }
    Ok(Some(relay(&addr, reqwest::Method::POST, "/cluster/vms", Some(request)).await))
}

/// The member a person means by `name`: the name it gave itself, its
/// address, the host in its address, or its number.
pub async fn member_called(cluster: &Cluster, name: &str) -> Result<(u64, String)> {
    let members = cluster.status().members;
    let mut known = Vec::new();
    for m in &members {
        let called = node_name(cluster, m.id).await;
        let without_scheme = m.addr.split_once("://").map(|(_, rest)| rest).unwrap_or(&m.addr);
        if called == name || m.addr == name || without_scheme == name || host_of(&m.addr) == name || m.id.to_string() == name {
            return Ok((m.id, m.addr.clone()));
        }
        known.push(called);
    }
    Err(Refusal::Invalid(format!("no node called {name} in this cluster; there are {}", known.join(", "))).into())
}

/// Where a machine of this node should go when the node is emptied: the
/// address of the node the others are left best off with, or why none.
pub async fn place_elsewhere(cluster: &Cluster, r: &VmRecord) -> std::result::Result<String, String> {
    let me = cluster.id();
    let members = cluster.status().members;
    let mut able = Vec::new();
    for m in &members {
        if m.id != me && crate::guard::writing_to_the_store(m.id) && !crate::guard::in_maintenance(cluster, m.id).await && !crate::drain::is_out(cluster, m.id).await {
            able.push(m.id);
        }
    }
    // Only where every store it keeps a disk on is.
    let needs = needs_of(r);
    able.retain(|id| crate::guard::has_all(&needs, *id, me) && crate::replicated::may_run(r.definition.as_ref(), *id));
    if let Some(network) = match &r.network {
        Some(name) => crate::networks::find(name).await,
        None => None,
    } {
        let carry = crate::networks::carriers(cluster, &network).await;
        able.retain(|id| carry.contains(id));
    }
    // And where the network of each of its other cards is.
    for carry in carriers_of_cards(cluster, r).await {
        able.retain(|id| carry.contains(id));
    }
    // One that is in a group, only where its rules can be loaded.
    if !r.groups.is_empty() {
        let filter = crate::firewall::able(cluster).await;
        able.retain(|id| filter.contains(id));
    }
    let all = stored(cluster).await;
    let (capacity, load) = picture(cluster, &all).await;
    let wanted = to_place(r);
    // A machine that is off takes no room where it goes, until it is started.
    let wanted = if r.desired == Desired::Running { wanted } else { Wanted { vcpus: 0, mem_mib: 0, ..wanted } };
    match crate::placement::place(&wanted, &able, &capacity, &load, &crate::drs::limits(cluster).await, false) {
        Ok(chosen) => members.iter().find(|m| m.id == chosen.node).map(|m| m.addr.clone()).ok_or_else(|| "the node chosen left the cluster meanwhile".to_string()),
        Err(why_not) => {
            let mut names = BTreeMap::new();
            for (node, _) in &why_not {
                names.insert(*node, node_name(cluster, *node).await);
            }
            Err(format!("no other node has room for it ({})", crate::placement::said(&why_not, |id| names.get(&id).cloned().unwrap_or_else(|| id.to_string()))))
        }
    }
}

/// What there is to even out: the machines that could be moved, the
/// nodes that take machines, and what each has and holds.
pub async fn for_balancing(cluster: &Cluster) -> crate::drs::Picture {
    let me = cluster.id();
    let members = cluster.status().members;
    let (mut able, mut names, mut addrs) = (Vec::new(), BTreeMap::new(), BTreeMap::new());
    for m in &members {
        names.insert(m.id, node_name(cluster, m.id).await);
        addrs.insert(m.id, m.addr.clone());
        if (m.id == me || crate::guard::writing_to_the_store(m.id)) && !crate::guard::in_maintenance(cluster, m.id).await && !crate::drain::is_out(cluster, m.id).await {
            able.push(m.id);
        }
    }
    let all = stored(cluster).await;
    let (capacity, load) = picture(cluster, &all).await;
    let (mut machines, mut machine_names) = (Vec::new(), BTreeMap::new());
    for (_, r) in &all {
        // What can be moved without stopping: on the shared store,
        // running, and not on its way somewhere already.
        if r.storage.as_deref() != Some("shared") || r.desired != Desired::Running || r.moving_to.is_some() || !able.contains(&r.owner) {
            continue;
        }
        // One on a replicated store is not carried running yet.
        if crate::replicated::in_definition(r.definition.as_ref()) {
            continue;
        }
        // Only where its network is, only where it was tied to, and only
        // where every store it keeps a disk on is.
        let mut only_on = r.only_on.clone();
        let needs = needs_of(r);
        if needs.iter().any(|store| store != crate::stores::DEFAULT) || !able.iter().all(|id| crate::guard::has_all(&needs, *id, me)) {
            let have: Vec<u64> = able.iter().copied().filter(|id| crate::guard::has_all(&needs, *id, me)).collect();
            only_on = Some(only_on.map_or_else(|| have.clone(), |tied| tied.into_iter().filter(|id| have.contains(id)).collect()));
        }
        if let Some(network) = match &r.network {
            Some(name) => crate::networks::find(name).await,
            None => None,
        } {
            let carry = crate::networks::carriers(cluster, &network).await;
            only_on = Some(only_on.map_or_else(|| carry.iter().copied().collect(), |tied| tied.into_iter().filter(|id| carry.contains(id)).collect()));
        }
        for carry in carriers_of_cards(cluster, r).await {
            only_on = Some(only_on.map_or_else(|| carry.iter().copied().collect(), |tied| tied.into_iter().filter(|id| carry.contains(id)).collect()));
        }
        if !r.groups.is_empty() {
            let filter = crate::firewall::able(cluster).await;
            only_on = Some(only_on.map_or_else(|| filter.iter().copied().collect(), |tied| tied.into_iter().filter(|id| filter.contains(id)).collect()));
        }
        machine_names.insert(r.id.clone(), r.name.clone());
        machines.push(crate::placement::Movable { id: r.id.clone(), on: r.owner, vcpus: r.cpus as u32, mem_mib: r.mem_mib, apart: r.apart.clone(), only_on });
    }
    crate::drs::Picture { machines, machine_names, names, addrs, able, capacity, load }
}

/// Move a machine to the member at `to`, asked of any node: its owner
/// is the one that does it.
pub async fn move_wherever_it_is(cluster: &Cluster, id: &str, to: &str) -> Result<()> {
    let r = record(cluster, id).await.context("the machine is no longer in the record")?;
    if r.owner == cluster.id() {
        return move_away(id, to, &HowToMove::default()).await.map(|_| ());
    }
    let owner = cluster.status().members.into_iter().find(|m| m.id == r.owner).map(|m| m.addr).context("the node that has the machine is no longer a member")?;
    let answer = relay(&owner, reqwest::Method::POST, &format!("/cluster/vms/{id}/move"), Some(json!({ "node": to }))).await;
    if answer.status().is_success() {
        return Ok(());
    }
    let body = axum::body::to_bytes(answer.into_body(), 1 << 16).await.unwrap_or_default();
    let said: Value = serde_json::from_slice(&body).unwrap_or_default();
    bail!("{}", said["error"].as_str().unwrap_or("the node that has it refused, and did not say why"))
}

/// Set the rules of where a machine may be: a group to be kept apart
/// from (`Some("")` for none) and the nodes it is tied to, by name
/// (`Some(vec![])` for any). `None` leaves that rule as it is.
pub async fn set_rules(id: &str, apart: Option<String>, nodes: Option<Vec<String>>) -> Result<Value> {
    let Some(cluster) = crate::cluster::current().await else {
        return Err(Refusal::Invalid("this node is in no cluster, so there is nowhere else for a machine to be".into()).into());
    };
    if let Some(group) = apart.as_deref().filter(|g| !g.is_empty()) {
        if group.len() > 40 || !group.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
            return Err(Refusal::Invalid("a group is named with letters, digits, hyphens, underscores and dots, 40 at most".into()).into());
        }
    }
    let mut tied = None;
    if let Some(names) = &nodes {
        let mut ids = Vec::new();
        for name in names {
            ids.push(member_called(&cluster, name).await?.0);
        }
        tied = Some(ids);
    }
    let key = format!("{VM}{id}");
    for _ in 0..5 {
        let current = cluster.get(&key).await.ok_or_else(|| Refusal::Invalid(format!("there is no machine {id}")))?;
        let mut r = parse(current.clone()).context("the record of the machine cannot be read")?;
        if let Some(group) = &apart {
            r.apart = Some(group.clone()).filter(|g| !g.is_empty());
        }
        if let Some(ids) = &tied {
            r.only_on = Some(ids.clone()).filter(|ids| !ids.is_empty());
        }
        let reply = cluster.write(Command::Swap { key: key.clone(), expect: Some(current), value: Some(serde_json::to_value(&r)?) }).await?;
        if reply.applied {
            let mut on = Vec::new();
            for node in r.only_on.iter().flatten() {
                on.push(node_name(&cluster, *node).await);
            }
            let rules = match (&r.apart, on.is_empty()) {
                (None, true) => "none: it may be on any node, beside any machine".to_string(),
                (Some(group), true) => format!("kept on another node than the other machines of the group {group}"),
                (None, false) => format!("only on {}", on.join(", ")),
                (Some(group), false) => format!("only on {}, and kept apart from the other machines of the group {group}", on.join(", ")),
            };
            note(Level::Info, Some((id, &r.name)), format!("Rules of where this machine may be: {rules}. They count from the next time it is placed or moved; it is not moved now."));
            return Ok(json!({ "id": id, "name": r.name, "apart": r.apart, "onlyOn": on }));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the record of {id} kept changing; try again")
}

/// Give a machine to a tenant, or back to the provider (`None`). With
/// `only_from`, only a machine that is of that tenant now. The record as
/// it is now, or nothing if there is no such machine.
pub async fn set_tenant(cluster: &Cluster, id: &str, tenant: Option<String>, only_from: Option<&str>) -> Result<Option<VmRecord>> {
    let key = format!("{VM}{id}");
    for _ in 0..5 {
        let Some(current) = cluster.get(&key).await else { return Ok(None) };
        let mut r = parse(current.clone()).context("the record of the machine cannot be read")?;
        if only_from.is_some_and(|from| r.tenant.as_deref() != Some(from)) {
            return Ok(None);
        }
        if r.tenant.is_some() && tenant.is_some() && r.tenant != tenant {
            return Err(Refusal::Invalid(format!("{} is of the tenant {}: it is taken back from it before it is given to another", r.name, r.tenant.as_deref().unwrap_or_default())).into());
        }
        // What may reach it was said for whose it was.
        if r.tenant != tenant && !r.groups.is_empty() {
            return Err(Refusal::Invalid(format!("{} is in groups of the firewall ({}): take it out of them first, since they are not the tenant's", r.name, r.groups.join(", "))).into());
        }
        r.tenant = tenant.clone();
        let reply = cluster.write(Command::Swap { key: key.clone(), expect: Some(current), value: Some(serde_json::to_value(&r)?) }).await?;
        if reply.applied {
            return Ok(Some(r));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the record of {id} kept changing; try again")
}

/// Set the groups a machine is in, for what may reach it. The record as
/// it is now, or nothing if there is no such machine. `id` may be its
/// name.
pub async fn set_groups(cluster: &Cluster, id: &str, groups: Vec<String>) -> Result<Option<VmRecord>> {
    let id = match records(cluster).await.into_iter().find(|r| r.id == id || r.name == id) {
        Some(r) => r.id,
        None => return Ok(None),
    };
    let key = format!("{VM}{id}");
    for _ in 0..5 {
        let Some(current) = cluster.get(&key).await else { return Ok(None) };
        let mut r = parse(current.clone()).context("the record of the machine cannot be read")?;
        r.groups = groups.clone();
        let reply = cluster.write(Command::Swap { key: key.clone(), expect: Some(current), value: Some(serde_json::to_value(&r)?) }).await?;
        if reply.applied {
            return Ok(Some(r));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the record of {id} kept changing; try again")
}

/// A create this node decided another member should do.
pub async fn pass_create_to(addr: &str, request: Value) -> Response {
    relay(addr, reqwest::Method::POST, "/cluster/vms", Some(request)).await
}

/// Where a machine nobody placed is to be made.
pub enum Placed {
    /// On this node, and why if there is something to say.
    Here(Option<String>),
    /// On another member.
    There { addr: String, why: String },
}

/// The node for a new machine when the request names none: the one with
/// most room among those that can make it. That is every node that uses
/// the shared store when the machine's disk goes there and its image is
/// there too; anything of this node alone (an image only it has, a
/// kernel or a disk given by path) keeps the machine here.
pub async fn place_new(req: &crate::vm::runner::CreateVmRequest) -> Result<Placed> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(Placed::Here(None)) };
    if req.storage.as_deref() == Some("local") || req.disk.is_some() || req.clone_of.is_some() || req.kernel.is_some() || req.initrd.is_some() {
        return Ok(Placed::Here(None));
    }
    if req.firmware.as_deref().is_some_and(|f| !matches!(f, "" | "default" | "compat")) {
        return Ok(Placed::Here(None));
    }
    // The store asked for, or the hand-mounted one. One that is not there
    // is refused where the machine is made, which says why.
    let store = match req.storage.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => crate::stores::DEFAULT.to_string(),
        Some(asked) => match crate::stores::id_called(&cluster, asked).await {
            Ok(id) => id,
            Err(_) => return Ok(Placed::Here(None)),
        },
    };
    // A replicated store is asked of each node below: this one may have
    // given it no disk when others have.
    if !store.starts_with("rs-") && crate::stores::ready(&cluster, &store).await.is_err() {
        return Ok(Placed::Here(None));
    }
    let image = req.base_image.as_deref().unwrap_or("caiman-base-1.0.img");
    if !crate::images::on_the_store(image) {
        return Ok(Placed::Here(Some(format!("its image, {image}, is on this node and not on the shared store, so no other node was looked at"))));
    }
    let me = cluster.id();
    let members = cluster.status().members;
    let mut able = Vec::new();
    for m in &members {
        // Where the store it goes to is, and the one its image is read from.
        let stores = [store.clone(), crate::stores::DEFAULT.to_string()];
        if crate::guard::has_all(&stores, m.id, me) && !crate::guard::in_maintenance(&cluster, m.id).await && !crate::drain::is_out(&cluster, m.id).await {
            able.push(m.id);
        }
    }
    if let Some(name) = req.network.as_deref().map(str::trim).filter(|n| !n.is_empty() && *n != "default") {
        if let Some(network) = crate::networks::find(name).await {
            let carry = crate::networks::carriers(&cluster, &network).await;
            able.retain(|id| carry.contains(id));
        }
    }
    for name in &req.more_networks {
        if let Some(network) = crate::networks::find(name.trim()).await {
            let carry = crate::networks::carriers(&cluster, &network).await;
            able.retain(|id| carry.contains(id));
        }
    }
    if able.is_empty() {
        // Room is not what is missing: no node was looked at for room.
        let named = crate::stores::name_of(&cluster, &store).await;
        return Err(Refusal::NotNow(format!(
            "no node can make this machine now: none is in service with the store {named} ready{}{}. A store just added takes up to half a minute to be ready on every node (see: caimanos store list)",
            if store == crate::stores::DEFAULT { "" } else { " and with the store shared, where its image is read from" },
            if !req.more_networks.is_empty() { ", and carries all its networks" } else if req.network.as_deref().map(str::trim).is_some_and(|n| !n.is_empty() && n != "default") { ", and carries its network" } else { "" },
        ))
        .into());
    }
    let all = stored(&cluster).await;
    let (capacity, load) = picture(&cluster, &all).await;
    let wanted = Wanted { vcpus: req.cpus.unwrap_or(1) as u32, mem_mib: req.mem_mib.unwrap_or(256), ..Default::default() };
    let chosen = match crate::placement::place(&wanted, &able, &capacity, &load, &crate::drs::limits(&cluster).await, true) {
        Ok(chosen) => chosen.node,
        Err(why_not) => {
            let mut names = BTreeMap::new();
            for (node, _) in &why_not {
                names.insert(*node, node_name(&cluster, *node).await);
            }
            return Err(Refusal::NotNow(format!(
                "no node has room for a machine of {} MiB and {} processors ({}). Name a node to make it there all the same",
                wanted.mem_mib,
                wanted.vcpus,
                crate::placement::said(&why_not, |id| names.get(&id).cloned().unwrap_or_else(|| id.to_string()))
            ))
            .into());
        }
    };
    let why = if able.len() > 1 { format!("of the {} nodes that could take it, the one with most room", able.len()) } else { "the only node that could take it".to_string() };
    if chosen == me {
        return Ok(Placed::Here(Some(why)));
    }
    let addr = members.iter().find(|m| m.id == chosen).map(|m| m.addr.clone()).context("the node chosen left the cluster meanwhile")?;
    Ok(Placed::There { addr, why })
}

/// Whether a request between members shows the cluster's secret.
pub async fn is_from_a_member(headers: &HeaderMap) -> bool {
    let given = headers.get(SECRET_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    matches!(crate::cluster::current().await, Some(cluster) if cluster.knows(given))
}

// ---- moving a machine to another member --------------------------------------------

/// Move one of this node's machines to another member. Only a stopped
/// machine whose disk is on the shared store can move: the move is a change
/// of owner in the record, and the disk stays where it is.
/// Where a machine of this node is to go, with everything that can be
/// told beforehand already checked.
struct Destination {
    cluster: Cluster,
    key: String,
    /// The record as it is kept, for the conditional write.
    current: Value,
    old: VmRecord,
    addr: String,
    target: u64,
    state: VmState,
}

async fn destination(id: &str, to: &str) -> Result<Destination> {
    let invalid = |why: String| -> anyhow::Error { Refusal::Invalid(why).into() };
    let not_now = |why: String| -> anyhow::Error { Refusal::NotNow(why).into() };
    let Some(cluster) = crate::cluster::current().await else {
        return Err(invalid("this node is in no cluster, so there is nowhere to move a machine to".into()));
    };
    may_change(id).await?;
    let key = format!("{VM}{id}");
    let Some(current) = cluster.get(&key).await else {
        return Err(not_now(format!("{id} is not in the cluster's record yet; try again in a moment")));
    };
    let old = parse(current.clone()).context("the record of the machine cannot be read")?;

    let members = cluster.status().members;
    // By the name people call the node, too, as the lists show it.
    let (to_id, addr) = member_called(&cluster, to).await?;
    if to_id == cluster.id() {
        return Err(invalid(format!("{id} is already on this node")));
    }
    let target = members.iter().find(|m| m.addr == addr).expect("named from this list");

    if let Some(there) = old.moving_to {
        return Err(not_now(format!("{} is being moved to {} right now; wait for that to end", old.name, node_name(&cluster, there).await)));
    }
    let state = VmState::load(id).with_context(|| format!("{id} is not on this node"))?;
    if !old.groups.is_empty() && !crate::firewall::able(&cluster).await.contains(&target.id) {
        return Err(invalid(format!(
            "{} is in the group{} {}, and {} cannot load the rules between machines (see: caimanos firewall status)",
            state.name,
            if old.groups.len() == 1 { "" } else { "s" },
            old.groups.join(", "),
            host_of(&addr)
        )));
    }
    if let Some(name) = &state.network {
        if let Some(network) = crate::networks::find(name).await {
            if !crate::networks::carriers(&cluster, &network).await.contains(&target.id) {
                return Err(invalid(format!(
                    "{} is on the network {name}, which {} cannot carry: {}",
                    state.name,
                    host_of(&addr),
                    crate::networks::why_not(&cluster, &network, target.id).await
                )));
            }
        }
    }
    // Each of its other cards must find its network there too.
    for (nic, name) in state.nics.iter().flat_map(|nic| crate::nics::networks_of(nic).into_iter().map(move |name| (nic, name))) {
        if let Some(network) = crate::networks::find(&name).await {
            if !crate::networks::carriers(&cluster, &network).await.contains(&target.id) {
                return Err(invalid(format!(
                    "the card {} of {} is on the network {}, which {} cannot carry: {}",
                    nic.n,
                    state.name,
                    name,
                    host_of(&addr),
                    crate::networks::why_not(&cluster, &network, target.id).await
                )));
            }
        }
    }
    if state.storage.as_deref() != Some("shared") {
        return Err(invalid(format!(
            "the disk of {} is on this node, not on the shared store, so no other node can run it",
            state.name
        )));
    }
    // One on a replicated store goes only to a node that keeps a copy of
    // all it has, and not while it runs.
    let definition = serde_json::to_value(&state).ok();
    if crate::replicated::in_definition(definition.as_ref()) {
        if state.is_alive() {
            return Err(not_now(format!("{} is on a replicated store, and a machine there is not moved while it runs yet: shut it down and move it stopped", state.name)));
        }
        if !crate::replicated::may_run(definition.as_ref(), target.id) {
            return Err(invalid(format!("{} is on a replicated store, and {} keeps no copy of it: it runs only on a node that keeps one (see: caimanos vm show {})", state.name, host_of(&addr), state.name)));
        }
    }
    // The other node must be there, and must see the same store. It is
    // asked directly: who is responding is something only the leader
    // knows, and this node need not be the leader.
    let (http, at) = crate::cluster::to(&addr).await;
    let store = http
        .get(format!("{at}/cluster/storage"))
        .header(SECRET_HEADER, crate::cluster::secret())
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| Refusal::Silent { addr: addr.clone() })?
        .json::<Value>()
        .await
        .unwrap_or_default();
    // Every store the machine keeps a disk on: its own and its volumes'.
    for needed in crate::stores::used_by_state(&state).into_iter().chain(crate::lvm::stores_of_state(&state)) {
        let (there, called) = if needed == crate::stores::DEFAULT {
            (&store["shared"], "the shared store".to_string())
        } else {
            (&store["stores"][needed.as_str()], format!("the store {}", crate::stores::name_of(&cluster, &needed).await))
        };
        if there["available"] != json!(true) {
            let why = there["reason"].as_str().unwrap_or("it did not say, and may run a version that knows only the shared store");
            return Err(not_now(format!("the node at {addr} cannot use {called}: {why}")));
        }
    }
    let target = target.id;
    Ok(Destination { cluster, key, current, old, addr, target, state })
}

/// `POST /api/vms/:id/move`. A stopped machine changes hands and stays
/// stopped. A running one is carried: suspended here, taken to the other
/// node and resumed there, where it goes on from where it was.
pub async fn move_away(id: &str, to: &str, how: &HowToMove) -> Result<Value> {
    // A mirror is made by this node's kernel between two of its taps.
    if let Ok(state) = VmState::load(id) {
        if let Some(why) = crate::mirrors::holds(&state, &VmState::list_all()) {
            return Err(Refusal::NotNow(format!("{} stays on this node: {why}", state.name)).into());
        }
    }
    let d = destination(id, to).await?;
    if d.state.is_alive() {
        // It takes its memory with it: where it goes must have room, by
        // the count that would have chosen the node.
        if let Some(why) = no_room_on(&d.cluster, d.target, d.state.cpus as u32, d.state.mem_mib, Some(id)).await {
            if !how.force {
                return Err(Refusal::NotNow(format!("{why}. The cluster's administrator can move it all the same with --force")).into());
            }
            note(Level::Warn, Some((id, &d.state.name)), format!("Moved by force, past the cluster's limits: {why}."));
        }
        return carry(d, how).await;
    }
    if crate::vm::runner::is_suspended(id) {
        return Err(Refusal::NotNow(format!(
            "{} is suspended, and what it holds in memory would be left behind: start it and move it running, or shut it down first",
            d.state.name
        ))
        .into());
    }
    let Destination { cluster, key, current, old, addr, target, state } = d;
    let not_now = |why: String| -> anyhow::Error { Refusal::NotNow(why).into() };
    // The change itself: one conditional write. From here on the machine is
    // the other node's, and this node refuses to start it.
    let mut new = old.clone();
    new.owner = target;
    new.desired = Desired::Stopped;
    new.storage = state.storage.clone();
    new.definition = Some(definition_of(&state));
    let reply = cluster
        .write(Command::Swap { key, expect: Some(current), value: Some(serde_json::to_value(&new)?) })
        .await?;
    if !reply.applied {
        return Err(not_now(format!("the record of {id} changed meanwhile; try again")));
    }
    info!("cluster: {id} ({}) moved to {addr}", state.name);
    note(Level::Info, Some((id, &state.name)), format!("Moved by an administrator to {}. Its disk stayed on its store.", node_name(&cluster, target).await));

    // What this node kept of it. The disk and the seed stay on the store.
    crate::vm::runner::cni_del(id).await;
    for log in ["log", "vmm.log"] {
        let _ = std::fs::remove_file(format!("{}/{id}.{log}", crate::vm::state::STATE_DIR));
    }
    if let Err(e) = VmState::forget_here(id) {
        warn!("cluster: {id} moved away, and its directory here could not be removed: {e:#}");
    }
    // Tell the other node now; it would notice by itself within seconds.
    let _ = relay(&addr, reqwest::Method::POST, &format!("/cluster/vms/{id}/arrive"), None).await;
    Ok(json!({ "id": id, "name": state.name, "ownerId": target.to_string(), "ownerAddr": addr, "node": host_of(&addr) }))
}

// ---- carrying a running machine to another member -----------------------------

/// The format of a saved machine. Kept in step with the monitor's
/// (`FORMAT` in `vmm/src/snapshot.rs`): two nodes that differ here cannot
/// hand a running machine to each other.
const SAVED_FORMAT: u64 = 1;
/// How far apart the clocks of two nodes may be. The guest's clock is
/// moved on by the time it was away, counted with one node's clock at one
/// end and the other's at the other.
const CLOCKS_WITHIN_MS: i64 = 2000;
/// Memory a node keeps for itself beyond what the machine is given.
const ROOM_TO_SPARE_MIB: u64 = 128;
/// How long a saved machine may stop going out before the sending is
/// given up. The machine is stopped all the while: a link that went dead
/// must not keep it so.
const STALLED_AFTER: Duration = Duration::from_secs(15);

/// Machines this node is carrying to another right now. For the moment
/// between the record changing and the other node confirming, this node
/// holds a machine that is no longer its own, on purpose.
fn in_hand() -> &'static std::sync::Mutex<BTreeSet<String>> {
    static IN_HAND: std::sync::OnceLock<std::sync::Mutex<BTreeSet<String>>> = std::sync::OnceLock::new();
    IN_HAND.get_or_init(Default::default)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The processor as a guest sees it through this node: its model and
/// everything it can do. Two nodes with the same answer can run each
/// other's machines without the guest noticing.
fn cpu_of(cpuinfo: &str) -> (String, String) {
    let first = cpuinfo.split("\n\n").next().unwrap_or("");
    let field = |name: &str| {
        first
            .lines()
            .find_map(|line| line.split_once(':').filter(|(key, _)| key.trim() == name).map(|(_, value)| value.trim().to_string()))
            .unwrap_or_default()
    };
    let model = field("model name");
    let mut flags: Vec<String> = field("flags").split_whitespace().map(str::to_string).collect();
    flags.sort();
    let signature = ring::digest::digest(&ring::digest::SHA256, format!("{model}\n{}", flags.join(" ")).as_bytes());
    (model, hex(&signature.as_ref()[..8]))
}

fn mem_available_mib(meminfo: &str) -> u64 {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        .map_or(0, |kib| kib / 1024)
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// What this node says of itself to a member that wants to hand it a
/// running machine.
pub fn fit_here() -> Value {
    let (model, signature) = cpu_of(&std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default());
    json!({
        "cpuModel": model,
        "cpu": signature,
        "memAvailableMib": mem_available_mib(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default()),
        "savedFormat": SAVED_FORMAT,
        // This node can receive a machine without it being stopped,
        "live": true,
        // and be told to run it before the record says it is its own.
        "intent": true,
        // Its monitor takes pages packed in these ways.
        "packs": ["lz4"],
        "nowMs": now_ms(),
    })
}

/// Why a running machine of `mem_mib` cannot go from the node that says
/// `mine` to the one that says `theirs`, if it cannot. `clock_gap_ms` is
/// how far ahead their clock is of this one.
fn unfit(mine: &Value, theirs: &Value, mem_mib: u64, clock_gap_ms: i64, there: &str) -> Option<String> {
    let Some(their_format) = theirs["savedFormat"].as_u64() else {
        return Some(format!("{there} runs a version that cannot take a running machine: update it, or stop the machine and move it stopped"));
    };
    if their_format != mine["savedFormat"].as_u64().unwrap_or(0) {
        return Some(format!("{there} keeps suspended machines in another format (its {their_format}, this node's {}): the two nodes run different versions", mine["savedFormat"]));
    }
    if theirs["cpu"] != mine["cpu"] || theirs["cpu"].as_str().unwrap_or("").is_empty() {
        return Some(format!(
            "{there} has a different processor ({}) from this node ({}), and a running machine cannot change processor. Stop it and move it stopped",
            theirs["cpuModel"].as_str().unwrap_or("unknown"),
            mine["cpuModel"].as_str().unwrap_or("unknown"),
        ));
    }
    let room = theirs["memAvailableMib"].as_u64().unwrap_or(0);
    if room < mem_mib + ROOM_TO_SPARE_MIB {
        return Some(format!("{there} has {room} MiB of memory free and the machine needs {mem_mib}"));
    }
    if clock_gap_ms.abs() > CLOCKS_WITHIN_MS {
        return Some(format!(
            "the clock of {there} is {:.1} s {} this node's, and the machine's own clock would jump by as much. Set the time on both nodes (NTP) and try again",
            clock_gap_ms.abs() as f64 / 1000.0,
            if clock_gap_ms > 0 { "ahead of" } else { "behind" },
        ));
    }
    None
}

/// Identifiers are made here and are plain; one that is not is not used
/// to name a file.
fn plain_id(id: &str) -> bool {
    id.len() <= 40 && id.strip_prefix("vm-").is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

fn arriving_path(id: &str) -> String {
    format!("{}.arriving", crate::vm::runner::saved_path(id))
}

/// On the node a machine is being carried to: take its saved state as it
/// comes and keep it aside. Says how much came and its checksum, for the
/// sender to compare with what it sent.
pub async fn receive_saved(id: &str, body: axum::body::Body) -> Result<Value> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    if !plain_id(id) {
        return Err(Refusal::Invalid(format!("\"{id}\" is not a machine's identifier")).into());
    }
    let path = arriving_path(id);
    if let Some(dir) = std::path::Path::new(&path).parent() {
        tokio::fs::create_dir_all(dir).await.with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut file = tokio::fs::File::create(&path).await.with_context(|| format!("creating {path}"))?;
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut bytes = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(&path).await;
                bail!("the saved machine stopped coming: {e}");
            }
        };
        digest.update(&chunk);
        bytes += chunk.len() as u64;
        if let Err(e) = file.write_all(&chunk).await {
            drop(file);
            let _ = tokio::fs::remove_file(&path).await;
            bail!("writing {path}: {e}");
        }
    }
    file.flush().await.with_context(|| format!("writing {path}"))?;
    Ok(json!({ "bytes": bytes, "sha256": hex(digest.finish().as_ref()) }))
}

/// On the node a machine was being carried to: it is not coming after
/// all. Nothing of it stays, unless it is this node's by the record.
pub async fn discard_saved(id: &str) {
    if !plain_id(id) {
        return;
    }
    stop_expecting(id).await;
    let _ = tokio::fs::remove_file(arriving_path(id)).await;
    if VmState::load(id).is_err() {
        let _ = tokio::fs::remove_dir(VmState::dir(id)).await;
    }
}

/// On the node a machine was carried to, once the record says it is this
/// node's: go on from the saved state that came. If that fails nothing of
/// the machine stays here, and the node it came from takes it back.
pub async fn resume_arrived(id: &str) -> Result<VmState> {
    if !plain_id(id) {
        return Err(Refusal::Invalid(format!("\"{id}\" is not a machine's identifier")).into());
    }
    let arriving = arriving_path(id);
    if !std::path::Path::new(&arriving).is_file() {
        return Err(Refusal::NotNow(format!("no saved machine came for {id}")).into());
    }
    let resumed = async {
        let Some(cluster) = crate::cluster::current().await else { bail!("this node is in no cluster") };
        // The change was agreed by the cluster a moment ago, and this
        // node's copy of the record may not have it yet: wait for it.
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let mine = loop {
            match record(&cluster, id).await {
                Some(r) if r.owner == cluster.id() => break r,
                _ if std::time::Instant::now() >= until => bail!("the record does not give {id} to this node"),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        };
        arrive(&cluster, &mine).await?;
        tokio::fs::rename(&arriving, crate::vm::runner::saved_path(id)).await.context("taking the saved machine")?;
        crate::monitor::started_by_hand(id);
        let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
        crate::vm::runner::restart_vm(id, &hostname).await
    };
    match resumed.await {
        Ok(state) => Ok(state),
        Err(e) => {
            crate::vm::runner::cni_del(id).await;
            let _ = VmState::forget_here(id);
            Err(e)
        }
    }
}

/// Send this node's saved copy of a machine to another member, and make
/// sure what arrived is what was sent.
async fn send_saved(http: &reqwest::Client, at: &str, id: &str) -> Result<u64> {
    use futures::StreamExt;
    let path = crate::vm::runner::saved_path(id);
    let file = tokio::fs::File::open(&path).await.with_context(|| format!("opening {path}"))?;
    let bytes = file.metadata().await?.len();
    let digest = std::sync::Arc::new(std::sync::Mutex::new(ring::digest::Context::new(&ring::digest::SHA256)));
    let seen = std::sync::Arc::clone(&digest);
    // When the last piece was taken to be sent, in milliseconds since the start.
    let began = std::time::Instant::now();
    let moved_at = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let moving = std::sync::Arc::clone(&moved_at);
    let stream = tokio_util::io::ReaderStream::with_capacity(file, 1 << 20).inspect(move |chunk| {
        if let Ok(chunk) = chunk {
            seen.lock().unwrap().update(chunk);
            moving.store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
        }
    });
    let sending = http
        .post(format!("{at}/cluster/vms/{id}/saved"))
        .header(SECRET_HEADER, crate::cluster::secret())
        .header(reqwest::header::CONTENT_LENGTH, bytes)
        .timeout(Duration::from_secs(1800))
        .body(reqwest::Body::wrap_stream(stream))
        .send();
    let stalled = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let quiet = began.elapsed().saturating_sub(Duration::from_millis(moved_at.load(Ordering::Relaxed)));
            if quiet >= STALLED_AFTER {
                break;
            }
        }
    };
    let answer = tokio::select! {
        answer = sending => answer.context("sending the saved machine")?,
        _ = stalled => bail!("nothing of the saved machine has gone out for {} s: the link to the other node is dead or far too slow", STALLED_AFTER.as_secs()),
    };
    let status = answer.status();
    let got: Value = answer.json().await.unwrap_or_default();
    if !status.is_success() {
        bail!("the other node did not take the saved machine ({status}): {}", got["error"].as_str().unwrap_or("it did not say why"));
    }
    let sent = hex(digest.lock().unwrap().clone().finish().as_ref());
    if got["bytes"].as_u64() != Some(bytes) || got["sha256"].as_str() != Some(sent.as_str()) {
        bail!("what arrived at the other node is not what was sent ({} of {bytes} bytes)", got["bytes"]);
    }
    Ok(bytes)
}

/// Start a machine of this node again from its own saved copy.
async fn go_on_here(cluster: &Cluster, id: &str) -> Result<()> {
    want(cluster, id, Desired::Running).await?;
    crate::monitor::started_by_hand(id);
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    crate::vm::runner::restart_vm(id, &hostname).await.map(|_| ())
}

/// Carry a running machine to another member: suspend it here, send what
/// it held in memory, give it to the other node in the record, and have
/// that node go on from where it was. Until the other node confirms,
/// this node keeps its copy, and anything that fails before then ends
/// with the machine running here again.
async fn carry(d: Destination, how: &HowToMove) -> Result<Value> {
    let (id, name, addr) = (d.state.id.clone(), d.state.name.clone(), d.addr.clone());
    let there = node_name(&d.cluster, d.target).await;
    let not_now = |why: String| -> anyhow::Error { Refusal::NotNow(why).into() };
    if d.state.power_state == "Paused" {
        return Err(not_now(format!("{name} is paused: continue it first")));
    }

    // Whether the other node can take it, asked before anything is touched.
    let (http, at) = crate::cluster::to(&addr).await;
    let (asked_at, asked) = (now_ms(), std::time::Instant::now());
    let theirs = http
        .get(format!("{at}/cluster/fit"))
        .header(SECRET_HEADER, crate::cluster::secret())
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| Refusal::Silent { addr: addr.clone() })?
        .json::<Value>()
        .await
        .unwrap_or_default();
    // Their clock against this one's, at the middle of the question.
    let clock_gap = theirs["nowMs"].as_i64().unwrap_or(0) - (asked_at + asked.elapsed().as_millis() as i64 / 2);
    if let Some(why) = unfit(&fit_here(), &theirs, d.state.mem_mib, clock_gap, &there) {
        return Err(not_now(format!("{name} cannot be moved while running: {why}")));
    }

    // Without stopping it, when both ends know how. A machine started by
    // a monitor from before, or a node that has not been updated, is
    // moved the earlier way: suspended, sent and resumed.
    if !how.with_stop {
        if !can_be_sent(&id).await {
            info!("cluster: {id} runs on a monitor that cannot send it while running; moving it with a stop");
        } else if theirs["live"] != json!(true) {
            info!("cluster: {addr} cannot receive a running machine; moving {id} with a stop");
        } else {
            let pack = !how.no_compress && theirs["packs"].as_array().is_some_and(|ways| ways.contains(&json!("lz4")));
            return carry_live(d, how, theirs["intent"] == json!(true), pack).await;
        }
    }
    let Destination { cluster, key, target, mut state, .. } = d;

    // Suspended first. One that cannot be goes on running, untouched.
    want(&cluster, &id, Desired::Stopped).await?;
    let away = std::time::Instant::now();
    if let Err(e) = crate::vm::runner::suspend_vm(&mut state).await {
        let _ = want(&cluster, &id, Desired::Running).await;
        return Err(e.context(format!("{name} could not be suspended to be moved, and goes on running here")));
    }
    // From here the machine is stopped, and every way out starts it again.
    in_hand().lock().unwrap().insert(id.clone());
    let carried = carry_stopped(&cluster, &http, &at, &key, &id, target, &state).await;
    in_hand().lock().unwrap().remove(&id);
    let away_ms = away.elapsed().as_millis() as u64;

    match carried {
        Ok(Handed::Confirmed) => {
            crate::vm::runner::cni_del(&id).await;
            for log in ["log", "vmm.log"] {
                let _ = std::fs::remove_file(format!("{}/{id}.{log}", crate::vm::state::STATE_DIR));
            }
            if let Err(e) = VmState::forget_here(&id) {
                warn!("cluster: {id} was carried away, and its directory here could not be removed: {e:#}");
            }
            info!("cluster: {id} ({name}) carried to {addr} while running, away {away_ms} ms");
            note(Level::Info, Some((&id, &name)), format!("Moved to {there} while running. It was away {:.1} s and went on from where it was.", away_ms as f64 / 1000.0));
            Ok(json!({ "id": id, "name": name, "ownerId": target.to_string(), "ownerAddr": addr, "node": host_of(&addr), "carried": true, "awayMs": away_ms }))
        }
        Ok(Handed::Unconfirmed) => {
            // It is the other node's by the record, and this node cannot
            // know whether it runs there. Not this node's to start.
            crate::vm::runner::cni_del(&id).await;
            let _ = VmState::forget_here(&id);
            note(Level::Error, Some((&id, &name)), format!("Given to {there} while being moved running, and {there} did not confirm that it went on. Look at it there."));
            Err(Refusal::Silent { addr }.into())
        }
        Err(why) => {
            // Still this node's: it goes on here, from this node's copy.
            let back = go_on_here(&cluster, &id).await;
            let away_ms = away.elapsed().as_millis() as u64;
            match back {
                Ok(()) => {
                    note(Level::Warn, Some((&id, &name)), format!("Could not be moved to {there} while running: {why:#}. It is running here again, after {:.1} s away.", away_ms as f64 / 1000.0));
                    Err(not_now(format!("{name} could not be moved to {there}: {why:#}. It is running on this node again, after {:.1} s away", away_ms as f64 / 1000.0)))
                }
                Err(e) => {
                    note(Level::Error, Some((&id, &name)), format!("Could not be moved to {there} while running ({why:#}), and could not be started here again ({e:#}). It is suspended on this node."));
                    Err(why.context(format!("and {name} could not be started here again ({e:#}); it is suspended on this node, and starting it goes on from where it was")))
                }
            }
        }
    }
}

enum Handed {
    /// The other node runs it.
    Confirmed,
    /// The record gives it to the other node, which did not answer.
    Unconfirmed,
}

/// The part of `carry` with the machine stopped. An error means the
/// machine is still this node's by the record, suspended, with its saved
/// copy here.
async fn carry_stopped(cluster: &Cluster, http: &reqwest::Client, at: &str, key: &str, id: &str, target: u64, state: &VmState) -> Result<Handed> {
    let secret = crate::cluster::secret();
    let discard = || async {
        let _ = http.post(format!("{at}/cluster/vms/{id}/discard")).header(SECRET_HEADER, &secret).timeout(Duration::from_secs(5)).send().await;
    };

    if let Err(e) = send_saved(http, at, id).await {
        discard().await;
        return Err(e);
    }

    // The change itself: one conditional write, on the record as it is now.
    let given = async {
        let current = cluster.get(key).await.context("the machine left the record meanwhile")?;
        let old = parse(current.clone()).context("the record of the machine cannot be read")?;
        let mut new = old.clone();
        new.owner = target;
        new.desired = Desired::Running;
        new.storage = state.storage.clone();
        new.definition = Some(definition_of(state));
        let reply = cluster.write(Command::Swap { key: key.to_string(), expect: Some(current), value: Some(serde_json::to_value(&new)?) }).await?;
        if !reply.applied {
            bail!("the record of the machine changed meanwhile");
        }
        Ok((old, new))
    };
    let (old, new) = match given.await {
        Ok(pair) => pair,
        Err(e) => {
            discard().await;
            return Err(e);
        }
    };

    // The other node goes on from what it was sent. Asked more than once:
    // an answer lost on the way must not leave the machine waiting there.
    let mut refused = None;
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let answer = http.post(format!("{at}/cluster/vms/{id}/resume")).header(SECRET_HEADER, &secret).timeout(Duration::from_secs(120)).send().await;
        match answer {
            Ok(answer) if answer.status().is_success() => return Ok(Handed::Confirmed),
            Ok(answer) => {
                let status = answer.status();
                let said: Value = answer.json().await.unwrap_or_default();
                refused = Some(format!("{} ({status})", said["error"].as_str().unwrap_or("it did not say why")));
                break;
            }
            Err(_) => {}
        }
    }
    let Some(refused) = refused else { return Ok(Handed::Unconfirmed) };

    // It said no, and kept nothing: the machine comes back to this node.
    let mut back = old;
    back.desired = Desired::Stopped;
    let reply = cluster
        .write(Command::Swap { key: key.to_string(), expect: Some(serde_json::to_value(&new)?), value: Some(serde_json::to_value(&back)?) })
        .await?;
    if !reply.applied {
        return Ok(Handed::Unconfirmed);
    }
    bail!("the other node could not go on from where the machine was: {refused}")
}


/// A machine the record gives to this node and this node does not have:
/// write down what it needs to run it, from the record alone. That is a
/// machine that was moved here, and later one whose node was lost.
pub async fn arrive(cluster: &Cluster, record: &VmRecord) -> Result<bool> {
    if record.owner != cluster.id() || VmState::load(&record.id).is_ok() {
        return Ok(false);
    }
    let Some(definition) = record.definition.clone() else { return Ok(false) };
    let mut state: VmState = serde_json::from_value(definition).context("the record's description cannot be read")?;
    let Some(disk) = state.disk_path.clone().filter(|d| crate::shared::holds(d)) else {
        bail!("its disk is not on a store of the cluster");
    };
    for store in crate::stores::used_by_state(&state).into_iter().chain(crate::lvm::stores_of_state(&state)) {
        crate::stores::ready(cluster, &store).await.context("this node cannot use a store the machine keeps a disk on")?;
    }
    crate::replicated::mine(cluster, &state).await?;
    // The image may still be held by the node that died; asking the store
    // about it can wait until the store gives that node up. Not on the
    // threads that serve requests.
    let there = {
        let (disk, state) = (disk.clone(), state.clone());
        // One that is a logical volume is not active here yet, and has no
        // device: LVM is asked whether the store has it.
        tokio::task::spawn_blocking(move || crate::lvm::boot_exists(&state).or_else(|| crate::replicated::boot_of(&state).map(|_| true)).unwrap_or_else(|| std::path::Path::new(&disk).is_file())).await.unwrap_or(false)
    };
    if !there {
        bail!("its disk {disk} is not there");
    }
    // Whatever a machine of this name once left suspended on this node is
    // from another time: going on from it over today's disk would wreck it.
    for stale in [crate::vm::runner::saved_path(&record.id), format!("{}.resuming", crate::vm::runner::saved_path(&record.id))] {
        let _ = std::fs::remove_file(stale);
    }
    state.node_name = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    state.uplink = crate::vm::runner::detect_uplink();
    state.ip = record.ip.clone();
    state.save()?;
    info!("cluster: {} ({}) is now this node's", record.id, record.name);
    Ok(true)
}

/// `arrive` for one machine, asked by the member it came from.
pub async fn arrive_now(id: &str) -> Result<bool> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(false) };
    match record(&cluster, id).await {
        Some(r) => arrive(&cluster, &r).await,
        None => Ok(false),
    }
}

// ---- the list every node gives ---------------------------------------------------

pub(crate) fn host_of(addr: &str) -> String {
    let rest = addr.split_once("://").map(|(_, r)| r).unwrap_or(addr);
    rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest).to_string()
}

/// What is shown for a machine whose owner could not say how it is doing.
fn placeholder(record: &VmRecord, status: &str, power: &str, node: &str) -> Value {
    json!({
        "id": record.id, "uuid": record.uuid, "name": record.name,
        "status": status, "powerState": power,
        "cpus": record.cpus, "memMib": record.mem_mib, "diskSizeGib": record.disk_gib,
        "ip": record.ip, "mac": record.mac, "nodeName": node,
        "firmware": record.firmware, "diskBus": record.disk_bus, "netModel": record.net_model,
        "nestedVirt": record.nested_virt, "display": record.definition.as_ref().and_then(|d| d["display"].as_bool()).unwrap_or(false), "clock": record.definition.as_ref().and_then(|d| d["clock"].as_str()).unwrap_or("utc"), "createdAt": record.created_at, "storage": record.storage,
        "cpuUsagePct": 0.0, "memUsedMib": 0, "netRxMbps": 0.0, "netTxMbps": 0.0, "uptimeSecs": 0,
    })
}

/// Put the record and the owners' answers together. `local` is what this
/// node runs; `remote` has, for each other member that was asked, its
/// machines, or None if it did not answer.
pub fn merge(
    records: &[VmRecord],
    me: u64,
    addrs: &HashMap<u64, String>,
    local: Vec<Value>,
    remote: &HashMap<u64, Option<Vec<Value>>>,
) -> Vec<Value> {
    let id_of = |vm: &Value| vm["id"].as_str().unwrap_or("").to_string();
    let find = |vms: &[Value], id: &str| vms.iter().find(|vm| vm["id"] == json!(id)).cloned();
    let mut out = Vec::new();
    for record in records {
        let node = addrs.get(&record.owner).map(|a| host_of(a)).unwrap_or_else(|| format!("member {}", record.owner));
        let mut vm = if record.owner == me {
            find(&local, &record.id).unwrap_or_else(|| placeholder(record, "ERROR", "Missing", &node))
        } else {
            match remote.get(&record.owner) {
                Some(Some(vms)) => find(vms, &record.id).unwrap_or_else(|| placeholder(record, "ERROR", "Missing", &node)),
                // The owner is silent: it may be down with the machine, or
                // cut off with the machine still running. Nobody here knows.
                _ => placeholder(record, "UNKNOWN", "Unknown", &node),
            }
        };
        if let Some(fields) = vm.as_object_mut() {
            // The address is the record's to give.
            if record.ip.is_some() {
                fields.insert("ip".into(), json!(record.ip));
            }
            fields.insert("ownerId".into(), json!(record.owner.to_string()));
            fields.insert("ownerAddr".into(), json!(addrs.get(&record.owner)));
            fields.insert("desired".into(), json!(record.desired));
            if let Some(group) = &record.apart {
                fields.insert("apart".into(), json!(group));
            }
            fields.insert("groups".into(), json!(record.groups));
            // Whose it is, is the record's to say.
            fields.insert("tenant".into(), json!(record.tenant));
            if let Some(nodes) = &record.only_on {
                fields.insert("onlyOn".into(), json!(nodes.iter().map(|id| id.to_string()).collect::<Vec<_>>()));
            }
            fields.insert("registered".into(), json!(true));
            fields.insert("takenFrom".into(), json!(record.taken_from.map(|id| id.to_string())));
            // Taken from a lost node and not up yet: its new owner may not
            // even have set it up, because the store answers about the image
            // only once it has given the lost node up. That is a machine
            // being brought back, not one that is missing or switched off.
            if record.taken_from.is_some() && fields.get("status") != Some(&json!("ACTIVE")) && fields.get("status") != Some(&json!("UNKNOWN")) {
                fields.insert("status".into(), json!("RECOVERING"));
                fields.insert("powerState".into(), json!("Recovering"));
            }
        }
        out.push(vm);
    }
    // Machines of this node that the record does not have yet.
    let known: BTreeSet<&str> = records.iter().map(|r| r.id.as_str()).collect();
    for mut vm in local {
        if known.contains(id_of(&vm).as_str()) {
            continue;
        }
        if let Some(fields) = vm.as_object_mut() {
            fields.insert("ownerId".into(), json!(me.to_string()));
            fields.insert("registered".into(), json!(false));
            // What it was made for, until the record says whose it is.
            fields.entry("tenant").or_insert(Value::Null);
        }
        out.push(vm);
    }
    out
}

fn local_vms() -> Vec<Value> {
    VmState::list_all().into_iter().filter_map(|vm| serde_json::to_value(vm).ok()).collect()
}

/// Every machine of the cluster, whichever node is asked. None if this node
/// is in no cluster.
pub async fn list() -> Option<Vec<Value>> {
    let cluster = crate::cluster::current().await?;
    let records = records(&cluster).await;
    let me = cluster.id();
    let addrs: HashMap<u64, String> = cluster.status().members.into_iter().map(|m| (m.id, m.addr)).collect();
    let owners: BTreeSet<u64> = records.iter().map(|r| r.owner).filter(|o| *o != me).collect();
    let secret = crate::cluster::secret();
    let http = cluster.http();
    let asked = owners.into_iter().map(|owner| {
        let (http, secret, addr) = (http.clone(), secret.clone(), addrs.get(&owner).map(|a| cluster.reach(a)));
        async move {
            let Some(addr) = addr else { return (owner, None) };
            let answer = http
                .get(format!("{addr}/cluster/vms"))
                .header(SECRET_HEADER, &secret)
                .timeout(Duration::from_secs(2))
                .send()
                .await;
            let vms = match answer {
                Ok(r) if r.status().is_success() => r.json::<Vec<Value>>().await.ok(),
                _ => None,
            };
            (owner, vms)
        }
    });
    let remote: HashMap<u64, Option<Vec<Value>>> = futures::future::join_all(asked).await.into_iter().collect();
    let mut vms = merge(&records, me, &addrs, local_vms(), &remote);
    // Which store each one is on, by the name people gave it: "shared" in
    // `storage` only says that it is on one of the cluster's.
    let mut names: HashMap<String, String> = crate::stores::entered(&cluster).await.into_iter().map(|s| (s.id, s.name)).collect();
    names.extend(crate::replicated::stores(&cluster).await.into_iter().map(|s| (s.id, s.name)));
    for vm in &mut vms {
        let Some(store) = records.iter().find(|r| vm["id"] == json!(r.id)).and_then(|r| stores_of(r).into_iter().next()) else { continue };
        vm["storeName"] = json!(names.get(&store).unwrap_or(&store));
        vm["store"] = json!(store);
    }
    Some(vms)
}

/// This node's own machines, for the other members.
pub async fn vms_for_peers(headers: HeaderMap) -> Response {
    let given = headers.get(SECRET_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    match crate::cluster::current().await {
        Some(cluster) if cluster.knows(given) => Json(local_vms()).into_response(),
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

// ---- keeping this node and the record in step ------------------------------------

/// Wait until this node has applied everything the cluster had decided up
/// to now. It writes a mark and waits to see it in its own copy: whatever
/// was decided before the mark is then in the copy too. Without this a node
/// just back from a crash could act on a record it has not caught up with.
async fn caught_up(cluster: &Cluster) -> bool {
    let key = format!("node/{}/boot", cluster.id());
    let mark = json!(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true));
    if cluster.write(Command::Put { key: key.clone(), value: mark.clone() }).await.is_err() {
        return false;
    }
    for _ in 0..100 {
        if cluster.get(&key).await.as_ref() == Some(&mark) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// Machines of this node the record does not have: enter them. This is how
/// the machines a node already had come into a cluster it founds or joins.
async fn adopt(cluster: &Cluster) {
    for state in VmState::list_all() {
        // A record from before records held the whole description: add it.
        let key = format!("{VM}{}", state.id);
        if let Some(was) = cluster.get(&key).await {
            if let Some(old) = parse(was.clone()).filter(|r| r.owner == cluster.id() && r.definition.is_none()) {
                let mut new = old.clone();
                new.definition = Some(definition_of(&state));
                new.storage = state.storage.clone();
                match replace(cluster, was, &new).await {
                    Ok(true) => info!("cluster: the record of {} now holds its whole description", state.id),
                    Ok(false) => {}
                    Err(e) => warn!("cluster: the record of {} could not be completed: {e:#}", state.id),
                }
                continue;
            }
        }
        // One being created right now is entered by whoever is creating it.
        if Utc::now().signed_duration_since(state.created_at).num_seconds() < 30 {
            continue;
        }
        if let Some(entered) = record(cluster, &state.id).await {
            // Whose the machine is, is the record's to say: what this
            // node holds of it follows.
            if entered.owner == cluster.id() && entered.tenant != state.tenant {
                let mut state = state.clone();
                state.tenant = entered.tenant;
                let _ = state.update();
            }
            continue;
        }
        let ip = match state.ip.as_deref() {
            Some(ip) => match claim_ip(cluster, &state.id, Some(ip)).await {
                Ok(ip) => Some(ip),
                Err(e) => {
                    warn!("cluster: {} keeps {ip} on this node only: {e:#}", state.id);
                    None
                }
            },
            None => None,
        };
        let desired = if state.status == VmStatus::Active { Desired::Running } else { Desired::Stopped };
        match enter(cluster, &VmRecord::of(&state, cluster.id(), desired, ip)).await {
            Ok(()) => info!("cluster: {} ({}) entered in the record", state.id, state.name),
            Err(e) => warn!("cluster: {} could not be entered in the record: {e:#}", state.id),
        }
    }
}

// ---- taking over the machines of a lost node ------------------------------------------

/// A member as a person would name it.
pub(crate) async fn node_name(cluster: &Cluster, id: u64) -> String {
    crate::timing::name_of(cluster, id).await
}

use crate::events::{note, Level};

use crate::placement::{Capacity, Chosen, Limits, Load, Unfit, Wanted};

/// What every node has, as each said, and what it holds by the record:
/// the machines that are meant to be running, with what they were given.
async fn picture(cluster: &Cluster, all: &[(Value, VmRecord)]) -> (BTreeMap<u64, Capacity>, BTreeMap<u64, Load>) {
    let mut capacity = BTreeMap::new();
    for member in cluster.status().members {
        if let Some(has) = cluster.get(&crate::placement::capacity_key(member.id)).await.and_then(|v| serde_json::from_value(v).ok()) {
            capacity.insert(member.id, has);
        }
    }
    (capacity, held(all.iter().map(|(_, r)| r)))
}

/// The same, for a person to read: node by node.
pub async fn placement() -> Option<Value> {
    let cluster = crate::cluster::current().await?;
    let all = stored(&cluster).await;
    let (capacity, load) = picture(&cluster, &all).await;
    let limits = crate::drs::limits(&cluster).await;
    let mut nodes = Vec::new();
    for member in cluster.status().members {
        let holds = load.get(&member.id).cloned().unwrap_or_default();
        let mut node = json!({
            "id": member.id.to_string(), "name": node_name(&cluster, member.id).await,
            "machines": holds.machines, "vcpusGiven": holds.vcpus, "memGivenMib": holds.mem_mib,
        });
        if let Some(has) = capacity.get(&member.id) {
            let for_machines = has.mem_mib.saturating_sub(crate::placement::kept_by_the_node(has.mem_mib)) * limits.memory_pct as u64 / 100;
            node["cores"] = json!(has.cores);
            node["memMib"] = json!(has.mem_mib);
            node["memForMachinesMib"] = json!(for_machines);
            node["memLeftMib"] = json!(for_machines.saturating_sub(holds.mem_mib));
            node["vcpusMost"] = json!(has.cores * limits.vcpus_per_core);
            // Given more than it may: machines made there by name before
            // the limit was looked at, by force, or a limit lowered since.
            if let Some(over) = crate::placement::over(Some(has), &holds, &limits) {
                node["memOverMib"] = json!(over);
            }
        }
        nodes.push(node);
    }
    Some(json!({ "limits": limits, "nodes": nodes }))
}

/// Why a machine of `vcpus` and `mem_mib` would leave `node` past the
/// cluster's limits, if it would: the count that chooses a node, made for
/// a node somebody named. `but` is the machine itself, where the record
/// counts it already. Says which other node has room, when one has.
pub async fn no_room_on(cluster: &Cluster, node: u64, vcpus: u32, mem_mib: u64, but: Option<&str>) -> Option<String> {
    let all = stored(cluster).await;
    let (capacity, _) = picture(cluster, &all).await;
    let load = held(all.iter().map(|(_, r)| r).filter(|r| Some(r.id.as_str()) != but));
    let limits = crate::drs::limits(cluster).await;
    let unfit = crate::placement::has_room(capacity.get(&node), load.get(&node).unwrap_or(&Load::default()), &limits, vcpus, mem_mib).err()?;
    let others: Vec<u64> = cluster.status().members.iter().map(|m| m.id).filter(|id| *id != node && capacity.contains_key(id)).collect();
    let wanted = Wanted { vcpus, mem_mib, ..Default::default() };
    let elsewhere = match crate::placement::place(&wanted, &others, &capacity, &load, &limits, false) {
        Ok(chosen) => format!("{} has room for it", node_name(cluster, chosen.node).await),
        Err(_) => "no other node has room for it either".to_string(),
    };
    Some(format!("{} has no room for {mem_mib} MiB and {vcpus} processors under the cluster's limits ({unfit}); {elsewhere}", node_name(cluster, node).await))
}

/// Before a machine of `vcpus` and `mem_mib` is made or started on this
/// node: refused if it would leave the node past the cluster's limits.
/// With `force` it goes on, and that it did is noted with who asked.
/// `what` says what is being done, as "web-2 was started".
pub async fn room_here(vcpus: u32, mem_mib: u64, but: Option<&str>, force: bool, what: &str) -> Result<()> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(()) };
    let Some(why) = no_room_on(&cluster, cluster.id(), vcpus, mem_mib, but).await else { return Ok(()) };
    if force {
        let about = but.and_then(|id| VmState::load(id).ok()).map(|s| (s.id, s.name));
        note(Level::Warn, about.as_ref().map(|(id, name)| (id.as_str(), name.as_str())), format!("{what} by force, past the cluster's limits: {why}."));
        return Ok(());
    }
    Err(Refusal::NotNow(format!("{why}. The cluster's administrator can do it all the same with --force")).into())
}

/// For every member that said what it has, by the name the alerts call
/// it: the memory its machines were given, in hundredths of what the
/// cluster's limit lets it give them.
pub async fn given_pct(cluster: &Cluster) -> HashMap<String, f64> {
    let all = stored(cluster).await;
    let (capacity, load) = picture(cluster, &all).await;
    let limits = crate::drs::limits(cluster).await;
    let mut given = HashMap::new();
    for (id, has) in &capacity {
        let most = crate::placement::for_machines(has, &limits).max(1);
        let holds = load.get(id).map_or(0, |l| l.mem_mib);
        given.insert(crate::timing::name_of(cluster, *id).await, holds as f64 * 100.0 / most as f64);
    }
    given
}

fn held<'a>(records: impl Iterator<Item = &'a VmRecord>) -> BTreeMap<u64, Load> {
    let mut load = BTreeMap::new();
    for r in records.filter(|r| r.desired == Desired::Running) {
        crate::placement::put(&mut load, r.owner, r.cpus as u32, r.mem_mib, r.apart.as_deref());
    }
    load
}

/// The record of a machine taken from its lost owner and given to `target`.
fn given(old: &VmRecord, target: u64) -> VmRecord {
    let mut new = old.clone();
    new.taken_from = Some(old.owner);
    new.owner = target;
    new.moving_to = None;
    new
}

/// Where a machine of a lost node goes. One that was being moved goes to
/// the member it was being moved to, if that one can take it: it may be
/// running there already.
///
/// Any other goes to the node that is left with most room once it has
/// it, and to none if it fits on none: a machine put where there is no
/// memory for it takes down the ones that were there.
///
/// Its rules go with it: tied to some nodes, it goes to none of the
/// others; kept apart from a group, it is, unless that leaves it
/// nowhere to run.
fn taker(old: &VmRecord, able: &[u64], capacity: &BTreeMap<u64, Capacity>, load: &BTreeMap<u64, Load>, limits: &Limits) -> Result<Chosen, Vec<(u64, Unfit)>> {
    match old.moving_to {
        Some(there) if able.contains(&there) => Ok(Chosen { node: there, not_apart: false }),
        _ => crate::placement::place(&to_place(old), able, capacity, load, limits, false),
    }
}

/// Machines for which "nobody can take it" was already said.
fn no_taker() -> &'static std::sync::Mutex<BTreeSet<String>> {
    static SAID: std::sync::OnceLock<std::sync::Mutex<BTreeSet<String>>> = std::sync::OnceLock::new();
    SAID.get_or_init(Default::default)
}

/// The leader's part. A member that this node has seen write nothing to
/// the shared store for long enough, and that did not say it was being
/// stopped on purpose, is not running its machines from the store any
/// more: it killed them itself, or it is dead. Those that should be
/// running are given to members that are there.
///
/// A node that only stopped answering is not touched. If it still writes
/// to the store it is alive and its machines are running; the cluster's
/// network is what broke.
async fn take_over(cluster: &Cluster) {
    let status = cluster.status();
    // Stores with files are judged by the beats written to them, which
    // this node must be reading. Stores on a LUN have no beats: there the
    // leader goes by who responds and who says it can use the store, and
    // the node a machine is taken from is put out of the LUN before the
    // machine is started (`crate::pr`).
    let file_ok = crate::guard::i_reach_the_store();
    let on_luns: Vec<String> = crate::stores::entered(cluster).await.into_iter().filter(|s| s.is_lun()).map(|s| s.id).collect();
    crate::pr::watch(cluster, &on_luns);
    // A replicated store has neither beats nor keys: there the leader
    // goes by who responds, and gives a machine only to a node that keeps
    // a copy and says itself that it can write to it and no longer sees
    // the node that had it (`crate::replicated`).
    let replicated = crate::replicated::any();
    if !file_ok && on_luns.is_empty() && !replicated {
        return;
    }
    // The leader shares the machines out. If the leader is itself the node
    // that is gone from the store, it cannot: any member that sees that
    // takes the machines for itself. Two that do it at once are no harm,
    // each machine goes to whoever writes first.
    let me = cluster.id();
    let leading = status.leader == Some(me);
    let leader_gone = file_ok && status.leader.is_some_and(|l| l != me && crate::guard::gone_from_the_store(l));
    if !leading && !leader_gone {
        return;
    }
    let all = stored(cluster).await;
    let (capacity, mut load) = picture(cluster, &all).await;
    let limits = crate::drs::limits(cluster).await;
    let mut able: Vec<u64> = Vec::new();
    // Those that are there, whether or not they write to a store of files.
    let mut there: Vec<u64> = Vec::new();
    for m in &status.members {
        // Who is responding is the leader's to know; another member can
        // only vouch for itself.
        let here = m.id == me || (leading && m.responding == Some(true));
        // Nor is anything put on a node that is being emptied.
        if here && !crate::guard::in_maintenance(cluster, m.id).await && !crate::drain::is_out(cluster, m.id).await {
            there.push(m.id);
            if file_ok && crate::guard::writing_to_the_store(m.id) {
                able.push(m.id);
            }
        }
    }
    for (was, old) in all {
        if old.storage.as_deref() != Some("shared") || old.desired != Desired::Running || old.definition.is_none() {
            continue;
        }
        let lost = old.owner;
        // Gone from the store the machine starts from, which is the one
        // its node would have to reach to go on running it. Its volumes on
        // other stores are asked about before it is started.
        let needs = stores_of(&old);
        let Some(first) = needs.first() else { continue };
        // A node that is still there and has lost only this store has
        // killed what it ran from it, and starts it again itself when it
        // has the store back (`start_killed`). Its machine is not taken:
        // on NFS the server goes on holding the lock on the image for a
        // node it still hears from, and whoever took the machine could
        // not start it.
        //
        // One that starts from a LUN is taken, by the leader alone, from
        // a node that has not responded or has not had the LUN for long
        // enough. Whoever takes it puts that node out of the LUN first, so
        // it does not matter what the node believes.
        let on_lun = on_luns.contains(first);
        let why_lun = match on_lun {
            true if leading && !crate::guard::in_maintenance(cluster, lost).await => crate::pr::lost_to(first, lost),
            _ => None,
        };
        if on_lun && why_lun.is_none() {
            continue;
        }
        // One that starts from a replicated store is taken, by the leader
        // alone, from a node that has not responded for long enough, and
        // only if a node that keeps a copy can write to it and is itself
        // cut from that node. A node that only stopped answering the
        // leader, and still has its copies joined, keeps its machine.
        let on_repl = first.starts_with("rs-");
        let why_repl = match on_repl {
            true if leading && !crate::guard::in_maintenance(cluster, lost).await => crate::pr::silent_for(lost),
            _ => None,
        };
        if on_repl && why_repl.is_none() {
            continue;
        }
        let (on_lun, why_lun) = (on_lun || on_repl, why_lun.or(why_repl));
        if !on_lun && (!file_ok || able.contains(&lost) || !crate::guard::gone_from(first, lost) || crate::guard::in_maintenance(cluster, lost).await) {
            continue;
        }
        // Only a node that has every store the machine keeps a disk on.
        let needs = needs_of(&old);
        let able: Vec<u64> = if on_lun { &there } else { &able }.iter().copied().filter(|id| *id != lost && crate::guard::has_all(&needs, *id, me) && crate::replicated::may_run(old.definition.as_ref(), *id)).collect();
        let able = match on_repl {
            true => {
                let mut sure = Vec::new();
                for id in able {
                    if crate::replicated::can_take(cluster, old.definition.as_ref(), id, lost).await {
                        sure.push(id);
                    }
                }
                sure
            }
            false => able,
        };
        // A machine of an external network goes only where that network is.
        let able = match &old.network {
            None => able.clone(),
            Some(name) => match crate::networks::find(name).await {
                Some(network) => {
                    let carry = crate::networks::carriers(cluster, &network).await;
                    able.iter().copied().filter(|id| carry.contains(id)).collect()
                }
                None => able.clone(),
            },
        };
        // And only where the network of each of its other cards is.
        let mut able = able;
        for carry in carriers_of_cards(cluster, &old).await {
            able.retain(|id| carry.contains(id));
        }
        // One that is in a group goes only where its rules can be loaded.
        let able = if old.groups.is_empty() {
            able
        } else {
            let filter = crate::firewall::able(cluster).await;
            able.into_iter().filter(|id| filter.contains(id)).collect()
        };
        let target = match taker(&old, &able, &capacity, &load, &limits) {
            Ok(chosen) => chosen.node,
            Err(why_not) => {
                warn!("cluster: {} ({}) was on a node that is gone, and no other node can take it", old.id, old.name);
                if no_taker().lock().unwrap().insert(old.id.clone()) {
                    let why = if why_not.is_empty() && on_repl {
                        "none of the nodes that keep a copy of its disk is responding, sees most of the disk's nodes, has its copy up to date and is cut from the lost node".to_string()
                    } else if why_not.is_empty() && on_lun {
                        "none is both responding and able to use its store".to_string()
                    } else if why_not.is_empty() {
                        "none is both responding and writing to the shared store".to_string()
                    } else {
                        let mut names = BTreeMap::new();
                        for (node, _) in &why_not {
                            names.insert(*node, node_name(cluster, *node).await);
                        }
                        format!("it needs {} MiB and {} processors, and none has room ({})", old.mem_mib, old.cpus, crate::placement::said(&why_not, |id| names.get(&id).cloned().unwrap_or_else(|| id.to_string())))
                    };
                    note(Level::Error, Some((&old.id, &old.name)), format!("{} is lost and no other node can take this machine: {why}.", node_name(cluster, lost).await));
                }
                continue;
            }
        };
        match replace(cluster, was, &given(&old, target)).await {
            Ok(true) => {
                crate::placement::put(&mut load, target, old.cpus as u32, old.mem_mib, old.apart.as_deref());
                no_taker().lock().unwrap().remove(&old.id);
                warn!("cluster: node {lost} is gone from the shared store; {} ({}) goes to node {target}", old.id, old.name);
                if let (true, Some(why)) = (on_repl, &why_lun) {
                    note(
                        Level::Warn,
                        Some((&old.id, &old.name)),
                        format!(
                            "{} {why}, and {} keeps a copy of this machine's disk, up to date, sees most of the disk's nodes and is no longer joined to that node. The machine is given to it.",
                            node_name(cluster, lost).await,
                            node_name(cluster, target).await
                        ),
                    );
                    continue;
                }
                if let Some(why) = &why_lun {
                    note(
                        Level::Warn,
                        Some((&old.id, &old.name)),
                        format!(
                            "{} {why}. This machine, which starts from the store {}, is given to {}, which puts that node out of the store before it starts it.",
                            node_name(cluster, lost).await,
                            crate::stores::name_of(cluster, first).await,
                            node_name(cluster, target).await
                        ),
                    );
                    continue;
                }
                note(
                    Level::Warn,
                    Some((&old.id, &old.name)),
                    format!(
                        "{} wrote nothing to {} for {} s and is taken for lost. This machine is given to {}.",
                        node_name(cluster, lost).await,
                        if first == crate::stores::DEFAULT { "the shared store".to_string() } else { format!("the store {}", crate::stores::name_of(cluster, first).await) },
                        crate::guard::silent_on(first, lost).map(|d| d.as_secs()).unwrap_or(0),
                        node_name(cluster, target).await
                    ),
                );
            }
            // Someone else changed it first; the next round sees what it is now.
            Ok(false) => info!("cluster: the record of {} changed while it was being given away", old.id),
            Err(e) => warn!("cluster: {} could not be given to another node: {e:#}", old.id),
        }
    }
}

/// Whether the node a machine was taken from is known, by this node, not
/// to be running it: this node has itself seen it gone from the store, or
/// it answers and says so.
async fn given_up_by(cluster: &Cluster, lost: u64, record: &VmRecord) -> bool {
    let id = record.id.as_str();
    // Gone from the store, it no longer writes to the disk the machine
    // starts from; each of its volumes is asked of its own backend.
    // One whose key this node took off the LUN writes nothing there either.
    // Of one on a replicated store, DRBD says it: this node is the side
    // that may write, and the lost node is not joined to it.
    if stores_of(record).first().is_some_and(|first| crate::guard::gone_from(first, lost) || crate::pr::put_out_by_me(first, lost) || crate::replicated::boot_let_go(record.definition.as_ref(), lost))
        && crate::volumes::http::let_go_by(cluster, record, lost).await
    {
        return true;
    }
    let Some(addr) = cluster.status().members.into_iter().find(|m| m.id == lost).map(|m| m.addr) else {
        // No longer a member, and its beat is not known to be still: wait.
        return false;
    };
    let (http, addr) = crate::cluster::to(&addr).await;
    let answer = http
        .get(format!("{addr}/cluster/vms"))
        .header(SECRET_HEADER, crate::cluster::secret())
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    match answer {
        Ok(r) if r.status().is_success() => match r.json::<Vec<Value>>().await {
            Ok(vms) => !vms.iter().any(|vm| vm["id"] == json!(id) && vm["status"] != json!("SHUT_OFF")),
            Err(_) => false,
        },
        _ => false,
    }
}

/// For how long a taken machine has to stay up before its start counts.
/// A monitor that cannot take the lock on its image ends at once.
const STAYS_UP: Duration = Duration::from_secs(15);


/// The new owner's part: start the machines that were given to this node
/// from a lost one, once it is sure that node is not running them, and
/// keep at it until one stays up.
///
/// Starting a monitor and the machine running are two things. The lock on
/// the image is still there underneath: until the store has let go of the
/// lost node's lock, the monitor starts, is refused its disk and ends. So a
/// start counts only when the machine is still up a while later; until then
/// it is tried again every round.
async fn start_taken(cluster: &Cluster) {
    static UP_SINCE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::time::Instant>>> = std::sync::OnceLock::new();
    let up_since = UP_SINCE.get_or_init(Default::default);
    static TRIES: std::sync::OnceLock<std::sync::Mutex<HashMap<String, u32>>> = std::sync::OnceLock::new();
    let tries = TRIES.get_or_init(Default::default);
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    for (was, old) in stored(cluster).await {
        let Some(lost) = old.taken_from else { continue };
        if old.owner != cluster.id() {
            continue;
        }
        let done = match VmState::load(&old.id) {
            Ok(state) if state.is_alive() => {
                let since = *up_since.lock().unwrap().entry(old.id.clone()).or_insert_with(std::time::Instant::now);
                let stayed = since.elapsed() >= STAYS_UP;
                if stayed {
                    warn!("cluster: {} ({}) is running again, on this node, after node {lost} was lost", old.id, old.name);
                    note(
                        Level::Info,
                        Some((&old.id, &old.name)),
                        format!("Running again on this node, after {} was lost.", node_name(cluster, lost).await),
                    );
                }
                stayed
            }
            Ok(_) if old.desired != Desired::Running => true,
            Ok(_) => {
                if up_since.lock().unwrap().remove(&old.id).is_some() {
                    info!(
                        "cluster: {} ({}) did not stay up, most likely the store still holds the lost node's lock; trying again. Its monitor said: {}",
                        old.id, old.name, crate::monitor::last_words(&old.id)
                    );
                }
                // What it has on a LUN: the node it was taken from is put
                // out of that LUN, and seen out, before anything else.
                let mut out = true;
                for store in needs_of(&old) {
                    let Some(entry) = crate::stores::find(cluster, &store).await.filter(|s| s.is_lun()) else { continue };
                    match crate::pr::expel(cluster, &entry, lost).await {
                        Ok(()) => crate::lvm::forget_claims_of(cluster, &store, lost).await,
                        Err(why) => {
                            out = false;
                            warn!("cluster: {} ({}) waits: node {lost} could not be put out of the store {}: {why}", old.id, old.name, entry.name);
                            static SAID: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
                            if SAID.lock().unwrap().insert(format!("{}{why}", old.id)) {
                                note(
                                    Level::Error,
                                    Some((&old.id, &old.name)),
                                    format!("Given to this node, and not started: {} could not be put out of the store {} ({why}). It is tried again every few seconds.", node_name(cluster, lost).await, entry.name),
                                );
                            }
                        }
                    }
                }
                if !out || !given_up_by(cluster, lost, &old).await {
                    continue;
                }
                // A monitor that ends at once is never seen up, and says
                // why in its last words: after half a minute of that, they
                // are told, once, or nobody learns what holds the machine.
                let tries = {
                    let mut tries = tries.lock().unwrap();
                    let n = tries.entry(old.id.clone()).or_insert(0u32);
                    *n += 1;
                    *n
                };
                if tries == 7 {
                    let said = crate::monitor::last_words(&old.id);
                    warn!("cluster: {} ({}) was given to this node and does not start. Its monitor said: {said}", old.id, old.name);
                    note(
                        Level::Error,
                        Some((&old.id, &old.name)),
                        format!("Given to this node and it does not start; it is tried again every few seconds. Its monitor said: {said}"),
                    );
                }
                if let Err(e) = crate::vm::runner::restart_vm(&old.id, &hostname).await {
                    info!("cluster: {} ({}) cannot be started yet: {e:#}", old.id, old.name);
                }
                false
            }
            Err(_) => false, // not set up here yet
        };
        if done {
            up_since.lock().unwrap().remove(&old.id);
            tries.lock().unwrap().remove(&old.id);
        }
        if done {
            let mut new = old.clone();
            new.taken_from = None;
            let _ = replace(cluster, was, &new).await;
        }
    }
}

/// Machines this node killed because it lost their store, that nobody
/// took, now that it has the store back. A node that is still in the
/// cluster keeps its machines when it loses a store, so nobody else will
/// start them: they are still wanted running, and this is where they are.
///
/// Not at once: another node may be taking one at this very moment, on
/// what it saw before this node's beat moved again. So the store has to
/// have been reached without a break for a while, and the record is
/// written to first: if anyone took the machine, that write fails.
async fn start_killed(cluster: &Cluster) {
    // (see also `being_taken_from`, which a node put out of a LUN asks)
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    for id in crate::guard::killed_and_down() {
        let Ok(state) = VmState::load(&id) else {
            // Let go of: another node has it.
            crate::guard::starting(&id);
            continue;
        };
        if state.is_alive() {
            continue;
        }
        let Some((was, record)) = stored(cluster).await.into_iter().find(|(_, r)| r.id == id) else { continue };
        if record.owner != cluster.id() {
            continue; // `let_go` has it next
        }
        if record.desired != Desired::Running {
            crate::guard::starting(&id);
            continue;
        }
        if record.taken_from.is_some() || record.moving_to.is_some() {
            continue;
        }
        // Every store it has a disk on must have been back for a while:
        // one with files by this node's beats there, one on a LUN by its
        // key being on the LUN.
        let needs = needs_of(&record);
        let back = |store: &String| match (crate::replicated::usable_on(store, cluster.id()), crate::lvm::usable_on(store, cluster.id())) {
            // On a replicated store: this node has seen most of the nodes
            // of its volumes again, without a break.
            (Some(_), _) => crate::replicated::with_majority(record.definition.as_ref()),
            (None, None) => crate::guard::reaching_for(store),
            (None, Some(_)) => crate::pr::settled_for(store),
        };
        if needs.is_empty() || !needs.iter().all(|store| back(store).is_some_and(|d| d >= crate::guard::settled_after())) {
            continue;
        }
        match replace(cluster, was, &record).await {
            Ok(true) => {}
            _ => continue,
        }
        match crate::vm::runner::restart_vm(&id, &hostname).await {
            Ok(_) => {
                info!("cluster: {} ({}) started again here: this node has its store back and nobody took it", record.id, record.name);
                note(Level::Info, Some((&record.id, &record.name)), "Started again by its node, which has the store back. No other node had taken it.");
            }
            Err(e) => warn!("cluster: {} should be running, its store is back and it could not be started: {e:#}", record.id),
        }
    }
}

/// The leader notes when a member stops responding and when it responds
/// again. Only the leader knows, and only changes are worth a line.
async fn who_is_there(cluster: &Cluster) {
    #[derive(Clone, Copy)]
    enum Seen {
        Known(bool),
        SilentOnce,
    }
    static WAS: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, Seen>>> = std::sync::OnceLock::new();
    let was = WAS.get_or_init(Default::default);
    let status = cluster.status();
    if status.leader != Some(cluster.id()) {
        // Not this node's to say; and what it knew is stale if it leads again.
        was.lock().unwrap().clear();
        return;
    }
    let changed: Vec<(u64, bool)> = {
        let mut was = was.lock().unwrap();
        status
            .members
            .iter()
            .filter_map(|m| {
                let responding = m.responding?;
                match was.get(&m.id).copied() {
                    Some(Seen::Known(before)) => {
                        was.insert(m.id, Seen::Known(responding));
                        (before != responding).then_some((m.id, responding))
                    }
                    // A node that has just become the leader has no "before".
                    // A member it finds silent twice in a row was lost with
                    // the old leader, or is the old leader: worth saying.
                    Some(Seen::SilentOnce) => {
                        was.insert(m.id, Seen::Known(responding));
                        (!responding).then_some((m.id, false))
                    }
                    None => {
                        was.insert(m.id, if responding { Seen::Known(true) } else { Seen::SilentOnce });
                        None
                    }
                }
            })
            .collect()
    };
    for (id, responding) in changed {
        let name = node_name(cluster, id).await;
        if responding {
            note(Level::Info, None, format!("{name} is responding again."));
        } else {
            note(Level::Warn, None, format!("{name} stopped responding. Its machines are left alone while it still writes to the shared store."));
        }
    }
}

/// Machines from the shared store that this node still holds and the record
/// gives to another member: they were moved, or taken over while this node
/// was away. The record is the authority. If one is somehow still running
/// here it is killed at once: two nodes on one disk is the thing that must
/// never be.
async fn let_go(cluster: &Cluster) {
    for mut state in VmState::list_all() {
        if state.storage.as_deref() != Some("shared") {
            continue;
        }
        let Some(record) = record(cluster, &state.id).await else { continue };
        if record.owner == cluster.id() {
            continue;
        }
        // Being carried to that node right now: held here until it confirms.
        if in_hand().lock().unwrap().contains(&state.id) {
            continue;
        }
        // Being moved to this node: it may be running here already, with
        // the record still to say so. Its owner settles that, not this node.
        if record.moving_to == Some(cluster.id()) {
            continue;
        }
        if state.is_alive() {
            tracing::error!("cluster: {} ({}) runs here and belongs to another node now; killing it", state.id, state.name);
            note(
                Level::Error,
                Some((&state.id, &state.name)),
                format!("Found running on this node while the record gives it to {}. Killed here at once.", node_name(cluster, record.owner).await),
            );
            let _ = crate::vm::runner::kill_vm(&mut state);
        }
        crate::vm::runner::cni_del(&state.id).await;
        for log in ["log", "vmm.log"] {
            let _ = std::fs::remove_file(format!("{}/{}.{log}", crate::vm::state::STATE_DIR, state.id));
        }
        match VmState::forget_here(&state.id) {
            Ok(()) => {
                info!("cluster: {} ({}) is another node's now; this node let go of it", state.id, state.name);
                note(
                    Level::Info,
                    Some((&state.id, &state.name)),
                    format!("The record gives this machine to {} now. This node let go of it.", node_name(cluster, record.owner).await),
                );
            }
            Err(e) => warn!("cluster: {} is another node's now and could not be let go of: {e:#}", state.id),
        }
    }
}

/// Once, when this API starts: machines of this node that should be running
/// and are not. That is a node coming back from a power cut or a reboot.
async fn recover(cluster: &Cluster) {
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    for record in records(cluster).await {
        // One taken from a lost node is started by `start_taken`, which
        // first makes sure that node is not running it.
        if record.owner != cluster.id() || record.desired != Desired::Running || record.taken_from.is_some() {
            continue;
        }
        // One that was being moved when this program stopped may be
        // running on the other node: `settle` finds out before anything
        // is started.
        if record.moving_to.is_some() {
            continue;
        }
        match VmState::load(&record.id) {
            Ok(state) if state.is_alive() => {}
            Ok(_) => match crate::vm::runner::restart_vm(&record.id, &hostname).await {
                Ok(_) => {
                    info!("cluster: {} ({}) started again, as the record wants", record.id, record.name);
                    note(Level::Info, Some((&record.id, &record.name)), "Started by its node, which is back and found it should be running.");
                }
                Err(e) => warn!("cluster: {} should be running and could not be started: {e:#}", record.id),
            },
            Err(_) => warn!("cluster: the record says {} is on this node, and it is not here", record.id),
        }
    }
}

/// Runs for the life of the API.
pub async fn run() {
    static RECOVERED: AtomicBool = AtomicBool::new(false);
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let Some(cluster) = crate::cluster::current().await else { continue };
        // Cut off from the majority, this node touches nothing.
        if !cluster.status().has_quorum {
            continue;
        }
        if !RECOVERED.load(Ordering::Relaxed) {
            if !caught_up(&cluster).await {
                continue;
            }
            recover(&cluster).await;
            RECOVERED.store(true, Ordering::Relaxed);
        }
        settle_moves(&cluster).await;
        let_go(&cluster).await;
        // Machines the record says are this node's and are not here yet.
        for r in records(&cluster).await {
            if let Err(e) = arrive(&cluster, &r).await {
                warn!("cluster: {} is this node's by the record and cannot be set up here: {e:#}", r.id);
            }
        }
        who_is_there(&cluster).await;
        take_over(&cluster).await;
        start_taken(&cluster).await;
        start_killed(&cluster).await;
        crate::drs::tick(&cluster).await;
        adopt(&cluster).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cluster of one, which needs no network to decide.
    async fn alone() -> (Cluster, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("caiman-registry-{}", uuid::Uuid::new_v4()));
        let cluster = Cluster::start(&dir, "http://127.0.0.1:1", &"ab".repeat(32)).await.unwrap();
        cluster.found().await.unwrap();
        for _ in 0..100 {
            if cluster.status().has_quorum {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        (cluster, dir)
    }

    fn rec(id: &str, owner: u64, ip: Option<&str>) -> VmRecord {
        VmRecord {
            id: id.into(), name: format!("name-of-{id}"), owner, desired: Desired::Running,
            cpus: 2, mem_mib: 1024, disk_gib: Some(10), firmware: None, disk_bus: None, net_model: None,
            nested_virt: false, mac: "02:ca:00:00:00:01".into(), ip: ip.map(str::to_string),
            uuid: "u".into(), created_at: Utc::now(), storage: None, definition: None, taken_from: None, moving_to: None,
            network: None, apart: None, only_on: None, groups: Vec::new(), tenant: None,
        }
    }

    #[tokio::test]
    async fn a_named_node_without_room_says_so_and_a_machine_is_not_counted_twice() {
        let (cluster, dir) = alone().await;
        let me = cluster.id();
        // This node has 8 GiB and may give 7168 MiB; 6144 are given.
        let put = |key: String, value: Value| cluster.write(Command::Put { key, value });
        put(crate::placement::capacity_key(me), json!({ "cores": 4, "memMib": 8192 })).await.unwrap();
        for id in ["vm-a", "vm-b", "vm-c"] {
            let r = VmRecord { mem_mib: 2048, ..rec(id, me, None) };
            put(format!("{VM}{}", r.id), serde_json::to_value(&r).unwrap()).await.unwrap();
        }
        let mut off = VmRecord { mem_mib: 2048, ..rec("vm-off", me, None) };
        off.desired = Desired::Stopped;
        put(format!("{VM}vm-off"), serde_json::to_value(&off).unwrap()).await.unwrap();

        // 1024 MiB are left: that much fits, one more does not.
        assert_eq!(no_room_on(&cluster, me, 1, 1024, None).await, None);
        let why = no_room_on(&cluster, me, 1, 2048, None).await.expect("2048 do not fit in 1024");
        assert!(why.contains("has no room for 2048 MiB") && why.contains("1024 MiB left for machines") && why.contains("no other node has room"), "{why}");
        // The one that is off is not counted until it is started, and it
        // does not fit then either.
        assert!(no_room_on(&cluster, me, 2, 2048, Some("vm-off")).await.is_some());
        // One that is counted there already is not counted again.
        assert_eq!(no_room_on(&cluster, me, 2, 2048, Some("vm-a")).await, None);
        // What the node was given, against what it may give.
        let given = given_pct(&cluster).await;
        assert_eq!(given.len(), 1);
        let pct = *given.values().next().unwrap();
        assert!(pct > 60.0 && pct < 90.0, "{pct}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_machine_being_moved_when_its_node_was_lost_goes_where_it_was_going() {
        let capacity: BTreeMap<u64, Capacity> = [1, 2, 3].into_iter().map(|id| (id, Capacity { cores: 4, mem_mib: 8192 })).collect();
        let mut load = BTreeMap::new();
        crate::placement::put(&mut load, 2, 8, 5120, None);
        crate::placement::put(&mut load, 3, 1, 1024, None);
        let mut r = rec("vm-a", 9, None);
        let to = |r: &VmRecord, able: &[u64]| taker(r, able, &capacity, &load, &Limits::default()).map(|chosen| chosen.node);
        // Not being moved: to whoever is left with most room.
        assert_eq!(to(&r, &[1, 2, 3]), Ok(1));
        // Being moved to 2, which can take it: there, though it is the fullest.
        r.moving_to = Some(2);
        assert_eq!(to(&r, &[1, 2, 3]), Ok(2));
        // To one that cannot: to another, as any machine.
        assert_eq!(to(&r, &[1, 3]), Ok(1));
        // And one that fits nowhere goes nowhere, and why is known.
        r.moving_to = None;
        r.mem_mib = 4096;
        assert_eq!(to(&r, &[2]), Err(vec![(2, Unfit::Memory { free_mib: 2048 })]));
        r.mem_mib = 1024;
        // And once given, it is no longer on its way anywhere.
        let new = given(&r, 2);
        assert_eq!((new.owner, new.taken_from, new.moving_to), (2, Some(9), None));
    }

    #[test]
    fn a_record_from_before_moves_were_noted_reads_as_not_being_moved() {
        let mut old = serde_json::to_value(rec("vm-a", 1, None)).unwrap();
        old.as_object_mut().unwrap().remove("moving_to");
        assert_eq!(parse(old).unwrap().moving_to, None);
    }

    #[tokio::test]
    async fn a_machine_is_taken_from_a_node_gone_from_its_store_and_only_seen_from_that_store() {
        let (cluster, dir) = alone().await;
        let me = cluster.id();
        let (seen, unseen) = ("st-taketest1", "st-taketest2");
        // This node reaches the first store and node 9 does not write there.
        // It does not reach the second: what it sees there says nothing.
        crate::guard::pretend(seen, true, &[me]);
        crate::guard::pretend(unseen, false, &[me]);
        let on = |id: &str, owner: u64, store: &str| {
            let mut r = rec(id, owner, None);
            r.storage = Some("shared".into());
            r.definition = Some(json!({ "diskPath": crate::stores::dir_of(store).join(id).join("disk.img") }));
            r
        };
        for r in [on("vm-lost", 9, seen), on("vm-unseen", 9, unseen), on("vm-mine", me, seen)] {
            assert_eq!(stores_of(&r), vec![crate::stores::of_machine(r.definition.as_ref().unwrap()["diskPath"].as_str()).unwrap()]);
            cluster.write(Command::Put { key: format!("{VM}{}", r.id), value: serde_json::to_value(&r).unwrap() }).await.unwrap();
        }
        take_over(&cluster).await;
        let lost = record(&cluster, "vm-lost").await.unwrap();
        assert_eq!((lost.owner, lost.taken_from), (me, Some(9)), "gone from the store it starts from: taken");
        let unseen_one = record(&cluster, "vm-unseen").await.unwrap();
        assert_eq!((unseen_one.owner, unseen_one.taken_from), (9, None), "a store this node cannot reach: left alone");
        let mine = record(&cluster, "vm-mine").await.unwrap();
        assert_eq!((mine.owner, mine.taken_from), (me, None));
        cluster.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn addresses_are_handed_out_once_each_and_come_back() {
        let (cluster, dir) = alone().await;
        let a = claim_ip(&cluster, "vm-a", None).await.unwrap();
        let b = claim_ip(&cluster, "vm-b", None).await.unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("10.100.0.2", "10.100.0.3"));
        // Asking again for the same machine gives the same address.
        assert_eq!(claim_ip(&cluster, "vm-a", None).await.unwrap(), a);
        // A chosen address: free, already mine, or someone else's.
        assert_eq!(claim_ip(&cluster, "vm-c", Some("10.100.0.50")).await.unwrap(), "10.100.0.50");
        assert_eq!(claim_ip(&cluster, "vm-c", Some("10.100.0.50")).await.unwrap(), "10.100.0.50");
        assert!(claim_ip(&cluster, "vm-d", Some("10.100.0.50")).await.is_err());
        assert!(claim_ip(&cluster, "vm-d", Some("10.100.0.1")).await.is_err());
        // Only the holder can give an address back.
        release_ip(&cluster, "vm-b", &a).await.unwrap();
        assert_eq!(claim_ip(&cluster, "vm-e", None).await.unwrap(), "10.100.0.4");
        release_ip(&cluster, "vm-a", &a).await.unwrap();
        assert_eq!(claim_ip(&cluster, "vm-f", None).await.unwrap(), a);
        cluster.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_machine_is_entered_once_changed_and_forgotten() {
        let (cluster, dir) = alone().await;
        let ip = claim_ip(&cluster, "vm-a", None).await.unwrap();
        let r = rec("vm-a", cluster.id(), Some(&ip));
        enter(&cluster, &r).await.unwrap();
        assert!(enter(&cluster, &r).await.is_err(), "the identifier is taken");
        assert_eq!(record(&cluster, "vm-a").await, Some(r.clone()));

        assert!(want(&cluster, "vm-a", Desired::Stopped).await.unwrap());
        assert_eq!(record(&cluster, "vm-a").await.unwrap().desired, Desired::Stopped);
        assert!(!want(&cluster, "vm-nobody", Desired::Stopped).await.unwrap());
        assert_eq!(records(&cluster).await.len(), 1);

        forget(&cluster, "vm-a").await.unwrap();
        assert_eq!(record(&cluster, "vm-a").await, None);
        // Its address is free again.
        assert_eq!(claim_ip(&cluster, "vm-b", None).await.unwrap(), ip);
        cluster.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_node_knows_when_it_has_caught_up() {
        let (cluster, dir) = alone().await;
        assert!(caught_up(&cluster).await);
        cluster.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_list_says_what_each_owner_said_and_admits_what_nobody_knows() {
        let records = vec![rec("vm-mine", 1, Some("10.100.0.2")), rec("vm-theirs", 2, Some("10.100.0.3")),
                           rec("vm-silent", 3, Some("10.100.0.4")), rec("vm-lost", 2, None)];
        let addrs: HashMap<u64, String> =
            [(1, "http://10.0.0.1:8765"), (2, "http://10.0.0.2:8765"), (3, "http://10.0.0.3:8765")]
                .into_iter().map(|(id, a)| (id, a.to_string())).collect();
        let local = vec![json!({ "id": "vm-mine", "status": "ACTIVE", "nodeName": "one" }),
                         json!({ "id": "vm-new", "status": "ACTIVE", "nodeName": "one" })];
        let remote: HashMap<u64, Option<Vec<Value>>> =
            [(2, Some(vec![json!({ "id": "vm-theirs", "status": "SHUT_OFF", "nodeName": "two" })])), (3, None)]
                .into_iter().collect();
        let list = merge(&records, 1, &addrs, local, &remote);
        let get = |id: &str| list.iter().find(|vm| vm["id"] == json!(id)).unwrap().clone();

        assert_eq!(list.len(), 5);
        assert_eq!(get("vm-mine")["status"], "ACTIVE");
        assert_eq!(get("vm-mine")["desired"], "RUNNING");
        assert_eq!(get("vm-theirs")["status"], "SHUT_OFF");
        assert_eq!(get("vm-theirs")["ownerAddr"], "http://10.0.0.2:8765");
        // The owner does not answer: not "running", not "stopped".
        assert_eq!(get("vm-silent")["status"], "UNKNOWN");
        assert_eq!(get("vm-silent")["nodeName"], "10.0.0.3");
        assert_eq!(get("vm-silent")["name"], "name-of-vm-silent");
        // The owner answers and does not have it.
        assert_eq!(get("vm-lost")["status"], "ERROR");
        assert_eq!(get("vm-lost")["powerState"], "Missing");
        // Here, and not in the record yet.
        assert_eq!(get("vm-new")["registered"], false);
        assert_eq!(get("vm-mine")["takenFrom"], Value::Null);

        // Taken from a lost node: being brought back until it is up, whether
        // its new owner has set it up yet or not.
        let mut taken = rec("vm-lost", 2, None);
        taken.taken_from = Some(3);
        assert_eq!(merge(&[taken.clone()], 1, &addrs, vec![], &remote)[0]["status"], "RECOVERING", "not set up yet");
        let off: HashMap<u64, Option<Vec<Value>>> = [(2, Some(vec![json!({ "id": "vm-lost", "status": "SHUT_OFF" })]))].into_iter().collect();
        assert_eq!(merge(&[taken.clone()], 1, &addrs, vec![], &off)[0]["status"], "RECOVERING", "set up, not up");
        let up: HashMap<u64, Option<Vec<Value>>> = [(2, Some(vec![json!({ "id": "vm-lost", "status": "ACTIVE" })]))].into_iter().collect();
        assert_eq!(merge(&[taken], 1, &addrs, vec![], &up)[0]["status"], "ACTIVE");
        assert_eq!(get("vm-mine")["registered"], true);
    }

    #[test]
    fn each_refusal_has_its_own_status() {
        let elsewhere: anyhow::Error =
            Refusal::Elsewhere { id: "vm-a".into(), owner: 2, addr: Some("http://10.0.0.2:8765".into()) }.into();
        assert_eq!(status_of(&elsewhere), StatusCode::CONFLICT);
        assert!(elsewhere.to_string().contains("http://10.0.0.2:8765"));
        assert_eq!(status_of(&Refusal::NoMajority.into()), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(status_of(&Refusal::Invalid("x".into()).into()), StatusCode::BAD_REQUEST);
        assert_eq!(status_of(&Refusal::NotNow("x".into()).into()), StatusCode::CONFLICT);
        assert_eq!(status_of(&Refusal::Silent { addr: "http://n".into() }.into()), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(status_of(&anyhow::anyhow!("anything else")), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn a_record_written_by_an_older_version_can_still_be_changed() {
        let (cluster, dir) = alone().await;
        // As a version before `storage`, `definition` and `takenFrom` wrote it.
        let old_shape = json!({
            "id": "vm-old", "name": "old", "owner": 7, "desired": "RUNNING", "cpus": 1, "memMib": 512,
            "diskGib": null, "firmware": null, "diskBus": null, "netModel": null, "nestedVirt": false,
            "mac": "02:ca:00:00:00:09", "ip": "10.100.0.9", "uuid": "u", "createdAt": "2026-12-01T00:00:00Z"
        });
        cluster.write(Command::Put { key: "vm/vm-old".into(), value: old_shape.clone() }).await.unwrap();

        let all = stored(&cluster).await;
        let (was, old) = all.into_iter().find(|(_, r)| r.id == "vm-old").expect("it reads as a record");
        assert_eq!(was, old_shape, "the stored value is kept as it is");
        // Read and written out again it is not the same value...
        assert_ne!(serde_json::to_value(&old).unwrap(), old_shape);
        // ...so only the stored value can be named in the change.
        assert!(replace(&cluster, was, &given(&old, 9)).await.unwrap());
        let now = record(&cluster, "vm-old").await.unwrap();
        assert_eq!((now.owner, now.taken_from), (9, Some(7)));
        // And a change that names a value no longer there does nothing.
        assert!(!replace(&cluster, old_shape, &given(&old, 5)).await.unwrap());
        assert_eq!(record(&cluster, "vm-old").await.unwrap().owner, 9);
        cluster.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_a_node_holds_is_what_its_running_machines_were_given() {
        let mut stopped = rec("vm-b", 1, None);
        stopped.desired = Desired::Stopped;
        let (a, c) = (rec("vm-a", 1, None), rec("vm-c", 2, None));
        let load = held([&a, &stopped, &c].into_iter());
        assert_eq!((load[&1].machines, load[&1].vcpus, load[&1].mem_mib), (1, a.cpus as u32, a.mem_mib));
        assert_eq!(load[&2].machines, 1);
    }

    #[test]
    fn a_node_is_named_by_address_host_or_number() {
        let members = vec![(1, "http://10.0.0.1:8765".to_string()), (2, "http://10.0.0.2:8765".to_string())];
        assert_eq!(member_named("10.0.0.1", 1, &members).unwrap(), None, "this node");
        assert_eq!(member_named("10.0.0.2", 1, &members).unwrap().as_deref(), Some("http://10.0.0.2:8765"));
        assert_eq!(member_named("http://10.0.0.2:8765", 1, &members).unwrap().as_deref(), Some("http://10.0.0.2:8765"));
        assert_eq!(member_named("2", 1, &members).unwrap().as_deref(), Some("http://10.0.0.2:8765"));
        assert_eq!(member_named("10.0.0.2:8765", 1, &members).unwrap().as_deref(), Some("http://10.0.0.2:8765"));
        let e = member_named("10.0.0.9", 1, &members).unwrap_err();
        assert_eq!(status_of(&e), StatusCode::BAD_REQUEST);
        assert!(e.to_string().contains("10.0.0.1, 10.0.0.2"));
    }

    #[test]
    fn a_member_is_named_by_its_host() {
        assert_eq!(host_of("http://10.100.0.43:8765"), "10.100.0.43");
        assert_eq!(host_of("https://node-1"), "node-1");
    }
}

// ---- moving a running machine without stopping it -----------------------------
//
// The machine's monitor sends it to a monitor waiting on the other node
// (`vmm/src/moving.rs`). The two speak over one Unix socket each; this
// program carries the bytes between the two nodes on the members'
// channel, and changes the record at the one moment that matters: when
// the other monitor has the machine whole and has not yet run it.

/// How to move a running machine.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HowToMove {
    /// Move it even if the node it goes to is left past the cluster's
    /// limits. The cluster's administrator's to say.
    pub force: bool,
    /// Finish even if the machine has to be stopped for longer than asked.
    pub allow_stop: bool,
    /// Check every page on arrival before the machine may run there.
    pub verify: bool,
    /// The longest the machine may be stopped, in milliseconds.
    pub downtime_ms: Option<u64>,
    /// What is aimed for, in milliseconds: rounds go on while they help,
    /// down to this.
    pub aim_ms: Option<u64>,
    /// Suspend, send and resume instead (the way before this one): the
    /// machine stops for seconds.
    pub with_stop: bool,
    /// Send the memory as it is, not packed.
    pub no_compress: bool,
}

/// Nothing new from the monitor for this long, and the move is given up.
const QUIET_TOO_LONG: Duration = Duration::from_secs(20);

/// The two ends of the socket to a waiting monitor, until the node that
/// sends the machine comes for them.
struct Waiting {
    /// Which arrival this is. A machine can arrive at a node more than
    /// once, and what watches over one arrival must not act on the next.
    arrival: u64,
    to_monitor: Option<tokio::net::unix::OwnedWriteHalf>,
    from_monitor: Option<tokio::net::unix::OwnedReadHalf>,
    /// A monitor that also waits for the machine to come straight to it
    /// is not connected to until somebody asks to go through this node
    /// after all: once, whoever asks first.
    late: Option<std::sync::Arc<tokio::sync::OnceCell<()>>>,
}

/// Connect to the waiting monitor of `id`, if that was left for later.
async fn reach_the_waiting_monitor(id: &str) {
    let Some(late) = waiting().lock().unwrap().get(id).and_then(|w| w.late.clone()) else { return };
    late.get_or_init(|| async {
        match tokio::net::UnixStream::connect(crate::vm::runner::incoming_sock_path(id)).await {
            Ok(stream) => {
                let (from_monitor, to_monitor) = stream.into_split();
                if let Some(w) = waiting().lock().unwrap().get_mut(id) {
                    (w.to_monitor, w.from_monitor) = (Some(to_monitor), Some(from_monitor));
                }
            }
            Err(e) => warn!("cluster: the monitor that waits for {id} could not be reached: {e}"),
        }
    })
    .await;
}

/// Whether the arrival of `id` numbered `arrival` is still the one this
/// node is waiting for.
fn still_waiting_for(id: &str, arrival: u64) -> bool {
    waiting().lock().unwrap().get(id).is_some_and(|w| w.arrival == arrival)
}

/// Machines this node is waiting to receive.
fn waiting() -> &'static std::sync::Mutex<HashMap<String, Waiting>> {
    static WAITING: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Waiting>>> = std::sync::OnceLock::new();
    WAITING.get_or_init(Default::default)
}

fn moving_sock_path(id: &str) -> String {
    format!("/var/lib/caiman/vms/{id}/moving.sock")
}

/// What the node that has the machine tells the one that is to receive it.
#[derive(Deserialize, Serialize)]
pub struct Expect {
    /// The machine as its owner describes it.
    definition: Value,
    ip: Option<String>,
    /// The key of this move, from a sender whose monitor can speak
    /// straight to the one that waits here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
}

/// On the node a machine is to arrive at: build it, start a monitor that
/// waits for it, and hold the socket to that monitor. The machine is not
/// this node's yet, and nothing of it is announced.
///
/// Given the key of the move, the monitor also waits on a port of this
/// node's address for the machine to come straight from the other
/// monitor, and that address and port are what comes back.
pub async fn expect(id: &str, expected: Expect) -> Result<Option<String>> {
    if !plain_id(id) {
        return Err(Refusal::Invalid(format!("\"{id}\" is not a machine's identifier")).into());
    }
    let Some(cluster) = crate::cluster::current().await else { bail!("this node is in no cluster") };
    if record(&cluster, id).await.is_some_and(|r| r.owner == cluster.id()) {
        return Err(Refusal::NotNow(format!("{id} is this node's already")).into());
    }
    // What was built for an earlier try that never finished, and that
    // nobody came to call off, gives way to this one.
    stop_expecting(id).await;
    if VmState::load(id).is_ok() {
        return Err(Refusal::NotNow(format!("this node already has a machine {id}")).into());
    }
    let mut state: VmState = serde_json::from_value(expected.definition).context("the description of the machine cannot be read")?;
    if !state.disk_path.as_deref().is_some_and(crate::shared::holds) {
        bail!("its disk is not on a store of the cluster");
    }
    for store in crate::stores::used_by_state(&state).into_iter().chain(crate::lvm::stores_of_state(&state)) {
        crate::stores::ready(&cluster, &store).await.context("this node cannot use a store the machine keeps a disk on")?;
    }
    crate::replicated::mine(&cluster, &state).await?;
    in_hand().lock().unwrap().insert(id.to_string());
    let prepared = async {
        let _ = std::fs::remove_dir_all(VmState::dir(id));
        let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
        state.node_name = hostname.clone();
        state.uplink = crate::vm::runner::detect_uplink();
        state.ip = expected.ip;
        state.pid = None;
        state.save()?;
        // Straight to the monitor only where this node is known to the
        // others by an address, which is where the monitor can listen.
        let direct = expected.key.clone().and_then(|key| Some((host_of(cluster.addr()).parse::<std::net::IpAddr>().ok()?, key)));
        crate::vm::runner::await_vm(id, &hostname, direct.clone()).await?;
        // The monitor listens once it has built the machine.
        let socket = crate::vm::runner::incoming_sock_path(id);
        let until = std::time::Instant::now() + Duration::from_secs(20);
        static ARRIVALS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let stream = loop {
            if let Some((ip, _)) = &direct {
                // It says which port it took; nobody connects to it here
                // unless the sender ends up coming through this node.
                if let Some(port) = std::fs::read_to_string(crate::vm::runner::incoming_port_path(id)).ok().and_then(|p| p.trim().parse::<u16>().ok()) {
                    let arrival = ARRIVALS.fetch_add(1, Ordering::Relaxed);
                    let late = Some(std::sync::Arc::new(tokio::sync::OnceCell::new()));
                    waiting().lock().unwrap().insert(id.to_string(), Waiting { arrival, to_monitor: None, from_monitor: None, late });
                    return Ok((arrival, Some(std::net::SocketAddr::new(*ip, port).to_string())));
                }
            } else if let Ok(stream) = tokio::net::UnixStream::connect(&socket).await {
                break stream;
            }
            if !VmState::load(id).is_ok_and(|s| s.is_alive()) || std::time::Instant::now() >= until {
                let log = std::fs::read_to_string(format!("{}/{id}.vmm.log", crate::vm::state::STATE_DIR)).unwrap_or_default();
                let why = log.lines().rev().find(|l| l.contains("Error") || l.contains("error")).unwrap_or("its log says nothing").to_string();
                bail!("the monitor that was to receive the machine did not get to wait for it: {why}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let (from_monitor, to_monitor) = stream.into_split();
        let arrival = ARRIVALS.fetch_add(1, Ordering::Relaxed);
        waiting().lock().unwrap().insert(id.to_string(), Waiting { arrival, to_monitor: Some(to_monitor), from_monitor: Some(from_monitor), late: None });
        Ok((arrival, None))
    };
    let (arrival, direct) = match prepared.await {
        Ok(ready) => ready,
        Err(e) => {
            stop_expecting(id).await;
            return Err(e);
        }
    };
    // A sender that never comes, or goes away, must not leave this here.
    let id = id.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        if still_waiting_for(&id, arrival) {
            warn!("cluster: {id} was to arrive an hour ago and has not: no longer expected");
            stop_expecting(&id).await;
        }
    });
    Ok(direct)
}

/// On the node a machine was to arrive at: it is not coming. Its monitor
/// is ended and nothing of it stays.
pub async fn stop_expecting(id: &str) {
    if !plain_id(id) {
        return;
    }
    let was_expected = waiting().lock().unwrap().remove(id).is_some() | in_hand().lock().unwrap().contains(id);
    if !was_expected {
        return;
    }
    // Only what was built to receive it: a machine the record gives to
    // this node is this node's, and is left alone.
    let mine = match crate::cluster::current().await {
        Some(cluster) => record(&cluster, id).await.is_some_and(|r| r.owner == cluster.id()),
        None => false,
    };
    // Nor one that was told to run: whatever the record says so far, the
    // machine is here and nowhere else.
    if !mine && runs_here(id).await {
        warn!("cluster: {id} was to be dropped as not arrived, and it runs here: left alone");
        return;
    }
    if !mine {
        if let Ok(mut state) = VmState::load(id) {
            let _ = crate::vm::runner::kill_vm(&mut state);
        }
        crate::vm::runner::cni_del(id).await;
        let _ = VmState::forget_here(id);
    }
    in_hand().lock().unwrap().remove(id);
    if mine {
        // It arrived and is this node's: a machine like any other from
        // now on, started again if it falls.
        crate::monitor::started_by_hand(id);
    }
}

/// On the node a machine is arriving at: what the sending monitor says
/// goes to the waiting one, for as long as it comes.
pub async fn conduit_in(id: &str, body: axum::body::Body) -> Result<()> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    reach_the_waiting_monitor(id).await;
    let (arrival, mut to_monitor) = waiting()
        .lock()
        .unwrap()
        .get_mut(id)
        .and_then(|w| w.to_monitor.take().map(|to| (w.arrival, to)))
        .context("no machine of that name is expected here")?;
    let mut stream = body.into_data_stream();
    let mut carried = Ok(());
    while let Some(chunk) = stream.next().await {
        let wrote = match chunk {
            Ok(chunk) => to_monitor.write_all(&chunk).await.map_err(anyhow::Error::from),
            Err(e) => Err(anyhow::anyhow!("the sending node went away: {e}")),
        };
        if let Err(e) = wrote {
            carried = Err(e);
            break;
        }
    }
    let _ = to_monitor.shutdown().await;
    // The sender says the machine has landed right after it is done. If
    // it does not, it is gone, and so is what was built for it here.
    let id = id.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        // This arrival, not a later one of the same machine: one that
        // came, left and is coming back is not this one's to drop.
        if still_waiting_for(&id, arrival) {
            warn!("cluster: {id} stopped arriving and nobody said it had landed: no longer expected");
            stop_expecting(&id).await;
        }
    });
    carried
}

/// And what the waiting monitor answers goes back.
pub async fn conduit_out(id: &str) -> Result<axum::body::Body> {
    reach_the_waiting_monitor(id).await;
    let from_monitor = waiting().lock().unwrap().get_mut(id).and_then(|w| w.from_monitor.take()).context("no machine of that name is expected here")?;
    Ok(axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(from_monitor)))
}

/// On the node a machine has arrived at and runs: it is this node's by
/// the record now, and the network is told where it is.
pub async fn landed(id: &str) -> Result<VmState> {
    if !plain_id(id) {
        return Err(Refusal::Invalid(format!("\"{id}\" is not a machine's identifier")).into());
    }
    let Some(cluster) = crate::cluster::current().await else { bail!("this node is in no cluster") };
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match record(&cluster, id).await {
            Some(r) if r.owner == cluster.id() => break,
            _ if std::time::Instant::now() >= until => bail!("the record does not give {id} to this node"),
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    let state = VmState::load(id).with_context(|| format!("{id} is not on this node"))?;
    if !state.is_alive() {
        bail!("the monitor that received {} is not running", state.name);
    }
    crate::vm::runner::announce(&state);
    waiting().lock().unwrap().remove(id);
    in_hand().lock().unwrap().remove(id);
    // From now on it is a machine like any other: one that falls is started again.
    crate::monitor::started_by_hand(id);
    Ok(state)
}

/// How the monitor says a move is going.
async fn move_status(id: &str) -> Result<Value> {
    let said = crate::vm::runner::order(id, "migrate-status", Duration::from_secs(5)).await?;
    serde_json::from_str(&said).context("the monitor's account of the move cannot be read")
}

/// Whether this machine's monitor knows how to send it to another.
async fn can_be_sent(id: &str) -> bool {
    // One that knows answers with an account, or that none was asked for.
    match crate::vm::runner::order(id, "migrate-status", Duration::from_secs(5)).await {
        Ok(_) => true,
        Err(e) => format!("{e:#}").contains("no move has been asked"),
    }
}

/// Give a machine of this node to another in the record: one conditional
/// write, on the record as it is now. Returns it as it was and as it is.
async fn give(cluster: &Cluster, key: &str, target: u64, state: &VmState) -> Result<(VmRecord, VmRecord)> {
    let current = cluster.get(key).await.context("the machine left the record meanwhile")?;
    let old = parse(current.clone()).context("the record of the machine cannot be read")?;
    let mut new = old.clone();
    new.owner = target;
    new.desired = Desired::Running;
    new.storage = state.storage.clone();
    new.definition = Some(definition_of(state));
    let reply = cluster.write(Command::Swap { key: key.to_string(), expect: Some(current), value: Some(serde_json::to_value(&new)?) }).await?;
    if !reply.applied {
        bail!("the record of the machine changed meanwhile");
    }
    Ok((old, new))
}

/// Whether a machine runs on this node: its monitor is there and its
/// processors are going. A monitor still waiting to receive it, or one
/// holding it stopped, is not that.
pub async fn runs_here(id: &str) -> bool {
    presence(id).await == "running"
}

/// What there is of a machine on this node: "running"; "arriving" when a
/// monitor is here for it and its processors are not going (it waits to
/// receive the machine, or has it and has not yet been told to run, or
/// was told a moment ago); "absent" when there is no monitor for it.
/// Only "absent" says the machine is not here and is not about to be.
pub async fn presence(id: &str) -> &'static str {
    if !VmState::load(id).is_ok_and(|s| s.is_alive()) {
        return "absent";
    }
    match crate::vm::runner::order(id, "status", Duration::from_secs(3)).await {
        Ok(said) if said == "running" => "running",
        _ => "arriving",
    }
}

/// Note in the record that a machine of this node is being moved to
/// `to`, or (None) that it no longer is.
async fn intend(cluster: &Cluster, key: &str, to: Option<u64>) -> Result<()> {
    for _ in 0..5 {
        let current = cluster.get(key).await.context("the machine left the record meanwhile")?;
        let mut record = parse(current.clone()).context("the record of the machine cannot be read")?;
        if record.owner != cluster.id() {
            bail!("the machine is no longer this node's");
        }
        if record.moving_to == to {
            return Ok(());
        }
        record.moving_to = to;
        let reply = cluster.write(Command::Swap { key: key.to_string(), expect: Some(current), value: Some(serde_json::to_value(&record)?) }).await?;
        if reply.applied {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the record of the machine kept changing")
}

/// What became of a machine the record says is being moved.
#[derive(Debug, PartialEq)]
enum Settled {
    /// It runs on the other member, and the record says so now.
    Moved,
    /// It is this node's, and the record no longer says otherwise.
    Stays,
    /// Not known yet: looked at again later.
    NotYet,
}

/// A machine of this node that the record says is being moved, with
/// nobody moving it: this program was restarted in the middle, or the
/// move just told the other monitor to run. Where the machine is can be
/// told from here. If its monitor still runs on this node, it was never
/// handed over. If it does not, the other member is asked whether the
/// machine runs there. The record is then made to say what is so.
async fn settle(cluster: &Cluster, record: &VmRecord) -> Settled {
    let (id, key) = (&record.id, format!("{VM}{}", record.id));
    let Some(there) = record.moving_to else { return Settled::Stays };
    let here = VmState::load(id).ok();

    let phase = if here.as_ref().is_some_and(|s| s.is_alive()) {
        match crate::vm::runner::order(id, "migrate-status", Duration::from_secs(3)).await {
            Ok(said) => serde_json::from_str::<Value>(&said).ok().and_then(|v| v["phase"].as_str().map(str::to_string)),
            Err(_) => None,
        }
    } else {
        None
    };
    // A monitor that says "done" has handed the machine over, and stays a
    // moment only to say so: the machine is no longer here.
    if here.as_ref().is_some_and(|s| s.is_alive()) && phase.as_deref() != Some("done") {
        // Still here. A monitor in the middle of sending finds nobody at
        // the other end and goes on; one that waits to be told is told no.
        match phase.as_deref() {
            Some("ready") => {
                let _ = crate::vm::runner::order(id, "migrate-abort", Duration::from_secs(3)).await;
                return Settled::NotYet;
            }
            // In the middle of it, or told the other to run and finding
            // out whether it did: the monitor will say which way it went.
            Some("copying") | Some("stopped") | Some("handing") => return Settled::NotYet,
            _ => {}
        }
        return match intend(cluster, &key, None).await {
            Ok(()) => Settled::Stays,
            Err(_) => Settled::NotYet,
        };
    }

    // Not here. Does it run there?
    let Some(addr) = cluster.status().members.iter().find(|m| m.id == there).map(|m| m.addr.clone()) else {
        return match intend(cluster, &key, None).await {
            Ok(()) => Settled::Stays,
            Err(_) => Settled::NotYet,
        };
    };
    let (http, at) = crate::cluster::to(&addr).await;
    let secret = crate::cluster::secret();
    let answer = http.get(format!("{at}/cluster/vms/{id}/here")).header(SECRET_HEADER, &secret).timeout(Duration::from_secs(5)).send().await;
    let there_it_is = match answer {
        Ok(answer) if answer.status().is_success() => answer.json::<Value>().await.ok().and_then(|v| v["state"].as_str().map(str::to_string)),
        _ => None,
    };
    match there_it_is.as_deref() {
        // A monitor is there for it and has not started it: told to run a
        // moment ago and not yet running, or still waiting. Not an answer.
        Some("arriving") => Settled::NotYet,
        Some("running") => {
            // It is theirs. The record says so, and they are told.
            let given = async {
                let current = cluster.get(&key).await.context("the machine left the record")?;
                let mut new = parse(current.clone()).context("the record cannot be read")?;
                if new.owner != cluster.id() {
                    return Ok(());
                }
                new.owner = there;
                new.moving_to = None;
                new.desired = Desired::Running;
                let reply = cluster.write(Command::Swap { key: key.clone(), expect: Some(current), value: Some(serde_json::to_value(&new)?) }).await?;
                if !reply.applied {
                    bail!("the record changed meanwhile");
                }
                Ok(())
            };
            if let Err(e) = given.await {
                warn!("cluster: {id} runs on {addr} and the record could not be made to say so yet: {e:#}");
                return Settled::NotYet;
            }
            let _ = http.post(format!("{at}/cluster/vms/{id}/landed")).header(SECRET_HEADER, &secret).timeout(Duration::from_secs(20)).send().await;
            crate::vm::runner::cni_del(id).await;
            for log in ["log", "vmm.log"] {
                let _ = std::fs::remove_file(format!("{}/{id}.{log}", crate::vm::state::STATE_DIR));
            }
            let _ = VmState::forget_here(id);
            Settled::Moved
        }
        // It answers that there is nothing of the machine there: nor is
        // it here. It is this node's still, and is started again.
        Some("absent") => restart_what_stayed(cluster, &key, record).await,
        // An answer that is none of those is from a version that says
        // it another way: not acted on.
        Some(_) => Settled::NotYet,
        // No answer. A member gone from the store has killed whatever it
        // ran from it, or is dead; one that still writes there may be
        // running the machine, and is waited for.
        None if { let needs = stores_of(&record); !needs.is_empty() && needs.iter().all(|store| crate::guard::gone_from(store, there)) } => restart_what_stayed(cluster, &key, record).await,
        None => Settled::NotYet,
    }
}

/// A machine that was being moved and runs nowhere: the move is off the
/// record, and the machine is started on this node, which still has it.
async fn restart_what_stayed(cluster: &Cluster, key: &str, record: &VmRecord) -> Settled {
    if intend(cluster, key, None).await.is_err() {
        return Settled::NotYet;
    }
    if record.desired == Desired::Running && VmState::load(&record.id).is_ok_and(|s| !s.is_alive()) {
        let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
        match crate::vm::runner::restart_vm(&record.id, &hostname).await {
            Ok(_) => note(Level::Warn, Some((&record.id, &record.name)), "Was being moved to another node and ended up running on neither. Started again here."),
            Err(e) => warn!("cluster: {} was being moved, runs nowhere, and could not be started here: {e:#}", record.id),
        }
    }
    Settled::Stays
}

/// Every machine of this node the record says is being moved and that
/// nobody here is moving.
async fn settle_moves(cluster: &Cluster) {
    for record in records(cluster).await {
        if record.owner != cluster.id() || record.moving_to.is_none() || in_hand().lock().unwrap().contains(&record.id) {
            continue;
        }
        match settle(cluster, &record).await {
            Settled::Moved => note(Level::Info, Some((&record.id, &record.name)), "Found running on the node it was being moved to. The record says so now."),
            Settled::Stays => info!("cluster: {} ({}) was marked as being moved and is not: it stays here", record.id, record.name),
            Settled::NotYet => {}
        }
    }
}

/// Move a running machine to another member without stopping it for
/// longer than its last pages take. Anything that fails before the other
/// monitor is told to run leaves the machine running here.
async fn carry_live(d: Destination, how: &HowToMove, by_intent: bool, pack: bool) -> Result<Value> {
    let Destination { cluster, key, addr, target, state, .. } = d;
    let id = state.id.clone();
    let name = state.name.clone();
    let there = node_name(&cluster, target).await;
    let not_now = |why: String| -> anyhow::Error { Refusal::NotNow(why).into() };
    let secret = crate::cluster::secret();
    let (http, at) = crate::cluster::to(&addr).await;
    let started = std::time::Instant::now();

    // The other node builds the machine and waits for it.
    let record_ip = record(&cluster, &id).await.and_then(|r| r.ip);
    // A key for this move alone, for the two monitors to speak straight
    // to each other: it goes to the other node inside the members' TLS,
    // and to this node's monitor over its own socket.
    let move_key = fresh_key();
    let expected = Expect { definition: definition_of(&state), ip: record_ip, key: move_key.clone() };
    let answer = http
        .post(format!("{at}/cluster/vms/{id}/expect"))
        .header(SECRET_HEADER, &secret)
        .timeout(Duration::from_secs(60))
        .json(&expected)
        .send()
        .await
        .map_err(|_| Refusal::Silent { addr: addr.clone() })?;
    if !answer.status().is_success() {
        let said: Value = answer.json().await.unwrap_or_default();
        return Err(not_now(format!("{there} could not get ready to receive {name}: {}. It goes on running here", said["error"].as_str().unwrap_or("it did not say why"))));
    }
    // A node that can take it straight says where; one that says nothing
    // takes it through the two APIs, as before.
    let direct = match (answer.status() == reqwest::StatusCode::OK, move_key) {
        (true, Some(key)) => answer.json::<Value>().await.ok().and_then(|said| Some((said["direct"].as_str()?.to_string(), key))),
        _ => None,
    };
    let give_up_there = || async {
        let _ = http.post(format!("{at}/cluster/vms/{id}/discard")).header(SECRET_HEADER, &secret).timeout(Duration::from_secs(10)).send().await;
    };

    in_hand().lock().unwrap().insert(id.clone());
    let moved = send_live(&cluster, &http, &at, &key, &id, target, &state, how, by_intent, direct, pack).await;
    let outcome = match moved {
        Ok(went) if by_intent => {
            // The machine runs there, told to before the record said it
            // was theirs. The record is made to say so now: the same
            // way as if this program had been restarted at this point.
            let (mut confirmed, mut stayed) = (false, false);
            for _ in 0..80 {
                let Some(now) = record(&cluster, &id).await else { break };
                if now.owner != cluster.id() {
                    confirmed = true;
                    break;
                }
                match settle(&cluster, &now).await {
                    Settled::Moved => {
                        confirmed = true;
                        break;
                    }
                    // The word to run never reached the other monitor, and
                    // this node's took the machine back.
                    Settled::Stays => {
                        stayed = true;
                        break;
                    }
                    Settled::NotYet => tokio::time::sleep(Duration::from_millis(250)).await,
                }
            }
            if stayed {
                give_up_there().await;
                crate::monitor::started_by_hand(&id);
                in_hand().lock().unwrap().remove(&id);
                note(Level::Warn, Some((&id, &name)), format!("Could not be handed to {there}: the word to run did not reach it. It goes on running here."));
                return Err(not_now(format!("{name} could not be handed to {there}: the word to run did not reach it. It goes on running on this node")));
            }
            let stopped_ms = went["stoppedMs"].as_u64().unwrap_or(0);
            let seconds = started.elapsed().as_secs_f64();
            if confirmed {
                info!("cluster: {id} ({name}) moved to {addr} without stopping: {stopped_ms} ms, {seconds:.1} s in all");
                note(Level::Info, Some((&id, &name)), format!("Moved to {there} while running. It was stopped for {stopped_ms} ms; the move took {seconds:.1} s and sent {} MiB.", went["sentMib"]));
                Ok(json!({
                    "id": id, "name": name, "ownerId": target.to_string(), "ownerAddr": addr, "node": host_of(&addr),
                    "carried": true, "live": true, "direct": went["direct"], "awayMs": stopped_ms, "seconds": seconds, "sentMib": went["sentMib"], "rounds": went["round"],
                    "timeline": went["timeline"],
                }))
            } else {
                // Left marked as being moved: looked at again every few seconds.
                note(Level::Error, Some((&id, &name)), format!("Handed to {there} while running, and the record could not be made to say so yet. This node keeps trying."));
                Err(not_now(format!("{name} was handed to {there} and runs there, but the record does not say so yet. This node keeps trying; look again in a moment")))
            }
        }
        Ok(went) => {
            // The machine runs there. The node is told it is its own now.
            let mut confirmed = false;
            for attempt in 0..3 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                let landed = http.post(format!("{at}/cluster/vms/{id}/landed")).header(SECRET_HEADER, &secret).timeout(Duration::from_secs(20)).send().await;
                if landed.is_ok_and(|a| a.status().is_success()) {
                    confirmed = true;
                    break;
                }
            }
            // This node's monitor ends by itself once it has handed the machine over.
            crate::vm::runner::gone_within(&id, Duration::from_secs(10)).await;
            crate::vm::runner::cni_del(&id).await;
            for log in ["log", "vmm.log"] {
                let _ = std::fs::remove_file(format!("{}/{id}.{log}", crate::vm::state::STATE_DIR));
            }
            if let Err(e) = VmState::forget_here(&id) {
                warn!("cluster: {id} was moved away, and its directory here could not be removed: {e:#}");
            }
            let stopped_ms = went["stoppedMs"].as_u64().unwrap_or(0);
            let seconds = started.elapsed().as_secs_f64();
            if confirmed {
                info!("cluster: {id} ({name}) moved to {addr} without stopping: {stopped_ms} ms, {seconds:.1} s in all");
                note(Level::Info, Some((&id, &name)), format!("Moved to {there} while running. It was stopped for {stopped_ms} ms; the move took {seconds:.1} s and sent {} MiB.", went["sentMib"]));
                Ok(json!({
                    "id": id, "name": name, "ownerId": target.to_string(), "ownerAddr": addr, "node": host_of(&addr),
                    "carried": true, "live": true, "direct": went["direct"], "awayMs": stopped_ms, "seconds": seconds, "sentMib": went["sentMib"], "rounds": went["round"],
                    "timeline": went["timeline"],
                }))
            } else {
                note(Level::Error, Some((&id, &name)), format!("Handed to {there} while running, and {there} has not confirmed that it has it. Look at it there."));
                Err(Refusal::Silent { addr: addr.clone() }.into())
            }
        }
        Err(why) => {
            give_up_there().await;
            if by_intent {
                // Off the record at once if it can be; if not, `settle`
                // finds the machine running here and takes it off.
                let _ = intend(&cluster, &key, None).await;
            }
            note(Level::Warn, Some((&id, &name)), format!("Could not be moved to {there} while running: {why:#}. It goes on running here."));
            Err(not_now(format!("{name} could not be moved to {there}: {why:#}. It goes on running on this node")))
        }
    };
    in_hand().lock().unwrap().remove(&id);
    outcome
}

/// The part of `carry_live` between the other node being ready and the
/// machine running there. An error means the machine runs here, this
/// node's by the record. Returns the monitor's last account of the move.
#[allow(clippy::too_many_arguments)]
/// Thirty-two bytes nobody could guess, as hexadecimal digits. None if
/// the system gives none, and then the move goes the way it always did.
pub(crate) fn fresh_key() -> Option<String> {
    use std::io::Read;
    let mut key = [0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut key)).ok()?;
    Some(key.iter().map(|b| format!("{b:02x}")).collect())
}

#[allow(clippy::too_many_arguments)]
async fn send_live(cluster: &Cluster, http: &reqwest::Client, at: &str, key: &str, id: &str, target: u64, state: &VmState, how: &HowToMove, by_intent: bool, direct: Option<(String, String)>, pack: bool) -> Result<Value> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    let secret = crate::cluster::secret();

    // This node's end: the monitor connects here, and what it says goes
    // to the other node, and back.
    // Said in the record before anything moves, with the machine running:
    // that it is going to that node. With that said, the other monitor
    // can be told to run without the stop waiting for the record.
    let noting = std::time::Instant::now();
    if by_intent {
        intend(cluster, key, Some(target)).await.context("noting the move in the record")?;
    }
    let noted_us = noting.elapsed().as_micros() as u64;

    let limit = how.downtime_ms.unwrap_or(300);
    let mut options = format!("hold downtime={limit} aim={}", how.aim_ms.unwrap_or(20).min(limit));
    if how.verify {
        options.push_str(" verify");
    }
    if how.allow_stop {
        options.push_str(" allow-stop");
    }

    // Straight from this node's monitor to the other, if both can: the
    // memory then passes through neither API. A monitor that cannot (one
    // started by an earlier version, a port that is closed) says so at
    // once, with nothing sent, and the move goes through the two APIs.
    //
    // Packed, if the other node's monitor takes pages packed and this
    // one knows how to pack them: one that does not says so the same
    // way, and is asked again without.
    let mut straight = false;
    let mut packing = if pack { " pack" } else { "" };
    if let Some((addr, move_key)) = &direct {
        let mut asked = crate::vm::runner::order(id, &format!("migrate tcp:{addr} key={move_key} {options}{packing}"), Duration::from_secs(15)).await;
        if pack && asked.as_ref().is_err_and(|e| format!("{e:#}").contains("unknown option \"pack\"")) {
            // A monitor that goes straight and does not pack.
            packing = "";
            asked = crate::vm::runner::order(id, &format!("migrate tcp:{addr} key={move_key} {options}"), Duration::from_secs(15)).await;
        }
        match asked {
            Ok(_) => straight = true,
            Err(e) => warn!("cluster: {id} does not go straight to the monitor on {addr} ({e:#}); through the two nodes' APIs instead"),
        }
    }
    let conduit = if straight {
        None
    } else {
        let socket = moving_sock_path(id);
        let _ = std::fs::remove_file(&socket);
        let listener = tokio::net::UnixListener::bind(&socket).with_context(|| format!("listening on {socket}"))?;
        if crate::vm::runner::order(id, &format!("migrate {socket} {options}{packing}"), Duration::from_secs(10)).await.is_err() {
            packing = "";
            crate::vm::runner::order(id, &format!("migrate {socket} {options}"), Duration::from_secs(10)).await?;
        }
        let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.context("the monitor did not come to send the machine")??;
        let _ = std::fs::remove_file(&socket);
        let (from_monitor, mut to_monitor) = stream.into_split();
        let up = {
            let request = http
                .post(format!("{at}/cluster/vms/{id}/conduit"))
                .header(SECRET_HEADER, &secret)
                .timeout(Duration::from_secs(4 * 3600))
                .body(reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::with_capacity(from_monitor, 1 << 20)));
            tokio::spawn(async move {
                let _ = request.send().await;
            })
        };
        let down = {
            let request = http.get(format!("{at}/cluster/vms/{id}/conduit")).header(SECRET_HEADER, &secret).timeout(Duration::from_secs(4 * 3600));
            tokio::spawn(async move {
                let Ok(answer) = request.send().await else { return };
                let mut back = answer.bytes_stream();
                while let Some(Ok(chunk)) = back.next().await {
                    if to_monitor.write_all(&chunk).await.is_err() {
                        break;
                    }
                }
                let _ = to_monitor.shutdown().await;
            })
        };
        Some((up, down))
    };
    // How a move is called off: the monitor finds nobody at the other
    // end and goes on with the machine. Through the APIs, by cutting the
    // two requests; straight, by telling the monitor to hang up.
    let cut = || match &conduit {
        Some((up, down)) => {
            up.abort();
            down.abort();
        }
        None => {
            let id = id.to_string();
            tokio::spawn(async move {
                let _ = crate::vm::runner::order(&id, "migrate-cut", Duration::from_secs(5)).await;
            });
        }
    };

    // Until the other monitor has the machine whole and says it is ready.
    // One caller waits for that word, and has it the moment it is said:
    // the machine is stopped by then, and every millisecond here is one
    // it is stopped. Another keeps looking, to see that the move moves.
    let mut word = {
        let id = id.to_string();
        tokio::spawn(async move {
            let said = crate::vm::runner::order(&id, "migrate-wait", Duration::from_secs(4 * 3600)).await?;
            serde_json::from_str::<Value>(&said).context("the monitor's account of the move cannot be read")
        })
    };
    let (mut last, mut last_change) = (Value::Null, std::time::Instant::now());
    let mut look = tokio::time::interval(Duration::from_millis(500));
    let ready = loop {
        let now = tokio::select! {
            said = &mut word => match said {
                Ok(Ok(now)) => now,
                Ok(Err(e)) => {
                    cut();
                    return Err(e.context("the monitor stopped answering in the middle of the move"));
                }
                Err(_) => {
                    cut();
                    bail!("the wait for the monitor was lost");
                }
            },
            _ = look.tick() => match move_status(id).await {
                Ok(now) => now,
                Err(e) => {
                    word.abort();
                    cut();
                    return Err(e.context("the monitor stopped answering in the middle of the move"));
                }
            },
        };
        match now["phase"].as_str() {
            Some("ready") => break now,
            Some("failed") => {
                word.abort();
                cut();
                bail!("{}", now["error"].as_str().unwrap_or("the monitor did not say why"));
            }
            _ => {}
        }
        // "seconds" moves by itself; the rest only when something does.
        let what = |v: &Value| (v["phase"].clone(), v["round"].clone(), v["sentMib"].clone(), v["pendingPages"].clone());
        if what(&now) != what(&last) {
            (last, last_change) = (now, std::time::Instant::now());
        } else if last_change.elapsed() >= QUIET_TOO_LONG {
            word.abort();
            cut();
            bail!("nothing has moved for {} s: the link to the other node is dead or far too slow", QUIET_TOO_LONG.as_secs());
        }
    };
    word.abort();
    // What it has open goes on at the other node: said now that nothing
    // of it can change, and without the stop waiting for it.
    crate::firewall::carry(http, at, id, state.ip.as_deref());

    // The machine is stopped, whole on both sides, and runs on neither.
    // The record changes hands, and only then is the other told to run.
    let seen_ready = std::time::Instant::now();
    if by_intent {
        // The record already says where it is going. An end of this
        // node's monitor from here on is one that was asked for.
        crate::monitor::on_purpose(id);
        let mut told = crate::vm::runner::order(id, "migrate-commit", Duration::from_secs(5)).await;
        for _ in 0..3 {
            if told.is_ok() {
                break;
            }
            // Was it heard? A monitor still waiting is told again; one
            // that has gone on, or is gone, heard.
            match move_status(id).await {
                Ok(now) if now["phase"] == json!("ready") => told = crate::vm::runner::order(id, "migrate-commit", Duration::from_secs(5)).await,
                Ok(now) if now["phase"] == json!("failed") => break,
                _ => told = Ok(String::new()),
            }
        }
        if let Err(e) = told {
            crate::monitor::started_by_hand(id);
            cut();
            return Err(e.context("the monitor could not be told to let the machine go"));
        }
        let told_us = seen_ready.elapsed().as_micros() as u64;
        // For the lab: this program ending here, with the other monitor
        // told to run and the record not yet saying whose the machine is.
        if std::fs::remove_file("/run/caiman-test-end-after-go").is_ok() {
            warn!("ending here, as the test file asked");
            std::process::exit(86);
        }
        let mut went = ready;
        for _ in 0..10 {
            match move_status(id).await {
                Ok(now) => {
                    let done = now["phase"] == json!("done");
                    went = now;
                    if done {
                        break;
                    }
                }
                Err(_) => break,
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // For the lab: this program ending here, with the machine running
        // on the other node and the record not yet saying so.
        if std::fs::remove_file("/run/caiman-test-end-after-done").is_ok() {
            warn!("ending here, as the test file asked");
            std::process::exit(86);
        }
        went["timeline"]["api"] = json!([["tell the monitor", told_us]]);
        went["timeline"]["before"] = json!([["note the move in the record", noted_us]]);
        return Ok(went);
    }
    let (old, new) = match give(cluster, key, target, state).await {
        Ok(pair) => pair,
        Err(e) => {
            let _ = crate::vm::runner::order(id, "migrate-abort", Duration::from_secs(5)).await;
            return Err(e);
        }
    };
    let record_us = seen_ready.elapsed().as_micros() as u64;
    // This node's monitor ends once it has handed the machine over: an
    // end that was asked for, not a machine that fell.
    crate::monitor::on_purpose(id);
    if let Err(e) = crate::vm::runner::order(id, "migrate-commit", Duration::from_secs(5)).await {
        crate::monitor::started_by_hand(id);
        // Not told to go: the machine is still this node's to run.
        let mut back = old;
        back.desired = Desired::Running;
        let undone = cluster.write(Command::Swap { key: key.to_string(), expect: Some(serde_json::to_value(&new)?), value: Some(serde_json::to_value(&back)?) }).await;
        let _ = crate::vm::runner::order(id, "migrate-abort", Duration::from_secs(5)).await;
        cut();
        if !undone.is_ok_and(|r| r.applied) {
            warn!("cluster: {id} stayed here and the record still gives it to another node");
        }
        return Err(e.context("the monitor could not be told to let the machine go"));
    }
    let told_us = seen_ready.elapsed().as_micros() as u64 - record_us;
    // How it went, while the monitor is still there to say.
    let mut went = ready;
    for _ in 0..10 {
        match move_status(id).await {
            Ok(now) => {
                let done = now["phase"] == json!("done");
                went = now;
                if done {
                    break;
                }
            }
            Err(_) => break,
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // This program's part of the stop: changing the record and saying so.
    went["timeline"]["api"] = json!([["change the record", record_us], ["tell the monitor", told_us]]);
    Ok(went)
}

#[cfg(test)]
mod carry_tests {
    use super::*;

    const CPUINFO: &str = "processor\t: 0\nmodel name\t: Intel(R) Xeon(R) E-2176G CPU @ 3.70GHz\nflags\t\t: fpu vme avx2 sse\n\nprocessor\t: 1\nmodel name\t: Other\nflags\t\t: fpu\n";

    #[test]
    fn the_processor_is_told_by_its_model_and_by_what_it_can_do() {
        let (model, signature) = cpu_of(CPUINFO);
        assert_eq!(model, "Intel(R) Xeon(R) E-2176G CPU @ 3.70GHz");
        // The same capabilities in another order are the same processor.
        assert_eq!(cpu_of(&CPUINFO.replace("fpu vme avx2 sse", "sse avx2 vme fpu")).1, signature);
        // One capability less is another.
        assert_ne!(cpu_of(&CPUINFO.replace(" avx2", "")).1, signature);
        assert_eq!(mem_available_mib("MemTotal:  8140000 kB\nMemAvailable:    5570000 kB\n"), 5439);
    }

    #[test]
    fn a_running_machine_only_goes_where_it_can_go_on() {
        let node = |cpu: &str, free: u64, format: u64| json!({ "cpu": cpu, "cpuModel": "Xeon", "memAvailableMib": free, "savedFormat": format });
        let mine = node("aa", 4000, 1);
        assert_eq!(unfit(&mine, &node("aa", 4000, 1), 1024, 300, "nodo-2"), None);
        assert!(unfit(&mine, &node("bb", 4000, 1), 1024, 0, "nodo-2").unwrap().contains("different processor"));
        assert!(unfit(&mine, &node("aa", 1100, 1), 1024, 0, "nodo-2").unwrap().contains("1100 MiB"));
        assert!(unfit(&mine, &node("aa", 4000, 2), 1024, 0, "nodo-2").unwrap().contains("another format"));
        assert!(unfit(&mine, &node("aa", 4000, 1), 1024, 5200, "nodo-2").unwrap().contains("5.2 s ahead of"));
        assert!(unfit(&mine, &node("aa", 4000, 1), 1024, -2500, "nodo-2").unwrap().contains("behind"));
        // A node from before this existed answers nothing of the kind.
        assert!(unfit(&mine, &json!({ "error": "not found" }), 1024, 0, "nodo-2").unwrap().contains("update it"));
    }

    #[test]
    fn what_watches_one_arrival_does_not_act_on_the_next() {
        let id = "vm-arrivals-test";
        let entry = |arrival| Waiting { arrival, to_monitor: None, from_monitor: None, late: None };
        waiting().lock().unwrap().insert(id.to_string(), entry(7));
        assert!(still_waiting_for(id, 7));
        // It landed, went away, and is arriving again.
        waiting().lock().unwrap().remove(id);
        assert!(!still_waiting_for(id, 7));
        waiting().lock().unwrap().insert(id.to_string(), entry(8));
        assert!(!still_waiting_for(id, 7), "the first arrival's watch must leave the second alone");
        assert!(still_waiting_for(id, 8));
        waiting().lock().unwrap().remove(id);
    }

    #[test]
    fn only_a_plain_identifier_names_a_file() {
        assert!(plain_id("vm-524ce1ca"));
        for bad in ["", "vm-", "../etc", "vm-../../x", "vm-a/b", "other-1"] {
            assert!(!plain_id(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn what_comes_is_counted_and_summed_and_a_bad_name_writes_nothing() {
        assert!(receive_saved("vm-../../tmp/x", axum::body::Body::from("abc")).await.is_err());
        let id = format!("vm-test{}", std::process::id());
        // Only where this test may write: on a machine without the state
        // directory there is nothing to check.
        if std::fs::create_dir_all(VmState::dir(&id)).is_err() {
            return;
        }
        let came = receive_saved(&id, axum::body::Body::from(vec![5u8; 100_000])).await.unwrap();
        assert_eq!(came["bytes"], 100_000);
        assert_eq!(came["sha256"].as_str().unwrap(), hex(ring::digest::digest(&ring::digest::SHA256, &vec![5u8; 100_000]).as_ref()));
        assert_eq!(std::fs::metadata(arriving_path(&id)).unwrap().len(), 100_000);
        discard_saved(&id).await;
        assert!(!VmState::dir(&id).exists());
    }
}
