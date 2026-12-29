//! Whether a network of the site truly reaches a node.
//!
//! A node is taken to carry a network when it has the bridge and, for a
//! VLAN, a bridge that tells VLANs apart. That says what the node is set
//! up for, not what the switch it hangs from lets through: a port that
//! does not carry VLAN 20 looks the same from here as one that does, and
//! a machine moved or recovered to that node would start with nobody to
//! talk to.
//!
//! So the nodes ask each other. One sends a small frame of its own kind
//! to everyone in the VLAN, out of the bridge's physical ports, the way
//! a machine's frames go. Every node that hears it answers the asker,
//! saying which cluster and node it is. The asker then knows whom that
//! VLAN joins it to. It asks once more with a frame as large as the port
//! allows, to learn whether whole frames pass too.
//!
//! What each node heard goes in the record. A node that hears none of
//! the others of a network, while those hear each other, is cut off from
//! it: no machine of that network is placed, moved or recovered there
//! until it hears them again. Where nobody hears anybody nothing is held
//! back: the nodes may be kept from seeing each other on purpose, and
//! what is not known must not stop anything.
//!
//! The same question serves between two clusters before a machine is
//! sent across: the node that would take it asks in the machine's VLAN
//! and looks for the node it comes from among the answers.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::warn;

use crate::events::{note, Level};
use crate::networks::Network;

/// The first of the two types IEEE 802 keeps for local experiments: no
/// switch gives it a meaning, so it is carried like any other frame.
const KIND_OF_FRAME: u16 = 0x88B5;
const VLAN_TAG: u16 = 0x8100;
const MARK: &[u8; 8] = b"CAIMANR1";
const ASK: u8 = 1;
const ANSWER: u8 = 2;
/// The least a frame carries after its header.
const SMALL: usize = 46;
/// How long answers are waited for. Nodes of one site answer in well
/// under a millisecond; this is for a busy one.
pub const WAIT: Duration = Duration::from_millis(700);
/// Times a question is asked before a node that did not answer is taken
/// not to hear: one lost frame must not move machines about.
const TRIES: usize = 3;
const EVERY: Duration = Duration::from_secs(60);
/// What a node heard is said again this often even if nothing changed,
/// so that the others can tell it is still asking.
const SAID_AGAIN: i64 = 300;
/// After this long without a word, what a node last heard is not counted.
const STALE: i64 = 900;
/// Answers a node gives in a second, to all askers together: anything
/// on the VLAN can ask.
const ANSWERS_A_SECOND: u32 = 50;

fn key(node: u64) -> String {
    format!("node/{node}/reach")
}

/// Whether the nodes ask each other at all. `CAIMAN_REACH=off` on every
/// node goes back to trusting the set-up alone.
pub fn on() -> bool {
    !std::env::var("CAIMAN_REACH").is_ok_and(|v| matches!(v.trim(), "off" | "0" | "no" | "false"))
}

// ---- the frames -------------------------------------------------------------------------

/// Who answered.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Heard {
    /// The cluster's identifier, `cl-…`; empty from a node that is in none.
    pub cluster: String,
    pub node: u64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
enum Said {
    Ask,
    Answer(Heard),
}

#[derive(Clone, Debug, PartialEq)]
struct Message {
    nonce: [u8; 8],
    /// The VLAN it was sent in, 0 for none: the answer goes back in it.
    vlan: u16,
    said: Said,
}

/// A whole frame: `size` is what it carries after the header, as an MTU
/// counts it.
fn frame(to: [u8; 6], from: [u8; 6], message: &Message, size: usize) -> Vec<u8> {
    let mut f = Vec::with_capacity(18 + size);
    f.extend_from_slice(&to);
    f.extend_from_slice(&from);
    if message.vlan != 0 {
        f.extend_from_slice(&VLAN_TAG.to_be_bytes());
        f.extend_from_slice(&(message.vlan & 0x0fff).to_be_bytes());
    }
    f.extend_from_slice(&KIND_OF_FRAME.to_be_bytes());
    let start = f.len();
    f.extend_from_slice(MARK);
    f.extend_from_slice(&message.nonce);
    f.extend_from_slice(&message.vlan.to_be_bytes());
    match &message.said {
        Said::Ask => f.push(ASK),
        Said::Answer(who) => {
            f.push(ANSWER);
            f.extend_from_slice(&who.node.to_be_bytes());
            for text in [&who.cluster, &who.name] {
                let bytes = &text.as_bytes()[..text.len().min(64)];
                f.push(bytes.len() as u8);
                f.extend_from_slice(bytes);
            }
        }
    }
    let carried = f.len() - start;
    f.resize(start + carried.max(size.max(SMALL)), 0);
    f
}

