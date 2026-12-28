//! What the internal networks carry between nodes, encrypted.
//!
//! The tunnels of the internal networks (overlay.rs, inner.rs) cross the
//! cluster's network as the machines sent it. With this turned on for the
//! cluster, each node has a WireGuard interface, `ciwg0`, with the other
//! nodes as its peers, and one rule of routing: a packet of the tunnels
//! (UDP to their port) bound for a node that takes it encrypted goes
//! through that interface. Nothing of the tunnels themselves changes: same
//! addresses, same far ends, same size of frames. A packet that no longer
//! fits once encrypted leaves in two pieces and is put together by the
//! node that receives it.
//!
//! Turning it on or off cuts nothing, because no two nodes have to change
//! in the same instant. Each says in the cluster's record what it does:
//!
//! - `hears`: the nodes it has as peers. Another node sends to it
//!   encrypted only once it is among them.
//! - `sends`: the nodes it sends to encrypted. Once a node says it sends
//!   so to this one, this one takes nothing of the tunnels from it in the
//!   clear (`strict`).
//! - Turned off, a node first takes both again, and the others stop
//!   encrypting towards it only once it says so.
//!
//! Each node makes its own pair of keys. The private one never leaves the
//! node; the public one is in the record. A node that cannot encrypt (no
//! WireGuard in its kernel, no `wg`) while the cluster asks for it is shut
//! out of the tunnels by the others: nothing is sent to it and nothing is
//! taken from it.
//!
//! Not encrypted by this: the site's networks, a machine being moved,
//! storage, and what leaves a node for the outside.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use caiman_cluster::types::Command;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::overlay::{exists, run_it};

pub const LINK: &str = "ciwg0";
const SETTING: &str = "cluster/encryption";
const TABLE: &str = "7701";
const NOT_YET: &str = "this node's own address is not among the members'";
/// The place among the rules of the one for the way back.
const BACK: &str = "7702";
const CHAIN: &str = "CAIMAN-CRYPT";
/// The port of the tunnels, whose packets are the ones encrypted.
const TUNNELS: &str = "4789";
/// What encrypting adds to a packet.
const WRAPPING: u32 = 60;
const EVERY: Duration = Duration::from_secs(5);

fn port() -> String {
    std::env::var("CAIMAN_CRYPT_PORT").ok().filter(|p| p.parse::<u16>().is_ok()).unwrap_or_else(|| "51820".into())
}

fn dir() -> String {
    std::env::var("CAIMAN_CRYPT_DIR").unwrap_or_else(|_| "/var/lib/caiman/crypt".into())
}

/// The kind of interface made. Anything but the real one is for trying
/// the rest out on a kernel without it.
fn kind() -> String {
    std::env::var("CAIMAN_CRYPT_LINK_TYPE").unwrap_or_else(|_| "wireguard".into())
}

pub fn key(node: u64) -> String {
    format!("node/{node}/crypt")
}

/// What a node says of itself in the record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Said {
    pub can: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default)]
    pub hears: BTreeSet<Ipv4Addr>,
    #[serde(default)]
    pub sends: BTreeSet<Ipv4Addr>,
    #[serde(default)]
    pub strict: BTreeSet<Ipv4Addr>,
}

/// Another node, and what it last said.
#[derive(Clone, Debug)]
pub struct Peer {
    pub address: Ipv4Addr,
    pub said: Option<Said>,
}

impl Peer {
    fn key(&self) -> Option<&str> {
        self.said.as_ref().filter(|s| s.can).and_then(|s| s.key.as_deref())
    }
}

/// What this node should have, given what the cluster asks and what the
/// others say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// Whether the interface is there at all.
    pub link: bool,
    /// The peers of the interface: address and public key.
    pub peers: BTreeMap<Ipv4Addr, String>,
    /// To whom the tunnels' packets go encrypted.
    pub sends: BTreeSet<Ipv4Addr>,
    /// From whom nothing of the tunnels is taken in the clear.
    pub strict: BTreeSet<Ipv4Addr>,
    /// With whom the tunnels are closed both ways: they cannot encrypt and
    /// the cluster asks for it.
    pub shut_out: BTreeSet<Ipv4Addr>,
}

