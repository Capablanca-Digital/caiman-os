//! nics.rs -- the network cards of a machine beyond its first one.
//!
//! A machine has one card as it always had: on the internal network, or
//! on a network of the site. It may be given up to seven more, each on a
//! network of the site, with the machine stopped: the monitor has no way
//! to plug a card into a running machine.
//!
//! A card more is made the way the first one is on a network of the site:
//! `caiman-cni` puts its tap on the node's bridge, in the network's VLAN.
//! The tap is named after the machine and the card's place, so that any
//! node knows the taps of a machine without being told.

use std::net::Ipv4Addr;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::vm::seed::StaticNet;
use crate::vm::state::{ExtraNic, VmState};

/// The cards a machine may have, the first one counted: what the
/// monitor takes.
pub const MOST: usize = 8;

/// What is asked about a machine's cards, as it travels to its node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Ask {
    List,
    #[serde(rename_all = "camelCase")]
    Add {
        /// A network of the site, by name.
        network: String,
        /// A fixed address on it; without one the guest asks the site's DHCP.
        #[serde(default)]
        ip: Option<String>,
    },
    /// A card that carries several networks of the site with their VLAN
    /// tags, and at most one without.
    #[serde(rename_all = "camelCase")]
    AddTrunk {
        networks: Vec<String>,
        #[serde(default)]
        native: Option<String>,
    },
    Remove {
        /// The card's place, 1 to 7.
        n: u8,
    },
    /// How fast a card may go, the first one included: each direction
    /// as a person writes it (`200M`, `none`), and left as it is when
    /// nothing is said of it.
    #[serde(rename_all = "camelCase")]
    Limit {
        n: u8,
        #[serde(default)]
        limit_in: Option<String>,
        #[serde(default)]
        limit_out: Option<String>,
    },
    /// Copy what a card carries to a card of another machine of the
    /// same node, or stop copying it (`to` not given).
    #[serde(rename_all = "camelCase")]
    Mirror {
        n: u8,
        #[serde(default)]
        to: Option<String>,
        #[serde(default)]
        to_card: Option<u8>,
    },
}

/// The eight characters of a machine's id that name its tap, and the six
/// of them that name its other cards.
fn tail(vm_id: &str) -> &str {
    vm_id.get(vm_id.len().saturating_sub(8)..).unwrap_or(vm_id)
}

fn six(vm_id: &str) -> &str {
    let tail = tail(vm_id);
    tail.get(..6).unwrap_or(tail)
}

/// The name `caiman-cni` knows a card by. It makes the tap from the last
/// eight characters of what it is given: these end in the card's own.
pub fn card_id(vm_id: &str, n: u8) -> String {
    format!("{vm_id}-nic-{}-{n}", six(vm_id))
}

/// The tap of the card `n` of a machine: `caim`, six characters of its
/// id, a dash and the card's place. No first card's tap has a dash.
pub fn tap_of(vm_id: &str, n: u8) -> String {
    format!("caim{}-{n}", six(vm_id))
}

/// Whether two machines would give their other cards the same taps.
pub fn same_taps(a: &str, b: &str) -> bool {
    a != b && six(a) == six(b)
}

/// The address of a card: as the first card's is made from the
/// machine's id, with the card's place in it. `02:ca` is the first
/// card's; these are `02:cb` to `02:d1`.
fn mac_of(vm_id: &str, n: u8) -> String {
    let hex = vm_id.trim_start_matches("vm-");
    let bits = match u32::from_str_radix(hex, 16) {
        Ok(bits) if hex.len() == 8 => bits,
        _ => vm_id.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193)),
    };
    let b = bits.to_be_bytes();
    format!("02:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", 0xcau8.wrapping_add(n), b[0], b[1], b[2], b[3])
}