/// What a frame says, who sent it, and how much it carried. None for
/// anything that is not one of ours.
fn read(f: &[u8]) -> Option<([u8; 6], Message, usize)> {
    let from: [u8; 6] = f.get(6..12)?.try_into().ok()?;
    let mut at = 12;
    // The kernel usually takes the tag off before a socket sees the
    // frame; where it does not, it is stepped over.
    if f.get(at..at + 2)? == VLAN_TAG.to_be_bytes() {
        at += 4;
    }
    if f.get(at..at + 2)? != KIND_OF_FRAME.to_be_bytes() {
        return None;
    }
    let body = f.get(at + 2..)?;
    if body.get(..8)? != MARK {
        return None;
    }
    let nonce: [u8; 8] = body.get(8..16)?.try_into().ok()?;
    let vlan = u16::from_be_bytes(body.get(16..18)?.try_into().ok()?);
    let said = match *body.get(18)? {
        ASK => Said::Ask,
        ANSWER => {
            let node = u64::from_be_bytes(body.get(19..27)?.try_into().ok()?);
            let mut at = 27;
            let mut text = || {
                let len = *body.get(at)? as usize;
                let t = String::from_utf8(body.get(at + 1..at + 1 + len)?.to_vec()).ok()?;
                at += 1 + len;
                Some(t)
            };
            let cluster = text()?;
            let name = text()?;
            Said::Answer(Heard { cluster, node, name })
        }
        _ => return None,
    };
    Some((from, Message { nonce, vlan, said }, body.len()))
}

// ---- the sockets ------------------------------------------------------------------------

fn index_of(interface: &str) -> std::io::Result<i32> {
    let name = std::ffi::CString::new(interface).map_err(std::io::Error::other)?;
    // SAFETY: a plain libc call on a string owned here.
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    if index == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(index as i32)
}

fn address_of(interface: &str) -> Option<[u8; 6]> {
    let text = std::fs::read_to_string(format!("{}/{interface}/address", crate::networks::sys())).ok()?;
    let bytes: Vec<u8> = text.trim().split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
    bytes.try_into().ok()
}

fn mtu_of(interface: &str) -> usize {
    std::fs::read_to_string(format!("{}/{interface}/mtu", crate::networks::sys())).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(1500)
}

/// A socket on one interface that is handed our frames and no others:
/// the kernel drops the rest before copying them, so listening on a busy
/// port costs next to nothing.
fn open(interface: &str) -> std::io::Result<i32> {
    let index = index_of(interface)?;
    // Our type right after the addresses, or after a VLAN tag.
    let only_ours = [
        libc::sock_filter { code: 0x28, jt: 0, jf: 0, k: 12 },
        libc::sock_filter { code: 0x15, jt: 3, jf: 0, k: KIND_OF_FRAME as u32 },
        libc::sock_filter { code: 0x15, jt: 0, jf: 3, k: VLAN_TAG as u32 },
        libc::sock_filter { code: 0x28, jt: 0, jf: 0, k: 16 },
        libc::sock_filter { code: 0x15, jt: 0, jf: 1, k: KIND_OF_FRAME as u32 },
        libc::sock_filter { code: 0x06, jt: 0, jf: 0, k: 0x0004_0000 },
        libc::sock_filter { code: 0x06, jt: 0, jf: 0, k: 0 },
    ];
    let program = libc::sock_fprog { len: only_ours.len() as u16, filter: only_ours.as_ptr() as *mut _ };
    // SAFETY: plain libc calls on values owned here; the socket is closed
    // on every path that does not return it.
    unsafe {
        let protocol = (libc::ETH_P_ALL as u16).to_be();
        let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, protocol as i32);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fail = |fd: i32| {
            let e = std::io::Error::last_os_error();
            libc::close(fd);
            Err(e)
        };
        // The filter goes on before the socket is tied to the interface,
        // so nothing else is ever queued on it.
        if libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, (&program as *const libc::sock_fprog).cast(), std::mem::size_of::<libc::sock_fprog>() as u32) < 0 {
            return fail(fd);
        }
        let wait = libc::timeval { tv_sec: 1, tv_usec: 0 };
        if libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&wait as *const libc::timeval).cast(), std::mem::size_of::<libc::timeval>() as u32) < 0 {
            return fail(fd);
        }
        let mut at: libc::sockaddr_ll = std::mem::zeroed();
        at.sll_family = libc::AF_PACKET as u16;
        at.sll_protocol = protocol;
        at.sll_ifindex = index;
        if libc::bind(fd, (&at as *const libc::sockaddr_ll).cast(), std::mem::size_of::<libc::sockaddr_ll>() as u32) < 0 {
            return fail(fd);
        }
        Ok(fd)
    }
}

