//! The graphics cards of the nodes, and whether each one could be handed
//! whole to a machine. This only looks: nothing is unbound, bound or
//! given here.
//!
//! Each node reads its own `/sys`, so any maker's card is seen, with or
//! without its driver, and nothing has to be installed for it. A card can
//! be handed over only if the node's IOMMU is on and the card does not
//! share its IOMMU group with something the node needs; when it cannot,
//! the answer says why in words.

use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Where `/sys` is. Another place only in tests.
fn sys() -> PathBuf {
    std::env::var_os("CAIMAN_SYS_ROOT").map(Into::into).unwrap_or_else(|| "/sys".into())
}

/// How a card stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Standing {
    /// The node's own system uses it, and it could be handed over.
    Node,
    /// Taken from the node's system (`vfio-pci` holds it), with no machine.
    Free,
    /// It cannot be handed over as things are; `why` says what is in the way.
    Cannot,
}

/// One graphics card of one node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    /// `<node>/<pci address>`: nodo-1/0000:01:00.0.
    pub id: String,
    pub node: String,
    /// `0000:01:00.0`.
    pub address: String,
    /// `10de:2330`.
    pub ids: String,
    /// The maker in words, where it is one of the three that make them.
    pub maker: String,
    /// Its name, where the node has a list of names to read it from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The driver that holds it now, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// Its IOMMU group, when the node's IOMMU is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iommu_group: Option<u32>,
    /// What else is in that group and goes wherever the card goes.
    pub with: Vec<String>,
    /// The node shows its own screen on it.
    pub screen: bool,
    pub standing: Standing,
    /// For `cannot`: what is in the way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

fn text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|t| t.trim().to_string())
}

fn hex(path: &Path) -> Option<u32> {
    u32::from_str_radix(text(path)?.trim_start_matches("0x"), 16).ok()
}

/// The last part of where a link points: the driver's name, the group's number.
fn link_name(path: &Path) -> Option<String> {
    std::fs::read_link(path).ok()?.file_name()?.to_str().map(str::to_string)
}

fn maker(vendor: u32) -> String {
    match vendor {
        0x10de => "NVIDIA".into(),
        0x1002 | 0x1022 => "AMD".into(),
        0x8086 => "Intel".into(),
        other => format!("maker {other:04x}"),
    }
}

/// The card's name out of a `pci.ids` list, where the node has one.
fn model(vendor: u32, device: u32) -> Option<String> {
    let list = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids", "/usr/share/pci.ids"].iter().find_map(|p| std::fs::read_to_string(p).ok())?;
    named(&list, vendor, device)
}

fn named(list: &str, vendor: u32, device: u32) -> Option<String> {
    let (maker, device) = (format!("{vendor:04x}"), format!("\t{device:04x}  "));
    let mut inside = false;
    for line in list.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if !line.starts_with('\t') {
            inside = line.starts_with(&maker);
        } else if inside && !line.starts_with("\t\t") {
            if let Some(name) = line.strip_prefix(&device) {
                return Some(name.trim().to_string());
            }
        }
    }
    None
}

/// `0000:01:00.1` is another function of the card at `0000:01:00.0`: its
/// sound, its USB port. It goes with the card and is in nobody's way.
fn same_card(a: &str, b: &str) -> bool {
    a.rsplit_once('.').map(|(slot, _)| slot) == b.rsplit_once('.').map(|(slot, _)| slot)
}

/// What a device is, by its class: `0x030000` is a screen card, `0x0604..` a bridge.
fn class_of(root: &Path, address: &str) -> u32 {
    hex(&root.join("bus/pci/devices").join(address).join("class")).unwrap_or(0)
}

/// Is the node's IOMMU on: does it keep any group.
fn iommu_on(root: &Path) -> bool {
    std::fs::read_dir(root.join("kernel/iommu_groups")).map(|mut d| d.next().is_some()).unwrap_or(false)
}