/// The taps of a machine's cards, each with the card's place: the first
/// one, then the others.
pub fn taps(state: &VmState) -> Vec<(u8, String)> {
    let mut taps = vec![(0, state.tap.clone().unwrap_or_else(|| crate::firewall::tap_of(&state.id)))];
    taps.extend(state.nics.iter().map(|nic| (nic.n, tap_of(&state.id, nic.n))));
    taps
}

/// A machine's cards as they are shown: the first one, then the others.
/// `traffic` is what each carries, when the machine runs on this node.
pub fn list(state: &VmState) -> Value {
    let first = state.tap.clone().unwrap_or_else(|| crate::firewall::tap_of(&state.id));
    let mut cards = vec![serde_json::json!({
        "n": 0,
        "network": state.network,
        "mac": state.mac,
        "ip": state.ip,
        "traffic": crate::traffic::of(&first),
        "limit": state.limit.filter(|l| !l.is_none()),
        "capturing": crate::capture::is_running(&state.id, 0),
        "mirror": mirror_shown(state.mirror.as_ref(), &first, state.is_alive()),
        "tap": first,
        "first": true,
    })];
    for nic in &state.nics {
        let tap = tap_of(&state.id, nic.n);
        cards.push(serde_json::json!({ "n": nic.n, "trunk": nic.trunk.as_ref().map(|t| serde_json::json!({ "networks": t.networks, "native": Some(&nic.network).filter(|n| !n.is_empty()) })), "network": nic.network, "mac": nic.mac, "ip": nic.ip, "traffic": crate::traffic::of(&tap), "limit": nic.limit.filter(|l| !l.is_none()), "capturing": crate::capture::is_running(&state.id, nic.n), "mirror": mirror_shown(nic.mirror.as_ref(), &tap, state.is_alive()), "tap": tap, "first": false }));
    }
    Value::Array(cards)
}

/// The networks of the site a machine with this definition needs from
/// the node that runs it, for its cards beyond the first.
pub fn networks_in(definition: Option<&Value>) -> Vec<String> {
    cards_in(definition).iter().flat_map(networks_of).collect()
}

/// Every network a card needs from the node that runs its machine: its
/// own, and for a trunk each one it carries.
pub fn networks_of(nic: &ExtraNic) -> Vec<String> {
    let mut all: Vec<String> = Some(nic.network.clone()).into_iter().filter(|n| !n.is_empty()).collect();
    if let Some(trunk) = &nic.trunk {
        all.extend(trunk.networks.iter().cloned());
    }
    all
}

/// The cards beyond the first that a definition has.
pub fn cards_in(definition: Option<&Value>) -> Vec<ExtraNic> {
    definition.and_then(|d| serde_json::from_value(d["nics"].clone()).ok()).unwrap_or_default()
}

/// Why this machine cannot be given a card on `network`, when it cannot:
/// what can be said without asking anybody.
fn refused(state: &VmState, network: &str) -> Option<String> {
    if state.firmware.is_none() {
        return Some(format!("{} starts from the Caimanos kernel, whose devices are not on a PCI bus: only a machine that starts from its own disk (with firmware) takes more than one card", state.name));
    }
    if state.nics.len() + 1 >= MOST {
        return Some(format!("{} has {MOST} cards already, and a machine takes no more", state.name));
    }
    if !network.is_empty() && (state.network.as_deref() == Some(network) || state.nics.iter().any(|n| n.network == network)) {
        return Some(format!("{} has a card on the network {network} already", state.name));
    }
    None
}

/// Give a stopped machine a card on `network`: a network of the site, or
/// an internal network with a name. On a network of the site it has the
/// address asked for, if one was; on an internal one it always has one,
/// the one asked for or the first nobody has. The address is kept for
/// the card in the cluster's record, as the first card's is. Nothing is
/// made on the node yet: the tap is made when the machine starts.
pub async fn add(state: &mut VmState, network: &str, ip: Option<&str>, others: &[String]) -> Result<ExtraNic> {
    add_at(state, None, network, ip, others).await
}