fn send(fd: i32, index: i32, frame: &[u8]) -> std::io::Result<()> {
    // SAFETY: plain libc calls on values owned here.
    unsafe {
        let mut to: libc::sockaddr_ll = std::mem::zeroed();
        to.sll_family = libc::AF_PACKET as u16;
        to.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        to.sll_ifindex = index;
        to.sll_halen = 6;
        to.sll_addr[..6].copy_from_slice(&frame[..6]);
        let sent = libc::sendto(fd, frame.as_ptr().cast(), frame.len(), 0, (&to as *const libc::sockaddr_ll).cast(), std::mem::size_of::<libc::sockaddr_ll>() as u32);
        if sent < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// What this node answers with.
fn me() -> &'static RwLock<Heard> {
    static ME: OnceLock<RwLock<Heard>> = OnceLock::new();
    ME.get_or_init(|| RwLock::new(Heard { cluster: String::new(), node: 0, name: sysinfo::System::host_name().unwrap_or_default() }))
}

/// The questions this node is waiting on, and who has answered each:
/// with the largest frame an answer to it came in.
type Waiting = HashMap<[u8; 8], Vec<(Heard, usize)>>;

fn waiting() -> &'static Mutex<Waiting> {
    static WAITING: OnceLock<Mutex<Waiting>> = OnceLock::new();
    WAITING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The interfaces being listened on, each with its socket.
fn ears() -> &'static Mutex<BTreeMap<String, i32>> {
    static EARS: OnceLock<Mutex<BTreeMap<String, i32>>> = OnceLock::new();
    EARS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Listens on one interface until it is gone: answers what is asked and
/// keeps the answers to what this node asked.
fn listen(interface: String, fd: i32) {
    let Ok(index) = index_of(&interface) else { return };
    let mut buf = vec![0u8; 65536];
    let (mut second, mut answered) = (Instant::now(), 0u32);
    loop {
        // SAFETY: plain libc calls; `buf` and `from` are owned here and
        // sized as the calls are told.
        let (got, kind) = unsafe {
            let mut from: libc::sockaddr_ll = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::sockaddr_ll>() as u32;
            let got = libc::recvfrom(fd, buf.as_mut_ptr().cast(), buf.len(), 0, (&mut from as *mut libc::sockaddr_ll).cast(), &mut len);
            (got, from.sll_pkttype)
        };
        if got < 0 {
            let e = std::io::Error::last_os_error();
            if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) {
                if std::path::Path::new(&format!("{}/{interface}", crate::networks::sys())).exists() {
                    continue;
                }
            } else {
                warn!("reach: listening on {interface}: {e}");
            }
            break;
        }
        // What this node itself sent out of the interface is shown too.
        if kind == libc::PACKET_OUTGOING as u8 {
            continue;
        }
        let Some((from, message, carried)) = read(&buf[..got as usize]) else { continue };
        match message.said {
            Said::Ask => {
                if second.elapsed() >= Duration::from_secs(1) {
                    (second, answered) = (Instant::now(), 0);
                }
                answered += 1;
                if answered > ANSWERS_A_SECOND {
                    continue;
                }
                let Some(mine) = address_of(&interface) else { continue };
                let who = me().read().unwrap().clone();
                // As large as the question, to say that a frame of that
                // size passes this way too; never larger than this port
                // sends.
                let size = carried.min(mtu_of(&interface));
                let answer = frame(from, mine, &Message { nonce: message.nonce, vlan: message.vlan, said: Said::Answer(who) }, size);
                if let Err(e) = send(fd, index, &answer) {
                    warn!("reach: answering through {interface}: {e}");
                }
            }
            Said::Answer(who) => {
                if let Some(answers) = waiting().lock().unwrap().get_mut(&message.nonce) {
                    answers.push((who, carried));
                }
            }
        }
    }
    // SAFETY: the socket is this thread's to close; nobody sends on it
    // once it is out of the list.
    ears().lock().unwrap().remove(&interface);
    unsafe { libc::close(fd) };
}

