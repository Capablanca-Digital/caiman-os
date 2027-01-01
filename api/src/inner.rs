//! Internal networks with a name.
//!
//! The machines' own network (overlay.rs) is one for the whole cluster. An
//! internal network with a name is another like it, made on purpose: its
//! own range, its own bridge on each node and its own tunnel between them,
//! with the same gateway on every node. A machine keeps its address
//! wherever it is moved or recovered, as on the machines' own network.
//!
//! What sets these apart:
//!
//! - A node makes a network's bridge, tunnel and DHCP when it has a machine
//!   of it, and takes them away when it has none left. A cluster with many
//!   networks does not carry every one of them on every node.
//! - Nothing passes between two internal networks, nor between one and the
//!   machines' own. The node holds the gateway of all of them and would
//!   route between them by itself: rules of this node's forbid it. If those
//!   rules cannot be loaded, no machine is put on the network.
//! - A network may have no way out: its machines then reach each other and
//!   nothing else, the node included.
//!
//! The bridge of the network numbered N is `cibrN` and its tunnel `civxN`.
//! Neither name starts with `caim`: that is how a machine's own card is
//! told from everything else on a node.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::time::Duration;

use caiman_cluster::types::Command;
use serde_json::json;
use tracing::{info, warn};

use crate::networks::{Internal, Network};
use crate::overlay::{exists, run_it};
use crate::vm::state::VmState;

/// The first number given to a network's tunnel. The machines' own is 77.
pub const FIRST_VNI: u32 = 1000;
/// How many internal networks a cluster has at most. Each costs a node
/// that carries it a bridge, a tunnel and a DHCP listener.
pub const MOST: usize = 200;
const TABLE: &str = "caiman-inner";
const EVERY: Duration = Duration::from_secs(5);

pub fn bridge_of(vni: u32) -> String {
    format!("cibr{vni}")
}

fn tunnel_of(vni: u32) -> String {
    format!("civx{vni}")
}

/// Where a node says that it knows what an internal network is.
pub fn key(node: u64) -> String {
    format!("node/{node}/inner")
}

fn vni_key(vni: u32) -> String {
    format!("inner/vni/{vni}")
}

/// The size of frames a machine of an internal network is told: what fits
/// in the tunnel. Told also on a node that is alone, which may be in a
/// cluster tomorrow with the machine still running.
pub fn guest_mtu() -> Option<u16> {
    Some(crate::overlay::GUEST_MTU)
}

/// A network's range as numbers: its first address and how many bits.
pub fn range(network: &Network) -> Option<(u32, u8)> {
    let (addr, len) = network.cidr.as_deref()?.split_once('/')?;
    Some((u32::from(addr.parse::<Ipv4Addr>().ok()?), len.parse().ok()?))
}

fn last_of((base, len): (u32, u8)) -> u32 {
    base | (u32::MAX >> len)
}

fn overlap(a: (u32, u8), b: (u32, u8)) -> bool {
    a.0 <= last_of(b) && b.0 <= last_of(a)
}

fn text((base, len): (u32, u8)) -> String {
    format!("{}/{len}", Ipv4Addr::from(base))
}

/// The gateway: the one the network says, or the first address of its range.
fn gateway(network: &Network) -> Option<Ipv4Addr> {
    network.gateway.as_deref().and_then(|g| g.parse().ok()).or_else(|| range(network).map(|(base, _)| Ipv4Addr::from(base + 1)))
}

// ---- making one ---------------------------------------------------------------------------

/// What is wrong with the range asked for a new internal network, given
/// the ranges that are taken already (each with whose it is).
pub fn range_refused(asked: (u32, u8), taken: &[((u32, u8), String)]) -> Option<String> {
    if !(16..=28).contains(&asked.1) {
        return Some(format!("an internal network's range is from /16 to /28, not /{}", asked.1));
    }
    let [a, b, ..] = Ipv4Addr::from(asked.0).octets();
    let private = a == 10 || (a == 172 && (16..32).contains(&b)) || (a == 192 && b == 168);
    if !private {
        return Some(format!("{} is not a private range (10.x, 172.16 to 172.31, 192.168.x): machines of an internal network could not reach whoever has those addresses for real", text(asked)));
    }
    taken.iter().find(|(range, _)| overlap(asked, *range)).map(|(range, whose)| format!("{} runs into {}, which is {whose}", text(asked), text(*range)))
}

