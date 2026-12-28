//! What a node has to reach the outside with: its network cards, whether
//! each has a link and how fast, the bonds and the bridge they are in,
//! and where the node's own address sits.
//!
//! This only looks. Each node reads its own `/sys/class/net` and asks
//! `ip` for its addresses, and says what it found in the cluster's record
//! (`node/<id>/wiring`), so that any node can answer for all of them. A
//! node that has stopped saying is shown with what it said last, and when.

use std::time::Duration;

use axum::Json;
use caiman_cluster::Command;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One thing in `/sys/class/net` that matters to how the node reaches
/// the outside. The machines' taps and the internal network are left out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub name: String,
    /// `card` (a device of the node), `bond`, `bridge`, `vlan`, or `other`.
    pub kind: String,
    pub mac: String,
    pub mtu: u32,
    /// Set up by the system, whatever the cable says.
    pub up: bool,
    /// Whether it has a link: a cable with something at the other end.
    pub carrier: bool,
    /// Megabits a second, where the card says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mbps: Option<u32>,
    /// The bond or the bridge it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<String>,
    /// Of a bond: how its cards share the work (`active-backup`, `802.3ad`...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Of a bridge: whether it tells VLANs apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlans: Option<bool>,
    /// Its IPv4 addresses, with their prefix.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
}

/// A node's links and its way out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wiring {
    pub links: Vec<Link>,
    /// The bridge machines of the site's networks are put on, if the node has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<String>,
    /// Where the node sends what is not for its own networks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    /// The link that way out goes through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_through: Option<String>,
}

fn key(id: u64) -> String {
    format!("node/{id}/wiring")
}

/// Links that are not the node's way out: its own loop, the machines'
/// taps, the internal network between nodes and what containers make.
fn is_left_out(name: &str) -> bool {
    name == "lo" || ["caim", "cibr", "civx", "ciwg", "vxlan", "veth", "docker", "br-", "tap", "sit", "wg", "dummy", "bonding_masters"].iter().any(|p| name.starts_with(p))
}

fn said(dir: &str, what: &str) -> Option<String> {
    std::fs::read_to_string(format!("{dir}/{what}")).ok().map(|t| t.trim().to_string())
}