/// Listen on every physical port of the bridge, and stop holding the
/// ones that are gone.
fn keep_listening() {
    let Some(carrier) = crate::networks::carrier_here() else { return };
    for port in crate::networks::uplinks(&carrier.bridge) {
        let mut ears = ears().lock().unwrap();
        if ears.contains_key(&port) {
            continue;
        }
        match open(&port) {
            Ok(fd) => {
                ears.insert(port.clone(), fd);
                std::thread::Builder::new().name(format!("reach-{port}")).spawn(move || listen(port, fd)).ok();
            }
            Err(e) => warn!("reach: cannot listen on {port}: {e}"),
        }
    }
}

/// Ask everyone in `vlan` (None: the bridge's untagged network) who is
/// there, once, with a frame that carries `size` bytes or as much as each
/// port sends if that is less. Who answered, and whether a frame of that
/// size came back from it.
fn ask_once(vlan: Option<u16>, size: usize, wait: Duration) -> Vec<(Heard, bool)> {
    keep_listening();
    let nonce: [u8; 8] = rand::random();
    waiting().lock().unwrap().insert(nonce, Vec::new());
    let ports: Vec<(String, i32)> = ears().lock().unwrap().iter().map(|(p, fd)| (p.clone(), *fd)).collect();
    let mut sent = 0usize;
    for (port, fd) in &ports {
        let (Ok(index), Some(mine)) = (index_of(port), address_of(port)) else { continue };
        let carries = size.min(mtu_of(port));
        sent = sent.max(carries);
        let question = frame([0xff; 6], mine, &Message { nonce, vlan: vlan.unwrap_or(0), said: Said::Ask }, carries);
        if let Err(e) = send(*fd, index, &question) {
            warn!("reach: asking through {port}: {e}");
        }
    }
    std::thread::sleep(wait);
    let answers = waiting().lock().unwrap().remove(&nonce).unwrap_or_default();
    let mut heard: BTreeMap<Heard, bool> = BTreeMap::new();
    for (who, carried) in answers {
        *heard.entry(who).or_default() |= carried >= sent.max(SMALL);
    }
    heard.into_iter().collect()
}