/// `want`: the cluster asks for encryption. `can`: this node is able.
/// `sending`: to whom this node sends encrypted right now.
pub fn plan(want: bool, me: Ipv4Addr, can: bool, peers: &[Peer], sending: &BTreeSet<Ipv4Addr>) -> Plan {
    let mut plan = Plan::default();
    if !can {
        return plan; // the others shut this node out, if it is asked for
    }
    let says = |p: &Peer, what: fn(&Said) -> &BTreeSet<Ipv4Addr>| p.said.as_ref().is_some_and(|s| what(s).contains(&me));
    for p in peers {
        let Some(key) = p.key() else {
            if want {
                plan.shut_out.insert(p.address);
            }
            continue;
        };
        // Turned off, a node goes on encrypting towards one that still
        // takes nothing else from it, until that one says otherwise.
        let still_owed = sending.contains(&p.address) && says(p, |s| &s.strict);
        let sends = says(p, |s| &s.hears) && (want || still_owed);
        let needed = want || sends || says(p, |s| &s.sends);
        if needed {
            plan.peers.insert(p.address, key.to_string());
        }
        if sends {
            plan.sends.insert(p.address);
        }
        if want && says(p, |s| &s.sends) {
            plan.strict.insert(p.address);
        }
    }
    plan.link = want || !plan.peers.is_empty();
    plan
}

/// What the tunnels' port takes, as overlay.rs needs to know it.
static GATE: Mutex<(BTreeSet<Ipv4Addr>, BTreeSet<Ipv4Addr>)> = Mutex::new((BTreeSet::new(), BTreeSet::new()));

/// From whom the tunnels' port takes packets only through the encrypted
/// interface, and from whom it takes none.
pub fn gate() -> (BTreeSet<Ipv4Addr>, BTreeSet<Ipv4Addr>) {
    GATE.lock().map(|g| g.clone()).unwrap_or_default()
}

// ---- this node's keys ---------------------------------------------------------------------

async fn piped(program: &str, args: &[&str], input: &str) -> Result<String, String> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("running {program}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).await.map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn private_file() -> String {
    format!("{}/private", dir())
}

/// This node's public key, making the pair the first time. The private
/// one stays in a file only root reads.
async fn public_key() -> Result<String, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = private_file();
    if !std::path::Path::new(&file).exists() {
        std::fs::create_dir_all(dir()).map_err(|e| format!("making {}: {e}", dir()))?;
        let _ = std::fs::set_permissions(dir(), std::fs::Permissions::from_mode(0o700));
        let private = run_it("wg", &["genkey"]).await?;
        let mut made = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file).map_err(|e| format!("writing {file}: {e}"))?;
        std::io::Write::write_all(&mut made, private.as_bytes()).map_err(|e| format!("writing {file}: {e}"))?;
        info!("crypt: made this node's pair of keys");
    }
    let private = std::fs::read_to_string(&file).map_err(|e| format!("reading {file}: {e}"))?;
    piped("wg", &["pubkey"], &private).await
}

/// Whether this node can encrypt, and its public key if so.
async fn able() -> Result<String, String> {
    if run_it("wg", &["--version"]).await.is_err() {
        return Err("the tool wg is not installed (package wireguard-tools)".into());
    }
    if !exists(LINK) && kind() == "wireguard" && !std::path::Path::new("/sys/module/wireguard").exists() && run_it("modprobe", &["wireguard"]).await.is_err() {
        return Err("its kernel has no WireGuard".into());
    }
    public_key().await
}

// ---- the interface -------------------------------------------------------------------------

