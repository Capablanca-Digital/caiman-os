//! Networks a virtual machine can be put on.
//!
//! Until now every machine went behind its node's own NAT: reachable from
//! that node and from nowhere else, and behind another NAT after a move.
//! An external network puts a machine on the site's own network instead,
//! as a port group does elsewhere: with an address of its own, optionally
//! in a VLAN, reachable from outside and the same on whichever node runs
//! it.
//!
//! A network is the cluster's: its name and VLAN are kept in the record,
//! so it exists on every node. What a node needs in order to carry it is a
//! bridge that its physical interface belongs to (`vmbr0`, or
//! `CAIMAN_EXTERNAL_BRIDGE`). That bridge is the system's to set up, at
//! install; this code attaches machines to it and never moves the node's
//! own address around.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::time::Duration;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::warn;

use crate::events::{note, Level};

const PREFIX: &str = "net/";
const FILE: &str = "/var/lib/caiman/networks.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub name: String,
    /// The VLAN its machines are in; none for the bridge's untagged network.
    #[serde(default)]
    pub vlan: Option<u16>,
    /// The network's range, as `10.0.20.0/24`. Needed only to give a
    /// machine a fixed address; without it machines ask the site's DHCP.
    #[serde(default)]
    pub cidr: Option<String>,
    #[serde(default)]
    pub gateway: Option<String>,
    /// Set on an internal network: one Caimanos itself carries between
    /// the nodes, on no bridge of the site (see inner.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<Internal>,
    /// The tenant it is of: an internal network a tenant has for its
    /// machines, kept as `name@tenant`. Absent: the provider's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    /// On a network of the site: the tenants whose machines may be on it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
    pub created_at: DateTime<Utc>,
}

/// What an internal network has beyond its name and range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Internal {
    /// The number its tunnel between the nodes goes by.
    pub vni: u32,
    /// Whether its machines go out through their node, behind NAT.
    pub way_out: bool,
}

/// The bridge on this node that external networks go through.
pub fn bridge_name() -> String {
    std::env::var("CAIMAN_EXTERNAL_BRIDGE").ok().filter(|b| !b.is_empty()).unwrap_or_else(|| "vmbr0".into())
}

/// What this node has for external networks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Carrier {
    pub bridge: String,
    /// Whether the bridge tells VLANs apart; without it only networks
    /// with no VLAN can be carried.
    pub vlans: bool,
}

pub fn sys() -> String {
    std::env::var("CAIMAN_SYS_NET").unwrap_or_else(|_| "/sys/class/net".into())
}

/// The bridge, if this node has it.
pub fn carrier_here() -> Option<Carrier> {
    let bridge = bridge_name();
    let dir = format!("{}/{bridge}/bridge", sys());
    if !std::path::Path::new(&dir).is_dir() {
        return None;
    }
    let vlans = std::fs::read_to_string(format!("{dir}/vlan_filtering")).is_ok_and(|v| v.trim() == "1");
    Some(Carrier { bridge, vlans })
}

/// The ports of the bridge that lead out of the node: all but the
/// machines' own taps.
pub(crate) fn uplinks(bridge: &str) -> Vec<String> {
    let Ok(ports) = std::fs::read_dir(format!("{}/{bridge}/brif", sys())) else { return Vec::new() };
    ports.flatten().filter_map(|p| p.file_name().into_string().ok()).filter(|name| !name.starts_with("caim")).collect()
}

fn carrier_key(id: u64) -> String {
    format!("node/{id}/external")
}

/// What this node attaches a machine of `network` to: its bridge for the
/// site's networks, or the network's own bridge for an internal one,
/// which the node makes when it needs it.
pub fn carrier_for(network: &Network) -> Option<Carrier> {
    match &network.internal {
        Some(internal) => Some(Carrier { bridge: crate::inner::bridge_of(internal.vni), vlans: false }),
        None => carrier_here(),
    }
}

/// Whether a node with `carrier` can run a machine of `network`. Of a
/// network of the site: an internal one asks nothing of the node's bridge.
pub fn can_carry(carrier: Option<&Carrier>, network: &Network) -> bool {
    if network.internal.is_some() {
        return true;
    }
    match carrier {
        None => false,
        Some(c) => network.vlan.is_none() || c.vlans,
    }
}

// ---- where networks are kept ------------------------------------------------------------