/// Who is there in `vlan`, asked a few times over so that one lost frame
/// does not count: everyone who answered at least once, and whether whole
/// frames (as large as this node's ports send) came back from each.
pub async fn ask(vlan: Option<u16>) -> Vec<Answered> {
    tokio::task::spawn_blocking(move || {
        let whole = crate::networks::carrier_here().map(|c| crate::networks::uplinks(&c.bridge).iter().map(|p| mtu_of(p)).max().unwrap_or(1500)).unwrap_or(1500);
        let mut all: BTreeMap<Heard, bool> = BTreeMap::new();
        for size in [SMALL, whole] {
            for _ in 0..TRIES {
                let got = ask_once(vlan, size, WAIT);
                let before = all.len();
                for (who, came_whole) in got {
                    *all.entry(who).or_default() |= size == whole && came_whole;
                }
                // Nobody new, and with the large frame everyone already
                // known came back whole: asking again adds nothing.
                if all.len() == before && (size == SMALL || all.values().all(|w| *w)) && !all.is_empty() {
                    break;
                }
            }
        }
        all.into_iter().map(|(who, whole)| Answered { who, whole }).collect()
    })
    .await
    .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answered {
    #[serde(flatten)]
    pub who: Heard,
    /// Whether a frame as large as the asker's ports send came back.
    pub whole: bool,
}

// ---- what the cluster makes of it -------------------------------------------------------

/// What one node heard, as it says it in the record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hears {
    /// Seconds since 1970.
    pub at: i64,
    /// By VLAN, `0` for the untagged network: the members heard in it,
    /// and those of them whole frames came back from.
    pub vlans: BTreeMap<u16, InVlan>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InVlan {
    pub heard: BTreeSet<u64>,
    pub whole: BTreeSet<u64>,
}

/// How a network stands on one node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// It hears other nodes of the network.
    Reached,
    /// It hears other nodes, but not with whole frames.
    SmallFrames,
    /// It hears none, and the others hear each other.
    CutOff,
    /// Nobody hears anybody in this network, or there is nobody else to
    /// hear: nothing can be said.
    Unknown,
    /// The node has said nothing of late.
    NotAsked,
}

