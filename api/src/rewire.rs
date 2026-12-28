//! Making the bridge of a node from Caimanos.
//!
//! A node carries the networks of the site through a bridge that has the
//! node's card in it and the node's own address on it. Making that bridge
//! on a running node means moving the address the node is reached by, and
//! a mistake there cuts the node off. So it is done in four parts:
//!
//! - a **plan**, worked out from what the node has and from its
//!   `/etc/network/interfaces`: the orders that would be given, the orders
//!   that undo them, and the file as it would be left. A node whose network
//!   is not set up the way the installer leaves it gets no plan: it is told
//!   why, and nothing is touched.
//! - a **guard**: another process (`caiman-api net-guard`), outside the
//!   API, that gives the orders and then waits. Unless it is told to keep
//!   the change before its time is up, it undoes it. It does not depend on
//!   the API being alive, nor on the network.
//! - the **confirmation**: in a cluster the API writes to the record after
//!   the change, which only succeeds when the node talks to a majority of
//!   the members over the network as it now is; then it tells the guard to
//!   keep it. A node that is alone waits to be told by a person.
//! - the **file**: written by the guard only once the change is kept. Until
//!   then a restart brings the node back as it was.

use std::path::Path;
use std::time::{Duration, Instant};

use axum::extract::{Path as Route, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::Command;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::events::{note, Level};
use crate::uplink::Wiring;

/// How long the guard waits to be told to keep a change.
const WAIT_SECS: u64 = 60;

/// What the stanza of a card may hold for Caimanos to move it to the
/// bridge. Anything else is somebody's own work, and is left alone.
const KNOWN: &[&str] = &["address", "netmask", "gateway", "broadcast", "dns-nameservers", "dns-nameserver", "dns-search", "dns-domain", "mtu", "metric"];

/// The words that begin something new in an interfaces file.
fn begins(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or("");
    matches!(first, "iface" | "auto" | "source" | "source-directory" | "mapping" | "rename" | "no-auto-down" | "no-scripts") || first.starts_with("allow-")
}

/// What is to be done, worked out whole before anything is touched.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub bridge: String,
    pub card: String,
    /// The node's addresses, which go from the card to the bridge.
    pub addresses: Vec<String>,
    /// The way out, when it goes through the card.
    pub gateway: Option<String>,
    /// The orders, in the order they are given.
    pub steps: Vec<Vec<String>>,
    /// The orders that leave the node as it was.
    pub undo: Vec<Vec<String>>,
    /// The file that says it for the next start, and what it will hold.
    pub file: String,
    pub written: String,
    pub wait_secs: u64,
}

/// What the plan is worked out from, besides the links.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// `/etc/network/interfaces`, when there is one.
    pub interfaces: Option<String>,
    pub file: String,
    /// The node's network is netplan's.
    pub netplan: bool,
    /// Routes through the card that are neither its own network nor the
    /// way out.
    pub other_routes: Vec<String>,
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

/// The stanza of `card` for IPv4: the lines it spans, how it gets its
/// address, and its options.
struct Stanza {
    first: usize,
    after: usize,
    method: String,
    options: Vec<String>,
}

fn stanza_of(lines: &[&str], card: &str) -> Result<Stanza, String> {
    let mut found = None;
    for (at, line) in lines.iter().enumerate() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.len() < 4 || words[0] != "iface" || words[1] != card {
            continue;
        }
        if words[2] != "inet" {
            return Err(format!("{card} has an {} address in the file too, and Caimanos only moves IPv4 ones", words[2]));
        }
        if found.is_some() {
            return Err(format!("the file sets up {card} more than once"));
        }
        let mut after = at + 1;
        while after < lines.len() && !begins(lines[after]) {
            after += 1;
        }
        // Blank lines and comments at the end stay where they are.
        while after > at + 1 && (lines[after - 1].trim().is_empty() || lines[after - 1].trim_start().starts_with('#')) {
            after -= 1;
        }
        let options = lines[at + 1..after].iter().map(|l| l.to_string()).collect();
        found = Some(Stanza { first: at, after, method: words[3].to_string(), options });
    }
    found.ok_or_else(|| format!("the file does not set up {card}"))
}

