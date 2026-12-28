//! vm/seed.rs -- cloud-init data for firmware-booted VMs
//!
//! A VM that boots from its own disk gets no kernel command line from us, so
//! the things the command line used to carry (its address) and the things an
//! imported image lacks (a host name, credentials) travel through cloud-init
//! instead. This module writes the three NoCloud files into a directory;
//! caiman-vmm turns that directory into the CIDATA disk the guest reads.
//!
//! The files are written as JSON, which is valid YAML: every value coming
//! from an API request is escaped by the serializer, so a name or a key can
//! never be read as cloud-config structure.

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::path::Path;

/// What a VM should be told at first boot.
#[derive(Debug, Default, Clone)]
pub struct SeedSpec {
    /// Changes when the VM is a new instance; cloud-init applies the seed
    /// once per instance id.
    pub instance_id: String,
    pub hostname: String,
    /// MAC of the VM's network card, used to pick the interface whatever the
    /// guest calls it.
    pub mac: String,
    /// Address and gateway assigned by CNI; `None` leaves the card on DHCP.
    pub net: Option<StaticNet>,
    /// The frame size the card is told to use; `None` leaves the guest's own.
    pub mtu: Option<u16>,
    pub root_password: Option<String>,
    pub ssh_keys: Vec<String>,
    /// The machine's other cards, each by its MAC: with an address of its
    /// own, or left on its network's DHCP.
    pub more: Vec<(String, Option<StaticNet>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticNet {
    pub address: String,
    pub prefix: u8,
    pub gateway: Option<String>,
    /// The frame size the card is told, when its network carries less
    /// than the usual 1500. Of a card beyond the first: the first card's
    /// is `SeedSpec.mtu`.
    pub mtu: Option<u16>,
}

const NAMESERVERS: [&str; 2] = ["1.1.1.1", "9.9.9.9"];

/// Parse the kernel-style string CNI hands back:
/// `ip=<client>::<gateway>:<netmask>::<device>:<autoconf>`.
pub fn parse_ip_config(ip_config: &str) -> Option<StaticNet> {
    let fields: Vec<&str> = ip_config.strip_prefix("ip=")?.split(':').collect();
    let address = fields.first().filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok())?.to_string();
    let gateway = fields.get(2).filter(|g| g.parse::<std::net::Ipv4Addr>().is_ok()).map(|g| g.to_string());
    let prefix = match fields.get(3).and_then(|m| m.parse::<std::net::Ipv4Addr>().ok()) {
        Some(mask) => {
            let bits = u32::from(mask);
            // A netmask is a run of ones followed by zeros.
            if bits.leading_ones() + bits.trailing_zeros() != 32 {
                return None;
            }
            bits.leading_ones() as u8
        }
        None => 24,
    };
    Some(StaticNet { address, prefix, gateway, mtu: None })
}

/// A host name the guest will accept, derived from the VM name.
pub fn hostname_from(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    let out = &out[..out.len().min(63)];
    if out.is_empty() { "caiman-vm".to_string() } else { out.trim_end_matches('-').to_string() }
}

pub fn meta_data(spec: &SeedSpec) -> String {
    render(&json!({ "instance-id": spec.instance_id, "local-hostname": spec.hostname }))
}

/// What tells cloud-init to apply the network of the seed at every start
/// and not only the first: a machine given another address later takes
/// it without being set up again.
fn every_boot() -> Value {
    json!({ "network": { "when": ["boot"] } })
}

pub fn user_data(spec: &SeedSpec) -> String {
    let mut cfg = Map::new();
    if let Some(password) = &spec.root_password {
        cfg.insert("chpasswd".into(), json!({
            "expire": false,
            "users": [{ "name": "root", "password": password, "type": "text" }],
        }));
        cfg.insert("ssh_pwauth".into(), json!(true));
    }
    if !spec.ssh_keys.is_empty() {
        // Imported images disable root over SSH and point at a distribution
        // user that differs per image; the keys are for root, so allow it.
        cfg.insert("disable_root".into(), json!(false));
        cfg.insert("users".into(), json!([
            "default",
            { "name": "root", "ssh_authorized_keys": spec.ssh_keys },
        ]));
    }
    cfg.insert("updates".into(), every_boot());
    format!("#cloud-config\n{}", render(&Value::Object(cfg)))
}

pub fn network_config(spec: &SeedSpec) -> String {
    let mut nic = Map::new();
    nic.insert("match".into(), json!({ "macaddress": spec.mac }));
    match &spec.net {
        Some(net) => {
            nic.insert("addresses".into(), json!([format!("{}/{}", net.address, net.prefix)]));
            if let Some(gateway) = &net.gateway {
                // Deprecated in favour of "routes" but the one spelling every
                // cloud-init renderer in the supported guests understands.
                nic.insert("gateway4".into(), json!(gateway));
            }
            nic.insert("nameservers".into(), json!({ "addresses": NAMESERVERS }));
        }
        None => {
            nic.insert("dhcp4".into(), json!(true));
        }
    }
    if let Some(mtu) = spec.mtu {
        nic.insert("mtu".into(), json!(mtu));
    }
    let mut cards = Map::new();
    cards.insert("nic0".into(), Value::Object(nic));
    for (name, card) in more_cards(&spec.more) {
        cards.insert(name, card);
    }
    render(&json!({ "version": 2, "ethernets": cards }))
}

/// What the seed says of a machine's other cards. None of them brings a
/// way out: the machine's default route and its name servers are the
/// first card's, so that a machine with a second card does not find
/// itself with two ways out and answers leaving by the wrong one.
fn more_cards(more: &[(String, Option<StaticNet>)]) -> Vec<(String, Value)> {
    more.iter()
        .enumerate()
        .map(|(at, (mac, net))| {
            let mut nic = Map::new();
            nic.insert("match".into(), json!({ "macaddress": mac }));
            match net {
                Some(net) => {
                    nic.insert("addresses".into(), json!([format!("{}/{}", net.address, net.prefix)]));
                    if let Some(mtu) = net.mtu {
                        nic.insert("mtu".into(), json!(mtu));
                    }
                }
                None => {
                    nic.insert("dhcp4".into(), json!(true));
                    nic.insert("dhcp4-overrides".into(), json!({ "use-routes": false, "use-dns": false }));
                }
            }
            (format!("nic{}", at + 1), Value::Object(nic))
        })
        .collect()
}

/// The cards beyond the first that the seed in `dir` speaks of, as they
/// are written there.
fn cards_written(dir: &Path) -> Vec<(String, Value)> {
    let read: Option<Value> = std::fs::read_to_string(dir.join("network-config")).ok().and_then(|t| serde_json::from_str(&t).ok());
    read.as_ref()
        .and_then(|v| v["ethernets"].as_object())
        .map(|cards| cards.iter().filter(|(name, _)| *name != "nic0").map(|(n, c)| (n.clone(), c.clone())).collect())
        .unwrap_or_default()
}

fn render(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("JSON values always serialize");
    text.push('\n');
    text
}

/// Write the seed files into `dir`, readable only by the API's user: the
/// user-data may hold a password.
pub fn write(dir: &Path, spec: &SeedSpec) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    for (name, text) in [
        ("meta-data", meta_data(spec)),
        ("user-data", user_data(spec)),
        ("network-config", network_config(spec)),
    ] {
        use std::io::Write;
        let path = dir.join(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true).create(true).truncate(true).mode(0o600).open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        file.write_all(text.as_bytes()).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// What its system does with a seed that was written again.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Taken {
    /// It is a new instance to cloud-init, which sets the system up
    /// again at its next start: the network, and with it new SSH host
    /// keys, the password and keys of the seed, the name of the seed.
    SetUpAgain,
    /// The seed already asked for the network to be applied at every
    /// start: only the network changes.
    AtNextStart,
}

/// The instance id after `current` for the machine `id`: `id-2`, `id-3`.
fn next_instance(id: &str, current: &str) -> String {
    let n = current.strip_prefix(id).and_then(|rest| rest.strip_prefix('-')).and_then(|n| n.parse::<u32>().ok()).unwrap_or(1);
    format!("{id}-{}", n + 1)
}

/// The user-data with the order to apply the network at every start, or
/// None if it has it already or is not ours to read.
fn with_every_boot(user_data: &str) -> Option<String> {
    let body = user_data.strip_prefix("#cloud-config\n")?;
    let mut cfg: Map<String, Value> = serde_json::from_str(body).ok()?;
    if cfg.get("updates") == Some(&every_boot()) {
        return None;
    }
    cfg.insert("updates".into(), every_boot());
    Some(format!("#cloud-config\n{}", render(&Value::Object(cfg))))
}

/// A stopped machine was put on another network or given another
/// address: write again what its seed says of the network, so that its
/// system takes it.
///
/// cloud-init applies the network once per instance. A seed that does
/// not yet ask for it at every start is from before that was written:
/// the machine becomes a new instance, once, and the order is added, so
/// that the next change is only a change of network. Its name, keys and
/// password stay as written.
pub fn renew(dir: &Path, id: &str, mac: &str, net: Option<StaticNet>, mtu: Option<u16>) -> Result<Taken> {
    let put = |name: &str, text: String| -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = dir.join(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true).create(true).truncate(true).mode(0o600).open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        file.write_all(text.as_bytes()).with_context(|| format!("writing {}", path.display()))
    };
    let spec = SeedSpec { mac: mac.to_string(), net, mtu, ..Default::default() };
    // What it says of the machine's other cards stays as it was written.
    let mut written: Value = serde_json::from_str(&network_config(&spec)).context("the network of the seed")?;
    for (name, card) in cards_written(dir) {
        written["ethernets"][name] = card;
    }
    put("network-config", render(&written))?;
    taken_after(dir, id, &put)
}

