//! DHCP for the virtual machines on the node's bridge.
//!
//! Every VM has an address reserved for it when it is created, tied to its
//! MAC. Guests that read cloud-init are told that address in their seed. A
//! guest that does not (an imported Windows, an appliance, anything whose
//! network is simply left on DHCP) had to be configured by hand, and the
//! console showed an address the guest did not have.
//!
//! This answers DHCP on the bridge with exactly the reservation: a known MAC
//! gets its own address, an unknown one gets no answer. There is no pool and
//! no lease database: the VM list is the only state, so nothing is lost when
//! the API restarts.
//!
//! RFC 2131 as far as a reservation server needs it: DISCOVER, REQUEST,
//! INFORM. A client that has no address yet is answered at its hardware
//! address unless it asked for a broadcast: Windows Server 2025 keeps asking
//! when the answer to a request it sent without the broadcast flag comes
//! back as a broadcast.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::fd::FromRawFd;

use tracing::{debug, info, warn};

use crate::vm::state::VmState;

const BRIDGE: &str = "caiman0";
static SERVER: std::sync::LazyLock<Ipv4Addr> = std::sync::LazyLock::new(crate::vmnet::gateway);
const NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
/// The same resolvers the cloud-init seed hands out.
const NAMESERVERS: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(9, 9, 9, 9)];
/// The address never changes, so the lease only sets how often a guest
/// checks back.
const LEASE_SECS: u32 = 12 * 3600;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const BOOTREQUEST: u8 = 1;
const BOOTREPLY: u8 = 2;
/// Fixed part of a BOOTP message, before the magic cookie.
const FIXED: usize = 236;

const OPT_PAD: u8 = 0;
const OPT_NETMASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_LEASE: u8 = 51;
const OPT_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_RENEWAL: u8 = 58;
const OPT_REBINDING: u8 = 59;
const OPT_END: u8 = 255;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
const INFORM: u8 = 8;

/// What a client sent, as far as this server reads it.
#[derive(Debug, PartialEq)]
struct Request {
    kind: u8,
    xid: [u8; 4],
    flags: [u8; 2],
    ciaddr: Ipv4Addr,
    giaddr: Ipv4Addr,
    mac: [u8; 6],
    /// chaddr as sent, to be returned untouched.
    chaddr: [u8; 16],
    requested: Option<Ipv4Addr>,
    server_id: Option<Ipv4Addr>,
}

fn parse(packet: &[u8]) -> Option<Request> {
    if packet.len() < FIXED + 4 || packet[0] != BOOTREQUEST || packet[1] != 1 || packet[2] != 6 {
        return None; // not a request from an Ethernet client
    }
    if packet[FIXED..FIXED + 4] != MAGIC {
        return None; // plain BOOTP
    }
    let ip = |at: usize| Ipv4Addr::new(packet[at], packet[at + 1], packet[at + 2], packet[at + 3]);
    let mut request = Request {
        kind: 0,
        xid: packet[4..8].try_into().ok()?,
        flags: packet[10..12].try_into().ok()?,
        ciaddr: ip(12),
        giaddr: ip(24),
        mac: packet[28..34].try_into().ok()?,
        chaddr: packet[28..44].try_into().ok()?,
        requested: None,
        server_id: None,
    };

    let mut options = &packet[FIXED + 4..];
    while let Some((&code, rest)) = options.split_first() {
        match code {
            OPT_END => break,
            OPT_PAD => options = rest,
            _ => {
                let (&len, rest) = rest.split_first()?;
                let value = rest.get(..len as usize)?;
                let as_ip = || <[u8; 4]>::try_from(value).ok().map(Ipv4Addr::from);
                match code {
                    OPT_TYPE => request.kind = *value.first()?,
                    OPT_REQUESTED_IP => request.requested = as_ip(),
                    OPT_SERVER_ID => request.server_id = as_ip(),
                    _ => {}
                }
                options = &rest[len as usize..];
            }
        }
    }
    (request.kind != 0).then_some(request)
}

