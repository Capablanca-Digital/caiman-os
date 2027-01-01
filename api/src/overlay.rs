//! One network for the machines of the whole cluster.
//!
//! Every node has the bridge `caiman0` with the same network on it, and its
//! machines go out through that node. Left at that, two machines of the
//! same network on different nodes cannot see each other, and a machine
//! recovered on another node has lost its neighbours.
//!
//! In a cluster each node adds a VXLAN tunnel to its bridge, with the other
//! members at the far end, so the bridges of all the nodes are one network.
//! Three things keep that sound:
//!
//! - The gateway is the same on every node, address and hardware address
//!   both, and it does not cross the tunnel. A machine always goes out
//!   through the node it is on, and finds the very same gateway wherever it
//!   is moved or recovered.
//! - The tunnel's port takes packets from members only.
//! - The tunnel takes full-size frames, so the bridge keeps its size and
//!   machines that already exist are not cut short. A frame of 1500 bytes
//!   does not fit in one packet of the cluster's network once wrapped: the
//!   kernel tells the sender to send smaller, or sends it in two pieces.
//!   New machines are told a size that fits from the start ([`GUEST_MTU`]).
//!
//! Nothing here is encrypted: what machines on different nodes say to each
//! other crosses the cluster's network as they sent it, unless the cluster
//! is told to encrypt it (crypt.rs), which changes nothing in this file but
//! whom the tunnel's port takes packets from.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::time::Duration;

use caiman_cluster::types::Command;
use caiman_cluster::Member;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};

const BRIDGE: &str = "caiman0";
pub const TUNNEL: &str = "caiman-vx";
const VNI: &str = "77";
const PORT: &str = "4789";
const CHAIN: &str = "CAIMAN-OVERLAY";
const EVERYONE: &str = "00:00:00:00:00:00";
/// What a frame may measure to cross the tunnel in one piece: the usual
/// 1500 less the 50 bytes of wrapping.
pub const GUEST_MTU: u16 = 1450;
const EVERY: Duration = Duration::from_secs(5);
/// Rounds a node may go without knowing the cluster's members before it is
/// said to be a fault.
const PATIENCE: u32 = 6;

fn key(node: u64) -> String {
    format!("node/{node}/overlay")
}

/// Whether this node joins its bridge to the others': it is a member of a
/// cluster, its machines are behind the node (not bridged to the site), and
/// nobody turned it off with `CAIMAN_OVERLAY=off`.
pub fn on() -> bool {
    let off = std::env::var("CAIMAN_OVERLAY").is_ok_and(|v| matches!(v.trim(), "off" | "0" | "no" | "false"));
    let behind_the_node = !matches!(std::env::var("CAIMAN_NET_MODE").as_deref(), Ok("bridge") | Ok("none"));
    !off && behind_the_node && crate::cluster::is_member()
}

/// The size a new machine of the internal network is told to use, when
/// there is a reason to tell it one.
pub fn guest_mtu() -> Option<u16> {
    on().then_some(GUEST_MTU)
}

/// The hardware address of the gateway, the same on every node: made from
/// the gateway's address, so no node has to ask another.
pub(crate) fn gateway_mac(gateway: Ipv4Addr) -> String {
    let [a, b, c, d] = gateway.octets();
    format!("02:c0:{a:02x}:{b:02x}:{c:02x}:{d:02x}")
}

/// The address in a member's URL, `http://10.0.0.7:8765`.
pub(crate) fn address_of(url: &str) -> Option<Ipv4Addr> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', ':']).next()?.parse().ok()
}

/// Where the tunnel starts on this node, and where it leads.
pub(crate) fn ends(members: &[Member], me: u64) -> Option<(Ipv4Addr, BTreeSet<Ipv4Addr>)> {
    let mine = members.iter().find(|m| m.id == me).and_then(|m| address_of(&m.addr))?;
    let others = members.iter().filter(|m| m.id != me).filter_map(|m| address_of(&m.addr)).filter(|a| *a != mine).collect();
    Some((mine, others))
}

/// The far ends the tunnel has now, from `bridge -j fdb show dev caiman-vx`.
fn far_ends(fdb: &Value) -> BTreeSet<Ipv4Addr> {
    fdb.as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["mac"].as_str() == Some(EVERYONE))
        .filter_map(|e| e["dst"].as_str()?.parse().ok())
        .collect()
}