/// The size of the interface: what the tunnels send today has to go in
/// whole, and more if the network of the nodes carries more.
fn size_for(uplink: u32) -> u32 {
    uplink.saturating_sub(WRAPPING).max(1500)
}

/// The size of frames of the interface this node reaches `other` through.
async fn uplink_size(other: Ipv4Addr) -> u32 {
    let got = run_it("ip", &["-j", "route", "get", &other.to_string()]).await.unwrap_or_default();
    let got: Value = serde_json::from_str(&got).unwrap_or_default();
    got[0]["dev"].as_str().and_then(|dev| std::fs::read_to_string(format!("/sys/class/net/{dev}/mtu")).ok()).and_then(|m| m.trim().parse().ok()).unwrap_or(1500)
}

async fn link_up(size: u32) -> Result<(), String> {
    if !exists(LINK) {
        run_it("ip", &["link", "add", LINK, "type", &kind()]).await?;
        info!("crypt: made the interface {LINK}");
    }
    run_it("wg", &["set", LINK, "listen-port", &port(), "private-key", &private_file()]).await?;
    let size = size.to_string();
    if std::fs::read_to_string(format!("/sys/class/net/{LINK}/mtu")).ok().as_deref().map(str::trim) != Some(&size) {
        run_it("ip", &["link", "set", LINK, "mtu", &size]).await?;
    }
    // What comes out of it carries the other node's own address, which
    // this node otherwise reaches another way. The kernel drops that on an
    // interface with no address of its own whenever the check of the way
    // back is on for it, the loose one too (seen in the lab: nothing of
    // the tunnels got through). So the check is off here; what may come in
    // is already held to each peer's one address by WireGuard itself.
    let _ = std::fs::write(format!("/proc/sys/net/ipv4/conf/{LINK}/rp_filter"), "0");
    run_it("ip", &["link", "set", LINK, "up"]).await.map(|_| ())
}

/// The peers the interface has: public key to address, from `wg show
/// ciwg0 dump` (its first line is the interface itself).
fn peers_in(dump: &str) -> BTreeMap<String, Option<Ipv4Addr>> {
    dump.lines()
        .skip(1)
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let key = fields.next()?.to_string();
            let endpoint = fields.nth(1)?;
            let allowed = fields.next()?;
            let address: Option<Ipv4Addr> = allowed.strip_suffix("/32").and_then(|a| a.parse().ok());
            // A peer whose endpoint is not its address is set again.
            let same = address.is_some_and(|a| endpoint == format!("{a}:{}", port()));
            Some((key, address.filter(|_| same)))
        })
        .collect()
}

async fn peers_are(wanted: &BTreeMap<Ipv4Addr, String>) -> Result<(), String> {
    let have = peers_in(&run_it("wg", &["show", LINK, "dump"]).await?);
    for (key, _) in have.iter().filter(|(key, _)| !wanted.values().any(|k| k == *key)) {
        run_it("wg", &["set", LINK, "peer", key, "remove"]).await?;
        info!("crypt: a node is no longer a peer of {LINK}");
    }
    for (address, key) in wanted {
        if have.get(key) != Some(&Some(*address)) {
            run_it("wg", &["set", LINK, "peer", key, "allowed-ips", &format!("{address}/32"), "endpoint", &format!("{address}:{}", port())]).await?;
            info!("crypt: {address} is a peer of {LINK}");
        }
    }
    Ok(())
}

/// The interface's own port, open to the members.
async fn port_is_for(members: &BTreeSet<Ipv4Addr>) -> Result<(), String> {
    let mut lines: Vec<String> = members.iter().map(|m| format!("-s {m}/32 -j ACCEPT")).collect();
    lines.push("-j DROP".into());
    crate::overlay::chain_is(CHAIN, &port(), &lines).await
}

// ---- which way the tunnels' packets go ----------------------------------------------------

