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
//! Not here yet: starting a machine elsewhere when its node is lost (the
//! backend answers "maybe"), coming back alone from having been cut off,
//! carrying a running machine, making a lost copy again on another node.

use std::collections::BTreeMap;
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
        "# Written by Caimanos for the volume {}. Changes made here are lost.\nresource {} {{\n  options {{ quorum majority; on-no-quorum io-error; }}\n  net {{ protocol C; }}\n",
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
pub fn chosen(pools: &[(String, u64)], members: &[String], bytes: u64, copies: usize) -> std::result::Result<Vec<(String, bool)>, String> {
    let mut with_room: Vec<&(String, u64)> = pools.iter().filter(|(node, left)| members.contains(node) && *left >= bytes).collect();
    with_room.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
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

fn tool(program: &str, args: &[&str], limit: u64) -> std::result::Result<String, String> {
    crate::san::run_for(program, args, Duration::from_secs(limit))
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
    Ok(())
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
    if status_here(volume).is_some() {
        tool("drbdsetup", &["down", &resource(volume)], 60).map_err(|why| format!("DRBD could not take the volume down (is it open?): {why}"))?;
    }
    for lv in [volume.to_string(), format!("{volume}-md")] {
        if has_volume(store, &lv) {
            tool("lvremove", &["-f", &format!("{}/{lv}", vg(store))], 120).map_err(|why| format!("the logical volume {lv} could not be removed: {why}"))?;
        }
    }
    let _ = std::fs::remove_file(conf_of(volume));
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
            other => Err(format!("there is no part called {other}")),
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
        return not_now(format!("the store {} still has volumes: delete them first", store.name));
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

async fn placed(cluster: &Cluster, store: &Store, name: String, bytes: u64, copies: usize, tenant: Option<String>) -> Result<Volume> {
    let members = cluster.status().members;
    let promised = promised(cluster, &store.id).await;
    let left: Vec<(String, u64)> = pools(cluster, &store.id).await.into_iter().map(|p| (p.node.clone(), p.bytes.saturating_sub(promised.get(&p.node).copied().unwrap_or(0)))).collect();
    let ids: Vec<String> = members.iter().map(|m| m.id.to_string()).collect();
    let chosen = chosen(&left, &ids, bytes + metadata_bytes(bytes), copies).map_err(Refusal::NotNow)?;
    let mut places = Vec::new();
    for (node, copy) in chosen {
        let addr = members.iter().find(|m| m.id.to_string() == node).map(|m| m.addr.clone()).unwrap_or_default();
        let Some(ip) = ip_of(&addr) else {
            return Err(Refusal::NotNow(format!("the address of {} cannot be worked out from {addr}", node_called(cluster, &node).await)).into());
        };
        places.push(Place { node, copy, ip });
    }
    let id = crate::volumes::fresh_id();
    let mut layout = Layout { volume: id.clone(), store: store.id.clone(), number: next_number(cluster).await?, bytes, places, ready: false, left: Vec::new(), began_at: Some(Utc::now()) };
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
    let Some(layout) = layout(cluster, &volume.id).await else { return json!({}) };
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
    let wanted: Vec<String> = state.disks.iter().filter(|d| d.path.starts_with("/dev/drbd")).filter_map(|d| d.volume.clone()).collect();
    if wanted.is_empty() {
        return Ok(());
    }
    if arriving {
        return Err(Refusal::NotNow(format!("{} has a replicated volume, and a running machine is not carried with one yet", state.name)).into());
    }
    let Some(cluster) = crate::cluster::current().await else { anyhow::bail!("{} has a replicated volume, and this node is in no cluster", state.name) };
    let me = cluster.id();
    for volume in wanted {
        let Some(layout) = layout(&cluster, &volume).await else {
            return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which the record does not know", state.name)).into());
        };
        if layout.place_of(me).is_none() {
            let nodes = names_of(&cluster, &layout).await;
            return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which is kept on {nodes} and not on this node", state.name)).into());
        }
        let stands = off(move || {
            drbd_here()?;
            written(&layout, me)?;
            if status_here(&layout.volume).is_none() {
                tool("drbdadm", &["up", &resource(&layout.volume)], 120).map_err(|why| format!("DRBD could not bring it up: {why}"))?;
            }
            let began = Instant::now();
            loop {
                let status = status_here(&layout.volume);
                let device = status.as_ref().map(|s| s["devices"][0].clone()).unwrap_or(Value::Null);
                let mine = layout.place_of(me).is_some_and(|(_, p)| p.copy);
                let usable = device["quorum"] == json!(true) && (!mine || device["disk-state"] == "UpToDate" || began.elapsed() > Duration::from_secs(5));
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
        })
        .await;
        if let Err(why) = stands {
            return Err(Refusal::NotNow(format!("{} has the replicated volume {volume}, which cannot be used here now: {why}", state.name)).into());
        }
    }
    Ok(())
}

async fn names_of(cluster: &Cluster, layout: &Layout) -> String {
    let mut names = Vec::new();
    for place in &layout.places {
        names.push(node_called(cluster, &place.node).await);
    }
    names.join(", ")
}

// ---- for the life of the API ---------------------------------------------------------------

/// Keep this node's part of every volume up, and take down its part of
/// those that are going.
async fn round(cluster: &Cluster) {
    let me = cluster.id();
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
    fn where_a_volume_goes() {
        let members: Vec<String> = ["11", "22", "33", "44"].iter().map(|s| s.to_string()).collect();
        let pools = vec![("11".to_string(), 50u64 << 30), ("22".to_string(), 80 << 30), ("33".to_string(), 20 << 30)];
        // The two with the most left, and another member to break the tie.
        assert_eq!(chosen(&pools, &members, 10 << 30, 2).unwrap(), [("22".to_string(), true), ("11".to_string(), true), ("33".to_string(), false)]);
        // One too small for it is passed over.
        assert_eq!(chosen(&pools, &members, 30 << 30, 2).unwrap()[..2], [("22".to_string(), true), ("11".to_string(), true)]);
        assert!(chosen(&pools, &members, 60 << 30, 2).unwrap_err().contains("only 1 have it"));
        // Three copies, no node only to break the tie.
        let three = chosen(&pools, &members, 10 << 30, 3).unwrap();
        assert!(three.len() == 3 && three.iter().all(|(_, copy)| *copy));
        assert!(chosen(&pools[..2], &members, 1 << 30, 3).unwrap_err().contains("2 have one"));
        // Two nodes only: nobody breaks the tie.
        assert!(chosen(&pools[..2], &members[..2], 1 << 30, 2).unwrap_err().contains("third node"));
        // A disk of a node that left the cluster does not count.
        assert!(chosen(&pools, &members[1..2], 1 << 30, 2).unwrap_err().contains("1 have one"));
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
}