/// The first place among the cards that none has, or `at` when it is
/// asked for and free: a machine that comes from elsewhere keeps each
/// card where its guest knows it.
fn place(state: &VmState, at: Option<u8>) -> Result<u8> {
    match at {
        Some(n) if (1..MOST as u8).contains(&n) && !state.nics.iter().any(|nic| nic.n == n) => Ok(n),
        Some(n) => bail!("the card {n} cannot be put where it was: that place is taken, or is none a machine has"),
        None => (1..MOST as u8).find(|n| !state.nics.iter().any(|nic| nic.n == *n)).context("no place left for a card"),
    }
}

/// As [`add`], with the card at the place `at` when one is said.
pub async fn add_at(state: &mut VmState, at: Option<u8>, network: &str, ip: Option<&str>, others: &[String]) -> Result<ExtraNic> {
    let name = network.trim();
    if name.is_empty() || name == "default" {
        bail!("a card beyond the first goes on a network with a name, of the site or internal: say which (caimanos network list). The machines' own network (default) is the first card's");
    }
    let Some(found) = crate::networks::find(name).await else { bail!("there is no network named {name}") };
    if let Some(why) = refused(state, &found.name) {
        bail!(why);
    }
    if let Some(other) = others.iter().find(|other| same_taps(&state.id, other)) {
        bail!("{} cannot be given another card: its identifier ({}) is too like that of the machine {other}, which has cards of its own, and their taps would be the same", state.name, state.id);
    }
    let ip = ip.map(str::trim).filter(|ip| !ip.is_empty() && *ip != "auto");
    let n = place(state, at)?;
    let card = card_id(&state.id, n);
    let ip = if found.internal.is_some() {
        // Its address is checked against the network as the first card's is.
        if let Some(ip) = ip {
            crate::networks::attach(&found, Some(ip), crate::networks::carrier_for(&found).as_ref()).map_err(anyhow::Error::msg)?;
            crate::registry::reserve_given(&card, ip).await?;
            Some(ip.to_string())
        } else {
            Some(crate::inner::claim(&card, &found).await.map_err(anyhow::Error::msg)?)
        }
    } else {
        crate::networks::attach(&found, ip, crate::networks::carrier_here().as_ref()).map_err(anyhow::Error::msg)?;
        if let Some(ip) = ip {
            crate::registry::reserve_given(&card, ip).await?;
        }
        ip.map(str::to_string)
    };
    let nic = ExtraNic { n, mac: mac_of(&state.id, n), network: found.name.clone(), ip, limit: None, mirror: None, trunk: None };
    state.nics.push(nic.clone());
    state.nics.sort_by_key(|nic| nic.n);
    Ok(nic)
}

/// Give a stopped machine a trunk: a card that carries `networks`, each
/// with its VLAN tag, and `native` without one if it is named. They are
/// networks of the site, by name, so that the machine is only run where
/// all of them reach. Caimanos gives no address on a trunk and does not
/// know which the machine uses inside it.
pub async fn add_trunk(state: &mut VmState, networks: &[String], native: Option<&str>, others: &[String]) -> Result<ExtraNic> {
    add_trunk_at(state, None, networks, native, others).await
}

