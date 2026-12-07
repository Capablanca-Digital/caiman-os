//! An address for the cluster, that is always on a node that is up.
//!
//! Every node serves the console and answers for the whole cluster, but
//! each at its own address: lose the node you came in through and the
//! console is gone, with the cluster still there. The cluster can be given
//! an address of its own. The leader holds it; when the leader is lost the
//! cluster elects another within seconds and the new one takes the address.
//! A node that no longer leads a majority lets go of it.
//!
//! The address is put on the interface with a short lifetime and renewed
//! while this node should hold it. If the API dies without a word, the
//! kernel removes the address by itself when the lifetime runs out, so a
//! node that is no longer the leader does not go on answering for it.

use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};

const KEY: &str = "cluster/address";
/// How long the kernel keeps the address without a renewal.
const LIFETIME_SECS: u32 = 10;
const RENEW_EVERY: Duration = Duration::from_secs(1);
/// Neighbours are told again now and then, for a switch that forgot.
const TELL_AGAIN_EVERY: Duration = Duration::from_secs(60);

/// The interface the address is on, while this node holds it.
static HELD: Mutex<Option<(Ipv4Addr, String)>> = Mutex::new(None);

async fn stored(cluster: &Cluster) -> Option<Ipv4Addr> {
    cluster.get(KEY).await.and_then(|v| v.as_str().and_then(|s| s.parse().ok()))
}

/// Whether this node should hold the address: it leads, and a majority
/// follows it. A leader cut off from the majority is not the one the
/// cluster's address should lead to.
fn should_hold(leader: Option<u64>, me: u64, has_quorum: bool) -> bool {
    has_quorum && leader == Some(me)
}

/// The interface whose network contains `ip`, from `ip -j -4 addr show`.
fn interface_for(ip: Ipv4Addr, interfaces: &Value) -> Option<String> {
    let wanted = u32::from(ip);
    for interface in interfaces.as_array()? {
        let Some(name) = interface["ifname"].as_str() else { continue };
        for addr in interface["addr_info"].as_array().into_iter().flatten() {
            let (Some(local), Some(len)) = (addr["local"].as_str().and_then(|s| s.parse::<Ipv4Addr>().ok()), addr["prefixlen"].as_u64()) else {
                continue;
            };
            // Not the address itself, left from before: that says nothing
            // about which network it belongs on.
            if len == 0 || len >= 32 || local == ip {
                continue;
            }
            let mask = u32::MAX << (32 - len as u32);
            if u32::from(local) & mask == wanted & mask {
                return Some(name.to_string());
            }
        }
    }
    None
}