/// The plan for making `bridge` over `card`, or why there is none.
pub fn plan(wiring: &Wiring, found: &Found, card: Option<&str>, bridge: &str) -> Result<Plan, String> {
    if wiring.bridge.is_some() || wiring.links.iter().any(|l| l.name == bridge) {
        return Err(format!("this node has {bridge} already"));
    }
    let card = match card {
        Some(card) => card.to_string(),
        None => wiring.gateway_through.clone().ok_or("this node has no way out, so there is no telling which card it is reached by: name the card")?,
    };
    let Some(link) = wiring.links.iter().find(|l| l.name == card) else {
        return Err(format!("this node has no card called {card}"));
    };
    if link.kind != "card" {
        return Err(format!("{card} is a {}, not a card", link.kind));
    }
    if let Some(inside) = &link.inside {
        return Err(format!("{card} is inside {inside} already"));
    }
    if !link.up || !link.carrier {
        return Err(format!("{card} has no link: a bridge over it would leave the node as cut off as the card is"));
    }
    if link.addresses.is_empty() {
        return Err(format!("{card} holds no address of the node: the bridge goes over the card the node is reached by"));
    }
    if let Some(sub) = wiring.links.iter().find(|l| l.name.starts_with(&format!("{card}."))) {
        return Err(format!("{} hangs from {card}: take it to the bridge by hand first", sub.name));
    }
    if !found.other_routes.is_empty() {
        return Err(format!("routes of somebody's own go through {card} ({}): they would be lost with the move", found.other_routes.join("; ")));
    }
    if found.netplan {
        return Err("the network of this node is set up with netplan, not as the installer of Caimanos leaves it: Caimanos does not change it. The networks guide says what to write by hand".into());
    }
    let Some(text) = &found.interfaces else {
        return Err(format!("this node has no {}: its network is not set up as the installer of Caimanos leaves it, and Caimanos does not change it", found.file));
    };
    let lines: Vec<&str> = text.lines().collect();
    let stanza = stanza_of(&lines, &card).map_err(|why| format!("{}: {why}. Caimanos does not change it", found.file))?;
    if stanza.method != "static" {
        return Err(format!("{card} takes its address by {}: give the node a fixed address first, which a member of a cluster needs anyway", stanza.method));
    }
    for option in &stanza.options {
        let word = option.split_whitespace().next().unwrap_or("");
        if word.is_empty() || word.starts_with('#') {
            continue;
        }
        if !KNOWN.contains(&word) {
            return Err(format!("{} has a line for {card} that Caimanos does not know how to move (\"{}\")", found.file, option.trim()));
        }
    }
    let first = link.addresses[0].split('/').next().unwrap_or("").to_string();
    let said = stanza.options.iter().any(|o| o.split_whitespace().nth(1).is_some_and(|a| a.split('/').next() == Some(first.as_str())) && o.trim_start().starts_with("address"));
    if !said {
        return Err(format!("{} does not give {card} the address it has now ({first}): the file and the node disagree, and Caimanos does not guess", found.file));
    }
    let gateway = wiring.gateway.clone().filter(|_| wiring.gateway_through.as_deref() == Some(card.as_str()));
    let mtu = link.mtu.to_string();

    // The node is out of reach from the moment the card goes into the
    // bridge until the bridge has the address and the way out: those
    // orders go together, and what takes time (the VLANs) goes after.
    let mut steps = vec![
        argv(&["ip", "link", "add", "name", bridge, "address", &link.mac, "type", "bridge", "stp_state", "0", "forward_delay", "0", "vlan_filtering", "1"]),
        argv(&["ip", "link", "set", "dev", bridge, "mtu", &mtu]),
        argv(&["ip", "link", "set", "dev", bridge, "up"]),
        argv(&["ip", "link", "set", "dev", &card, "master", bridge]),
    ];
    for address in &link.addresses {
        steps.push(argv(&["ip", "addr", "add", address, "brd", "+", "dev", bridge]));
    }
    for address in &link.addresses {
        steps.push(argv(&["ip", "addr", "del", address, "dev", &card]));
    }
    if let Some(gateway) = &gateway {
        steps.push(argv(&["ip", "route", "replace", "default", "via", gateway, "dev", bridge]));
    }
    steps.push(argv(&["bridge", "vlan", "add", "dev", &card, "vid", "2-4094"]));

    let mut undo = vec![argv(&["ip", "link", "set", "dev", &card, "nomaster"])];
    for address in &link.addresses {
        undo.push(argv(&["ip", "addr", "add", address, "brd", "+", "dev", &card]));
    }
    undo.push(argv(&["ip", "link", "set", "dev", &card, "up"]));
    if let Some(gateway) = &gateway {
        undo.push(argv(&["ip", "route", "replace", "default", "via", gateway, "dev", &card]));
    }
    undo.push(argv(&["ip", "link", "del", "dev", bridge]));

    let mut written: Vec<String> = lines[..stanza.first].iter().map(|l| l.to_string()).collect();
    written.push(format!("iface {card} inet manual"));
    written.push(String::new());
    written.push(format!("auto {bridge}"));
    written.push(format!("iface {bridge} inet static"));
    written.extend(stanza.options.iter().cloned());
    written.push(format!("    bridge_ports {card}"));
    written.push("    bridge_stp off".into());
    written.push("    bridge_fd 0".into());
    // Or the bridge takes the lowest address of what hangs from it, and
    // changes it when a machine's tap has a lower one.
    written.push(format!("    bridge_hw {}", link.mac));
    written.push("    bridge_vlan_aware yes".into());
    written.push(format!("    up bridge vlan add dev {card} vid 2-4094"));
    written.extend(lines[stanza.after..].iter().map(|l| l.to_string()));

    Ok(Plan {
        bridge: bridge.to_string(),
        card,
        addresses: link.addresses.clone(),
        gateway,
        steps,
        undo,
        file: found.file.clone(),
        written: written.join("\n") + "\n",
        wait_secs: WAIT_SECS,
    })
}