/// How a reply gets to the client.
#[derive(Debug, PartialEq)]
enum Deliver {
    /// The client has this address configured and answers ARP for it.
    Configured(Ipv4Addr),
    /// The client does not have the address yet: straight to its hardware
    /// address, with this IP destination.
    Hardware(Ipv4Addr, [u8; 6]),
    Broadcast,
}

/// One network this node answers DHCP on: the machines' own, on the
/// node's bridge, or an internal network with a name, on that network's.
#[derive(Clone, Debug)]
pub struct Net {
    pub bridge: String,
    /// The name of the internal network; none for the machines' own.
    pub network: Option<String>,
    /// The node's address there, which is who answers.
    pub server: Ipv4Addr,
    pub netmask: Ipv4Addr,
    /// The way out its machines are told; none for a network without one.
    pub router: Option<Ipv4Addr>,
    /// The size of frames they are told, where frames have to fit a tunnel.
    pub mtu: Option<u16>,
}

/// The machines' own network.
fn own() -> Net {
    Net { bridge: BRIDGE.into(), network: None, server: *SERVER, netmask: NETMASK, router: Some(*SERVER), mtu: crate::overlay::guest_mtu() }
}

/// The answer to a request from a client whose reservation is `reserved`,
/// and how to deliver it. `None`: stay silent.
#[cfg(test)]
fn answer(request: &Request, reserved: Ipv4Addr) -> Option<(Vec<u8>, Deliver)> {
    answer_on(&own(), request, reserved)
}

fn answer_on(net: &Net, request: &Request, reserved: Ipv4Addr) -> Option<(Vec<u8>, Deliver)> {
    if request.giaddr != Ipv4Addr::UNSPECIFIED {
        return None; // relayed from another network: not ours to answer
    }
    let (kind, yiaddr) = match request.kind {
        DISCOVER => (OFFER, reserved),
        REQUEST => {
            if request.server_id.is_some_and(|id| id != net.server) {
                return None; // the client chose another server's offer
            }
            // The address the client is asking to use, or to keep.
            let wanted = request.requested.unwrap_or(request.ciaddr);
            if wanted == reserved {
                (ACK, reserved)
            } else {
                (NAK, Ipv4Addr::UNSPECIFIED)
            }
        }
        // The client configured its address itself and only wants the rest.
        INFORM => (ACK, Ipv4Addr::UNSPECIFIED),
        _ => return None, // RELEASE, DECLINE: nothing to do for a reservation
    };

    let mut reply = vec![0u8; FIXED];
    reply[0] = BOOTREPLY;
    reply[1] = 1; // Ethernet
    reply[2] = 6;
    reply[4..8].copy_from_slice(&request.xid);
    reply[10..12].copy_from_slice(&request.flags);
    if kind != NAK {
        reply[12..16].copy_from_slice(&request.ciaddr.octets());
        reply[16..20].copy_from_slice(&yiaddr.octets());
        reply[20..24].copy_from_slice(&net.server.octets()); // siaddr
    }
    reply[28..44].copy_from_slice(&request.chaddr);
    reply.extend_from_slice(&MAGIC);

    let mut option = |code: u8, value: &[u8]| {
        reply.push(code);
        reply.push(value.len() as u8);
        reply.extend_from_slice(value);
    };
    option(OPT_TYPE, &[kind]);
    option(OPT_SERVER_ID, &net.server.octets());
    if kind != NAK {
        if request.kind != INFORM {
            option(OPT_LEASE, &LEASE_SECS.to_be_bytes());
            option(OPT_RENEWAL, &(LEASE_SECS / 2).to_be_bytes());
            option(OPT_REBINDING, &(LEASE_SECS / 8 * 7).to_be_bytes());
        }
        option(OPT_NETMASK, &net.netmask.octets());
        // A network with no way out has no router to tell of, and nobody
        // to ask for names.
        if let Some(router) = net.router {
            option(OPT_ROUTER, &router.octets());
            let dns: Vec<u8> = NAMESERVERS.iter().flat_map(|a| a.octets()).collect();
            option(OPT_DNS, &dns);
        }
        // Interface MTU (option 26), where frames have to fit a tunnel.
        if let Some(mtu) = net.mtu {
            option(26, &mtu.to_be_bytes());
        }
    }
    reply.push(OPT_END);
    reply.resize(reply.len().max(300), 0); // the minimum some clients insist on

    let wants_broadcast = request.flags[0] & 0x80 != 0;
    let to = if kind == NAK {
        Deliver::Broadcast // the client must not use any address it holds
    } else if request.ciaddr != Ipv4Addr::UNSPECIFIED {
        Deliver::Configured(request.ciaddr)
    } else if wants_broadcast {
        Deliver::Broadcast
    } else {
        Deliver::Hardware(yiaddr, request.mac)
    };
    Some((reply, to))
}

fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let mut mac = [0u8; 6];
    let mut parts = text.split(':');
    for byte in &mut mac {
        *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(mac)
}

/// The address reserved for the VM with this MAC, from the VM list, and
/// whether the card is the machine's first. On an internal network with
/// a name: for the card the machine has on that network, its first or
/// another.
fn reservation(mac: [u8; 6], vms: &[VmState], network: Option<&str>) -> Option<(Ipv4Addr, bool)> {
    let Some(network) = network else {
        return vms.iter().find(|vm| parse_mac(&vm.mac) == Some(mac)).and_then(|vm| Some((vm.ip.as_deref()?.parse().ok()?, true)));
    };
    vms.iter().find_map(|vm| {
        if vm.network.as_deref() == Some(network) && parse_mac(&vm.mac) == Some(mac) {
            return Some((vm.ip.as_deref()?.parse().ok()?, true));
        }
        vm.nics.iter().find(|nic| nic.network == network && parse_mac(&nic.mac) == Some(mac)).and_then(|nic| Some((nic.ip.as_deref()?.parse().ok()?, false)))
    })
}

/// A UDP socket on port 67 that only sees and uses the bridge.
fn open(bridge: &str) -> std::io::Result<UdpSocket> {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let socket = UdpSocket::from_raw_fd(fd); // closes on any early return
        let on: libc::c_int = 1;
        let set = |level, name, value: *const libc::c_void, len| {
            if libc::setsockopt(fd, level, name, value, len) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        };
        let int = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        set(libc::SOL_SOCKET, libc::SO_REUSEADDR, &on as *const _ as *const _, int)?;
        set(libc::SOL_SOCKET, libc::SO_BROADCAST, &on as *const _ as *const _, int)?;
        // Bound to the bridge: requests from anywhere else never arrive, and
        // broadcasts go out on the bridge and nowhere else.
        set(libc::SOL_SOCKET, libc::SO_BINDTODEVICE, bridge.as_ptr() as *const _, bridge.len() as libc::socklen_t)?;

        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = 67u16.to_be();
        if libc::bind(fd, &addr as *const _ as *const libc::sockaddr, std::mem::size_of_val(&addr) as libc::socklen_t) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(socket)
    }
}