/// The graphics cards under `root`, as the node `node` sees them.
pub fn cards_under(root: &Path, node: &str) -> Vec<Card> {
    let Ok(devices) = std::fs::read_dir(root.join("bus/pci/devices")) else { return Vec::new() };
    let iommu = iommu_on(root);
    let mut cards = Vec::new();
    for entry in devices.flatten() {
        let address = entry.file_name().to_string_lossy().to_string();
        let dir = entry.path();
        // Display controllers: VGA, 3D and the rest of class 03.
        if class_of(root, &address) >> 16 != 0x03 {
            continue;
        }
        // A card's second function of the same class is the same card.
        if !address.ends_with(".0") && root.join("bus/pci/devices").join(format!("{}.0", address.rsplit_once('.').map(|(s, _)| s).unwrap_or(""))).exists() {
            continue;
        }
        let (vendor, device) = (hex(&dir.join("vendor")).unwrap_or(0), hex(&dir.join("device")).unwrap_or(0));
        let driver = link_name(&dir.join("driver"));
        let group = link_name(&dir.join("iommu_group")).and_then(|g| g.parse::<u32>().ok());
        let screen = text(&dir.join("boot_vga")).as_deref() == Some("1");
        let mut with = Vec::new();
        let mut strangers = Vec::new();
        if let Some(group) = group {
            if let Ok(members) = std::fs::read_dir(root.join("kernel/iommu_groups").join(group.to_string()).join("devices")) {
                for member in members.flatten() {
                    let other = member.file_name().to_string_lossy().to_string();
                    if other == address {
                        continue;
                    }
                    // A bridge above the card is how it is reached, not something given away.
                    if same_card(&other, &address) {
                        with.push(other);
                    } else if class_of(root, &other) >> 8 != 0x0604 {
                        strangers.push(other);
                    }
                }
            }
        }
        with.sort();
        strangers.sort();
        let why = if !iommu {
            Some("the node's IOMMU is off: switch on VT-d or AMD-Vi in its firmware, and start it with intel_iommu=on or amd_iommu=on".to_string())
        } else if group.is_none() {
            Some("the node's IOMMU keeps no group for it".to_string())
        } else if !strangers.is_empty() {
            Some(format!("it shares its IOMMU group with {}, which would have to go with it: another slot of the board may keep it apart", strangers.join(", ")))
        } else if screen {
            Some("the node shows its own screen on it".to_string())
        } else {
            None
        };
        let standing = match (&why, driver.as_deref()) {
            (Some(_), _) => Standing::Cannot,
            (None, Some("vfio-pci")) => Standing::Free,
            (None, _) => Standing::Node,
        };
        cards.push(Card {
            id: format!("{node}/{address}"),
            node: node.to_string(),
            ids: format!("{vendor:04x}:{device:04x}"),
            maker: maker(vendor),
            model: model(vendor, device),
            address,
            driver,
            iommu_group: group,
            with,
            screen,
            standing,
            why,
        });
    }
    cards.sort_by(|a, b| a.address.cmp(&b.address));
    cards
}

/// What this node says of itself.
fn of_this_node() -> Value {
    let root = sys();
    let node = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    json!({ "node": node, "iommu": iommu_on(&root), "cards": cards_under(&root, &node) })
}

