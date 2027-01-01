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
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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
/// How many conversations of one machine a node keeps note of, for how
/// long after the last frame of each, and for how long a node a machine
/// moves to lets in one that was open and quiet when it moved.
const OPEN: usize = 16_384;
const OPEN_FOR: Duration = Duration::from_secs(120);
const QUIET_FOR: Duration = Duration::from_secs(3600);
/// How many IPv6 addresses of its own a machine is remembered by. It
/// takes them itself, so they are learnt from what it sends.
const OWN: usize = 16;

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
    /// What whoever wrote the rule wants remembered about it. The table
    /// in the nodes does not carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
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

    /// The machine and each of its other cards: a card is filtered as
    /// the machine is, in the same groups, by its own tap, its own
    /// hardware address and its own address. It goes into the table
    /// under the name `caiman-cni` knows it by, which gives its tap.
    fn all_of(r: &VmRecord) -> Vec<Self> {
        let Some(first) = Self::of(r) else { return Vec::new() };
        let mut all = Vec::new();
        // A trunk is not filtered: what it carries is tagged, addressed
        // as the machine pleases, and the machine's own to filter.
        for card in crate::nics::cards_in(r.definition.as_ref()).into_iter().filter(|card| card.trunk.is_none()) {
            if let Some(mac) = clean_mac(&card.mac) {
                all.push(Member { id: crate::nics::card_id(&r.id, card.n), mac, ip: card.ip.as_deref().and_then(|ip| ip.trim().parse().ok()), groups: first.groups.clone() });
            }
        }
        all.insert(0, first);
        all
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
    // A group of a tenant, `web@acme`: no name of ours has a capital, so
    // no other name makes the same.
    name.replace('-', "_").replace('@', "_A_")
}

/// Whose a group is: `web@acme` is the tenant acme's, `web` the provider's.
pub fn owner_of(name: &str) -> Option<&str> {
    name.split_once('@').map(|(_, tenant)| tenant)
}

/// The most groups a tenant has.
const MOST_OF_A_TENANT: usize = 64;

/// The group a request names, within the tenant it is asked in: there
/// `web` is the tenant's `web`, and no name is another's.
fn named(asked: &str) -> Result<String, axum::response::Response> {
    let asked = asked.trim().to_lowercase();
    match crate::tenants::within() {
        Some(tenant) => match asked.split_once('@') {
            Some((_, of)) if of != tenant => Err(refuse(StatusCode::NOT_FOUND, format!("there is no group named {asked}"))),
            _ => Ok(crate::tenants::full(crate::tenants::plain(&asked), &tenant)),
        },
        None => Ok(asked),
    }
}

/// A group's name as whoever asks calls it.
fn called(name: &str) -> &str {
    if crate::tenants::within().is_some() {
        crate::tenants::plain(name)
    } else {
        name
    }
}

/// The rule asked of the group `group`: it names groups of whose the
/// group is, and no other's.
async fn rule_for(cluster: &Cluster, group: &str, new: &NewRule) -> Result<Rule, String> {
    let owner = owner_of(group);
    let mut known = BTreeSet::new();
    for one in groups(cluster).await.into_iter().filter(|g| owner_of(&g.name) == owner) {
        known.insert(crate::tenants::plain(&one.name).to_string());
        known.insert(one.name);
    }
    let mut rule = checked_rule(new, &known)?;
    if let (From::Group(named), Some(tenant)) = (&rule.from, owner) {
        rule.from = From::Group(crate::tenants::full(crate::tenants::plain(named), tenant));
    }
    Ok(rule)
}

/// The groups of a tenant go with it. It has no machines by then, so
/// none is in them.
pub async fn forget_those_of(tenant: &str) {
    let Some(cluster) = crate::cluster::current().await else { return };
    let mut any = false;
    for group in groups(&cluster).await.into_iter().filter(|g| owner_of(&g.name) == Some(tenant)) {
        any |= cluster.write(Command::Delete { key: format!("{PREFIX}{}", group.name) }).await.is_ok();
    }
    if any {
        tell_all(&cluster);
    }
}