/// How a network stands on each node that is set up for it, from what
/// each of them heard (None: said nothing of late). Two nodes are joined
/// when either heard the other, since an answer has gone both ways. The
/// nodes of the largest group that are joined are reached; one outside it
/// is cut off, but only when that group is of two or more and no other
/// is as large: with two groups of the same size nobody can tell which
/// side is the network.
pub fn judge(set_up: &BTreeSet<u64>, heard: &BTreeMap<u64, Option<InVlan>>) -> BTreeMap<u64, State> {
    let said = |n: &u64| heard.get(n).and_then(|h| h.as_ref());
    let joined = |a: &u64, b: &u64| said(a).is_some_and(|h| h.heard.contains(b)) || said(b).is_some_and(|h| h.heard.contains(a));
    // The groups, by walking from each node not yet in one.
    let mut groups: Vec<BTreeSet<u64>> = Vec::new();
    for start in set_up {
        if groups.iter().any(|g| g.contains(start)) {
            continue;
        }
        let mut group = BTreeSet::from([*start]);
        let mut edge = vec![*start];
        while let Some(at) = edge.pop() {
            for other in set_up {
                if !group.contains(other) && joined(&at, other) {
                    group.insert(*other);
                    edge.push(*other);
                }
            }
        }
        groups.push(group);
    }
    let largest = groups.iter().map(BTreeSet::len).max().unwrap_or(0);
    let the_network = (largest >= 2 && groups.iter().filter(|g| g.len() == largest).count() == 1).then(|| groups.iter().find(|g| g.len() == largest).cloned().unwrap_or_default());
    set_up
        .iter()
        .map(|n| {
            let state = match (said(n), &the_network) {
                (None, Some(net)) if net.contains(n) => State::Reached,
                (None, _) => State::NotAsked,
                (Some(_), None) => State::Unknown,
                (Some(h), Some(net)) if net.contains(n) => {
                    // Whole frames with at least one of those it hears; a
                    // node only others heard is judged by what they say.
                    let whole = !h.whole.is_empty() || h.heard.is_empty() && set_up.iter().any(|o| said(o).is_some_and(|x| x.whole.contains(n)));
                    if whole { State::Reached } else { State::SmallFrames }
                }
                (Some(_), Some(_)) => State::CutOff,
            };
            (*n, state)
        })
        .collect()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

async fn said_by(cluster: &Cluster, node: u64) -> Option<Hears> {
    let hears: Hears = cluster.get(&key(node)).await.and_then(|v| serde_json::from_value(v).ok())?;
    (now() - hears.at <= STALE).then_some(hears)
}

/// How `network` stands on each of the members set up for it.
pub async fn states(cluster: &Cluster, network: &Network, set_up: &BTreeSet<u64>) -> BTreeMap<u64, State> {
    states_knowing(cluster, network, set_up, None).await
}

/// The same, with what this node has just heard taken from `mine` and not
/// from the record: a node that is not the leader may read its own record a
/// moment behind what it has just written, and would say what became of a
/// network a whole round late.
async fn states_knowing(cluster: &Cluster, network: &Network, set_up: &BTreeSet<u64>, mine: Option<&Hears>) -> BTreeMap<u64, State> {
    let vlan = network.vlan.unwrap_or(0);
    let mut heard = BTreeMap::new();
    for node in set_up {
        let said = match mine {
            Some(mine) if *node == cluster.id() => Some(mine.clone()),
            _ => said_by(cluster, *node).await,
        };
        heard.insert(*node, said.map(|h| h.vlans.get(&vlan).cloned().unwrap_or_default()));
    }
    judge(set_up, &heard)
}

/// The members set up for `network` that it does not reach.
pub async fn cut_off(cluster: &Cluster, network: &Network, set_up: &BTreeSet<u64>) -> BTreeSet<u64> {
    if !on() {
        return BTreeSet::new();
    }
    states(cluster, network, set_up).await.into_iter().filter(|(_, s)| *s == State::CutOff).map(|(n, _)| n).collect()
}

/// Runs for the life of the API: listens, asks in every VLAN that has a
/// network, says in the record what it heard, and says in the events
/// when a network stops reaching this node or reaches it again.
pub async fn run() {
    if !on() {
        return;
    }
    let mut last_said: Option<Hears> = None;
    let mut was: BTreeMap<String, State> = BTreeMap::new();
    tokio::time::sleep(Duration::from_secs(10)).await;
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            let name = crate::timing::name_of(&cluster, cluster.id()).await;
            let id = crate::identity::of(&cluster).await.map(|i| i.id).unwrap_or_default();
            *me().write().unwrap() = Heard { cluster: id.clone(), node: cluster.id(), name };
            tokio::task::spawn_blocking(keep_listening).await.ok();
            let networks = crate::networks::all().await;
            let here = crate::networks::carrier_here();
            let mut hears = Hears { at: now(), vlans: BTreeMap::new() };
            for network in networks.iter().filter(|n| n.internal.is_none() && crate::networks::can_carry(here.as_ref(), n)) {
                let vlan = network.vlan.unwrap_or(0);
                if hears.vlans.contains_key(&vlan) {
                    continue;
                }
                let answers = ask(network.vlan).await;
                let ours = answers.iter().filter(|a| a.who.cluster == id && a.who.node != cluster.id());
                hears.vlans.insert(vlan, InVlan { heard: ours.clone().map(|a| a.who.node).collect(), whole: ours.filter(|a| a.whole).map(|a| a.who.node).collect() });
            }
            let heard_now = hears.clone();
            let changed = last_said.as_ref().map(|l| l.vlans != hears.vlans || hears.at - l.at >= SAID_AGAIN).unwrap_or(true);
            if changed && cluster.status().has_quorum && cluster.write(Command::Put { key: key(cluster.id()), value: json!(hears) }).await.is_ok() {
                last_said = Some(hears);
            }
            // What became of each network here, said once when it changes.
            for network in networks.iter().filter(|n| n.internal.is_none()) {
                let set_up = crate::networks::set_up_for(&cluster, network).await;
                if !set_up.contains(&cluster.id()) {
                    was.remove(&network.name);
                    continue;
                }
                let state = states_knowing(&cluster, network, &set_up, Some(&heard_now)).await.get(&cluster.id()).copied().unwrap_or(State::Unknown);
                let before = was.insert(network.name.clone(), state);
                let named = format!("{}{}", network.name, network.vlan.map(|v| format!(" (VLAN {v})")).unwrap_or_default());
                match (before, state) {
                    (b, State::CutOff) if b != Some(State::CutOff) => note(
                        Level::Error,
                        None,
                        format!("The network {named} does not reach this node: it hears none of the other nodes in it, and they hear each other. No machine of that network is placed, moved or recovered here until it does. Look at the port of the switch this node hangs from."),
                    ),
                    (Some(State::CutOff), s) if s != State::CutOff => note(Level::Info, None, format!("The network {named} reaches this node again.")),
                    (b, State::SmallFrames) if b != Some(State::SmallFrames) => note(
                        Level::Warn,
                        None,
                        format!("The network {named} reaches this node, but whole frames do not come back from the other nodes: something on the way has a smaller frame size than this node's port."),
                    ),
                    _ => {}
                }
            }
        }
        tokio::time::sleep(EVERY).await;
    }
}