/// A stopped machine was given another card, or one was taken away or
/// changed: write again what its seed says of its cards beyond the first.
/// What it says of the first one stays. Its system takes it as it takes
/// a change of network (see `renew`).
pub fn renew_more(dir: &Path, id: &str, more: &[(String, Option<StaticNet>)]) -> Result<Taken> {
    let put = |name: &str, text: String| -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = dir.join(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true).create(true).truncate(true).mode(0o600).open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        file.write_all(text.as_bytes()).with_context(|| format!("writing {}", path.display()))
    };
    let text = std::fs::read_to_string(dir.join("network-config")).with_context(|| format!("reading the network of the seed in {}", dir.display()))?;
    let mut written: Value = serde_json::from_str(&text).context("the network of the seed is not as Caimanos writes it")?;
    let first = written["ethernets"]["nic0"].clone();
    anyhow::ensure!(first.is_object(), "the network of the seed does not speak of the machine's first card");
    let mut cards = Map::new();
    cards.insert("nic0".into(), first);
    for (name, card) in more_cards(more) {
        cards.insert(name, card);
    }
    written["ethernets"] = Value::Object(cards);
    put("network-config", render(&written))?;
    taken_after(dir, id, &put)
}

/// The network of the seed was written again: make its system read it.
fn taken_after(dir: &Path, id: &str, put: &dyn Fn(&str, String) -> Result<()>) -> Result<Taken> {
    let user_data = std::fs::read_to_string(dir.join("user-data")).unwrap_or_default();
    let Some(asking) = with_every_boot(&user_data) else {
        // Already asked for at every start, or a user-data that is not
        // ours to change: then only a new instance makes it be read.
        if user_data.starts_with("#cloud-config\n") && serde_json::from_str::<Value>(&user_data["#cloud-config\n".len()..]).is_ok() {
            return Ok(Taken::AtNextStart);
        }
        new_instance(dir, id, put)?;
        return Ok(Taken::SetUpAgain);
    };
    put("user-data", asking)?;
    new_instance(dir, id, put)?;
    Ok(Taken::SetUpAgain)
}

