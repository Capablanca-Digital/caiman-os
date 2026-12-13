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
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticNet {
    pub address: String,
    pub prefix: u8,
    pub gateway: Option<String>,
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
    Some(StaticNet { address, prefix, gateway })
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
    render(&json!({ "version": 2, "ethernets": { "nic0": nic } }))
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

/// Write again only what the seed says of the network: a stopped machine
/// was put on another network or given another address. Its name, keys
/// and password stay as written, and so does its instance id, so
/// cloud-init does not redo its first start.
pub fn write_network(dir: &Path, mac: &str, net: Option<StaticNet>, mtu: Option<u16>) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let spec = SeedSpec { instance_id: String::new(), hostname: String::new(), mac: mac.to_string(), net, mtu, root_password: None, ssh_keys: vec![] };
    let path = dir.join("network-config");
    let mut file = std::fs::OpenOptions::new()
        .write(true).create(true).truncate(true).mode(0o600).open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(network_config(&spec).as_bytes()).with_context(|| format!("writing {}", path.display()))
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
            net: Some(StaticNet { address: "10.88.0.7".into(), prefix: 24, gateway: Some("10.88.0.1".into()) }),
            root_password: Some("s3cret".into()),
            ssh_keys: vec!["ssh-ed25519 AAAA user@host".into()],
        }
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
            Some(StaticNet { address: "10.88.0.7".into(), prefix: 24, gateway: Some("10.88.0.1".into()) })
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
    fn user_data_without_credentials_is_an_empty_cloud_config() {
        let bare = SeedSpec { root_password: None, ssh_keys: vec![], ..spec() };
        assert_eq!(parse_cloud_config(&user_data(&bare)), json!({}));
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
}