/// A /24 nothing else has, for a network made without saying its range.
pub fn free_range(taken: &[((u32, u8), String)]) -> Option<(u32, u8)> {
    (110..=250u32).map(|n| (u32::from(Ipv4Addr::new(10, n as u8, 0, 0)), 24)).find(|r| !taken.iter().any(|(t, _)| overlap(*r, *t)))
}

fn parse_range(text: &str) -> Option<(u32, u8)> {
    let (addr, len) = text.trim().split_once('/')?;
    let len: u8 = len.parse().ok().filter(|l| (1..=32).contains(l))?;
    let addr = u32::from(addr.parse::<Ipv4Addr>().ok()?);
    Some((addr & !(u32::MAX.checked_shr(len as u32).unwrap_or(0)), len))
}

/// Every range an internal network must keep clear of: the other internal
/// networks, the machines' own, the networks of the site that say theirs,
/// and the networks the nodes themselves are on.
pub async fn taken(all: &[Network]) -> Vec<((u32, u8), String)> {
    let mut out = Vec::new();
    if let Some(own) = parse_range(&crate::vmnet::cidr()) {
        out.push((own, "the machines' own network (default)".to_string()));
    }
    for network in all {
        if let Some(r) = network.cidr.as_deref().and_then(parse_range) {
            out.push((r, format!("the network {}", network.name)));
        }
    }
    out.extend(of_the_nodes().await);
    out
}

/// The networks the nodes themselves are on, each with who is on it.
pub async fn of_the_nodes() -> Vec<((u32, u8), String)> {
    let mut out = Vec::new();
    let mut nodes = vec![("this node".to_string(), json!(crate::uplink::here().await))];
    if let Some(cluster) = crate::cluster::current().await {
        for member in cluster.status().members.into_iter().filter(|m| m.id != cluster.id()) {
            if let Some(said) = cluster.get(&format!("node/{}/wiring", member.id)).await {
                nodes.push((crate::timing::name_of(&cluster, member.id).await, said["wiring"].clone()));
            }
        }
    }
    for (name, wiring) in nodes {
        for link in wiring["links"].as_array().into_iter().flatten() {
            let on = link["name"].as_str().unwrap_or("?");
            if on.starts_with("cibr") {
                continue;
            }
            for r in link["addresses"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).filter_map(parse_range) {
                // A lone address says nothing of a network.
                if r.1 < 32 {
                    out.push((r, format!("the network {name} is on, through {on}")));
                }
            }
        }
    }
    out
}

/// A number for a new network's tunnel that no other network has.
pub async fn take_vni(name: &str, all: &[Network]) -> Result<u32, String> {
    let used: BTreeSet<u32> = all.iter().filter_map(|n| n.internal.as_ref().map(|i| i.vni)).collect();
    let cluster = crate::cluster::current().await;
    for vni in (FIRST_VNI..FIRST_VNI + 4000).filter(|v| !used.contains(v)) {
        let Some(cluster) = &cluster else { return Ok(vni) };
        let mine = json!(name);
        match cluster.write(Command::Swap { key: vni_key(vni), expect: None, value: Some(mine.clone()) }).await {
            Ok(reply) if reply.applied || reply.previous.as_ref() == Some(&mine) => return Ok(vni),
            Ok(_) => continue,
            Err(e) => return Err(format!("the cluster cannot be changed right now: {e:#}")),
        }
    }
    Err("there is no number left for the network's tunnel".into())
}

/// Give back the number of a network that is no more.
pub async fn leave_vni(vni: u32) {
    if let Some(cluster) = crate::cluster::current().await {
        let _ = cluster.write(Command::Delete { key: vni_key(vni) }).await;
    }
}