/// What the table has: address to whether it is closed.
fn routes_in(shown: &Value) -> BTreeMap<Ipv4Addr, bool> {
    shown
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["dst"].as_str()?.parse().ok()?, r["type"].as_str() == Some("blackhole"))))
        .collect()
}

async fn ways_are(sends: &BTreeSet<Ipv4Addr>, shut_out: &BTreeSet<Ipv4Addr>) -> Result<(), String> {
    let shown = run_it("ip", &["-j", "route", "show", "table", TABLE]).await.unwrap_or_default(); // no such table yet: empty
    let have = routes_in(&serde_json::from_str(&shown).unwrap_or_default());
    let mut wanted: BTreeMap<Ipv4Addr, bool> = sends.iter().map(|a| (*a, false)).collect();
    wanted.extend(shut_out.iter().map(|a| (*a, true)));
    if !wanted.is_empty() {
        let rules = run_it("ip", &["rule", "show", "pref", TABLE]).await.unwrap_or_default();
        if !rules.contains(&format!("lookup {TABLE}")) {
            run_it("ip", &["rule", "add", "pref", TABLE, "ipproto", "udp", "dport", TUNNELS, "lookup", TABLE]).await?;
        }
        // The way back of what a tunnel receives, as the kernel asks for it
        // (ports turned round): the same interface, so a node that checks
        // the way back strictly everywhere does not drop it either.
        let back = run_it("ip", &["rule", "show", "pref", BACK]).await.unwrap_or_default();
        if !back.contains(&format!("lookup {TABLE}")) {
            run_it("ip", &["rule", "add", "pref", BACK, "ipproto", "udp", "sport", TUNNELS, "lookup", TABLE]).await?;
        }
    }
    for (address, closed) in &wanted {
        if have.get(address) != Some(closed) {
            let to = format!("{address}/32");
            if *closed {
                run_it("ip", &["route", "replace", "blackhole", &to, "table", TABLE]).await?;
                info!("crypt: the tunnels are closed with {address}, which cannot encrypt");
            } else {
                run_it("ip", &["route", "replace", &to, "dev", LINK, "table", TABLE]).await?;
                info!("crypt: what the tunnels send to {address} goes encrypted");
            }
        }
    }
    for address in have.keys().filter(|a| !wanted.contains_key(a)) {
        run_it("ip", &["route", "del", &format!("{address}/32"), "table", TABLE]).await?;
        info!("crypt: what the tunnels send to {address} goes as it did before");
    }
    if wanted.is_empty() && !have.is_empty() {
        let _ = run_it("ip", &["rule", "del", "pref", TABLE]).await;
        let _ = run_it("ip", &["rule", "del", "pref", BACK]).await;
    }
    Ok(())
}

async fn take_down() {
    let _ = ways_are(&BTreeSet::new(), &BTreeSet::new()).await;
    let _ = run_it("ip", &["rule", "del", "pref", TABLE]).await;
    let _ = run_it("ip", &["rule", "del", "pref", BACK]).await;
    if exists(LINK) {
        let _ = run_it("ip", &["link", "del", LINK]).await;
        info!("crypt: removed the interface {LINK}");
    }
    crate::overlay::chain_gone(CHAIN, &port()).await;
}

// ---- the round -------------------------------------------------------------------------------

/// Whether the cluster asks for encryption.
pub async fn wanted(cluster: &caiman_cluster::Cluster) -> bool {
    cluster.get(SETTING).await.is_some_and(|v| v["on"] == true)
}

async fn said_by(cluster: &caiman_cluster::Cluster, node: u64) -> Option<Said> {
    cluster.get(&key(node)).await.and_then(|v| serde_json::from_value(v).ok())
}

