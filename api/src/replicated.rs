//! Replicated stores: the nodes' own disks, a volume kept on two or three
//! of them at once.
//!
//! A replicated store is entered in the record, `repl/store/<id>`. Each
//! node that takes part gives it one disk, `repl/pool/<store>/<node>`: a
//! volume group `caimanr-<store>` with one thin pool, made by that node.
//!
//! A volume of the store is a DRBD 9 resource of its own, `caiman-<volume
//! id>`, on a thin logical volume of each node that keeps a copy, with its
//! DRBD metadata on a small logical volume beside it, so that the copy is
//! the whole disk and nothing else. With two copies a third node takes
//! part with no disk, to break the tie. Which nodes, and the number that
//! gives the resource its device and its port, are in the record:
//! `repl/vol/<volume id>`.
//!
//! Only the side that sees most of a volume's nodes may write to it: DRBD
//! holds to that (`quorum majority`), volume by volume, and answers a
//! write with an error where it cannot be kept (`on-no-quorum io-error`).
//! A copy flushes its disk as DRBD asks it to, always.
//!
//! Every node of a volume keeps its resource up whether or not a machine
//! uses the volume, so that the copies stay the same: [`run`] sees to it,
//! and again each time the node starts. The node whose machine opens the
//! device becomes its writer by opening it, and stops being so when the
//! monitor ends (DRBD's `auto-promote`).
//!
//! When a node is lost its machines are started on another node that
//! keeps a copy, and a node that was cut off joins the others again by
//! itself: see "when a node is lost", below.
//!
//! Not here yet: carrying a running machine, making a lost copy again on
//! another node.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::node::SECRET_HEADER;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::registry::{self, Refusal};
use crate::volumes::book::Book;
use crate::volumes::{Kind, Volume};

const STORE: &str = "repl/store/";
const POOL: &str = "repl/pool/";
const VOL: &str = "repl/vol/";
/// Volumes being removed: what each node still has to take down.
const GONE: &str = "repl/gone/";
/// The last number given to a volume.
const NEXT: &str = "repl/next";
/// The device of volume number n is `/dev/drbd<FIRST_MINOR + n>`, and its
/// nodes speak to each other on port `FIRST_PORT + n`.
const FIRST_MINOR: u32 = 1000;
const FIRST_PORT: u32 = 7900;
const MOST_VOLUMES: u32 = 20_000;
/// How many nodes a volume's metadata has room for, so that a copy can be
/// added or moved later without making it again.
/// How soon a node that went silent is given up on, in DRBD's own
/// settings (tenths of a second, but for `ping-int` and `connect-int`,
/// in seconds). DRBD as it comes waits 6 s for an answer and looks at an
/// idle node every 10 s: in the lab a machine's writes stood still for
/// 7 to 11 s when the other copy vanished. With these a node that does
/// not answer for 2 s is asked whether it is there and given 1 s to say
/// so, and an idle one is looked at every 3 s.
const NET: &str = "timeout 20; ping-int 3; ping-timeout 10; connect-int 5;";
const PEERS: &str = "--max-peers=7";

/// One replicated store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Store {
    /// `rs-1a2b3c4d`.
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
}

/// The disk a node gave a store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub store: String,
    /// The member, by its number.
    pub node: String,
    pub device: String,
    /// The size of its thin pool.
    pub bytes: u64,
}

/// One node of a volume. Its place in the list is its number in DRBD,
/// which never changes while the volume lives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    pub node: String,
    /// Keeps a copy. False for the node that only breaks the tie.
    pub copy: bool,
    /// The address the other nodes of the volume reach it at.
    pub ip: String,
}

/// Where a volume is, as the record keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Layout {
    pub volume: String,
    pub store: String,
    pub number: u32,
    pub bytes: u64,
    pub places: Vec<Place>,
    /// Made whole: its copies were the same once. False while it is made.
    pub ready: bool,
    /// Of a volume being removed: the nodes that still hold part of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
    /// When its making began.
    #[serde(default)]
    pub began_at: Option<DateTime<Utc>>,
}

impl Layout {
    pub fn device(&self) -> String {
        format!("/dev/drbd{}", FIRST_MINOR + self.number)
    }

    fn place_of(&self, node: u64) -> Option<(usize, &Place)> {
        let node = node.to_string();
        self.places.iter().enumerate().find(|(_, p)| p.node == node)
    }
}

fn vg(store: &str) -> String {
    format!("caimanr-{store}")
}

fn resource(volume: &str) -> String {
    format!("caiman-{volume}")
}

fn conf_dir() -> PathBuf {
    std::env::var_os("CAIMAN_DRBD_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/etc/drbd.d"))
}

fn conf_of(volume: &str) -> PathBuf {
    conf_dir().join(format!("{}.res", resource(volume)))
}

/// The size of the logical volume that keeps a copy's DRBD metadata: its
/// log, and for each of seven other nodes one bit for every 4 KiB of the
/// volume, with room to spare. A whole number of 4 MiB.
pub fn metadata_bytes(bytes: u64) -> u64 {
    let gib = bytes.div_ceil(1 << 30);
    let needed = (8 << 20) + gib * (256 << 10);
    needed.div_ceil(4 << 20) * (4 << 20)
}

/// What DRBD is told of a volume on the node `me`, whose name is `host`.
/// DRBD knows which section is its own by the node's name; the others are
/// named after their member.
pub fn config_of(layout: &Layout, me: u64, host: &str) -> String {
    let me = me.to_string();
    let name = |p: &Place| if p.node == me { host.to_string() } else { format!("caiman-member-{}", p.node) };
    let (minor, port) = (FIRST_MINOR + layout.number, FIRST_PORT + layout.number);
    let group = vg(&layout.store);
    let mut text = format!(
        "# Written by Caimanos for the volume {}. Changes made here are lost.\nresource {} {{\n  options {{ quorum majority; on-no-quorum io-error; }}\n  net {{ protocol C; {NET} }}\n",
        layout.volume,
        resource(&layout.volume)
    );
    for (at, place) in layout.places.iter().enumerate() {
        let disk = match place.copy {
            true => format!("disk /dev/{group}/{v}; meta-disk /dev/{group}/{v}-md;", v = layout.volume),
            false => "disk none;".to_string(),
        };
        text.push_str(&format!("  on {} {{ node-id {at}; address {}:{port}; device /dev/drbd{minor} minor {minor}; {disk} }}\n", name(place), place.ip));
    }
    let hosts: Vec<String> = layout.places.iter().map(name).collect();
    text.push_str(&format!("  connection-mesh {{ hosts {}; }}\n}}\n", hosts.join(" ")));
    text
}

/// Which nodes a new volume of `bytes` goes to: its copies on the nodes
/// with a disk in the store that have the most left to promise, and, with
/// two copies, another member to break the tie. `pools` is each node with
/// a disk and what it has left; `members` is every member, in order.
///
/// `first` is a node that must keep a copy, and be the first of them: the
/// one a machine is being made on, which fills the volume and starts it.
pub fn chosen(pools: &[(String, u64)], members: &[String], bytes: u64, copies: usize, first: Option<&str>) -> std::result::Result<Vec<(String, bool)>, String> {
    let mut with_room: Vec<&(String, u64)> = pools.iter().filter(|(node, left)| members.contains(node) && *left >= bytes).collect();
    with_room.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if let Some(first) = first {
        if !pools.iter().any(|(node, _)| node == first) {
            return Err("this node has given the store no disk, and a machine is made on a node that keeps a copy of it (see: caimanos store pool add, or name such a node with --node)".to_string());
        }
        if !with_room.iter().any(|(node, _)| node == first) {
            return Err(format!("this node has less than {} GiB left to promise in the store", (bytes >> 30) + 1));
        }
        with_room.sort_by_key(|(node, _)| node != first);
    }
    if with_room.len() < copies {
        let has_disk = pools.iter().filter(|(node, _)| members.contains(node)).count();
        return Err(match has_disk < copies {
            true => format!("{copies} copies need {copies} nodes with a disk in the store, and {has_disk} have one (see: caimanos store pool add)"),
            false => format!("{copies} copies of {} GiB need that much left to promise on {copies} nodes of the store, and only {} have it", bytes >> 30, with_room.len()),
        });
    }
    let mut places: Vec<(String, bool)> = with_room.iter().take(copies).map(|(node, _)| (node.clone(), true)).collect();
    if copies == 2 {
        match members.iter().find(|m| !places.iter().any(|(node, _)| node == *m)) {
            Some(third) => places.push((third.clone(), false)),
            None => return Err("two copies need a third node to break the tie between them, and the cluster has two".to_string()),
        }
    }
    Ok(places)
}

// ---- what is asked of the node -----------------------------------------------------

/// One command at a time on a node. DRBD's own commands are not to be
/// trusted with each other's company: seen in the lab, a `drbdsetup down`
/// that never came back from the kernel on a node where the round and a
/// request were taking the same resource down, with a status being read
/// every two seconds.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn tool(program: &str, args: &[&str], limit: u64) -> std::result::Result<String, String> {
    // A DRBD command that is held inside the kernel holds what it was
    // working on. Nothing more is asked of DRBD on this node until it is
    // gone, which takes restarting the node: more commands would only
    // pile up behind it.
    if program.starts_with("drbd") {
        if let Some((pid, command)) = crate::san::stuck("drbd").into_iter().next() {
            return Err(format!("an earlier DRBD command on this node never returned ({command}, process {pid}): nothing is asked of DRBD here until the node is restarted"));
        }
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let answer = crate::san::run_for(program, args, Duration::from_secs(limit));
    if program.starts_with("drbd") {
        if let Some((pid, command)) = crate::san::stuck("drbd").into_iter().next() {
            static SAID: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
            if SAID.lock().unwrap().insert(pid) {
                tracing::error!("replicated: {command} (process {pid}) did not return and cannot be killed: it is held inside the kernel");
                note(
                    Level::Error,
                    None,
                    format!("A DRBD command on this node did not return and cannot be killed ({command}, process {pid}): it is held inside the kernel. This node takes no further part in looking after replicated volumes until it is restarted. Machines that run here go on running; move them and restart the node."),
                );
            }
        }
    }
    answer
}


/// The version of the DRBD this node runs, if it is one that replicates
/// among several nodes; or why this node cannot take part.
pub fn drbd_here() -> std::result::Result<String, String> {
    let read = || std::fs::read_to_string("/sys/module/drbd/version").map(|v| v.trim().to_string()).ok();
    let version = match read() {
        Some(version) => version,
        None => {
            // The module that comes with Linux is DRBD 8, which cannot do
            // this: it is not loaded, so that a DRBD 9 installed later is.
            let would = tool("modinfo", &["-F", "version", "drbd"], 20).map(|v| v.trim().to_string()).map_err(|_| "the DRBD kernel module is not on this node".to_string())?;
            if !would.starts_with("9.") {
                return Err(format!("the DRBD kernel module of this node is {would}, and replicated stores need DRBD 9"));
            }
            tool("modprobe", &["drbd"], 20).map_err(|why| format!("the DRBD kernel module could not be loaded: {why}"))?;
            let _ = tool("modprobe", &["drbd_transport_tcp"], 20);
            read().ok_or("the DRBD kernel module was loaded and does not say its version")?
        }
    };
    if !version.starts_with("9.") {
        return Err(format!("this node's DRBD is {version}, and replicated stores need DRBD 9"));
    }
    tool("drbdadm", &["--version"], 20).map_err(|why| format!("the DRBD tools are not on this node: {why}"))?;
    Ok(version)
}

fn pool_bytes(store: &str) -> Option<u64> {
    let out = tool("lvs", &["--noheadings", "--units", "b", "--nosuffix", "-o", "lv_size", &format!("{}/pool", vg(store))], 30).ok()?;
    out.trim().parse().ok()
}

fn has_volume(store: &str, lv: &str) -> bool {
    tool("lvs", &["--noheadings", "-o", "lv_name", &format!("{}/{lv}", vg(store))], 30).is_ok()
}

/// Make a store's volume group and thin pool on a disk of this node.
fn pool_made(store: &str, device: &str, erase: bool) -> std::result::Result<u64, String> {
    drbd_here()?;
    if tool("vgs", &[&vg(store)], 30).is_ok() {
        return Err("this node has given the store a disk already".to_string());
    }
    let real = crate::disks::usable_device(device).map_err(|e| format!("{e:#}"))?;
    let real = real.to_string_lossy().into_owned();
    // What a disk holds is said by blkid: nothing, when it finds nothing.
    let holds = tool("blkid", &["-p", "-o", "value", "-s", "TYPE", &real], 30).map(|t| t.trim().to_string()).unwrap_or_default();
    if !holds.is_empty() && !erase {
        return Err(format!("{device} holds something ({holds}): give another disk, or say that what it holds may be destroyed"));
    }
    if !holds.is_empty() {
        tool("wipefs", &["-a", &real], 60).map_err(|why| format!("what {device} held could not be wiped: {why}"))?;
    }
    tool("pvcreate", &["-ff", "-y", &real], 60).map_err(|why| format!("{device} could not be made a physical volume: {why}"))?;
    let made = tool("vgcreate", &[&vg(store), &real], 60).and_then(|_| tool("lvcreate", &["-y", "-l", "95%FREE", "--thinpool", "pool", &vg(store)], 120));
    if let Err(why) = made {
        let _ = tool("vgremove", &["-f", &vg(store)], 60);
        let _ = tool("pvremove", &["-ff", "-y", &real], 60);
        return Err(format!("the thin pool could not be made on {device}: {why}"));
    }
    pool_bytes(store).ok_or_else(|| "the thin pool was made and its size cannot be read".to_string())
}

fn pool_unmade(store: &str, device: &str) -> std::result::Result<(), String> {
    if tool("vgs", &[&vg(store)], 30).is_err() {
        return Ok(());
    }
    let volumes = tool("lvs", &["--noheadings", "-o", "lv_name", &vg(store)], 30)?;
    if let Some(one) = volumes.split_whitespace().find(|name| *name != "pool" && !name.starts_with('[')) {
        return Err(format!("the volume group still holds {one}"));
    }
    tool("vgremove", &["-f", &vg(store)], 120)?;
    if let Ok(real) = std::fs::canonicalize(device) {
        let _ = tool("pvremove", &["-ff", "-y", &real.to_string_lossy()], 60);
    }
    Ok(())
}