// ---- addresses ----------------------------------------------------------------------------

/// The first address of `network` that is in none of `used`. Not the
/// network's own, its gateway or its broadcast.
fn first_free(network: &Network, used: &BTreeSet<u32>) -> Option<Ipv4Addr> {
    let r = range(network)?;
    let gateway = gateway(network).map(u32::from);
    (r.0 + 1..last_of(r)).find(|a| Some(*a) != gateway && !used.contains(a)).map(Ipv4Addr::from)
}

/// Claim for the machine `id` an address of `network` that nobody has.
pub async fn claim(id: &str, network: &Network) -> Result<String, String> {
    let name = &network.name;
    for _ in 0..8 {
        let used: BTreeSet<u32> = match crate::cluster::current().await {
            Some(cluster) => crate::registry::addresses_held(&cluster).await,
            None => VmState::list_all().iter().flat_map(|s| s.ip.iter().chain(s.nics.iter().filter_map(|n| n.ip.as_ref()))).filter_map(|ip| ip.parse::<Ipv4Addr>().ok()).map(u32::from).collect(),
        };
        let Some(ip) = first_free(network, &used) else {
            return Err(format!("the network {name} ({}) has no address left", network.cidr.as_deref().unwrap_or("?")));
        };
        match crate::registry::reserve_given(id, &ip.to_string()).await {
            Ok(_) => return Ok(ip.to_string()),
            // Somebody took it between the look and the claim: the next one.
            Err(e) if format!("{e:#}").contains("belongs to another") => continue,
            Err(e) => return Err(format!("{e:#}")),
        }
    }
    Err(format!("an address of the network {name} could not be claimed: others kept taking them. Try again"))
}

// ---- on this node -------------------------------------------------------------------------

/// The rules that keep internal networks apart on this node, for `nft -f`.
/// `here` are the networks this node carries; `ranges` every range that
/// machines live in, whether this node carries it or not.
/// `nodes` are the networks the nodes themselves are on: the machines
/// of a tenant reach none of them.
pub fn rules(here: &[Network], ranges: &[String], nodes: &[String]) -> String {
    let mut t = format!("table ip {TABLE}\ndelete table ip {TABLE}\ntable ip {TABLE} {{\n");
    let set = |name: &str, of: &[String]| {
        let elements = if of.is_empty() { String::new() } else { format!(" elements = {{ {} }}", of.join(", ")) };
        format!("\tset {name} {{ type ipv4_addr; flags interval;{elements} }}\n")
    };
    let with_way_out: Vec<String> = here.iter().filter(|n| n.internal.as_ref().is_some_and(|i| i.way_out)).filter_map(|n| n.cidr.clone()).collect();
    let closed: Vec<String> = here.iter().filter_map(|n| n.internal.as_ref().filter(|i| !i.way_out).map(|i| bridge_of(i.vni))).collect();
    // The networks of tenants: their machines go out, and reach neither
    // the nodes nor what the nodes are next to.
    let of_tenants: Vec<String> = here.iter().filter(|n| n.tenant.is_some()).filter_map(|n| n.internal.as_ref().map(|i| bridge_of(i.vni))).collect();
    t += &set("ranges", ranges);
    t += &set("out", &with_way_out);
    t += &set("nodes", nodes);
    t += "\tchain forward {\n\t\ttype filter hook forward priority -10; policy accept;\n";
    // What a bridge passes from one of its ports to another is the
    // network's own, where the node's rules see it at all.
    for network in here {
        if let Some(internal) = &network.internal {
            let b = bridge_of(internal.vni);
            t += &format!("\t\tiifname \"{b}\" oifname \"{b}\" accept\n");
        }
    }
    // Nothing goes from an internal network to another range of machines.
    t += "\t\tiifname \"cibr*\" ip daddr @ranges counter drop\n";
    for b in &of_tenants {
        t += &format!("\t\tiifname \"{b}\" ip daddr @nodes counter drop\n");
    }
    for b in &closed {
        t += &format!("\t\tiifname \"{b}\" counter drop\n");
    }
    // And nothing comes into one that was not asked for from inside.
    t += "\t\toifname \"cibr*\" ct state established,related accept\n\t\toifname \"cibr*\" counter drop\n\t}\n";
    t += "\tchain input {\n\t\ttype filter hook input priority -10; policy accept;\n";
    for b in &closed {
        // A network with no way out reaches the node for its address and nothing else.
        t += &format!("\t\tiifname \"{b}\" udp dport 67 accept\n\t\tiifname \"{b}\" counter drop\n");
    }
    for network in here.iter().filter(|n| n.tenant.is_some()) {
        let Some(b) = network.internal.as_ref().map(|i| bridge_of(i.vni)).filter(|b| !closed.contains(b)) else { continue };
        // A network of a tenant reaches its node for its address, for
        // a ping of its own gateway and to answer what the node asked
        // of it, and nothing else: not the API, not SSH, and no other
        // address of the node, which a ping would otherwise find.
        t += &format!("\t\tiifname \"{b}\" udp dport 67 accept\n");
        if let Some(gateway) = network.gateway.as_deref().filter(|g| g.parse::<std::net::Ipv4Addr>().is_ok()) {
            t += &format!("\t\tiifname \"{b}\" ip daddr {gateway} icmp type echo-request accept\n");
        }
        t += &format!("\t\tiifname \"{b}\" ct state established,related accept\n\t\tiifname \"{b}\" counter drop\n");
    }
    t += "\t}\n\tchain postrouting {\n\t\ttype nat hook postrouting priority 110; policy accept;\n";
    t += "\t\tip saddr @out ip daddr != @ranges oifname != \"cibr*\" masquerade\n\t}\n}\n";
    t
}