/// One round: what this node has is made what [`plan`] says, in the order
/// that cuts nothing, and what it says of itself follows.
async fn round(cluster: &caiman_cluster::Cluster, sending: &mut BTreeSet<Ipv4Addr>) -> Result<Said, String> {
    let status = cluster.status();
    let Some((mine, others)) = crate::overlay::ends(&status.members, cluster.id()) else {
        return Err(NOT_YET.into());
    };
    let want = wanted(cluster).await;
    let mut peers = Vec::new();
    for member in status.members.iter().filter(|m| m.id != cluster.id()) {
        if let Some(address) = crate::overlay::address_of(&member.addr).filter(|a| *a != mine) {
            peers.push(Peer { address, said: said_by(cluster, member.id).await });
        }
    }
    let (can, key, why) = match able().await {
        Ok(key) => (true, Some(key), None),
        Err(why) => (false, None, Some(why)),
    };
    let plan = plan(want, mine, can, &peers, sending);
    if plan.link {
        let size = match others.iter().next() {
            Some(other) => size_for(uplink_size(*other).await),
            None => 1500,
        };
        link_up(size).await?;
        port_is_for(&others).await?;
        peers_are(&plan.peers).await?;
    }
    ways_are(&plan.sends, &plan.shut_out).await?;
    *sending = plan.sends.clone();
    if let Ok(mut gate) = GATE.lock() {
        *gate = (plan.strict.clone(), plan.shut_out.clone());
    }
    // The port follows now, not at the tunnels' next round: a node that
    // reads that this one takes both again may stop encrypting at once.
    if crate::overlay::on() {
        crate::overlay::port_is_for(&others).await?;
    }
    if !plan.link && exists(LINK) {
        take_down().await;
    }
    Ok(Said { can, why, key, hears: plan.peers.keys().copied().collect(), sends: plan.sends, strict: plan.strict })
}

/// Runs for the life of the API.
pub async fn run() {
    let mut last: Option<Said> = None;
    let mut sending = BTreeSet::new();
    let mut may_be_up = true;
    let mut told: Option<String> = None;
    loop {
        let cluster = if crate::overlay::on() { crate::cluster::current().await } else { None };
        let Some(cluster) = cluster else {
            if may_be_up {
                take_down().await;
                may_be_up = false;
            }
            tokio::time::sleep(EVERY).await;
            continue;
        };
        may_be_up = true;
        let want = wanted(&cluster).await;
        match round(&cluster, &mut sending).await {
            Ok(said) => {
                let now = match (want, said.can) {
                    (true, false) => Some(format!("This node cannot encrypt what the internal networks carry between nodes, and the cluster asks for it: {}. The other nodes have closed the tunnels with it.", said.why.as_deref().unwrap_or("?"))),
                    _ => None,
                };
                if now != told {
                    if let Some(text) = &now {
                        note(Level::Error, None, text.clone());
                    }
                    told = now;
                }
                if last.as_ref().map(|l| &l.sends) != Some(&said.sends) && (!said.sends.is_empty() || last.as_ref().is_some_and(|l| !l.sends.is_empty())) {
                    match said.sends.len() {
                        0 => note(Level::Info, None, "What the internal networks carry to the other nodes leaves this one in the clear again.".to_string()),
                        n => note(Level::Info, None, format!("What the internal networks carry leaves this node encrypted towards {n} of the other nodes.")),
                    }
                }
                if cluster.status().has_quorum && last.as_ref() != Some(&said) {
                    if let Ok(value) = serde_json::to_value(&said) {
                        if cluster.write(Command::Put { key: key(cluster.id()), value }).await.is_ok() {
                            last = Some(said);
                        }
                    }
                }
            }
            // Seen once on every start, before the members are read: not worth a warning.
            Err(why) if why == NOT_YET => tracing::debug!("crypt: {why}"),
            Err(why) => warn!("crypt: {why}"),
        }
        tokio::time::sleep(EVERY).await;
    }
}

// ---- asked from outside ----------------------------------------------------------------------