/// As [`add_trunk`], with the card at the place `at` when one is said.
pub async fn add_trunk_at(state: &mut VmState, at: Option<u8>, networks: &[String], native: Option<&str>, others: &[String]) -> Result<ExtraNic> {
    let native = native.map(str::trim).filter(|n| !n.is_empty());
    let mut names: Vec<&str> = networks.iter().map(|n| n.trim()).filter(|n| !n.is_empty()).collect();
    names.dedup();
    if names.is_empty() {
        bail!("a trunk carries networks with their VLAN tags: name them (--networks v20,dmz). For one network with no tag, give the machine an ordinary card");
    }
    if let Some(why) = refused(state, "") {
        bail!(why);
    }
    if let Some(other) = others.iter().find(|other| same_taps(&state.id, other)) {
        bail!("{} cannot be given another card: its identifier ({}) is too like that of the machine {other}, which has cards of its own, and their taps would be the same", state.name, state.id);
    }
    let mut vlans: Vec<(u16, String)> = Vec::new();
    let mut tagged = Vec::new();
    for name in names.iter().copied().chain(native) {
        if name == "default" {
            bail!("the machines' own network (default) is not carried by a trunk: only networks of the site are");
        }
        let Some(found) = crate::networks::find(name).await else { bail!("there is no network named {name}") };
        if found.internal.is_some() {
            bail!("{name} is an internal network, and a trunk carries only networks of the site: give the machine an ordinary card on it");
        }
        let is_native = native == Some(name);
        if is_native && names.contains(&name) {
            bail!("{name} is named both with a tag and without: it goes one way or the other");
        }
        match found.vlan {
            Some(vlan) => {
                if let Some((_, other)) = vlans.iter().find(|(v, _)| *v == vlan) {
                    bail!("{name} and {other} are the same VLAN ({vlan}): a trunk carries each once");
                }
                vlans.push((vlan, found.name.clone()));
            }
            None if is_native => {}
            None => bail!("{name} has no VLAN, so it cannot be carried with a tag: it can only be the one without (--native {name})"),
        }
        if !is_native {
            tagged.push(found.name.clone());
        }
    }
    let native = match native {
        Some(name) => crate::networks::find(name).await.map(|n| n.name).unwrap_or_default(),
        None => String::new(),
    };
    let n = place(state, at)?;
    let nic = ExtraNic { n, mac: mac_of(&state.id, n), network: native, ip: None, limit: None, mirror: None, trunk: Some(crate::vm::state::Trunk { networks: tagged }) };
    state.nics.push(nic.clone());
    state.nics.sort_by_key(|nic| nic.n);
    Ok(nic)
}

/// The orders for `bridge` that make the tap of a trunk carry the VLANs
/// `tagged`, and let them out of the node through `uplinks`. `native`
/// says whether the helper already put the tap in a VLAN of its own for
/// frames with no tag; without one, the bridge's own (1) is taken away,
/// so that frames with no tag go nowhere.
pub fn trunk_orders(tap: &str, tagged: &[u16], has_native: bool, native_is_vlan: bool, uplinks: &[String]) -> Vec<Vec<String>> {
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut all = Vec::new();
    for vlan in tagged {
        let vid = vlan.to_string();
        all.push(words(&["vlan", "add", "dev", tap, "vid", &vid]));
        for port in uplinks {
            all.push(words(&["vlan", "add", "dev", port, "vid", &vid]));
        }
    }
    // With a native network that is a VLAN, the helper took 1 away already.
    if !has_native && !native_is_vlan {
        all.push(words(&["vlan", "del", "dev", tap, "vid", "1"]));
    }
    all
}

/// A card's mirror as it is shown: where to, by name when the machine is
/// on this node, and how it stands here.
fn mirror_shown(mirror: Option<&crate::mirrors::Mirror>, tap: &str, running: bool) -> Value {
    let Some(mirror) = mirror else { return Value::Null };
    let name = VmState::load(&mirror.to).map(|v| v.name).ok();
    serde_json::json!({
        "to": mirror.to,
        "toName": name,
        "card": mirror.card,
        "state": if running { crate::mirrors::state_of(tap) } else { "waiting: the machine is not running".to_string() },
    })
}