async fn load(rules: &str) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut nft = tokio::process::Command::new("nft")
        .args(["-f", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("running nft: {e}"))?;
    if let Some(mut stdin) = nft.stdin.take() {
        stdin.write_all(rules.as_bytes()).await.map_err(|e| e.to_string())?;
    }
    let out = nft.wait_with_output().await.map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(format!("nft: {}", String::from_utf8_lossy(&out.stderr).trim())) }
}

/// The rules as they must stand now. Loaded again only when they differ
/// from what this process loaded last, or when the table is gone.
async fn rules_stand(here: &[Network], all: &[Network]) -> Result<(), String> {
    static LOADED: tokio::sync::Mutex<Option<String>> = tokio::sync::Mutex::const_new(None);
    let mut ranges: Vec<String> = all.iter().filter(|n| n.internal.is_some()).filter_map(|n| n.cidr.clone()).collect();
    ranges.push(crate::vmnet::cidr());
    ranges.sort();
    ranges.dedup();
    let mut nodes: Vec<String> = of_the_nodes().await.into_iter().map(|((addr, len), _)| format!("{}/{len}", Ipv4Addr::from(addr))).collect();
    nodes.sort();
    nodes.dedup();
    let wanted = rules(here, &ranges, &nodes);
    let mut loaded = LOADED.lock().await;
    if loaded.as_deref() == Some(&wanted) && run_it("nft", &["list", "table", "ip", TABLE]).await.is_ok() {
        return Ok(());
    }
    load(&wanted).await?;
    // Where the node's own rules drop what is routed unless told otherwise,
    // they are told: what must not pass is dropped by the table above.
    for rule in [&["-i", "cibr+", "-j", "ACCEPT"][..], &["-o", "cibr+", "-m", "state", "--state", "RELATED,ESTABLISHED", "-j", "ACCEPT"][..]] {
        if run_it("iptables", &[&["-C", "FORWARD"], rule].concat()).await.is_err() {
            let _ = run_it("iptables", &[&["-A", "FORWARD"], rule].concat()).await;
        }
    }
    *loaded = Some(wanted);
    Ok(())
}