/// What the tunnels' port takes: each member's packets, only through the
/// encrypted interface from those in `strict`, and none from those in
/// `shut_out` (crypt.rs); nobody else's.
fn port_lines(others: &BTreeSet<Ipv4Addr>, strict: &BTreeSet<Ipv4Addr>, shut_out: &BTreeSet<Ipv4Addr>) -> Vec<String> {
    let mut lines: Vec<String> = others
        .iter()
        .filter(|o| !shut_out.contains(o))
        .map(|o| if strict.contains(o) { format!("-s {o}/32 -i {} -j ACCEPT", crate::crypt::LINK) } else { format!("-s {o}/32 -j ACCEPT") })
        .collect();
    lines.push("-j DROP".into());
    lines
}

/// The rules of a chain, for `iptables-restore --noflush`: the chain is
/// replaced whole, in one step, so there is no moment with half of it.
fn chain_rules(chain: &str, lines: &[String]) -> String {
    let mut text = format!("*filter\n:{chain} - [0:0]\n");
    for line in lines {
        text.push_str(&format!("-A {chain} {line}\n"));
    }
    text.push_str("COMMIT\n");
    text
}

/// Whether the chain, as `iptables -S` lists it, already says exactly this:
/// then it is left alone, and its counters go on counting.
fn chain_stands(chain: &str, listing: &str, lines: &[String]) -> bool {
    let rules: Vec<&str> = listing.lines().filter(|l| l.starts_with("-A ")).collect();
    let wanted: Vec<String> = lines.iter().map(|l| format!("-A {chain} {l}")).collect();
    rules == wanted
}

