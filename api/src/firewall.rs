//! What each virtual machine may be reached by: micro-segmentation.
//!
//! A machine belongs to no group or to some. One that is in no group is
//! not filtered, as before this existed. One that is in a group takes only
//! what a rule of one of its groups allows, and the answers to what it
//! started itself. What it sends is not restricted, unless one of its
//! groups limits what its machines open: then it opens only what a rule
//! of one of its groups lets out, and still answers what it was let in.
//!
//! A rule allows; there is nothing to deny and no order among rules. It
//! belongs to the group it lets traffic into, and says where that traffic
//! may come from: another group, a range of addresses, or anywhere.
//!
//! Groups and rules are the cluster's, kept in the record under `fw/`. The
//! groups of a machine are in the machine's own record and go where it
//! goes. Every node turns the same record into the same table of nftables,
//! in the bridge family, and loads it whole: `nft -f` changes everything
//! or nothing.
//!
//! Who a frame comes from is told by its hardware address, which the
//! record always has and which crosses the tunnel between nodes as it is.
//! So that it can be trusted, a machine in a group can send only with its
//! own, and no other machine of a node can send with one that belongs to
//! a machine in a group.
//!
//! The table names every machine of the cluster that is in a group, by the
//! name its tap will have, on every node: wherever a machine starts, lands
//! or is recovered, its rules are there before its tap is.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::time::Duration;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::events::{note, Level};
use crate::registry::VmRecord;

const PREFIX: &str = "fw/group/";
pub const TABLE: &str = "caiman_microseg";
/// The tunnel between nodes: its name begins as the taps' do.
const TUNNEL: &str = crate::overlay::TUNNEL;
const EVERY: Duration = Duration::from_secs(5);
/// Rules a group may have. Measured in a nested laboratory: with the
/// rules in sets, this many cost nothing when a connection opens, and the
/// table still loads in under a second.
const MOST_RULES: usize = 10_000;
/// Attempts that were dropped that a node remembers for one machine, each
/// way, and for how long after the last time it saw one.
const SEEN: usize = 256;
const SEEN_FOR: Duration = Duration::from_secs(3600);

fn state_key(node: u64) -> String {
    format!("node/{node}/firewall")
}

// ---- what is kept -------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Its machines open only what a rule lets out. Off: they open anything.
    #[serde(default)]
    pub limit_out: bool,
    pub created_at: DateTime<Utc>,
}

/// Where traffic a rule allows may come from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum From {
    /// The machines of a group.
    Group(String),
    /// A range of IPv4 addresses, as `10.20.0.0/24`.
    Cidr(String),
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
    Icmp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    /// The other end: where it comes from, or where it goes for a rule
    /// that lets out.
    pub from: From,
    /// Lets the group's machines open towards the other end, and not
    /// the other end reach them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub out: bool,
    /// None: everything, whatever it carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    /// Ports and ranges of ports, in order; empty for all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<(u16, u16)>,
}

/// What the table needs to know of one machine.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Member {
    pub id: String,
    pub mac: String,
    pub ip: Option<Ipv4Addr>,
    pub groups: BTreeSet<String>,
}

impl Member {
    fn of(r: &VmRecord) -> Option<Self> {
        // An id goes into the table as part of a name: only what a name takes.
        if r.groups.is_empty() || r.id.is_empty() || !r.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
        Some(Member { id: r.id.clone(), mac: clean_mac(&r.mac)?, ip: r.ip.as_deref().and_then(|ip| ip.trim().parse().ok()), groups: r.groups.iter().cloned().collect() })
    }
}

/// A hardware address as nftables is to read it, or nothing if it is not
/// one: what goes into the table is never text someone else chose.
fn clean_mac(mac: &str) -> Option<String> {
    let mac = mac.trim().to_lowercase();
    let parts: Vec<&str> = mac.split(':').collect();
    (parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))).then_some(mac)
}

/// The name of a machine's tap: what `caiman-cni` and the monitor use.
pub fn tap_of(vm_id: &str) -> String {
    format!("caim{}", &vm_id[vm_id.len().saturating_sub(8)..])
}

fn good_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 32 && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !name.starts_with('-') && !name.ends_with('-')
}

/// A name of the table made from one of ours: letters, digits and
/// underscores only.
fn in_table(name: &str) -> String {
    name.replace('-', "_")
}

// ---- the table ----------------------------------------------------------------------------

/// A short mark of what a table says, kept in the table itself: a node
/// knows what it has loaded by reading it back.
fn mark_of(body: &str) -> String {
    // FNV-1a, 64 bits: enough to tell two tables apart, with no secret in it.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in body.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn ports_text(ports: &[(u16, u16)]) -> String {
    let one = |(a, b): &(u16, u16)| if a == b { a.to_string() } else { format!("{a}-{b}") };
    match ports {
        [only] => one(only),
        many => format!("{{ {} }}", many.iter().map(one).collect::<Vec<_>>().join(", ")),
    }
}