/// The routes `ip -j -4 route show dev CARD` told of that would be lost
/// with the card's address and that the plan does not put back.
pub fn other_routes_in(told: &str) -> Vec<String> {
    let Ok(Value::Array(routes)) = serde_json::from_str::<Value>(told) else { return Vec::new() };
    routes
        .iter()
        .filter(|r| r["dst"].as_str() != Some("default") && r["protocol"].as_str() != Some("kernel"))
        .map(|r| match r["gateway"].as_str() {
            Some(via) => format!("{} via {via}", r["dst"].as_str().unwrap_or("?")),
            None => r["dst"].as_str().unwrap_or("?").to_string(),
        })
        .collect()
}

// ---- where a change is kept while it is under way ------------------------------

fn dir() -> String {
    std::env::var("CAIMAN_NET_CHANGE_DIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/var/lib/caiman/net-change".into())
}

fn interfaces_file() -> String {
    std::env::var("CAIMAN_INTERFACES").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/etc/network/interfaces".into())
}

fn netplan_dir() -> String {
    std::env::var("CAIMAN_NETPLAN_DIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/etc/netplan".into())
}

/// A change asked for: what the guard reads.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub id: String,
    pub plan: Plan,
    pub asked_at: String,
    /// Before the first order, so that the answer to whoever asked leaves
    /// the node by the way it came.
    #[serde(default)]
    pub delay_ms: u64,
}

/// Where a change is: what the guard writes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub id: String,
    /// "applying", "waiting", "kept", "back" or "failed".
    pub state: String,
    pub at: String,
    /// When the guard undoes it, unless told to keep it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    pub pid: u32,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn read<T: serde::de::DeserializeOwned>(dir: &str, name: &str) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(format!("{dir}/{name}")).ok()?).ok()
}

/// Whole or not at all: a reader never sees half a file.
fn write_whole(path: &str, content: &str) -> std::io::Result<()> {
    let tmp = format!("{path}.caimanos-new");
    std::fs::write(&tmp, content)?;
    if let Ok(file) = std::fs::File::open(&tmp) {
        let _ = file.sync_all();
    }
    std::fs::rename(&tmp, path)
}

fn say(dir: &str, id: &str, state: &str, until: Option<String>, why: Option<String>) {
    let state = State { id: id.to_string(), state: state.to_string(), at: now(), until, why, pid: std::process::id() };
    let _ = write_whole(&format!("{dir}/state.json"), &serde_json::to_string_pretty(&state).unwrap_or_default());
}

/// One order. What it said when it failed.
fn give(order: &[String]) -> Result<(), String> {
    let Some((program, args)) = order.split_first() else { return Ok(()) };
    match std::process::Command::new(program).args(args).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(format!("\"{}\" said: {}", order.join(" "), String::from_utf8_lossy(&out.stderr).trim())),
        Err(e) => Err(format!("\"{}\" could not be run: {e}", order.join(" "))),
    }
}

/// Every order that undoes, whatever each says: after a change that
/// stopped half way some of them have nothing to undo.
fn take_back(undo: &[Vec<String>]) {
    for order in undo {
        let _ = give(order);
    }
}

// ---- the guard -------------------------------------------------------------------