/// Set or take away the mirror of the card `n` of a machine, running or
/// not. The machine that receives the copy must be on this node, be
/// another machine, and have the card that is named.
pub fn mirror(state: &mut VmState, n: u8, to: Option<(&str, u8)>) -> Result<Option<crate::mirrors::Mirror>> {
    if n != 0 && !state.nics.iter().any(|nic| nic.n == n) {
        bail!("{} has no card {n}: see caimanos vm nic list {}", state.name, state.name);
    }
    let kept = match to {
        None => None,
        Some((to, card)) => {
            if to == state.id {
                bail!("a machine's card is not mirrored to the machine itself: name another, such as the one that runs the analyzer");
            }
            let Ok(other) = VmState::load(to) else {
                bail!(
                    "the machine to copy to is not on the node that has {}. A mirror is made by one node's kernel: move one of the two so that both are on the same node, then set it",
                    state.name
                );
            };
            if !taps(&other).iter().any(|(c, _)| *c == card) {
                bail!("{} has no card {card}: see caimanos vm nic list {}", other.name, other.name);
            }
            Some(crate::mirrors::Mirror { to: other.id.clone(), card })
        }
    };
    match n {
        0 => state.mirror = kept.clone(),
        n => state.nics.iter_mut().filter(|nic| nic.n == n).for_each(|nic| nic.mirror = kept.clone()),
    }
    Ok(kept)
}

/// Change how fast the card `n` of a machine may go, running or not: a
/// direction nothing is said of stays as it is. Gives what the card is
/// held to now; holding the tap to it is the node's doing.
pub fn limit(state: &mut VmState, n: u8, limit_in: Option<&str>, limit_out: Option<&str>) -> Result<crate::limits::Limit> {
    if limit_in.is_none() && limit_out.is_none() {
        bail!("say what to hold the card to: a limit into the machine, out of it, or both (none takes one away)");
    }
    let before = match n {
        0 => state.limit,
        n => match state.nics.iter().find(|nic| nic.n == n) {
            Some(nic) => nic.limit,
            None => bail!("{} has no card {n}: see caimanos vm nic list {}", state.name, state.name),
        },
    }
    .unwrap_or_default();
    let mut now = before;
    if let Some(word) = limit_in {
        now.in_kbps = crate::limits::parse(word)?;
    }
    if let Some(word) = limit_out {
        now.out_kbps = crate::limits::parse(word)?;
    }
    let kept = (!now.is_none()).then_some(now);
    match n {
        0 => state.limit = kept,
        n => state.nics.iter_mut().filter(|nic| nic.n == n).for_each(|nic| nic.limit = kept),
    }
    Ok(now)
}

/// Take a card away from a stopped machine: its tap on this node, and
/// its address in the cluster's record.
pub async fn remove(state: &mut VmState, n: u8) -> Result<ExtraNic> {
    if n == 0 {
        bail!("the first card is the machine's own and is not taken away; to put it on another network: caimanos vm set {} --network NAME", state.name);
    }
    let Some(at) = state.nics.iter().position(|nic| nic.n == n) else {
        bail!("{} has no card {n} (caimanos vm nic list {})", state.name, state.name);
    };
    let nic = state.nics.remove(at);
    crate::vm::runner::cni_del_one(&card_id(&state.id, n)).await;
    crate::registry::abandoned(&card_id(&state.id, n), nic.ip.as_deref()).await;
    Ok(nic)
}

/// What the seed is to say of these cards: each by its MAC, with its
/// address and the size of its network, or left on DHCP.
pub async fn for_seed(nics: &[ExtraNic]) -> Vec<(String, Option<StaticNet>)> {
    let mut all = Vec::new();
    // A trunk is the machine's own to set up: nothing is said of it.
    for nic in nics.iter().filter(|nic| nic.trunk.is_none()) {
        let net = match (&nic.ip, crate::networks::find(&nic.network).await) {
            // A card on an internal network is told its frame size, as the first one is.
            (Some(ip), Some(network)) => network.cidr.as_deref().and_then(prefix_of).map(|prefix| StaticNet { address: ip.clone(), prefix, gateway: None, mtu: network.internal.as_ref().and_then(|_| crate::inner::guest_mtu()) }),
            _ => None,
        };
        all.push((nic.mac.clone(), net));
    }
    all
}

fn prefix_of(cidr: &str) -> Option<u8> {
    let (net, len) = cidr.split_once('/')?;
    net.parse::<Ipv4Addr>().ok()?;
    len.parse::<u8>().ok().filter(|len| (1..=30).contains(len))
}