/// Tell the kernel which hardware address `ip` is at on the bridge, so that
/// a packet for it goes out without an ARP question the client, which does
/// not have the address yet, could not answer.
fn pin_neighbour(socket: &UdpSocket, bridge: &str, ip: Ipv4Addr, mac: [u8; 6]) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe {
        let mut entry: libc::arpreq = std::mem::zeroed();
        let pa = &mut entry.arp_pa as *mut libc::sockaddr as *mut libc::sockaddr_in;
        (*pa).sin_family = libc::AF_INET as libc::sa_family_t;
        (*pa).sin_addr.s_addr = u32::from_ne_bytes(ip.octets());
        entry.arp_ha.sa_family = libc::ARPHRD_ETHER;
        for (to, from) in entry.arp_ha.sa_data.iter_mut().zip(mac) {
            *to = from as libc::c_char;
        }
        entry.arp_flags = libc::ATF_COM;
        for (to, from) in entry.arp_dev.iter_mut().zip(bridge.bytes()) {
            *to = from as libc::c_char;
        }
        if libc::ioctl(socket.as_raw_fd(), libc::SIOCSARP as _, &entry) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Answer on one network until its bridge is gone, if it is one that goes.
fn serve(net: Net, socket: UdpSocket) {
    let bridge = net.bridge.clone();
    // A bridge that may be taken away is looked for now and then.
    if net.network.is_some() {
        let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    }
    let mut packet = [0u8; 1500];
    loop {
        let len = match socket.recv_from(&mut packet) {
            Ok((len, _)) => len,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if !std::path::Path::new(&format!("/sys/class/net/{bridge}")).exists() {
                    return;
                }
                continue;
            }
            Err(e) => {
                if net.network.is_some() && !std::path::Path::new(&format!("/sys/class/net/{bridge}")).exists() {
                    return;
                }
                warn!("dhcp: receive failed on {bridge}: {e}");
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
        };
        let Some(request) = parse(&packet[..len]) else { continue };
        let mac = request.mac.map(|b| format!("{b:02x}")).join(":");
        let Some((reserved, first)) = reservation(request.mac, &VmState::list_all(), net.network.as_deref()) else {
            debug!("dhcp: {mac} is not one of this node's VMs on {bridge}; no answer");
            continue;
        };
        // A card beyond the first brings no way out: the machine's
        // gateway and name servers are its first card's.
        let told = if first { None } else { Some(Net { router: None, ..net.clone() }) };
        let Some((reply, deliver)) = answer_on(told.as_ref().unwrap_or(&net), &request, reserved) else { continue };
        let to = match deliver {
            Deliver::Configured(ip) => ip,
            Deliver::Broadcast => Ipv4Addr::BROADCAST,
            Deliver::Hardware(ip, mac) => match pin_neighbour(&socket, &bridge, ip, mac) {
                Ok(()) => ip,
                Err(e) => {
                    debug!("dhcp: no neighbour entry for {ip} ({e}); broadcasting");
                    Ipv4Addr::BROADCAST
                }
            },
        };
        match socket.send_to(&reply, SocketAddrV4::new(to, 68)) {
            Ok(_) => debug!("dhcp: {mac} type {} -> {reserved}", request.kind),
            Err(e) => warn!("dhcp: answering {mac}: {e}"),
        }
    }
}

/// Serve DHCP on the bridge for as long as the process lives. The bridge is
/// created with the first VM, so its absence is waited out, not an error.
pub fn spawn() {
    let serve = || {
        let mut told = false;
        let socket = loop {
            match open(BRIDGE) {
                Ok(socket) => break socket,
                Err(e) => {
                    if !told {
                        info!("dhcp: waiting for {BRIDGE} ({e})");
                        told = true;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(10));
                }
            }
        };
        info!("dhcp: answering on {BRIDGE} with each VM's reserved address");
        serve(own(), socket);
    };
    if let Err(e) = std::thread::Builder::new().name("dhcp".into()).spawn(serve) {
        warn!("dhcp: could not start: {e}");
    }
}

/// Answer on the bridge of an internal network with a name, from now and
/// until that bridge is taken away. Asked again while it is being
/// answered, it does nothing.
pub fn serve_on(net: Net) {
    static ANSWERING: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    let bridge = net.bridge.clone();
    if !ANSWERING.lock().unwrap_or_else(|e| e.into_inner()).insert(bridge.clone()) {
        return;
    }
    let done = bridge.clone();
    let run = move || {
        match open(&net.bridge) {
            Ok(socket) => {
                info!("dhcp: answering on {} with the addresses of the network {}", net.bridge, net.network.as_deref().unwrap_or("?"));
                serve(net, socket);
            }
            Err(e) => {
                warn!("dhcp: cannot answer on {}: {e}", net.bridge);
                // Not asked for again at once.
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        }
        ANSWERING.lock().unwrap_or_else(|e| e.into_inner()).remove(&done);
    };
    if let Err(e) = std::thread::Builder::new().name(format!("dhcp-{bridge}")).spawn(run) {
        warn!("dhcp: could not start on {bridge}: {e}");
        ANSWERING.lock().unwrap_or_else(|e| e.into_inner()).remove(&bridge);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0x02, 0xca, 0x66, 0x6b, 0x99, 0xe0];
    const RESERVED: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 42);

    /// A client message as a real client builds it.
    fn message(kind: u8, ciaddr: Ipv4Addr, options: &[(u8, &[u8])]) -> Vec<u8> {
        let mut m = vec![0u8; FIXED];
        m[0] = BOOTREQUEST;
        m[1] = 1;
        m[2] = 6;
        m[4..8].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        m[12..16].copy_from_slice(&ciaddr.octets());
        m[28..34].copy_from_slice(&MAC);
        m.extend_from_slice(&MAGIC);
        m.extend_from_slice(&[OPT_TYPE, 1, kind]);
        // What Windows sends along: client id, host name, parameter list.
        m.extend_from_slice(&[61, 7, 1]);
        m.extend_from_slice(&MAC);
        m.extend_from_slice(&[12, 3, b'w', b'i', b'n']);
        for (code, value) in options {
            m.push(*code);
            m.push(value.len() as u8);
            m.extend_from_slice(value);
        }
        m.extend_from_slice(&[55, 4, 1, 3, 6, 15, OPT_END]);
        m
    }

    /// The options of a reply, by code.
    fn options(reply: &[u8]) -> std::collections::HashMap<u8, Vec<u8>> {
        assert_eq!(reply[FIXED..FIXED + 4], MAGIC);
        let mut found = std::collections::HashMap::new();
        let mut rest = &reply[FIXED + 4..];
        while rest[0] != OPT_END {
            let len = rest[1] as usize;
            found.insert(rest[0], rest[2..2 + len].to_vec());
            rest = &rest[2 + len..];
        }
        found
    }

    fn yiaddr(reply: &[u8]) -> Ipv4Addr {
        Ipv4Addr::new(reply[16], reply[17], reply[18], reply[19])
    }

    #[test]
    fn a_discover_is_offered_the_reserved_address_with_everything_needed_to_use_it() {
        let request = parse(&message(DISCOVER, Ipv4Addr::UNSPECIFIED, &[])).unwrap();
        let (reply, to) = answer(&request, RESERVED).unwrap();

        assert_eq!(to, Deliver::Hardware(RESERVED, MAC), "no address yet and no broadcast asked for");
        assert_eq!(reply[0], BOOTREPLY);
        assert_eq!(reply[4..8], [0xde, 0xad, 0xbe, 0xef], "same transaction");
        assert_eq!(reply[28..34], MAC);
        assert_eq!(yiaddr(&reply), RESERVED);
        assert!(reply.len() >= 300);

        let o = options(&reply);
        assert_eq!(o[&OPT_TYPE], [OFFER]);
        assert_eq!(o[&OPT_SERVER_ID], SERVER.octets());
        assert_eq!(o[&OPT_NETMASK], [255, 255, 255, 0]);
        assert_eq!(o[&OPT_ROUTER], [10, 100, 0, 1]);
        assert_eq!(o[&OPT_DNS], [1, 1, 1, 1, 9, 9, 9, 9]);
        assert_eq!(o[&OPT_LEASE], LEASE_SECS.to_be_bytes());
    }

    #[test]
    fn a_request_for_the_reserved_address_is_acknowledged() {
        let request = parse(&message(
            REQUEST,
            Ipv4Addr::UNSPECIFIED,
            &[(OPT_REQUESTED_IP, &RESERVED.octets()), (OPT_SERVER_ID, &SERVER.octets())],
        ))
        .unwrap();
        let (reply, to) = answer(&request, RESERVED).unwrap();
        assert_eq!(options(&reply)[&OPT_TYPE], [ACK]);
        assert_eq!(yiaddr(&reply), RESERVED);
        assert_eq!(to, Deliver::Hardware(RESERVED, MAC));
    }

    #[test]
    fn a_client_that_asks_for_a_broadcast_gets_one() {
        let mut discover = message(DISCOVER, Ipv4Addr::UNSPECIFIED, &[]);
        discover[10] = 0x80;
        let (reply, to) = answer(&parse(&discover).unwrap(), RESERVED).unwrap();
        assert_eq!(to, Deliver::Broadcast);
        assert_eq!(reply[10], 0x80, "the flag is returned");
    }

    #[test]
    fn a_renewal_is_answered_at_the_clients_own_address() {
        let request = parse(&message(REQUEST, RESERVED, &[])).unwrap();
        let (reply, to) = answer(&request, RESERVED).unwrap();
        assert_eq!(options(&reply)[&OPT_TYPE], [ACK]);
        assert_eq!(to, Deliver::Configured(RESERVED));
    }

    #[test]
    fn a_request_for_any_other_address_is_refused() {
        // A guest that remembers an address from before it was imported.
        let old = Ipv4Addr::new(192, 168, 1, 77);
        let request = parse(&message(REQUEST, Ipv4Addr::UNSPECIFIED, &[(OPT_REQUESTED_IP, &old.octets())])).unwrap();
        let (reply, to) = answer(&request, RESERVED).unwrap();
        let o = options(&reply);
        assert_eq!(o[&OPT_TYPE], [NAK]);
        assert!(!o.contains_key(&OPT_ROUTER));
        assert_eq!(yiaddr(&reply), Ipv4Addr::UNSPECIFIED);
        assert_eq!(to, Deliver::Broadcast);
    }

    #[test]
    fn a_request_meant_for_another_server_gets_no_answer() {
        let other = Ipv4Addr::new(10, 100, 0, 200);
        let request = parse(&message(REQUEST, Ipv4Addr::UNSPECIFIED, &[(OPT_SERVER_ID, &other.octets())])).unwrap();
        assert!(answer(&request, RESERVED).is_none());
    }

    #[test]
    fn an_inform_gets_the_network_settings_and_no_address() {
        let request = parse(&message(INFORM, RESERVED, &[])).unwrap();
        let (reply, to) = answer(&request, RESERVED).unwrap();
        let o = options(&reply);
        assert_eq!(o[&OPT_TYPE], [ACK]);
        assert_eq!(yiaddr(&reply), Ipv4Addr::UNSPECIFIED);
        assert!(!o.contains_key(&OPT_LEASE));
        assert_eq!(o[&OPT_ROUTER], [10, 100, 0, 1]);
        assert_eq!(to, Deliver::Configured(RESERVED));
    }

    #[test]
    fn releases_relayed_requests_and_junk_are_ignored() {
        let release = parse(&message(7, RESERVED, &[])).unwrap();
        assert!(answer(&release, RESERVED).is_none());

        let mut relayed = message(DISCOVER, Ipv4Addr::UNSPECIFIED, &[]);
        relayed[24..28].copy_from_slice(&[192, 168, 0, 1]);
        assert!(answer(&parse(&relayed).unwrap(), RESERVED).is_none());

        assert!(parse(&[]).is_none());
        assert!(parse(&[0u8; 400]).is_none());
        let mut reply = message(DISCOVER, Ipv4Addr::UNSPECIFIED, &[]);
        reply[0] = BOOTREPLY; // another server's answer seen on the bridge
        assert!(parse(&reply).is_none());
        // An option that claims more bytes than the packet has.
        let mut cut = message(DISCOVER, Ipv4Addr::UNSPECIFIED, &[]);
        cut.truncate(FIXED + 4 + 3 + 2);
        assert!(parse(&cut).is_none());
    }

    #[test]
    fn a_mac_is_read_as_the_vm_list_writes_it() {
        assert_eq!(parse_mac("02:ca:66:6b:99:e0"), Some(MAC));
        assert_eq!(parse_mac("02:CA:66:6B:99:E0"), Some(MAC));
        assert_eq!(parse_mac("02:ca:66:6b:99"), None);
        assert_eq!(parse_mac("02:ca:66:6b:99:e0:01"), None);
        assert_eq!(parse_mac("not a mac"), None);
    }
}