/// `GET /cluster/gpus`: this node's own cards, for another member.
pub async fn for_peers(headers: axum::http::HeaderMap) -> Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match tokio::task::spawn_blocking(of_this_node).await {
        Ok(mine) => Json(mine).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `GET /api/gpus`: the graphics cards of every node, and the nodes that
/// did not answer.
pub async fn list() -> Json<Value> {
    let mine = tokio::task::spawn_blocking(of_this_node).await.unwrap_or_else(|_| json!({}));
    let mut nodes = vec![mine];
    let mut missing = Vec::new();
    if let Some(cluster) = crate::cluster::current().await {
        let secret = std::fs::read_to_string(crate::cluster::secret_file()).unwrap_or_default();
        let others: Vec<_> = cluster.status().members.into_iter().filter(|m| m.id != cluster.id()).collect();
        let asked = futures::future::join_all(others.iter().map(|member| {
            cluster.http()
                .get(format!("{}/cluster/gpus", cluster.reach(&member.addr)))
                .header(caiman_cluster::node::SECRET_HEADER, secret.trim())
                .timeout(std::time::Duration::from_secs(3))
                .send()
        })).await;
        for (member, answer) in others.iter().zip(asked) {
            let said = match answer {
                Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
                _ => None,
            };
            match said {
                Some(said) => nodes.push(said),
                None => missing.push(crate::timing::name_of(&cluster, member.id).await),
            }
        }
    }
    nodes.sort_by(|a, b| a["node"].as_str().cmp(&b["node"].as_str()));
    missing.sort();
    let cards: Vec<Value> = nodes.iter().flat_map(|n| n["cards"].as_array().cloned().unwrap_or_default()).collect();
    let shown: Vec<Value> = nodes.iter().map(|n| json!({ "node": n["node"], "iommu": n["iommu"], "cards": n["cards"].as_array().map(Vec::len).unwrap_or(0) })).collect();
    Json(json!({ "gpus": cards, "nodes": shown, "missing": missing }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A `/sys` made by hand: `devices` are (address, class, vendor, device, driver, group, boot_vga).
    fn tree(name: &str, iommu: bool, devices: &[(&str, &str, &str, &str, Option<&str>, Option<u32>, bool)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("caiman-gpu-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bus/pci/devices")).unwrap();
        fs::create_dir_all(root.join("kernel/iommu_groups")).unwrap();
        for (address, class, vendor, device, driver, group, screen) in devices {
            let dir = root.join("bus/pci/devices").join(address);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("class"), format!("{class}\n")).unwrap();
            fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
            fs::write(dir.join("device"), format!("{device}\n")).unwrap();
            if class.starts_with("0x03") {
                fs::write(dir.join("boot_vga"), if *screen { "1\n" } else { "0\n" }).unwrap();
            }
            if let Some(driver) = driver {
                let at = root.join("bus/pci/drivers").join(driver);
                fs::create_dir_all(&at).unwrap();
                std::os::unix::fs::symlink(&at, dir.join("driver")).unwrap();
            }
            if let (true, Some(group)) = (iommu, group) {
                let at = root.join("kernel/iommu_groups").join(group.to_string());
                fs::create_dir_all(at.join("devices")).unwrap();
                std::os::unix::fs::symlink(&at, dir.join("iommu_group")).unwrap();
                std::os::unix::fs::symlink(&dir, at.join("devices").join(address)).unwrap();
            }
        }
        root
    }

    #[test]
    fn a_card_by_itself_in_its_group_can_be_handed_over() {
        let root = tree("alone", true, &[
            ("0000:00:02.0", "0x030000", "0x8086", "0x3e92", Some("i915"), Some(1), true),
            ("0000:01:00.0", "0x030000", "0x10de", "0x2330", Some("nvidia"), Some(14), false),
            ("0000:01:00.1", "0x040300", "0x10de", "0x22bc", Some("snd_hda_intel"), Some(14), false),
            ("0000:00:01.0", "0x060400", "0x8086", "0x1901", Some("pcieport"), Some(14), false),
            ("0000:02:00.0", "0x020000", "0x8086", "0x15b8", Some("e1000e"), Some(15), false),
        ]);
        let cards = cards_under(&root, "nodo-1");
        assert_eq!(cards.len(), 2, "the network card is not one");
        let (own, given) = (&cards[0], &cards[1]);
        assert_eq!((own.standing, own.screen, own.maker.as_str()), (Standing::Cannot, true, "Intel"));
        assert!(own.why.as_deref().unwrap().contains("own screen"));
        assert_eq!(given.id, "nodo-1/0000:01:00.0");
        assert_eq!((given.standing, given.ids.as_str(), given.maker.as_str(), given.iommu_group), (Standing::Node, "10de:2330", "NVIDIA", Some(14)));
        assert_eq!(given.driver.as_deref(), Some("nvidia"));
        // Its sound goes with it; the bridge above it is not in the way.
        assert_eq!(given.with, vec!["0000:01:00.1".to_string()]);
        assert!(given.why.is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn what_is_in_the_way_is_said() {
        // No IOMMU at all.
        let root = tree("off", false, &[("0000:01:00.0", "0x030200", "0x10de", "0x2330", None, Some(14), false)]);
        let cards = cards_under(&root, "n");
        assert_eq!(cards[0].standing, Standing::Cannot);
        assert!(cards[0].why.as_deref().unwrap().contains("IOMMU is off"));
        let _ = fs::remove_dir_all(root);
        // A group shared with a disk controller.
        let root = tree("shared", true, &[
            ("0000:01:00.0", "0x030000", "0x1002", "0x73bf", Some("amdgpu"), Some(7), false),
            ("0000:03:00.0", "0x010802", "0x144d", "0xa808", Some("nvme"), Some(7), false),
        ]);
        let cards = cards_under(&root, "n");
        assert_eq!((cards[0].standing, cards[0].maker.as_str()), (Standing::Cannot, "AMD"));
        assert!(cards[0].why.as_deref().unwrap().contains("0000:03:00.0"));
        let _ = fs::remove_dir_all(root);
        // Held by vfio-pci already: free.
        let root = tree("free", true, &[("0000:01:00.0", "0x030000", "0x10de", "0x2330", Some("vfio-pci"), Some(3), false)]);
        assert_eq!(cards_under(&root, "n")[0].standing, Standing::Free);
        let _ = fs::remove_dir_all(root);
        // No cards, no /sys: nothing, and no failure.
        assert!(cards_under(Path::new("/nonexistent-caiman"), "n").is_empty());
    }

    #[test]
    fn a_name_is_read_from_the_list_of_names() {
        let list = "# comment\n10de  NVIDIA Corporation\n\t2330  GH100 [H100 SXM5 80GB]\n\t\t10de 16c0  sub\n1002  AMD\n\t2330  Not this one\n";
        assert_eq!(named(list, 0x10de, 0x2330).as_deref(), Some("GH100 [H100 SXM5 80GB]"));
        assert_eq!(named(list, 0x1002, 0x2330).as_deref(), Some("Not this one"));
        assert_eq!(named(list, 0x8086, 0x2330), None);
    }
}