fn new_instance(dir: &Path, id: &str, put: &dyn Fn(&str, String) -> Result<()>) -> Result<()> {
    let mut meta: Map<String, Value> = std::fs::read_to_string(dir.join("meta-data")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let current = meta.get("instance-id").and_then(Value::as_str).unwrap_or(id).to_string();
    meta.insert("instance-id".into(), json!(next_instance(id, &current)));
    put("meta-data", render(&Value::Object(meta)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> SeedSpec {
        SeedSpec {
            instance_id: "vm-1a2b3c4d".into(),
            hostname: "web-01".into(),
            mac: "02:aa:bb:00:1a:2b".into(),
            mtu: None,
            net: Some(StaticNet { address: "10.88.0.7".into(), prefix: 24, gateway: Some("10.88.0.1".into()), mtu: None }),
            root_password: Some("s3cret".into()),
            ssh_keys: vec!["ssh-ed25519 AAAA user@host".into()],
            more: vec![],
        }
    }

    #[test]
    fn a_card_beyond_the_first_is_told_its_frame_size_when_its_network_carries_less() {
        let more = vec![
            ("02:cb:00:00:00:01".to_string(), Some(StaticNet { address: "10.110.0.9".into(), prefix: 24, gateway: None, mtu: Some(1450) })),
            ("02:cc:00:00:00:01".to_string(), Some(StaticNet { address: "10.20.0.9".into(), prefix: 24, gateway: None, mtu: None })),
        ];
        let net: Value = serde_json::from_str(&network_config(&SeedSpec { more, ..spec() })).unwrap();
        assert_eq!(net["ethernets"]["nic1"]["mtu"], 1450);
        assert!(net["ethernets"]["nic1"].get("gateway4").is_none());
        assert!(net["ethernets"]["nic2"].get("mtu").is_none());
    }

    #[test]
    fn the_other_cards_are_told_apart_by_mac_and_bring_no_way_out() {
        let more = vec![
            ("02:ca:00:00:00:01".to_string(), Some(StaticNet { address: "10.20.0.9".into(), prefix: 24, gateway: Some("10.20.0.1".into()), mtu: None })),
            ("02:ca:00:00:00:02".to_string(), None),
        ];
        let net: Value = serde_json::from_str(&network_config(&SeedSpec { more, ..spec() })).unwrap();
        let cards = net["ethernets"].as_object().unwrap();
        assert_eq!(cards.len(), 3);
        // The first card is as it always was.
        assert_eq!(cards["nic0"]["gateway4"], "10.88.0.1");
        assert_eq!(cards["nic1"]["match"]["macaddress"], "02:ca:00:00:00:01");
        assert_eq!(cards["nic1"]["addresses"][0], "10.20.0.9/24");
        assert!(cards["nic1"].get("gateway4").is_none() && cards["nic1"].get("nameservers").is_none());
        assert_eq!(cards["nic2"]["dhcp4"], true);
        assert_eq!(cards["nic2"]["dhcp4-overrides"]["use-routes"], false);
    }

    #[test]
    fn a_card_more_is_written_into_the_seed_and_the_first_one_stays() {
        let dir = std::env::temp_dir().join(format!("caiman-seed-more-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write(&dir, &spec()).unwrap();
        let read = || -> Value { serde_json::from_str(&std::fs::read_to_string(dir.join("network-config")).unwrap()).unwrap() };
        let first = read()["ethernets"]["nic0"].clone();

        // A seed of today asks for the network at every start: no new instance.
        let more = vec![("02:ca:00:00:00:01".to_string(), None)];
        assert_eq!(renew_more(&dir, "vm-1a2b3c4d", &more).unwrap(), Taken::AtNextStart);
        assert_eq!(read()["ethernets"]["nic0"], first);
        assert_eq!(read()["ethernets"]["nic1"]["match"]["macaddress"], "02:ca:00:00:00:01");

        // The first card changes: the other one is still there.
        renew(&dir, "vm-1a2b3c4d", "02:aa:bb:00:1a:2b", None, None).unwrap();
        assert_eq!(read()["ethernets"]["nic0"]["dhcp4"], true);
        assert_eq!(read()["ethernets"]["nic1"]["match"]["macaddress"], "02:ca:00:00:00:01");

        // The card is taken away again.
        renew_more(&dir, "vm-1a2b3c4d", &[]).unwrap();
        assert_eq!(read()["ethernets"].as_object().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn parse_cloud_config(text: &str) -> Value {
        let body = text.strip_prefix("#cloud-config\n").expect("cloud-config header");
        serde_json::from_str(body).unwrap()
    }

    #[test]
    fn a_frame_size_is_told_only_when_there_is_one_to_tell() {
        let told: Value = serde_json::from_str(&network_config(&SeedSpec { mtu: Some(1450), ..spec() })).unwrap();
        assert_eq!(told["ethernets"]["nic0"]["mtu"], 1450);
        let untold: Value = serde_json::from_str(&network_config(&spec())).unwrap();
        assert!(untold["ethernets"]["nic0"].get("mtu").is_none());
    }

    #[test]
    fn the_cni_string_becomes_an_address_and_a_gateway() {
        assert_eq!(
            parse_ip_config("ip=10.88.0.7::10.88.0.1:255.255.255.0::eth0:none"),
            Some(StaticNet { address: "10.88.0.7".into(), prefix: 24, gateway: Some("10.88.0.1".into()), mtu: None })
        );
        assert_eq!(parse_ip_config("ip=10.0.0.9::10.0.0.1:255.255.0.0::eth0:none").unwrap().prefix, 16);
    }

    #[test]
    fn nonsense_from_cni_gives_no_static_config() {
        assert_eq!(parse_ip_config(""), None);
        assert_eq!(parse_ip_config("ip=dhcp"), None);
        assert_eq!(parse_ip_config("ip=10.0.0.9::10.0.0.1:255.0.255.0::eth0:none"), None);
    }

    #[test]
    fn network_config_pins_the_card_by_mac() {
        let net: Value = serde_json::from_str(&network_config(&spec())).unwrap();
        let nic = &net["ethernets"]["nic0"];
        assert_eq!(net["version"], 2);
        assert_eq!(nic["match"]["macaddress"], "02:aa:bb:00:1a:2b");
        assert_eq!(nic["addresses"][0], "10.88.0.7/24");
        assert_eq!(nic["gateway4"], "10.88.0.1");
    }

    #[test]
    fn without_an_address_the_card_is_left_on_dhcp() {
        let net: Value = serde_json::from_str(&network_config(&SeedSpec { net: None, ..spec() })).unwrap();
        assert_eq!(net["ethernets"]["nic0"]["dhcp4"], true);
        assert!(net["ethernets"]["nic0"].get("addresses").is_none());
    }

    #[test]
    fn user_data_sets_the_root_password_and_keys() {
        let cfg = parse_cloud_config(&user_data(&spec()));
        assert_eq!(cfg["chpasswd"]["users"][0]["name"], "root");
        assert_eq!(cfg["chpasswd"]["users"][0]["password"], "s3cret");
        assert_eq!(cfg["chpasswd"]["expire"], false);
        assert_eq!(cfg["users"][1]["ssh_authorized_keys"][0], "ssh-ed25519 AAAA user@host");
    }

    #[test]
    fn user_data_without_credentials_only_asks_for_the_network_at_every_start() {
        let bare = SeedSpec { root_password: None, ssh_keys: vec![], ..spec() };
        assert_eq!(parse_cloud_config(&user_data(&bare)), json!({ "updates": { "network": { "when": ["boot"] } } }));
    }

    #[test]
    fn hostile_values_stay_values() {
        let nasty = "x\"\nruncmd:\n  - rm -rf /\n#";
        let s = SeedSpec { root_password: Some(nasty.into()), hostname: nasty.into(), ..spec() };
        let cfg = parse_cloud_config(&user_data(&s));
        assert_eq!(cfg["chpasswd"]["users"][0]["password"], nasty);
        assert!(cfg.get("runcmd").is_none());
        let meta: Value = serde_json::from_str(&meta_data(&s)).unwrap();
        assert_eq!(meta["local-hostname"], nasty);
        assert_eq!(meta.as_object().unwrap().len(), 2);
    }

    #[test]
    fn vm_names_become_valid_host_names() {
        assert_eq!(hostname_from("Web Server_01"), "web-server-01");
        assert_eq!(hostname_from("--prod--db--"), "prod-db");
        assert_eq!(hostname_from("ünïcödé"), "n-c-d");
        assert_eq!(hostname_from("!!!"), "caiman-vm");
        assert!(hostname_from(&"a".repeat(100)).len() <= 63);
    }

    #[test]
    fn files_are_written_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("caiman-api-seed-{}", std::process::id()));
        write(&dir, &spec()).unwrap();
        for name in ["meta-data", "user-data", "network-config"] {
            let mode = std::fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_machine_given_another_address_is_a_new_instance_once() {
        let dir = std::env::temp_dir().join(format!("caiman-seed-renew-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut old = spec();
        old.root_password = Some("secret".into());
        write(&dir, &old).unwrap();
        // As a seed written before the order existed.
        let mut cfg: Map<String, Value> = serde_json::from_str(user_data(&old).strip_prefix("#cloud-config\n").unwrap()).unwrap();
        cfg.remove("updates");
        std::fs::write(dir.join("user-data"), format!("#cloud-config\n{}", render(&Value::Object(cfg)))).unwrap();

        let net = |a: &str| Some(StaticNet { address: a.into(), prefix: 24, gateway: Some("10.100.0.1".into()), mtu: None });
        assert_eq!(renew(&dir, &old.instance_id, &old.mac, net("10.100.0.99"), None).unwrap(), Taken::SetUpAgain);
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("meta-data")).unwrap()).unwrap();
        assert_eq!(meta["instance-id"], json!(format!("{}-2", old.instance_id)));
        assert_eq!(meta["local-hostname"], json!(old.hostname));
        let user = std::fs::read_to_string(dir.join("user-data")).unwrap();
        assert!(user.contains("secret") && user.contains("\"when\""), "{user}");
        assert!(std::fs::read_to_string(dir.join("network-config")).unwrap().contains("10.100.0.99/24"));

        // The second time only the network changes.
        assert_eq!(renew(&dir, &old.instance_id, &old.mac, net("10.100.0.77"), None).unwrap(), Taken::AtNextStart);
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("meta-data")).unwrap()).unwrap();
        assert_eq!(meta["instance-id"], json!(format!("{}-2", old.instance_id)));
        assert!(std::fs::read_to_string(dir.join("network-config")).unwrap().contains("10.100.0.77/24"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn instances_are_counted_from_the_machine_s_own_id() {
        assert_eq!(next_instance("vm-1a2b", "vm-1a2b"), "vm-1a2b-2");
        assert_eq!(next_instance("vm-1a2b", "vm-1a2b-2"), "vm-1a2b-3");
        assert_eq!(next_instance("vm-1a2b", "something-else"), "vm-1a2b-2");
    }

    #[test]
    fn a_new_machine_s_seed_asks_for_the_network_at_every_start() {
        assert!(user_data(&spec()).contains("\"updates\""));
        assert_eq!(with_every_boot(&user_data(&spec())), None);
        assert_eq!(with_every_boot("#!/bin/sh\necho"), None);
    }
}