/// How one node stands, in a word.
fn state_of(want: bool, said: Option<&Said>, others: &BTreeSet<Ipv4Addr>) -> &'static str {
    match said {
        None => "unknown",
        Some(s) if !s.can => "cannot",
        Some(s) if want && others.is_subset(&s.sends) && others.is_subset(&s.strict) => "encrypted",
        Some(s) if !want && s.sends.is_empty() && s.hears.is_empty() => "clear",
        Some(_) => "changing",
    }
}

/// `asked`: what was just asked for, which this node may not have read
/// back yet.
async fn described(cluster: &caiman_cluster::Cluster, asked: Option<bool>) -> Value {
    let want = match asked {
        Some(asked) => asked,
        None => wanted(cluster).await,
    };
    let members = cluster.status().members;
    let mut all = Vec::new();
    for member in &members {
        all.push((member.id, crate::overlay::address_of(&member.addr), said_by(cluster, member.id).await));
    }
    let able: BTreeSet<Ipv4Addr> = all.iter().filter(|(_, _, said)| said.as_ref().is_some_and(|s| s.can)).filter_map(|(_, a, _)| *a).collect();
    let mut nodes = Vec::new();
    let mut whole = want;
    for (id, address, said) in &all {
        let others: BTreeSet<Ipv4Addr> = able.iter().filter(|a| Some(**a) != *address).copied().collect();
        let state = state_of(want, said.as_ref(), &others);
        whole &= state == "encrypted";
        nodes.push(json!({
            "id": id,
            "name": crate::timing::name_of(cluster, *id).await,
            "address": address,
            "state": state,
            "why": said.as_ref().and_then(|s| s.why.clone()),
            "sends": said.as_ref().map(|s| s.sends.clone()).unwrap_or_default(),
            "strict": said.as_ref().map(|s| s.strict.clone()).unwrap_or_default(),
        }));
    }
    json!({ "clustered": true, "on": want, "whole": whole, "port": port().parse::<u16>().unwrap_or(51820), "nodes": nodes })
}

/// Whether everything the internal networks carry between nodes goes
/// encrypted right now.
pub async fn whole(cluster: &caiman_cluster::Cluster) -> bool {
    described(cluster, None).await["whole"] == true
}

/// The members that cannot encrypt while the cluster asks for it: the
/// others have closed the tunnels with them, so no machine of an internal
/// network with a name is put there.
pub async fn shut_out(cluster: &caiman_cluster::Cluster) -> BTreeSet<u64> {
    let mut ids = BTreeSet::new();
    if wanted(cluster).await {
        for member in cluster.status().members {
            if !said_by(cluster, member.id).await.is_some_and(|s| s.can && s.key.is_some()) {
                ids.insert(member.id);
            }
        }
    }
    ids
}

/// `GET /api/cluster/encryption`
pub async fn get() -> Json<Value> {
    match crate::cluster::current().await {
        Some(cluster) => Json(described(&cluster, None).await),
        None => Json(json!({ "clustered": false })),
    }
}

#[derive(Deserialize)]
pub struct Ask {
    on: bool,
}

fn failed(status: StatusCode, error: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({ "error": error.into() }))).into_response()
}

/// The nodes that keep the cluster from turning it on, in words.
fn in_the_way(nodes: &[(String, Option<Said>)]) -> Vec<String> {
    nodes
        .iter()
        .filter_map(|(name, said)| match said {
            None => Some(format!("{name} runs a version of Caimanos from before this, or has not said yet whether it can")),
            Some(s) if !s.can => Some(format!("{name} cannot: {}", s.why.as_deref().unwrap_or("it does not say why"))),
            Some(_) => None,
        })
        .collect()
}