/// Ports in order, with none over another: what a set of them takes.
fn merged(mut ports: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
    ports.sort();
    let mut out: Vec<(u16, u16)> = Vec::new();
    for (a, b) in ports {
        match out.last_mut() {
            Some(last) if u32::from(a) <= u32::from(last.1) + 1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

const EVERY_PORT: (u16, u16) = (0, u16::MAX);

/// What one source is let in for, by all the rules that name it.
#[derive(Default)]
struct Lets {
    everything: bool,
    icmp: bool,
    tcp: Vec<(u16, u16)>,
    udp: Vec<(u16, u16)>,
}

impl Lets {
    fn add(&mut self, rule: &Rule) {
        let ports = || if rule.ports.is_empty() { vec![EVERY_PORT] } else { rule.ports.clone() };
        match rule.protocol {
            None => self.everything = true,
            Some(Protocol::Icmp) => self.icmp = true,
            Some(Protocol::Tcp) => self.tcp.extend(ports()),
            Some(Protocol::Udp) => self.udp.extend(ports()),
        }
    }

    /// The lines for a source nftables can name in a few words: a set
    /// of hardware addresses, or nothing at all for anywhere.
    fn lines(&self, from: &str, out: &mut Vec<String>) {
        if self.everything {
            out.push(format!("{from}counter accept"));
            return;
        }
        if self.icmp {
            out.push(format!("{from}meta l4proto {{ icmp, ipv6-icmp }} counter accept"));
        }
        for (word, ports) in [("tcp", &self.tcp), ("udp", &self.udp)] {
            let ports = merged(ports.clone());
            match ports.as_slice() {
                [] => {}
                [all] if *all == EVERY_PORT => out.push(format!("{from}meta l4proto {word} counter accept")),
                ports => out.push(format!("{from}{word} dport {} counter accept", ports_text(ports))),
            }
        }
    }
}

/// The first and last address of a range written as `10.20.0.0/24`.
fn span(cidr: &str) -> Option<(u32, u32)> {
    let (addr, len) = cidr.split_once('/')?;
    let len: u32 = len.parse().ok().filter(|len| *len <= 32)?;
    let first = u32::from(addr.parse::<Ipv4Addr>().ok()?);
    let rest = if len == 0 { u32::MAX } else { !(u32::MAX << (32 - len)) };
    Some((first, first | rest))
}

fn span_text((a, b): (u32, u32)) -> String {
    if a == b { Ipv4Addr::from(a).to_string() } else { format!("{}-{}", Ipv4Addr::from(a), Ipv4Addr::from(b)) }
}

/// Ranges of addresses in order, with none over another.
fn merged_spans(mut spans: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    spans.sort();
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if u64::from(a) <= u64::from(last.1) + 1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// One pair a set of (addresses, ports) holds.
type Pair = ((u32, u32), (u16, u16));

/// Pairs shared out so that, in each lot, no pair lies over another: a
/// set of nftables takes ranges only if they do not cross. Rules that do
/// not cross, which is nearly always, make one lot.
fn lots(mut pairs: Vec<Pair>) -> Vec<Vec<Pair>> {
    pairs.sort();
    pairs.dedup();
    let over = |a: &Pair, b: &Pair| a.0 .0 <= b.0 .1 && b.0 .0 <= a.0 .1 && a.1 .0 <= b.1 .1 && b.1 .0 <= a.1 .1;
    let mut lots: Vec<Vec<Pair>> = Vec::new();
    for pair in pairs {
        match lots.iter_mut().find(|lot| !lot.iter().any(|other| over(other, &pair))) {
            Some(lot) => lot.push(pair),
            None => lots.push(vec![pair]),
        }
    }
    lots
}

/// What a group lets in to its machines: its sets, and the lines of its
/// chain. However many rules name ranges of addresses, they are looked up
/// in sets, in one step, and not read one after another.
fn group_rules(group: &Group, with_members: &BTreeSet<String>, out: bool) -> (String, Vec<String>) {
    let name = in_table(&group.name);
    // A rule that lets in looks at who sent it; one that lets out, at
    // who it is for. The sets of each have names of their own.
    let (end, sets_named) = if out { ("daddr", ["oa", "oi", "ot", "ou"]) } else { ("saddr", ["ca", "ci", "ct", "cu"]) };
    let mut anywhere = Lets::default();
    let mut from_groups: BTreeMap<&str, Lets> = BTreeMap::new();
    let mut from_spans: BTreeMap<(u32, u32), Lets> = BTreeMap::new();
    for rule in group.rules.iter().filter(|r| r.out == out) {
        match &rule.from {
            From::Any => anywhere.add(rule),
            // A group nobody is in lets nothing in, and has no set to name.
            From::Group(other) if !with_members.contains(other) => {}
            From::Group(other) => from_groups.entry(other.as_str()).or_default().add(rule),
            From::Cidr(cidr) => {
                if let Some(span) = span(cidr) {
                    from_spans.entry(span).or_default().add(rule);
                }
            }
        }
    }
    let mut sets = String::new();
    let mut lines = Vec::new();
    anywhere.lines("", &mut lines);
    for (other, lets) in &from_groups {
        lets.lines(&format!("ether {end} @g_{} ", in_table(other)), &mut lines);
    }
    // Ranges of addresses: one set for everything, one for ping, and
    // sets of (addresses, ports) for TCP and for UDP.
    let whole = |pick: &dyn Fn(&Lets) -> bool| merged_spans(from_spans.iter().filter(|(_, lets)| pick(lets)).map(|(span, _)| *span).collect());
    for (set, spans, what) in [(sets_named[0], whole(&|l| l.everything), ""), (sets_named[1], whole(&|l| l.icmp && !l.everything), "meta l4proto icmp ")] {
        if !spans.is_empty() {
            sets += &format!("\tset {set}_{name} {{\n\t\ttype ipv4_addr\n\t\tflags interval\n\t\telements = {{ {} }}\n\t}}\n", spans.iter().map(|s| span_text(*s)).collect::<Vec<_>>().join(", "));
            lines.push(format!("ip {end} @{set}_{name} {what}counter accept"));
        }
    }
    for (set, word) in [(sets_named[2], "tcp"), (sets_named[3], "udp")] {
        let pairs: Vec<Pair> = from_spans
            .iter()
            .filter(|(_, lets)| !lets.everything)
            .flat_map(|(span, lets)| merged(if word == "tcp" { lets.tcp.clone() } else { lets.udp.clone() }).into_iter().map(move |ports| (*span, ports)))
            .collect();
        for (n, lot) in lots(pairs).into_iter().enumerate() {
            let elements: Vec<String> = lot.iter().map(|(span, (a, b))| format!("{} . {}", span_text(*span), if a == b { a.to_string() } else { format!("{a}-{b}") })).collect();
            sets += &format!("\tset {set}_{name}_{n} {{\n\t\ttype ipv4_addr . inet_service\n\t\tflags interval\n\t\telements = {{ {} }}\n\t}}\n", elements.join(", "));
            lines.push(format!("ip {end} . {word} dport @{set}_{name}_{n} counter accept"));
        }
    }
    (sets, lines)
}

/// The whole table for these groups and machines, or nothing when no
/// machine is in a group: then there is nothing to filter and no table.
///
/// The same on every node, whatever machines it runs.
pub fn table(groups: &[Group], members: &[Member]) -> Option<String> {
    let known: BTreeMap<&str, &Group> = groups.iter().map(|g| (g.name.as_str(), g)).collect();
    let mut members: Vec<&Member> = members.iter().filter(|m| m.groups.iter().any(|g| known.contains_key(g.as_str()))).collect();
    members.sort();
    members.dedup_by(|a, b| a.id == b.id);
    if members.is_empty() {
        return None;
    }
    // Who is in each group.
    let mut macs: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for m in &members {
        for g in m.groups.iter().filter(|g| known.contains_key(g.as_str())) {
            macs.entry(g.as_str()).or_default().insert(m.mac.as_str());
        }
    }
    let with_members: BTreeSet<String> = macs.keys().map(|g| g.to_string()).collect();
    let mut t = String::new();
    for (group, macs) in &macs {
        t += &format!("\tset g_{} {{\n\t\ttype ether_addr\n\t\telements = {{ {} }}\n\t}}\n", in_table(group), macs.iter().copied().collect::<Vec<_>>().join(", "));
    }
    let all: BTreeSet<&str> = members.iter().map(|m| m.mac.as_str()).collect();
    t += &format!("\tset pinned {{\n\t\ttype ether_addr\n\t\telements = {{ {} }}\n\t}}\n", all.into_iter().collect::<Vec<_>>().join(", "));

    // What each group lets in, and what it lets out if it has rules for
    // that, once, for all its machines.
    let mut chains = String::new();
    let mut lets_out: BTreeSet<&str> = BTreeSet::new();
    for group in with_members.iter().filter_map(|g| known.get(g.as_str())) {
        for out in [false, true] {
            if out && !group.rules.iter().any(|r| r.out) {
                continue;
            }
            if out {
                lets_out.insert(group.name.as_str());
            }
            let (sets, lines) = group_rules(group, &with_members, out);
            t += &sets;
            chains += &format!("\tchain {}_{} {{\n", if out { "out" } else { "in" }, in_table(&group.name));
            for line in lines {
                chains += &format!("\t\t{line}\n");
            }
            chains += "\t}\n";
        }
    }
    // What was dropped on its way to each machine, and on its way out of
    // one whose groups limit that: the last attempts, each with its count.
    // A set that is full takes no more, and the drop is counted all the same.
    let limited = |m: &Member| m.groups.iter().any(|g| known.get(g.as_str()).is_some_and(|g| g.limit_out));
    for m in &members {
        let tap = in_table(&tap_of(&m.id));
        for side in if limited(m) { &["di", "do"][..] } else { &["di"][..] } {
            t += &format!("\tset {side}_{tap} {{\n\t\ttype ipv4_addr . inet_proto . inet_service\n\t\tsize {SEEN}\n\t\tflags dynamic,timeout\n\t\ttimeout {}s\n\t\tcounter\n\t}}\n", SEEN_FOR.as_secs());
        }
    }
    t += &chains;

    for m in &members {
        let tap = in_table(&tap_of(&m.id));
        // What the machine sends: only as itself.
        t += &format!("\tchain from_{tap} {{\n\t\tether saddr != {} counter drop\n", m.mac);
        t += &format!("\t\tether type arp arp saddr ether != {} counter drop\n", m.mac);
        if let Some(ip) = m.ip {
            t += "\t\tip saddr 0.0.0.0 udp dport 67 accept\n";
            t += &format!("\t\tip saddr != {ip} counter drop\n");
            t += &format!("\t\tether type arp arp saddr ip != {{ {ip}, 0.0.0.0 }} counter drop\n");
        }
        if limited(m) {
            // What it opens: only what a rule of one of its groups lets
            // out. It still answers what it was let in, finds its
            // neighbours and renews its address.
            t += "\t\tct state established,related accept\n";
            t += "\t\tether type arp accept\n";
            t += "\t\ticmpv6 type { nd-neighbor-solicit, nd-neighbor-advert, nd-router-solicit } accept\n";
            t += "\t\tudp sport 68 udp dport 67 accept\n";
            for g in m.groups.iter().filter(|g| lets_out.contains(g.as_str())) {
                t += &format!("\t\tjump out_{}\n", in_table(g));
            }
            t += &format!("\t\tmeta l4proto {{ tcp, udp }} update @do_{tap} {{ ip daddr . meta l4proto . th dport }}\n");
            t += "\t\tcounter drop\n";
        }
        t += "\t}\n";
        // What reaches it.
        t += &format!("\tchain to_{tap} {{\n");
        t += "\t\tct state established,related accept\n";
        t += "\t\tether type arp accept\n";
        t += "\t\ticmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } accept\n";
        // What the site's DHCP answers a machine of an external network:
        // it comes in from outside the node, never from another tap.
        t += "\t\tiifname != \"caim*\" udp sport 67 udp dport 68 accept\n";
        for g in m.groups.iter().filter(|g| known.contains_key(g.as_str())) {
            t += &format!("\t\tjump in_{}\n", in_table(g));
        }
        t += &format!("\t\tmeta l4proto {{ tcp, udp }} update @di_{tap} {{ ip saddr . meta l4proto . th dport }}\n");
        t += "\t\tcounter drop\n\t}\n";
    }

    let jumps = |chain: &str| members.iter().map(|m| { let tap = tap_of(&m.id); format!("\"{tap}\" : goto {chain}_{}", in_table(&tap)) }).collect::<Vec<_>>().join(", ");
    // Before anything else is decided about a frame a machine sent.
    t += "\tchain pre {\n\t\ttype filter hook prerouting priority 0; policy accept;\n";
    t += &format!("\t\tiifname vmap {{ {} }}\n", jumps("from"));
    t += &format!("\t\tiifname \"caim*\" iifname != \"{TUNNEL}\" ether saddr @pinned counter drop\n\t}}\n");
    // From another machine, of this node or of another.
    t += "\tchain forward {\n\t\ttype filter hook forward priority 0; policy accept;\n";
    t += &format!("\t\toifname vmap {{ {} }}\n\t}}\n", jumps("to"));
    // From the node itself, and from whatever it routes to its machines.
    t += "\tchain output {\n\t\ttype filter hook output priority 0; policy accept;\n";
    t += "\t\tudp sport 67 udp dport 68 accept\n";
    t += &format!("\t\toifname vmap {{ {} }}\n\t}}\n", jumps("to"));

    Some(format!("table bridge {TABLE} {{\n\tcomment \"caimanos {}\"\n{t}}}\n", mark_of(&t)))
}

/// The mark a table text carries.
fn mark_in(table: &str) -> Option<&str> {
    let rest = table.split_once("comment \"caimanos ")?.1;
    rest.split('"').next()
}

/// What is given to `nft -f` to have exactly `table`, or no table at all.
fn script(table: Option<&str>) -> String {
    // Naming the table first makes deleting it safe when it is not there.
    let clear = format!("table bridge {TABLE}\ndelete table bridge {TABLE}\n");
    match table {
        Some(table) => format!("{clear}{table}"),
        None => clear,
    }
}

// ---- on this node -------------------------------------------------------------------------

fn nft() -> String {
    std::env::var("CAIMAN_NFT").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "nft".into())
}

async fn loaded_mark() -> Result<Option<String>, String> {
    let out = tokio::process::Command::new(nft()).args(["list", "table", "bridge", TABLE]).output().await.map_err(|e| missing(&e))?;
    if !out.status.success() {
        // No such table: nothing is loaded. Anything else is a fault.
        let said = String::from_utf8_lossy(&out.stderr);
        return if said.contains("No such file or directory") || said.contains("does not exist") { Ok(None) } else { Err(format!("nft list: {}", said.trim())) };
    }
    Ok(mark_in(&String::from_utf8_lossy(&out.stdout)).map(str::to_string))
}

fn missing(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "this node has no nft; install the nftables package".into()
    } else {
        format!("running nft: {e}")
    }
}

async fn load(text: &str) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(nft())
        .args(["-f", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| missing(&e))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).await.map_err(|e| format!("giving nft the table: {e}"))?;
    }
    let out = child.wait_with_output().await.map_err(|e| format!("waiting for nft: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("nft did not take the table: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Make this node's table what the record asks for. Says whether the
/// record asks for one at all, and what the node has now: the mark of
/// the table, or nothing when there is none to have.
async fn apply(cluster: &Cluster) -> (bool, Result<Option<String>, String>) {
    let groups = groups(cluster).await;
    let records = crate::registry::records(cluster).await;
    let mut members: Vec<Member> = records.iter().filter_map(Member::of).collect();
    // Machines being made here that are born in a group: the record does
    // not have them yet, and their rules must be there before their tap.
    {
        let mut coming = coming().lock().unwrap();
        coming.retain(|(m, since)| since.elapsed() < STILL_COMING && !records.iter().any(|r| r.id == m.id));
        members.extend(coming.iter().map(|(m, _)| m.clone()));
    }
    let wanted = table(&groups, &members);
    (wanted.is_some(), make_it(wanted).await)
}

async fn make_it(wanted: Option<String>) -> Result<Option<String>, String> {
    let wanted_mark = wanted.as_deref().and_then(mark_in).map(str::to_string);
    if wanted.is_none() && !std::path::Path::new("/sys/module/nf_tables").exists() {
        // Nothing asked for and nothing that could hold a table.
        return Ok(None);
    }
    if loaded_mark().await? == wanted_mark {
        return Ok(wanted_mark);
    }
    if wanted.is_some() {
        // Following connections between ports of a bridge is a module of
        // its own; nft asks for it too, where it can.
        let _ = tokio::process::Command::new("modprobe").arg("nf_conntrack_bridge").output().await;
    }
    load(&script(wanted.as_deref())).await?;
    Ok(wanted_mark)
}

/// How long a machine that was being made is waited for in the record.
const STILL_COMING: Duration = Duration::from_secs(120);
static COMING: std::sync::OnceLock<std::sync::Mutex<Vec<(Member, std::time::Instant)>>> = std::sync::OnceLock::new();

fn coming() -> &'static std::sync::Mutex<Vec<(Member, std::time::Instant)>> {
    COMING.get_or_init(Default::default)
}

/// Called before the tap of a machine that is being made in groups (a
/// clone of a machine that is in them): its rules are loaded on this
/// node first, as for a machine the record already has.
pub async fn before_new_tap(vm_id: &str, mac: &str, ip: Option<&str>, groups: &[String]) -> Result<(), String> {
    if groups.is_empty() {
        return Ok(());
    }
    let Some(cluster) = crate::cluster::current().await else { return Ok(()) };
    let Some(mac) = clean_mac(mac) else { return Err(format!("{mac} is not a hardware address")) };
    let member = Member { id: vm_id.to_string(), mac, ip: ip.and_then(|ip| ip.trim().parse().ok()), groups: groups.iter().cloned().collect() };
    {
        let mut coming = coming().lock().unwrap();
        coming.retain(|(m, _)| m.id != vm_id);
        coming.push((member, std::time::Instant::now()));
    }
    apply(&cluster).await.1.map(|_| ()).map_err(|why| {
        coming().lock().unwrap().retain(|(m, _)| m.id != vm_id);
        format!("the machine is to be in the group{} {} and the rules between machines cannot be loaded on this node ({why}), so it is not made here", if groups.len() == 1 { "" } else { "s" }, groups.join(", "))
    })
}

/// The groups a machine that was just made here was born in.
pub fn born_in(vm_id: &str) -> Vec<String> {
    coming().lock().unwrap().iter().find(|(m, _)| m.id == vm_id).map(|(m, _)| m.groups.iter().cloned().collect()).unwrap_or_default()
}

/// The members that can load the rules: where a machine that is in a
/// group may be placed, moved or recovered.
pub async fn able(cluster: &Cluster) -> BTreeSet<u64> {
    let mut ids = BTreeSet::new();
    for member in cluster.status().members {
        if cluster.get(&state_key(member.id)).await.is_some_and(|s| s["ready"].as_bool() == Some(true)) {
            ids.insert(member.id);
        }
    }
    ids
}

static CHANGED: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();

fn changed() -> &'static tokio::sync::Notify {
    CHANGED.get_or_init(tokio::sync::Notify::new)
}

/// Runs for the life of the API: keeps this node's table as the record
/// says, and says in the record whether it could.
pub async fn run() {
    let mut last: Option<Value> = None;
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            let (needed, done) = apply(&cluster).await;
            let state = match done {
                Ok(mark) => json!({ "ready": true, "table": mark }),
                Err(why) => json!({ "ready": false, "why": why }),
            };
            if last.as_ref() != Some(&state) {
                match (state["ready"].as_bool(), state["table"].as_str()) {
                    (Some(true), Some(_)) => note(Level::Info, None, "The rules between machines are loaded on this node."),
                    (Some(true), None) if last.as_ref().is_some_and(|l| l["table"].is_string()) => note(Level::Info, None, "No machine is in a group any more: this node filters nothing between machines."),
                    (Some(true), None) => {}
                    // A node that cannot filter is a fault only once there is
                    // something to filter; until then the record says so and
                    // that is all.
                    _ if !needed => {}
                    _ => note(Level::Error, None, format!("The rules between machines could not be loaded on this node: {}. Machines that are in a group will not start here.", state["why"].as_str().unwrap_or("?"))),
                }
                last = Some(state.clone());
            }
            if cluster.status().has_quorum && cluster.get(&state_key(cluster.id())).await.as_ref() != Some(&state) {
                let _ = cluster.write(Command::Put { key: state_key(cluster.id()), value: state }).await;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(EVERY) => {}
            _ = changed().notified() => {}
        }
    }
}