/// How many groups a tenant has.
pub async fn count_of(cluster: &Cluster, tenant: &str) -> usize {
    groups(cluster).await.iter().filter(|g| owner_of(&g.name) == Some(tenant)).count()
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

/// A run of addresses, first and last. IPv4 and IPv6 are kept apart and
/// never mixed in one set, so the same numbers serve both.
type Span = (u128, u128);

/// The first and last address of a range written as `10.20.0.0/24` or
/// as `2001:db8::/64`, and whether it is of IPv6.
fn span(cidr: &str) -> Option<(bool, Span)> {
    let (addr, len) = cidr.split_once('/')?;
    let len: u32 = len.parse().ok()?;
    if let Ok(addr) = addr.parse::<Ipv4Addr>() {
        let first = u32::from(addr);
        let rest = match len { 0 => u32::MAX, 1..=32 => !(u32::MAX << (32 - len)), _ => return None };
        return Some((false, (u128::from(first), u128::from(first | rest))));
    }
    let first = u128::from(addr.parse::<Ipv6Addr>().ok()?);
    let rest = match len { 0 => u128::MAX, 1..=128 => !(u128::MAX.checked_shl(128 - len).unwrap_or(0)), _ => return None };
    Some((true, (first, first | rest)))
}

fn span_text(six: bool, (a, b): Span) -> String {
    let one = |n: u128| if six { Ipv6Addr::from(n).to_string() } else { Ipv4Addr::from(n as u32).to_string() };
    if a == b { one(a) } else { format!("{}-{}", one(a), one(b)) }
}

/// Ranges of addresses in order, with none over another.
fn merged_spans(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort();
    let mut out: Vec<Span> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if last.1 == u128::MAX || a <= last.1 + 1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// One pair a set of (addresses, ports) holds.
type Pair = (Span, (u16, u16));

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
    // Ranges of IPv4 and ranges of IPv6, each with sets of their own.
    let mut from_spans: [BTreeMap<Span, Lets>; 2] = [BTreeMap::new(), BTreeMap::new()];
    for rule in group.rules.iter().filter(|r| r.out == out) {
        match &rule.from {
            From::Any => anywhere.add(rule),
            // A group nobody is in lets nothing in, and has no set to name.
            From::Group(other) if !with_members.contains(other) => {}
            From::Group(other) => from_groups.entry(other.as_str()).or_default().add(rule),
            From::Cidr(cidr) => {
                if let Some((six, span)) = span(cidr) {
                    from_spans[usize::from(six)].entry(span).or_default().add(rule);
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
    // sets of (addresses, ports) for TCP and for UDP. Those of IPv6 are
    // named with a 6 and made only when a rule names such a range.
    for (six, from_spans) in from_spans.iter().enumerate().map(|(n, spans)| (n == 1, spans)) {
        let (six_word, family, kind, ping) = if six { ("6", "ip6", "ipv6_addr", "ipv6-icmp") } else { ("", "ip", "ipv4_addr", "icmp") };
        let whole = |pick: &dyn Fn(&Lets) -> bool| merged_spans(from_spans.iter().filter(|(_, lets)| pick(lets)).map(|(span, _)| *span).collect());
        for (set, spans, what) in [(sets_named[0], whole(&|l| l.everything), String::new()), (sets_named[1], whole(&|l| l.icmp && !l.everything), format!("meta l4proto {ping} "))] {
            if !spans.is_empty() {
                sets += &format!("\tset {set}{six_word}_{name} {{\n\t\ttype {kind}\n\t\tflags interval\n\t\telements = {{ {} }}\n\t}}\n", spans.iter().map(|s| span_text(six, *s)).collect::<Vec<_>>().join(", "));
                lines.push(format!("{family} {end} @{set}{six_word}_{name} {what}counter accept"));
            }
        }
        for (set, word) in [(sets_named[2], "tcp"), (sets_named[3], "udp")] {
            let pairs: Vec<Pair> = from_spans
                .iter()
                .filter(|(_, lets)| !lets.everything)
                .flat_map(|(span, lets)| merged(if word == "tcp" { lets.tcp.clone() } else { lets.udp.clone() }).into_iter().map(move |ports| (*span, ports)))
                .collect();
            for (n, lot) in lots(pairs).into_iter().enumerate() {
                let elements: Vec<String> = lot.iter().map(|(span, (a, b))| format!("{} . {}", span_text(six, *span), if a == b { a.to_string() } else { format!("{a}-{b}") })).collect();
                sets += &format!("\tset {set}{six_word}_{name}_{n} {{\n\t\ttype {kind} . inet_service\n\t\tflags interval\n\t\telements = {{ {} }}\n\t}}\n", elements.join(", "));
                lines.push(format!("{family} {end} . {word} dport @{set}{six_word}_{name}_{n} counter accept"));
            }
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
            for (six, kind) in [("", "ipv4_addr"), ("6", "ipv6_addr")] {
                t += &format!("\tset {side}{six}_{tap} {{\n\t\ttype {kind} . inet_proto . inet_service\n\t\tsize {SEEN}\n\t\tflags dynamic,timeout\n\t\ttimeout {}s\n\t\tcounter\n\t}}\n", SEEN_FOR.as_secs());
            }
        }
    }
    // The conversations each machine has open, noted by its own chain as
    // their frames reach it, and those it had open on the node it moved
    // here from, which this node did not see begin. In both: the other's
    // address, the protocol, the other's port, the machine's port.
    for m in &members {
        let tap = in_table(&tap_of(&m.id));
        for (side, kind) in [("op", "ipv4_addr"), ("mv", "ipv4_addr"), ("op6", "ipv6_addr"), ("mv6", "ipv6_addr")] {
            t += &format!("\tset {side}_{tap} {{\n\t\ttype {kind} . inet_proto . inet_service . inet_service\n\t\tsize {OPEN}\n\t\tflags dynamic,timeout\n\t\ttimeout {}s\n\t}}\n", OPEN_FOR.as_secs());
        }
        // The IPv6 addresses it sends from: nobody gave it them, and its
        // conversations in the kernel's list are found by them.
        t += &format!("\tset me6_{tap} {{\n\t\ttype ipv6_addr\n\t\tsize {OWN}\n\t\tflags dynamic,timeout\n\t\ttimeout {}s\n\t}}\n", QUIET_FOR.as_secs());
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
        t += &format!("\t\tip6 saddr != :: update @me6_{tap} {{ ip6 saddr }}\n");
        if limited(m) {
            // What it opens: only what a rule of one of its groups lets
            // out. It still answers what it was let in, finds its
            // neighbours and renews its address.
            t += "\t\tct state established,related accept\n";
            // What it goes on saying in a conversation it brought along.
            t += &format!("\t\tip daddr . meta l4proto . th dport . th sport @mv_{tap} update @mv_{tap} {{ ip daddr . meta l4proto . th dport . th sport }} counter accept\n");
            t += &format!("\t\tip6 daddr . meta l4proto . th dport . th sport @mv6_{tap} update @mv6_{tap} {{ ip6 daddr . meta l4proto . th dport . th sport }} counter accept\n");
            t += "\t\tether type arp accept\n";
            t += "\t\ticmpv6 type { nd-neighbor-solicit, nd-neighbor-advert, nd-router-solicit } accept\n";
            t += "\t\tudp sport 68 udp dport 67 accept\n";
            for g in m.groups.iter().filter(|g| lets_out.contains(g.as_str())) {
                t += &format!("\t\tjump out_{}\n", in_table(g));
            }
            t += &format!("\t\tmeta l4proto {{ tcp, udp }} update @do_{tap} {{ ip daddr . meta l4proto . th dport }}\n");
            t += &format!("\t\tmeta l4proto {{ tcp, udp }} update @do6_{tap} {{ ip6 daddr . meta l4proto . th dport }}\n");
            t += "\t\tcounter drop\n";
        }
        t += "\t}\n";
        // What reaches it.
        t += &format!("\tchain to_{tap} {{\n");
        t += &format!("\t\tmeta l4proto {{ tcp, udp }} ct state established update @op_{tap} {{ ip saddr . meta l4proto . th sport . th dport }}\n");
        t += &format!("\t\tmeta l4proto {{ tcp, udp }} ct state established update @op6_{tap} {{ ip6 saddr . meta l4proto . th sport . th dport }}\n");
        t += "\t\tct state established,related accept\n";
        // A conversation it brought along from another node goes on, and
        // is kept for as long as it does.
        t += &format!("\t\tip saddr . meta l4proto . th sport . th dport @mv_{tap} update @mv_{tap} {{ ip saddr . meta l4proto . th sport . th dport }} counter accept\n");
        t += &format!("\t\tip6 saddr . meta l4proto . th sport . th dport @mv6_{tap} update @mv6_{tap} {{ ip6 saddr . meta l4proto . th sport . th dport }} counter accept\n");
        t += "\t\tether type arp accept\n";
        t += "\t\ticmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } accept\n";
        // What the site's DHCP answers a machine of an external network:
        // it comes in from outside the node, never from another tap.
        t += "\t\tiifname != \"caim*\" udp sport 67 udp dport 68 accept\n";
        // And what the site's router says of IPv6 there: from outside the
        // node as well, so that no machine passes for the router.
        t += "\t\tiifname != \"caim*\" icmpv6 type nd-router-advert accept\n";
        // From a machine, of this node or of another, never: not even a
        // rule that lets in ping, or everything, makes a machine a router.
        t += "\t\ticmpv6 type nd-router-advert counter drop\n";
        for g in m.groups.iter().filter(|g| known.contains_key(g.as_str())) {
            t += &format!("\t\tjump in_{}\n", in_table(g));
        }
        t += &format!("\t\tmeta l4proto {{ tcp, udp }} update @di_{tap} {{ ip saddr . meta l4proto . th dport }}\n");
        t += &format!("\t\tmeta l4proto {{ tcp, udp }} update @di6_{tap} {{ ip6 saddr . meta l4proto . th dport }}\n");
        t += "\t\tcounter drop\n\t}\n";
    }

    // Which chain each machine's card goes to: maps with a name, so that
    // a machine comes and goes without the rest being written again.
    let jumps = |chain: &str| members.iter().map(|m| { let tap = tap_of(&m.id); format!("\"{tap}\" : goto {chain}_{}", in_table(&tap)) }).collect::<Vec<_>>().join(", ");
    for way in ["from", "to"] {
        t += &format!("\tmap {way}_taps {{\n\t\ttype ifname : verdict\n\t\telements = {{ {} }}\n\t}}\n", jumps(way));
    }
    // Before anything else is decided about a frame a machine sent.
    t += "\tchain pre {\n\t\ttype filter hook prerouting priority 0; policy accept;\n";
    t += "\t\tiifname vmap @from_taps\n";
    t += &format!("\t\tiifname \"caim*\" iifname != \"{TUNNEL}\" ether saddr @pinned counter drop\n\t}}\n");
    // From another machine, of this node or of another.
    t += "\tchain forward {\n\t\ttype filter hook forward priority 0; policy accept;\n";
    t += "\t\toifname vmap @to_taps\n\t}\n";
    // From the node itself, and from whatever it routes to its machines.
    t += "\tchain output {\n\t\ttype filter hook output priority 0; policy accept;\n";
    t += "\t\tudp sport 67 udp dport 68 accept\n";
    t += "\t\toifname vmap @to_taps\n\t}\n";

    // The mark is the name of a chain nothing goes to: a name can be
    // changed along with the rest, and read without reading the table.
    Some(format!("table bridge {TABLE} {{\n{t}\tchain {MARK}{} {{\n\t}}\n}}\n", mark_of(&t)))
}

const MARK: &str = "m_";

/// The mark a table text carries.
fn mark_in(table: &str) -> Option<&str> {
    table.lines().find_map(|l| l.trim().strip_prefix("chain ")?.strip_prefix(MARK)?.split_whitespace().next())
}

// ---- from one table to another ------------------------------------------------------------

/// One thing a table holds, as its text says it.
#[derive(Debug, PartialEq, Eq)]
struct Piece<'a> {
    /// `set`, `map` or `chain`.
    kind: &'a str,
    name: &'a str,
    /// What it is: a set's type and flags, a chain's hook. It cannot be
    /// changed once made.
    head: Vec<&'a str>,
    /// What it holds: a set's elements, a chain's lines, in order.
    body: Vec<&'a str>,
}

/// The pieces of a table written by `table`. Nothing if the text is not
/// of that shape.
fn pieces(table: &str) -> Option<Vec<Piece<'_>>> {
    let mut out: Vec<Piece> = Vec::new();
    let mut open = false;
    for line in table.lines().skip(1) {
        if line == "}" {
            break;
        }
        let Some(inner) = line.strip_prefix("\t\t") else {
            if line == "\t}" && open {
                open = false;
                continue;
            }
            let mut words = line.strip_prefix('\t')?.split(' ');
            let (kind, name) = (words.next()?, words.next()?);
            if open || !matches!(kind, "set" | "map" | "chain") || words.next() != Some("{") {
                return None;
            }
            out.push(Piece { kind, name, head: Vec::new(), body: Vec::new() });
            open = true;
            continue;
        };
        let piece = out.last_mut().filter(|_| open)?;
        if piece.kind == "chain" {
            if inner.starts_with("type ") {
                piece.head.push(inner)
            } else {
                piece.body.push(inner)
            }
        } else if let Some(elements) = inner.strip_prefix("elements = { ") {
            piece.body.extend(elements.strip_suffix(" }")?.split(", "));
        } else {
            piece.head.push(inner);
        }
    }
    (!open).then_some(out)
}

/// What is given to `nft -f` to turn the table `old` into the table
/// `new`, touching only what differs: a rule more or less is an element
/// more or less in a set, a machine more or less is its own chains and
/// its line in the maps. What a machine's chains counted and what was
/// remembered of its drops stay, unless it is its own chains that change.
///
/// Nothing when it cannot be done piece by piece; then the whole table is
/// loaded again. A set is never emptied and filled again: for a set of
/// ranges that costs far more than loading everything.
fn difference(old: &str, new: &str) -> Option<String> {
    let (was, is) = (pieces(old)?, pieces(new)?);
    let before: BTreeMap<&str, &Piece> = was.iter().map(|p| (p.name, p)).collect();
    let now: BTreeMap<&str, &Piece> = is.iter().map(|p| (p.name, p)).collect();
    let t = format!("bridge {TABLE}");
    let (mut make, mut fewer, mut more, mut lines, mut gone) = (String::new(), String::new(), String::new(), String::new(), String::new());
    for p in &is {
        let b = before.get(p.name);
        if b.is_some_and(|b| b.kind != p.kind || b.head != p.head) {
            return None;
        }
        match (p.kind, b) {
            ("chain", _) => {
                match b {
                    None if p.head.is_empty() => make += &format!("add chain {t} {}\n", p.name),
                    None => make += &format!("add chain {t} {} {{ {} }}\n", p.name, p.head.join(" ")),
                    Some(b) if b.body == p.body => continue,
                    Some(_) => lines += &format!("flush chain {t} {}\n", p.name),
                }
                for line in &p.body {
                    lines += &format!("add rule {t} {} {line}\n", p.name);
                }
            }
            (kind, None) => {
                let elements = if p.body.is_empty() { String::new() } else { format!(" elements = {{ {} }}", p.body.join(", ")) };
                make += &format!("add {kind} {t} {} {{ {};{elements} }}\n", p.name, p.head.join("; "));
            }
            (kind, Some(b)) => {
                let (had, has): (BTreeSet<&str>, BTreeSet<&str>) = (b.body.iter().copied().collect(), p.body.iter().copied().collect());
                // Of a map, what is looked up is enough to name an element to take out.
                let out: Vec<&str> = had.difference(&has).map(|e| if kind == "map" { e.split(" : ").next().unwrap_or(e) } else { e }).collect();
                let add: Vec<&str> = has.difference(&had).copied().collect();
                if !out.is_empty() {
                    fewer += &format!("delete element {t} {} {{ {} }}\n", p.name, out.join(", "));
                }
                if !add.is_empty() {
                    more += &format!("add element {t} {} {{ {} }}\n", p.name, add.join(", "));
                }
            }
        }
    }
    // What is no longer there goes last: chains emptied first, since one
    // may name another, then the chains, then the sets they named. The
    // old mark is one of those chains.
    let left: Vec<&Piece> = was.iter().filter(|p| !now.contains_key(p.name)).collect();
    for p in left.iter().filter(|p| p.kind == "chain" && !p.body.is_empty()) {
        gone += &format!("flush chain {t} {}\n", p.name);
    }
    for kind in ["chain", "set"] {
        for p in left.iter().filter(|p| p.kind == kind) {
            gone += &format!("delete {kind} {t} {}\n", p.name);
        }
    }
    if was.iter().any(|p| p.kind == "map" && !now.contains_key(p.name)) {
        return None;
    }
    // New sets and chains first, so that what follows can name them;
    // elements out before elements in, so that a range can give way to a
    // wider one.
    Some(format!("{make}{fewer}{more}{lines}{gone}"))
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

/// What this node's table says of itself, without reading the table:
/// its mark, `Some(None)` for a table that carries none (one loaded by an
/// earlier version), nothing when there is no table.
async fn loaded_mark() -> Result<Option<Option<String>>, String> {
    let out = tokio::process::Command::new(nft()).args(["list", "chains", "bridge"]).output().await.map_err(|e| missing(&e))?;
    if !out.status.success() {
        return Err(format!("nft list: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(mark_among(&String::from_utf8_lossy(&out.stdout)))
}

/// The same, from what `nft list chains bridge` printed.
fn mark_among(chains: &str) -> Option<Option<String>> {
    let ours = chains.split_once(&format!("table bridge {TABLE} {{\n"))?.1;
    let ours = ours.split("\n}").next().unwrap_or(ours);
    Some(mark_in(ours).map(str::to_string))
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
    let mut members: Vec<Member> = records.iter().flat_map(Member::all_of).collect();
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

/// The table this process last loaded on this node, whole. With it a
/// change is made piece by piece; without it, or when the node's table
/// is not that one any more, the whole table is loaded again.
static LOADED: std::sync::OnceLock<tokio::sync::Mutex<Option<String>>> = std::sync::OnceLock::new();

async fn make_it(wanted: Option<String>) -> Result<Option<String>, String> {
    let wanted_mark = wanted.as_deref().and_then(mark_in).map(str::to_string);
    if wanted.is_none() && !std::path::Path::new("/sys/module/nf_tables").exists() {
        // Nothing asked for and nothing that could hold a table.
        return Ok(None);
    }
    // One change at a time: each starts from what the one before left.
    let mut loaded = LOADED.get_or_init(Default::default).lock().await;
    let there = loaded_mark().await?;
    if there.clone().map(|mark| mark.unwrap_or_default()) == wanted_mark {
        if loaded.as_deref().and_then(mark_in) != wanted_mark.as_deref() {
            *loaded = wanted;
        }
        return Ok(wanted_mark);
    }
    let Some(table) = wanted.as_deref() else {
        *loaded = None;
        load(&script(None)).await?;
        return Ok(None);
    };
    // Following connections between ports of a bridge is a module of
    // its own; nft asks for it too, where it can.
    if there.is_none() {
        let _ = tokio::process::Command::new("modprobe").arg("nf_conntrack_bridge").output().await;
    }
    // Only from the very table this process loaded and the node still has.
    let small = loaded.as_deref().filter(|was| there.as_ref().is_some_and(|mark| mark.as_deref() == mark_in(was))).and_then(|was| difference(was, table));
    let done = match small {
        Some(change) => match load(&change).await {
            Ok(()) => Ok(()),
            Err(why) => {
                // All of it or none of it went in: the table is as it was.
                tracing::warn!("rules between machines: not piece by piece ({why}); loading the whole table");
                note(Level::Warn, None, format!("A change to the rules between machines could not be made piece by piece on this node ({why}); the whole table is loaded again."));
                load(&script(Some(table))).await
            }
        },
        None => load(&script(Some(table))).await,
    };
    // After a failure nothing is known of what the node has.
    *loaded = done.is_ok().then(|| table.to_string());
    done.map(|()| wanted_mark)
}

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

/// Something the table is made from changed here: this node sees to its
/// table now, and the others are told to, so that none waits for its
/// next round. A node that does not hear it has its round all the same.
fn tell_all(cluster: &Cluster) {
    look_now();
    let me = cluster.id();
    for member in cluster.status().members.into_iter().filter(|m| m.id != me) {
        tokio::spawn(async move {
            let (http, addr) = crate::cluster::to(&member.addr).await;
            let _ = http.post(format!("{addr}/cluster/firewall/changed")).header(caiman_cluster::node::SECRET_HEADER, crate::cluster::secret()).timeout(Duration::from_secs(3)).send().await;
        });
    }
}

/// The record may reach this node a moment after the word that it
/// changed does: it looks now and once more.
fn look_now() {
    changed().notify_one();
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        changed().notify_one();
    });
}

/// `POST /cluster/firewall/changed`, between nodes: another node changed
/// a group, a rule or a machine's groups.
pub async fn changed_for_peers() -> StatusCode {
    look_now();
    StatusCode::NO_CONTENT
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
                tell_all(cluster);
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
    let all = groups(&cluster).await;
    let records = crate::registry::records(&cluster).await;
    let within = crate::tenants::within();
    // Within a tenant: its groups. The table is one for all, and whether
    // the nodes have it is said of the whole of it.
    let shown: Vec<&Group> = all.iter().filter(|g| within.is_none() || owner_of(&g.name) == within.as_deref()).collect();
    let mut names = BTreeMap::new();
    for member in cluster.status().members {
        names.insert(member.id, crate::timing::name_of(&cluster, member.id).await);
    }
    let members: Vec<Member> = records.iter().flat_map(Member::all_of).collect();
    let wanted = table(&all, &members).as_deref().and_then(mark_in).map(str::to_string);
    let out: Vec<Value> = shown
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
    if crate::tenants::own() {
        // An account of a tenant is told whether its rules are in force, not on which nodes.
        let ready = nodes.iter().all(|n| n["current"].as_bool() == Some(true));
        return Json(json!({ "groups": out, "clustered": true, "filtering": wanted.is_some(), "ready": ready })).into_response();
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
    // Within a tenant it is the tenant's, kept under a name no other has.
    let within = crate::tenants::within();
    let asked = name.clone();
    let name = match &within {
        Some(tenant) => {
            if count_of(&cluster, tenant).await >= MOST_OF_A_TENANT {
                return refuse(StatusCode::FORBIDDEN, format!("a tenant has {MOST_OF_A_TENANT} groups at most"));
            }
            crate::tenants::full(&name, tenant)
        }
        None => name,
    };
    let description = new.description.map(|d| d.trim().chars().take(200).collect::<String>()).filter(|d| !d.is_empty());
    let group = Group { name: name.clone(), description, rules: Vec::new(), limit_out: false, created_at: Utc::now() };
    match cluster.write(Command::Swap { key: format!("{PREFIX}{name}"), expect: None, value: Some(json!(group)) }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return refuse(StatusCode::CONFLICT, format!("there is already a group named {asked}")),
        Err(e) => return cannot_change(e),
    }
    note(Level::Info, None, format!("An administrator made the group {asked}. A machine put in it takes nothing until a rule of the group allows it."));
    (StatusCode::CREATED, Json(json!(group))).into_response()
}

/// `DELETE /api/firewall/groups/:name`
pub async fn delete_group(Path(name): Path<String>) -> axum::response::Response {
    let name = match named(&name) {
        Ok(name) => name,
        Err(no) => return no,
    };
    let said = called(&name).to_string();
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
    tell_all(&cluster);
    note(Level::Info, None, format!("An administrator removed the group {said}."));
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
    /// A line to remember why the rule is there.
    note: Option<String>,
}

/// The longest note a rule keeps.
const NOTE: usize = 200;

fn checked_note(note: Option<&str>) -> Result<Option<String>, String> {
    let Some(text) = note.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    if text.chars().count() > NOTE {
        return Err(format!("a rule's note is one line of at most {NOTE} characters"));
    }
    if text.chars().any(char::is_control) {
        return Err("a rule's note is one line, with no line breaks or control characters".into());
    }
    Ok(Some(text.to_string()))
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

/// A range as nftables is to read it: a network's own address, of IPv4
/// or of IPv6, and its length, and nothing else.
fn parse_cidr(text: &str) -> Option<String> {
    let (addr, len) = text.trim().split_once('/')?;
    let len: u32 = len.parse().ok()?;
    if let Ok(addr) = addr.parse::<Ipv4Addr>() {
        let mask = match len { 0 => 0, 1..=32 => u32::MAX << (32 - len), _ => return None };
        return (u32::from(addr) & !mask == 0).then(|| format!("{addr}/{len}"));
    }
    let addr: Ipv6Addr = addr.parse().ok()?;
    let mask = match len { 0 => 0, 1..=128 => u128::MAX << (128 - len), _ => return None };
    (u128::from(addr) & !mask == 0).then(|| format!("{addr}/{len}"))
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
        Some(text) if text.contains('/') => From::Cidr(parse_cidr(text).ok_or_else(|| format!("{text} is not a range of addresses such as 10.20.0.0/24 or 2001:db8::/64"))?),
        Some(text) if text.parse::<Ipv4Addr>().is_ok() => From::Cidr(format!("{text}/32")),
        Some(text) if text.parse::<Ipv6Addr>().is_ok() => From::Cidr(format!("{}/128", text.parse::<Ipv6Addr>().map(|a| a.to_string()).unwrap_or_default())),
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
    Ok(Rule { id: String::new(), from, out, protocol, ports, note: checked_note(new.note.as_deref())? })
}

/// `POST /api/firewall/groups/:name/rules`
pub async fn add_rule(Path(name): Path<String>, Json(new): Json<NewRule>) -> axum::response::Response {
    let name = match named(&name) {
        Ok(name) => name,
        Err(no) => return no,
    };
    let said = called(&name).to_string();
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let mut rule = match rule_for(&cluster, &name, &new).await {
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
            note(Level::Info, None, format!("An administrator added a rule to the group {said}: its machines {} {}.", if rule.out { "may open" } else { "take" }, rule_words(&rule)));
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
    let name = match named(&name) {
        Ok(name) => name,
        Err(no) => return no,
    };
    let said = called(&name).to_string();
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    if all.rules.len() > MOST_RULES {
        return refuse(StatusCode::BAD_REQUEST, format!("{} rules are more than the {MOST_RULES} a group takes", all.rules.len()));
    }
    let owner = owner_of(&name).map(str::to_string);
    let mut known = BTreeSet::new();
    for one in groups(&cluster).await.into_iter().filter(|g| owner_of(&g.name) == owner.as_deref()) {
        known.insert(crate::tenants::plain(&one.name).to_string());
        known.insert(one.name);
    }
    let mut rules: Vec<Rule> = Vec::with_capacity(all.rules.len());
    let mut ids = BTreeSet::new();
    for (n, new) in all.rules.iter().enumerate() {
        let mut rule = match checked_rule(new, &known).map(|mut rule| {
            if let (From::Group(named), Some(tenant)) = (&rule.from, owner.as_deref()) {
                rule.from = From::Group(crate::tenants::full(crate::tenants::plain(named), tenant));
            }
            rule
        }) {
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
            note(Level::Info, None, format!("An administrator gave the group {said} a new list of rules: {count} in place of the ones it had."));
            Json(json!({ "group": name, "rules": count })).into_response()
        }
        Err(no) => no,
    }
}

/// `PUT /api/firewall/groups/:name/rules/:id`: the rule said again, whole,
/// in the place and under the id it had. One change of the record, so
/// there is no moment with the old rule gone and the new one not there.
pub async fn change_rule(Path((name, id)): Path<(String, String)>, Json(new): Json<NewRule>) -> axum::response::Response {
    let name = match named(&name) {
        Ok(name) => name,
        Err(no) => return no,
    };
    let said = called(&name).to_string();
    let cluster = match the_cluster().await {
        Ok(cluster) => cluster,
        Err(no) => return no,
    };
    let mut rule = match rule_for(&cluster, &name, &new).await {
        Ok(rule) => rule,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    rule.id = id.clone();
    let changed = change_group(&cluster, &name, |group| {
        if group.rules.iter().any(|r| r.id != id && r.from == rule.from && r.out == rule.out && r.protocol == rule.protocol && r.ports == rule.ports) {
            return Err(format!("the group {} already has that rule", group.name));
        }
        match group.rules.iter_mut().find(|r| r.id == id) {
            Some(old) => *old = rule.clone(),
            None => return Err(format!("the group {} has no rule {id}", group.name)),
        }
        Ok(())
    })
    .await;
    match changed {
        Ok(_) => {
            note(Level::Info, None, format!("An administrator changed the rule {id} of the group {said}: its machines {} {}.", if rule.out { "may open" } else { "take" }, rule_words(&rule)));
            Json(in_words(&rule)).into_response()
        }
        Err(no) => no,
    }
}

/// `DELETE /api/firewall/groups/:name/rules/:id`
pub async fn remove_rule(Path((name, id)): Path<(String, String)>) -> axum::response::Response {
    let name = match named(&name) {
        Ok(name) => name,
        Err(no) => return no,
    };
    let said = called(&name).to_string();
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
            note(Level::Info, None, format!("An administrator removed the rule {id} of the group {said}."));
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
    let name = match named(&name) {
        Ok(name) => name,
        Err(no) => return no,
    };
    let said = called(&name).to_string();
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
            note(Level::Info, None, format!("An administrator changed the group {said}: its machines {now}."));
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

/// What is remembered of IPv4 and of IPv6, the latest first.
async fn seen_both(four: &str, six: &str) -> Vec<Value> {
    let mut all = seen(four).await;
    all.extend(seen(six).await);
    all.sort_by_key(|a| a["secondsAgo"].as_u64());
    all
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

// ---- what a machine has open, when it moves -----------------------------------------------

/// One conversation of a machine: the other's address, the protocol (6
/// or 17), the other's port, the machine's port, and for how many
/// seconds without a frame the node it moves to is to keep it.
pub type Open = (IpAddr, u8, u16, u16, u64);

/// The conversations a set of this table holds, from what `nft -j list
/// set` wrote.
#[cfg(test)]
fn open_in(read: &Value) -> Vec<(IpAddr, u8, u16, u16)> {
    kept_in(read).into_iter().map(|(c, _)| c).collect()
}

/// The same, each with the seconds it is still kept for without a frame.
fn kept_in(read: &Value) -> Vec<((IpAddr, u8, u16, u16), u64)> {
    let mut all = Vec::new();
    for part in read["nftables"].as_array().into_iter().flatten() {
        for elem in part["set"]["elem"].as_array().into_iter().flatten() {
            let val = if elem["elem"].is_object() { &elem["elem"]["val"] } else { elem };
            let Some([address, protocol, theirs, ours]) = val["concat"].as_array().map(Vec::as_slice) else { continue };
            let protocol = match protocol.as_str() {
                Some("tcp") => 6,
                Some("udp") => 17,
                _ => continue,
            };
            let port = |v: &Value| v.as_u64().and_then(|p| u16::try_from(p).ok());
            if let (Some(address), Some(theirs), Some(ours)) = (address.as_str().and_then(|a| a.parse().ok()), port(theirs), port(ours)) {
                all.push(((address, protocol, theirs, ours), elem["elem"]["expires"].as_u64().unwrap_or(0)));
            }
        }
    }
    all
}

/// The addresses a set of addresses holds, from what `nft -j list set`
/// wrote.
fn own_in(read: &Value) -> Vec<IpAddr> {
    let mut all = Vec::new();
    for part in read["nftables"].as_array().into_iter().flatten() {
        for elem in part["set"]["elem"].as_array().into_iter().flatten() {
            let val = if elem["elem"].is_object() { &elem["elem"]["val"] } else { elem };
            all.extend(val.as_str().and_then(|a| a.parse::<Ipv6Addr>().ok()).map(IpAddr::V6));
        }
    }
    all
}

/// The IPv6 addresses a machine of this node has sent from of late.
/// None for a machine in no group, or of another node.
pub async fn own_here(id: &str) -> Vec<IpAddr> {
    let tap = in_table(&tap_of(id));
    let Ok(out) = tokio::process::Command::new(nft()).args(["-j", "list", "set", "bridge", TABLE, &format!("me6_{tap}")]).output().await else { return Vec::new() };
    serde_json::from_slice::<Value>(&out.stdout).map(|read| own_in(&read)).unwrap_or_default()
}

/// `GET /cluster/firewall/own/:id`, for the other members.
pub async fn own_for_peers(Path(id): Path<String>) -> axum::response::Response {
    Json(own_here(&id).await).into_response()
}

/// The IPv6 addresses of a machine, asked of the node that runs it,
/// before it is taken out of the record: afterwards nobody knows them.
pub async fn own_of(cluster: &Cluster, id: &str) -> Vec<IpAddr> {
    let Some(record) = crate::registry::records(cluster).await.into_iter().find(|r| r.id == id) else { return Vec::new() };
    if record.groups.is_empty() {
        return Vec::new();
    }
    if record.owner == cluster.id() {
        return own_here(id).await;
    }
    let Some(addr) = cluster.status().members.into_iter().find(|m| m.id == record.owner).map(|m| m.addr) else { return Vec::new() };
    let (http, addr) = crate::cluster::to(&addr).await;
    match http.get(format!("{addr}/cluster/firewall/own/{id}")).header(caiman_cluster::node::SECRET_HEADER, crate::cluster::secret()).timeout(Duration::from_secs(3)).send().await {
        Ok(said) if said.status().is_success() => said.json::<Vec<IpAddr>>().await.unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The conversations of the machine that has these addresses among those
/// the kernel of this node follows, from what `/proc/net/nf_conntrack`
/// says: those of TCP that are established, and those of UDP.
fn open_in_kernel(list: &str, ips: &[IpAddr]) -> Vec<(IpAddr, u8, u16, u16)> {
    let mut all = Vec::new();
    for line in list.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let protocol = match (words.first(), words.get(2), words.get(5)) {
            (Some(&"ipv4" | &"ipv6"), Some(&"tcp"), Some(&"ESTABLISHED")) => 6,
            (Some(&"ipv4" | &"ipv6"), Some(&"udp"), _) => 17,
            _ => continue,
        };
        // The first of each is the way the conversation began.
        let first = |key: &str| words.iter().find_map(|w| w.strip_prefix(key)?.strip_prefix('='));
        let (Some(src), Some(dst), Some(sport), Some(dport)) = (first("src"), first("dst"), first("sport"), first("dport")) else { continue };
        let (Ok(src), Ok(dst), Ok(sport), Ok(dport)) = (src.parse::<IpAddr>(), dst.parse::<IpAddr>(), sport.parse::<u16>(), dport.parse::<u16>()) else { continue };
        if ips.contains(&src) {
            all.push((dst, protocol, dport, sport));
        } else if ips.contains(&dst) && !words.contains(&"[UNREPLIED]") {
            // What another began and the machine never answered is not
            // something the machine has open: it may be what is left of
            // one that had this address before, still being sent to.
            all.push((src, protocol, sport, dport));
        }
    }
    all
}

/// What a machine of this node has open: what its chain noted, what it
/// brought along when it came, and what the kernel follows for its
/// addresses. Nothing for a machine in no group.
async fn open_of(id: &str, ip: Option<Ipv4Addr>) -> Vec<Open> {
    let tap = in_table(&tap_of(id));
    // Each for the longest any of the three would keep it.
    let mut all: BTreeMap<(IpAddr, u8, u16, u16), u64> = BTreeMap::new();
    for side in ["op", "mv", "op6", "mv6"] {
        let Ok(out) = tokio::process::Command::new(nft()).args(["-j", "list", "set", "bridge", TABLE, &format!("{side}_{tap}")]).output().await else { return Vec::new() };
        if !out.status.success() {
            // No set of IPv4: it is in no group. No set of IPv6: the
            // table is of before there were any.
            if side.ends_with('6') { continue } else { return Vec::new() }
        }
        for (c, left) in serde_json::from_slice::<Value>(&out.stdout).map(|read| kept_in(&read)).unwrap_or_default() {
            // What it brought along and has not spoken on since is kept
            // for what was left of its time, and not cut short.
            let kept = all.entry(c).or_insert(0);
            *kept = (*kept).max(left).max(OPEN_FOR.as_secs());
        }
    }
    let mut ips: Vec<IpAddr> = ip.map(IpAddr::V4).into_iter().collect();
    ips.extend(own_here(id).await);
    if !ips.is_empty() {
        // What is quiet for longer than the chain remembers is still
        // open: the other end may be the next to speak. The kernel's
        // list is not read in one go and can leave one out: read twice.
        for _ in 0..2 {
            let list = tokio::fs::read_to_string("/proc/net/nf_conntrack").await.unwrap_or_default();
            for c in open_in_kernel(&list, &ips) {
                all.entry(c).or_insert(if c.1 == 6 { QUIET_FOR.as_secs() } else { OPEN_FOR.as_secs() });
            }
        }
    }
    all.into_iter().take(OPEN).map(|((a, p, theirs, ours), kept)| (a, p, theirs, ours, kept)).collect()
}

/// What is given to `nft -f` for a node to let those go on to the
/// machine. Nothing when there is nothing to let.
fn carried_script(id: &str, open: &[Open]) -> Option<String> {
    let tap = in_table(&tap_of(id));
    let mut script = String::new();
    for (six, set) in [(false, "mv"), (true, "mv6")] {
        let elements: Vec<String> = open
            .iter()
            .take(OPEN)
            .filter(|c| c.0.is_ipv6() == six)
            .filter_map(|&(address, protocol, theirs, ours, kept)| {
                let protocol = match protocol {
                    6 => "tcp",
                    17 => "udp",
                    _ => return None,
                };
                Some(format!("{address} . {protocol} . {theirs} . {ours} timeout {}s", kept.clamp(1, QUIET_FOR.as_secs())))
            })
            .collect();
        if !elements.is_empty() {
            script += &format!("add element bridge {TABLE} {set}_{tap} {{ {} }}\n", elements.join(", "));
        }
    }
    (!script.is_empty()).then_some(script)
}

/// A machine of this node is moving to the node at `at`, and is stopped
/// or about to be: that node is told what it has open, so that it goes
/// on there. Nothing waits for this.
pub fn carry(http: &reqwest::Client, at: &str, id: &str, ip: Option<&str>) {
    let (http, at, id) = (http.clone(), at.to_string(), id.to_string());
    let ip = ip.and_then(|ip| ip.parse().ok());
    tokio::spawn(async move {
        let open = open_of(&id, ip).await;
        if open.is_empty() {
            return;
        }
        let sent = http.post(format!("{at}/cluster/firewall/carried/{id}")).header(caiman_cluster::node::SECRET_HEADER, crate::cluster::secret()).timeout(Duration::from_secs(5)).json(&open).send().await;
        match sent {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => tracing::warn!("rules between machines: the node {id} moves to did not take what it has open ({}); what it only listens to may stop", r.status()),
            Err(e) => tracing::warn!("rules between machines: the node {id} moves to was not told what it has open: {e}"),
        }
    });
}

/// `POST /cluster/firewall/carried/:id`, between nodes: a machine is
/// coming here with these conversations open.
pub async fn carried_for_peers(Path(id): Path<String>, Json(open): Json<Vec<Open>>) -> axum::response::Response {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return refuse(StatusCode::BAD_REQUEST, "that is not the id of a machine");
    }
    let Some(script) = carried_script(&id, &open) else { return StatusCode::NO_CONTENT.into_response() };
    match load(&script).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        // A machine in no group has no set here, and needs none.
        Err(e) => refuse(StatusCode::CONFLICT, e),
    }
}

// ---- what a node's kernel still follows of a machine that is gone --------------------------

fn conntrack() -> String {
    std::env::var("CAIMAN_CONNTRACK").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "conntrack".into())
}

/// This node's kernel forgets the conversations of the machine that had
/// `ip`: those it began and those begun towards it. It kept them for
/// days, and a machine given that address later would have been taken to
/// have them open.
async fn forget_with(tool: &str, ip: IpAddr) -> Result<(), String> {
    for side in ["--orig-src", "--orig-dst"] {
        // It ends badly when it finds none to delete: that is no failure.
        tokio::process::Command::new(tool)
            .args(["-D", "-f", if ip.is_ipv6() { "ipv6" } else { "ipv4" }, side, &ip.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "this node has no conntrack; install the conntrack package".to_string() } else { format!("running conntrack: {e}") })?;
    }
    Ok(())
}

async fn forget_here(ip: IpAddr) {
    if let Err(e) = forget_with(&conntrack(), ip).await {
        tracing::warn!("rules between machines: what the machine that had {ip} had open is not forgotten here: {e}");
    }
}

/// A machine that had `ip` is gone from the record: every node forgets
/// what it had open. Not while another machine has that address, on
/// another network: the kernel tells the two apart by nothing else.
pub async fn forget_everywhere(cluster: &Cluster, ip: &str, own: Vec<IpAddr>) {
    let mut gone = own;
    if let Ok(ip) = ip.parse::<Ipv4Addr>() {
        if !crate::registry::records(cluster).await.iter().any(|r| r.ip.as_deref().and_then(|other| other.parse::<Ipv4Addr>().ok()) == Some(ip)) {
            gone.push(IpAddr::V4(ip));
        }
    }
    let me = cluster.id();
    let members: Vec<_> = cluster.status().members.into_iter().filter(|m| m.id != me).collect();
    for ip in gone {
        tokio::spawn(forget_here(ip));
        for member in members.clone() {
            tokio::spawn(async move {
                let (http, addr) = crate::cluster::to(&member.addr).await;
                let _ = http.post(format!("{addr}/cluster/firewall/forget/{ip}")).header(caiman_cluster::node::SECRET_HEADER, crate::cluster::secret()).timeout(Duration::from_secs(5)).send().await;
            });
        }
    }
}

/// `POST /cluster/firewall/forget/:ip`, between nodes.
pub async fn forget_for_peers(Path(ip): Path<IpAddr>) -> StatusCode {
    tokio::spawn(forget_here(ip));
    StatusCode::NO_CONTENT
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
        "in": { "dropped": dropped_count(&format!("to_{tap}")).await, "last": seen_both(&format!("di_{tap}"), &format!("di6_{tap}")).await },
        "out": { "dropped": dropped_count(&format!("from_{tap}")).await, "last": seen_both(&format!("do_{tap}"), &format!("do6_{tap}")).await },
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
    // A machine is in groups of whose it is: a tenant's in the tenant's,
    // the provider's in the provider's.
    let Some(of) = crate::registry::records(&cluster).await.into_iter().find(|r| r.id == id || r.name == id).map(|r| r.tenant) else {
        return refuse(StatusCode::NOT_FOUND, format!("there is no machine {id}"));
    };
    let mut wanted = BTreeSet::new();
    for said in asked.groups.iter().map(|g| g.trim().to_lowercase()).filter(|g| !g.is_empty()) {
        let name = match (&of, said.split_once('@')) {
            (Some(tenant), Some((_, other))) if other != tenant => None,
            (Some(tenant), _) => Some(crate::tenants::full(crate::tenants::plain(&said), tenant)),
            (None, Some(_)) => None,
            (None, None) => Some(said.clone()),
        };
        match name.filter(|name| known.contains(name)) {
            Some(name) => wanted.insert(name),
            None if of.is_none() && said.contains('@') => return refuse(StatusCode::BAD_REQUEST, format!("{said} is a group of a tenant: a machine of the provider is not put in it")),
            None => return refuse(StatusCode::BAD_REQUEST, format!("there is no group named {said}")),
        };
    }
    let wanted: Vec<String> = wanted.into_iter().collect();
    match crate::registry::set_groups(&cluster, &id, wanted.clone()).await {
        Ok(Some(record)) => {
            tell_all(&cluster);
            let wanted: Vec<&str> = wanted.iter().map(|g| crate::tenants::plain(g)).collect();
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
        Rule { id: "r-1".into(), from, out: false, protocol, ports: ports.to_vec(), note: None }
    }

    fn member(id: &str, mac: &str, ip: Option<&str>, groups: &[&str]) -> Member {
        Member { id: id.into(), mac: mac.into(), ip: ip.map(|ip| ip.parse().unwrap()), groups: groups.iter().map(|g| g.to_string()).collect() }
    }

    #[test]
    fn the_other_cards_of_a_machine_are_filtered_as_the_machine_is() {
        let record: VmRecord = serde_json::from_value(json!({
            "id": "vm-39590f52", "name": "web-1", "owner": 1, "desired": "RUNNING", "cpus": 1, "memMib": 512, "nestedVirt": false,
            "mac": "02:ca:39:59:0f:52", "ip": "10.101.0.7", "uuid": "u", "createdAt": "2026-12-27T00:00:00Z", "groups": ["web"],
            "definition": { "nics": [{ "n": 1, "mac": "02:cb:39:59:0f:52", "network": "v20", "ip": "10.20.0.9" }, { "n": 2, "mac": "02:cc:39:59:0f:52", "network": "lab" }] },
        }))
        .unwrap();
        let all = Member::all_of(&record);
        assert_eq!(all.len(), 3);
        assert_eq!((all[0].id.as_str(), tap_of(&all[0].id)), ("vm-39590f52", "caim39590f52".to_string()));
        // Each card under its own tap, with its own addresses, in the machine's groups.
        assert_eq!(tap_of(&all[1].id), "caim39590f-1");
        assert_eq!((all[1].mac.as_str(), all[1].ip, &all[1].groups), ("02:cb:39:59:0f:52", Some("10.20.0.9".parse().unwrap()), &all[0].groups));
        assert_eq!((tap_of(&all[2].id), all[2].ip), ("caim39590f-2".to_string(), None));
        let table = table(&[group("web", vec![])], &all).unwrap();
        for tap in ["caim39590f52", "caim39590f_1", "caim39590f_2"] {
            assert!(table.contains(&format!("chain from_{tap} ")), "{tap} has no chain of its own");
        }
        assert!(table.contains("ether saddr != 02:cb:39:59:0f:52 counter drop"));
        // A machine in no group has no card in the table either.
        let mut free = record.clone();
        free.groups.clear();
        assert!(Member::all_of(&free).is_empty());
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
    fn a_group_of_a_tenant_has_names_of_its_own_in_the_table() {
        assert_eq!(in_table("web-1@acme"), "web_1_A_acme");
        assert_eq!((owner_of("web@acme"), owner_of("web")), (Some("acme"), None));
        // Two tenants with a group of the same name, and the provider's: three chains.
        let groups = vec![
            group("web", vec![rule(From::Any, Some(Protocol::Tcp), &[(80, 80)])]),
            group("db@acme", vec![rule(From::Group("web@acme".into()), Some(Protocol::Tcp), &[(5432, 5432)])]),
            group("web@acme", vec![rule(From::Any, Some(Protocol::Tcp), &[(443, 443)])]),
            group("web@beta", vec![rule(From::Any, Some(Protocol::Tcp), &[(8080, 8080)])]),
        ];
        let members = vec![
            member("vm-aaaa0001", "02:ca:00:00:00:01", Some("10.101.0.11"), &["web"]),
            member("vm-aaaa0002", "02:ca:00:00:00:02", Some("10.110.0.2"), &["web@acme"]),
            member("vm-aaaa0003", "02:ca:00:00:00:03", Some("10.110.0.3"), &["db@acme"]),
            member("vm-aaaa0004", "02:ca:00:00:00:04", Some("10.111.0.2"), &["web@beta"]),
        ];
        let t = table(&groups, &members).unwrap();
        for chain in ["chain in_web {", "chain in_web_A_acme {", "chain in_web_A_beta {", "chain in_db_A_acme {"] {
            assert!(t.contains(chain), "no {chain} in\n{t}");
        }
        assert!(!t.contains('@') || t.lines().all(|l| !l.contains("@acme") && !l.contains("@beta")), "{t}");
        // The database of acme takes from the web of acme, and not from the other two.
        let db = &t[t.find("chain in_db_A_acme {").unwrap()..];
        let db = &db[..db.find("}").unwrap()];
        assert!(db.contains("5432"), "{db}");
        assert!(t.contains("02:ca:00:00:00:02") && !db.contains("02:ca:00:00:00:01") && !db.contains("02:ca:00:00:00:04"), "{db}");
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
        assert_eq!(lines[..5], [
            "meta l4proto { tcp, udp } ct state established update @op_caimaaaa0002 { ip saddr . meta l4proto . th sport . th dport }",
            "meta l4proto { tcp, udp } ct state established update @op6_caimaaaa0002 { ip6 saddr . meta l4proto . th sport . th dport }",
            "ct state established,related accept",
            "ip saddr . meta l4proto . th sport . th dport @mv_caimaaaa0002 update @mv_caimaaaa0002 { ip saddr . meta l4proto . th sport . th dport } counter accept",
            "ip6 saddr . meta l4proto . th sport . th dport @mv6_caimaaaa0002 update @mv6_caimaaaa0002 { ip6 saddr . meta l4proto . th sport . th dport } counter accept",
        ]);
        // What it sends from is learnt, after it is known to be the machine.
        let from = t.split("chain from_caimaaaa0002 {").nth(1).unwrap().split("\n\t}").next().unwrap();
        assert!(from.find("ether saddr !=").unwrap() < from.find("ip6 saddr != :: update @me6_caimaaaa0002 { ip6 saddr }").unwrap(), "{from}");
        assert!(t.contains("set me6_caimaaaa0002 {\n\t\ttype ipv6_addr\n\t\tsize 16\n\t\tflags dynamic,timeout\n\t\ttimeout 3600s\n\t}"), "{t}");
        assert_eq!(&lines[lines.len() - 4..], ["jump in_db", "meta l4proto { tcp, udp } update @di_caimaaaa0002 { ip saddr . meta l4proto . th dport }", "meta l4proto { tcp, udp } update @di6_caimaaaa0002 { ip6 saddr . meta l4proto . th dport }", "counter drop"], "{db}");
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
        assert!(t.contains("map to_taps {\n\t\ttype ifname : verdict\n\t\telements = { \"caimaaaa0001\" : goto to_caimaaaa0001, \"caimaaaa0002\" : goto to_caimaaaa0002, \"caimaaaa0003\" : goto to_caimaaaa0003 }"), "{t}");
        assert!(t.contains("map from_taps {\n\t\ttype ifname : verdict\n\t\telements = { \"caimaaaa0001\" : goto from_caimaaaa0001,"), "{t}");
        assert_eq!(t.matches("oifname vmap @to_taps").count(), 2, "{t}");
        assert!(t.contains("iifname vmap @from_taps"), "{t}");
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
            groups[1].rules.push(Rule { id: "r-2".into(), from: to, out: true, protocol, ports, note: None });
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
        // Answers, what it brought along from another node, ARP, its neighbours, the site's DHCP and the site's router.
        assert_eq!(web.lines().filter(|l| l.contains("accept")).count(), 7, "{web}");
        assert!(web.contains("iifname != \"caim*\" icmpv6 type nd-router-advert accept\n\t\ticmpv6 type nd-router-advert counter drop\n"), "{web}");
        // And that is before any rule of its groups is looked at.
        let db = t.split("chain to_caimaaaa0002 {").nth(1).unwrap();
        assert!(db.find("nd-router-advert counter drop").unwrap() < db.find("jump in_db").unwrap(), "{db}");
        assert!(web.contains("iifname != \"caim*\" udp sport 67 udp dport 68 accept"), "{web}");
    }

    #[tokio::test]
    async fn a_node_forgets_what_a_machine_that_is_gone_had_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("caiman-forget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tool, said) = (dir.join("conntrack"), dir.join("said"));
        // One that finds nothing to delete, as the real one says it.
        std::fs::write(&tool, format!("#!/bin/sh\necho \"$@\" >> {}\nexit 1\n", said.display())).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        forget_with(tool.to_str().unwrap(), "10.101.0.10".parse().unwrap()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&said).unwrap(), "-D -f ipv4 --orig-src 10.101.0.10\n-D -f ipv4 --orig-dst 10.101.0.10\n");
        // A node without the tool says what it lacks.
        let e = forget_with(dir.join("none").to_str().unwrap(), "10.101.0.10".parse().unwrap()).await.unwrap_err();
        assert!(e.contains("install the conntrack package"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_a_machine_has_open_is_noted_and_goes_with_it() {
        let (mut groups, members) = web_and_db();
        let t = table(&groups, &members).unwrap();
        // Two sets a machine, of the same shape: what its chain notes, and what it brought along.
        for set in ["op_caimaaaa0001", "mv_caimaaaa0001", "op_caimaaaa0002", "mv_caimaaaa0002"] {
            assert!(t.contains(&format!("\tset {set} {{\n\t\ttype ipv4_addr . inet_proto . inet_service . inet_service\n\t\tsize 16384\n\t\tflags dynamic,timeout\n\t\ttimeout 120s\n\t}}\n")), "{t}");
        }
        // What is noted lets nothing in by itself: only what was brought along is asked.
        assert_eq!(t.matches("@op_caimaaaa0001").count(), 1, "{t}");
        // A machine that may open anything needs no leave to go on speaking.
        assert!(!t.split("chain from_caimaaaa0001 {").nth(1).unwrap().split("\n\t}").next().unwrap().contains("mv_"), "{t}");
        groups.iter_mut().find(|g| g.name == "web").unwrap().limit_out = true;
        let t = table(&groups, &members).unwrap();
        let from = t.split("chain from_caimaaaa0001 {").nth(1).unwrap().split("\n\t}").next().unwrap();
        assert!(from.contains("ip daddr . meta l4proto . th dport . th sport @mv_caimaaaa0001 update @mv_caimaaaa0001 { ip daddr . meta l4proto . th dport . th sport } counter accept"), "{from}");

        // What nft says a set holds.
        let read: Value = serde_json::from_str(r#"{"nftables": [{"metainfo": {"version": "1.0.9"}}, {"set": {"family": "bridge", "name": "mv_x", "table": "t", "type": ["ipv4_addr", "inet_proto", "inet_service", "inet_service"], "elem": [{"elem": {"val": {"concat": ["10.101.0.1", "tcp", 22, 5]}, "timeout": 3600, "expires": 3599}}, {"elem": {"val": {"concat": ["10.101.0.11", "udp", 7101, 40000]}, "expires": 119}}, {"concat": ["10.101.0.12", "tcp", 80, 41000]}, {"elem": {"val": {"concat": ["10.101.0.11", "icmp", 1, 2]}}}]}}]}"#).unwrap();
        let a = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(open_in(&read), [(a("10.101.0.1"), 6, 22, 5), (a("10.101.0.11"), 17, 7101, 40000), (a("10.101.0.12"), 6, 80, 41000)]);
        assert_eq!(kept_in(&read).iter().map(|(_, left)| *left).collect::<Vec<_>>(), [3599, 119, 0]);
        assert!(open_in(&json!({})).is_empty());

        // What the kernel says it follows, as two nodes of the lab said it.
        let list = "ipv4     2 tcp      6 118 TIME_WAIT src=10.101.0.1 dst=10.101.0.10 sport=44648 dport=22 src=10.101.0.10 dst=10.101.0.1 sport=22 dport=44648 [ASSURED] mark=0 zone=0 use=2\n\
ipv4     2 tcp      6 431999 ESTABLISHED src=10.101.0.10 dst=10.101.0.11 sport=57360 dport=7001 src=10.101.0.11 dst=10.101.0.10 sport=7001 dport=57360 [ASSURED] mark=0 zone=0 use=2\n\
ipv4     2 udp      17 119 src=10.101.0.10 dst=10.101.0.11 sport=49407 dport=7101 src=10.101.0.11 dst=10.101.0.10 sport=7101 dport=49407 [ASSURED] mark=0 zone=0 use=2\n\
ipv4     2 tcp      6 100 SYN_SENT src=10.101.0.1 dst=10.101.0.10 sport=47020 dport=22 [UNREPLIED] src=10.101.0.10 dst=10.101.0.1 sport=22 dport=47020 mark=0 zone=0 use=2\n\
ipv4     2 udp      17 29 src=10.101.0.11 dst=10.101.0.10 sport=7101 dport=49407 [UNREPLIED] src=10.101.0.10 dst=10.101.0.11 sport=49407 dport=7101 mark=0 zone=0 use=2\n\
ipv4     2 tcp      6 431999 ESTABLISHED src=10.101.0.11 dst=10.101.0.10 sport=7001 dport=51742 src=10.101.0.10 dst=10.101.0.11 sport=51742 dport=7001 [ASSURED] mark=0 zone=0 use=2\n\
ipv4     2 tcp      6 300 ESTABLISHED src=10.101.0.12 dst=10.101.0.13 sport=1 dport=2 src=10.101.0.13 dst=10.101.0.12 sport=2 dport=1 [ASSURED] mark=0 zone=0 use=2\n\
ipv6     10 tcp      6 300 ESTABLISHED src=fe80::1 dst=fe80::2 sport=1 dport=2 src=fe80::2 dst=fe80::1 sport=2 dport=1 [ASSURED] mark=0 zone=0 use=2\n\
nonsense\n";
        assert_eq!(open_in_kernel(list, &[a("10.101.0.10")]), [
            (a("10.101.0.11"), 6, 7001, 57360),
            (a("10.101.0.11"), 17, 7101, 49407),
            (a("10.101.0.11"), 6, 7001, 51742),
        ]);
        // What the other end goes on sending to one that had the address
        // before, as a node of the lab said it, is not the machine's.
        let left = "ipv6     10 tcp      6 86 ESTABLISHED src=fd00:0006:0000:0000:0000:0000:0000:000e dst=fd00:0006:0000:0000:0000:0000:0000:0005 sport=7000 dport=51362 [UNREPLIED] src=fd00:0006:0000:0000:0000:0000:0000:0005 dst=fd00:0006:0000:0000:0000:0000:0000:000e sport=51362 dport=7000 mark=0 zone=0 use=2\n\
ipv4     2 udp      17 29 src=10.101.0.10 dst=10.101.0.11 sport=49407 dport=7101 [UNREPLIED] src=10.101.0.11 dst=10.101.0.10 sport=7101 dport=49407 mark=0 zone=0 use=2\n";
        assert_eq!(open_in_kernel(left, &[a("10.101.0.10"), a("fd00:6::5")]), [(a("10.101.0.11"), 17, 7101, 49407)]);
        // With the IPv6 addresses it was seen to send from, those too:
        // the kernel writes them out in full.
        let six = "ipv6     10 tcp      6 431999 ESTABLISHED src=fd00:0006:0000:0000:0000:0000:0000:0005 dst=fd00:0006:0000:0000:0000:0000:0000:000e sport=40000 dport=7000 src=fd00:0006:0000:0000:0000:0000:0000:000e dst=fd00:0006:0000:0000:0000:0000:0000:0005 sport=7000 dport=40000 [ASSURED] mark=0 zone=0 use=2\n\
ipv6     10 udp      17 29 src=fe80:0000:0000:0000:0000:0000:0000:0009 dst=fd00:0006:0000:0000:0000:0000:0000:0005 sport=5353 dport=53 src=fd00:0006:0000:0000:0000:0000:0000:0005 dst=fe80:0000:0000:0000:0000:0000:0000:0009 sport=53 dport=5353 mark=0 zone=0 use=2\n\
ipv6     10 tcp      6 300 ESTABLISHED src=fe80::1 dst=fe80::2 sport=1 dport=2 src=fe80::2 dst=fe80::1 sport=2 dport=1 [ASSURED] mark=0 zone=0 use=2\n";
        assert_eq!(open_in_kernel(six, &[a("10.101.0.10"), a("fd00:6::5")]), [(a("fd00:6::e"), 6, 7000, 40000), (a("fe80::9"), 17, 5353, 53)]);
        // The addresses a machine was seen to send from, as nft says them.
        let own: Value = serde_json::from_str(r#"{"nftables": [{"metainfo": {}}, {"set": {"name": "me6_x", "type": "ipv6_addr", "elem": [{"elem": {"val": "fd00:6::5", "timeout": 3600, "expires": 3590}}, {"elem": {"val": "fe80::ca:f5ff:fecc:2328", "timeout": 3600, "expires": 100}}, "fd00:7::5"]}}]}"#).unwrap();
        assert_eq!(own_in(&own), [a("fd00:6::5"), a("fe80::ca:f5ff:fecc:2328"), a("fd00:7::5")]);
        assert!(own_in(&json!({})).is_empty());

        // What the node it moves to is given.
        let open = [(a("10.101.0.11"), 17, 7101, 49407, 120), (a("10.101.0.11"), 6, 7001, 51742, 3600), (a("10.101.0.11"), 1, 0, 0, 120), (a("10.101.0.9"), 6, 1, 2, 999_999)];
        assert_eq!(carried_script("vm-aaaa0001", &open).unwrap(), "add element bridge caiman_microseg mv_caimaaaa0001 { 10.101.0.11 . udp . 7101 . 49407 timeout 120s, 10.101.0.11 . tcp . 7001 . 51742 timeout 3600s, 10.101.0.9 . tcp . 1 . 2 timeout 3600s }\n");
        assert_eq!(carried_script("vm-aaaa0001", &[]), None);
        // Those of IPv6 go to a set of their own.
        let both = [open[0], (a("fd00:6::e"), 6, 7000, 40000, 3600)];
        assert_eq!(carried_script("vm-aaaa0001", &both).unwrap(), "add element bridge caiman_microseg mv_caimaaaa0001 { 10.101.0.11 . udp . 7101 . 49407 timeout 120s }\nadd element bridge caiman_microseg mv6_caimaaaa0001 { fd00:6::e . tcp . 7000 . 40000 timeout 3600s }\n");
        assert_eq!(serde_json::to_string(&both[1..]).unwrap(), r#"[["fd00:6::e",6,7000,40000,3600]]"#);
        assert_eq!(carried_script("vm-aaaa0001", &open[2..3]), None);
        // As it goes between nodes.
        assert_eq!(serde_json::to_string(&open[..1]).unwrap(), r#"[["10.101.0.11",17,7101,49407,120]]"#);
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
    fn a_rule_names_a_range_of_ipv6_and_it_has_sets_of_its_own() {
        let known: BTreeSet<String> = ["web".to_string()].into();
        let ask = |from: &str, protocol: Option<&str>, ports: Option<&str>| checked_rule(&NewRule { from: Some(from.into()), to: None, protocol: protocol.map(Into::into), ports: ports.map(Into::into), note: None }, &known);
        assert_eq!(ask("2001:db8::/32", None, None).unwrap().from, From::Cidr("2001:db8::/32".into()));
        // One address is a range of one, written the short way.
        assert_eq!(ask("2001:0db8:0::5", None, None).unwrap().from, From::Cidr("2001:db8::5/128".into()));
        assert_eq!(ask("::/0", None, None).unwrap().from, From::Cidr("::/0".into()));
        // Not a network's own address, and lengths there are none of.
        assert!(ask("2001:db8::1/64", None, None).is_err());
        assert!(ask("2001:db8::/129", None, None).is_err());
        assert!(ask("10.0.0.0/33", None, None).is_err());
        assert_eq!(span("fd00:6::/64"), Some((true, (0xfd00_0006u128 << 96, (0xfd00_0006u128 << 96) | u128::from(u64::MAX)))));
        assert_eq!(span("::/0"), Some((true, (0, u128::MAX))));
        assert_eq!(span("10.0.0.0/8"), Some((false, (0x0a00_0000, 0x0aff_ffff))));
        assert_eq!(merged_spans(vec![(0, u128::MAX), (5, 9)]), [(0, u128::MAX)]);

        let mut web = group("web", vec![]);
        for (n, (from, protocol, ports)) in [("fd00:6::/64", Some("tcp"), Some("443")), ("10.0.0.0/8", Some("tcp"), Some("443")), ("fd00:7::/64", None, None), ("2001:db8::/32", Some("icmp"), None), ("fd00:6::5", Some("udp"), Some("53"))].into_iter().enumerate() {
            let mut rule = ask(from, protocol, ports).unwrap();
            rule.id = format!("r-{n}");
            web.rules.push(rule);
        }
        let mut out = checked_rule(&NewRule { from: None, to: Some("fd00:9::/64".into()), protocol: Some("tcp".into()), ports: Some("5432".into()), note: None }, &known).unwrap();
        out.id = "r-out".into();
        web.rules.push(out);
        let t = table(&[web], &[member("vm-aaaa0001", "02:ca:00:00:00:01", None, &["web"])]).unwrap();
        for wanted in [
            "set ca6_web {\n\t\ttype ipv6_addr\n\t\tflags interval\n\t\telements = { fd00:7::-fd00:7::ffff:ffff:ffff:ffff }",
            "set ci6_web {\n\t\ttype ipv6_addr\n\t\tflags interval\n\t\telements = { 2001:db8::-2001:db8:ffff:ffff:ffff:ffff:ffff:ffff }",
            "set ct6_web_0 {\n\t\ttype ipv6_addr . inet_service\n\t\tflags interval\n\t\telements = { fd00:6::-fd00:6::ffff:ffff:ffff:ffff . 443 }",
            "set cu6_web_0 {\n\t\ttype ipv6_addr . inet_service\n\t\tflags interval\n\t\telements = { fd00:6::5 . 53 }",
            "set ot6_web_0 {\n\t\ttype ipv6_addr . inet_service\n\t\tflags interval\n\t\telements = { fd00:9::-fd00:9::ffff:ffff:ffff:ffff . 5432 }",
            "set ct_web_0 {\n\t\ttype ipv4_addr . inet_service\n\t\tflags interval\n\t\telements = { 10.0.0.0-10.255.255.255 . 443 }",
            "\t\tip6 saddr @ca6_web counter accept\n",
            "\t\tip6 saddr @ci6_web meta l4proto ipv6-icmp counter accept\n",
            "\t\tip6 saddr . tcp dport @ct6_web_0 counter accept\n",
            "\t\tip6 saddr . udp dport @cu6_web_0 counter accept\n",
            "\t\tip6 daddr . tcp dport @ot6_web_0 counter accept\n",
            "\t\tip saddr . tcp dport @ct_web_0 counter accept\n",
            "set di6_caimaaaa0001 {\n\t\ttype ipv6_addr . inet_proto . inet_service\n",
        ] {
            assert!(t.contains(wanted), "{wanted}\n{t}");
        }
        // A table with them is still read back piece by piece.
        assert!(pieces(&t).is_some());
    }

    #[test]
    fn a_rule_says_from_or_to() {
        let known: BTreeSet<String> = ["web".to_string()].into();
        let out = checked_rule(&NewRule { from: None, to: Some("10.0.0.0/8".into()), protocol: Some("tcp".into()), ports: Some("443".into()), note: None }, &known).unwrap();
        assert!(out.out);
        assert_eq!(out.from, From::Cidr("10.0.0.0/8".into()));
        assert_eq!(rule_words(&out), "TCP 443 to 10.0.0.0/8");
        assert!(checked_rule(&NewRule { from: Some("web".into()), to: Some("any".into()), protocol: None, ports: None, note: None }, &known).is_err());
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
            checked_rule(&NewRule { from: from.map(String::from), to: None, protocol: protocol.map(String::from), ports: ports.map(String::from), note: None }, &known)
        };
        assert_eq!(ask(Some("web"), Some("TCP"), Some("5432")).unwrap(), Rule { id: String::new(), from: From::Group("web".into()), out: false, protocol: Some(Protocol::Tcp), ports: vec![(5432, 5432)], note: None });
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

    // ---- from one table to another ----

    /// What `nft list chains bridge` prints, and what is read from it.
    #[test]
    fn the_mark_is_read_from_the_names_of_the_chains() {
        let (groups, members) = web_and_db();
        let t = table(&groups, &members).unwrap();
        let mark = mark_in(&t).unwrap().to_string();
        let said = format!("table bridge other {{\n\tchain m_ffff {{\n\t}}\n}}\ntable bridge caiman_microseg {{\n\tchain in_web {{\n\t}}\n\tchain forward {{\n\t\ttype filter hook forward priority filter; policy accept;\n\t}}\n\tchain m_{mark} {{\n\t}}\n}}\ntable bridge after {{\n\tchain m_eeee {{\n\t}}\n}}\n");
        assert_eq!(mark_among(&said), Some(Some(mark)));
        // A table an earlier version loaded carries no such chain.
        assert_eq!(mark_among("table bridge caiman_microseg {\n\tchain pre {\n\t}\n}\ntable bridge after {\n\tchain m_eeee {\n\t}\n}\n"), Some(None));
        assert_eq!(mark_among("table bridge after {\n\tchain m_eeee {\n\t}\n}\n"), None);
        assert_eq!(mark_among(""), None);
    }

    #[test]
    fn a_table_is_read_back_in_its_pieces() {
        let (groups, members) = web_and_db();
        let t = table(&groups, &members).unwrap();
        let all = pieces(&t).unwrap();
        let named = |n: &str| all.iter().find(|p| p.name == n).unwrap_or_else(|| panic!("no {n} in {t}"));
        assert_eq!(named("g_web").body, ["02:ca:00:00:00:01", "02:ca:00:00:00:03"]);
        assert_eq!(named("ct_web_0").head, ["type ipv4_addr . inet_service", "flags interval"]);
        assert_eq!(named("to_taps").body.len(), 3);
        assert_eq!(named("forward").head, ["type filter hook forward priority 0; policy accept;"]);
        assert_eq!(named("forward").body, ["oifname vmap @to_taps"]);
        assert_eq!(named("di_caimaaaa0001").body, Vec::<&str>::new());
        assert!(all.iter().any(|p| p.kind == "chain" && p.name.starts_with("m_") && p.body.is_empty()));
        // Every line of the table is in one piece or another.
        let lines: usize = all.iter().map(|p| 2 + p.head.len() + if p.kind == "chain" { p.body.len() } else { usize::from(!p.body.is_empty()) }).sum();
        assert_eq!(lines + 2, t.lines().count());
        assert_eq!(pieces("not a table"), Some(vec![]));
        assert_eq!(pieces("table bridge x {\n\tsomething else {\n\t}\n}\n"), None);
    }

    /// One rule more is one element more, and nothing of any machine is
    /// written again.
    #[test]
    fn a_rule_more_is_an_element_more() {
        let (mut groups, members) = web_and_db();
        let before = table(&groups, &members).unwrap();
        groups[1].rules.push(rule(From::Cidr("10.50.0.0/24".into()), Some(Protocol::Tcp), &[(8080, 8090)]));
        let after = table(&groups, &members).unwrap();
        let change = difference(&before, &after).unwrap();
        let lines: Vec<&str> = change.lines().collect();
        assert_eq!(lines, [
            &format!("add chain bridge caiman_microseg m_{}", mark_in(&after).unwrap())[..],
            "add element bridge caiman_microseg ct_web_0 { 10.50.0.0-10.50.0.255 . 8080-8090 }",
            &format!("delete chain bridge caiman_microseg m_{}", mark_in(&before).unwrap())[..],
        ]);
        // And taking it away again.
        let back = difference(&after, &before).unwrap();
        assert!(back.contains("delete element bridge caiman_microseg ct_web_0 { 10.50.0.0-10.50.0.255 . 8080-8090 }"), "{back}");
        assert!(!back.contains("flush"), "{back}");
    }

    /// A machine more is its own chains, its own list of what was dropped
    /// and its line in the maps; the chains of the others stay.
    #[test]
    fn a_machine_more_leaves_the_others_as_they_were() {
        let (groups, mut members) = web_and_db();
        let before = table(&groups, &members).unwrap();
        members.push(member("vm-aaaa0004", "02:ca:00:00:00:04", Some("10.101.0.14"), &["db"]));
        let after = table(&groups, &members).unwrap();
        let change = difference(&before, &after).unwrap();
        for wanted in [
            "add set bridge caiman_microseg di_caimaaaa0004 { type ipv4_addr . inet_proto . inet_service; size 256; flags dynamic,timeout; timeout 3600s; counter; }",
            "add chain bridge caiman_microseg to_caimaaaa0004\n",
            "add element bridge caiman_microseg g_db { 02:ca:00:00:00:04 }",
            "add element bridge caiman_microseg pinned { 02:ca:00:00:00:04 }",
            "add element bridge caiman_microseg to_taps { \"caimaaaa0004\" : goto to_caimaaaa0004 }",
            "add rule bridge caiman_microseg to_caimaaaa0004 jump in_db",
        ] {
            assert!(change.contains(wanted), "no {wanted} in\n{change}");
        }
        assert!(!change.contains("flush"), "{change}");
        assert!(!change.contains("aaaa0001") && !change.contains("aaaa0002"), "{change}");
        // And when it goes: out of the map first, then its chains, then its set.
        let back = difference(&after, &before).unwrap();
        let at = |what: &str| back.find(what).unwrap_or_else(|| panic!("no {what} in\n{back}"));
        assert!(at("delete element bridge caiman_microseg to_taps { \"caimaaaa0004\" }") < at("delete chain bridge caiman_microseg to_caimaaaa0004"));
        assert!(at("delete chain bridge caiman_microseg to_caimaaaa0004") < at("delete set bridge caiman_microseg di_caimaaaa0004"));
    }

    /// What a change written by `difference` leaves of a table, done by
    /// hand: in order, refusing what nft would refuse for naming something
    /// that is not there, or taking away something still named.
    fn changed_by(table: &str, change: &str) -> Result<BTreeMap<String, (String, Vec<String>, Vec<String>)>, String> {
        let mut all: BTreeMap<String, (String, Vec<String>, Vec<String>)> =
            pieces(table).unwrap().into_iter().map(|p| (p.name.to_string(), (p.kind.to_string(), p.head.iter().map(|s| s.to_string()).collect(), p.body.iter().map(|s| s.to_string()).collect()))).collect();
        let inside = |text: &str| -> Vec<String> { text.trim().strip_prefix("{ ").and_then(|t| t.strip_suffix(" }")).unwrap_or_else(|| panic!("{text}")).split(", ").map(str::to_string).collect() };
        // What a line of a chain, or an element of a map, names.
        let names = |text: &str| -> Vec<String> {
            let words: Vec<&str> = text.split_whitespace().collect();
            let mut out: Vec<String> = words.iter().filter_map(|w| w.strip_prefix('@')).map(str::to_string).collect();
            out.extend(words.windows(2).filter(|w| w[0] == "jump" || w[0] == "goto").map(|w| w[1].to_string()));
            out
        };
        for line in change.lines() {
            let rest = line.replacen(" bridge caiman_microseg ", " ", 1);
            let mut words = rest.splitn(4, ' ');
            let (verb, what, name, more) = (words.next().unwrap(), words.next().unwrap(), words.next().unwrap().to_string(), words.next().unwrap_or(""));
            match (verb, what) {
                ("add", "chain") => {
                    let head = if more.is_empty() { vec![] } else { vec![more.strip_prefix("{ ").unwrap().strip_suffix(" }").unwrap().to_string()] };
                    if all.insert(name.clone(), ("chain".into(), head, vec![])).is_some() {
                        return Err(format!("{name} is there already"));
                    }
                }
                ("add", "set" | "map") => {
                    let said = more.strip_prefix("{ ").unwrap().strip_suffix(" }").unwrap();
                    let (head, elements) = match said.split_once("; elements = ") {
                        Some((head, elements)) => (head, inside(elements)),
                        None => (said.strip_suffix(';').unwrap(), vec![]),
                    };
                    if all.insert(name.clone(), (what.into(), head.split("; ").map(str::to_string).collect(), elements)).is_some() {
                        return Err(format!("{name} is there already"));
                    }
                }
                ("add", "element") | ("delete", "element") => {
                    let given = inside(more);
                    for chain in given.iter().flat_map(|e| names(e)) {
                        if verb == "add" && !all.contains_key(&chain) {
                            return Err(format!("{name} is to name {chain}, which is not there"));
                        }
                    }
                    let (kind, _, body) = all.get_mut(&name).ok_or(format!("no {name} to change the elements of"))?;
                    for e in given {
                        let at = body.iter().position(|b| if kind == "map" && verb == "delete" { b.split(" : ").next() == Some(&e) } else { *b == e });
                        match (verb, at) {
                            ("add", None) => body.push(e),
                            ("delete", Some(at)) => { body.remove(at); }
                            _ => return Err(format!("{verb} {e} in {name}: it is {}there", if at.is_some() { "" } else { "not " })),
                        }
                    }
                }
                ("flush", "chain") => all.get_mut(&name).ok_or(format!("no {name} to flush"))?.2.clear(),
                ("add", "rule") => {
                    if let Some(missing) = names(more).into_iter().find(|n| !all.contains_key(n)) {
                        return Err(format!("a line of {name} names {missing}, which is not there"));
                    }
                    all.get_mut(&name).ok_or(format!("no {name} to add a line to"))?.2.push(more.to_string());
                }
                ("delete", "chain" | "set") => {
                    all.remove(&name).ok_or(format!("no {name} to delete"))?;
                    if let Some((by, _)) = all.iter().find(|(_, (_, _, body))| body.iter().any(|line| names(line).contains(&name))) {
                        return Err(format!("{name} is deleted while {by} names it"));
                    }
                }
                _ => return Err(format!("what is {line}")),
            }
        }
        Ok(all)
    }

    /// Groups, rules and machines made up from a number, the same for
    /// the same number.
    fn made_up(seed: u64) -> (Vec<Group>, Vec<Member>) {
        use rand::{Rng, SeedableRng};
        let mut r = rand::rngs::StdRng::seed_from_u64(seed);
        let names = ["web", "db", "app", "ops"];
        let mut groups = Vec::new();
        for name in names.iter().filter(|_| r.gen_bool(0.8)).copied().collect::<Vec<_>>() {
            let mut g = group(name, vec![]);
            g.limit_out = r.gen_bool(0.3);
            for n in 0..r.gen_range(0..7) {
                let from = match r.gen_range(0..4) {
                    0 => From::Any,
                    1 => From::Group(names[r.gen_range(0..4)].into()),
                    _ => From::Cidr(format!("10.{}.{}.0/{}", r.gen_range(0..3), r.gen_range(0..4), [16, 23, 24, 24][r.gen_range(0..4)])),
                };
                let protocol = [None, Some(Protocol::Tcp), Some(Protocol::Tcp), Some(Protocol::Udp), Some(Protocol::Icmp)][r.gen_range(0..5)];
                let ports = if matches!(protocol, Some(Protocol::Tcp | Protocol::Udp)) && r.gen_bool(0.8) { let a = r.gen_range(1..6) * 100; vec![(a, a + r.gen_range(0..150))] } else { vec![] };
                g.rules.push(Rule { id: format!("r-{n}"), from, out: r.gen_bool(0.3), protocol, ports, note: None });
            }
            groups.push(g);
        }
        let mut members = Vec::new();
        for n in 1..=6u8 {
            let mine: Vec<&str> = names.iter().filter(|_| r.gen_bool(0.3)).copied().collect();
            if !mine.is_empty() {
                members.push(member(&format!("vm-aaaa000{n}"), &format!("02:ca:00:00:00:0{n}"), r.gen_bool(0.7).then(|| format!("10.101.0.1{n}")).as_deref(), &mine));
            }
        }
        (groups, members)
    }

    /// The change from any table to any other leaves exactly the other:
    /// what is loaded piece by piece is what would be loaded whole.
    ///
    /// With `CAIMAN_NFT_REAL=1`, as root, nft itself is asked as well:
    /// the table changed piece by piece is listed and compared with the
    /// same table loaded whole.
    #[test]
    fn a_rule_keeps_a_note_and_the_table_does_not_carry_it() {
        let known: BTreeSet<String> = ["web".to_string()].into();
        let ask = |note: Option<&str>| checked_rule(&NewRule { from: Some("web".into()), to: None, protocol: Some("tcp".into()), ports: Some("5432".into()), note: note.map(String::from) }, &known);
        assert_eq!(ask(Some("  the shop's database  ")).unwrap().note.as_deref(), Some("the shop's database"));
        assert_eq!(ask(Some("   ")).unwrap().note, None);
        assert!(ask(Some(&"x".repeat(NOTE + 1))).is_err());
        assert!(ask(Some("two\nlines")).is_err());
        // A rule written before notes existed reads as one without.
        let old: Rule = serde_json::from_value(json!({ "id": "r-1", "from": "any" })).unwrap();
        assert_eq!(old.note, None);
        assert!(json!(old).get("note").is_none());
        // The note changes nothing in what the nodes load.
        let member = Member { id: "vm-00000001".into(), mac: "02:00:00:00:00:01".into(), ip: Some(Ipv4Addr::new(10, 101, 0, 5)), groups: ["db".to_string()].into() };
        let made = Utc::now();
        let with = |note: Option<&str>| {
            let mut rule = ask(note).unwrap();
            rule.id = "r-1".into();
            rule.from = From::Any;
            table(&[Group { name: "db".into(), description: None, rules: vec![rule], limit_out: false, created_at: made }], &[member.clone()])
        };
        assert_eq!(with(None), with(Some("why it is there")));
    }

    #[test]
    fn a_table_changed_piece_by_piece_is_the_table_loaded_whole() {
        let real = std::env::var("CAIMAN_NFT_REAL").is_ok();
        let run = |text: &str| {
            use std::io::Write;
            let mut child = std::process::Command::new(nft()).args(["-f", "-"]).stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{}\n{text}", String::from_utf8_lossy(&out.stderr));
        };
        let listed = || {
            // Without what it counted, and in an order that does not depend on how it got there.
            let out = std::process::Command::new(nft()).args(["-s", "list", "table", "bridge", TABLE]).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).replace(",\n", ", ");
            let text = text.trim().strip_prefix(&format!("table bridge {TABLE} {{\n")).unwrap().strip_suffix("\n}").unwrap().to_string();
            let mut blocks: Vec<String> = text.split("\n\n").map(|block| {
                let mut lines: Vec<String> = block.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
                for l in lines.iter_mut().filter(|l| l.starts_with("elements = { ")) {
                    let mut e: Vec<&str> = l["elements = { ".len()..l.len() - 2].split(", ").collect();
                    e.sort();
                    *l = e.join(", ");
                }
                lines.join("\n")
            }).collect();
            blocks.sort();
            blocks.join("\n\n")
        };
        let mut tried = 0;
        for seed in 0..(if real { 60 } else { 400 }) {
            let (Some(a), Some(b)) = (made_up(seed).pipe(|(g, m)| table(&g, &m)), made_up(seed + 1).pipe(|(g, m)| table(&g, &m))) else { continue };
            if a == b {
                continue;
            }
            let Some(change) = difference(&a, &b) else { panic!("no change piece by piece from\n{a}\nto\n{b}") };
            let wanted: BTreeMap<String, (String, Vec<String>, Vec<String>)> = changed_by(&b, "").unwrap();
            let got = changed_by(&a, &change).unwrap_or_else(|why| panic!("{why}\n{change}\nfrom\n{a}\nto\n{b}"));
            let sorted = |mut all: BTreeMap<String, (String, Vec<String>, Vec<String>)>| {
                for (kind, _, body) in all.values_mut() {
                    if kind != "chain" {
                        body.sort();
                    }
                }
                all
            };
            assert_eq!(sorted(got), sorted(wanted), "{change}\nfrom\n{a}\nto\n{b}");
            if real {
                run(&script(Some(&a)));
                run(&change);
                let by_pieces = listed();
                run(&script(Some(&b)));
                let whole = listed();
                if by_pieces != whole {
                    let differ: Vec<String> = by_pieces.lines().filter(|l| !whole.lines().any(|w| w == *l)).map(|l| format!("< {l}")).chain(whole.lines().filter(|l| !by_pieces.lines().any(|w| w == *l)).map(|l| format!("> {l}"))).collect();
                    let first = by_pieces.lines().zip(whole.lines()).position(|(a, b)| a != b).unwrap_or(0);
                    let around = |t: &str| t.lines().skip(first.saturating_sub(4)).take(8).collect::<Vec<_>>().join("\n");
                    panic!("seed {seed}: piece by piece (<) is not the whole (>):\n{}\n--- by pieces\n{}\n--- whole\n{}\n{change}", differ.join("\n"), around(&by_pieces), around(&whole));
                }
            }
            tried += 1;
        }
        if real {
            run(&script(None));
        }
        assert!(tried > if real { 30 } else { 200 }, "{tried}");
    }

    /// With `CAIMAN_NFT_REAL=1`, as root: this node's table follows what is
    /// asked piece by piece, keeps what it remembered of a machine nothing
    /// changed for, and is loaded whole again when it is not the table
    /// this process left.
    #[tokio::test]
    async fn a_node_changes_its_table_piece_by_piece_and_whole_when_it_must() {
        if std::env::var("CAIMAN_NFT_REAL").is_err() {
            return;
        }
        let nft_says = |args: &[&str]| String::from_utf8_lossy(&std::process::Command::new(nft()).args(args).output().unwrap().stdout).to_string();
        let remembered = || nft_says(&["list", "set", "bridge", TABLE, "di_caimaaaa0002"]).contains("1.2.3.4 . tcp . 22");
        let (mut groups, mut members) = web_and_db();
        let first = table(&groups, &members).unwrap();
        assert_eq!(make_it(Some(first.clone())).await.unwrap().as_deref(), mark_in(&first));
        nft_says(&["add", "element", "bridge", TABLE, "di_caimaaaa0002", "{ 1.2.3.4 . tcp . 22 }"]);
        assert!(remembered());
        // A rule more, a machine more, a group that limits: piece by piece.
        groups[1].rules.push(rule(From::Cidr("10.50.0.0/24".into()), Some(Protocol::Tcp), &[(8080, 8090)]));
        members.push(member("vm-aaaa0004", "02:ca:00:00:00:04", Some("10.101.0.14"), &["web"]));
        groups[1].limit_out = true;
        let second = table(&groups, &members).unwrap();
        assert_eq!(make_it(Some(second.clone())).await.unwrap().as_deref(), mark_in(&second));
        assert!(remembered(), "what was remembered of a machine nothing changed for is gone");
        assert_eq!(loaded_mark().await.unwrap(), Some(mark_in(&second).map(str::to_string)));
        assert!(nft_says(&["list", "table", "bridge", TABLE]).contains("10.50.0.0/24 . 8080-8090"));
        // Asked again, nothing is done.
        make_it(Some(second.clone())).await.unwrap();
        assert!(remembered());
        // Someone else changed the table: it is not the one this process left.
        std::process::Command::new(nft()).args(["-f", "-"]).stdin(std::process::Stdio::piped()).spawn().map(|mut c| { use std::io::Write; c.stdin.take().unwrap().write_all(script(Some(&first)).as_bytes()).unwrap(); c.wait().unwrap() }).unwrap();
        nft_says(&["add", "element", "bridge", TABLE, "di_caimaaaa0002", "{ 1.2.3.4 . tcp . 22 }"]);
        groups[1].rules.pop();
        let third = table(&groups, &members).unwrap();
        assert_eq!(make_it(Some(third.clone())).await.unwrap().as_deref(), mark_in(&third));
        assert!(!remembered(), "the table was not loaded whole");
        assert_eq!(loaded_mark().await.unwrap(), Some(mark_in(&third).map(str::to_string)));
        // A table of an earlier version, with no mark of this kind.
        nft_says(&["delete", "table", "bridge", TABLE]);
        nft_says(&["add", "table", "bridge", TABLE]);
        nft_says(&["add", "chain", "bridge", TABLE, "pre"]);
        assert_eq!(loaded_mark().await.unwrap(), Some(None));
        assert_eq!(make_it(Some(third.clone())).await.unwrap().as_deref(), mark_in(&third));
        assert!(!nft_says(&["list", "chains", "bridge"]).contains("chain pre {\n\t}"));
        // And no machine in a group any more.
        assert_eq!(make_it(None).await.unwrap(), None);
        if std::path::Path::new("/sys/module/nf_tables").exists() {
            assert_eq!(loaded_mark().await.unwrap(), None);
        }
        nft_says(&["delete", "table", "bridge", TABLE]);
    }

    trait Pipe: Sized {
        fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
            f(self)
        }
    }
    impl<T> Pipe for T {}
}