/// The bridge of one network on this node, with the gateway on it, and
/// its tunnel to the other members when there are any.
async fn put_up(network: &Network, internal: &Internal) -> Result<(), String> {
    let name = &network.name;
    let (r, gateway) = range(network).zip(gateway(network)).ok_or_else(|| format!("the network {name} has no range"))?;
    let bridge = bridge_of(internal.vni);
    if !exists(&bridge) {
        run_it("ip", &["link", "add", &bridge, "type", "bridge"]).await?;
        info!("inner: made the bridge {bridge} of the network {name}");
    }
    let mac = crate::overlay::gateway_mac(gateway);
    if crate::overlay::mac_of(&bridge).as_deref() != Some(&mac) {
        run_it("ip", &["link", "set", &bridge, "address", &mac]).await?;
    }
    run_it("ip", &["link", "set", &bridge, "up"]).await?;
    let address = format!("{gateway}/{}", r.1);
    let held = run_it("ip", &["-j", "-4", "addr", "show", "dev", &bridge]).await.unwrap_or_default();
    if !held.contains(&format!("\"local\":\"{gateway}\"")) {
        run_it("ip", &["addr", "add", &address, "dev", &bridge]).await?;
    }
    if internal.way_out {
        let _ = std::fs::write("/proc/sys/net/ipv4/ip_forward", "1");
    }
    let tunnel = tunnel_of(internal.vni);
    let ends = match crate::cluster::current().await {
        Some(cluster) if crate::overlay::on() => crate::overlay::ends(&cluster.status().members, cluster.id()),
        _ => None,
    };
    match ends {
        Some((mine, others)) => {
            crate::overlay::tunnel_on(&tunnel, &bridge, &internal.vni.to_string(), mine).await?;
            crate::overlay::gateway_stays_home_on(&tunnel, gateway).await?;
            crate::overlay::far_ends_on(&tunnel, &others).await?;
        }
        None if exists(&tunnel) => {
            let _ = run_it("ip", &["link", "del", &tunnel]).await;
        }
        None => {}
    }
    crate::dhcp::serve_on(crate::dhcp::Net {
        bridge,
        network: Some(name.clone()),
        server: gateway,
        netmask: Ipv4Addr::from(!(u32::MAX >> r.1)),
        router: internal.way_out.then_some(gateway),
        mtu: guest_mtu(),
    });
    Ok(())
}

async fn take_down(vni: u32) {
    for link in [tunnel_of(vni), bridge_of(vni)] {
        if exists(&link) {
            let _ = run_it("ip", &["link", "del", &link]).await;
        }
    }
    info!("inner: no machine of it is left here, so the bridge {} is gone", bridge_of(vni));
}

/// How long a network asked for a machine stays up on this node with no
/// machine of it to show yet.
const ASKED_HOLDS: Duration = Duration::from_secs(120);

/// The networks this node was lately asked to have ready for a machine,
/// and when. A machine that is being made or is arriving is not among
/// this node's machines yet, and its card is not on the bridge yet: the
/// network must not be taken for one nobody needs in between.
static ASKED: std::sync::Mutex<BTreeMap<String, std::time::Instant>> = std::sync::Mutex::new(BTreeMap::new());

fn asked_lately() -> BTreeSet<String> {
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    asked.retain(|_, when| when.elapsed() < ASKED_HOLDS);
    asked.keys().cloned().collect()
}

/// Which of `all` this node keeps up: those `defined` machines are on,
/// those `asked` for lately, and those with a machine's card on the bridge
/// (`busy`, by number).
fn kept(all: &[Network], defined: &BTreeSet<String>, asked: &BTreeSet<String>, busy: &BTreeSet<u32>) -> Vec<Network> {
    all.iter()
        .filter(|n| n.internal.as_ref().is_some_and(|i| defined.contains(&n.name) || asked.contains(&n.name) || busy.contains(&i.vni)))
        .cloned()
        .collect()
}