async fn ip_command(args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("ip").args(args).output().await.map_err(|e| format!("running ip: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Put the address on `interface`, or renew it there.
async fn put_on(ip: Ipv4Addr, interface: &str) -> Result<(), String> {
    let lifetime = LIFETIME_SECS.to_string();
    ip_command(&["addr", "replace", &format!("{ip}/32"), "dev", interface, "valid_lft", &lifetime, "preferred_lft", &lifetime]).await.map(|_| ())
}

async fn take_off(ip: Ipv4Addr, interface: &str) {
    if let Err(e) = ip_command(&["addr", "del", &format!("{ip}/32"), "dev", interface]).await {
        warn!("address: {ip} could not be removed from {interface}: {e}; the kernel drops it within {LIFETIME_SECS}s");
    }
}

/// Tell the network that the address is here now: an unsolicited ARP, which
/// makes switches and neighbours forget where it was.
pub(crate) fn tell_the_neighbours(ip: Ipv4Addr, interface: &str) -> std::io::Result<()> {
    let mac_text = std::fs::read_to_string(format!("/sys/class/net/{interface}/address"))?;
    let mac: Vec<u8> = mac_text.trim().split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
    if mac.len() != 6 || mac.iter().all(|b| *b == 0) {
        return Ok(()); // loopback, or something with no neighbours to tell
    }
    let frame = arp_announcement(ip, mac[..].try_into().unwrap());
    let name = std::ffi::CString::new(interface).map_err(std::io::Error::other)?;
    // SAFETY: plain libc calls on values owned here; the socket is closed
    // on every path.
    unsafe {
        let index = libc::if_nametoindex(name.as_ptr());
        if index == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let protocol = (libc::ETH_P_ARP as u16).to_be();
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
            let sent = libc::sendto(
                fd,
                frame.as_ptr().cast(),
                frame.len(),
                0,
                (&to as *const libc::sockaddr_ll).cast(),
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            );
            if sent < 0 {
                result = Err(std::io::Error::last_os_error());
                break;
            }
        }
        libc::close(fd);
        result
    }
}

/// An ARP request for `ip` from `ip`, to everyone: "this address is at
/// this hardware address".
fn arp_announcement(ip: Ipv4Addr, mac: [u8; 6]) -> [u8; 42] {
    let mut f = [0u8; 42];
    f[0..6].copy_from_slice(&[0xff; 6]); // to everyone
    f[6..12].copy_from_slice(&mac);
    f[12..14].copy_from_slice(&[0x08, 0x06]); // ARP
    f[14..16].copy_from_slice(&[0x00, 0x01]); // Ethernet
    f[16..18].copy_from_slice(&[0x08, 0x00]); // IPv4
    f[18] = 6;
    f[19] = 4;
    f[20..22].copy_from_slice(&[0x00, 0x01]); // request
    f[22..28].copy_from_slice(&mac);
    f[28..32].copy_from_slice(&ip.octets());
    // target hardware address: unknown, zeros
    f[38..42].copy_from_slice(&ip.octets());
    f
}

/// Let go of the address now. Called when the API is being stopped, so the
/// next leader's claim to it is not contested for the kernel's lifetime.
pub async fn let_go() {
    let held = HELD.lock().unwrap().take();
    if let Some((ip, interface)) = held {
        take_off(ip, &interface).await;
        info!("address: let go of {ip}");
    }
}

/// Runs for the life of the API.
pub async fn run() {
    let mut told_at: Option<Instant> = None;
    let mut said_no_interface = false;
    loop {
        tokio::time::sleep(RENEW_EVERY).await;
        let wanted = match crate::cluster::current().await {
            Some(cluster) => {
                let status = cluster.status();
                match stored(&cluster).await {
                    Some(ip) if should_hold(status.leader, cluster.id(), status.has_quorum) => Some(ip),
                    _ => None,
                }
            }
            None => None,
        };
        let held = HELD.lock().unwrap().clone();
        match (wanted, held) {
            (None, None) => {}
            (None, Some(_)) => {
                let_go().await;
                note(Level::Info, None, "This node no longer leads the cluster, or the cluster's address was removed. It let go of the address.");
            }
            (Some(ip), Some((have, interface))) if ip == have => {
                if let Err(e) = put_on(ip, &interface).await {
                    warn!("address: {ip} could not be renewed on {interface}: {e}");
                    *HELD.lock().unwrap() = None;
                    continue;
                }
                if told_at.is_none_or(|at| at.elapsed() >= TELL_AGAIN_EVERY) {
                    let _ = tell_the_neighbours(ip, &interface);
                    told_at = Some(Instant::now());
                }
            }
            (Some(ip), held) => {
                // Another address than the one held: the old one goes.
                if held.is_some() {
                    let_go().await;
                }
                let interfaces = ip_command(&["-j", "-4", "addr", "show"]).await.ok().and_then(|out| serde_json::from_str::<Value>(&out).ok());
                let Some(interface) = interfaces.as_ref().and_then(|all| interface_for(ip, all)) else {
                    if !said_no_interface {
                        note(
                            Level::Error,
                            None,
                            format!("This node leads the cluster and cannot take the cluster's address {ip}: none of its interfaces is on that network."),
                        );
                        said_no_interface = true;
                    }
                    continue;
                };
                said_no_interface = false;
                match put_on(ip, &interface).await {
                    Ok(()) => {
                        *HELD.lock().unwrap() = Some((ip, interface.clone()));
                        if let Err(e) = tell_the_neighbours(ip, &interface) {
                            warn!("address: the network could not be told that {ip} is here now: {e}");
                        }
                        told_at = Some(Instant::now());
                        info!("address: {ip} is on {interface}");
                        note(Level::Info, None, format!("The cluster's address {ip} is now on this node, which leads the cluster."));
                    }
                    Err(e) => warn!("address: {ip} could not be put on {interface}: {e}"),
                }
            }
        }
    }
}

async fn described(cluster: &Cluster) -> Value {
    describe(cluster, stored(cluster).await).await
}

async fn describe(cluster: &Cluster, ip: Option<Ipv4Addr>) -> Value {
    let status = cluster.status();
    let holder = match (ip, status.leader) {
        (Some(_), Some(leader)) if status.has_quorum => Some(crate::timing::name_of(cluster, leader).await),
        _ => None,
    };
    json!({ "clustered": true, "address": ip.map(|ip| ip.to_string()), "heldBy": holder })
}

/// `GET /api/cluster/address`
pub async fn get() -> Json<Value> {
    match crate::cluster::current().await {
        Some(cluster) => Json(described(&cluster).await),
        None => Json(json!({ "clustered": false })),
    }
}

#[derive(Deserialize)]
pub struct Ask {
    /// The address, or nothing to remove it.
    address: Option<String>,
}

/// Why `ip` cannot be the cluster's address, if it cannot.
fn unusable(ip: Ipv4Addr, members: &[String]) -> Option<String> {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_link_local() {
        return Some(format!("{ip} is not an address a cluster can be reached at"));
    }
    let text = ip.to_string();
    let taken = members.iter().any(|addr| {
        let rest = addr.split_once("://").map(|(_, r)| r).unwrap_or(addr);
        rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest) == text
    });
    taken.then(|| format!("{ip} is the address of a member; the cluster's address must be one that no machine has"))
}

/// `PUT /api/cluster/address`
pub async fn put(Json(ask): Json<Ask>) -> axum::response::Response {
    let refuse = |status: StatusCode, why: String| (status, Json(json!({ "error": why }))).into_response();
    let Some(cluster) = crate::cluster::current().await else {
        return refuse(StatusCode::BAD_REQUEST, "this node is in no cluster".into());
    };
    let change = match ask.address.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        None => Command::Delete { key: KEY.into() },
        Some(text) => {
            let Ok(ip) = text.parse::<Ipv4Addr>() else {
                return refuse(StatusCode::BAD_REQUEST, format!("{text} is not an IPv4 address, such as 10.0.0.50"));
            };
            let members: Vec<String> = cluster.status().members.into_iter().map(|m| m.addr).collect();
            if let Some(why) = unusable(ip, &members) {
                return refuse(StatusCode::BAD_REQUEST, why);
            }
            Command::Put { key: KEY.into(), value: json!(ip.to_string()) }
        }
    };
    // What was asked, to answer with: this node's copy of the record may
    // not hold it for a moment yet.
    let asked: Option<Ipv4Addr> = match &change {
        Command::Put { value, .. } => value.as_str().and_then(|s| s.parse().ok()),
        _ => None,
    };
    let removing = asked.is_none();
    if let Err(e) = cluster.write(change).await {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"));
    }
    if removing {
        note(Level::Info, None, "An administrator removed the cluster's address.");
    } else {
        note(Level::Info, None, format!("An administrator set the cluster's address to {}.", ask.address.as_deref().unwrap_or("").trim()));
    }
    Json(describe(&cluster, asked).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_leader_with_a_majority_holds_the_address() {
        assert!(should_hold(Some(7), 7, true));
        assert!(!should_hold(Some(7), 7, false), "a leader cut off from the majority");
        assert!(!should_hold(Some(8), 7, true));
        assert!(!should_hold(None, 7, true));
    }

    #[test]
    fn the_interface_is_the_one_on_the_address_s_network() {
        let interfaces = json!([
            { "ifname": "lo", "addr_info": [{ "local": "127.0.0.1", "prefixlen": 8 }] },
            { "ifname": "ens3", "addr_info": [{ "local": "10.100.0.43", "prefixlen": 24 }] },
            { "ifname": "caiman0", "addr_info": [{ "local": "10.101.0.1", "prefixlen": 24 }] },
        ]);
        let on = |ip: &str| interface_for(ip.parse().unwrap(), &interfaces);
        assert_eq!(on("10.100.0.250").as_deref(), Some("ens3"));
        assert_eq!(on("10.101.0.9").as_deref(), Some("caiman0"));
        assert_eq!(on("192.168.1.5"), None);
        // The address itself, left on an interface as a /32, places nothing.
        let left = json!([{ "ifname": "dummy0", "addr_info": [{ "local": "10.100.0.250", "prefixlen": 32 }] }]);
        assert_eq!(interface_for("10.100.0.250".parse().unwrap(), &left), None);
    }

    #[test]
    fn the_announcement_says_the_address_is_at_this_hardware_address() {
        let f = arp_announcement("10.100.0.250".parse().unwrap(), [2, 0xca, 1, 2, 3, 4]);
        assert_eq!(&f[0..6], &[0xff; 6]);
        assert_eq!(&f[6..12], &[2, 0xca, 1, 2, 3, 4]);
        assert_eq!(&f[12..14], &[0x08, 0x06]);
        assert_eq!(&f[20..22], &[0, 1]);
        assert_eq!(&f[22..28], &[2, 0xca, 1, 2, 3, 4]);
        assert_eq!(&f[28..32], &[10, 100, 0, 250], "sender");
        assert_eq!(&f[38..42], &[10, 100, 0, 250], "target: the same address");
    }

    #[test]
    fn a_member_s_own_address_cannot_be_the_cluster_s() {
        let members = vec!["http://10.100.0.43:8765".to_string(), "http://10.100.0.44:8765".to_string()];
        let why = |ip: &str| unusable(ip.parse().unwrap(), &members);
        assert!(why("10.100.0.250").is_none());
        assert!(why("10.100.0.44").unwrap().contains("member"));
        assert!(why("127.0.0.1").is_some());
        assert!(why("0.0.0.0").is_some());
        assert!(why("224.0.0.1").is_some());
    }
}