fn read_file() -> Vec<Network> {
    std::fs::read_to_string(FILE).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_file(all: &[Network]) -> std::io::Result<()> {
    let tmp = format!("{FILE}.new");
    std::fs::write(&tmp, serde_json::to_string_pretty(all).unwrap_or_default())?;
    std::fs::rename(tmp, FILE)
}

pub async fn all() -> Vec<Network> {
    match crate::cluster::current().await {
        Some(cluster) => cluster.list(PREFIX).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect(),
        None => read_file(),
    }
}

pub async fn find(name: &str) -> Option<Network> {
    all().await.into_iter().find(|n| n.name == name)
}

/// The members set up to run a machine of `network`: they have the
/// bridge, and one that tells VLANs apart if the network is a VLAN.
pub async fn set_up_for(cluster: &Cluster, network: &Network) -> BTreeSet<u64> {
    let mut ids = BTreeSet::new();
    if network.internal.is_some() {
        // Every node that knows what an internal network is.
        for member in cluster.status().members {
            if cluster.get(&crate::inner::key(member.id)).await.is_some() {
                ids.insert(member.id);
            }
        }
        // Less the ones the others have closed the tunnels with.
        for node in crate::crypt::shut_out(cluster).await {
            ids.remove(&node);
        }
        return ids;
    }
    for member in cluster.status().members {
        let carrier: Option<Carrier> = cluster.get(&carrier_key(member.id)).await.and_then(|v| serde_json::from_value(v).ok());
        if can_carry(carrier.as_ref(), network) {
            ids.insert(member.id);
        }
    }
    ids
}

/// The members that can run a machine of `network`: those set up for it,
/// less the ones the network was found not to reach.
pub async fn carriers(cluster: &Cluster, network: &Network) -> BTreeSet<u64> {
    let mut ids = set_up_for(cluster, network).await;
    if network.internal.is_some() {
        return ids; // nothing of the site's to reach it through
    }
    for node in crate::reach::cut_off(cluster, network, &ids).await {
        ids.remove(&node);
    }
    ids
}

/// Why `node` cannot run a machine of `network`, in words that follow
/// "which NODE cannot carry: ".
pub async fn why_not(cluster: &Cluster, network: &Network, node: u64) -> String {
    if network.internal.is_some() {
        if crate::crypt::shut_out(cluster).await.contains(&node) {
            return "it cannot encrypt what goes between nodes, and the cluster asks for it (see: caimanos cluster encryption)".into();
        }
        return "it runs a version of Caimanos from before internal networks had names".into();
    }
    if set_up_for(cluster, network).await.contains(&node) {
        return format!(
            "the network does not reach it{}: it hears none of the other nodes in it, and they hear each other. Look at the port of the switch that node hangs from",
            network.vlan.map(|v| format!(" (VLAN {v})")).unwrap_or_default()
        );
    }
    format!("it has no bridge for external networks{}", if network.vlan.is_some() { ", or one that does not tell VLANs apart" } else { "" })
}

// ---- putting a machine on one -----------------------------------------------------------

/// How to connect one machine: what caiman-cni is told.
#[derive(Clone, Debug, PartialEq)]
pub struct Attach {
    pub bridge: String,
    pub vlan: Option<u16>,
    /// `ip=<address>::<gateway>:<mask>::eth0:none`, or empty for a machine
    /// that asks the site's DHCP.
    pub ip_config: String,
    /// The size of frames the machine is told, when it is not the usual:
    /// an internal network crosses the nodes wrapped in a tunnel.
    pub mtu: Option<u16>,
}

fn parse_cidr(cidr: &str) -> Option<(Ipv4Addr, u8)> {
    let (addr, len) = cidr.split_once('/')?;
    let len: u8 = len.parse().ok()?;
    (1..=30).contains(&len).then_some(())?;
    let addr: Ipv4Addr = addr.parse().ok()?;
    let mask = u32::MAX << (32 - len as u32);
    // The network's own address, not one inside it.
    (u32::from(addr) & !mask == 0).then_some((addr, len))
}

fn inside(ip: Ipv4Addr, net: Ipv4Addr, len: u8) -> bool {
    let mask = u32::MAX << (32 - len as u32);
    let (ip, net) = (u32::from(ip), u32::from(net));
    // Neither the network's address nor its broadcast.
    ip & mask == net && ip != net && ip != net | !mask
}

/// The connection for a machine of `network` with the address asked for,
/// if one was. Says why not, in words for the person who asked.
pub fn attach(network: &Network, ip: Option<&str>, carrier: Option<&Carrier>) -> Result<Attach, String> {
    let Some(carrier) = carrier else {
        return Err(format!(
            "this node has no bridge named {} to reach external networks through; it is made in the node's network set-up, with its physical interface in it",
            bridge_name()
        ));
    };
    if network.vlan.is_some() && !carrier.vlans {
        return Err(format!(
            "the bridge {b} on this node does not tell VLANs apart, and the network {n} is a VLAN; turn it on with: ip link set {b} type bridge vlan_filtering 1",
            b = carrier.bridge,
            n = network.name
        ));
    }
    let ip_config = match ip.map(str::trim).filter(|ip| !ip.is_empty()) {
        None if network.internal.is_some() => return Err(format!("a machine of the internal network {} has an address of its range", network.name)),
        None => String::new(),
        Some(ip) => {
            let addr: Ipv4Addr = ip.parse().map_err(|_| format!("{ip} is not an IPv4 address"))?;
            let Some((net, len)) = network.cidr.as_deref().and_then(parse_cidr) else {
                return Err(format!("the network {} has no range, so a machine on it cannot be given a fixed address; leave the address out and it asks the site's DHCP", network.name));
            };
            if !inside(addr, net, len) {
                return Err(format!("{ip} is not an address of the network {} ({})", network.name, network.cidr.as_deref().unwrap_or("")));
            }
            if network.gateway.as_deref() == Some(addr.to_string().as_str()) {
                return Err(format!("{ip} is the gateway of the network {}", network.name));
            }
            let mask = Ipv4Addr::from(u32::MAX << (32 - len as u32));
            // A network with no way out has a node's address on it and no gateway.
            let gateway = if network.internal.as_ref().is_some_and(|i| !i.way_out) { "" } else { network.gateway.as_deref().unwrap_or("") };
            format!("ip={addr}::{gateway}:{mask}::eth0:none")
        }
    };
    Ok(Attach { bridge: carrier.bridge.clone(), vlan: network.vlan, ip_config, mtu: network.internal.as_ref().and_then(|_| crate::inner::guest_mtu()) })
}

/// Tell the site's switches that a machine is on this node now, so that
/// what is sent to it comes here at once and not to where it was. Sent out
/// of the bridge's physical ports, as the machine itself would send it.
pub fn announce(mac: &str, vlan: Option<u16>) {
    let Some(carrier) = carrier_here() else { return };
    let bytes: Vec<u8> = mac.split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
    let Ok(mac) = <[u8; 6]>::try_from(&bytes[..]) else { return };
    let frame = presence_frame(mac, vlan);
    for port in uplinks(&carrier.bridge) {
        if let Err(e) = send_on(&port, &frame) {
            warn!("networks: could not tell the network through {port} where a machine is: {e}");
        }
    }
}

/// What `bridge` is given for this node's own bridge to know that `mac`
/// is behind `tap`: as if the bridge had learned it from a frame, so it
/// is forgotten and moved like one it learned.
fn here_now_args(mac: &str, tap: &str, vlan: Option<u16>) -> Vec<String> {
    let mut args: Vec<String> = ["fdb", "replace", mac, "dev", tap, "master", "dynamic"].map(str::to_string).into();
    if let Some(vid) = vlan {
        args.extend(["vlan".to_string(), vid.to_string()]);
    }
    args
}

/// Tell this node's own bridge that a machine is behind its card now. A
/// machine that came from another node was last seen by this bridge the
/// way that node lies, and a bridge sends nothing back the way it came:
/// until the machine itself spoke, whatever the other nodes sent to it
/// was lost here. A quiet machine, or one whose frames the rules between
/// machines drop before the bridge sees them, could stay so for minutes.
pub fn here_now(mac: &str, tap: &str, vlan: Option<u16>) {
    // A card that is on no bridge has no bridge to tell.
    if !std::path::Path::new(&format!("{}/{tap}/master", sys())).exists() {
        return;
    }
    match std::process::Command::new("bridge").args(here_now_args(mac, tap, vlan)).output() {
        Ok(out) if out.status.success() => {}
        Ok(out) => warn!("networks: could not tell this node's bridge that {mac} is behind {tap}: {}", String::from_utf8_lossy(&out.stderr).trim()),
        Err(e) => warn!("networks: could not tell this node's bridge that {mac} is behind {tap}: {e}"),
    }
}

/// The interfaces on which this node holds `ip` as being at another
/// hardware address than `mac`, from `ip -j neigh show to IP`.
fn held_wrong(shown: &Value, mac: &str) -> Vec<String> {
    shown
        .as_array()
        .map(|all| {
            all.iter()
                .filter(|n| n["lladdr"].as_str().is_some_and(|at| !at.eq_ignore_ascii_case(mac)))
                .filter_map(|n| n["dev"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Tell this node itself where a machine's address is now. An address
/// is given again once the machine that had it is deleted, and the node
/// may still hold it as being at that machine's card: it went on sending
/// there, to nobody, and only asked again some nine seconds later. So
/// the first thing the node sent to a machine that had just started on
/// it, or just arrived, could wait that long. Only what it holds wrong
/// is put right; what it does not hold it asks for as always.
pub fn known_here(ip: &str, mac: &str) {
    if ip.parse::<Ipv4Addr>().is_err() {
        return;
    }
    let Ok(out) = std::process::Command::new("ip").args(["-j", "neigh", "show", "to", ip]).output() else { return };
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    for dev in held_wrong(&shown, mac) {
        match std::process::Command::new("ip").args(["neigh", "replace", ip, "lladdr", mac, "dev", &dev, "nud", "reachable"]).output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => warn!("networks: could not put right where {ip} is on {dev}: {}", String::from_utf8_lossy(&out.stderr).trim()),
            Err(e) => warn!("networks: could not put right where {ip} is on {dev}: {e}"),
        }
    }
}

/// The same, through one interface: `mac` is on this side of it.
pub fn tell_where(mac: &str, interface: &str) -> std::io::Result<()> {
    let bytes: Vec<u8> = mac.split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
    let Ok(mac) = <[u8; 6]>::try_from(&bytes[..]) else { return Ok(()) };
    send_on(interface, &presence_frame(mac, None))
}

/// A reverse-ARP request from `mac` to everyone: it carries no address and
/// asks for nothing anyone answers, but every switch that sees it learns
/// which way `mac` lies.
fn presence_frame(mac: [u8; 6], vlan: Option<u16>) -> Vec<u8> {
    let mut f = Vec::with_capacity(64);
    f.extend_from_slice(&[0xff; 6]);
    f.extend_from_slice(&mac);
    if let Some(vid) = vlan {
        f.extend_from_slice(&[0x81, 0x00]);
        f.extend_from_slice(&(vid & 0x0fff).to_be_bytes());
    }
    f.extend_from_slice(&[0x80, 0x35]); // RARP
    f.extend_from_slice(&[0x00, 0x01, 0x08, 0x00, 6, 4, 0x00, 0x03]); // Ethernet, IPv4, request reverse
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0; 4]);
    f.resize(60, 0); // the least an Ethernet frame may be
    f
}

fn send_on(interface: &str, frame: &[u8]) -> std::io::Result<()> {
    let name = std::ffi::CString::new(interface).map_err(std::io::Error::other)?;
    // SAFETY: plain libc calls on values owned here; the socket is closed
    // on every path.
    unsafe {
        let index = libc::if_nametoindex(name.as_ptr());
        if index == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let protocol = (libc::ETH_P_ALL as u16).to_be();
        let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW, protocol as i32);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut to: libc::sockaddr_ll = std::mem::zeroed();
        to.sll_family = libc::AF_PACKET as u16;
        to.sll_protocol = protocol;
        to.sll_ifindex = index as i32;
        to.sll_halen = 6;
        to.sll_addr[..6].copy_from_slice(&[0xff; 6]);
        let mut result = Ok(());
        for _ in 0..3 {
            let sent = libc::sendto(fd, frame.as_ptr().cast(), frame.len(), 0, (&to as *const libc::sockaddr_ll).cast(), std::mem::size_of::<libc::sockaddr_ll>() as u32);
            if sent < 0 {
                result = Err(std::io::Error::last_os_error());
                break;
            }
        }
        libc::close(fd);
        result
    }
}

/// Runs for the life of the API: says in the record what this node has for
/// external networks, so the cluster knows where a machine can go.
pub async fn run() {
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            if cluster.status().has_quorum {
                let mine = carrier_here();
                let stored: Option<Carrier> = cluster.get(&carrier_key(cluster.id())).await.and_then(|v| serde_json::from_value(v).ok());
                if stored != mine {
                    let change = match &mine {
                        Some(carrier) => Command::Put { key: carrier_key(cluster.id()), value: json!(carrier) },
                        None => Command::Delete { key: carrier_key(cluster.id()) },
                    };
                    let _ = cluster.write(change).await;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

// ---- the API ----------------------------------------------------------------------------

/// `GET /api/networks`
pub async fn list() -> Json<Value> {
    // Within a tenant: its networks, and those of the site it was let on.
    let within = crate::tenants::within();
    let networks: Vec<Network> = all().await.into_iter().filter(|n| within.as_deref().is_none_or(|t| n.tenant.as_deref() == Some(t) || n.allowed.iter().any(|a| a == t))).collect();
    if crate::tenants::own() {
        let vms = crate::registry::networks_in_use().await;
        let shown: Vec<Value> = networks
            .iter()
            .map(|n| {
                json!({
                    "name": crate::tenants::plain(&n.name), "cidr": n.cidr, "gateway": n.gateway, "vlan": n.vlan, "createdAt": n.created_at,
                    "internal": n.internal.as_ref().map(|i| json!({ "wayOut": i.way_out })),
                    "own": n.tenant.is_some(),
                    "machines": vms.iter().filter(|v| **v == n.name).count(),
                })
            })
            .collect();
        return Json(json!({ "networks": shown }));
    }
    let cluster = crate::cluster::current().await;
    let vms = crate::registry::networks_in_use().await;
    let mut out = Vec::new();
    for network in networks {
        let (mut on, mut missing) = (Vec::new(), Vec::new());
        // How the network stands on each node set up for it, as the nodes
        // found by asking each other.
        let mut reach = serde_json::Map::new();
        match &cluster {
            Some(cluster) => {
                let set_up = set_up_for(cluster, &network).await;
                let states = if network.internal.is_some() { Default::default() } else { crate::reach::states(cluster, &network, &set_up).await };
                let cut = if crate::reach::on() { states.iter().filter(|(_, s)| **s == crate::reach::State::CutOff).map(|(n, _)| *n).collect() } else { BTreeSet::new() };
                for member in cluster.status().members {
                    let name = crate::timing::name_of(cluster, member.id).await;
                    if let (Some(state), true) = (states.get(&member.id), crate::reach::on()) {
                        reach.insert(name.clone(), json!(state));
                    }
                    if set_up.contains(&member.id) && !cut.contains(&member.id) { on.push(name) } else { missing.push(name) }
                }
            }
            None => {
                let here = sysinfo::System::host_name().unwrap_or_else(|| "this node".into());
                if can_carry(carrier_here().as_ref(), &network) { on.push(here) } else { missing.push(here) }
            }
        }
        let machines = vms.iter().filter(|n| **n == network.name).count();
        let mut entry = json!(network);
        entry["nodes"] = json!(on);
        entry["nodesWithout"] = json!(missing);
        entry["machines"] = json!(machines);
        entry["reach"] = Value::Object(reach);
        out.push(entry);
    }
    Json(json!({ "networks": out, "bridge": bridge_name(), "here": carrier_here() }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewNetwork {
    name: String,
    vlan: Option<u16>,
    cidr: Option<String>,
    gateway: Option<String>,
    /// An internal network: carried by Caimanos between the nodes.
    #[serde(default)]
    internal: bool,
    /// For an internal network: false for one whose machines reach each
    /// other and nothing else.
    way_out: Option<bool>,
}

/// An internal network as asked for, with its range and the number of its
/// tunnel taken; or what is wrong with it.
async fn made_internal(mut network: Network, way_out: bool, existing: &[Network]) -> Result<Network, String> {
    let name = &network.name;
    if network.vlan.is_some() {
        return Err("a VLAN is of a network of the site: an internal network is carried by Caimanos between the nodes, on no VLAN".into());
    }
    if network.gateway.is_some() {
        return Err("the gateway of an internal network is the first address of its range, the same on every node: it is not said".into());
    }
    if existing.iter().filter(|n| n.internal.is_some()).count() >= crate::inner::MOST {
        return Err(format!("this cluster has {} internal networks already, which is as many as it has", crate::inner::MOST));
    }
    let taken = crate::inner::taken(existing).await;
    let range = match network.cidr.as_deref() {
        Some(cidr) => {
            let (addr, len) = parse_cidr(cidr).ok_or(format!("{cidr} is not a network range such as 10.110.0.0/24"))?;
            let range = (u32::from(addr), len);
            if let Some(why) = crate::inner::range_refused(range, &taken) {
                return Err(why);
            }
            range
        }
        None => crate::inner::free_range(&taken).ok_or("no range is free for it: say one with --cidr")?,
    };
    network.cidr = Some(format!("{}/{}", Ipv4Addr::from(range.0), range.1));
    network.gateway = Some(Ipv4Addr::from(range.0 + 1).to_string());
    let vni = crate::inner::take_vni(name, existing).await?;
    network.internal = Some(Internal { vni, way_out });
    Ok(network)
}

/// What is wrong with a network as asked for, if anything.
fn checked(new: NewNetwork, of_a_tenant: bool) -> Result<Network, String> {
    let name = new.name.trim().to_lowercase();
    let good_name = !name.is_empty()
        && name.len() <= 32
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if !good_name {
        return Err("a network's name is 1 to 32 lowercase letters, digits and hyphens".into());
    }
    if !of_a_tenant && (name == "default" || name == "nat") {
        return Err(format!("{name} is the name of each node's own network behind NAT"));
    }
    if let Some(vlan) = new.vlan {
        if !(1..=4094).contains(&vlan) {
            return Err("a VLAN is a number from 1 to 4094".into());
        }
    }
    let cidr = new.cidr.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    let gateway = new.gateway.map(|g| g.trim().to_string()).filter(|g| !g.is_empty());
    let range = match &cidr {
        Some(cidr) => Some(parse_cidr(cidr).ok_or(format!("{cidr} is not a network range such as 10.0.20.0/24"))?),
        None => None,
    };
    if let Some(gateway) = &gateway {
        let addr: Ipv4Addr = gateway.parse().map_err(|_| format!("{gateway} is not an IPv4 address"))?;
        match range {
            Some((net, len)) if inside(addr, net, len) => {}
            Some(_) => return Err(format!("the gateway {gateway} is not inside {}", cidr.as_deref().unwrap_or(""))),
            None => return Err("a gateway needs the network's range too".into()),
        }
    }
    Ok(Network { name, vlan: new.vlan, cidr, gateway, internal: None, tenant: None, allowed: Vec::new(), created_at: Utc::now() })
}

fn refuse(status: StatusCode, why: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

/// `POST /api/networks`
pub async fn create(Json(new): Json<NewNetwork>) -> axum::response::Response {
    let within = crate::tenants::within();
    if let Some(tenant) = within.as_deref() {
        if let Err(no) = crate::tenants::may_have_networks(tenant).await {
            return no;
        }
        if new.vlan.is_some() || new.gateway.is_some() {
            return refuse(StatusCode::BAD_REQUEST, "a network of a tenant is an internal one, carried by Caimanos between the nodes: it has no VLAN, and its gateway is the first address of its range");
        }
    }
    // Room for it in what the tenant may have, kept until it is made.
    let held = match crate::tenants::hold(within.as_deref(), crate::tenants::Amount { networks: 1, ..Default::default() }).await {
        Ok(held) => held,
        Err(no) => return no,
    };
    let answer = make(new, within).await;
    crate::tenants::let_go(held).await;
    answer
}

/// Make the first network of a tenant: `default`, with a way out.
pub async fn make_default(tenant: &str) -> Result<(), String> {
    let new = NewNetwork { name: "default".into(), vlan: None, cidr: None, gateway: None, internal: true, way_out: Some(true) };
    let answer = make(new, Some(tenant.to_string())).await;
    if answer.status().is_success() || answer.status() == StatusCode::CONFLICT {
        Ok(())
    } else {
        Err(format!("the network default of the tenant {tenant} could not be made ({})", answer.status()))
    }
}

async fn make(new: NewNetwork, within: Option<String>) -> axum::response::Response {
    // A network of a tenant is always an internal one.
    let (internal, way_out) = (new.internal || within.is_some(), new.way_out);
    let mut network = match checked(new, within.is_some()) {
        Ok(network) => network,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    let asked = network.name.clone();
    if let Some(tenant) = &within {
        network.name = crate::tenants::full(&asked, tenant);
        network.tenant = Some(tenant.clone());
    }
    let existing = all().await;
    if existing.iter().any(|n| n.name == network.name) {
        return refuse(StatusCode::CONFLICT, format!("there is already a network named {asked}"));
    }
    if internal {
        network = match made_internal(network, way_out.unwrap_or(true), &existing).await {
            Ok(network) => network,
            // Whose the range it runs into is, is not an account of a tenant's to know.
            Err(why) if crate::tenants::own() && why.contains(" runs into ") => {
                return refuse(StatusCode::BAD_REQUEST, format!("{} is not free: leave the range out and one is chosen", why.split(" runs into ").next().unwrap_or("that range")))
            }
            Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
        };
    } else if way_out.is_some() {
        return refuse(StatusCode::BAD_REQUEST, "whether it has a way out is said of an internal network: a network of the site has the site's");
    }
    let vni = network.internal.as_ref().map(|i| i.vni);
    match crate::cluster::current().await {
        Some(cluster) => {
            let put = Command::Swap { key: format!("{PREFIX}{}", network.name), expect: None, value: Some(json!(network)) };
            match cluster.write(put).await {
                Ok(reply) if reply.applied => {}
                Ok(_) => {
                    if let Some(vni) = vni {
                        crate::inner::leave_vni(vni).await;
                    }
                    return refuse(StatusCode::CONFLICT, format!("there is already a network named {asked}"));
                }
                Err(e) => {
                    if let Some(vni) = vni {
                        crate::inner::leave_vni(vni).await;
                    }
                    return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"));
                }
            }
        }
        None => {
            let mut all = existing;
            all.push(network.clone());
            if let Err(e) = write_file(&all) {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("the network could not be saved: {e}"));
            }
        }
    }
    note(
        Level::Info,
        None,
        match &network.internal {
            Some(i) if network.tenant.is_some() => format!("The network {asked} was made: {}{}.", network.cidr.as_deref().unwrap_or("?"), if i.way_out { "" } else { ", with no way out" }),
            Some(i) => format!("An administrator made the internal network {}, {}{}.", network.name, network.cidr.as_deref().unwrap_or("?"), if i.way_out { "" } else { ", with no way out" }),
            None => format!("An administrator made the network {}{}.", network.name, network.vlan.map(|v| format!(", VLAN {v}")).unwrap_or_default()),
        },
    );
    if crate::tenants::own() {
        return (StatusCode::CREATED, Json(json!({ "name": asked, "cidr": network.cidr, "gateway": network.gateway, "internal": network.internal.as_ref().map(|i| json!({ "wayOut": i.way_out })), "own": true }))).into_response();
    }
    (StatusCode::CREATED, Json(json!(network))).into_response()
}

/// `DELETE /api/networks/:name`
pub async fn delete(Path(asked): Path<String>) -> axum::response::Response {
    // Within a tenant a name is that of one of its networks, and no other's.
    let within = crate::tenants::within();
    let name = match &within {
        Some(tenant) => crate::tenants::full(crate::tenants::plain(&asked), tenant),
        None => asked.clone(),
    };
    let another = within.as_deref().is_some_and(|tenant| asked.split_once('@').is_some_and(|(_, of)| of != tenant));
    let found = match find(&name).await {
        Some(found) if !another && (within.is_none() || found.tenant == within) => found,
        _ => return refuse(StatusCode::NOT_FOUND, format!("there is no network named {asked}")),
    };
    let using = crate::registry::networks_in_use().await.into_iter().filter(|n| *n == name).count();
    if using > 0 {
        return refuse(StatusCode::CONFLICT, format!("{using} virtual machine{} on the network {asked}; delete or move them first", if using == 1 { " is" } else { "s are" }));
    }
    match crate::cluster::current().await {
        Some(cluster) => {
            if let Err(e) = cluster.write(Command::Delete { key: format!("{PREFIX}{name}") }).await {
                return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"));
            }
        }
        None => {
            let rest: Vec<Network> = read_file().into_iter().filter(|n| n.name != name).collect();
            if let Err(e) = write_file(&rest) {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("the change could not be saved: {e}"));
            }
        }
    }
    if let Some(internal) = &found.internal {
        crate::inner::leave_vni(internal.vni).await;
    }
    note(Level::Info, None, if found.tenant.is_some() { format!("The network {} was removed.", crate::tenants::plain(&name)) } else { format!("An administrator removed the network {name}.") });
    Json(json!({ "deleted": asked })).into_response()
}

/// Put `network` in the record as it is now, in place of `before`.
async fn rewrite(before: &Network, network: &Network) -> Result<(), String> {
    match crate::cluster::current().await {
        Some(cluster) => {
            let put = Command::Swap { key: format!("{PREFIX}{}", network.name), expect: Some(json!(before)), value: Some(json!(network)) };
            match cluster.write(put).await {
                Ok(reply) if reply.applied => Ok(()),
                Ok(_) => Err("that network was changed meanwhile; look again".into()),
                Err(e) => Err(format!("the cluster cannot be changed right now: {e:#}")),
            }
        }
        None => {
            let all: Vec<Network> = read_file().into_iter().map(|n| if n.name == network.name { network.clone() } else { n }).collect();
            write_file(&all).map_err(|e| format!("the change could not be saved: {e}"))
        }
    }
}

/// Let the machines of `tenant` on the network of the site `name`, or no
/// longer. Says the network as it is afterwards.
pub async fn allow(name: &str, tenant: &str, yes: bool) -> Result<Network, (StatusCode, String)> {
    let Some(before) = find(name).await else { return Err((StatusCode::NOT_FOUND, format!("there is no network named {name}"))) };
    if before.internal.is_some() || before.tenant.is_some() {
        return Err((StatusCode::BAD_REQUEST, format!("{name} is an internal network: a tenant is let on a network of the site, and has internal ones of its own")));
    }
    let mut network = before.clone();
    network.allowed.retain(|t| t != tenant);
    if yes {
        network.allowed.push(tenant.to_string());
        network.allowed.sort();
    } else {
        let full = crate::registry::networks_of_tenant(tenant).await;
        let using = full.iter().filter(|n| *n == name).count();
        if using > 0 {
            return Err((StatusCode::CONFLICT, format!("{using} machine{} of the tenant {tenant} {} on the network {name}; move them first", if using == 1 { "" } else { "s" }, if using == 1 { "is" } else { "are" })));
        }
    }
    if network != before {
        rewrite(&before, &network).await.map_err(|why| (StatusCode::CONFLICT, why))?;
    }
    Ok(network)
}

/// Remove every network of a tenant that is being removed. They have no
/// machines: the tenant has none.
pub async fn forget_those_of(tenant: &str) {
    for network in all().await.into_iter().filter(|n| n.tenant.as_deref() == Some(tenant)) {
        if let Some(cluster) = crate::cluster::current().await {
            let _ = cluster.write(Command::Delete { key: format!("{PREFIX}{}", network.name) }).await;
        }
        if let Some(internal) = &network.internal {
            crate::inner::leave_vni(internal.vni).await;
        }
    }
    for network in all().await.into_iter().filter(|n| n.allowed.iter().any(|t| t == tenant)) {
        let mut without = network.clone();
        without.allowed.retain(|t| t != tenant);
        let _ = rewrite(&network, &without).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(vlan: Option<u16>, cidr: Option<&str>, gateway: Option<&str>) -> Network {
        Network { name: "servers".into(), vlan, cidr: cidr.map(str::to_string), gateway: gateway.map(str::to_string), internal: None, tenant: None, allowed: Vec::new(), created_at: Utc::now() }
    }

    #[test]
    fn a_machine_of_an_internal_network_goes_on_that_networks_own_bridge_with_an_address_of_its_range() {
        let mut dev = net(None, Some("10.110.0.0/24"), Some("10.110.0.1"));
        dev.internal = Some(Internal { vni: 1000, way_out: true });
        // What it is attached to asks nothing of the node's bridge for the site.
        let carrier = carrier_for(&dev).unwrap();
        assert_eq!(carrier.bridge, "cibr1000");
        assert!(can_carry(None, &dev));
        let made = attach(&dev, Some("10.110.0.7"), Some(&carrier)).unwrap();
        assert_eq!(made, Attach { bridge: "cibr1000".into(), vlan: None, ip_config: "ip=10.110.0.7::10.110.0.1:255.255.255.0::eth0:none".into(), mtu: Some(1450) });
        // It always has an address, and never the gateway's or one of another range.
        assert!(attach(&dev, None, Some(&carrier)).unwrap_err().contains("has an address of its range"));
        assert!(attach(&dev, Some("10.110.0.1"), Some(&carrier)).unwrap_err().contains("is the gateway"));
        assert!(attach(&dev, Some("10.111.0.7"), Some(&carrier)).unwrap_err().contains("not an address of the network"));
        // With no way out it is told no gateway.
        dev.internal = Some(Internal { vni: 1000, way_out: false });
        assert_eq!(attach(&dev, Some("10.110.0.7"), Some(&carrier)).unwrap().ip_config, "ip=10.110.0.7:::255.255.255.0::eth0:none");
    }

    fn bridge(vlans: bool) -> Carrier {
        Carrier { bridge: "vmbr0".into(), vlans }
    }

    #[test]
    fn a_machine_with_no_address_asks_the_site_and_one_with_an_address_gets_it_whole() {
        let network = net(Some(20), Some("10.0.20.0/23"), Some("10.0.20.1"));
        let dhcp = attach(&network, None, Some(&bridge(true))).unwrap();
        assert_eq!(dhcp, Attach { bridge: "vmbr0".into(), vlan: Some(20), ip_config: String::new(), mtu: None });
        let fixed = attach(&network, Some("10.0.21.7"), Some(&bridge(true))).unwrap();
        assert_eq!(fixed.ip_config, "ip=10.0.21.7::10.0.20.1:255.255.254.0::eth0:none");
        // What the seed for the guest is built from reads it back the same.
        let seed = crate::vm::seed::parse_ip_config(&fixed.ip_config).unwrap();
        assert_eq!((seed.address.as_str(), seed.prefix, seed.gateway.as_deref()), ("10.0.21.7", 23, Some("10.0.20.1")));
        // No gateway: an address and nothing more.
        let alone = attach(&net(None, Some("192.168.5.0/24"), None), Some("192.168.5.9"), Some(&bridge(false))).unwrap();
        assert_eq!(crate::vm::seed::parse_ip_config(&alone.ip_config).unwrap().gateway, None);
    }

    #[test]
    fn what_cannot_work_is_refused_with_its_reason() {
        let network = net(Some(20), Some("10.0.20.0/24"), None);
        assert!(attach(&network, None, None).unwrap_err().contains("no bridge"));
        assert!(attach(&network, None, Some(&bridge(false))).unwrap_err().contains("vlan_filtering"));
        for (ip, word) in [("10.0.21.7", "not an address of"), ("10.0.20.0", "not an address of"), ("10.0.20.255", "not an address of"), ("ten", "not an IPv4")] {
            assert!(attach(&network, Some(ip), Some(&bridge(true))).unwrap_err().contains(word), "{ip}");
        }
        assert!(attach(&net(None, None, None), Some("10.0.0.5"), Some(&bridge(true))).unwrap_err().contains("no range"));
    }

    #[test]
    fn a_node_carries_a_network_only_if_it_can() {
        assert!(!can_carry(None, &net(None, None, None)));
        assert!(can_carry(Some(&bridge(false)), &net(None, None, None)));
        assert!(!can_carry(Some(&bridge(false)), &net(Some(7), None, None)));
        assert!(can_carry(Some(&bridge(true)), &net(Some(7), None, None)));
    }

    #[test]
    fn a_network_as_asked_for_is_checked() {
        let ask = |name: &str, vlan, cidr: Option<&str>, gw: Option<&str>| {
            checked(NewNetwork { name: name.into(), vlan, cidr: cidr.map(str::to_string), gateway: gw.map(str::to_string), internal: false, way_out: None }, false)
        };
        let good = ask(" Servers-20 ", Some(20), Some("10.0.20.0/24"), Some("10.0.20.1")).unwrap();
        assert_eq!((good.name.as_str(), good.vlan), ("servers-20", Some(20)));
        assert!(ask("lan", None, None, None).is_ok());
        for bad in [
            ask("", None, None, None),
            ask("with space", None, None, None),
            ask("default", None, None, None),
            ask("v", Some(0), None, None),
            ask("v", Some(4095), None, None),
            ask("v", None, Some("10.0.20.5/24"), None),      // an address inside, not the network
            ask("v", None, Some("10.0.20.0/33"), None),
            ask("v", None, Some("10.0.20.0/24"), Some("10.0.21.1")),
            ask("v", None, None, Some("10.0.20.1")),
        ] {
            assert!(bad.is_err());
        }
    }

    #[test]
    fn only_what_the_node_holds_wrong_is_put_right() {
        let shown = json!([
            {"dst": "10.101.0.10", "dev": "caiman0", "lladdr": "02:ca:69:e6:a8:b4", "state": ["STALE"]},
            {"dst": "10.101.0.10", "dev": "vmbr0", "lladdr": "02:CA:30:20:29:9C", "state": ["REACHABLE"]},
            {"dst": "10.101.0.10", "dev": "eth9", "state": ["FAILED"]},
        ]);
        assert_eq!(held_wrong(&shown, "02:ca:30:20:29:9c"), ["caiman0"]);
        assert!(held_wrong(&json!([]), "02:ca:30:20:29:9c").is_empty());
        assert!(held_wrong(&Value::Null, "02:ca:30:20:29:9c").is_empty());
    }

    #[test]
    fn the_bridge_is_told_as_if_it_had_learned_it() {
        assert_eq!(here_now_args("02:ca:00:00:00:01", "caimaaaa0001", None).join(" "), "fdb replace 02:ca:00:00:00:01 dev caimaaaa0001 master dynamic");
        assert_eq!(here_now_args("02:ca:00:00:00:01", "caimaaaa0001", Some(20)).join(" "), "fdb replace 02:ca:00:00:00:01 dev caimaaaa0001 master dynamic vlan 20");
    }

    #[test]
    fn the_presence_frame_is_from_the_machine_to_everyone_in_its_vlan() {
        let mac = [0x02, 0xca, 1, 2, 3, 4];
        let plain = presence_frame(mac, None);
        assert_eq!((&plain[0..6], &plain[6..12], &plain[12..14]), (&[0xff; 6][..], &mac[..], &[0x80, 0x35][..]));
        assert_eq!(plain.len(), 60);
        let tagged = presence_frame(mac, Some(20));
        assert_eq!((&tagged[12..14], &tagged[14..16], &tagged[16..18]), (&[0x81, 0x00][..], &[0x00, 20][..], &[0x80, 0x35][..]));
        assert_eq!(&tagged[26..32], &mac[..], "the sender's hardware address");
    }
}