// ---- the API ----------------------------------------------------------------------------

/// `POST /api/networks/:name/check`: this node asks now, and says whom it
/// heard, of this cluster and of any other.
pub async fn check(Path(name): Path<String>) -> axum::response::Response {
    let Some(network) = crate::networks::find(&name).await else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": format!("there is no network named {name}") }))).into_response();
    };
    if network.internal.is_some() {
        return (StatusCode::CONFLICT, Json(json!({ "error": format!("{name} is an internal network: Caimanos carries it between the nodes itself, and there is no switch of the site to ask about it") }))).into_response();
    }
    if let Err(why) = crate::networks::attach(&network, None, crate::networks::carrier_here().as_ref()) {
        return (StatusCode::CONFLICT, Json(json!({ "error": why }))).into_response();
    }
    let answers = ask(network.vlan).await;
    let mine = me().read().unwrap().clone();
    let heard: Vec<Value> = answers
        .iter()
        .filter(|a| a.who != mine)
        .map(|a| json!({ "cluster": a.who.cluster, "node": a.who.node, "name": a.who.name, "whole": a.whole, "ours": a.who.cluster == mine.cluster }))
        .collect();
    Json(json!({ "network": network.name, "vlan": network.vlan, "asker": mine.name, "heard": heard })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(pairs: &[(u64, Option<&[u64]>)]) -> BTreeMap<u64, Option<InVlan>> {
        pairs.iter().map(|(n, h)| (*n, h.map(|h| InVlan { heard: h.iter().copied().collect(), whole: h.iter().copied().collect() }))).collect()
    }

    fn nodes(ids: &[u64]) -> BTreeSet<u64> {
        ids.iter().copied().collect()
    }

    #[test]
    fn a_frame_says_what_it_was_made_to_say_with_a_tag_or_without() {
        let who = Heard { cluster: "cl-0123456789abcdef".into(), node: 3, name: "nodo-3".into() };
        for vlan in [0u16, 20] {
            for said in [Said::Ask, Said::Answer(who.clone())] {
                let message = Message { nonce: [7; 8], vlan, said };
                let f = frame([0xff; 6], [2, 0, 0, 0, 0, 1], &message, 1500);
                assert_eq!(f.len(), 14 + if vlan == 0 { 0 } else { 4 } + 1500);
                let (from, back, carried) = read(&f).unwrap();
                assert_eq!((from, back, carried), ([2, 0, 0, 0, 0, 1], message, 1500));
            }
        }
        // The least a frame may be, however little is asked for.
        let small = frame([0xff; 6], [2, 0, 0, 0, 0, 1], &Message { nonce: [1; 8], vlan: 0, said: Said::Ask }, 0);
        assert_eq!(small.len(), 60);
    }

    #[test]
    fn the_tag_the_kernel_took_off_is_not_missed() {
        let message = Message { nonce: [9; 8], vlan: 20, said: Said::Ask };
        let mut f = frame([0xff; 6], [2, 0, 0, 0, 0, 1], &message, 46);
        f.drain(12..16);
        assert_eq!(read(&f).unwrap().1, message);
    }

    #[test]
    fn what_is_not_ours_is_not_read() {
        assert!(read(&[0u8; 60]).is_none());
        let mut arp = vec![0xffu8; 12];
        arp.extend_from_slice(&[0x08, 0x06]);
        arp.resize(60, 0);
        assert!(read(&arp).is_none());
        let mut other = frame([0xff; 6], [2, 0, 0, 0, 0, 1], &Message { nonce: [1; 8], vlan: 0, said: Said::Ask }, 46);
        other[14] = b'X';
        assert!(read(&other).is_none());
        assert!(read(&[0u8; 5]).is_none());
    }

    #[test]
    fn a_node_that_hears_none_while_the_others_hear_each_other_is_cut_off() {
        let states = judge(&nodes(&[1, 2, 3]), &heard(&[(1, Some(&[2])), (2, Some(&[1])), (3, Some(&[]))]));
        assert_eq!(states, BTreeMap::from([(1, State::Reached), (2, State::Reached), (3, State::CutOff)]));
    }

    #[test]
    fn where_nobody_hears_anybody_nothing_is_said() {
        let states = judge(&nodes(&[1, 2, 3]), &heard(&[(1, Some(&[])), (2, Some(&[])), (3, Some(&[]))]));
        assert!(states.values().all(|s| *s == State::Unknown));
        // One node alone has nobody to hear.
        assert_eq!(judge(&nodes(&[1]), &heard(&[(1, Some(&[]))])), BTreeMap::from([(1, State::Unknown)]));
    }

    #[test]
    fn two_halves_of_the_same_size_are_not_told_apart() {
        let states = judge(&nodes(&[1, 2, 3, 4]), &heard(&[(1, Some(&[2])), (2, Some(&[1])), (3, Some(&[4])), (4, Some(&[3]))]));
        assert!(states.values().all(|s| *s == State::Unknown));
    }

    #[test]
    fn a_node_that_has_said_nothing_is_not_held_back() {
        // Heard by another: it is in the network all the same.
        let states = judge(&nodes(&[1, 2, 3]), &heard(&[(1, Some(&[2, 3])), (2, Some(&[1])), (3, None)]));
        assert_eq!(states[&3], State::Reached);
        // Heard by nobody: not asked, which holds nothing back.
        let states = judge(&nodes(&[1, 2, 3]), &heard(&[(1, Some(&[2])), (2, Some(&[1])), (3, None)]));
        assert_eq!(states[&3], State::NotAsked);
    }

    #[test]
    fn one_way_of_hearing_is_enough_to_be_joined() {
        // 3 heard 1 while 1 had not yet asked again.
        let states = judge(&nodes(&[1, 2, 3]), &heard(&[(1, Some(&[2])), (2, Some(&[1])), (3, Some(&[1]))]));
        assert!(states.values().all(|s| *s == State::Reached));
    }

    #[test]
    fn frames_that_only_pass_small_are_said_so() {
        let mut h = heard(&[(1, Some(&[2])), (2, Some(&[1]))]);
        h.get_mut(&2).unwrap().as_mut().unwrap().whole.clear();
        let states = judge(&nodes(&[1, 2]), &h);
        assert_eq!((states[&1], states[&2]), (State::Reached, State::SmallFrames));
    }

    #[test]
    fn nodes_outside_the_network_s_own_do_not_count() {
        // 9 is not set up for it, whatever 1 says it heard.
        let states = judge(&nodes(&[1, 2]), &heard(&[(1, Some(&[9])), (2, Some(&[]))]));
        assert!(states.values().all(|s| *s == State::Unknown));
    }

    /// Over a real pair of joined interfaces, which takes root:
    /// `ip link add reach-a type veth peer name reach-b; ip link set reach-a up; ip link set reach-b up`
    /// and then `cargo test -p caiman-api over_a_real_wire -- --ignored`.
    #[test]
    #[ignore]
    fn over_a_real_wire() {
        for port in ["reach-a", "reach-b"] {
            let fd = open(port).expect("the interfaces of the comment above, as root");
            ears().lock().unwrap().insert(port.to_string(), fd);
            std::thread::spawn(move || listen(port.to_string(), fd));
        }
        *me().write().unwrap() = Heard { cluster: "cl-test".into(), node: 7, name: "here".into() };
        for vlan in [None, Some(20)] {
            for size in [SMALL, 1500] {
                let got = ask_once(vlan, size, Duration::from_millis(300));
                assert_eq!(got, vec![(Heard { cluster: "cl-test".into(), node: 7, name: "here".into() }, true)], "vlan {vlan:?} size {size}");
            }
        }
        // A frame larger than the far end takes does not come back whole.
        std::process::Command::new("ip").args(["link", "set", "reach-b", "mtu", "1400"]).status().unwrap();
        let got = ask_once(Some(20), 1500, Duration::from_millis(300));
        assert!(got.iter().all(|(_, whole)| !whole), "{got:?}");
    }
}