/// What `/sys/class/net` under `sys` says of the node's links, without
/// addresses.
pub fn links_in(sys: &str) -> Vec<Link> {
    let Ok(found) = std::fs::read_dir(sys) else { return Vec::new() };
    let mut links: Vec<Link> = found
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !is_left_out(name))
        .filter_map(|name| {
            let dir = format!("{sys}/{name}");
            let path = std::path::Path::new(&dir);
            if !path.is_dir() {
                return None;
            }
            let kind = if path.join("bridge").is_dir() {
                "bridge"
            } else if path.join("bonding").is_dir() {
                "bond"
            } else if path.join("device").exists() {
                "card"
            } else if name.contains('.') {
                "vlan"
            } else {
                "other"
            };
            // A card that is down has no carrier file to read: that is no link.
            let carrier = said(&dir, "carrier").is_some_and(|c| c == "1");
            let flags = said(&dir, "flags").and_then(|f| u32::from_str_radix(f.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
            let inside = std::fs::read_link(path.join("master")).ok().and_then(|to| to.file_name().map(|n| n.to_string_lossy().into_owned()));
            Some(Link {
                kind: kind.into(),
                mac: said(&dir, "address").unwrap_or_default(),
                mtu: said(&dir, "mtu").and_then(|m| m.parse().ok()).unwrap_or(0),
                up: flags & 1 == 1,
                carrier,
                // A card with no link, and a virtual one, say -1 or nothing.
                // A bridge says the speed of one of its ports, a machine's
                // tap among them: that is not how fast the node goes out.
                speed_mbps: said(&dir, "speed").and_then(|s| s.parse::<i64>().ok()).filter(|s| *s > 0).map(|s| s as u32).filter(|_| carrier && matches!(kind, "card" | "bond")),
                inside,
                mode: said(&dir, "bonding/mode").map(|m| m.split_whitespace().next().unwrap_or("").to_string()).filter(|m| !m.is_empty()),
                vlans: (kind == "bridge").then(|| said(&dir, "bridge/vlan_filtering").is_some_and(|v| v == "1")),
                addresses: Vec::new(),
                name,
            })
        })
        .collect();
    links.sort_by(|a, b| a.name.cmp(&b.name));
    links
}

/// The IPv4 addresses `ip -j -4 addr` told of, by link.
pub fn addresses_in(told: &str) -> Vec<(String, String)> {
    let Ok(Value::Array(links)) = serde_json::from_str::<Value>(told) else { return Vec::new() };
    let mut out = Vec::new();
    for link in &links {
        let Some(name) = link["ifname"].as_str() else { continue };
        for a in link["addr_info"].as_array().into_iter().flatten() {
            if let (Some(ip), Some(prefix)) = (a["local"].as_str(), a["prefixlen"].as_u64()) {
                out.push((name.to_string(), format!("{ip}/{prefix}")));
            }
        }
    }
    out
}

/// The way out `ip -j -4 route show default` told of: where to, and
/// through which link. The first, when there are several.
pub fn gateway_in(told: &str) -> Option<(String, String)> {
    let routes: Value = serde_json::from_str(told).ok()?;
    let first = routes.as_array()?.first()?;
    Some((first["gateway"].as_str()?.to_string(), first["dev"].as_str()?.to_string()))
}

async fn ip(args: &[&str]) -> String {
    match tokio::process::Command::new("ip").args(args).output().await {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

/// What this node has, now.
pub async fn here() -> Wiring {
    let mut links = links_in(&crate::networks::sys());
    for (name, address) in addresses_in(&ip(&["-j", "-4", "addr", "show"]).await) {
        if let Some(link) = links.iter_mut().find(|l| l.name == name) {
            link.addresses.push(address);
        }
    }
    let way = gateway_in(&ip(&["-j", "-4", "route", "show", "default"]).await);
    Wiring {
        links,
        bridge: crate::networks::carrier_here().map(|c| c.bridge),
        gateway: way.as_ref().map(|(to, _)| to.clone()),
        gateway_through: way.map(|(_, through)| through),
    }
}

/// Runs for the life of the API: says in the record what this node has,
/// when it is not what the record holds.
pub async fn run() {
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            if cluster.status().has_quorum {
                let mine = here().await;
                let stored: Option<Wiring> = cluster.get(&key(cluster.id())).await.and_then(|v| serde_json::from_value(v["wiring"].clone()).ok());
                if stored.as_ref() != Some(&mine) {
                    let value = json!({ "wiring": mine, "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true) });
                    let _ = cluster.write(Command::Put { key: key(cluster.id()), value }).await;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
}

/// `GET /api/nodes/network`: every node's links, each as that node said
/// them. This node's own are read now.
pub async fn list() -> Json<Value> {
    let mine = here().await;
    let Some(cluster) = crate::cluster::current().await else {
        let name = sysinfo::System::host_name().unwrap_or_else(|| "this node".into());
        return Json(json!({ "nodes": [{ "node": name, "wiring": mine }] }));
    };
    let mut nodes = Vec::new();
    for member in cluster.status().members {
        let name = crate::timing::name_of(&cluster, member.id).await;
        if member.id == cluster.id() {
            nodes.push(json!({ "node": name, "wiring": mine }));
            continue;
        }
        match cluster.get(&key(member.id)).await {
            Some(said) => {
                let mut entry = json!({ "node": name, "wiring": said["wiring"], "saidAt": said["at"] });
                // Only the leader knows who it is hearing from.
                if member.responding == Some(false) {
                    entry["notResponding"] = json!(true);
                }
                nodes.push(entry);
            }
            // A node of a version that does not say, or that has not said yet.
            None => nodes.push(json!({ "node": name, "wiring": Value::Null })),
        }
    }
    nodes.sort_by(|a, b| a["node"].as_str().cmp(&b["node"].as_str()));
    Json(json!({ "nodes": nodes }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(dir: &std::path::Path, what: &str, text: &str) {
        let path = dir.join(what);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn sys() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-wiring-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_node_with_two_cards_in_a_bond_under_the_bridge_is_read_as_it_is() {
        let sys = sys();
        for (card, carrier, speed) in [("eno1", "1", "10000"), ("eno2", "0", "-1")] {
            put(&sys, &format!("{card}/address"), "aa:bb:cc:00:00:01\n");
            put(&sys, &format!("{card}/mtu"), "9000\n");
            put(&sys, &format!("{card}/flags"), "0x1103\n");
            put(&sys, &format!("{card}/carrier"), carrier);
            put(&sys, &format!("{card}/speed"), speed);
            put(&sys, &format!("{card}/device/vendor"), "0x8086");
            std::os::unix::fs::symlink("../bond0", sys.join(card).join("master")).unwrap();
        }
        put(&sys, "bond0/address", "aa:bb:cc:00:00:01\n");
        put(&sys, "bond0/mtu", "9000\n");
        put(&sys, "bond0/flags", "0x1503\n");
        put(&sys, "bond0/carrier", "1");
        put(&sys, "bond0/speed", "10000");
        put(&sys, "bond0/bonding/mode", "active-backup 1\n");
        std::os::unix::fs::symlink("../vmbr0", sys.join("bond0").join("master")).unwrap();
        put(&sys, "vmbr0/address", "aa:bb:cc:00:00:01\n");
        put(&sys, "vmbr0/mtu", "9000\n");
        put(&sys, "vmbr0/flags", "0x1003\n");
        put(&sys, "vmbr0/carrier", "1");
        // What a bridge says of its speed is a tap's: not told.
        put(&sys, "vmbr0/speed", "10");
        put(&sys, "vmbr0/bridge/vlan_filtering", "1\n");
        // Not the node's way out: none of these is told of.
        for other in ["lo", "caim12345678", "caim123456-1", "caiman0", "cibr1000", "civx1000", "ciwg0", "vxlan77", "bonding_masters"] {
            put(&sys, &format!("{other}/mtu"), "1500");
        }

        let links = links_in(sys.to_str().unwrap());
        assert_eq!(links.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["bond0", "eno1", "eno2", "vmbr0"]);
        let of = |name: &str| links.iter().find(|l| l.name == name).unwrap();
        assert_eq!((of("eno1").kind.as_str(), of("eno1").carrier, of("eno1").speed_mbps, of("eno1").inside.as_deref()), ("card", true, Some(10000), Some("bond0")));
        // No cable: no link and no speed, though the system set it up.
        assert_eq!((of("eno2").up, of("eno2").carrier, of("eno2").speed_mbps), (true, false, None));
        assert_eq!((of("bond0").kind.as_str(), of("bond0").mode.as_deref(), of("bond0").inside.as_deref()), ("bond", Some("active-backup"), Some("vmbr0")));
        assert_eq!((of("vmbr0").kind.as_str(), of("vmbr0").vlans, of("vmbr0").mtu, of("vmbr0").speed_mbps), ("bridge", Some(true), 9000, None));
        assert_eq!(of("eno1").vlans, None);
        let _ = std::fs::remove_dir_all(sys);
    }

    #[test]
    fn a_card_that_is_down_has_no_link() {
        let sys = sys();
        put(&sys, "eth1/address", "aa:bb:cc:00:00:02");
        put(&sys, "eth1/mtu", "1500");
        put(&sys, "eth1/flags", "0x1002");
        put(&sys, "eth1/device/vendor", "0x1af4");
        // The kernel refuses to say the carrier of a card that is down: no file to read here.
        let links = links_in(sys.to_str().unwrap());
        assert_eq!((links[0].up, links[0].carrier, links[0].speed_mbps, links[0].inside.clone()), (false, false, None, None));
        let _ = std::fs::remove_dir_all(sys);
    }

    #[test]
    fn addresses_and_the_way_out_are_taken_from_what_ip_says() {
        let told = r#"[{"ifindex":1,"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
            {"ifindex":4,"ifname":"vmbr0","addr_info":[{"family":"inet","local":"10.100.0.43","prefixlen":24},{"family":"inet","local":"10.100.0.250","prefixlen":24}]},
            {"ifindex":2,"ifname":"eno1","addr_info":[]}]"#;
        assert_eq!(addresses_in(told), [("lo".to_string(), "127.0.0.1/8".to_string()), ("vmbr0".into(), "10.100.0.43/24".into()), ("vmbr0".into(), "10.100.0.250/24".into())]);
        assert_eq!(gateway_in(r#"[{"dst":"default","gateway":"10.100.0.1","dev":"vmbr0","flags":[]}]"#), Some(("10.100.0.1".into(), "vmbr0".into())));
        assert_eq!(gateway_in("[]"), None);
        assert_eq!(gateway_in(""), None);
        assert!(addresses_in("not json").is_empty());
    }
}