/// Write again what the machine's seed says of its cards beyond the
/// first. Nothing for a machine that reads no seed.
pub async fn write_seed(state: &VmState) -> Result<Option<crate::vm::seed::Taken>> {
    if state.firmware.is_none() {
        return Ok(None);
    }
    // Of a machine on a LUN this node may not have read the seed yet.
    crate::lvm::fetch_seed(state).await?;
    let dir = std::path::PathBuf::from(crate::vm::runner::seed_dir_of(state));
    let (id, more) = (state.id.clone(), for_seed(&state.nics).await);
    // On the shared store for a shared machine: not on a serving thread.
    let taken = tokio::task::spawn_blocking(move || if dir.join("user-data").is_file() { crate::vm::seed::renew_more(&dir, &id, &more).map(Some) } else { Ok(None) })
        .await
        .context("writing the machine's seed")??;
    if taken.is_some() {
        crate::lvm::keep_seed(state).await?;
    }
    Ok(taken)
}

/// Make on this node the taps of the machine's other cards that are not
/// there, each on the bridge and in the VLAN of its network as it is
/// now. A machine is not started with a card that leads nowhere: if one
/// cannot be made, this says which and why.
pub async fn connect(state: &VmState) -> Result<()> {
    for nic in &state.nics {
        let tap = tap_of(&state.id, nic.n);
        if std::path::Path::new(&format!("{}/{tap}/master", crate::networks::sys())).exists() {
            continue;
        }
        if let Some(trunk) = &nic.trunk {
            connect_trunk(state, nic, trunk, &tap).await?;
            continue;
        }
        let Some(network) = crate::networks::find(&nic.network).await else {
            bail!("the card {} of {} is on the network {}, which is no longer there: take the card away (caimanos vm nic remove {} {}) or make the network again", nic.n, state.name, nic.network, state.name, nic.n);
        };
        let attach = if network.internal.is_some() {
            // The network itself first: this node may have had no machine of it until now.
            crate::inner::ensure(&network).await.map_err(|why| anyhow::anyhow!("the card {} of {}: {why}", nic.n, state.name))?;
            let Some(carrier) = crate::networks::carrier_for(&network) else { bail!("the internal network {} has no bridge on this node", nic.network) };
            crate::networks::Attach { bridge: carrier.bridge, vlan: None, ip_config: String::new(), mtu: None }
        } else {
            let Some(carrier) = crate::networks::carrier_here() else {
                bail!("the card {} of {} is on the network {}, and this node has no bridge named {} to reach it through", nic.n, state.name, nic.network, crate::networks::bridge_name());
            };
            crate::networks::Attach { bridge: carrier.bridge, vlan: network.vlan, ip_config: String::new(), mtu: None }
        };
        crate::vm::runner::cni_add_card(&card_id(&state.id, nic.n), &state.uplink, &attach)
            .await
            .with_context(|| format!("the card {} of {}, on the network {}", nic.n, state.name, nic.network))?;
    }
    Ok(())
}