/// Called before a machine's tap is made on this node. A machine that is
/// in a group does not get one unless its rules are loaded: it must never
/// run unfiltered.
pub async fn before_tap(vm_id: &str) -> Result<(), String> {
    let Some(cluster) = crate::cluster::current().await else { return Ok(()) };
    let Some(record) = crate::registry::record(&cluster, vm_id).await else { return Ok(()) };
    if record.groups.is_empty() {
        return Ok(());
    }
    apply(&cluster).await.1.map(|_| ()).map_err(|why| {
        format!("{} is in the group{} {} and the rules between machines cannot be loaded on this node ({why}), so it is not started here", record.name, if record.groups.len() == 1 { "" } else { "s" }, record.groups.join(", "))
    })
}

// ---- the record ---------------------------------------------------------------------------

pub async fn groups(cluster: &Cluster) -> Vec<Group> {
    let mut all: Vec<Group> = cluster.list(PREFIX).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

fn refuse(status: StatusCode, why: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

async fn the_cluster() -> Result<Cluster, axum::response::Response> {
    crate::cluster::current().await.ok_or_else(|| refuse(StatusCode::CONFLICT, "this node is in no cluster; rules between machines are kept in a cluster's record"))
}

fn cannot_change(e: impl std::fmt::Display) -> axum::response::Response {
    refuse(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"))
}

/// Change one group, if it is still what was read. Says what `change`
/// refused, or that there is no such group.
async fn change_group(cluster: &Cluster, name: &str, change: impl Fn(&mut Group) -> Result<(), String>) -> Result<Group, axum::response::Response> {
    let key = format!("{PREFIX}{name}");
    for _ in 0..5 {
        let Some(current) = cluster.get(&key).await else {
            return Err(refuse(StatusCode::NOT_FOUND, format!("there is no group named {name}")));
        };
        let mut group: Group = serde_json::from_value(current.clone()).map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("the group {name} cannot be read: {e}")))?;
        change(&mut group).map_err(|why| refuse(StatusCode::BAD_REQUEST, why))?;
        match cluster.write(Command::Swap { key: key.clone(), expect: Some(current), value: Some(json!(group)) }).await {
            Ok(reply) if reply.applied => {
                changed().notify_one();
                return Ok(group);
            }
            Ok(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(e) => return Err(cannot_change(e)),
        }
    }
    Err(refuse(StatusCode::CONFLICT, format!("the group {name} kept changing; try again")))
}

// ---- the API ------------------------------------------------------------------------------

fn rule_words(rule: &Rule) -> String {
    let what = match (rule.protocol, rule.ports.is_empty()) {
        (None, _) => "everything".to_string(),
        (Some(Protocol::Icmp), _) => "ICMP".to_string(),
        (Some(p), true) => format!("all of {}", if p == Protocol::Tcp { "TCP" } else { "UDP" }),
        (Some(p), false) => format!("{} {}", if p == Protocol::Tcp { "TCP" } else { "UDP" }, rule.ports.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect::<Vec<_>>().join(", ")),
    };
    let from = match &rule.from {
        From::Group(g) => format!("the group {g}"),
        From::Cidr(c) => c.clone(),
        From::Any => "anywhere".to_string(),
    };
    format!("{what} {} {from}", if rule.out { "to" } else { "from" })
}

/// A rule with what it says in words beside it, for whoever shows it.
fn in_words(r: &Rule) -> Value {
    let mut rule = json!(r);
    rule["fromText"] = json!(match &r.from {
        From::Group(group) => format!("group {group}"),
        From::Cidr(cidr) => cidr.clone(),
        From::Any => "anywhere".to_string(),
    });
    rule["direction"] = json!(if r.out { "out" } else { "in" });
    rule["portsText"] = json!(r.ports.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect::<Vec<_>>().join(","));
    rule["says"] = json!(rule_words(r));
    rule
}

/// `GET /api/firewall`: the groups, their rules and machines, and whether
/// each node has them loaded.
pub async fn list(axum::extract::Query(asked): axum::extract::Query<BTreeMap<String, String>>) -> axum::response::Response {
    // `?most=N`: at most N rules of each group, for whoever only shows them.
    let most = asked.get("most").and_then(|n| n.parse::<usize>().ok()).unwrap_or(usize::MAX);
    let Some(cluster) = crate::cluster::current().await else {
        return Json(json!({ "groups": [], "nodes": [], "clustered": false })).into_response();
    };
    let groups = groups(&cluster).await;
    let records = crate::registry::records(&cluster).await;
    let mut names = BTreeMap::new();
    for member in cluster.status().members {
        names.insert(member.id, crate::timing::name_of(&cluster, member.id).await);
    }
    let members: Vec<Member> = records.iter().filter_map(Member::of).collect();
    let wanted = table(&groups, &members).as_deref().and_then(mark_in).map(str::to_string);
    let out: Vec<Value> = groups
        .iter()
        .map(|g| {
            let machines: Vec<Value> = records
                .iter()
                .filter(|r| r.groups.contains(&g.name))
                .map(|r| json!({ "id": r.id, "name": r.name, "node": names.get(&r.owner), "mac": r.mac, "ip": r.ip }))
                .collect();
            let mut entry = json!(g);
            // The rules again in words, for whoever shows them.
            entry["rules"] = g.rules.iter().take(most).map(in_words).collect();
            entry["ruleCount"] = json!(g.rules.len());
            entry["machineNames"] = json!(machines.iter().filter_map(|m| m["name"].as_str()).collect::<Vec<_>>());
            entry["machines"] = json!(machines);
            entry
        })
        .collect();
    let mut nodes = Vec::new();
    for (id, name) in &names {
        let state = cluster.get(&state_key(*id)).await.unwrap_or(Value::Null);
        // Ready is not enough: it has to be this table and not an older one.
        let current = state["ready"].as_bool() == Some(true) && state["table"].as_str() == wanted.as_deref();
        nodes.push(json!({ "name": name, "ready": state["ready"].as_bool().unwrap_or(false), "current": current, "why": state.get("why"), "reported": !state.is_null() }));
    }
    Json(json!({ "groups": out, "nodes": nodes, "clustered": true, "filtering": wanted.is_some() })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewGroup {
    name: String,
    description: Option<String>,
}

/// `POST /api/firewall/groups`
pub async fn create_group(Json(new): Json<NewGroup>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let name = new.name.trim().to_lowercase();
    if !good_name(&name) {
        return refuse(StatusCode::BAD_REQUEST, "a group's name is 1 to 32 lowercase letters, digits and hyphens");
    }
    if name == "any" {
        return refuse(StatusCode::BAD_REQUEST, "any is how a rule says anywhere; give the group another name");
    }
    let description = new.description.map(|d| d.trim().chars().take(200).collect::<String>()).filter(|d| !d.is_empty());
    let group = Group { name: name.clone(), description, rules: Vec::new(), limit_out: false, created_at: Utc::now() };
    match cluster.write(Command::Swap { key: format!("{PREFIX}{name}"), expect: None, value: Some(json!(group)) }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return refuse(StatusCode::CONFLICT, format!("there is already a group named {name}")),
        Err(e) => return cannot_change(e),
    }
    note(Level::Info, None, format!("An administrator made the group {name}. A machine put in it takes nothing until a rule of the group allows it."));
    (StatusCode::CREATED, Json(json!(group))).into_response()
}

/// `DELETE /api/firewall/groups/:name`
pub async fn delete_group(Path(name): Path<String>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let key = format!("{PREFIX}{name}");
    let Some(current) = cluster.get(&key).await else {
        return refuse(StatusCode::NOT_FOUND, format!("there is no group named {name}"));
    };
    let inside = crate::registry::records(&cluster).await.into_iter().filter(|r| r.groups.contains(&name)).count();
    if inside > 0 {
        return refuse(StatusCode::CONFLICT, format!("{inside} virtual machine{} in the group {name}; take them out first", if inside == 1 { " is" } else { "s are" }));
    }
    let named_by: Vec<String> = groups(&cluster).await.into_iter().filter(|g| g.name != name && g.rules.iter().any(|r| r.from == From::Group(name.clone()))).map(|g| g.name).collect();
    if !named_by.is_empty() {
        return refuse(StatusCode::CONFLICT, format!("rules of {} name the group {name}; remove those rules first", named_by.join(", ")));
    }
    match cluster.write(Command::Swap { key, expect: Some(current), value: None }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return refuse(StatusCode::CONFLICT, format!("the group {name} changed meanwhile; try again")),
        Err(e) => return cannot_change(e),
    }
    changed().notify_one();
    note(Level::Info, None, format!("An administrator removed the group {name}."));
    Json(json!({ "removed": name })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewRule {
    /// A group's name, a range such as `10.20.0.0/24`, or `any`.
    from: Option<String>,
    /// The same, for a rule that lets the group's machines open towards
    /// it. A rule says `from` or `to`, not both.
    to: Option<String>,
    protocol: Option<String>,
    /// `5432`, `8000-8100`, `80,443`.
    ports: Option<String>,
}

fn parse_ports(text: &str) -> Result<Vec<(u16, u16)>, String> {
    let wrong = || format!("ports are numbers from 1 to 65535, ranges such as 8000-8100, and lists such as 80,443; not {text:?}");
    let mut ports = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<u16>().map_err(|_| wrong())?, b.trim().parse::<u16>().map_err(|_| wrong())?),
            None => {
                let p = part.parse::<u16>().map_err(|_| wrong())?;
                (p, p)
            }
        };
        if a == 0 || a > b {
            return Err(wrong());
        }
        ports.push((a, b));
    }
    ports.sort();
    ports.dedup();
    if ports.len() > 15 {
        return Err("a rule takes 15 ports or ranges at most; make another rule for the rest".into());
    }
    Ok(ports)
}

/// A range as nftables is to read it: an IPv4 network's own address and
/// its length, and nothing else.
fn parse_cidr(text: &str) -> Option<String> {
    let (addr, len) = text.trim().split_once('/')?;
    let len: u32 = len.parse().ok()?;
    let addr: Ipv4Addr = addr.parse().ok()?;
    if len > 32 {
        return None;
    }
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    (u32::from(addr) & !mask == 0).then(|| format!("{addr}/{len}"))
}

/// The rule asked for, without an id yet, or what is wrong with it.
fn checked_rule(new: &NewRule, known: &BTreeSet<String>) -> Result<Rule, String> {
    let to = new.to.as_deref().map(str::trim).filter(|f| !f.is_empty());
    let out = to.is_some();
    if out && new.from.as_deref().map(str::trim).is_some_and(|f| !f.is_empty()) {
        return Err("a rule lets in from somewhere or lets out to somewhere; say from or to, not both".into());
    }
    let from = match to.or(new.from.as_deref().map(str::trim).filter(|f| !f.is_empty())) {
        None | Some("any") => From::Any,
        Some(text) if text.contains('/') => From::Cidr(parse_cidr(text).ok_or_else(|| format!("{text} is not a range of addresses such as 10.20.0.0/24"))?),
        Some(text) if text.parse::<Ipv4Addr>().is_ok() => From::Cidr(format!("{text}/32")),
        Some(text) if known.contains(text) => From::Group(text.to_string()),
        Some(text) => return Err(format!("there is no group named {text}; a rule names a group, a range such as 10.20.0.0/24, or any")),
    };
    let protocol = match new.protocol.as_deref().map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).as_deref() {
        None | Some("any") | Some("all") => None,
        Some("tcp") => Some(Protocol::Tcp),
        Some("udp") => Some(Protocol::Udp),
        Some("icmp") => Some(Protocol::Icmp),
        Some(other) => return Err(format!("{other} is not a protocol a rule knows; it is tcp, udp, icmp, or none for everything")),
    };
    let ports = match new.ports.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        None => Vec::new(),
        Some(text) => parse_ports(text)?,
    };
    if !ports.is_empty() && !matches!(protocol, Some(Protocol::Tcp) | Some(Protocol::Udp)) {
        return Err("ports go with tcp or udp; say which".into());
    }
    Ok(Rule { id: String::new(), from, out, protocol, ports })
}

/// `POST /api/firewall/groups/:name/rules`
pub async fn add_rule(Path(name): Path<String>, Json(new): Json<NewRule>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let known: BTreeSet<String> = groups(&cluster).await.into_iter().map(|g| g.name).collect();
    let mut rule = match checked_rule(&new, &known) {
        Ok(rule) => rule,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    rule.id = format!("r-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let added = change_group(&cluster, &name, |group| {
        if group.rules.iter().any(|r| r.from == rule.from && r.out == rule.out && r.protocol == rule.protocol && r.ports == rule.ports) {
            return Err(format!("the group {} already has that rule", group.name));
        }
        if group.rules.len() >= MOST_RULES {
            return Err(format!("the group {} has {MOST_RULES} rules, the most a group takes", group.name));
        }
        group.rules.push(rule.clone());
        Ok(())
    })
    .await;
    match added {
        Ok(_) => {
            note(Level::Info, None, format!("An administrator added a rule to the group {name}: its machines {} {}.", if rule.out { "may open" } else { "take" }, rule_words(&rule)));
            (StatusCode::CREATED, Json(in_words(&rule))).into_response()
        }
        Err(no) => no,
    }
}

#[derive(Deserialize)]
pub struct AllRules {
    rules: Vec<NewRule>,
}

/// `PUT /api/firewall/groups/:name/rules`: all the rules of a group at
/// once, in place of the ones it had. For a list made by a program: one
/// change of the record and one new table, however long the list.
pub async fn set_rules(Path(name): Path<String>, Json(all): Json<AllRules>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    if all.rules.len() > MOST_RULES {
        return refuse(StatusCode::BAD_REQUEST, format!("{} rules are more than the {MOST_RULES} a group takes", all.rules.len()));
    }
    let known: BTreeSet<String> = groups(&cluster).await.into_iter().map(|g| g.name).collect();
    let mut rules: Vec<Rule> = Vec::with_capacity(all.rules.len());
    let mut ids = BTreeSet::new();
    for (n, new) in all.rules.iter().enumerate() {
        let mut rule = match checked_rule(new, &known) {
            Ok(rule) => rule,
            Err(why) => return refuse(StatusCode::BAD_REQUEST, format!("rule {}: {why}", n + 1)),
        };
        // Said twice is said once.
        if rules.iter().rev().take(64).any(|r| r.from == rule.from && r.out == rule.out && r.protocol == rule.protocol && r.ports == rule.ports) {
            continue;
        }
        loop {
            rule.id = format!("r-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            if ids.insert(rule.id.clone()) {
                break;
            }
        }
        rules.push(rule);
    }
    let count = rules.len();
    let changed = change_group(&cluster, &name, |group| {
        group.rules = rules.clone();
        Ok(())
    })
    .await;
    match changed {
        Ok(_) => {
            note(Level::Info, None, format!("An administrator gave the group {name} a new list of rules: {count} in place of the ones it had."));
            Json(json!({ "group": name, "rules": count })).into_response()
        }
        Err(no) => no,
    }
}

/// `DELETE /api/firewall/groups/:name/rules/:id`
pub async fn remove_rule(Path((name, id)): Path<(String, String)>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let removed = change_group(&cluster, &name, |group| {
        let before = group.rules.len();
        group.rules.retain(|r| r.id != id);
        if group.rules.len() == before {
            return Err(format!("the group {} has no rule {id}", group.name));
        }
        Ok(())
    })
    .await;
    match removed {
        Ok(_) => {
            note(Level::Info, None, format!("An administrator removed the rule {id} of the group {name}."));
            Json(json!({ "removed": id })).into_response()
        }
        Err(no) => no,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChange {
    limit_out: bool,
}

/// `PUT /api/firewall/groups/:name`: whether the group's machines open
/// only what a rule lets out.
pub async fn update_group(Path(name): Path<String>, Json(asked): Json<GroupChange>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    match change_group(&cluster, &name, |group| {
        group.limit_out = asked.limit_out;
        Ok(())
    })
    .await
    {
        Ok(group) => {
            let lets_out = group.rules.iter().filter(|r| r.out).count();
            let now = if asked.limit_out {
                format!("open only what a rule lets out now ({lets_out} rule{} to let out). Looking up names is not let out unless a rule says so", if lets_out == 1 { "" } else { "s" })
            } else {
                "open anything again".to_string()
            };
            note(Level::Info, None, format!("An administrator changed the group {name}: its machines {now}."));
            Json(json!({ "group": name, "limitOut": group.limit_out, "rulesOut": lets_out })).into_response()
        }
        Err(no) => no,
    }
}

/// What nftables remembers of one side of a machine: who, what, how
/// many frames and how long ago the last one.
async fn seen(set: &str) -> Vec<Value> {
    let Ok(out) = tokio::process::Command::new(nft()).args(["-j", "list", "set", "bridge", TABLE, set]).output().await else { return Vec::new() };
    serde_json::from_slice::<Value>(&out.stdout).map(|read| seen_in(&read)).unwrap_or_default()
}

/// The same, from what `nft -j list set` wrote.
fn seen_in(read: &Value) -> Vec<Value> {
    let mut all = Vec::new();
    for part in read["nftables"].as_array().into_iter().flatten() {
        for elem in part["set"]["elem"].as_array().into_iter().flatten() {
            let elem = &elem["elem"];
            let Some([address, protocol, port]) = elem["val"]["concat"].as_array().map(Vec::as_slice) else { continue };
            let left = elem["expires"].as_u64().unwrap_or(0);
            all.push(json!({
                "address": address,
                "protocol": protocol,
                "port": port,
                "packets": elem["counter"]["packets"].as_u64().unwrap_or(0),
                "secondsAgo": SEEN_FOR.as_secs().saturating_sub(left),
            }));
        }
    }
    all.sort_by_key(|a| a["secondsAgo"].as_u64());
    all
}

/// The frames a chain dropped at its end, all of them.
async fn dropped_count(chain: &str) -> Option<u64> {
    let out = tokio::process::Command::new(nft()).args(["-j", "list", "chain", "bridge", TABLE, chain]).output().await.ok()?;
    let read: Value = serde_json::from_slice(&out.stdout).ok()?;
    let rules: Vec<&Value> = read["nftables"].as_array()?.iter().filter(|part| part.get("rule").is_some()).collect();
    rules.last()?["rule"]["expr"].as_array()?.iter().find_map(|e| e["counter"]["packets"].as_u64())
}

/// What this node dropped for a machine it runs.
pub async fn dropped_here(id: &str) -> Value {
    let tap = in_table(&tap_of(id));
    json!({
        "in": { "dropped": dropped_count(&format!("to_{tap}")).await, "last": seen(&format!("di_{tap}")).await },
        "out": { "dropped": dropped_count(&format!("from_{tap}")).await, "last": seen(&format!("do_{tap}")).await },
        "most": SEEN,
        "keptSeconds": SEEN_FOR.as_secs(),
    })
}

/// `GET /cluster/firewall/dropped/:id`, for the other members.
pub async fn dropped_for_peers(Path(id): Path<String>) -> axum::response::Response {
    Json(dropped_here(&id).await).into_response()
}

/// `GET /api/firewall/machines/:id/dropped`: what was dropped on its way
/// to a machine and out of it, as the node that runs it remembers.
pub async fn dropped(Path(id): Path<String>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let Some(record) = crate::registry::records(&cluster).await.into_iter().find(|r| r.id == id || r.name == id) else {
        return refuse(StatusCode::NOT_FOUND, format!("there is no machine {id}"));
    };
    if record.groups.is_empty() {
        return Json(json!({ "id": record.id, "name": record.name, "groups": [], "filtered": false })).into_response();
    }
    let groups = groups(&cluster).await;
    let limited = groups.iter().any(|g| g.limit_out && record.groups.contains(&g.name));
    let mut answer = if record.owner == cluster.id() {
        dropped_here(&record.id).await
    } else {
        let Some(addr) = cluster.status().members.into_iter().find(|m| m.id == record.owner).map(|m| m.addr) else {
            return refuse(StatusCode::CONFLICT, format!("the node that runs {} is not a member any more", record.name));
        };
        let (http, addr) = crate::cluster::to(&addr).await;
        let asked = http.get(format!("{addr}/cluster/firewall/dropped/{}", record.id)).header(caiman_cluster::node::SECRET_HEADER, crate::cluster::secret()).timeout(Duration::from_secs(10)).send().await;
        match asked {
            Ok(said) if said.status().is_success() => said.json::<Value>().await.unwrap_or(Value::Null),
            _ => return refuse(StatusCode::BAD_GATEWAY, format!("the node that runs {} does not answer", record.name)),
        }
    };
    if !answer.is_object() {
        answer = json!({});
    }
    answer["id"] = json!(record.id);
    answer["name"] = json!(record.name);
    answer["groups"] = json!(record.groups);
    answer["filtered"] = json!(true);
    answer["limitOut"] = json!(limited);
    if !limited {
        // Nothing it opens is dropped: what its chain counts last is
        // frames it sent as someone else.
        answer["out"] = Value::Null;
    }
    answer["node"] = json!(crate::timing::name_of(&cluster, record.owner).await);
    Json(answer).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineGroups {
    groups: Vec<String>,
}

/// `PUT /api/firewall/machines/:id`: the groups a machine is in, all of
/// them; an empty list takes it out of every group.
///
/// Not under `/api/vms`: who may run machines may not decide what reaches
/// them.
pub async fn set_machine(Path(id): Path<String>, Json(asked): Json<MachineGroups>) -> axum::response::Response {
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let known: BTreeSet<String> = groups(&cluster).await.into_iter().map(|g| g.name).collect();
    let wanted: BTreeSet<String> = asked.groups.iter().map(|g| g.trim().to_lowercase()).filter(|g| !g.is_empty()).collect();
    if let Some(unknown) = wanted.iter().find(|g| !known.contains(*g)) {
        return refuse(StatusCode::BAD_REQUEST, format!("there is no group named {unknown}"));
    }
    let wanted: Vec<String> = wanted.into_iter().collect();
    match crate::registry::set_groups(&cluster, &id, wanted.clone()).await {
        Ok(Some(record)) => {
            changed().notify_one();
            let now = match wanted.as_slice() {
                [] => "in no group now: nothing filters what reaches it".to_string(),
                [one] => format!("in the group {one} now: it takes only what the group's rules allow"),
                many => format!("in the groups {} now: it takes only what their rules allow", many.join(", ")),
            };
            note(Level::Info, Some((&record.id, &record.name)), format!("An administrator changed the groups of this machine. It is {now}. Other nodes learn it within {} seconds.", EVERY.as_secs()));
            Json(json!({ "id": record.id, "name": record.name, "groups": record.groups })).into_response()
        }
        Ok(None) => refuse(StatusCode::NOT_FOUND, format!("there is no machine {id}")),
        Err(e) => cannot_change(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, rules: Vec<Rule>) -> Group {
        Group { name: name.into(), description: None, rules, limit_out: false, created_at: DateTime::<Utc>::MIN_UTC }
    }

    fn rule(from: From, protocol: Option<Protocol>, ports: &[(u16, u16)]) -> Rule {
        Rule { id: "r-1".into(), from, out: false, protocol, ports: ports.to_vec() }
    }

    fn member(id: &str, mac: &str, ip: Option<&str>, groups: &[&str]) -> Member {
        Member { id: id.into(), mac: mac.into(), ip: ip.map(|ip| ip.parse().unwrap()), groups: groups.iter().map(|g| g.to_string()).collect() }
    }

    fn web_and_db() -> (Vec<Group>, Vec<Member>) {
        let groups = vec![
            group("db", vec![rule(From::Group("web".into()), Some(Protocol::Tcp), &[(5432, 5432)])]),
            group("web", vec![rule(From::Any, Some(Protocol::Tcp), &[(80, 80), (443, 443)]), rule(From::Cidr("10.101.0.1/32".into()), Some(Protocol::Tcp), &[(22, 22)])]),
        ];
        let members = vec![
            member("vm-aaaa0001", "02:ca:00:00:00:01", Some("10.101.0.11"), &["web"]),
            member("vm-aaaa0002", "02:ca:00:00:00:02", Some("10.101.0.12"), &["db"]),
            member("vm-aaaa0003", "02:ca:00:00:00:03", None, &["web"]),
        ];
        (groups, members)
    }

    #[test]
    fn nobody_in_a_group_means_no_table() {
        let (groups, _) = web_and_db();
        assert_eq!(table(&groups, &[]), None);
        // In a group that does not exist is in none.
        assert_eq!(table(&groups, &[member("vm-1", "02:ca:00:00:00:09", None, &["gone"])]), None);
        assert_eq!(script(None), "table bridge caiman_microseg\ndelete table bridge caiman_microseg\n");
    }

    #[test]
    fn a_machine_takes_what_its_groups_allow_and_nothing_else() {
        let (groups, members) = web_and_db();
        let t = table(&groups, &members).unwrap();
        // Who is who is told by hardware address.
        assert!(t.contains("set g_web {\n\t\ttype ether_addr\n\t\telements = { 02:ca:00:00:00:01, 02:ca:00:00:00:03 }"), "{t}");
        assert!(t.contains("set g_db {\n\t\ttype ether_addr\n\t\telements = { 02:ca:00:00:00:02 }"), "{t}");
        // The database: answers, ARP, the web machines on its port, and
        // then nothing.
        let db = t.split("chain to_caimaaaa0002 {").nth(1).unwrap().split("\n\t}").next().unwrap();
        let lines: Vec<&str> = db.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.first(), Some(&"ct state established,related accept"));
        assert_eq!(&lines[lines.len() - 3..], ["jump in_db", "meta l4proto { tcp, udp } update @di_caimaaaa0002 { ip saddr . meta l4proto . th dport }", "counter drop"], "{db}");
        let chain = |name: &str| t.split(&format!("chain {name} {{")).nth(1).unwrap().split("\n\t}").next().unwrap().to_string();
        assert_eq!(chain("in_db").trim(), "ether saddr @g_web tcp dport 5432 counter accept");
        // A web machine: two ports from anywhere, and ssh from one address.
        assert!(chain("to_caimaaaa0001").contains("jump in_web") && !chain("to_caimaaaa0001").contains("in_db"), "{t}");
        let web: Vec<String> = chain("in_web").lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(web, ["tcp dport { 80, 443 } counter accept", "ip saddr . tcp dport @ct_web_0 counter accept"], "{t}");
        assert!(t.contains("set ct_web_0 {\n\t\ttype ipv4_addr . inet_service\n\t\tflags interval\n\t\telements = { 10.101.0.1 . 22 }"), "{t}");
        // A set and a chain are defined before the line that names them.
        assert!(t.find("set ct_web_0").unwrap() < t.find("chain in_web").unwrap() && t.find("chain in_web").unwrap() < t.find("jump in_web").unwrap());
        // Every machine in a group is looked at, coming and going, by its tap.
        assert!(t.contains("oifname vmap { \"caimaaaa0001\" : goto to_caimaaaa0001, \"caimaaaa0002\" : goto to_caimaaaa0002, \"caimaaaa0003\" : goto to_caimaaaa0003 }"), "{t}");
        assert!(t.contains("iifname vmap { \"caimaaaa0001\" : goto from_caimaaaa0001,"), "{t}");
    }

    #[test]
    fn a_machine_in_a_group_sends_only_as_itself() {
        let (groups, members) = web_and_db();
        let t = table(&groups, &members).unwrap();
        let from = t.split("chain from_caimaaaa0001 {").nth(1).unwrap().split("\n\t}").next().unwrap();
        assert!(from.contains("ether saddr != 02:ca:00:00:00:01 counter drop"), "{from}");
        assert!(from.contains("ip saddr != 10.101.0.11 counter drop"), "{from}");
        assert!(from.contains("arp saddr ip != { 10.101.0.11, 0.0.0.0 } counter drop"), "{from}");
        // One whose address the cluster does not know is held to its
        // hardware address alone.
        let unknown = t.split("chain from_caimaaaa0003 {").nth(1).unwrap().split("\n\t}").next().unwrap();
        assert!(unknown.contains("ether saddr != 02:ca:00:00:00:03") && !unknown.contains("ip saddr"), "{unknown}");
        // And nobody else on a node sends as one of them; the tunnel may,
        // it carries them from their own nodes.
        assert!(t.contains("iifname \"caim*\" iifname != \"caiman-vx\" ether saddr @pinned counter drop"), "{t}");
        assert!(t.contains("set pinned {\n\t\ttype ether_addr\n\t\telements = { 02:ca:00:00:00:01, 02:ca:00:00:00:02, 02:ca:00:00:00:03 }"), "{t}");
    }

    /// Writes the table of the example to the file `CAIMAN_TABLE_OUT`
    /// names, so that it can be given to `nft -c -f` by hand.
    #[test]
    fn the_example_can_be_written_out() {
        let (mut groups, members) = web_and_db();
        // With a group that limits what its machines open, of every shape.
        groups[1].limit_out = true;
        for (to, protocol, ports) in [(From::Any, Some(Protocol::Udp), vec![(53, 53)]), (From::Group("db".into()), Some(Protocol::Tcp), vec![(5432, 5432)]), (From::Cidr("10.9.0.0/24".into()), Some(Protocol::Tcp), vec![(443, 443), (8000, 8100)]), (From::Cidr("10.8.0.0/16".into()), None, vec![]), (From::Cidr("10.7.0.1/32".into()), Some(Protocol::Icmp), vec![])] {
            groups[1].rules.push(Rule { id: "r-2".into(), from: to, out: true, protocol, ports });
        }
        if let Ok(path) = std::env::var("CAIMAN_TABLE_OUT") {
            std::fs::write(path, script(table(&groups, &members).as_deref())).unwrap();
        }
    }

    #[test]
    fn the_same_record_gives_the_same_table_on_every_node() {
        let (groups, mut members) = web_and_db();
        let one = table(&groups, &members).unwrap();
        members.reverse();
        let mut turned = groups.clone();
        turned.reverse();
        let other = table(&turned, &members).unwrap();
        assert_eq!(one, other);
        assert_eq!(mark_in(&one).map(str::len), Some(16));
        // And another record, another mark.
        members.pop();
        assert_ne!(mark_in(&table(&groups, &members).unwrap()), mark_in(&one));
    }

    #[test]
    fn a_rule_from_a_group_nobody_is_in_lets_nothing_in() {
        let groups = vec![group("db", vec![rule(From::Group("web".into()), None, &[])]), group("web", vec![])];
        let t = table(&groups, &[member("vm-aaaa0002", "02:ca:00:00:00:02", None, &["db"])]).unwrap();
        assert!(!t.contains("g_web"), "{t}");
        // With someone in it, a rule with no protocol lets in every frame.
        let t = table(&groups, &[member("vm-aaaa0002", "02:ca:00:00:00:02", None, &["db"]), member("vm-aaaa0001", "02:ca:00:00:00:01", None, &["web"])]).unwrap();
        assert!(t.contains("\t\tether saddr @g_web counter accept\n"), "{t}");
        // A web machine has no rule of its own: it takes answers only.
        let web = t.split("chain to_caimaaaa0001 {").nth(1).unwrap().split("\n\t}").next().unwrap();
        assert_eq!(web.lines().filter(|l| l.contains("accept")).count(), 4, "{web}");
        assert!(web.contains("iifname != \"caim*\" udp sport 67 udp dport 68 accept"), "{web}");
    }

    #[test]
    fn a_group_that_limits_what_goes_out_and_what_is_remembered_of_drops() {
        let (mut groups, members) = web_and_db();
        // Nothing changes for a group that only has a rule to let out.
        let mut lets = rule(From::Cidr("10.9.0.0/24".into()), Some(Protocol::Tcp), &[(443, 443)]);
        lets.out = true;
        let mut names = rule(From::Any, Some(Protocol::Udp), &[(53, 53)]);
        names.out = true;
        let mut to_db = rule(From::Group("db".into()), Some(Protocol::Tcp), &[(5432, 5432)]);
        to_db.out = true;
        groups[1].rules.extend([lets, names, to_db]);
        let open = table(&groups, &members).unwrap();
        assert!(open.contains("chain out_web {"), "{open}");
        assert!(!open.contains("jump out_web"), "{open}");
        assert!(!open.contains("set do_"), "{open}");
        // Every machine in a group remembers what was dropped on its way in.
        assert_eq!(open.matches("update @di_").count(), members.len(), "{open}");
        assert!(open.contains("size 256"), "{open}");

        groups[1].limit_out = true;
        let limited = table(&groups, &members).unwrap();
        assert_ne!(mark_in(&open), mark_in(&limited));
        assert!(limited.contains("ip daddr . tcp dport @ot_web_0 counter accept"), "{limited}");
        assert!(limited.contains("10.9.0.0-10.9.0.255 . 443"), "{limited}");
        assert!(limited.contains("udp dport 53 counter accept"), "{limited}");
        assert!(limited.contains("ether daddr @g_db tcp dport 5432 counter accept"), "{limited}");
        // Only the machines of that group are limited, after being
        // checked for who they are, and they still answer.
        let web_machines = members.iter().filter(|m| m.groups.contains("web")).count();
        assert_eq!(limited.matches("jump out_web").count(), web_machines, "{limited}");
        assert_eq!(limited.matches("update @do_").count(), web_machines, "{limited}");
        let from = limited.split("chain from_").nth(1).unwrap();
        let from = &from[..from.find("\t}\n").unwrap()];
        if from.contains("jump out_web") {
            let at = |what: &str| from.find(what).unwrap_or_else(|| panic!("{what} in {from}"));
            assert!(at("ether saddr !=") < at("ct state established,related accept"));
            assert!(at("ct state established,related accept") < at("jump out_web"));
            assert!(at("jump out_web") < at("update @do_"));
            assert!(from.trim_end().ends_with("counter drop"), "{from}");
        }
        // The rules that let in are as they were.
        assert!(limited.contains("ether saddr @g_web tcp dport 5432 counter accept"), "{limited}");
    }

    #[test]
    fn what_was_dropped_is_read_from_what_nft_says() {
        // As nftables 1.0.9 writes a set with two attempts in it.
        let read = json!({"nftables": [{"metainfo": {"version": "1.0.9"}}, {"set": {"family": "bridge", "name": "di_x", "table": "caiman_microseg", "type": ["ipv4_addr", "inet_proto", "inet_service"], "size": 256, "flags": ["timeout", "dynamic"], "timeout": 3600,
            "elem": [{"elem": {"val": {"concat": ["1.2.3.4", "tcp", 80]}, "expires": 3000, "counter": {"packets": 3, "bytes": 180}}}, {"elem": {"val": {"concat": ["10.0.0.9", "udp", 53]}, "expires": 3599, "counter": {"packets": 1, "bytes": 70}}}]}}]});
        let seen = seen_in(&read);
        assert_eq!(seen.len(), 2);
        // The latest first.
        assert_eq!(seen[0], json!({ "address": "10.0.0.9", "protocol": "udp", "port": 53, "packets": 1, "secondsAgo": 1 }));
        assert_eq!(seen[1]["secondsAgo"], 600);
        assert!(seen_in(&json!({"nftables": [{"set": {"name": "di_x"}}]})).is_empty());
    }

    #[test]
    fn a_rule_says_from_or_to() {
        let known: BTreeSet<String> = ["web".to_string()].into();
        let out = checked_rule(&NewRule { from: None, to: Some("10.0.0.0/8".into()), protocol: Some("tcp".into()), ports: Some("443".into()) }, &known).unwrap();
        assert!(out.out);
        assert_eq!(out.from, From::Cidr("10.0.0.0/8".into()));
        assert_eq!(rule_words(&out), "TCP 443 to 10.0.0.0/8");
        assert!(checked_rule(&NewRule { from: Some("web".into()), to: Some("any".into()), protocol: None, ports: None }, &known).is_err());
        // A rule kept before there were rules to let out lets in.
        let old: Rule = serde_json::from_value(json!({ "id": "r-1", "from": "any" })).unwrap();
        assert!(!old.out);
        let old: Group = serde_json::from_value(json!({ "name": "web", "createdAt": "2026-01-01T00:00:00Z" })).unwrap();
        assert!(!old.limit_out);
    }

    #[test]
    fn many_rules_are_a_few_sets_and_not_many_lines() {
        let r = |from: &str, protocol: Option<Protocol>, ports: &[(u16, u16)]| rule(From::Cidr(from.into()), protocol, ports);
        let rules = vec![
            r("10.1.0.0/16", Some(Protocol::Tcp), &[(80, 80)]),
            r("10.1.0.0/16", Some(Protocol::Tcp), &[(81, 90), (443, 443)]),
            // Over the first: it cannot be in the same set.
            r("10.1.2.0/24", Some(Protocol::Tcp), &[(85, 100)]),
            // Same addresses, other ports: it can.
            r("10.1.2.0/24", Some(Protocol::Tcp), &[(8080, 8080)]),
            r("10.2.0.0/24", Some(Protocol::Udp), &[]),
            r("10.3.0.0/24", Some(Protocol::Icmp), &[]),
            r("10.4.0.0/24", None, &[]),
            r("10.4.1.0/24", None, &[]),
            // Everything already lets these in: nothing more is said.
            r("10.4.0.0/24", Some(Protocol::Tcp), &[(22, 22)]),
            rule(From::Any, Some(Protocol::Udp), &[(53, 53), (50, 60)]),
            rule(From::Any, Some(Protocol::Tcp), &[]),
        ];
        let (sets, lines) = group_rules(&group("big", rules), &BTreeSet::new(), false);
        assert_eq!(
            lines,
            [
                "meta l4proto tcp counter accept",
                "udp dport 50-60 counter accept",
                "ip saddr @ca_big counter accept",
                "ip saddr @ci_big meta l4proto icmp counter accept",
                "ip saddr . tcp dport @ct_big_0 counter accept",
                "ip saddr . tcp dport @ct_big_1 counter accept",
                "ip saddr . udp dport @cu_big_0 counter accept",
            ]
        );
        assert!(sets.contains("set ca_big {\n\t\ttype ipv4_addr\n\t\tflags interval\n\t\telements = { 10.4.0.0-10.4.1.255 }"), "{sets}");
        assert!(sets.contains("set ci_big {\n\t\ttype ipv4_addr\n\t\tflags interval\n\t\telements = { 10.3.0.0-10.3.0.255 }"), "{sets}");
        assert!(sets.contains("set ct_big_0 {\n\t\ttype ipv4_addr . inet_service\n\t\tflags interval\n\t\telements = { 10.1.0.0-10.1.255.255 . 80-90, 10.1.0.0-10.1.255.255 . 443, 10.1.2.0-10.1.2.255 . 8080 }"), "{sets}");
        assert!(sets.contains("set ct_big_1 {\n\t\ttype ipv4_addr . inet_service\n\t\tflags interval\n\t\telements = { 10.1.2.0-10.1.2.255 . 85-100 }"), "{sets}");
        assert!(sets.contains("elements = { 10.2.0.0-10.2.0.255 . 0-65535 }"), "{sets}");

        // The most a group takes: as many lines as kinds of rule, soon made.
        let many: Vec<Rule> = (0..MOST_RULES as u32).map(|i| r(&format!("{}/24", Ipv4Addr::from(0x0b00_0000 + (i << 8))), Some(Protocol::Tcp), &[(1024 + (i % 60000) as u16, 1034 + (i % 60000) as u16)])).collect();
        let started = std::time::Instant::now();
        let (sets, lines) = group_rules(&group("big", many), &BTreeSet::new(), false);
        assert_eq!(lines, ["ip saddr . tcp dport @ct_big_0 counter accept"]);
        assert_eq!(sets.matches(" . ").count(), MOST_RULES + 1);
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    }

    #[test]
    fn what_a_rule_may_say() {
        let known: BTreeSet<String> = ["web".to_string(), "db-1".to_string()].into();
        let ask = |from: Option<&str>, protocol: Option<&str>, ports: Option<&str>| {
            checked_rule(&NewRule { from: from.map(String::from), to: None, protocol: protocol.map(String::from), ports: ports.map(String::from) }, &known)
        };
        assert_eq!(ask(Some("web"), Some("TCP"), Some("5432")).unwrap(), Rule { id: String::new(), from: From::Group("web".into()), out: false, protocol: Some(Protocol::Tcp), ports: vec![(5432, 5432)] });
        assert_eq!(ask(None, None, None).unwrap().from, From::Any);
        assert_eq!(ask(Some("any"), Some("icmp"), None).unwrap().protocol, Some(Protocol::Icmp));
        assert_eq!(ask(Some("10.20.0.0/24"), Some("udp"), Some("53, 8000-8100,53")).unwrap().ports, vec![(53, 53), (8000, 8100)]);
        assert_eq!(ask(Some("10.101.0.1"), None, None).unwrap().from, From::Cidr("10.101.0.1/32".into()));
        for (from, protocol, ports) in [
            (Some("nobody"), None, None),
            (Some("10.20.0.7/24"), None, None),
            (Some("10.20.0.0/33"), None, None),
            (Some("web"), Some("gre"), None),
            (Some("web"), None, Some("80")),
            (Some("web"), Some("icmp"), Some("80")),
            (Some("web"), Some("tcp"), Some("0")),
            (Some("web"), Some("tcp"), Some("90-80")),
            (Some("web"), Some("tcp"), Some("80; drop")),
            (Some("web; flush ruleset"), None, None),
        ] {
            assert!(ask(from, protocol, ports).is_err(), "{from:?} {protocol:?} {ports:?}");
        }
    }

    #[test]
    fn nothing_but_what_was_checked_reaches_the_table() {
        assert_eq!(clean_mac(" 02:CA:00:00:00:01 "), Some("02:ca:00:00:00:01".into()));
        for bad in ["02:ca:00:00:00", "02:ca:00:00:00:0g", "02:ca:00:00:00:01 } ; flush ruleset", ""] {
            assert_eq!(clean_mac(bad), None, "{bad}");
        }
        assert!(good_name("db-1") && !good_name("db_1") && !good_name("-db") && !good_name("DB") && !good_name(""));
        assert_eq!(tap_of("vm-f20bfaeb"), "caimf20bfaeb");
    }
}