/// The internal networks this node keeps up now.
fn used_here(all: &[Network]) -> Vec<Network> {
    let defined: BTreeSet<String> = VmState::list_all().into_iter().flat_map(|s| s.nics.into_iter().map(|n| n.network).chain(s.network)).collect();
    let busy: BTreeSet<u32> = bridges_here().into_iter().filter(|(_, busy)| *busy).map(|(vni, _)| vni).collect();
    kept(all, &defined, &asked_lately(), &busy)
}

/// Before a machine of `network` is connected on this node: the network's
/// bridge is there, and the rules that keep it apart are loaded. Without
/// the rules the machine is not connected.
pub async fn ensure(network: &Network) -> Result<(), String> {
    let Some(internal) = &network.internal else { return Ok(()) };
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).insert(network.name.clone(), std::time::Instant::now());
    let all = crate::networks::all().await;
    let mut here = used_here(&all);
    if !here.iter().any(|n| n.name == network.name) {
        here.push(network.clone());
    }
    rules_stand(&here, &all).await.map_err(|why| format!("the rules that keep the network {} apart from the others could not be loaded on this node, so no machine is put on it: {why}", network.name))?;
    put_up(network, internal).await.map_err(|why| format!("the network {} could not be made on this node: {why}", network.name))
}

/// The bridges of internal networks this node has now, by their number.
fn bridges_here() -> BTreeMap<u32, bool> {
    let Ok(dir) = std::fs::read_dir("/sys/class/net") else { return BTreeMap::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|name| name.strip_prefix("cibr").and_then(|n| n.parse::<u32>().ok()))
        .map(|vni| {
            // Whether a machine's card is on it still.
            let busy = std::fs::read_dir(format!("/sys/class/net/{}/brif", bridge_of(vni))).is_ok_and(|ports| ports.flatten().any(|p| p.file_name().to_string_lossy().starts_with("caim")));
            (vni, busy)
        })
        .collect()
}

/// Tell the other nodes that a machine of an internal network is on this
/// one now. `bridge` is the bridge its card is on.
pub fn announce(bridge: &str, mac: &str) {
    let Some(vni) = bridge.strip_prefix("cibr").and_then(|n| n.parse::<u32>().ok()) else { return };
    let tunnel = tunnel_of(vni);
    if exists(&tunnel) {
        if let Err(e) = crate::networks::tell_where(mac, &tunnel) {
            warn!("inner: could not tell the other nodes where a machine is: {e}");
        }
    }
}