/// How DRBD says a resource stands here, or None when it is not up.
fn status_here(volume: &str) -> Option<Value> {
    let out = tool("drbdsetup", &["status", &resource(volume), "--json"], 20).ok()?;
    serde_json::from_str::<Value>(&out).ok()?.as_array()?.first().cloned()
}

fn host() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "localhost".into())
}

/// DRBD's tools, as packaged, ask to count this node at their maker's
/// site when a volume's metadata is first written. Nothing of a node goes
/// out unasked: the setting is turned off before they are used.
fn no_phoning() -> std::result::Result<(), String> {
    let path = conf_dir().join("global_common.conf");
    let had = std::fs::read_to_string(&path).unwrap_or_default();
    let said_no = had.lines().map(str::trim).any(|l| !l.starts_with('#') && l.replace(' ', "").starts_with("usage-countno"));
    if said_no {
        return Ok(());
    }
    if !had.is_empty() {
        let _ = std::fs::write(conf_dir().join("global_common.conf.before-caiman"), &had);
    }
    std::fs::create_dir_all(conf_dir())
        .and_then(|()| std::fs::write(&path, "# Written by Caimanos.\nglobal { usage-count no; udev-always-use-vnr; }\ncommon { }\n"))
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

fn written(layout: &Layout, me: u64) -> std::result::Result<bool, String> {
    let (path, text) = (conf_of(&layout.volume), config_of(layout, me, &host()));
    if std::fs::read_to_string(&path).is_ok_and(|had| had == text) {
        return Ok(false);
    }
    let fresh = path.with_extension("res.new");
    std::fs::create_dir_all(conf_dir()).and_then(|()| std::fs::write(&fresh, &text)).and_then(|()| std::fs::rename(&fresh, &path)).map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(true)
}

/// Make this node's part of a new volume and bring it up: its logical
/// volumes if it keeps a copy, what DRBD is told, the metadata.
fn prepared(layout: &Layout, me: u64) -> std::result::Result<(), String> {
    drbd_here()?;
    no_phoning()?;
    let Some((_, place)) = layout.place_of(me) else { return Err("this node is not one of the volume's".to_string()) };
    let name = resource(&layout.volume);
    if place.copy {
        let (group, lv) = (vg(&layout.store), layout.volume.as_str());
        if pool_bytes(&layout.store).is_none() {
            return Err("this node has given the store no disk".to_string());
        }
        for (lv, bytes) in [(lv.to_string(), layout.bytes), (format!("{lv}-md"), metadata_bytes(layout.bytes))] {
            if !has_volume(&layout.store, &lv) {
                tool("lvcreate", &["-y", "-V", &format!("{bytes}b"), "--thin", "-n", &lv, &format!("{group}/pool")], 120).map_err(|why| format!("the logical volume {lv} could not be made: {why}"))?;
            }
        }
    }
    written(layout, me)?;
    if place.copy {
        tool("drbdadm", &["create-md", "--force", PEERS, &name], 120).map_err(|why| format!("the volume's metadata could not be written: {why}"))?;
    }
    if status_here(&layout.volume).is_none() {
        tool("drbdadm", &["up", &name], 120).map_err(|why| format!("DRBD could not bring the volume up: {why}"))?;
    }
    linked(layout)
}

/// The copies of a new volume hold the same, nothing: say so, once every
/// node of it sees the others, so that none is copied whole to another.
fn begun(layout: &Layout, me: u64) -> std::result::Result<(), String> {
    let name = resource(&layout.volume);
    let others = layout.places.len() - 1;
    let began = Instant::now();
    loop {
        let seen = status_here(&layout.volume).map(|s| s["connections"].as_array().into_iter().flatten().filter(|c| c["connection-state"] == "Connected").count()).unwrap_or(0);
        if seen >= others {
            break;
        }
        if began.elapsed() > Duration::from_secs(60) {
            return Err(format!("after a minute this node sees {seen} of the volume's {others} other nodes: its port, {}, may be closed between them", FIRST_PORT + layout.number));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    tool("drbdadm", &["new-current-uuid", "--clear-bitmap", &format!("{name}/0")], 60).map_err(|why| format!("the copies could not be said to be the same: {why}"))?;
    let began = Instant::now();
    loop {
        let stands = described(layout, me, status_here(&layout.volume).as_ref());
        if stands.iter().all(|p| p["state"] == "up to date" || p["state"] == "breaks the tie") {
            return Ok(());
        }
        if began.elapsed() > Duration::from_secs(60) {
            return Err(format!("the copies did not come to be the same: {}", json!(stands)));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Take down this node's part of a volume, and delete its copy.
fn dropped(volume: &str, store: &str) -> std::result::Result<(), String> {
    // The round and a request from the node that deletes the volume both
    // come here: one after the other, never the two at once.
    static DROPPING: Mutex<()> = Mutex::new(());
    let _one = DROPPING.lock().unwrap_or_else(|e| e.into_inner());
    if status_here(volume).is_some() {
        tool("drbdsetup", &["down", &resource(volume)], 60).map_err(|why| format!("DRBD could not take the volume down (is it open?): {why}"))?;
    }
    for lv in [volume.to_string(), format!("{volume}-md")] {
        if has_volume(store, &lv) {
            tool("lvremove", &["-f", &format!("{}/{lv}", vg(store))], 120).map_err(|why| format!("the logical volume {lv} could not be removed: {why}"))?;
        }
    }
    let _ = std::fs::remove_file(conf_of(volume));
    let _ = std::fs::remove_file(PathBuf::from(LINKS).join(store).join(volume));
    Ok(())
}

/// Each node of a volume as the node `me` sees it, from what DRBD said
/// there (`status`, None when the resource is not up there).
pub fn described(layout: &Layout, me: u64, status: Option<&Value>) -> Vec<Value> {
    let mine = layout.place_of(me).map(|(at, _)| at);
    layout
        .places
        .iter()
        .enumerate()
        .map(|(at, place)| {
            let (state, detail) = match status {
                None => ("unknown".to_string(), None),
                Some(status) if Some(at) == mine => {
                    let disk = status["devices"][0]["disk-state"].as_str().unwrap_or("?");
                    (said(place.copy, disk, None), Some(json!({ "writer": status["role"] == "Primary", "majority": status["devices"][0]["quorum"] })))
                }
                Some(status) => match status["connections"].as_array().into_iter().flatten().find(|c| c["peer-node-id"] == json!(at)) {
                    None => ("unknown".to_string(), None),
                    Some(c) if c["connection-state"] != "Connected" => ("missing".to_string(), Some(json!({ "connection": c["connection-state"] }))),
                    Some(c) => {
                        let peer = &c["peer_devices"][0];
                        (said(place.copy, peer["peer-disk-state"].as_str().unwrap_or("?"), peer["percent-in-sync"].as_f64()), Some(json!({ "writer": c["peer-role"] == "Primary" })))
                    }
                },
            };
            let mut shown = json!({ "nodeId": place.node, "copy": place.copy, "state": state });
            if let Some(Value::Object(detail)) = detail {
                for (key, value) in detail {
                    shown[key] = value;
                }
            }
            shown
        })
        .collect()
}

/// A disk's state in DRBD's words, as a person is told it.
fn said(copy: bool, disk: &str, in_sync: Option<f64>) -> String {
    match (copy, disk) {
        (false, "Diskless") => "breaks the tie".to_string(),
        (true, "UpToDate") => "up to date".to_string(),
        (true, "Inconsistent") => match in_sync {
            Some(pct) => format!("catching up, {pct:.0} %"),
            None => "catching up".to_string(),
        },
        (true, "Outdated") => "behind".to_string(),
        (true, "Diskless") => "its copy is gone".to_string(),
        (_, other) => other.to_string(),
    }
}

// ---- the record ----------------------------------------------------------------------

fn parsed<T: serde::de::DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

pub async fn stores(cluster: &Cluster) -> Vec<Store> {
    let mut all: Vec<Store> = cluster.list(STORE).await.iter().filter_map(|(_, v)| parsed(v)).collect();
    all.sort_by(|a: &Store, b| a.name.cmp(&b.name));
    all
}

/// The store a person means, by its id or its name.
pub async fn store_called(cluster: &Cluster, asked: &str) -> Option<Store> {
    stores(cluster).await.into_iter().find(|s| s.id == asked || s.name == asked)
}

async fn pools(cluster: &Cluster, store: &str) -> Vec<Pool> {
    cluster.list(&format!("{POOL}{store}/")).await.iter().filter_map(|(_, v)| parsed(v)).collect()
}

pub async fn layout(cluster: &Cluster, volume: &str) -> Option<Layout> {
    cluster.get(&format!("{VOL}{volume}")).await.as_ref().and_then(parsed)
}

async fn layouts(cluster: &Cluster) -> Vec<Layout> {
    cluster.list(VOL).await.iter().filter_map(|(_, v)| parsed(v)).collect()
}

/// What is promised of each node's disk in a store: the whole size of
/// every copy it keeps, and its metadata.
async fn promised(cluster: &Cluster, store: &str) -> BTreeMap<String, u64> {
    let mut promised = BTreeMap::new();
    for layout in layouts(cluster).await.into_iter().filter(|l| l.store == store) {
        for place in layout.places.iter().filter(|p| p.copy) {
            *promised.entry(place.node.clone()).or_insert(0) += layout.bytes + metadata_bytes(layout.bytes);
        }
    }
    promised
}

async fn swap(cluster: &Cluster, key: String, expect: Option<Value>, value: Option<Value>) -> Result<bool> {
    Ok(cluster.write(Command::Swap { key, expect, value }).await?.applied)
}

/// The next number no volume has had.
async fn next_number(cluster: &Cluster) -> Result<u32> {
    for _ in 0..20 {
        let had = cluster.get(NEXT).await;
        let next = had.as_ref().and_then(Value::as_u64).unwrap_or(0) as u32 + 1;
        if next > MOST_VOLUMES {
            return Err(Refusal::NotNow(format!("this cluster has made {MOST_VOLUMES} replicated volumes, and their numbers are not given again yet")).into());
        }
        if swap(cluster, NEXT.to_string(), had, Some(json!(next))).await? {
            return Ok(next);
        }
    }
    Err(Refusal::NotNow("the record kept changing; try again".into()).into())
}

// ---- between members -------------------------------------------------------------------

async fn off<T: Send + 'static>(work: impl FnOnce() -> std::result::Result<T, String> + Send + 'static) -> std::result::Result<T, String> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| Err(format!("the work ended badly: {e}")))
}

/// Ask another member, and give what it answered or why it did not.
async fn ask(addr: &str, method: reqwest::Method, path: &str, body: Option<Value>, secs: u64) -> std::result::Result<Value, String> {
    let (http, addr) = crate::cluster::to(addr).await;
    let mut request = http
        .request(method, format!("{addr}{path}"))
        .header(SECRET_HEADER, crate::cluster::secret())
        .header(crate::events::ASKED_BY_HEADER, crate::events::asking().unwrap_or_default())
        .timeout(Duration::from_secs(secs));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let answer = request.send().await.map_err(|_| "it does not answer".to_string())?;
    let status = answer.status();
    let said: Value = answer.json().await.unwrap_or(Value::Null);
    match status.is_success() {
        true => Ok(said),
        false => Err(said["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("it answered {status}"))),
    }
}

fn addr_of(cluster: &Cluster, node: &str) -> Option<String> {
    cluster.status().members.into_iter().find(|m| m.id.to_string() == node).map(|m| m.addr)
}

/// The address the nodes of a volume reach a member at.
fn ip_of(addr: &str) -> Option<String> {
    use std::net::ToSocketAddrs;
    let host = registry::host_of(addr);
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Some(host);
    }
    (host.as_str(), 0).to_socket_addrs().ok()?.next().map(|a| a.ip().to_string())
}

/// Have a node of a volume do its part: this one here, another by asking.
async fn at_node(cluster: &Cluster, node: &str, what: &str, layout: &Layout) -> std::result::Result<(), String> {
    if node == cluster.id().to_string() {
        let (layout, me, what) = (layout.clone(), cluster.id(), what.to_string());
        return off(move || match what.as_str() {
            "prepare" => prepared(&layout, me),
            "begin" => begun(&layout, me),
            _ => dropped(&layout.volume, &layout.store),
        })
        .await;
    }
    let Some(addr) = addr_of(cluster, node) else { return Err("it is no longer in the cluster".to_string()) };
    ask(&addr, reqwest::Method::POST, &format!("/cluster/replicated/{what}"), serde_json::to_value(layout).ok(), 300).await.map(|_| ())
}

#[derive(Deserialize)]
pub struct Part {
    part: String,
}

/// `POST /cluster/replicated/:part`: this node's part of a volume, asked
/// by the member that is making or removing it.
pub async fn part_for_peers(headers: HeaderMap, Path(Part { part }): Path<Part>, Json(layout): Json<Layout>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(cluster) = crate::cluster::current().await else { return not_now("this node is in no cluster") };
    let me = cluster.id();
    let done = {
        let layout = layout.clone();
        off(move || match part.as_str() {
            "prepare" => prepared(&layout, me),
            "begin" => begun(&layout, me),
            "drop" => dropped(&layout.volume, &layout.store),
            other => match (other.strip_prefix("both:"), other.strip_prefix("one:")) {
                (Some(with), _) => to_both(&layout, me, with, true),
                (_, Some(with)) => to_both(&layout, me, with, false),
                _ => Err(format!("there is no part called {other}")),
            },
        })
        .await
    };
    match done {
        Ok(()) => Json(json!({})).into_response(),
        Err(why) => not_now(why),
    }
}

/// `GET /cluster/replicated/here`: whether this node can take part, and
/// how the volumes it has stand.
pub async fn here_for_peers(headers: HeaderMap) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(here().await).into_response()
}

async fn here() -> Value {
    off(|| {
        Ok(match drbd_here() {
            Ok(version) => json!({ "drbd": version }),
            Err(why) => json!({ "drbd": null, "reason": why }),
        })
    })
    .await
    .unwrap_or_else(|why| json!({ "drbd": null, "reason": why }))
}

/// `GET /cluster/replicated/volumes/:id`: how a volume stands as this
/// node's DRBD sees it.
pub async fn volume_for_peers(headers: HeaderMap, Path(volume): Path<String>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let status = off(move || Ok(status_here(&volume))).await.ok().flatten();
    Json(json!({ "status": status })).into_response()
}

// ---- answers ---------------------------------------------------------------------------

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn invalid(why: impl Into<String>) -> Response {
    refused(Refusal::Invalid(why.into()).into())
}

fn not_now(why: impl Into<String>) -> Response {
    refused(Refusal::NotNow(why.into()).into())
}

fn no_store(asked: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": format!("there is no replicated store {asked}") }))).into_response()
}

// ---- stores and the disks nodes give them ----------------------------------------------

async fn shown(cluster: &Cluster, store: &Store) -> Value {
    let given = pools(cluster, &store.id).await;
    let promised = promised(cluster, &store.id).await;
    let mut nodes = Vec::new();
    for member in cluster.status().members {
        let id = member.id.to_string();
        let pool = given.iter().find(|p| p.node == id);
        let can = if member.id == cluster.id() { Ok(here().await) } else { ask(&member.addr, reqwest::Method::GET, "/cluster/replicated/here", None, 4).await };
        let (drbd, reason) = match can {
            Ok(said) => (said["drbd"].clone(), said["reason"].clone()),
            Err(why) => (Value::Null, json!(why)),
        };
        nodes.push(json!({
            "node": registry::node_name(cluster, member.id).await,
            "nodeId": id,
            "device": pool.map(|p| p.device.clone()),
            "bytes": pool.map(|p| p.bytes),
            "promisedBytes": pool.map(|_| promised.get(&id).copied().unwrap_or(0)),
            "drbd": drbd,
            "reason": reason,
        }));
    }
    let volumes = layouts(cluster).await.into_iter().filter(|l| l.store == store.id).count();
    json!({ "id": store.id, "name": store.name, "protocol": "replicated", "createdAt": store.created_at, "nodes": nodes, "volumes": volumes })
}

/// `GET /api/replicated/stores`
pub async fn list() -> Response {
    let Some(cluster) = crate::cluster::current().await else { return Json(json!([])).into_response() };
    let mut all = Vec::new();
    for store in stores(&cluster).await {
        all.push(shown(&cluster, &store).await);
    }
    Json(json!(all)).into_response()
}

/// `GET /api/replicated/stores/:id`
pub async fn get(Path(asked): Path<String>) -> Response {
    let Some(cluster) = crate::cluster::current().await else { return no_store(&asked) };
    match store_called(&cluster, &asked).await {
        Some(store) => Json(shown(&cluster, &store).await).into_response(),
        None => no_store(&asked),
    }
}

#[derive(Debug, Deserialize)]
pub struct AddRequest {
    pub name: String,
}

/// `POST /api/replicated/stores`: entered with no disk yet.
pub async fn add(Json(req): Json<AddRequest>) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return invalid("this node is in no cluster, and a replicated store keeps each volume on several nodes");
    };
    let name = req.name.trim().to_string();
    if let Some(why) = crate::volumes::name_refused(&name).map(|w| w.replace("a volume's name", "a store's name")) {
        return invalid(why);
    }
    if name == crate::stores::DEFAULT || crate::stores::entered(&cluster).await.iter().any(|s| s.name == name) || stores(&cluster).await.iter().any(|s| s.name == name) {
        return invalid(format!("there is a store called {name} already"));
    }
    let store = Store { id: format!("rs-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]), name, created_at: Utc::now() };
    match swap(&cluster, format!("{STORE}{}", store.id), None, serde_json::to_value(&store).ok()).await {
        Ok(true) => {}
        Ok(false) => return not_now("the store was entered by someone else meanwhile; look at the list"),
        Err(e) => return refused(e),
    }
    info!("replicated: the store {} entered as {}", store.name, store.id);
    note(Level::Info, None, format!("The replicated store {} was added. It has no disk yet: give it one on each node that is to keep copies.", store.name));
    (StatusCode::CREATED, Json(shown(&cluster, &store).await)).into_response()
}

/// `DELETE /api/replicated/stores/:id`: one that no node gives a disk to.
pub async fn remove(Path(asked): Path<String>) -> Response {
    let Some(cluster) = crate::cluster::current().await else { return no_store(&asked) };
    let Some(store) = store_called(&cluster, &asked).await else { return no_store(&asked) };
    if layouts(&cluster).await.iter().any(|l| l.store == store.id) {
        return not_now(format!("the store {} still has volumes or disks of machines: delete them first", store.name));
    }
    if let Some(pool) = pools(&cluster, &store.id).await.first() {
        return not_now(format!(
            "{} still gives the store {} a disk: take it away first (caimanos store pool remove {} --node {})",
            node_called(&cluster, &pool.node).await,
            store.name,
            store.name,
            node_called(&cluster, &pool.node).await
        ));
    }
    match swap(&cluster, format!("{STORE}{}", store.id), serde_json::to_value(&store).ok(), None).await {
        Ok(true) => {}
        Ok(false) => return not_now("the store changed meanwhile; try again"),
        Err(e) => return refused(e),
    }
    note(Level::Info, None, format!("The replicated store {} was removed.", store.name));
    StatusCode::NO_CONTENT.into_response()
}

async fn node_called(cluster: &Cluster, node: &str) -> String {
    match node.parse::<u64>() {
        Ok(id) => registry::node_name(cluster, id).await,
        Err(_) => node.to_string(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PoolRequest {
    /// The node that gives the disk, by name. This one when absent.
    #[serde(default)]
    pub node: Option<String>,
    /// The disk: a block device of that node that nothing uses.
    #[serde(default)]
    pub device: String,
    /// What the disk holds may be destroyed.
    #[serde(default)]
    pub erase: bool,
}

/// The member a request about a node's disk is for, when it is not this one.
async fn other_node(cluster: &Cluster, node: Option<&str>) -> std::result::Result<Option<String>, Response> {
    match node {
        None => Ok(None),
        Some(node) => match registry::member_called(cluster, node).await {
            Err(e) => Err(refused(e)),
            Ok((id, _)) if id == cluster.id() => Ok(None),
            Ok((_, addr)) => Ok(Some(addr)),
        },
    }
}

/// `POST /api/replicated/stores/:id/pools`: a node gives the store a disk.
pub async fn pool_add(Path(asked): Path<String>, Json(req): Json<PoolRequest>) -> Response {
    let Some(cluster) = crate::cluster::current().await else { return no_store(&asked) };
    let Some(store) = store_called(&cluster, &asked).await else { return no_store(&asked) };
    match other_node(&cluster, req.node.as_deref()).await {
        Err(answer) => return answer,
        Ok(Some(addr)) => {
            let there = PoolRequest { node: None, ..req };
            return registry::relay(&addr, reqwest::Method::POST, &format!("/cluster/replicated/stores/{}/pools", store.id), serde_json::to_value(there).ok()).await;
        }
        Ok(None) => {}
    }
    pool_add_here(&cluster, &store, req).await
}

/// `POST /cluster/replicated/stores/:id/pools`
pub async fn pool_add_for_peers(headers: HeaderMap, Path(asked): Path<String>, Json(req): Json<PoolRequest>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(cluster) = crate::cluster::current().await else { return no_store(&asked) };
    let Some(store) = store_called(&cluster, &asked).await else { return no_store(&asked) };
    pool_add_here(&cluster, &store, req).await
}

async fn pool_add_here(cluster: &Cluster, store: &Store, req: PoolRequest) -> Response {
    if !cluster.status().has_quorum {
        return refused(Refusal::NoMajority.into());
    }
    let device = req.device.trim().to_string();
    if !device.starts_with("/dev/") {
        return invalid("the disk is given by its path on the node, such as /dev/sdb");
    }
    let me = cluster.id().to_string();
    let key = format!("{POOL}{}/{me}", store.id);
    if cluster.get(&key).await.is_some() {
        return invalid(format!("this node gives the store {} a disk already", store.name));
    }
    let made = {
        let (store, device) = (store.id.clone(), device.clone());
        off(move || pool_made(&store, &device, req.erase)).await
    };
    let bytes = match made {
        Ok(bytes) => bytes,
        Err(why) => return not_now(format!("the disk was not taken: {why}")),
    };
    let pool = Pool { store: store.id.clone(), node: me, device: device.clone(), bytes };
    match swap(cluster, key, None, serde_json::to_value(&pool).ok()).await {
        Ok(true) => {}
        failed => {
            let (store, device) = (store.id.clone(), device.clone());
            let _ = off(move || pool_unmade(&store, &device)).await;
            return match failed {
                Err(e) => refused(e.context("the disk could not be written down, and was not taken")),
                _ => not_now("the record changed meanwhile; try again"),
            };
        }
    }
    let node = registry::node_name(cluster, cluster.id()).await;
    note(Level::Info, None, format!("{node} gave the replicated store {} the disk {device}: {:.1} GiB for copies.", store.name, bytes as f64 / (1u64 << 30) as f64));
    (StatusCode::CREATED, Json(shown(cluster, store).await)).into_response()
}

/// `DELETE /api/replicated/stores/:id/pools/:node`: a node takes its disk
/// back, when it keeps no copy on it.
pub async fn pool_remove(Path((asked, node)): Path<(String, String)>) -> Response {
    let Some(cluster) = crate::cluster::current().await else { return no_store(&asked) };
    let Some(store) = store_called(&cluster, &asked).await else { return no_store(&asked) };
    match other_node(&cluster, Some(&node)).await {
        Err(answer) => answer,
        Ok(Some(addr)) => registry::relay(&addr, reqwest::Method::POST, &format!("/cluster/replicated/stores/{}/pools/remove", store.id), None).await,
        Ok(None) => pool_remove_here(&cluster, &store).await,
    }
}

/// `POST /cluster/replicated/stores/:id/pools/remove`
pub async fn pool_remove_for_peers(headers: HeaderMap, Path(asked): Path<String>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(cluster) = crate::cluster::current().await else { return no_store(&asked) };
    let Some(store) = store_called(&cluster, &asked).await else { return no_store(&asked) };
    pool_remove_here(&cluster, &store).await
}

async fn pool_remove_here(cluster: &Cluster, store: &Store) -> Response {
    let me = cluster.id().to_string();
    let key = format!("{POOL}{}/{me}", store.id);
    let Some(kept) = cluster.get(&key).await else { return not_now(format!("this node gives the store {} no disk", store.name)) };
    let Some(pool) = parsed::<Pool>(&kept) else { return not_now("what the record keeps of this disk cannot be read") };
    let copies = |l: &Layout| l.store == store.id && l.places.iter().any(|p| p.copy && p.node == me);
    if let Some(one) = layouts(cluster).await.iter().find(|l| copies(l)) {
        return not_now(format!("this node keeps a copy of the volume {} on that disk: delete the store's volumes first", one.volume));
    }
    if cluster.list(GONE).await.iter().filter_map(|(_, v)| parsed::<Layout>(v)).any(|l| l.store == store.id && l.left.contains(&me)) {
        return not_now("this node is still removing a volume from that disk; try again in a moment");
    }
    let unmade = {
        let (store, device) = (store.id.clone(), pool.device.clone());
        off(move || pool_unmade(&store, &device)).await
    };
    if let Err(why) = unmade {
        return not_now(format!("the disk was not given back: {why}"));
    }
    match swap(cluster, key, Some(kept), None).await {
        Ok(true) => {}
        Ok(false) => return not_now("the record changed meanwhile; try again"),
        Err(e) => return refused(e),
    }
    let node = registry::node_name(cluster, cluster.id()).await;
    note(Level::Info, None, format!("{node} took the disk {} back from the replicated store {}.", pool.device, store.name));
    StatusCode::NO_CONTENT.into_response()
}

// ---- volumes -----------------------------------------------------------------------------

/// Make a replicated volume: choose its nodes, have each do its part, say
/// that its copies are the same, and only then write it down as a volume.
pub async fn create(cluster: &Cluster, name: String, asked_store: &str, gib: u64, copies: usize, tenant: Option<String>) -> Result<Volume> {
    if !cluster.status().has_quorum {
        return Err(Refusal::NoMajority.into());
    }
    let Some(store) = store_called(cluster, asked_store).await else {
        return Err(Refusal::Invalid(format!("there is no replicated store {asked_store} (see: caimanos store list)")).into());
    };
    if !(2..=3).contains(&copies) {
        return Err(Refusal::Invalid("a replicated volume has 2 copies, or 3".into()).into());
    }
    if gib == 0 || gib > 65_536 {
        return Err(Refusal::Invalid("a volume is 1 to 65536 GiB".into()).into());
    }
    let bytes = gib << 30;
    // One volume of a store is placed at a time, so that two do not count
    // on the same room.
    let held = crate::lvm::lock(cluster, &store.id).await?;
    let made = placed(cluster, &store, name, bytes, copies, tenant).await;
    crate::lvm::unlock(cluster, &store.id, held).await;
    made
}

/// The nodes for a new volume of `bytes` and what goes with it, `need` in
/// all, with the address each is reached at by the others.
async fn places_for(cluster: &Cluster, store: &Store, need: u64, copies: usize, first: Option<&str>) -> Result<Vec<Place>> {
    let members = cluster.status().members;
    let promised = promised(cluster, &store.id).await;
    let left: Vec<(String, u64)> = pools(cluster, &store.id).await.into_iter().map(|p| (p.node.clone(), p.bytes.saturating_sub(promised.get(&p.node).copied().unwrap_or(0)))).collect();
    let ids: Vec<String> = members.iter().map(|m| m.id.to_string()).collect();
    let chosen = chosen(&left, &ids, need, copies, first).map_err(Refusal::NotNow)?;
    let mut places = Vec::new();
    for (node, copy) in chosen {
        let addr = members.iter().find(|m| m.id.to_string() == node).map(|m| m.addr.clone()).unwrap_or_default();
        let Some(ip) = ip_of(&addr) else {
            return Err(Refusal::NotNow(format!("the address of {} cannot be worked out from {addr}", node_called(cluster, &node).await)).into());
        };
        places.push(Place { node, copy, ip });
    }
    Ok(places)
}

/// Write down a new volume on `places` and have each node do its part,
/// the first saying that the copies are the same. Gives it as the record
/// has it, not yet said to be whole; what was made of one that fails goes.
async fn laid(cluster: &Cluster, store: &Store, id: &str, bytes: u64, places: Vec<Place>) -> Result<Layout> {
    let layout = Layout { volume: id.to_string(), store: store.id.clone(), number: next_number(cluster).await?, bytes, places, ready: false, left: Vec::new(), began_at: Some(Utc::now()) };
    let key = format!("{VOL}{id}");
    if !swap(cluster, key.clone(), None, serde_json::to_value(&layout).ok()).await? {
        return Err(Refusal::NotNow("a volume with the same id was made meanwhile; try again".into()).into());
    }
    // Each node its part, then the copies said to be the same by the first.
    let mut failed = None;
    for place in &layout.places {
        if let Err(why) = at_node(cluster, &place.node, "prepare", &layout).await {
            failed = Some(format!("{}: {why}", node_called(cluster, &place.node).await));
            break;
        }
    }
    if failed.is_none() {
        if let Err(why) = at_node(cluster, &layout.places[0].node, "begin", &layout).await {
            failed = Some(format!("{}: {why}", node_called(cluster, &layout.places[0].node).await));
        }
    }
    if let Some(why) = failed {
        going(cluster, &layout).await;
        return Err(Refusal::NotNow(format!("the volume was not made. {why}")).into());
    }
    Ok(layout)
}

async fn placed(cluster: &Cluster, store: &Store, name: String, bytes: u64, copies: usize, tenant: Option<String>) -> Result<Volume> {
    let places = places_for(cluster, store, bytes + metadata_bytes(bytes), copies, None).await?;
    let id = crate::volumes::fresh_id();
    let mut layout = laid(cluster, store, &id, bytes, places).await?;
    let key = format!("{VOL}{id}");
    let before = serde_json::to_value(&layout).ok();
    layout.ready = true;
    let volume = Volume {
        id: id.clone(),
        name,
        backend: Kind::Replicated,
        node: None,
        path: layout.device(),
        bytes,
        cache: None,
        serial: id.clone(),
        attached_to: None,
        with_machine: false,
        created_at: Utc::now(),
        tenant,
    };
    let noted = match swap(cluster, key, before, serde_json::to_value(&layout).ok()).await {
        Ok(true) => Book::Cluster(cluster.clone()).swap(&id, None, Some(&volume)).await,
        Ok(false) => Ok(false),
        Err(e) => Err(e),
    };
    match noted {
        Ok(true) => Ok(volume),
        failed => {
            going(cluster, &layout).await;
            Err(match failed {
                Err(e) => e.context("the volume could not be written down, and was not made"),
                _ => Refusal::NotNow("the record changed meanwhile, and the volume was not made; try again".into()).into(),
            })
        }
    }
}

/// A volume goes: what the record keeps of where it is becomes the list of
/// nodes that still hold part of it, and each is asked to take its part
/// down now. One that does not answer does it when it next looks ([`run`]).
pub async fn going(cluster: &Cluster, layout: &Layout) {
    let mut gone = layout.clone();
    gone.left = layout.places.iter().map(|p| p.node.clone()).collect();
    if let Err(e) = cluster.write(Command::Put { key: format!("{GONE}{}", layout.volume), value: json!(gone) }).await {
        warn!("replicated: {} is going and that could not be written down: {e}", layout.volume);
    }
    let _ = cluster.write(Command::Delete { key: format!("{VOL}{}", layout.volume) }).await;
    for place in &layout.places {
        match at_node(cluster, &place.node, "drop", layout).await {
            Ok(()) => let_go(cluster, &layout.volume, &place.node).await,
            Err(why) => warn!("replicated: {} still holds its part of {}: {why}", place.node, layout.volume),
        }
    }
}

/// A node no longer holds any part of a volume that is going.
async fn let_go(cluster: &Cluster, volume: &str, node: &str) {
    let key = format!("{GONE}{volume}");
    for _ in 0..10 {
        let Some(kept) = cluster.get(&key).await else { return };
        let Some(mut gone) = parsed::<Layout>(&kept) else { return };
        gone.left.retain(|n| n != node);
        let new = (!gone.left.is_empty()).then(|| json!(gone));
        if matches!(swap(cluster, key.clone(), Some(kept), new).await, Ok(true)) {
            return;
        }
    }
}

/// Delete a volume that is attached to nothing: the caller took it out of
/// the volumes already.
pub async fn delete(cluster: &Cluster, volume: &Volume) {
    match layout(cluster, &volume.id).await {
        Some(layout) => going(cluster, &layout).await,
        None => warn!("replicated: {} is deleted and the record does not say where it was", volume.id),
    }
}

/// What a person is shown of a volume beyond what every volume has: its
/// store, and each node of it. `closely` asks DRBD how each copy stands.
pub async fn shown_of(cluster: &Cluster, volume: &Volume, closely: bool) -> Value {
    copies_of(cluster, &volume.id, closely).await
}

/// The same, of the volume a machine starts from: `volume` is its id.
pub async fn copies_of(cluster: &Cluster, volume: &str, closely: bool) -> Value {
    let Some(layout) = layout(cluster, volume).await else { return json!({}) };
    let store = stores(cluster).await.into_iter().find(|s| s.id == layout.store).map(|s| s.name).unwrap_or_else(|| layout.store.clone());
    // Each node of the volume says how it sees them all. The one believed
    // is the one that may write: a node cut off from the others would say
    // that it is they who are missing.
    let mut seen: Option<(u64, Value)> = None;
    if closely {
        for place in &layout.places {
            let Ok(id) = place.node.parse::<u64>() else { continue };
            let status = if id == cluster.id() {
                let volume = layout.volume.clone();
                off(move || Ok(status_here(&volume))).await.ok().flatten()
            } else {
                match addr_of(cluster, &place.node) {
                    Some(addr) => ask(&addr, reqwest::Method::GET, &format!("/cluster/replicated/volumes/{}", layout.volume), None, 4).await.ok().map(|v| v["status"].clone()).filter(|s| !s.is_null()),
                    None => None,
                }
            };
            let Some(status) = status else { continue };
            if seen.as_ref().is_none_or(|(_, had)| weight_of(&status) > weight_of(had)) {
                seen = Some((id, status));
            }
        }
    }
    let mut copies = match &seen {
        Some((by, status)) => described(&layout, *by, Some(status)),
        None => described(&layout, cluster.id(), None),
    };
    for copy in &mut copies {
        let name = node_called(cluster, copy["nodeId"].as_str().unwrap_or_default()).await;
        copy["node"] = json!(name);
        if !closely {
            copy.as_object_mut().map(|c| c.remove("state"));
        }
    }
    json!({ "store": layout.store, "storeName": store, "copies": copies })
}

/// How much a node's view of a volume is to be believed: most when it sees
/// most of the volume's nodes, then by how many it sees.
pub fn weight_of(status: &Value) -> (bool, usize) {
    let connected = status["connections"].as_array().into_iter().flatten().filter(|c| c["connection-state"] == "Connected").count();
    (status["devices"][0]["quorum"] == json!(true), connected)
}

/// Whether this node is one of a volume's, with its resource up: what a
/// machine here needs to be given it.
pub fn usable_here(volume: &Volume) -> Result<()> {
    drbd_here().map_err(|why| anyhow::anyhow!(why))?;
    if status_here(&volume.id).is_none() {
        anyhow::bail!("{} is kept on other nodes than this one, or its DRBD resource is not up here: a machine uses a replicated volume on one of the volume's nodes", volume.name);
    }
    std::fs::metadata(&volume.path).with_context(|| format!("the device {} of {} is not there", volume.path, volume.name))?;
    Ok(())
}

/// Before a machine starts here: each replicated volume it has is one of
/// this node's, is up, and this node sees most of its nodes. Without that
/// the monitor could not open the device, and would say less of why.
pub async fn ready_for(state: &crate::vm::state::VmState, arriving: bool) -> Result<()> {
    // The one it starts from and the one of its seed, of which this node
    // must keep a copy, and its volumes.
    let boot = boot_of(state);
    let mut wanted: Vec<(String, bool)> = boot.iter().flat_map(|(_, volume)| [(volume.clone(), true), (seed_name(&state.id), true)]).collect();
    wanted.extend(state.disks.iter().filter(|d| d.path.starts_with("/dev/drbd")).filter_map(|d| d.volume.clone()).map(|volume| (volume, false)));
    if wanted.is_empty() {
        return Ok(());
    }
    let Some(cluster) = crate::cluster::current().await else { anyhow::bail!("{} has a replicated volume, and this node is in no cluster", state.name) };
    let me = cluster.id();
    for (volume, with_copy) in wanted {
        let Some(layout) = layout(&cluster, &volume).await else {
            return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which the record does not know", state.name)).into());
        };
        match layout.place_of(me) {
            Some((_, place)) if place.copy || !with_copy => {}
            _ => {
                let nodes = names_of(&cluster, &layout).await;
                return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which is kept on {nodes}: a machine runs on a node that keeps a copy of what it starts from", state.name)).into());
            }
        }
        // One that arrives running is opened here while the node it
        // comes from still has it open: that node must have said so to
        // DRBD at both ends, and this node's copy must be whole.
        if arriving && !with_copy_only(&volume, &state.id) && !open_to_both_here(&volume) {
            return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which the node it comes from has not opened to this one", state.name)).into());
        }
        if let Err(why) = off(move || stands_here(&layout, me, arriving)).await {
            return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which cannot be used here now: {why}", state.name)).into());
        }
    }
    // Its seed is read from its volume into this node's copy, which is
    // what the monitor is given.
    if let Some((store, _)) = boot {
        let (device, dir) = (path_of(&store, &seed_name(&state.id)), crate::vm::runner::seed_dir_of(state));
        off(move || crate::lvm::seed_loaded(&device, std::path::Path::new(&dir))).await.map_err(|why| anyhow::anyhow!("the seed of {} could not be read from its volume: {why}", state.name))?;
    }
    Ok(())
}

/// This node's part of a volume is up, and this node sees most of the
/// volume's nodes: what whoever opens its device needs.
fn stands_here(layout: &Layout, me: u64, whole: bool) -> std::result::Result<(), String> {
    drbd_here()?;
    written(layout, me)?;
    if status_here(&layout.volume).is_none() {
        tool("drbdadm", &["up", &resource(&layout.volume)], 120).map_err(|why| format!("DRBD could not bring it up: {why}"))?;
    }
    linked(layout)?;
    let began = Instant::now();
    loop {
        let status = status_here(&layout.volume);
        let device = status.as_ref().map(|s| s["devices"][0].clone()).unwrap_or(Value::Null);
        let mine = layout.place_of(me).is_some_and(|(_, p)| p.copy);
        let usable = device["quorum"] == json!(true) && (!mine || device["disk-state"] == "UpToDate" || (!whole && began.elapsed() > Duration::from_secs(5)));
        if usable {
            return Ok(());
        }
        if began.elapsed() > Duration::from_secs(20) {
            return Err(match device["quorum"] == json!(true) {
                true => format!("its copy here is {}", device["disk-state"]),
                false => "this node does not see most of the volume's nodes, and only the side that does may use it".to_string(),
            });
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

async fn names_of(cluster: &Cluster, layout: &Layout) -> String {
    let mut names = Vec::new();
    for place in &layout.places {
        names.push(node_called(cluster, &place.node).await);
    }
    names.join(", ")
}

// ---- carried while running ----------------------------------------------------------------
//
// A machine that is moved without stopping is, for a moment, open on two
// nodes: the one it leaves, which still writes, and the one it goes to,
// whose monitor has opened its disks and waits. DRBD refuses that unless
// told, for that volume and between those two nodes, that both may have
// it open (`allow-two-primaries`). It is told so for the move alone, and
// told otherwise after it. Only one of the two ever writes: the monitor
// that waits runs nothing until the other has stopped.

/// The connections this node told DRBD may have a volume open at both
/// ends: the volume and the other node's number in it, and since when.
static TO_BOTH: Mutex<BTreeMap<(String, usize), Instant>> = Mutex::new(BTreeMap::new());
/// How long a connection is left so before the round looks at whether
/// the move it was for is over.
const BOTH_AT_LEAST: Duration = Duration::from_secs(120);

fn open_to_both_here(volume: &str) -> bool {
    TO_BOTH.lock().unwrap().keys().any(|(v, _)| v == volume)
}

/// The seed of a machine is read into a file when it starts, and its
/// volume is open on no node while it runs.
fn with_copy_only(volume: &str, machine: &str) -> bool {
    volume == seed_name(machine)
}

/// The volumes of a machine that its monitor keeps open while it runs.
pub fn opened_by(state: &crate::vm::state::VmState) -> Vec<String> {
    let mut volumes: Vec<String> = boot_of(state).into_iter().map(|(_, volume)| volume).collect();
    volumes.extend(state.disks.iter().filter(|d| d.path.starts_with("/dev/drbd")).filter_map(|d| d.volume.clone()));
    volumes
}

/// Why a volume cannot be opened at both this node and `other`, as this
/// node's DRBD sees it: both ends joined, this node with most of the
/// volume's nodes, and every copy of the two whole.
pub fn not_for_both(layout: &Layout, me: u64, other: &str, status: &Value) -> Option<String> {
    let Some((number, place)) = layout.places.iter().enumerate().find(|(_, p)| p.node == other) else {
        return Some("the other node has no part in it".to_string());
    };
    let device = &status["devices"][0];
    if device["quorum"] != json!(true) {
        return Some("this node does not see most of its nodes".to_string());
    }
    if layout.place_of(me).is_some_and(|(_, p)| p.copy) && device["disk-state"] != "UpToDate" {
        return Some(format!("the copy here is {}", device["disk-state"].as_str().unwrap_or("not known")));
    }
    let connection = status["connections"].as_array().into_iter().flatten().find(|c| c["peer-node-id"] == json!(number));
    match connection {
        Some(c) if c["connection-state"] == "Connected" => match place.copy && c["peer_devices"][0]["peer-disk-state"] != "UpToDate" {
            true => Some(format!("the copy on the other node is {}", c["peer_devices"][0]["peer-disk-state"].as_str().unwrap_or("not known"))),
            false => None,
        },
        _ => Some("the two nodes are not joined for it".to_string()),
    }
}

/// Tell this node's DRBD that a volume may be open here and on `other`
/// at once, or that it may not.
fn to_both(layout: &Layout, me: u64, other: &str, on: bool) -> std::result::Result<(), String> {
    let Some((number, _)) = layout.places.iter().enumerate().find(|(_, p)| p.node == other) else {
        return Err(format!("the node {other} has no part in {}", layout.volume));
    };
    if layout.place_of(me).is_none() {
        return Err(format!("this node has no part in {}", layout.volume));
    }
    let key = (layout.volume.clone(), number);
    if on {
        let status = status_here(&layout.volume).ok_or_else(|| format!("{} is not up here", layout.volume))?;
        if let Some(why) = not_for_both(layout, me, other, &status) {
            return Err(format!("{} cannot be open on two nodes now: {why}", layout.volume));
        }
        // Noted before it is so: what is noted and not so is put right
        // by the round, what is so and not noted by nobody.
        TO_BOTH.lock().unwrap().insert(key.clone(), Instant::now());
    }
    let word = if on { "--allow-two-primaries=yes" } else { "--allow-two-primaries=no" };
    match tool("drbdsetup", &["net-options", &resource(&layout.volume), &number.to_string(), word], 20) {
        Ok(_) => {
            if !on {
                TO_BOTH.lock().unwrap().remove(&key);
            }
            Ok(())
        }
        Err(why) => {
            if on {
                TO_BOTH.lock().unwrap().remove(&key);
            }
            Err(format!("DRBD did not take the change for {}: {why}", layout.volume))
        }
    }
}

/// Before a running machine is carried to `target`: every volume its
/// monitor holds open is opened to the two nodes, at both ends. Gives
/// the volumes, for [`back_to_one`]. Nothing is left open if one cannot be.
pub async fn open_to_both(cluster: &Cluster, state: &crate::vm::state::VmState, target: u64) -> std::result::Result<Vec<Layout>, String> {
    let me = cluster.id();
    let mut opened = Vec::new();
    let volumes = opened_by(state);
    if volumes.is_empty() {
        return Ok(opened);
    }
    let Some(addr) = addr_of(cluster, &target.to_string()) else { return Err("the other node is not a member".to_string()) };
    for volume in volumes {
        let Some(layout) = layout(cluster, &volume).await else {
            back_to_one(cluster, &opened, target).await;
            return Err(format!("the record does not know the replicated volume {volume}"));
        };
        if !layout.place_of(target).is_some_and(|(_, p)| p.copy) {
            back_to_one(cluster, &opened, target).await;
            return Err(format!("the other node keeps no copy of {volume}"));
        }
        opened.push(layout.clone());
        let here = {
            let (layout, other) = (layout.clone(), target.to_string());
            off(move || to_both(&layout, me, &other, true)).await
        };
        let there = match here {
            Ok(()) => ask(&addr, reqwest::Method::POST, &format!("/cluster/replicated/both:{me}"), serde_json::to_value(&layout).ok(), 30).await.map(|_| ()).map_err(|why| format!("the other node: {why}")),
            Err(why) => Err(why),
        };
        if let Err(why) = there {
            back_to_one(cluster, &opened, target).await;
            return Err(why);
        }
    }
    Ok(opened)
}

/// After the move, however it ended: one node at a time again. What
/// cannot be told now (the node that had the machine is still closing
/// it, or does not answer) is told by each node's round.
pub async fn back_to_one(cluster: &Cluster, opened: &[Layout], target: u64) {
    let me = cluster.id();
    let addr = addr_of(cluster, &target.to_string());
    for layout in opened {
        let here = {
            let (layout, other) = (layout.clone(), target.to_string());
            off(move || to_both(&layout, me, &other, false)).await
        };
        if let Err(why) = here {
            info!("replicated: {why}; the round tries again");
        }
        if let Some(addr) = &addr {
            if let Err(why) = ask(addr, reqwest::Method::POST, &format!("/cluster/replicated/one:{me}"), serde_json::to_value(layout).ok(), 30).await {
                info!("replicated: {} is still open to two nodes on the other one ({why}); its round closes it", layout.volume);
            }
        }
    }
}

/// Whether what DRBD shows of a resource says some connection of it may
/// be open at both ends.
pub fn shows_both(shown: &str) -> bool {
    shown.lines().any(|line| {
        let mut words = line.split(|c: char| c.is_whitespace() || c == ';').filter(|w| !w.is_empty());
        words.next() == Some("allow-two-primaries") && words.next() == Some("yes")
    })
}

/// The round's part: a connection left open to both ends, by a move that
/// is over or by an API that was stopped in the middle of one, is closed.
/// One on which both ends have the volume open is in a move: left alone.
fn closed_to_one(mine: &[Layout], me: u64, first: bool) {
    if first {
        // What an earlier run of this program left: DRBD is asked.
        for layout in mine {
            if tool("drbdsetup", &["show", &resource(&layout.volume)], 20).is_ok_and(|shown| shows_both(&shown)) {
                let long_ago = Instant::now().checked_sub(BOTH_AT_LEAST).unwrap_or_else(Instant::now);
                let mut noted = TO_BOTH.lock().unwrap();
                for (number, _) in layout.places.iter().enumerate().filter(|(_, p)| p.node != me.to_string()) {
                    noted.entry((layout.volume.clone(), number)).or_insert(long_ago);
                }
            }
        }
    }
    let due: Vec<(String, usize)> = TO_BOTH.lock().unwrap().iter().filter(|(_, since)| since.elapsed() >= BOTH_AT_LEAST).map(|(key, _)| key.clone()).collect();
    for (volume, number) in due {
        let Some(layout) = mine.iter().find(|l| l.volume == volume) else {
            TO_BOTH.lock().unwrap().remove(&(volume, number));
            continue;
        };
        if seen(&volume, |s| s.sight.writer && s.sight.written_elsewhere) != Some(false) {
            continue;
        }
        let Some(other) = layout.places.get(number).map(|p| p.node.clone()) else { continue };
        match to_both(layout, me, &other, false) {
            Ok(()) => info!("replicated: {volume} is for one node at a time again"),
            Err(why) => warn!("replicated: {why}"),
        }
    }
}

/// Whether this node's DRBD is joined to `id` for some volume: that node
/// is alive and reached, by what carries the disks.
pub fn joined_to(id: u64) -> bool {
    SEEN.lock().unwrap().values().any(|s| s.at.elapsed() < FRESH && s.sight.joined.contains(&id))
}

/// What a node that goes away leaves short, of the volumes it has a part
/// in: those left with one copy, and those left with nobody to break a tie.
pub fn short_without(me: u64) -> (usize, usize) {
    let mine = MINE.lock().unwrap();
    let with_copy = mine.iter().filter(|l| l.place_of(me).is_some_and(|(_, p)| p.copy) && l.places.iter().filter(|p| p.copy).count() == 2).count();
    let tie = mine.iter().filter(|l| l.place_of(me).is_some_and(|(_, p)| !p.copy)).count();
    (with_copy, tie)
}

// ---- the disk a machine starts from -------------------------------------------------------
//
// A machine made on a replicated store starts from a volume of it named
// after the machine, and keeps its seed in a second, small one on the
// same nodes, as a machine on a LUN does (see `lvm.rs`). Its disk is known
// by a name under `/dev/caiman-repl/<store>/`, which every node of the
// volume has and which says the store, as the path of a file would.

/// Where each node of a volume has a name for its device.
const LINKS: &str = "/dev/caiman-repl";
/// The size of the volume a machine's seed is kept in.
const SEED_BYTES: u64 = 4 << 20;

/// The name a volume's device goes by on its nodes.
pub fn path_of(store: &str, volume: &str) -> String {
    format!("{LINKS}/{store}/{volume}")
}

/// The store and the volume such a name says. Looks at nothing.
pub fn of_path(path: &str) -> Option<(String, String)> {
    let mut parts = path.strip_prefix(LINKS)?.strip_prefix('/')?.split('/');
    let (store, volume) = (parts.next()?, parts.next()?);
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    (parts.next().is_none() && store.starts_with("rs-") && plain(store) && plain(volume)).then(|| (store.to_string(), volume.to_string()))
}

/// The replicated volume a machine starts from, if it starts from one.
pub fn boot_of(state: &crate::vm::state::VmState) -> Option<(String, String)> {
    state.disk_path.as_deref().and_then(of_path)
}

/// The replicated store whose directory of names `home` is, if it is one.
pub fn store_of_home(home: &std::path::Path) -> Option<String> {
    of_path(&home.join("x").to_string_lossy()).map(|(store, _)| store)
}

fn seed_name(id: &str) -> String {
    format!("{id}-seed")
}

fn linked(layout: &Layout) -> std::result::Result<(), String> {
    let dir = PathBuf::from(LINKS).join(&layout.store);
    let (link, device) = (dir.join(&layout.volume), PathBuf::from(layout.device()));
    if std::fs::read_link(&link).is_ok_and(|to| to == device) {
        return Ok(());
    }
    let _ = std::fs::remove_file(&link);
    std::fs::create_dir_all(&dir).and_then(|()| std::os::unix::fs::symlink(&device, &link)).map_err(|e| format!("naming {} as {}: {e}", device.display(), link.display()))
}

/// The nodes that keep a copy of each volume, and those with a disk in
/// each store, as the record last had them: for those who cannot wait to
/// ask. Kept by [`round`], and by whoever makes a volume.
static KEPT: Mutex<BTreeMap<String, BTreeSet<u64>>> = Mutex::new(BTreeMap::new());
static POOLS: Mutex<BTreeMap<String, BTreeSet<u64>>> = Mutex::new(BTreeMap::new());

async fn noted(cluster: &Cluster) {
    let kept = layouts(cluster).await.into_iter().map(|l| (l.volume.clone(), l.places.iter().filter(|p| p.copy).filter_map(|p| p.node.parse().ok()).collect())).collect();
    let mut with_disk = BTreeMap::new();
    for store in stores(cluster).await {
        with_disk.insert(store.id.clone(), pools(cluster, &store.id).await.iter().filter_map(|p| p.node.parse().ok()).collect());
    }
    *KEPT.lock().unwrap() = kept;
    *POOLS.lock().unwrap() = with_disk;
}

/// Of a replicated store, whether the member `id` has a disk in it. None
/// of a store that is not one.
pub fn usable_on(store: &str, id: u64) -> Option<bool> {
    store.starts_with("rs-").then(|| POOLS.lock().unwrap().get(store).is_some_and(|nodes| nodes.contains(&id)))
}

/// The replicated volumes a machine has, as its description in the
/// record says: the one it starts from with the one of its seed, and
/// those attached to it.
fn volumes_in(definition: Option<&Value>) -> Vec<String> {
    let Some(definition) = definition else { return Vec::new() };
    let mut all = Vec::new();
    if let Some((_, volume)) = definition.get("diskPath").and_then(Value::as_str).and_then(of_path) {
        all.push(seed_name(&volume));
        all.push(volume);
    }
    for disk in definition.get("disks").and_then(Value::as_array).into_iter().flatten() {
        if disk.get("path").and_then(Value::as_str).is_some_and(|p| p.starts_with("/dev/drbd")) {
            all.extend(disk.get("volume").and_then(Value::as_str).map(str::to_string));
        }
    }
    all
}

/// Whether a machine in the record has anything on a replicated store.
pub fn in_definition(definition: Option<&Value>) -> bool {
    !volumes_in(definition).is_empty()
}

/// Whether the member `id` keeps a copy of every replicated volume the
/// machine has: the only nodes it may run on. True of one that has none.
pub fn may_run(definition: Option<&Value>, id: u64) -> bool {
    let kept = KEPT.lock().unwrap();
    volumes_in(definition).iter().all(|volume| kept.get(volume).is_some_and(|nodes| nodes.contains(&id)))
}

/// Whether two volumes have their copies on the same nodes.
pub fn kept_alike(one: &str, other: &str) -> bool {
    let kept = KEPT.lock().unwrap();
    matches!((kept.get(one), kept.get(other)), (Some(a), Some(b)) if a == b)
}

/// Before this node takes a machine: it keeps a copy of every replicated
/// volume the machine has.
pub async fn mine(cluster: &Cluster, state: &crate::vm::state::VmState) -> Result<()> {
    let definition = serde_json::to_value(state).ok();
    for volume in volumes_in(definition.as_ref()) {
        let Some(layout) = layout(cluster, &volume).await else {
            return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which the record does not know", state.name)).into());
        };
        if !layout.place_of(cluster.id()).is_some_and(|(_, place)| place.copy) {
            let nodes = names_of(cluster, &layout).await;
            return Err(Refusal::NotNow(format!("{} is on a replicated store, with its copies on {nodes}: it runs only on a node that keeps one, and this node keeps none", state.name)).into());
        }
    }
    Ok(())
}

/// Whether this node can use a replicated store: it has given it a disk,
/// and has DRBD. Gives the directory of the names of its devices.
pub async fn ready_here(cluster: &Cluster, store: &str) -> Result<PathBuf> {
    let Some(entry) = stores(cluster).await.into_iter().find(|s| s.id == store) else { anyhow::bail!("the cluster has no store {store}") };
    let me = cluster.id().to_string();
    if !pools(cluster, store).await.iter().any(|p| p.node == me) {
        anyhow::bail!("the store {} cannot be used here: this node has given it no disk (see: caimanos store pool add)", entry.name);
    }
    off(drbd_here).await.map_err(|why| anyhow::anyhow!("the store {} cannot be used here: {why}", entry.name))?;
    Ok(PathBuf::from(LINKS).join(store))
}

/// How a replicated store stands on this member, as every store says it.
pub async fn standing(cluster: &Cluster, store: &str) -> Value {
    match ready_here(cluster, store).await {
        Ok(dir) => {
            let me = cluster.id().to_string();
            let total = pools(cluster, store).await.iter().find(|p| p.node == me).map(|p| p.bytes).unwrap_or(0);
            let promised = promised(cluster, store).await.get(&me).copied().unwrap_or(0);
            json!({ "available": true, "path": dir, "totalBytes": total, "freeBytes": total.saturating_sub(promised) })
        }
        Err(e) => json!({ "available": false, "reason": format!("{e:#}") }),
    }
}

/// Make the disk a new machine `id` starts from, on a replicated store:
/// a volume of at least `bytes` with a copy on this node, filled with a
/// copy of `source`, and beside it the one for its seed, on the same
/// nodes. Gives the name of the disk's device.
pub async fn make_boot(store: &str, id: &str, bytes: u64, source: PathBuf, hold_source: bool, copies: usize) -> Result<String> {
    let Some(cluster) = crate::cluster::current().await else { anyhow::bail!("this node is in no cluster") };
    if !cluster.status().has_quorum {
        return Err(Refusal::NoMajority.into());
    }
    let Some(entry) = stores(&cluster).await.into_iter().find(|s| s.id == store) else { anyhow::bail!("the cluster has no store {store}") };
    if !(2..=3).contains(&copies) {
        return Err(Refusal::Invalid("a machine on a replicated store has 2 copies, or 3".into()).into());
    }
    // Whole mebibytes: the device is as large as its logical volume.
    let bytes = bytes.div_ceil(4 << 20) * (4 << 20);
    let me = cluster.id().to_string();
    let held = crate::lvm::lock(&cluster, store).await?;
    let made = async {
        let need = bytes + metadata_bytes(bytes) + SEED_BYTES + metadata_bytes(SEED_BYTES);
        let places = places_for(&cluster, &entry, need, copies, Some(&me)).await?;
        let boot = laid(&cluster, &entry, id, bytes, places.clone()).await?;
        match laid(&cluster, &entry, &seed_name(id), SEED_BYTES, places).await {
            Ok(seed) => Ok((boot, seed)),
            Err(e) => {
                going(&cluster, &boot).await;
                Err(e)
            }
        }
    }
    .await;
    crate::lvm::unlock(&cluster, store, held).await;
    let (boot, seed) = made.map_err(|e| e.context(format!("the disk of the machine could not be made on the store {}", entry.name)))?;
    // Whole from here, as the record has it: its copies are the same, and
    // a copy that takes long is not taken for a making that stopped.
    for mut layout in [boot, seed] {
        let before = serde_json::to_value(&layout).ok();
        layout.ready = true;
        if !matches!(swap(&cluster, format!("{VOL}{}", layout.volume), before, serde_json::to_value(&layout).ok()).await, Ok(true)) {
            unmade(store, id).await;
            return Err(Refusal::NotNow("the record changed meanwhile, and the machine's disk was not made; try again".into()).into());
        }
    }
    // This node keeps a copy and its part is up: the image goes in here,
    // and DRBD takes each block to the other copies as it is written.
    let (device, seed_device) = (path_of(store, id), path_of(store, &seed_name(id)));
    let filled = off({
        let device = device.clone();
        move || crate::lvm::copy_over(&device, &source, hold_source).and_then(|()| crate::lvm::seed_saved(&seed_device, std::path::Path::new("/nonexistent")))
    })
    .await;
    if let Err(why) = filled {
        unmade(store, id).await;
        anyhow::bail!("copying the machine's disk to the store {}: {why}", entry.name);
    }
    noted(&cluster).await;
    Ok(device)
}

/// Take away the volumes a machine starts from, whatever was made of them.
pub async fn unmade(_store: &str, id: &str) {
    let Some(cluster) = crate::cluster::current().await else { return };
    for volume in [id.to_string(), seed_name(id)] {
        if let Some(layout) = layout(&cluster, &volume).await {
            going(&cluster, &layout).await;
        }
    }
    noted(&cluster).await;
}

/// When a machine is deleted: its disk and its seed go from every node
/// that keeps them. One that does not answer drops its part when it is
/// back ([`run`]).
pub async fn remove_boot_of(state: &crate::vm::state::VmState) -> Result<()> {
    let Some((store, volume)) = boot_of(state) else { return Ok(()) };
    if crate::cluster::current().await.is_none() {
        anyhow::bail!("{} is on a store of a cluster, and this node is in none", state.name);
    }
    unmade(&store, &volume).await;
    Ok(())
}

/// Before a machine's seed is written again on this node: have this
/// node's copy of it, read from its volume if it is not here.
pub async fn fetch_seed(state: &crate::vm::state::VmState) -> Result<()> {
    let Some((store, _)) = boot_of(state) else { return Ok(()) };
    let dir = crate::vm::runner::seed_dir_of(state);
    if std::path::Path::new(&dir).is_dir() {
        return Ok(());
    }
    let device = seed_up(state, &store).await?;
    off(move || crate::lvm::seed_loaded(&device, std::path::Path::new(&dir))).await.map_err(|why| anyhow::anyhow!("the seed of {} could not be read from its volume: {why}", state.name))
}

/// After a machine's seed was written again on this node: keep it on its
/// volume, which is where another node reads it from.
pub async fn keep_seed(state: &crate::vm::state::VmState) -> Result<()> {
    let Some((store, _)) = boot_of(state) else { return Ok(()) };
    let (device, dir) = (seed_up(state, &store).await?, crate::vm::runner::seed_dir_of(state));
    off(move || crate::lvm::seed_saved(&device, std::path::Path::new(&dir))).await.map_err(|why| anyhow::anyhow!("the seed of {} could not be kept on its volume: {why}", state.name))
}

async fn seed_up(state: &crate::vm::state::VmState, store: &str) -> Result<String> {
    let Some(cluster) = crate::cluster::current().await else { anyhow::bail!("this node is in no cluster") };
    let volume = seed_name(&state.id);
    let Some(layout) = layout(&cluster, &volume).await else { anyhow::bail!("the record does not know the volume of the seed of {}", state.name) };
    let me = cluster.id();
    off(move || stands_here(&layout, me, false)).await.map_err(|why| anyhow::anyhow!("the volume of the seed of {} cannot be used here now: {why}", state.name))?;
    Ok(path_of(store, &volume))
}

// ---- for the life of the API ---------------------------------------------------------------

// ---- when a node is lost ----------------------------------------------------------------
//
// A replicated store has no beats to tell who is there. DRBD knows it of
// each volume: which of its nodes this one is joined to, and whether they
// are most of them. So this node looks at its volumes every couple of
// seconds, and that look is what answers:
//
// - the guard, which kills a machine whose node no longer sees most of
//   the nodes of what it starts from. DRBD refuses its writes from that
//   moment whatever this API does; the machine is killed so that it can be
//   started whole, here when the nodes are back or on another node;
// - the leader, which gives the machines of a member that stopped
//   responding only to a node that keeps a copy, sees most of the volume's
//   nodes, has its own copy up to date and is itself no longer joined to
//   that member;
// - the node that was cut off, which joins the others again by itself.

/// How often a node looks at how its volumes stand.
const LOOK: Duration = Duration::from_secs(2);
/// A look older than this says nothing.
const FRESH: Duration = Duration::from_secs(10);
/// A machine is killed when its node has been without most of the nodes
/// of one of its volumes for this long: two looks, so that it is not one
/// bad reading.
pub const KILL_AFTER: Duration = Duration::from_secs(4);
/// How often a node that DRBD left apart from another is told to join it.
const JOIN_EVERY: Duration = Duration::from_secs(15);
/// Apart for this long in spite of that, a person is told.
const APART_FOR: Duration = Duration::from_secs(90);
/// A volume with one copy up to date for this long, a person is told.
const ONE_COPY_FOR: Duration = Duration::from_secs(60);

/// How a volume stands, as one of its nodes sees it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sight {
    /// This node sees most of the volume's nodes: it may write.
    pub majority: bool,
    /// This node keeps a copy and it is up to date.
    pub whole: bool,
    /// The volume is open for writing here.
    pub writer: bool,
    /// It is open for writing on another node this one is joined to.
    pub written_elsewhere: bool,
    /// The members this node is joined to, and those it is not.
    pub joined: BTreeSet<u64>,
    pub apart: BTreeSet<u64>,
    /// Those DRBD gave up joining, with the number DRBD knows each by.
    pub alone: Vec<(usize, u64)>,
    /// The copies up to date, this node's among them.
    pub copies: usize,
}

/// What `status`, DRBD's own account of a volume on the member `me`, says.
pub fn sight_of(layout: &Layout, me: u64, status: &Value) -> Sight {
    let device = &status["devices"][0];
    let mine = layout.place_of(me).is_some_and(|(_, p)| p.copy);
    let mut sight = Sight {
        majority: device["quorum"] == json!(true),
        whole: mine && device["disk-state"] == "UpToDate",
        writer: status["role"] == "Primary",
        ..Default::default()
    };
    sight.copies = sight.whole as usize;
    for (at, place) in layout.places.iter().enumerate() {
        let Ok(id) = place.node.parse::<u64>() else { continue };
        if id == me {
            continue;
        }
        let connection = status["connections"].as_array().into_iter().flatten().find(|c| c["peer-node-id"] == json!(at));
        match connection {
            Some(c) if c["connection-state"] == "Connected" => {
                sight.joined.insert(id);
                sight.written_elsewhere |= c["peer-role"] == "Primary";
                if place.copy && c["peer_devices"][0]["peer-disk-state"] == "UpToDate" {
                    sight.copies += 1;
                }
            }
            Some(c) => {
                sight.apart.insert(id);
                if c["connection-state"] == "StandAlone" {
                    sight.alone.push((at, id));
                }
            }
            None => {
                sight.apart.insert(id);
            }
        }
    }
    sight
}

/// What this node last saw of one of its volumes, and since when.
struct Seen {
    sight: Sight,
    at: Instant,
    without_since: Option<Instant>,
    with_since: Option<Instant>,
    tried: BTreeMap<u64, Instant>,
    alone_since: BTreeMap<u64, Instant>,
    said_alone: BTreeSet<u64>,
    few_since: Option<Instant>,
    said_few: bool,
}

static SEEN: Mutex<BTreeMap<String, Seen>> = Mutex::new(BTreeMap::new());
/// The volumes this node has a part in, as the last round found them.
static MINE: Mutex<Vec<Layout>> = Mutex::new(Vec::new());

fn seen<T>(volume: &str, read: impl FnOnce(&Seen) -> T) -> Option<T> {
    SEEN.lock().unwrap().get(volume).filter(|s| s.at.elapsed() < FRESH).map(read)
}

fn volumes_of(state: &crate::vm::state::VmState) -> Vec<String> {
    volumes_in(serde_json::to_value(state).ok().as_ref())
}

/// For how long this node has been without most of the nodes of a volume
/// of this machine. None when it sees them, when the machine has no such
/// volume, and when there is no telling: DRBD itself refuses the writes of
/// a node that is cut off, so nothing is killed on a doubt.
pub fn without_majority(state: &crate::vm::state::VmState) -> Option<Duration> {
    volumes_of(state).iter().filter_map(|volume| seen(volume, |s| s.without_since.map(|since| since.elapsed())).flatten()).max()
}

/// For how long this node has seen, without a break, most of the nodes of
/// every replicated volume of the machine described. None when it does
/// not see them now, or cannot tell.
pub fn with_majority(definition: Option<&Value>) -> Option<Duration> {
    let volumes = volumes_in(definition);
    if volumes.is_empty() {
        return None;
    }
    volumes.iter().map(|volume| seen(volume, |s| s.with_since.map(|since| since.elapsed())).flatten()).min().flatten()
}

/// Whether this node knows that the member `lost` cannot be writing to
/// `volume`: this node sees most of the volume's nodes, its own copy is up
/// to date, and it is not joined to that member. DRBD lets only one side
/// write, and this is that side.
pub fn sees_gone(volume: &str, lost: u64) -> bool {
    seen(volume, |s| s.sight.majority && s.sight.whole && s.sight.apart.contains(&lost)).unwrap_or(false)
}

/// The same of the disk a machine starts from and of its seed. False of
/// a machine that does not start from a replicated store.
pub fn boot_let_go(definition: Option<&Value>, lost: u64) -> bool {
    let Some((_, volume)) = definition.and_then(|d| d.get("diskPath")).and_then(Value::as_str).and_then(of_path) else { return false };
    sees_gone(&volume, lost) && sees_gone(&seed_name(&volume), lost)
}

/// Whether the cluster has any replicated store with a disk in it.
pub fn any() -> bool {
    POOLS.lock().unwrap().values().any(|nodes| !nodes.is_empty())
}

/// Whether the member `candidate` could start now the machine described,
/// which the member `lost` had: asked of the candidate itself, of every
/// replicated volume of the machine.
pub async fn can_take(cluster: &Cluster, definition: Option<&Value>, candidate: u64, lost: u64) -> bool {
    let volumes = volumes_in(definition);
    if volumes.is_empty() {
        return false;
    }
    for volume in volumes {
        let Some(layout) = layout(cluster, &volume).await else { return false };
        let status = if candidate == cluster.id() {
            let volume = layout.volume.clone();
            off(move || Ok(status_here(&volume))).await.ok().flatten()
        } else {
            match addr_of(cluster, &candidate.to_string()) {
                Some(addr) => ask(&addr, reqwest::Method::GET, &format!("/cluster/replicated/volumes/{}", layout.volume), None, 3).await.ok().map(|v| v["status"].clone()).filter(|s| !s.is_null()),
                None => None,
            }
        };
        let Some(status) = status else { return false };
        let sight = sight_of(&layout, candidate, &status);
        if !(sight.majority && sight.whole && sight.apart.contains(&lost)) {
            return false;
        }
    }
    true
}

/// Whether this node is the one to say that a volume is down to one
/// copy: the one that writes to it, or, of a volume nobody writes to, the
/// first of its nodes among those that see each other.
fn says_few(layout: &Layout, me: u64, sight: &Sight) -> bool {
    if !sight.majority || sight.copies > 1 {
        return false;
    }
    let first = layout.places.iter().filter_map(|p| p.node.parse::<u64>().ok()).find(|id| *id == me || sight.joined.contains(id));
    sight.writer || (!sight.written_elsewhere && first == Some(me))
}

/// What a volume is called in a sentence, and the machine it is the disk
/// of, if it is one's.
async fn called_of(cluster: &Cluster, volume: &str) -> (String, Option<(String, String)>) {
    if let Ok(vm) = crate::vm::state::VmState::load(volume) {
        return ("Its disk".to_string(), Some((vm.id, vm.name)));
    }
    match Book::Cluster(cluster.clone()).get(volume).await {
        Some((_, v)) => (format!("The volume {}", v.name), None),
        None => (format!("The volume {volume}"), None),
    }
}

/// One look at every volume this node has a part in.
async fn look(cluster: &Cluster) {
    let mine = MINE.lock().unwrap().clone();
    if mine.is_empty() {
        SEEN.lock().unwrap().clear();
        return;
    }
    let me = cluster.id();
    // Not while another command is at work: this look only reads, and
    // the next one is two seconds away.
    let Ok(text) = off(|| match ONE_AT_A_TIME.try_lock() {
        Ok(free) => {
            drop(free);
            tool("drbdsetup", &["status", "--json"], 8)
        }
        Err(_) => Err("another command is at work".to_string()),
    })
    .await
    else {
        return;
    };
    let all: Vec<Value> = serde_json::from_str(&text).unwrap_or_default();
    let now = Instant::now();
    let mut join: Vec<(String, usize)> = Vec::new();
    // (volume, member, what happened): told after the lock is let go.
    let mut tell: Vec<(String, Option<u64>, &'static str)> = Vec::new();
    {
        let mut book = SEEN.lock().unwrap();
        book.retain(|volume, _| mine.iter().any(|l| &l.volume == volume));
        for layout in &mine {
            let name = resource(&layout.volume);
            let Some(status) = all.iter().find(|r| r["name"] == json!(name)) else {
                // Not up here: the round brings it up.
                book.remove(&layout.volume);
                continue;
            };
            let sight = sight_of(layout, me, status);
            let entry = book.entry(layout.volume.clone()).or_insert_with(|| Seen {
                sight: Sight::default(),
                at: now,
                without_since: None,
                with_since: None,
                tried: BTreeMap::new(),
                alone_since: BTreeMap::new(),
                said_alone: BTreeSet::new(),
                few_since: None,
                said_few: false,
            });
            entry.at = now;
            match sight.majority {
                true => {
                    entry.without_since = None;
                    entry.with_since.get_or_insert(now);
                }
                false => {
                    entry.with_since = None;
                    entry.without_since.get_or_insert(now);
                }
            }
            // Left apart by DRBD: it does that to a node that comes back
            // while it still has the volume open for writing, and does not
            // try again by itself. Once nothing here has it open this node
            // asks to join; DRBD then brings its copy up to date from the
            // side that went on writing. If DRBD refuses again and again,
            // both sides were written to: that is for a person.
            let gone: Vec<u64> = sight.alone.iter().map(|(_, id)| *id).collect();
            entry.alone_since.retain(|id, _| gone.contains(id));
            entry.tried.retain(|id, _| gone.contains(id));
            for id in entry.said_alone.clone() {
                if !gone.contains(&id) {
                    entry.said_alone.remove(&id);
                    tell.push((layout.volume.clone(), Some(id), "joined"));
                }
            }
            for (number, id) in &sight.alone {
                let since = *entry.alone_since.entry(*id).or_insert(now);
                if !(sight.writer && !sight.majority) && entry.tried.get(id).is_none_or(|at| at.elapsed() >= JOIN_EVERY) {
                    entry.tried.insert(*id, now);
                    join.push((name.clone(), *number));
                }
                if since.elapsed() >= APART_FOR && entry.said_alone.insert(*id) {
                    tell.push((layout.volume.clone(), Some(*id), "apart"));
                }
            }
            // The seed is on the same nodes as the disk: said once, of the disk.
            let few = says_few(layout, me, &sight) && !layout.volume.ends_with("-seed");
            match few {
                true => {
                    let since = *entry.few_since.get_or_insert(now);
                    if since.elapsed() >= ONE_COPY_FOR && !entry.said_few {
                        entry.said_few = true;
                        tell.push((layout.volume.clone(), None, "few"));
                    }
                }
                false => {
                    entry.few_since = None;
                    if std::mem::take(&mut entry.said_few) && sight.copies > 1 {
                        tell.push((layout.volume.clone(), None, "whole"));
                    }
                }
            }
            entry.sight = sight;
        }
    }
    if !join.is_empty() {
        let _ = off(move || {
            for (name, number) in join {
                match tool("drbdsetup", &["connect", &name, &number.to_string()], 20) {
                    Ok(_) => info!("replicated: {name} was left apart from node {number} of the volume; asked to join it again"),
                    Err(why) => warn!("replicated: {name} could not be told to join node {number} of the volume again: {why}"),
                }
            }
            Ok(())
        })
        .await;
    }
    for (volume, member, what) in tell {
        let (subject, vm) = called_of(cluster, &volume).await;
        let vm = vm.as_ref().map(|(id, name)| (id.as_str(), name.as_str()));
        let other = match member {
            Some(id) => registry::node_name(cluster, id).await,
            None => String::new(),
        };
        match what {
            "apart" => note(
                Level::Error,
                vm,
                format!("{subject} has a copy on this node and one on {other} that do not join again: DRBD refuses, as it does when both were written to while apart. Nothing is done about it alone: a person has to say which copy is kept."),
            ),
            "joined" => note(Level::Info, vm, format!("{subject}: the copy on this node and the one on {other} are joined again.")),
            "few" => {
                let missing = match layout(cluster, &volume).await {
                    Some(l) => {
                        let sight = seen(&volume, |s| s.sight.clone()).unwrap_or_default();
                        let mut names = Vec::new();
                        for place in l.places.iter().filter(|p| p.copy) {
                            if place.node.parse::<u64>().is_ok_and(|id| sight.apart.contains(&id)) {
                                names.push(node_called(cluster, &place.node).await);
                            }
                        }
                        names.join(", ")
                    }
                    None => String::new(),
                };
                let which = if missing.is_empty() { "the others are behind or catching up".to_string() } else { format!("{missing} is missing") };
                note(Level::Warn, vm, format!("{subject} has only one copy up to date: {which}. Until another copy is up to date, losing the node that has it loses the disk."));
            }
            _ => note(Level::Info, vm, format!("{subject} has more than one copy up to date again.")),
        }
    }
}

/// Keep this node's part of every volume up, and take down its part of
/// those that are going.
async fn round(cluster: &Cluster) {
    let me = cluster.id();
    noted(cluster).await;
    let all = layouts(cluster).await;
    // A volume whose making stopped half way, with the member that was
    // making it: what was made of it goes, and its room is free again.
    for stale in all.iter().filter(|l| !l.ready && l.began_at.is_some_and(|at| Utc::now() - at > chrono::Duration::minutes(15))) {
        if Book::Cluster(cluster.clone()).get(&stale.volume).await.is_none() && cluster.status().leader == Some(me) {
            warn!("replicated: {} was left half made; what there is of it goes", stale.volume);
            going(cluster, stale).await;
        }
    }
    let mine: Vec<Layout> = all.into_iter().filter(|l| l.ready && l.place_of(me).is_some()).collect();
    *MINE.lock().unwrap() = mine.clone();
    let going: Vec<Layout> = cluster.list(GONE).await.iter().filter_map(|(_, v)| parsed::<Layout>(v)).filter(|l| l.left.contains(&me.to_string())).collect();
    if mine.is_empty() && going.is_empty() {
        return;
    }
    for layout in going {
        let (volume, store) = (layout.volume.clone(), layout.store.clone());
        match off(move || dropped(&volume, &store)).await {
            Ok(()) => let_go(cluster, &layout.volume, &me.to_string()).await,
            Err(why) => warn!("replicated: this node's part of {}, which is going, stays: {why}", layout.volume),
        }
    }
    let raised = off(move || {
        if let Err(why) = drbd_here() {
            return Err(format!("this node has a part in {} replicated volume(s) and cannot take it: {why}", mine.len()));
        }
        let mut raised = Vec::new();
        for layout in &mine {
            let name = resource(&layout.volume);
            let changed = written(layout, me)?;
            if let Err(why) = linked(layout) {
                warn!("replicated: {why}");
            }
            if status_here(&layout.volume).is_none() {
                match tool("drbdadm", &["up", &name], 120) {
                    Ok(_) => raised.push(layout.volume.clone()),
                    Err(why) => warn!("replicated: {} could not be brought up here: {why}", layout.volume),
                }
            } else if changed {
                if let Err(why) = tool("drbdadm", &["adjust", &name], 120) {
                    warn!("replicated: {} could not be adjusted here: {why}", layout.volume);
                }
            }
        }
        static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        closed_to_one(&mine, me, FIRST.swap(false, std::sync::atomic::Ordering::AcqRel));
        Ok(raised)
    })
    .await;
    match raised {
        Ok(raised) if !raised.is_empty() => info!("replicated: brought up {}", raised.join(", ")),
        Ok(_) => {}
        Err(why) => warn!("replicated: {why}"),
    }
}

/// Runs for the life of the API.
pub async fn run() {
    tokio::spawn(async {
        loop {
            if let Some(cluster) = crate::cluster::current().await {
                look(&cluster).await;
            }
            tokio::time::sleep(LOOK).await;
        }
    });
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            round(&cluster).await;
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(copies: usize) -> Layout {
        let mut places = vec![Place { node: "11".into(), copy: true, ip: "10.0.0.1".into() }, Place { node: "22".into(), copy: true, ip: "10.0.0.2".into() }];
        places.push(Place { node: "33".into(), copy: copies == 3, ip: "10.0.0.3".into() });
        Layout { volume: "vol-0000abcd".into(), store: "rs-11112222".into(), number: 7, bytes: 10 << 30, places, ready: true, left: Vec::new(), began_at: None }
    }

    #[test]
    fn what_drbd_is_told() {
        let text = config_of(&layout(2), 22, "nodo-2");
        assert!(text.contains("resource caiman-vol-0000abcd {"), "{text}");
        assert!(text.contains("quorum majority; on-no-quorum io-error;"));
        assert!(text.contains("protocol C;"));
        assert!(text.contains("net { protocol C; timeout 20; ping-int 3; ping-timeout 10; connect-int 5; }"), "{text}");
        // Its own section by the node's name, the others by their member.
        assert!(text.contains("on caiman-member-11 { node-id 0; address 10.0.0.1:7907; device /dev/drbd1007 minor 1007; disk /dev/caimanr-rs-11112222/vol-0000abcd; meta-disk /dev/caimanr-rs-11112222/vol-0000abcd-md; }"), "{text}");
        assert!(text.contains("on nodo-2 { node-id 1; address 10.0.0.2:7907;"), "{text}");
        assert!(text.contains("on caiman-member-33 { node-id 2; address 10.0.0.3:7907; device /dev/drbd1007 minor 1007; disk none; }"), "{text}");
        assert!(text.contains("connection-mesh { hosts caiman-member-11 nodo-2 caiman-member-33; }"), "{text}");
        // Nothing turns the flushes off.
        assert!(!text.contains("flushes"));
        // Three copies: every node has a disk.
        assert!(!config_of(&layout(3), 11, "a").contains("disk none"));
        assert_eq!(layout(2).device(), "/dev/drbd1007");
    }

    #[test]
    fn metadata_has_room_for_seven_other_nodes() {
        // One bit per 4 KiB and per other node: 32 KiB a GiB each.
        for gib in [1u64, 10, 100, 4096, 65_536] {
            let md = metadata_bytes(gib << 30);
            assert!(md >= 7 * gib * (32 << 10) + (4 << 20), "{gib} GiB: {md}");
            assert_eq!(md % (4 << 20), 0);
        }
        assert_eq!(metadata_bytes(1 << 30), 12 << 20);
    }

    #[test]
    fn the_node_a_machine_is_made_on_keeps_a_copy() {
        let members: Vec<String> = ["11", "22", "33", "44"].iter().map(|s| s.to_string()).collect();
        let pools = vec![("11".to_string(), 50u64 << 30), ("22".to_string(), 80 << 30), ("33".to_string(), 20 << 30)];
        // The one asked for first, though others have more left.
        assert_eq!(chosen(&pools, &members, 10 << 30, 2, Some("33")).unwrap(), [("33".to_string(), true), ("22".to_string(), true), ("11".to_string(), false)]);
        assert_eq!(chosen(&pools, &members, 10 << 30, 3, Some("11")).unwrap()[0], ("11".to_string(), true));
        assert!(chosen(&pools, &members, 30 << 30, 2, Some("33")).unwrap_err().contains("left to promise"));
        assert!(chosen(&pools, &members, 1 << 30, 2, Some("44")).unwrap_err().contains("given the store no disk"));
    }

    #[test]
    fn a_name_tells_the_store_and_the_volume() {
        assert_eq!(of_path("/dev/caiman-repl/rs-11112222/vm-0a0a0a0a"), Some(("rs-11112222".to_string(), "vm-0a0a0a0a".to_string())));
        assert_eq!(path_of("rs-11112222", "vm-0a0a0a0a"), "/dev/caiman-repl/rs-11112222/vm-0a0a0a0a");
        for other in ["/dev/drbd1007", "/dev/caiman-repl/rs-11112222", "/dev/caiman-repl/st-1/vm-1", "/dev/caiman-repl/rs-1/vm-1/x", "/dev/caiman-replx/rs-1/vm-1", "/dev/caimanr-rs-11112222/vm-1"] {
            assert_eq!(of_path(other), None, "{other}");
        }
        assert_eq!(store_of_home(std::path::Path::new("/dev/caiman-repl/rs-11112222")).as_deref(), Some("rs-11112222"));
        assert_eq!(store_of_home(std::path::Path::new("/var/lib/caiman/shared")), None);
        // Every store knows it for one of the cluster's, and no beat is
        // looked for on it.
        assert_eq!(crate::stores::id_of_path("/dev/caiman-repl/rs-11112222/vm-0a0a0a0a").as_deref(), Some("rs-11112222"));
    }

    #[test]
    fn a_machine_runs_where_all_it_has_is_kept() {
        let on_replicas = json!({ "diskPath": "/dev/caiman-repl/rs-0000test/vm-t1", "disks": [{ "path": "/dev/drbd1009", "volume": "vol-t1" }, { "path": "/var/lib/caiman/shared/volumes/vol-x.img", "volume": "vol-x" }] });
        let elsewhere = json!({ "diskPath": "/var/lib/caiman/shared/vm-2/disk.img" });
        assert_eq!(volumes_in(Some(&on_replicas)), ["vm-t1-seed", "vm-t1", "vol-t1"]);
        assert!(in_definition(Some(&on_replicas)) && !in_definition(Some(&elsewhere)) && !in_definition(None));
        // One with nothing replicated runs anywhere; one whose volumes are
        // not known yet, nowhere.
        assert!(may_run(Some(&elsewhere), 7) && may_run(None, 7));
        assert!(!may_run(Some(&on_replicas), 1));
        {
            let mut kept = KEPT.lock().unwrap();
            kept.insert("vm-t1".into(), [1, 2].into());
            kept.insert("vm-t1-seed".into(), [1, 2].into());
            kept.insert("vol-t1".into(), [2, 3].into());
        }
        assert!(may_run(Some(&on_replicas), 2));
        assert!(!may_run(Some(&on_replicas), 1) && !may_run(Some(&on_replicas), 3));
        assert!(kept_alike("vm-t1", "vm-t1-seed") && !kept_alike("vm-t1", "vol-t1") && !kept_alike("vm-t1", "vol-unknown"));
        POOLS.lock().unwrap().insert("rs-0000test".into(), [1, 2].into());
        assert_eq!(usable_on("rs-0000test", 2), Some(true));
        assert_eq!(usable_on("rs-0000test", 3), Some(false));
        assert_eq!(usable_on("rs-0000none", 1), Some(false));
        assert_eq!(usable_on("st-0000abcd", 1), None);
    }

    #[test]
    fn where_a_volume_goes() {
        let members: Vec<String> = ["11", "22", "33", "44"].iter().map(|s| s.to_string()).collect();
        let pools = vec![("11".to_string(), 50u64 << 30), ("22".to_string(), 80 << 30), ("33".to_string(), 20 << 30)];
        // The two with the most left, and another member to break the tie.
        assert_eq!(chosen(&pools, &members, 10 << 30, 2, None).unwrap(), [("22".to_string(), true), ("11".to_string(), true), ("33".to_string(), false)]);
        // One too small for it is passed over.
        assert_eq!(chosen(&pools, &members, 30 << 30, 2, None).unwrap()[..2], [("22".to_string(), true), ("11".to_string(), true)]);
        assert!(chosen(&pools, &members, 60 << 30, 2, None).unwrap_err().contains("only 1 have it"));
        // Three copies, no node only to break the tie.
        let three = chosen(&pools, &members, 10 << 30, 3, None).unwrap();
        assert!(three.len() == 3 && three.iter().all(|(_, copy)| *copy));
        assert!(chosen(&pools[..2], &members, 1 << 30, 3, None).unwrap_err().contains("2 have one"));
        // Two nodes only: nobody breaks the tie.
        assert!(chosen(&pools[..2], &members[..2], 1 << 30, 2, None).unwrap_err().contains("third node"));
        // A disk of a node that left the cluster does not count.
        assert!(chosen(&pools, &members[1..2], 1 << 30, 2, None).unwrap_err().contains("1 have one"));
    }

    #[test]
    fn what_a_node_sees_of_a_volume() {
        // The layout: members 11 and 22 keep a copy, 33 breaks the tie.
        let l = layout(2);
        // Member 22, with 11 gone and 33 there: it may write, and 11 cannot.
        let taker = json!({
            "name": "caiman-vol-0000abcd", "role": "Secondary",
            "devices": [{ "disk-state": "UpToDate", "quorum": true }],
            "connections": [
                { "peer-node-id": 0, "connection-state": "Connecting", "peer-role": "Unknown", "peer_devices": [{ "peer-disk-state": "DUnknown" }] },
                { "peer-node-id": 2, "connection-state": "Connected", "peer-role": "Secondary", "peer_devices": [{ "peer-disk-state": "Diskless" }] }
            ]
        });
        let seen = sight_of(&l, 22, &taker);
        assert!(seen.majority && seen.whole && !seen.writer && !seen.written_elsewhere);
        assert_eq!(seen.apart, BTreeSet::from([11]));
        assert_eq!(seen.joined, BTreeSet::from([33]));
        assert_eq!(seen.copies, 1);
        assert!(seen.alone.is_empty());
        // It is the one to say the volume is down to one copy: 11, which
        // comes first, is not among those it sees.
        assert!(says_few(&l, 22, &seen));
        // The node that breaks the tie keeps no copy: it never takes.
        let tie = json!({ "role": "Secondary", "devices": [{ "disk-state": "Diskless", "quorum": true }], "connections": [{ "peer-node-id": 1, "connection-state": "Connected", "peer-role": "Secondary", "peer_devices": [{ "peer-disk-state": "UpToDate" }] }] });
        let seen = sight_of(&l, 33, &tie);
        assert!(seen.majority && !seen.whole);
        assert_eq!(seen.copies, 1);
        assert!(!says_few(&l, 33, &seen), "22, which it sees, comes before it");
        // Member 11, cut off with the machine running: no majority, and
        // DRBD has given up on 22.
        let cut = json!({
            "role": "Primary",
            "devices": [{ "disk-state": "UpToDate", "quorum": false }],
            "connections": [
                { "peer-node-id": 1, "connection-state": "StandAlone", "peer-role": "Unknown", "peer_devices": [{ "peer-disk-state": "DUnknown" }] },
                { "peer-node-id": 2, "connection-state": "Connecting", "peer-role": "Unknown", "peer_devices": [{ "peer-disk-state": "DUnknown" }] }
            ]
        });
        let seen = sight_of(&l, 11, &cut);
        assert!(!seen.majority && seen.writer);
        assert_eq!(seen.alone, vec![(1, 22)]);
        assert_eq!(seen.apart, BTreeSet::from([22, 33]));
        assert!(!says_few(&l, 11, &seen), "a node without most of them says nothing of the volume");
        // All there, the machine on 11: two copies, nothing to say.
        let whole = json!({
            "role": "Secondary",
            "devices": [{ "disk-state": "UpToDate", "quorum": true }],
            "connections": [
                { "peer-node-id": 0, "connection-state": "Connected", "peer-role": "Primary", "peer_devices": [{ "peer-disk-state": "UpToDate" }] },
                { "peer-node-id": 2, "connection-state": "Connected", "peer-role": "Secondary", "peer_devices": [{ "peer-disk-state": "Diskless" }] }
            ]
        });
        let seen = sight_of(&l, 22, &whole);
        assert_eq!(seen.copies, 2);
        assert!(seen.written_elsewhere && seen.apart.is_empty() && !says_few(&l, 22, &seen));
        // The other copy catching up: one copy, and the writer says so.
        let behind = json!({
            "role": "Primary",
            "devices": [{ "disk-state": "UpToDate", "quorum": true }],
            "connections": [
                { "peer-node-id": 1, "connection-state": "Connected", "peer-role": "Secondary", "peer_devices": [{ "peer-disk-state": "Inconsistent" }] },
                { "peer-node-id": 2, "connection-state": "Connected", "peer-role": "Secondary", "peer_devices": [{ "peer-disk-state": "Diskless" }] }
            ]
        });
        let seen = sight_of(&l, 11, &behind);
        assert_eq!(seen.copies, 1);
        assert!(says_few(&l, 11, &seen));
    }

    #[test]
    fn a_lost_node_is_known_not_to_write_only_by_the_side_that_may() {
        let put = |volume: &str, sight: Sight, at: Instant| {
            let majority = sight.majority;
            SEEN.lock().unwrap().insert(
                volume.to_string(),
                Seen { sight, at, without_since: (!majority).then_some(at), with_since: majority.then_some(at), tried: BTreeMap::new(), alone_since: BTreeMap::new(), said_alone: BTreeSet::new(), few_since: None, said_few: false },
            );
        };
        let now = Instant::now();
        let good = Sight { majority: true, whole: true, apart: BTreeSet::from([11]), ..Default::default() };
        put("vm-gone1", good.clone(), now);
        put("vm-gone1-seed", good.clone(), now);
        assert!(sees_gone("vm-gone1", 11));
        assert!(!sees_gone("vm-gone1", 33), "a node it is joined to may be writing");
        let machine = json!({ "diskPath": "/dev/caiman-repl/rs-0000test/vm-gone1" });
        assert!(boot_let_go(Some(&machine), 11));
        assert!(with_majority(Some(&machine)).is_some());
        // Its seed not known to be let go: the machine waits.
        put("vm-gone1-seed", Sight { whole: false, ..good.clone() }, now);
        assert!(!boot_let_go(Some(&machine), 11));
        // Without most of the nodes nothing is known of the others.
        put("vm-gone2", Sight { majority: false, ..good.clone() }, now);
        assert!(!sees_gone("vm-gone2", 11));
        assert!(with_majority(Some(&json!({ "diskPath": "/dev/caiman-repl/rs-0000test/vm-gone2" }))).is_none());
        // An old look says nothing, either way.
        if let Some(long_ago) = now.checked_sub(Duration::from_secs(60)) {
            put("vm-gone3", good, long_ago);
            assert!(!sees_gone("vm-gone3", 11));
        }
        // A machine that starts from a file is not this module's to answer for.
        assert!(!boot_let_go(Some(&json!({ "diskPath": "/var/lib/caiman/shared/vm-9/disk.img" })), 11));
        assert!(with_majority(Some(&json!({ "diskPath": "/var/lib/caiman/shared/vm-9/disk.img" }))).is_none());
    }

    #[test]
    fn nothing_is_asked_of_drbd_behind_a_command_held_in_the_kernel() {
        // A process that is there (this one) stands for the one that is held.
        crate::san::STUCK.lock().unwrap().push((std::process::id(), "drbdsetup down caiman-vm-held".to_string()));
        // One that is gone is forgotten.
        crate::san::STUCK.lock().unwrap().push((u32::MAX - 7, "drbdsetup down caiman-vm-gone".to_string()));
        let held = crate::san::stuck("drbd");
        assert_eq!(held.len(), 1);
        let refused = tool("drbdsetup", &["status", "--json"], 5).unwrap_err();
        assert!(refused.contains("never returned") && refused.contains("caiman-vm-held"), "{refused}");
        crate::san::STUCK.lock().unwrap().clear();
    }

    #[test]
    fn how_the_copies_stand() {
        let status = json!({
            "name": "caiman-vol-0000abcd", "node-id": 0, "role": "Primary",
            "devices": [{ "volume": 0, "minor": 1007, "disk-state": "UpToDate", "quorum": true }],
            "connections": [
                { "peer-node-id": 1, "name": "caiman-member-22", "connection-state": "Connected", "peer-role": "Secondary",
                  "peer_devices": [{ "volume": 0, "peer-disk-state": "Inconsistent", "percent-in-sync": 41.6 }] },
                { "peer-node-id": 2, "name": "caiman-member-33", "connection-state": "Connecting", "peer-role": "Unknown", "peer_devices": [] }
            ]
        });
        let stands = described(&layout(2), 11, Some(&status));
        assert_eq!(stands[0]["state"], "up to date");
        assert_eq!(stands[0]["writer"], true);
        assert_eq!(stands[0]["majority"], true);
        assert_eq!(stands[1]["state"], "catching up, 42 %");
        assert_eq!(stands[2]["state"], "missing");
        assert_eq!(stands[2]["connection"], "Connecting");
        assert_eq!(stands[2]["copy"], false);
        // The view of a node cut off from the others weighs less.
        let alone = json!({ "devices": [{ "quorum": false }], "connections": [{ "connection-state": "Connecting" }] });
        assert!(weight_of(&status) > weight_of(&alone));
        assert!(weight_of(&json!({ "devices": [{ "quorum": true }], "connections": [{ "connection-state": "Connected" }, { "connection-state": "Connected" }] })) > weight_of(&status));
        // Not asked, or not up where it was asked.
        assert!(described(&layout(2), 11, None).iter().all(|p| p["state"] == "unknown"));
        assert_eq!(said(false, "Diskless", None), "breaks the tie");
        assert_eq!(said(true, "Diskless", None), "its copy is gone");
        assert_eq!(said(true, "Outdated", None), "behind");
    }
    #[test]
    fn a_volume_is_opened_to_two_nodes_only_when_both_copies_are_whole_and_joined() {
        let place = |node: &str, copy: bool| Place { node: node.into(), copy, ip: "10.0.0.1".into() };
        let l = Layout { volume: "v".into(), store: "rs-1".into(), number: 0, bytes: 1 << 30, places: vec![place("11", true), place("22", true), place("33", false)], ready: true, left: vec![], began_at: None };
        let status = |quorum: bool, disk: &str, state: &str, peer: &str| {
            json!({ "role": "Primary", "devices": [{ "quorum": quorum, "disk-state": disk }], "connections": [
                { "peer-node-id": 1, "connection-state": state, "peer-role": "Secondary", "peer_devices": [{ "peer-disk-state": peer }] },
                { "peer-node-id": 2, "connection-state": "Connected", "peer-role": "Secondary", "peer_devices": [{ "peer-disk-state": "Diskless" }] } ] })
        };
        assert_eq!(not_for_both(&l, 11, "22", &status(true, "UpToDate", "Connected", "UpToDate")), None);
        assert!(not_for_both(&l, 11, "22", &status(false, "UpToDate", "Connected", "UpToDate")).unwrap().contains("most of its nodes"));
        assert!(not_for_both(&l, 11, "22", &status(true, "Inconsistent", "Connected", "UpToDate")).unwrap().contains("the copy here is Inconsistent"));
        assert!(not_for_both(&l, 11, "22", &status(true, "UpToDate", "Connected", "SyncTarget")).unwrap().contains("the copy on the other node"));
        assert!(not_for_both(&l, 11, "22", &status(true, "UpToDate", "Connecting", "DUnknown")).unwrap().contains("not joined"));
        assert!(not_for_both(&l, 11, "44", &status(true, "UpToDate", "Connected", "UpToDate")).unwrap().contains("no part"));
    }

    #[test]
    fn what_drbd_shows_says_whether_a_connection_is_open_to_both_ends() {
        assert!(shows_both("    net {\n        allow-two-primaries yes;\n    }\n"));
        assert!(shows_both("  net { }\n\tallow-two-primaries\tyes;"));
        assert!(!shows_both("    net {\n        allow-two-primaries no;\n    }\n"));
        assert!(!shows_both("    net { protocol C; }\n    # allow-two-primaries yes would go here\n"));
        assert!(!shows_both(""));
    }

}
