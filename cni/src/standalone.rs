//! standalone.rs -- Caiman network setup for each VM
//!
//! Network modes:
//!   nat    -- VM behind NAT, internet via masquerade (default)
//!   bridge -- VM gets LAN IP, visible on local network
//!   none   -- isolated, no external connectivity

use anyhow::Result;
use crate::{bridge, ipam, tap};

#[derive(Debug, Clone, PartialEq)]
pub enum NetMode {
    Nat,
    Bridge,
    None,
}

impl NetMode {
    pub fn from_env() -> Self {
        match std::env::var("CAIMAN_NET_MODE").as_deref() {
            Ok("bridge") => NetMode::Bridge,
            Ok("none")   => NetMode::None,
            _            => NetMode::Nat,
        }
    }
}

pub async fn add(vm_id: &str, _ifname: &str, _netns: &str) -> Result<String> {
    let mode   = NetMode::from_env();
    let uplink = bridge::detect_uplink();

    tracing::info!("caiman-cni ADD vm={vm_id} mode={mode:?} uplink={uplink}");

    // 1. Ensure bridge exists
    bridge::ensure_bridge()?;

    // 2. Setup NAT or bridge mode
    match mode {
        NetMode::Nat    => bridge::ensure_nat(&uplink)?,
        NetMode::Bridge => bridge::ensure_bridge_mode(&uplink)?,
        NetMode::None   => {}
    }

    // 3. Allocate IP
    // In a cluster the API has already claimed an address for this machine
    // in the cluster's record and says which; alone, this node picks.
    let alloc = match std::env::var("CAIMAN_IP").ok().filter(|ip| !ip.is_empty()) {
        Some(ip) => ipam::allocate_at(vm_id, &ip)?,
        None => ipam::allocate(vm_id)?,
    };
    tracing::info!("IPAM: vm={vm_id} ip={} gw={}", alloc.ip, alloc.gateway);

    // 4. Create TAP interface
    let tap_name = tap_name(vm_id);
    tap::create_tap(&tap_name, bridge::bridge_name())?;

    // 5. Return allocated IP for VM cmdline (ip=X.X.X.X::gw:mask::eth0:none)
    let ip_config = format!(
        "ip={}::{}:255.255.255.0::eth0:none",
        alloc.ip, alloc.gateway
    );

    Ok(ip_config)
}

pub async fn del(vm_id: &str, _ifname: &str) -> Result<()> {
    tracing::info!("caiman-cni DEL vm={vm_id}");
    let tap_name = tap_name(vm_id);
    tap::delete_tap(&tap_name)?;
    ipam::release(vm_id);
    Ok(())
}

/// Name of a VM's tap device: `caim` plus the last eight characters of its
/// id. This must be the name caiman-api gives caiman-vmm with `--tap`: the
/// VMM opens the device by name, and one that does not exist yet is created
/// on the spot, outside the bridge, leaving the VM with no network.
///
/// The tail of the id is the part that differs between VMs (`vm-4c043917`),
/// and the result fits in the 15 characters an interface name may have.
pub fn tap_name(vm_id: &str) -> String {
    let start = vm_id.len().saturating_sub(8);
    // Ids are ASCII; fall back to the whole id rather than split a character.
    let short = vm_id.get(start..).unwrap_or(vm_id);
    format!("caim{short}")
}

#[cfg(test)]
mod tests {
    use super::tap_name;

    #[test]
    fn tap_name_is_the_one_caiman_api_passes_to_the_vmm() {
        // api/src/vm/runner.rs: format!("caim{}", &vm_id[vm_id.len().saturating_sub(8)..])
        assert_eq!(tap_name("vm-f20bfaeb"), "caimf20bfaeb");
        assert_eq!(tap_name("vm-19eab594"), "caim19eab594");
    }

    #[test]
    fn vms_do_not_share_a_tap() {
        assert_ne!(tap_name("vm-f20bfaeb"), tap_name("vm-f20bf111"));
    }

    #[test]
    fn short_ids_and_long_ids_fit_an_interface_name() {
        assert_eq!(tap_name("7"), "caim7");
        assert!(tap_name("a-very-long-identifier-indeed").len() <= 15);
    }
}

pub fn get_vm_ip(vm_id: &str) -> Option<String> {
    ipam::list().get(vm_id).cloned()
}