/// Runs for the life of the API: says in the record that this node knows
/// internal networks, keeps those its machines are on as the cluster's
/// membership says, and takes away those it has no machine of.
pub async fn run() {
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            if cluster.status().has_quorum && cluster.get(&key(cluster.id())).await.is_none() {
                let _ = cluster.write(Command::Put { key: key(cluster.id()), value: json!({ "version": 1 }) }).await;
            }
        }
        let all = crate::networks::all().await;
        let here = used_here(&all);
        let standing = bridges_here();
        if !here.is_empty() || !standing.is_empty() {
            if let Err(why) = rules_stand(&here, &all).await {
                warn!("inner: the rules that keep internal networks apart could not be loaded: {why}");
            }
        }
        for network in &here {
            let Some(internal) = &network.internal else { continue };
            match put_up(network, internal).await {
                Ok(()) => {
                    failed.remove(&network.name);
                }
                Err(why) => {
                    if failed.insert(network.name.clone(), why.clone()).as_ref() != Some(&why) {
                        crate::events::note(crate::events::Level::Error, None, format!("The internal network {} could not be made on this node: {why}", network.name));
                    }
                }
            }
        }
        let wanted: BTreeSet<u32> = here.iter().filter_map(|n| n.internal.as_ref().map(|i| i.vni)).collect();
        // Looked at again now, not as it was before the rules were loaded:
        // a machine may have been asked for in between.
        let asked: BTreeSet<u32> = { let names = asked_lately(); all.iter().filter(|n| names.contains(&n.name)).filter_map(|n| n.internal.as_ref().map(|i| i.vni)).collect() };
        for (vni, busy) in bridges_here() {
            if !wanted.contains(&vni) && !asked.contains(&vni) && !busy {
                take_down(vni).await;
            }
        }
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(name: &str, cidr: &str, vni: u32, way_out: bool) -> Network {
        Network { name: name.into(), vlan: None, cidr: Some(cidr.into()), gateway: None, internal: Some(Internal { vni, way_out }), tenant: None, allowed: Vec::new(), created_at: chrono::Utc::now() }
    }

    fn r(text: &str) -> (u32, u8) {
        parse_range(text).unwrap()
    }

    #[test]
    fn a_network_asked_for_a_machine_that_is_not_here_yet_is_kept() {
        let all = [net("dev", "10.110.0.0/24", 1000, true), net("vault", "10.120.0.0/28", 1001, false), net("idle", "10.111.0.0/24", 1002, true)];
        let none: BTreeSet<String> = BTreeSet::new();
        let free: BTreeSet<u32> = BTreeSet::new();
        let names = |kept: Vec<Network>| kept.into_iter().map(|n| n.name).collect::<Vec<_>>();
        assert!(kept(&all, &none, &none, &free).is_empty());
        // A machine being made: asked for, not defined yet, no card on the bridge yet.
        assert_eq!(names(kept(&all, &none, &BTreeSet::from(["dev".to_string()]), &free)), ["dev"]);
        // A machine arriving: its card is on the bridge before it is among this node's.
        assert_eq!(names(kept(&all, &none, &none, &BTreeSet::from([1001]))), ["vault"]);
        assert_eq!(names(kept(&all, &BTreeSet::from(["idle".to_string()]), &none, &free)), ["idle"]);
    }

    #[test]
    fn a_range_must_be_private_of_a_fair_size_and_run_into_nothing() {
        let taken = vec![(r("10.100.0.0/24"), "the machines' own network (default)".to_string()), (r("192.168.1.0/24"), "the network nodo-1 is on, through vmbr0".to_string())];
        assert_eq!(range_refused(r("10.110.0.0/24"), &taken), None);
        assert_eq!(range_refused(r("172.20.0.0/16"), &taken), None);
        assert!(range_refused(r("10.0.0.0/8"), &taken).unwrap().contains("/16 to /28"));
        assert!(range_refused(r("10.110.0.0/30"), &taken).unwrap().contains("/16 to /28"));
        assert!(range_refused(r("8.8.8.0/24"), &taken).unwrap().contains("not a private range"));
        assert!(range_refused(r("10.100.0.0/16"), &taken).unwrap().contains("runs into 10.100.0.0/24, which is the machines' own network"));
        assert!(range_refused(r("192.168.0.0/22"), &taken).unwrap().contains("nodo-1"));
    }

    #[test]
    fn a_network_made_without_a_range_gets_one_nobody_has() {
        assert_eq!(free_range(&[]), Some(r("10.110.0.0/24")));
        let taken = vec![(r("10.110.0.0/24"), "a".to_string()), (r("10.111.0.0/16"), "b".to_string())];
        assert_eq!(free_range(&taken), Some(r("10.112.0.0/24")));
        assert_eq!(free_range(&[(r("10.0.0.0/8"), "everything".to_string())]), None);
    }

    #[test]
    fn the_first_free_address_skips_the_gateway_and_what_is_held() {
        let n = net("dev", "10.110.0.0/28", 1000, true);
        let held = |ips: &[&str]| ips.iter().map(|ip| u32::from(ip.parse::<Ipv4Addr>().unwrap())).collect::<BTreeSet<u32>>();
        assert_eq!(first_free(&n, &held(&[])), Some(Ipv4Addr::new(10, 110, 0, 2)));
        assert_eq!(first_free(&n, &held(&["10.110.0.2", "10.110.0.3"])), Some(Ipv4Addr::new(10, 110, 0, 4)));
        // .0 the network, .1 the gateway, .15 the broadcast: thirteen for machines.
        let all: Vec<String> = (2..15).map(|i| format!("10.110.0.{i}")).collect();
        assert_eq!(first_free(&n, &held(&all.iter().map(String::as_str).collect::<Vec<_>>())), None);
    }

    #[test]
    fn the_rules_keep_networks_apart_and_close_those_with_no_way_out() {
        let here = [net("dev", "10.110.0.0/24", 1000, true), net("vault", "10.111.0.0/24", 1001, false)];
        let ranges = ["10.100.0.0/24".to_string(), "10.110.0.0/24".into(), "10.111.0.0/24".into(), "10.112.0.0/24".into()];
        let t = rules(&here, &ranges, &[]);
        assert!(t.starts_with("table ip caiman-inner\ndelete table ip caiman-inner\ntable ip caiman-inner {\n"));
        assert!(t.contains("set ranges { type ipv4_addr; flags interval; elements = { 10.100.0.0/24, 10.110.0.0/24, 10.111.0.0/24, 10.112.0.0/24 } }"));
        // Only the network with a way out is given the node's address outside.
        assert!(t.contains("set out { type ipv4_addr; flags interval; elements = { 10.110.0.0/24 } }"));
        let at = |what: &str| t.find(what).unwrap_or_else(|| panic!("no rule {what:?} in\n{t}"));
        // Inside one bridge first, then what goes to other ranges, then the closed one.
        assert!(at("iifname \"cibr1000\" oifname \"cibr1000\" accept") < at("iifname \"cibr*\" ip daddr @ranges counter drop"));
        assert!(at("iifname \"cibr*\" ip daddr @ranges counter drop") < at("iifname \"cibr1001\" counter drop"));
        assert!(at("oifname \"cibr*\" ct state established,related accept") < at("oifname \"cibr*\" counter drop"));
        assert!(at("iifname \"cibr1001\" udp dport 67 accept") < at("iifname \"cibr1001\" counter drop\n\t}"));
        assert!(!t.contains("iifname \"cibr1000\" counter drop"));
        assert!(t.contains("ip saddr @out ip daddr != @ranges oifname != \"cibr*\" masquerade"));
        // With no network that goes out, the set is there and empty.
        assert!(rules(&here[1..], &ranges, &[]).contains("set out { type ipv4_addr; flags interval; }"));
    }

    #[test]
    fn a_network_of_a_tenant_reaches_neither_the_node_nor_what_the_nodes_are_next_to() {
        let mut web = net("web@acme", "10.112.0.0/24", 1002, true);
        web.tenant = Some("acme".into());
        web.gateway = Some("10.112.0.1".into());
        let here = [net("dev", "10.110.0.0/24", 1000, true), web];
        let t = rules(&here, &["10.110.0.0/24".into(), "10.112.0.0/24".into()], &["10.100.0.0/24".into(), "192.168.1.0/24".into()]);
        assert!(t.contains("set nodes { type ipv4_addr; flags interval; elements = { 10.100.0.0/24, 192.168.1.0/24 } }"), "{t}");
        // Out of the tenant's bridge, nothing to the nodes' networks; of the provider's, as before.
        assert!(t.contains("iifname \"cibr1002\" ip daddr @nodes counter drop"), "{t}");
        assert!(!t.contains("iifname \"cibr1000\" ip daddr @nodes"), "{t}");
        // To the node itself: its address, a ping, answers, and no more.
        assert!(t.contains("iifname \"cibr1002\" udp dport 67 accept\n\t\tiifname \"cibr1002\" ip daddr 10.112.0.1 icmp type echo-request accept\n\t\tiifname \"cibr1002\" ct state established,related accept\n\t\tiifname \"cibr1002\" counter drop"), "{t}");
        assert!(!t.contains("iifname \"cibr1000\" counter drop"), "{t}");
        // It still goes out behind its node.
        assert!(t.contains("elements = { 10.110.0.0/24, 10.112.0.0/24 }"), "{t}");
    }
}