/// `caiman-api net-guard DIR`: gives the orders of the change waiting in
/// `DIR`, and undoes them unless it is told in time to keep them. Nothing
/// here needs the API, the cluster or the network.
pub fn guard(dir: &str) -> i32 {
    let Some(change) = read::<Change>(dir, "change.json") else {
        eprintln!("caiman-api net-guard: no change waiting in {dir}");
        return 2;
    };
    let plan = &change.plan;
    say(dir, &change.id, "applying", None, None);
    std::thread::sleep(Duration::from_millis(change.delay_ms));
    // Asked to leave it before the first order.
    if Path::new(&format!("{dir}/back")).exists() {
        say(dir, &change.id, "back", None, Some("asked to leave it before it began".into()));
        return 0;
    }
    for order in &plan.steps {
        if let Err(why) = give(order) {
            take_back(&plan.undo);
            say(dir, &change.id, "failed", None, Some(format!("{why}. What had been done was undone")));
            return 1;
        }
    }
    let until = (chrono::Utc::now() + chrono::Duration::seconds(plan.wait_secs as i64)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    say(dir, &change.id, "waiting", Some(until), None);
    let began = Instant::now();
    loop {
        if Path::new(&format!("{dir}/back")).exists() {
            take_back(&plan.undo);
            say(dir, &change.id, "back", None, Some("asked to undo it".into()));
            return 0;
        }
        if Path::new(&format!("{dir}/keep")).exists() {
            // What the file held stays beside it.
            let _ = std::fs::copy(&plan.file, format!("{}.before-caimanos", plan.file));
            return match write_whole(&plan.file, &plan.written) {
                Ok(()) => {
                    say(dir, &change.id, "kept", None, None);
                    0
                }
                Err(e) => {
                    // Kept now and lost at the next start is worse than not made.
                    take_back(&plan.undo);
                    say(dir, &change.id, "failed", None, Some(format!("{} could not be written ({e}), so the change was undone", plan.file)));
                    1
                }
            };
        }
        if began.elapsed() >= Duration::from_secs(plan.wait_secs) {
            take_back(&plan.undo);
            say(dir, &change.id, "back", None, Some(format!("nobody confirmed it in {} seconds", plan.wait_secs)));
            return 0;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn guard_is_alive(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|line| String::from_utf8_lossy(&line).contains("net-guard"))
}

fn start_guard(dir: &str, id: &str) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    // A unit of its own where there is systemd: stopping or restarting the
    // API then does not take the guard with it.
    if Path::new("/run/systemd/system").is_dir() && std::env::var("CAIMAN_NET_GUARD_PLAIN").is_err() {
        let unit = format!("caiman-net-guard-{id}");
        let started = std::process::Command::new("systemd-run").args(["--quiet", "--collect", "--unit", &unit, "--"]).arg(&exe).args(["net-guard", dir]).status();
        if started.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }
    use std::os::unix::process::CommandExt;
    let mut guard = std::process::Command::new(&exe);
    guard.args(["net-guard", dir]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // A session of its own, so that what ends the API's does not end it.
    unsafe {
        guard.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = guard.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

// ---- the API's side ----------------------------------------------------------------

async fn ip(args: &[&str]) -> String {
    match tokio::process::Command::new("ip").args(args).output().await {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

/// The plan for this node, from what it has now.
async fn plan_here(card: Option<&str>) -> Result<Plan, String> {
    let wiring = crate::uplink::here().await;
    let through = card.map(str::to_string).or_else(|| wiring.gateway_through.clone());
    let other_routes = match &through {
        Some(card) => other_routes_in(&ip(&["-j", "-4", "route", "show", "dev", card]).await),
        None => Vec::new(),
    };
    let file = interfaces_file();
    let netplan = std::fs::read_dir(netplan_dir()).is_ok_and(|d| d.flatten().any(|f| f.file_name().to_string_lossy().ends_with(".yaml")));
    let found = Found { interfaces: std::fs::read_to_string(&file).ok(), file, netplan, other_routes };
    plan(&wiring, &found, card, &crate::networks::bridge_name())
}

/// The change of this node, as far as it got, when there was one.
fn change_here() -> Option<(Change, State)> {
    let dir = dir();
    let change: Change = read(&dir, "change.json")?;
    let state: State = read(&dir, "state.json").filter(|s: &State| s.id == change.id)?;
    Some((change, state))
}

fn under_way(state: &State) -> bool {
    matches!(state.state.as_str(), "applying" | "waiting")
}

fn told(change: &Change, state: &State) -> Value {
    json!({
        "id": change.id, "state": state.state, "at": state.at, "until": state.until, "why": state.why,
        "bridge": change.plan.bridge, "card": change.plan.card, "askedAt": change.asked_at,
    })
}

fn key(id: u64) -> String {
    format!("node/{id}/net-change")
}

/// Whether the cluster is such that hearing it proves anything: a member
/// that is the only one always "hears the majority".
fn has_others(cluster: &caiman_cluster::Cluster) -> bool {
    cluster.status().members.iter().filter(|m| m.voter).count() > 1
}

/// Runs for the life of the API. While a change waits, a write to the
/// record that succeeds is the node talking to a majority of the members
/// over the network as it now is: the change is then kept. And a change
/// whose guard is gone is undone here.
pub async fn run() {
    let mut published: Option<Value> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let Some((change, state)) = change_here() else { continue };
        let dir = dir();
        if under_way(&state) && !guard_is_alive(state.pid) {
            // Read again: it may have finished between the two looks.
            if change_here().is_some_and(|(_, s)| s == state) {
                let undo = change.plan.undo.clone();
                let _ = tokio::task::spawn_blocking(move || take_back(&undo)).await;
                let gone = State { state: "back".into(), at: now(), until: None, why: Some("its guard stopped before it was kept".into()), ..state.clone() };
                let _ = write_whole(&format!("{dir}/state.json"), &serde_json::to_string_pretty(&gone).unwrap_or_default());
                note(Level::Error, None, format!("The making of {} on this node lost its guard and was undone.", change.plan.bridge));
            }
            continue;
        }
        // What became of it, said once, whether or not there is a cluster.
        let line = format!("{} {}", change.id, state.state);
        if !under_way(&state) && std::fs::read_to_string(format!("{dir}/noted")).ok().as_deref() != Some(line.as_str()) {
            match state.state.as_str() {
                "kept" => note(Level::Info, None, format!("This node now has {} over {}, with the node's address on it. It is kept for the next start.", change.plan.bridge, change.plan.card)),
                "failed" => note(Level::Error, None, format!("{} could not be made on this node: {}.", change.plan.bridge, state.why.clone().unwrap_or_default())),
                _ => note(Level::Warn, None, format!("The making of {} on this node was undone: {}.", change.plan.bridge, state.why.clone().unwrap_or_default())),
            }
            let _ = std::fs::write(format!("{dir}/noted"), &line);
        }
        let Some(cluster) = crate::cluster::current().await else { continue };
        let value = told(&change, &state);
        if published.as_ref() == Some(&value) {
            continue;
        }
        // The write is the proof: it only succeeds when a majority of the
        // members has it, over the network as it is now.
        let wrote = tokio::time::timeout(Duration::from_secs(5), cluster.write(Command::Put { key: key(cluster.id()), value: value.clone() })).await;
        if !matches!(wrote, Ok(Ok(_))) {
            continue;
        }
        if state.state == "waiting" && has_others(&cluster) {
            let _ = std::fs::write(format!("{dir}/keep"), "the node hears a majority of the members\n");
        }
        published = Some(value);
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Asked {
    card: Option<String>,
}

fn refused(status: StatusCode, why: impl Into<String>) -> Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

/// What stands in the way in the cluster: a member that is not answering,
/// or another node in the middle of the same.
async fn cluster_in_the_way() -> Option<String> {
    let cluster = crate::cluster::current().await?;
    if !cluster.status().has_quorum {
        return Some("the cluster has no majority now".into());
    }
    let status = crate::cluster::as_the_leader_sees_it(&cluster).await;
    for member in &status.members {
        let name = crate::timing::name_of(&cluster, member.id).await;
        if member.responding == Some(false) {
            return Some(format!("{name} is not answering: the network of a node is changed with every member up, so that one node less is all there is to lose"));
        }
        if member.id == cluster.id() {
            continue;
        }
        let theirs = cluster.get(&key(member.id)).await;
        // What a node said and never took back, because it went away in
        // the middle, does not stand in the way for ever: its guard has
        // long decided by then.
        let recent = |c: &Value| {
            c["askedAt"].as_str().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).is_some_and(|at| (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_seconds() < 2 * WAIT_SECS as i64)
        };
        if theirs.is_some_and(|c| matches!(c["state"].as_str(), Some("applying" | "waiting")) && recent(&c)) {
            return Some(format!("{name} is in the middle of the same: one node at a time"));
        }
    }
    None
}

async fn show_here(asked: &Asked) -> Value {
    let change = change_here().map(|(c, s)| told(&c, &s));
    match plan_here(asked.card.as_deref()).await {
        Ok(plan) => json!({ "plan": plan, "change": change }),
        Err(why) => json!({ "refused": why, "change": change }),
    }
}

async fn make_here(asked: &Asked) -> Response {
    if unsafe { libc::geteuid() } != 0 && std::env::var("CAIMAN_NET_CHANGE_DIR").is_err() {
        return refused(StatusCode::CONFLICT, "the API of this node does not run as root, so it cannot change the node's network");
    }
    if change_here().is_some_and(|(_, state)| under_way(&state)) {
        return refused(StatusCode::CONFLICT, "a change of this node's network is under way already");
    }
    let plan = match plan_here(asked.card.as_deref()).await {
        Ok(plan) => plan,
        Err(why) => return refused(StatusCode::CONFLICT, why),
    };
    if let Some(why) = cluster_in_the_way().await {
        return refused(StatusCode::CONFLICT, why);
    }
    let dir = dir();
    let id = format!("{:x}", chrono::Utc::now().timestamp_millis());
    let change = Change { id: id.clone(), plan, asked_at: now(), delay_ms: 1500 };
    let ready = std::fs::create_dir_all(&dir).and_then(|_| {
        for old in ["keep", "back", "state.json"] {
            let _ = std::fs::remove_file(format!("{dir}/{old}"));
        }
        write_whole(&format!("{dir}/change.json"), &serde_json::to_string_pretty(&change).unwrap_or_default())
    });
    if let Err(e) = ready {
        return refused(StatusCode::INTERNAL_SERVER_ERROR, format!("the change could not be written in {dir}: {e}"));
    }
    if let Err(e) = start_guard(&dir, &id) {
        return refused(StatusCode::INTERNAL_SERVER_ERROR, format!("the guard could not be started, so nothing was touched: {e}"));
    }
    let alone = match crate::cluster::current().await {
        Some(cluster) => !has_others(&cluster),
        None => true,
    };
    note(
        Level::Warn,
        None,
        format!(
            "An administrator asked for {} to be made over {} on this node. The node's address moves to it; {}",
            change.plan.bridge,
            change.plan.card,
            if alone { format!("it is undone in {WAIT_SECS} seconds unless it is confirmed.") } else { format!("it is undone in {WAIT_SECS} seconds unless the node hears a majority of the members.") }
        ),
    );
    Json(json!({ "state": "applying", "id": id, "plan": change.plan, "waitSecs": WAIT_SECS, "confirmsItself": !alone })).into_response()
}

async fn decide_here(keep: bool) -> Response {
    let Some((change, state)) = change_here() else {
        return refused(StatusCode::CONFLICT, "no change of this node's network is under way");
    };
    if !under_way(&state) {
        return refused(StatusCode::CONFLICT, format!("the last change of this node's network is over already ({})", state.state));
    }
    if keep {
        if state.state != "waiting" {
            return refused(StatusCode::CONFLICT, "the change is still being made: ask again in a moment");
        }
        if let Some(cluster) = crate::cluster::current().await {
            if has_others(&cluster) {
                return refused(StatusCode::CONFLICT, "in a cluster the change is kept by itself, as soon as the node hears a majority of the members over the network as it now is; if it does not, it is undone, and saying to keep it would leave the node cut off");
            }
        }
    }
    let dir = dir();
    if let Err(e) = std::fs::write(format!("{dir}/{}", if keep { "keep" } else { "back" }), "asked\n") {
        return refused(StatusCode::INTERNAL_SERVER_ERROR, format!("the guard could not be told: {e}"));
    }
    // What the guard made of it, when it says so soon.
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Some((_, after)) = change_here() {
            if !under_way(&after) {
                return Json(told(&change, &after)).into_response();
            }
        }
    }
    Json(told(&change, &state)).into_response()
}

async fn here(what: &str, asked: Asked) -> Response {
    match what {
        "plan" => Json(show_here(&asked).await).into_response(),
        "make" => make_here(&asked).await,
        "keep" => decide_here(true).await,
        "back" => decide_here(false).await,
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Asked of the node it is about: of this one, or passed on to it.
async fn on_its_node(node: &str, what: &str, asked: Asked) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return here(what, asked).await;
    };
    let (id, addr) = match crate::registry::member_called(&cluster, node).await {
        Ok(found) => found,
        Err(e) => return (crate::registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response(),
    };
    if id != cluster.id() {
        return crate::registry::relay(&addr, reqwest::Method::POST, &format!("/cluster/bridge/{what}"), Some(json!({ "card": asked.card }))).await;
    }
    here(what, asked).await
}

/// `GET /api/nodes/:node/bridge`: the plan for making the node's bridge,
/// or why there is none, and the change under way or last made.
pub async fn show(Route(node): Route<String>, Query(asked): Query<Asked>) -> Response {
    on_its_node(&node, "plan", asked).await
}

/// `POST /api/nodes/:node/bridge`: make it.
pub async fn make(Route(node): Route<String>, asked: Option<Json<Asked>>) -> Response {
    on_its_node(&node, "make", asked.map(|Json(a)| a).unwrap_or_default()).await
}

/// `POST /api/nodes/:node/bridge/keep`
pub async fn keep(Route(node): Route<String>) -> Response {
    on_its_node(&node, "keep", Asked::default()).await
}

/// `POST /api/nodes/:node/bridge/back`
pub async fn back(Route(node): Route<String>) -> Response {
    on_its_node(&node, "back", Asked::default()).await
}

/// Between members: the same, asked of the node it is about.
pub async fn for_peers(headers: HeaderMap, Route(what): Route<String>, asked: Option<Json<Asked>>) -> Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    here(&what, asked.map(|Json(a)| a).unwrap_or_default()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uplink::Link;

    fn card(name: &str, addresses: &[&str]) -> Link {
        Link {
            name: name.into(),
            kind: "card".into(),
            mac: "52:54:00:aa:bb:01".into(),
            mtu: 1500,
            up: true,
            carrier: true,
            speed_mbps: Some(1000),
            inside: None,
            mode: None,
            vlans: None,
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
        }
    }

    fn node() -> Wiring {
        Wiring { links: vec![card("eno1", &["10.0.0.11/24"]), card("eno2", &[])], bridge: None, gateway: Some("10.0.0.1".into()), gateway_through: Some("eno1".into()) }
    }

    const AS_INSTALLED: &str = "auto lo\niface lo inet loopback\n\nauto eno1\niface eno1 inet static\n    address 10.0.0.11/24\n    gateway 10.0.0.1\n\n# the second card\nauto eno2\niface eno2 inet manual\n";

    fn installed() -> Found {
        Found { interfaces: Some(AS_INSTALLED.into()), file: "/etc/network/interfaces".into(), ..Default::default() }
    }

    #[test]
    fn the_plan_moves_the_address_and_says_how_to_undo_it() {
        let plan = plan(&node(), &installed(), None, "vmbr0").unwrap();
        assert_eq!(plan.card, "eno1");
        assert_eq!(plan.gateway.as_deref(), Some("10.0.0.1"));
        let said: Vec<String> = plan.steps.iter().map(|s| s.join(" ")).collect();
        assert_eq!(said[0], "ip link add name vmbr0 address 52:54:00:aa:bb:01 type bridge stp_state 0 forward_delay 0 vlan_filtering 1");
        let on = said.iter().position(|s| s == "ip addr add 10.0.0.11/24 brd + dev vmbr0").unwrap();
        let off = said.iter().position(|s| s == "ip addr del 10.0.0.11/24 dev eno1").unwrap();
        assert!(on < off, "the bridge has the address before the card lets go of it");
        let inside = said.iter().position(|s| s == "ip link set dev eno1 master vmbr0").unwrap();
        let out = said.iter().position(|s| s == "ip route replace default via 10.0.0.1 dev vmbr0").unwrap();
        assert_eq!(out - inside, 3, "nothing slow between the card going in and the way out being back");
        assert_eq!(said.last().unwrap(), "bridge vlan add dev eno1 vid 2-4094");
        let undo: Vec<String> = plan.undo.iter().map(|s| s.join(" ")).collect();
        assert_eq!(undo.first().unwrap(), "ip link set dev eno1 nomaster");
        assert!(undo.contains(&"ip addr add 10.0.0.11/24 brd + dev eno1".to_string()));
        assert!(undo.contains(&"ip route replace default via 10.0.0.1 dev eno1".to_string()));
        assert_eq!(undo.last().unwrap(), "ip link del dev vmbr0");
    }

    #[test]
    fn the_file_keeps_everything_else_as_it_was() {
        let plan = plan(&node(), &installed(), None, "vmbr0").unwrap();
        assert_eq!(
            plan.written,
            "auto lo\niface lo inet loopback\n\nauto eno1\niface eno1 inet manual\n\nauto vmbr0\niface vmbr0 inet static\n    address 10.0.0.11/24\n    gateway 10.0.0.1\n    bridge_ports eno1\n    bridge_stp off\n    bridge_fd 0\n    bridge_hw 52:54:00:aa:bb:01\n    bridge_vlan_aware yes\n    up bridge vlan add dev eno1 vid 2-4094\n\n# the second card\nauto eno2\niface eno2 inet manual\n"
        );
    }

    #[test]
    fn a_node_that_is_not_as_installed_gets_no_plan() {
        let why = |found: Found, wiring: Wiring, card: Option<&str>| plan(&wiring, &found, card, "vmbr0").unwrap_err();
        assert!(why(Found { netplan: true, ..installed() }, node(), None).contains("netplan"));
        assert!(why(Found { interfaces: None, file: "/etc/network/interfaces".into(), ..Default::default() }, node(), None).contains("has no /etc/network/interfaces"));
        assert!(why(Found { interfaces: Some(AS_INSTALLED.replace("inet static", "inet dhcp")), ..installed() }, node(), None).contains("by dhcp"));
        assert!(why(Found { interfaces: Some(AS_INSTALLED.replace("    gateway 10.0.0.1\n", "    gateway 10.0.0.1\n    post-up /root/mine.sh\n")), ..installed() }, node(), None).contains("post-up /root/mine.sh"));
        assert!(why(Found { interfaces: Some(AS_INSTALLED.replace("10.0.0.11/24", "10.0.0.99/24")), ..installed() }, node(), None).contains("disagree"));
        assert!(why(Found { interfaces: Some(format!("{AS_INSTALLED}iface eno1 inet6 auto\n")), ..installed() }, node(), None).contains("inet6"));
        assert!(why(Found { other_routes: vec!["192.168.7.0/24 via 10.0.0.2".into()], ..installed() }, node(), None).contains("192.168.7.0/24"));
        assert!(why(installed(), node(), Some("eno2")).contains("holds no address"));
        assert!(why(installed(), node(), Some("eno9")).contains("no card called eno9"));
        let mut has = node();
        has.bridge = Some("vmbr0".into());
        assert!(why(installed(), has, None).contains("already"));
        let mut down = node();
        down.links[0].carrier = false;
        assert!(why(installed(), down, None).contains("no link"));
    }

    #[test]
    fn only_routes_the_plan_does_not_put_back_stand_in_the_way() {
        let told = r#"[{"dst":"default","gateway":"10.0.0.1","dev":"eno1","protocol":"static"},{"dst":"10.0.0.0/24","dev":"eno1","protocol":"kernel","scope":"link"},{"dst":"192.168.7.0/24","gateway":"10.0.0.2","dev":"eno1","protocol":"static"}]"#;
        assert_eq!(other_routes_in(told), vec!["192.168.7.0/24 via 10.0.0.2".to_string()]);
    }

    fn a_change(dir: &std::path::Path, steps: &[&str], wait_secs: u64) -> (String, String) {
        let file = dir.join("interfaces").to_string_lossy().into_owned();
        std::fs::write(&file, "as it was\n").unwrap();
        let sh = |line: &str| vec!["sh".to_string(), "-c".to_string(), line.to_string()];
        let plan = Plan {
            bridge: "vmbr0".into(),
            card: "eno1".into(),
            addresses: vec![],
            gateway: None,
            steps: steps.iter().map(|s| sh(s)).collect(),
            undo: vec![sh("false"), sh(&format!("echo undone >> {}/did", dir.display()))],
            file: file.clone(),
            written: "as it will be\n".into(),
            wait_secs,
        };
        let change = Change { id: "t1".into(), plan, asked_at: now(), delay_ms: 0 };
        let at = dir.to_string_lossy().into_owned();
        std::fs::write(format!("{at}/change.json"), serde_json::to_string(&change).unwrap()).unwrap();
        (at, file)
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-rewire-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_guard_undoes_what_nobody_confirms() {
        let dir = temp("nobody");
        let did = format!("echo done >> {}/did", dir.display());
        let (at, file) = a_change(&dir, &[&did], 1);
        assert_eq!(guard(&at), 0);
        let state: State = read(&at, "state.json").unwrap();
        assert_eq!(state.state, "back");
        assert!(state.why.unwrap().contains("nobody confirmed"));
        assert_eq!(std::fs::read_to_string(dir.join("did")).unwrap(), "done\nundone\n");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "as it was\n", "the file is only written when the change is kept");
    }

    #[test]
    fn the_guard_keeps_what_is_confirmed_and_only_then_writes_the_file() {
        let dir = temp("kept");
        let (at, file) = a_change(&dir, &["true"], 30);
        std::fs::write(dir.join("keep"), "").unwrap();
        assert_eq!(guard(&at), 0);
        assert_eq!(read::<State>(&at, "state.json").unwrap().state, "kept");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "as it will be\n");
        assert_eq!(std::fs::read_to_string(format!("{file}.before-caimanos")).unwrap(), "as it was\n");
        assert!(!dir.join("did").exists(), "nothing is undone");
    }

    #[test]
    fn the_guard_undoes_at_once_when_asked_or_when_an_order_fails() {
        let dir = temp("asked");
        let (at, file) = a_change(&dir, &["true"], 30);
        std::fs::write(dir.join("back"), "").unwrap();
        let _ = std::fs::remove_file(dir.join("back"));
        // Asked while it waits: the file appears from another thread.
        let later = dir.join("back");
        let teller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            std::fs::write(later, "").unwrap();
        });
        assert_eq!(guard(&at), 0);
        teller.join().unwrap();
        assert_eq!(read::<State>(&at, "state.json").unwrap().state, "back");
        assert_eq!(std::fs::read_to_string(dir.join("did")).unwrap(), "undone\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "as it was\n");

        let dir = temp("fails");
        let (at, file) = a_change(&dir, &["true", "echo no >&2; exit 3", "echo never >> /dev/null"], 30);
        assert_eq!(guard(&at), 1);
        let state: State = read(&at, "state.json").unwrap();
        assert_eq!(state.state, "failed");
        assert!(state.why.unwrap().contains("said: no"));
        assert_eq!(std::fs::read_to_string(dir.join("did")).unwrap(), "undone\n");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "as it was\n");
    }
}