pub(crate) async fn run_it(program: &str, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new(program).args(args).output().await.map_err(|e| format!("running {program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!("{program} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub(crate) fn exists(interface: &str) -> bool {
    std::path::Path::new(&format!("/sys/class/net/{interface}")).exists()
}

pub(crate) fn mac_of(interface: &str) -> Option<String> {
    std::fs::read_to_string(format!("/sys/class/net/{interface}/address")).ok().map(|m| m.trim().to_lowercase())
}

/// The bridge, with the gateway on it under the address every node uses.
/// Made here if no machine has needed it yet, so that the first one already
/// finds the gateway it will always have.
async fn bridge(gateway: Ipv4Addr) -> Result<(), String> {
    let shown = run_it("ip", &["-j", "-4", "addr", "show"]).await?;
    let held = addresses(&serde_json::from_str(&shown).unwrap_or_default());
    // The machines' network must not be one the node itself is on: the
    // bridge would answer for the address of the site's own gateway.
    if let Some(on) = same_network_elsewhere(&held, gateway) {
        return Err(format!(
            "the network of the machines, {}, is the network this node itself is on at {on}: set CAIMAN_VM_NET to another /24, the same on every node",
            crate::vmnet::cidr()
        ));
    }
    if !exists(BRIDGE) {
        run_it("ip", &["link", "add", BRIDGE, "type", "bridge"]).await?;
        run_it("ip", &["link", "set", BRIDGE, "up"]).await?;
        info!("overlay: made the bridge {BRIDGE}");
    }
    // The bridge is this program's own: it holds the gateway the setting
    // names now, and no address left from another setting.
    let mine: Vec<Ipv4Addr> = held.iter().filter(|(on, _)| on == BRIDGE).map(|(_, a)| *a).collect();
    for old in mine.iter().filter(|a| **a != gateway) {
        run_it("ip", &["addr", "del", &format!("{old}/24"), "dev", BRIDGE]).await?;
        info!("overlay: {BRIDGE} no longer holds {old}, which another setting gave it");
    }
    if !mine.contains(&gateway) {
        run_it("ip", &["addr", "add", &format!("{gateway}/24"), "dev", BRIDGE]).await?;
    }
    let wanted = gateway_mac(gateway);
    if mac_of(BRIDGE).as_deref() != Some(&wanted) {
        run_it("ip", &["link", "set", BRIDGE, "address", &wanted]).await?;
        // Machines already running hold the old address for the gateway:
        // tell them the new one instead of leaving them to find out.
        if let Err(e) = crate::address::tell_the_neighbours(gateway, BRIDGE) {
            warn!("overlay: could not tell the machines the gateway's new hardware address: {e}");
        }
        info!("overlay: the gateway {gateway} answers at {wanted}, as on every node");
    }
    Ok(())
}

/// Every IPv4 address of the node with the interface that holds it, from
/// what `ip -j -4 addr show` says.
fn addresses(shown: &Value) -> Vec<(String, Ipv4Addr)> {
    let mut found = Vec::new();
    for interface in shown.as_array().into_iter().flatten() {
        let Some(name) = interface["ifname"].as_str() else { continue };
        for info in interface["addr_info"].as_array().into_iter().flatten() {
            if let Some(address) = info["local"].as_str().and_then(|a| a.parse().ok()) {
                found.push((name.to_string(), address));
            }
        }
    }
    found
}

/// The interface, other than the bridge, on which the node already has an
/// address in the /24 of `gateway`.
fn same_network_elsewhere(held: &[(String, Ipv4Addr)], gateway: Ipv4Addr) -> Option<String> {
    let net = |a: Ipv4Addr| u32::from(a) >> 8;
    held.iter().find(|(on, a)| on != BRIDGE && net(*a) == net(gateway)).map(|(on, a)| format!("{a} ({on})"))
}

/// The tunnel itself, starting at `mine`, as a port of the bridge.
async fn tunnel(mine: Ipv4Addr) -> Result<(), String> {
    tunnel_on(TUNNEL, BRIDGE, VNI, mine).await
}

/// A tunnel by the number `VNI`, starting at `mine`, as a port of `BRIDGE`:
/// the one of the machines' own network, or of an internal network with a
/// name (inner.rs).
pub(crate) async fn tunnel_on(tunnel: &str, bridge: &str, vni: &str, mine: Ipv4Addr) -> Result<(), String> {
    let mine_text = mine.to_string();
    if exists(tunnel) {
        let shown = run_it("ip", &["-d", "-j", "link", "show", tunnel]).await?;
        let shown: Value = serde_json::from_str(&shown).unwrap_or_default();
        if shown[0]["linkinfo"]["info_data"]["local"].as_str() != Some(&mine_text) {
            run_it("ip", &["link", "del", tunnel]).await?; // this node's address changed
        }
    }
    if !exists(tunnel) {
        run_it("ip", &["link", "add", tunnel, "type", "vxlan", "id", vni, "local", &mine_text, "dstport", PORT]).await?;
        info!("overlay: made the tunnel {tunnel} from {mine}");
    }
    // Full-size frames: with less, the bridge would take the smaller size
    // for itself and machines that send 1500 bytes would lose them.
    if std::fs::read_to_string(format!("/sys/class/net/{tunnel}/mtu")).ok().as_deref().map(str::trim) != Some("1500") {
        run_it("ip", &["link", "set", tunnel, "mtu", "1500"]).await?;
    }
    if !exists(&format!("{tunnel}/master")) {
        run_it("ip", &["link", "set", tunnel, "master", bridge]).await?;
    }
    run_it("ip", &["link", "set", tunnel, "up"]).await.map(|_| ())
}

/// The other members as the tunnel's far ends: what is for everyone, or
/// for a machine not seen yet, goes to each of them.
async fn far_ends_are(others: &BTreeSet<Ipv4Addr>) -> Result<(), String> {
    far_ends_on(TUNNEL, others).await
}

pub(crate) async fn far_ends_on(tunnel: &str, others: &BTreeSet<Ipv4Addr>) -> Result<(), String> {
    let shown = run_it("bridge", &["-j", "fdb", "show", "dev", tunnel]).await?;
    let have = far_ends(&serde_json::from_str(&shown).unwrap_or_default());
    for gone in have.difference(others) {
        run_it("bridge", &["fdb", "del", EVERYONE, "dev", tunnel, "dst", &gone.to_string()]).await?;
        info!("overlay: {gone} is no longer at the far end of the tunnel");
    }
    for new in others.difference(&have) {
        run_it("bridge", &["fdb", "append", EVERYONE, "dev", tunnel, "dst", &new.to_string()]).await?;
        info!("overlay: {new} is at the far end of the tunnel");
    }
    Ok(())
}

/// The gateway stays on its node: nothing with its hardware address comes
/// in or goes out through the tunnel. Without this every node would answer
/// for the gateway and a machine would go out through whichever spoke last.
async fn gateway_stays_home(gateway: Ipv4Addr) -> Result<(), String> {
    gateway_stays_home_on(TUNNEL, gateway).await
}

pub(crate) async fn gateway_stays_home_on(tunnel: &str, gateway: Ipv4Addr) -> Result<(), String> {
    let mac = gateway_mac(gateway);
    let _ = run_it("tc", &["qdisc", "add", "dev", tunnel, "clsact"]).await; // already there: fine
    for way in ["ingress", "egress"] {
        run_it("tc", &["filter", "replace", "dev", tunnel, way, "pref", "10", "handle", "1", "protocol", "all", "flower", "src_mac", &mac, "action", "drop"]).await?;
    }
    Ok(())
}

/// The tunnel's port open to the members and to nobody else.
pub(crate) async fn port_is_for(others: &BTreeSet<Ipv4Addr>) -> Result<(), String> {
    let (strict, shut_out) = crate::crypt::gate();
    chain_is(CHAIN, PORT, &port_lines(others, &strict, &shut_out)).await
}

/// What comes in for the UDP port `port` goes through `chain`, which says
/// exactly `lines`.
pub(crate) async fn chain_is(chain: &str, port: &str, lines: &[String]) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let jump = ["INPUT", "-p", "udp", "--dport", port, "-j", chain];
    let stands = run_it("iptables", &["-S", chain]).await.is_ok_and(|listing| chain_stands(chain, &listing, lines));
    if stands && run_it("iptables", &[&["-C"], &jump[..]].concat()).await.is_ok() {
        return Ok(());
    }
    let mut restore = tokio::process::Command::new("iptables-restore")
        .arg("--noflush")
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("running iptables-restore: {e}"))?;
    if let Some(mut stdin) = restore.stdin.take() {
        stdin.write_all(chain_rules(chain, lines).as_bytes()).await.map_err(|e| e.to_string())?;
    }
    let out = restore.wait_with_output().await.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("iptables-restore: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    if run_it("iptables", &[&["-C"], &jump[..]].concat()).await.is_err() {
        run_it("iptables", &[&["-I"], &jump[..]].concat()).await?;
    }
    Ok(())
}

/// The chain of the UDP port `port` taken away, if it is there.
pub(crate) async fn chain_gone(chain: &str, port: &str) {
    let jump = ["INPUT", "-p", "udp", "--dport", port, "-j", chain];
    if run_it("iptables", &[&["-C"], &jump[..]].concat()).await.is_ok() {
        let _ = run_it("iptables", &[&["-D"], &jump[..]].concat()).await;
        let _ = run_it("iptables", &["-F", chain]).await;
        let _ = run_it("iptables", &["-X", chain]).await;
    }
}

async fn put_up(mine: Ipv4Addr, others: &BTreeSet<Ipv4Addr>) -> Result<(), String> {
    let gateway = crate::vmnet::gateway();
    bridge(gateway).await?;
    port_is_for(others).await?;
    tunnel(mine).await?;
    gateway_stays_home(gateway).await?;
    far_ends_are(others).await
}

async fn take_down() {
    if exists(TUNNEL) {
        let _ = run_it("ip", &["link", "del", TUNNEL]).await;
        info!("overlay: removed the tunnel {TUNNEL}");
    }
    chain_gone(CHAIN, PORT).await;
}

/// Tell the other nodes that a machine is on this one now, so that what
/// they send to it comes here at once and not to where it was.
pub fn announce(mac: &str) {
    if on() && exists(TUNNEL) {
        if let Err(e) = crate::networks::tell_where(mac, TUNNEL) {
            warn!("overlay: could not tell the other nodes where a machine is: {e}");
        }
    }
}

/// Runs for the life of the API: keeps this node's end of the tunnel as the
/// cluster's membership says, and says in the record how it stands.
pub async fn run() {
    let mut last: Option<Value> = None;
    // Whatever an earlier run left is cleared once, not looked for forever.
    let mut may_be_up = true;
    let mut unknown_for = 0u32;
    loop {
        let cluster = if on() { crate::cluster::current().await } else { None };
        let Some(cluster) = cluster else {
            if may_be_up {
                take_down().await;
                may_be_up = false;
                last = None;
            }
            tokio::time::sleep(EVERY).await;
            continue;
        };
        may_be_up = true;
        let status = cluster.status();
        let ends = ends(&status.members, cluster.id());
        // Just started, the node does not know the members yet: that is not
        // a fault to report, unless it stays so.
        unknown_for = if ends.is_none() { unknown_for + 1 } else { 0 };
        if (1..=PATIENCE).contains(&unknown_for) {
            tokio::time::sleep(EVERY).await;
            continue;
        }
        let state = match ends {
            None => json!({ "state": "error", "why": "this node's own address is not among the members'" }),
            Some((mine, others)) => match put_up(mine, &others).await {
                Ok(()) => json!({ "state": "up", "address": mine, "others": others, "mtu": GUEST_MTU }),
                Err(why) => json!({ "state": "error", "address": mine, "why": why }),
            },
        };
        if last.as_ref() != Some(&state) {
            match state["state"].as_str() {
                Some("up") => note(Level::Info, None, format!("The machines' network reaches the other nodes: tunnel from {} to {} of them.", state["address"].as_str().unwrap_or("?"), state["others"].as_array().map_or(0, Vec::len))),
                _ => note(Level::Error, None, format!("The machines' network does not reach the other nodes from here: {}", state["why"].as_str().unwrap_or("?"))),
            }
            last = Some(state.clone());
        }
        if status.has_quorum && cluster.get(&key(cluster.id())).await.as_ref() != Some(&state) {
            let _ = cluster.write(Command::Put { key: key(cluster.id()), value: state }).await;
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// `GET /api/cluster/overlay`: how the machines' network stands on each
/// member.
pub async fn get() -> axum::Json<Value> {
    let gateway = crate::vmnet::gateway();
    let mut nodes = Vec::new();
    if let Some(cluster) = crate::cluster::current().await {
        for member in cluster.status().members {
            let state = cluster.get(&key(member.id)).await.unwrap_or_else(|| json!({ "state": "unknown" }));
            nodes.push(json!({ "id": member.id, "name": crate::timing::name_of(&cluster, member.id).await, "overlay": state }));
        }
    }
    axum::Json(json!({
        "on": on(),
        "network": crate::vmnet::cidr(),
        "gateway": gateway,
        "gateway_mac": gateway_mac(gateway),
        "guest_mtu": GUEST_MTU,
        "encrypted": match crate::cluster::current().await {
            Some(cluster) => crate::crypt::whole(&cluster).await,
            None => false,
        },
        "nodes": nodes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machines_network_is_not_one_the_node_is_on() {
        let shown = json!([
            { "ifname": "lo", "addr_info": [{ "local": "127.0.0.1", "prefixlen": 8 }] },
            { "ifname": "vmbr0", "addr_info": [{ "local": "10.100.0.50", "prefixlen": 24 }] },
            { "ifname": "caiman0", "addr_info": [{ "local": "10.100.0.1", "prefixlen": 24 }] },
        ]);
        let held = addresses(&shown);
        assert_eq!(held.len(), 3);
        assert_eq!(same_network_elsewhere(&held, "10.100.0.1".parse().unwrap()).as_deref(), Some("10.100.0.50 (vmbr0)"));
        // Its own bridge is no other place, and another /24 is free.
        assert_eq!(same_network_elsewhere(&held, "10.102.0.1".parse().unwrap()), None);
        assert_eq!(same_network_elsewhere(&held[2..], "10.100.0.1".parse().unwrap()), None);
    }

    fn member(id: u64, addr: &str) -> Member {
        Member { id, addr: addr.into(), voter: true, leader: false, responding: None }
    }

    #[test]
    fn the_tunnel_goes_from_this_node_to_every_other_member() {
        let members = [member(1, "http://10.0.0.1:8765"), member(2, "http://10.0.0.2:8765"), member(3, "10.0.0.3:8765")];
        let (mine, others) = ends(&members, 2).unwrap();
        assert_eq!(mine, Ipv4Addr::new(10, 0, 0, 2));
        assert_eq!(others, BTreeSet::from([Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 3)]));
        // Alone in the cluster: a tunnel with no far end, ready for the next member.
        assert_eq!(ends(&members[..1], 1).unwrap().1, BTreeSet::new());
        // Not among the members, or a member with a name instead of an address: nothing to build on.
        assert_eq!(ends(&members, 9), None);
        assert_eq!(ends(&[member(1, "http://node-a:8765")], 1), None);
    }

    #[test]
    fn the_gateway_has_one_hardware_address_whatever_the_node() {
        assert_eq!(gateway_mac(Ipv4Addr::new(10, 101, 0, 1)), "02:c0:0a:65:00:01");
        // Locally administered, and not in the range machines get theirs from.
        assert!(gateway_mac(Ipv4Addr::new(192, 168, 7, 1)).starts_with("02:c0:"));
    }

    #[test]
    fn only_the_entries_for_everyone_say_where_the_tunnel_leads() {
        let fdb = json!([
            { "mac": "00:00:00:00:00:00", "ifname": "caiman-vx", "dst": "10.0.0.2", "state": "permanent" },
            { "mac": "02:ca:11:22:33:44", "ifname": "caiman-vx", "dst": "10.0.0.3" },
            { "mac": "00:00:00:00:00:00", "ifname": "caiman-vx", "dst": "10.0.0.3", "state": "permanent" },
            { "mac": "aa:bb:cc:dd:ee:ff", "ifname": "caiman-vx", "master": "caiman0" },
        ]);
        assert_eq!(far_ends(&fdb), BTreeSet::from([Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 3)]));
        assert_eq!(far_ends(&json!(null)), BTreeSet::new());
    }

    #[test]
    fn the_port_is_open_to_members_and_shut_to_the_rest() {
        let none = BTreeSet::new();
        let two = BTreeSet::from([Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 3)]);
        let rules = chain_rules(CHAIN, &port_lines(&two, &none, &none));
        let lines: Vec<&str> = rules.lines().collect();
        assert_eq!(lines, ["*filter", ":CAIMAN-OVERLAY - [0:0]", "-A CAIMAN-OVERLAY -s 10.0.0.2/32 -j ACCEPT", "-A CAIMAN-OVERLAY -s 10.0.0.3/32 -j ACCEPT", "-A CAIMAN-OVERLAY -j DROP", "COMMIT"]);
        // With nobody else in the cluster, nobody gets in.
        assert_eq!(chain_rules(CHAIN, &port_lines(&none, &none, &none)).lines().nth(2), Some("-A CAIMAN-OVERLAY -j DROP"));
    }

    #[test]
    fn a_node_that_encrypts_gets_in_only_encrypted_and_one_shut_out_not_at_all() {
        let three = BTreeSet::from([Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 3), Ipv4Addr::new(10, 0, 0, 4)]);
        let lines = port_lines(&three, &BTreeSet::from([Ipv4Addr::new(10, 0, 0, 2)]), &BTreeSet::from([Ipv4Addr::new(10, 0, 0, 4)]));
        assert_eq!(lines, ["-s 10.0.0.2/32 -i ciwg0 -j ACCEPT", "-s 10.0.0.3/32 -j ACCEPT", "-j DROP"]);
        // As iptables lists it back.
        assert!(chain_stands(CHAIN, "-N CAIMAN-OVERLAY\n-A CAIMAN-OVERLAY -s 10.0.0.2/32 -i ciwg0 -j ACCEPT\n-A CAIMAN-OVERLAY -s 10.0.0.3/32 -j ACCEPT\n-A CAIMAN-OVERLAY -j DROP\n", &lines));
    }

    #[test]
    fn rules_that_already_say_it_are_left_alone() {
        let none = BTreeSet::new();
        let lines = |of: &[u8]| port_lines(&of.iter().map(|n| Ipv4Addr::new(10, 0, 0, *n)).collect(), &none, &none);
        let listing = "-N CAIMAN-OVERLAY\n-A CAIMAN-OVERLAY -s 10.0.0.2/32 -j ACCEPT\n-A CAIMAN-OVERLAY -s 10.0.0.3/32 -j ACCEPT\n-A CAIMAN-OVERLAY -j DROP\n";
        assert!(chain_stands(CHAIN, listing, &lines(&[2, 3])));
        // A member gone, a member more, or the closing rule missing: written again.
        assert!(!chain_stands(CHAIN, listing, &lines(&[2])));
        assert!(!chain_stands(CHAIN, listing, &lines(&[2, 3, 4])));
        assert!(!chain_stands(CHAIN, "-N CAIMAN-OVERLAY\n-A CAIMAN-OVERLAY -s 10.0.0.2/32 -j ACCEPT\n-A CAIMAN-OVERLAY -s 10.0.0.3/32 -j ACCEPT\n", &lines(&[2, 3])));
        assert!(!chain_stands(CHAIN, "", &lines(&[2, 3])));
    }
}