/// Make the tap of a trunk: on the bridge, in its native network's VLAN
/// if it has one, and carrying each of its networks' VLANs tagged.
async fn connect_trunk(state: &VmState, nic: &ExtraNic, trunk: &crate::vm::state::Trunk, tap: &str) -> Result<()> {
    let say = |why: String| anyhow::anyhow!("the card {} of {}, a trunk: {why}", nic.n, state.name);
    let Some(carrier) = crate::networks::carrier_here() else {
        return Err(say(format!("this node has no bridge named {} to reach the site's networks through", crate::networks::bridge_name())));
    };
    if !carrier.vlans {
        return Err(say(format!("the bridge {b} on this node does not tell VLANs apart; turn it on with: ip link set {b} type bridge vlan_filtering 1", b = carrier.bridge)));
    }
    let native = match nic.network.as_str() {
        "" => None,
        name => Some(crate::networks::find(name).await.ok_or_else(|| say(format!("its network {name} is no longer there: take the card away and give it again")))?),
    };
    let mut tagged = Vec::new();
    for name in &trunk.networks {
        let found = crate::networks::find(name).await.ok_or_else(|| say(format!("its network {name} is no longer there: take the card away and give it again")))?;
        tagged.push(found.vlan.ok_or_else(|| say(format!("its network {name} no longer has a VLAN")))?);
    }
    let native_vlan = native.as_ref().and_then(|n| n.vlan);
    let attach = crate::networks::Attach { bridge: carrier.bridge.clone(), vlan: native_vlan, ip_config: String::new(), mtu: None };
    crate::vm::runner::cni_add_card(&card_id(&state.id, nic.n), &state.uplink, &attach).await.map_err(|e| say(format!("{e:#}")))?;
    let uplinks = crate::networks::uplinks(&carrier.bridge);
    for order in trunk_orders(tap, &tagged, native.is_some(), native_vlan.is_some(), &uplinks) {
        let out = tokio::process::Command::new("bridge").args(&order).output().await.map_err(|e| say(format!("bridge could not be run: {e}")))?;
        // Taking away what is not there is as it should be.
        if !out.status.success() && order[1] != "del" {
            crate::vm::runner::cni_del_one(&card_id(&state.id, nic.n)).await;
            return Err(say(format!("bridge {}: {}", order.join(" "), String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("").trim())));
        }
    }
    Ok(())
}

/// What the monitor is told of the machine's other cards.
pub fn monitor_args(state: &VmState) -> Vec<String> {
    state.nics.iter().flat_map(|nic| ["--nic".to_string(), format!("{},mac={}", tap_of(&state.id, nic.n), nic.mac)]).collect()
}

/// Tell the network where the machine's other cards are now: this
/// node's bridge, and the site's switches.
pub async fn announce(state: &VmState) {
    for nic in &state.nics {
        // What a trunk says in its tagged networks is the machine's own
        // to announce; with no network without a tag there is nothing.
        if nic.trunk.is_some() && nic.network.is_empty() {
            continue;
        }
        let network = crate::networks::find(&nic.network).await;
        let vlan = network.as_ref().and_then(|n| n.vlan);
        crate::networks::here_now(&nic.mac, &tap_of(&state.id, nic.n), vlan);
        // An internal network is told through its own tunnel, not the site's switches.
        if let Some(carrier) = network.as_ref().filter(|n| n.internal.is_some()).and_then(crate::networks::carrier_for) {
            crate::inner::announce(&carrier.bridge, &nic.mac);
            continue;
        }
        if let Some(ip) = &nic.ip {
            crate::networks::known_here(ip, &nic.mac);
        }
        crate::networks::announce(&nic.mac, vlan);
    }
}

