//! The network virtual machines live on.
//!
//! `10.100.0.0/24` unless `CAIMAN_VM_NET` names another /24. It has to be
//! another one wherever the node's own network already is 10.100.0.0/24, a
//! Caimanos node running inside a Caimanos virtual machine for instance: the
//! bridge would take the address of the node's own gateway. Every member of
//! a cluster must use the same one, since machines' addresses come from the
//! cluster's record. The node holds `.1`, machines get `.2` to `.254`.

use std::net::Ipv4Addr;

pub const DEFAULT: &str = "10.100.0.0/24";

/// The first address of the /24 `text` names, e.g. `10.101.0.0/24`.
pub fn parse(text: &str) -> Result<u32, String> {
    let wrong = || format!("CAIMAN_VM_NET must be a /24 such as {DEFAULT}, not {text:?}");
    let (addr, prefix) = text.trim().split_once('/').ok_or_else(wrong)?;
    let base = u32::from(addr.parse::<Ipv4Addr>().map_err(|_| wrong())?);
    if prefix != "24" || base & 0xFF != 0 {
        return Err(wrong());
    }
    Ok(base)
}

fn base() -> u32 {
    let text = std::env::var("CAIMAN_VM_NET").ok().filter(|t| !t.trim().is_empty());
    match parse(text.as_deref().unwrap_or(DEFAULT)) {
        Ok(base) => base,
        // Said once per process by whoever starts first; a wrong setting
        // must not quietly become some other network.
        Err(e) => panic!("{e}"),
    }
}

/// The node's own address on that network, and the machines' gateway.
pub fn gateway() -> Ipv4Addr {
    Ipv4Addr::from(base() + 1)
}

/// First and last address a machine can get.
pub fn pool() -> (u32, u32) {
    (base() + 2, base() + 254)
}

/// The network as text, `10.100.0.0/24`.
pub fn cidr() -> String {
    format!("{}/24", Ipv4Addr::from(base()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_slash_24_is_taken() {
        assert_eq!(parse("10.100.0.0/24"), Ok(0x0A64_0000));
        assert_eq!(parse(" 10.101.0.0/24\n"), Ok(0x0A65_0000));
        for bad in ["10.101.0.0", "10.101.0.0/16", "10.101.0.7/24", "ten/24", ""] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unset_it_is_the_network_it_always_was() {
        assert_eq!(gateway(), Ipv4Addr::new(10, 100, 0, 1));
        assert_eq!(pool(), (0x0A64_0002, 0x0A64_00FE));
        assert_eq!(cidr(), "10.100.0.0/24");
    }
}
