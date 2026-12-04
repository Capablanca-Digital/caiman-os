//! ipam.rs -- IPAM propio sin dependencias externas
//! Gestiona un pool de IPs en /var/lib/caiman/ipam/

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::net::Ipv4Addr;

const IPAM_DIR:  &str = "/var/lib/caiman/ipam";
const SUBNET:    &str = "10.100.0.0/24";
const GATEWAY:   Ipv4Addr = Ipv4Addr::new(10, 100, 0, 1);
const IP_START:  u32 = 0x0A640002; // 10.100.0.2
const IP_END:    u32 = 0x0A6400FE; // 10.100.0.254

pub struct AllocatedIp {
    pub ip:      String,
    pub gateway: String,
    pub subnet:  String,
    pub prefix:  u8,
}

fn load_allocations() -> HashMap<String, String> {
    std::fs::create_dir_all(IPAM_DIR).ok();
    let path = format!("{IPAM_DIR}/allocations.json");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_allocations(map: &HashMap<String, String>) {
    let path = format!("{IPAM_DIR}/allocations.json");
    if let Ok(json) = serde_json::to_string_pretty(map) {
        std::fs::write(path, json).ok();
    }
}

pub fn allocate(vm_id: &str) -> Result<AllocatedIp> {
    let mut allocs = load_allocations();

    // Return existing allocation if present
    if let Some(ip) = allocs.get(vm_id) {
        return Ok(AllocatedIp {
            ip:      ip.clone(),
            gateway: GATEWAY.to_string(),
            subnet:  SUBNET.to_string(),
            prefix:  24,
        });
    }

    // Find next free IP
    let used: std::collections::HashSet<u32> = allocs.values()
        .filter_map(|ip| ip.parse::<Ipv4Addr>().ok())
        .map(|ip| u32::from(ip))
        .collect();

    let next = (IP_START..=IP_END)
        .find(|ip| !used.contains(ip))
        .context("IPAM pool exhausted -- no free IPs in 10.100.0.0/24")?;

    let ip = Ipv4Addr::from(next).to_string();
    allocs.insert(vm_id.to_string(), ip.clone());
    save_allocations(&allocs);

    Ok(AllocatedIp {
        ip,
        gateway: GATEWAY.to_string(),
        subnet:  SUBNET.to_string(),
        prefix:  24,
    })
}

/// Give `vm_id` the address the caller chose. In a cluster the address comes
/// from the cluster's record, which is the authority: whatever this node had
/// noted for that address or for that machine gives way to it.
pub fn allocate_at(vm_id: &str, ip: &str) -> Result<AllocatedIp> {
    let wanted: Ipv4Addr = ip.parse().with_context(|| format!("{ip} is not an address"))?;
    let n = u32::from(wanted);
    anyhow::ensure!((IP_START..=IP_END).contains(&n), "{ip} is outside {SUBNET}");
    let mut allocs = load_allocations();
    assign(&mut allocs, vm_id, &wanted.to_string());
    save_allocations(&allocs);
    Ok(AllocatedIp { ip: wanted.to_string(), gateway: GATEWAY.to_string(), subnet: SUBNET.to_string(), prefix: 24 })
}

fn assign(allocs: &mut HashMap<String, String>, vm_id: &str, ip: &str) {
    allocs.retain(|holder, held| holder == vm_id || held != ip);
    allocs.insert(vm_id.to_string(), ip.to_string());
}

pub fn release(vm_id: &str) {
    let mut allocs = load_allocations();
    allocs.remove(vm_id);
    save_allocations(&allocs);
}

pub fn list() -> HashMap<String, String> {
    load_allocations()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_address_displaces_whoever_held_it_here() {
        let mut allocs = HashMap::new();
        allocs.insert("vm-old".to_string(), "10.100.0.7".to_string());
        allocs.insert("vm-other".to_string(), "10.100.0.8".to_string());
        assign(&mut allocs, "vm-new", "10.100.0.7");
        assert_eq!(allocs.get("vm-new").map(String::as_str), Some("10.100.0.7"));
        assert!(!allocs.contains_key("vm-old"));
        assert_eq!(allocs.get("vm-other").map(String::as_str), Some("10.100.0.8"));
        // Moving a machine to another address leaves one entry for it.
        assign(&mut allocs, "vm-new", "10.100.0.9");
        assert_eq!(allocs.len(), 2);
    }

    #[test]
    fn a_chosen_address_must_be_in_the_pool() {
        for bad in ["10.100.0.1", "10.100.0.255", "192.168.1.5", "not-an-address"] {
            assert!(allocate_at("vm-x", bad).is_err(), "{bad}");
        }
    }
}