/// The taps this node has of the other cards of the machine `vm_id`,
/// whatever its definition says now: by their names.
pub fn taps_here(vm_id: &str) -> Vec<u8> {
    (1..MOST as u8).filter(|n| std::path::Path::new(&format!("{}/{}", crate::networks::sys(), tap_of(vm_id, *n))).exists()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_is_named_so_that_the_helper_makes_its_tap() {
        // caiman-cni: `caim` and the last eight characters of what it is given.
        let cni = |id: &str| format!("caim{}", &id[id.len() - 8..]);
        assert_eq!(tap_of("vm-39590f52", 1), "caim39590f-1");
        assert_eq!(cni(&card_id("vm-39590f52", 1)), tap_of("vm-39590f52", 1));
        assert_eq!(cni(&card_id("vm-39590f52", 7)), "caim39590f-7");
        // An interface name has fifteen characters at most.
        assert!(tap_of("vm-39590f52", 7).len() <= 15);
        // And is never the first card's of any machine: those have no dash.
        assert_ne!(tap_of("vm-39590f52", 1), crate::firewall::tap_of("vm-39590f52"));
        // Only what a name in the rules between machines takes.
        assert!(card_id("vm-39590f52", 3).chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn a_trunk_carries_its_vlans_tagged_and_lets_them_out_of_the_node() {
        let said = |orders: Vec<Vec<String>>| orders.iter().map(|o| o.join(" ")).collect::<Vec<_>>();
        // No network without a tag: the bridge's own VLAN goes.
        assert_eq!(said(trunk_orders("caim39590f-1", &[20, 30], false, false, &["enp1s0".into()])), [
            "vlan add dev caim39590f-1 vid 20",
            "vlan add dev enp1s0 vid 20",
            "vlan add dev caim39590f-1 vid 30",
            "vlan add dev enp1s0 vid 30",
            "vlan del dev caim39590f-1 vid 1",
        ]);
        // With one, whatever the helper left for frames with no tag stays.
        assert_eq!(said(trunk_orders("caim39590f-1", &[20], true, true, &[])), ["vlan add dev caim39590f-1 vid 20"]);
        assert_eq!(said(trunk_orders("caim39590f-1", &[20], true, false, &[])), ["vlan add dev caim39590f-1 vid 20"]);
    }

    #[test]
    fn a_trunk_needs_every_network_it_carries_from_its_node() {
        let d = serde_json::json!({ "nics": [
            { "n": 1, "mac": "02:cb:00:00:00:01", "network": "lab" },
            { "n": 2, "mac": "02:cc:00:00:00:01", "network": "", "trunk": { "networks": ["v20", "dmz"] } },
            { "n": 3, "mac": "02:cd:00:00:00:01", "network": "mgmt", "trunk": { "networks": ["v30"] } },
        ] });
        assert_eq!(networks_in(Some(&d)), ["lab", "v20", "dmz", "mgmt", "v30"]);
        // A card of before trunks is read as it was.
        assert_eq!(cards_in(Some(&d))[0].trunk, None);
    }

    #[test]
    fn two_machines_whose_cards_would_share_taps_are_told() {
        assert!(same_taps("vm-39590f52", "vm-39590fa1"));
        assert!(!same_taps("vm-39590f52", "vm-39591f52"));
        assert!(!same_taps("vm-39590f52", "vm-39590f52"));
    }

    #[test]
    fn each_card_has_an_address_of_its_own() {
        let all: std::collections::BTreeSet<String> = (1..MOST as u8).map(|n| mac_of("vm-39590f52", n)).collect();
        assert_eq!(all.len(), MOST - 1);
        assert_eq!(mac_of("vm-39590f52", 1), "02:cb:39:59:0f:52");
        // Locally administered, to one station, and not the first card's.
        assert!(all.iter().all(|mac| u8::from_str_radix(&mac[..2], 16).unwrap() & 3 == 2 && !mac.starts_with("02:ca:")));
    }

    #[test]
    fn the_cards_of_a_definition_are_read_and_an_old_one_has_none() {
        let old = serde_json::json!({ "id": "vm-1", "network": "lab" });
        assert!(networks_in(Some(&old)).is_empty() && cards_in(Some(&old)).is_empty() && networks_in(None).is_empty());
        let new = serde_json::json!({ "nics": [{ "n": 1, "mac": "02:cb:00:00:00:01", "network": "v20" }, { "n": 3, "mac": "02:cd:00:00:00:01", "network": "lab", "ip": "10.100.0.210" }] });
        assert_eq!(networks_in(Some(&new)), ["v20", "lab"]);
        assert_eq!(cards_in(Some(&new))[1], ExtraNic { n: 3, mac: "02:cd:00:00:00:01".into(), network: "lab".into(), ip: Some("10.100.0.210".into()), limit: None, mirror: None, trunk: None });
    }

    #[test]
    fn the_size_of_a_network_is_read_from_its_range() {
        assert_eq!(prefix_of("10.20.0.0/24"), Some(24));
        assert_eq!(prefix_of("10.20.0.0"), None);
        assert_eq!(prefix_of("x/24"), None);
        assert_eq!(prefix_of("10.20.0.0/33"), None);
    }
}