/// `PUT /api/cluster/encryption`: on or off, for the whole cluster.
pub async fn put(Json(ask): Json<Ask>) -> axum::response::Response {
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::BAD_REQUEST, "this node is in no cluster; there is nothing between nodes to encrypt");
    };
    if !crate::overlay::on() {
        return failed(StatusCode::BAD_REQUEST, "this node does not join its machines' network to the other nodes', so there is nothing to encrypt");
    }
    let was = wanted(&cluster).await;
    if ask.on && !was {
        let mut nodes = Vec::new();
        for member in cluster.status().members {
            nodes.push((crate::timing::name_of(&cluster, member.id).await, said_by(&cluster, member.id).await));
        }
        let against = in_the_way(&nodes);
        if !against.is_empty() {
            return failed(StatusCode::CONFLICT, format!("every node has to be able to encrypt before it is turned on: {}", against.join("; ")));
        }
    }
    if ask.on != was {
        if let Err(e) = cluster.write(Command::Put { key: SETTING.into(), value: json!({ "on": ask.on }) }).await {
            return failed(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"));
        }
        note(Level::Info, None, if ask.on { "An administrator turned on encryption of what the internal networks carry between nodes." } else { "An administrator turned off encryption of what the internal networks carry between nodes." }.to_string());
    }
    Json(described(&cluster, Some(ask.on)).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(n: u8) -> Ipv4Addr {
        Ipv4Addr::new(10, 0, 0, n)
    }

    fn set(of: &[u8]) -> BTreeSet<Ipv4Addr> {
        of.iter().map(|n| a(*n)).collect()
    }

    fn peer(n: u8, hears: &[u8], sends: &[u8], strict: &[u8]) -> Peer {
        Peer { address: a(n), said: Some(Said { can: true, why: None, key: Some(format!("key{n}")), hears: set(hears), sends: set(sends), strict: set(strict) }) }
    }

    #[test]
    fn off_and_quiet_there_is_nothing() {
        let plan = plan(false, a(1), true, &[peer(2, &[], &[], &[])], &set(&[]));
        assert_eq!(plan, Plan::default());
    }

    #[test]
    fn turned_on_a_node_first_listens_and_sends_only_to_who_hears_it() {
        // Nobody has this node as a peer yet: it sets them up and waits.
        let plan1 = plan(true, a(1), true, &[peer(2, &[], &[], &[]), peer(3, &[], &[], &[])], &set(&[]));
        assert!(plan1.link);
        assert_eq!(plan1.peers.keys().copied().collect::<BTreeSet<_>>(), set(&[2, 3]));
        assert!(plan1.sends.is_empty() && plan1.strict.is_empty());
        // Node 2 has it now, node 3 not yet.
        let plan2 = plan(true, a(1), true, &[peer(2, &[1], &[], &[]), peer(3, &[], &[], &[])], &set(&[]));
        assert_eq!(plan2.sends, set(&[2]));
        assert!(plan2.strict.is_empty());
    }

    #[test]
    fn nothing_in_the_clear_is_taken_from_a_node_once_it_says_it_encrypts() {
        let plan = plan(true, a(1), true, &[peer(2, &[1], &[1], &[]), peer(3, &[1], &[], &[])], &set(&[2, 3]));
        assert_eq!(plan.strict, set(&[2]));
        assert_eq!(plan.sends, set(&[2, 3]));
    }

    #[test]
    fn turned_off_a_node_takes_both_at_once_and_goes_on_encrypting_while_the_other_is_strict() {
        // Node 2 has not read yet that it is off: still strict with us.
        let plan1 = plan(false, a(1), true, &[peer(2, &[1], &[1], &[1])], &set(&[2]));
        assert!(plan1.strict.is_empty(), "takes both again at once");
        assert_eq!(plan1.sends, set(&[2]), "but does not send in the clear to one that would drop it");
        assert!(plan1.link);
        // Node 2 says it takes both: now in the clear. It still encrypts
        // towards us, so the interface stays to hear it.
        let plan2 = plan(false, a(1), true, &[peer(2, &[1], &[1], &[])], &set(&[2]));
        assert!(plan2.sends.is_empty());
        assert!(plan2.link);
        // And when it stops too, everything goes.
        let plan3 = plan(false, a(1), true, &[peer(2, &[1], &[], &[])], &set(&[]));
        assert_eq!(plan3, Plan::default());
    }

    #[test]
    fn a_node_that_cannot_is_shut_out_only_while_it_is_asked_for() {
        let dumb = Peer { address: a(3), said: Some(Said { can: false, why: Some("no wg".into()), ..Said::default() }) };
        let old = Peer { address: a(4), said: None };
        let on = plan(true, a(1), true, &[peer(2, &[1], &[], &[]), dumb.clone(), old.clone()], &set(&[]));
        assert_eq!(on.shut_out, set(&[3, 4]));
        assert_eq!(on.sends, set(&[2]));
        let off = plan(false, a(1), true, &[dumb, old], &set(&[]));
        assert_eq!(off, Plan::default());
    }

    #[test]
    fn a_node_that_cannot_does_nothing_itself() {
        assert_eq!(plan(true, a(1), false, &[peer(2, &[1], &[1], &[])], &set(&[])), Plan::default());
    }

    #[test]
    fn the_peers_of_the_interface_are_read_from_its_dump() {
        std::env::remove_var("CAIMAN_CRYPT_PORT");
        let dump = "priv\tpub\t51820\toff\nkeyA\t(none)\t10.0.0.2:51820\t10.0.0.2/32\t0\t0\t0\toff\nkeyB\t(none)\t10.0.0.9:51820\t10.0.0.3/32\t0\t0\t0\toff\nkeyC\t(none)\t(none)\t(none)\t0\t0\t0\toff\n";
        let peers = peers_in(dump);
        assert_eq!(peers.get("keyA"), Some(&Some(a(2))));
        assert_eq!(peers.get("keyB"), Some(&None), "its endpoint is not its address: set again");
        assert_eq!(peers.get("keyC"), Some(&None));
    }

    #[test]
    fn the_table_is_read_as_ip_shows_it() {
        let shown = json!([{ "dst": "10.0.0.2", "dev": "ciwg0", "scope": "link" }, { "type": "blackhole", "dst": "10.0.0.3" }]);
        assert_eq!(routes_in(&shown), BTreeMap::from([(a(2), false), (a(3), true)]));
    }

    #[test]
    fn the_interface_takes_what_the_tunnels_send_whole() {
        assert_eq!(size_for(1500), 1500, "the encrypted packet leaves in two pieces");
        assert_eq!(size_for(9000), 8940);
        assert_eq!(size_for(1580), 1520);
    }

    #[test]
    fn states_in_a_word() {
        let others = set(&[2, 3]);
        let full = Said { can: true, why: None, key: Some("k".into()), hears: set(&[2, 3]), sends: set(&[2, 3]), strict: set(&[2, 3]) };
        assert_eq!(state_of(true, Some(&full), &others), "encrypted");
        assert_eq!(state_of(false, Some(&full), &others), "changing");
        assert_eq!(state_of(true, Some(&Said { strict: set(&[2]), ..full.clone() }), &others), "changing");
        assert_eq!(state_of(false, Some(&Said { can: true, key: Some("k".into()), ..Said::default() }), &others), "clear");
        assert_eq!(state_of(true, Some(&Said::default()), &others), "cannot");
        assert_eq!(state_of(true, None, &others), "unknown");
    }

    #[test]
    fn what_keeps_it_from_being_turned_on_is_said() {
        let nodes = vec![("a".to_string(), Some(Said { can: true, ..Said::default() })), ("b".to_string(), None), ("c".to_string(), Some(Said { can: false, why: Some("its kernel has no WireGuard".into()), ..Said::default() }))];
        let against = in_the_way(&nodes);
        assert_eq!(against.len(), 2);
        assert!(against[0].starts_with("b runs a version") && against[1] == "c cannot: its kernel has no WireGuard");
    }
}
