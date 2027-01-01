//! What the nodes see of a SAN, and how they are connected to it.
//!
//! A LUN is known by its WWID, which is the same on every node and over
//! every path; the name of the device (`sdc`) is neither. Each member says
//! in the cluster's record, under `node/<id>/san`, what it sees: its
//! iSCSI initiator name, the WWPNs of its Fibre Channel ports, its iSCSI
//! sessions, and every LUN with the paths to it.
//!
//! An iSCSI target is entered once, under `san/targets/<id>`, and every
//! member logs in to each of its portals by itself: when it sees the
//! entry, and again whenever it finds a session missing. A session it
//! opened for an entry that is gone, it closes. Sessions that somebody
//! opened by hand for a target the cluster does not know are left alone.
//!
//! Fibre Channel needs no connecting from here: the array and the switches
//! decide what a port sees. Its ports and LUNs are read the same way.
//!
//! Multipath: a node that has no `/etc/multipath.conf` is given a small
//! one. One that has its own is never touched.
//!
//! Nothing here writes to a LUN. Stores on LUNs come next.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::Path as UrlPath;
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};
use crate::registry::{self, Refusal};

const KEY: &str = "san/targets/";
const RESCAN: &str = "san/rescan";
/// The first line of the multipath configuration this module writes.
const OURS: &str = "# Written by Caimanos because this node had no multipath.conf.";
const EVERY: Duration = Duration::from_secs(30);

/// One iSCSI target of the cluster.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    /// `tg-1a2b3c4d`.
    pub id: String,
    pub name: String,
    pub iqn: String,
    /// `address:port`, each one a way to the same target.
    pub portals: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chap_user: Option<String>,
    /// Kept in the record, where the members read it. No answer of the API
    /// carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chap_secret: Option<String>,
    pub created_at: DateTime<Utc>,
}

// ---- what is asked of the node -----------------------------------------------------

pub(crate) fn sys() -> PathBuf {
    std::env::var_os("CAIMAN_SYS_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/sys"))
}

fn kept() -> PathBuf {
    std::env::var_os("CAIMAN_SAN_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/san"))
}

fn multipath_conf() -> PathBuf {
    std::env::var_os("CAIMAN_MULTIPATH_CONF").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/etc/multipath.conf"))
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).map(|all| all.flatten().map(|d| d.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    names.sort();
    names
}

pub(crate) fn installed(program: &str) -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(stand_in) = STAND_INS.lock().unwrap().as_ref().map(|dir| dir.join(program)).filter(|p| p.exists()) {
        return Some(stand_in);
    }
    ["/usr/sbin", "/sbin", "/usr/bin", "/bin", "/lib/udev", "/usr/lib/udev"].iter().map(|dir| Path::new(dir).join(program)).find(|p| p.exists())
}

/// For tests: a directory whose programs stand in for the node's.
#[cfg(test)]
pub(crate) static STAND_INS: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Commands that did not end when killed, with their process: held inside
/// the kernel. They stay until the node is restarted.
pub(crate) static STUCK: std::sync::Mutex<Vec<(u32, String)>> = std::sync::Mutex::new(Vec::new());

/// Those of them that are still there, whose command begins with `what`.
pub(crate) fn stuck(what: &str) -> Vec<(u32, String)> {
    let mut all = STUCK.lock().unwrap();
    all.retain(|(pid, _)| std::path::Path::new(&format!("/proc/{pid}")).exists());
    all.iter().filter(|(_, command)| command.starts_with(what)).cloned().collect()
}

/// Run a command that may never return; what it wrote, or why it failed.
pub(crate) fn run_for(program: &str, args: &[&str], limit: Duration) -> Result<String, String> {
    use std::io::Read;
    let Some(path) = installed(program) else { return Err(format!("{program} is not installed on this node")) };
    let mut child = std::process::Command::new(path)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program} could not be run: {e}"))?;
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let (mut out, mut err) = (String::new(), String::new());
                if let Some(mut pipe) = child.stdout.take() {
                    let _ = pipe.read_to_string(&mut out);
                }
                if let Some(mut pipe) = child.stderr.take() {
                    let _ = pipe.read_to_string(&mut err);
                }
                return if status.success() { Ok(out) } else { Err(err.trim().lines().last().or(out.trim().lines().last()).unwrap_or("it failed and said nothing").to_string()) };
            }
            Ok(None) if began.elapsed() >= limit => {
                let _ = child.kill();
                // Killed, it is gone in a moment, unless it is held inside
                // the kernel, where no signal reaches it: waiting for that
                // one would hold this thread for as long as the node is up.
                let killed = Instant::now();
                while killed.elapsed() < Duration::from_secs(3) {
                    if !matches!(child.try_wait(), Ok(None)) {
                        return Err(format!("no answer in {} s", limit.as_secs()));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                STUCK.lock().unwrap().push((child.id(), format!("{program} {}", args.join(" "))));
                return Err(format!("no answer in {} s, and it does not end when killed: it is held inside the kernel", limit.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The name this node gives itself to an iSCSI target.
fn initiator() -> Option<String> {
    let dir = std::env::var_os("CAIMAN_ISCSI_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/etc/iscsi"));
    read(dir.join("initiatorname.iscsi"))?.lines().find_map(|l| l.trim().strip_prefix("InitiatorName=").map(|n| n.trim().to_string()))
}

/// `0x21000024ff3dc0a5` as it is written on an array: `21:00:00:24:ff:3d:c0:a5`.
fn wwpn(raw: &str) -> String {
    let hex = raw.trim().trim_start_matches("0x");
    hex.as_bytes().chunks(2).map(|pair| String::from_utf8_lossy(pair).into_owned()).collect::<Vec<_>>().join(":")
}

/// This node's Fibre Channel ports.
fn fc_ports() -> Vec<Value> {
    let dir = sys().join("class/fc_host");
    names_in(&dir)
        .into_iter()
        .filter_map(|host| {
            let name = read(dir.join(&host).join("port_name"))?;
            Some(json!({
                "host": host,
                "wwpn": wwpn(&name),
                "state": read(dir.join(&host).join("port_state")),
                "speed": read(dir.join(&host).join("speed")),
            }))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
struct Session {
    number: String,
    iqn: String,
    portal: String,
    /// LOGGED_IN, FAILED, FREE.
    state: String,
}

/// This node's iSCSI sessions, whoever opened them.
fn sessions() -> Vec<Session> {
    let dir = sys().join("class/iscsi_session");
    names_in(&dir)
        .into_iter()
        .filter_map(|name| {
            let number = name.strip_prefix("session")?.to_string();
            let iqn = read(dir.join(&name).join("targetname"))?;
            let connection = sys().join(format!("class/iscsi_connection/connection{number}:0"));
            let portal = match (read(connection.join("persistent_address")), read(connection.join("persistent_port"))) {
                (Some(address), Some(port)) => format!("{address}:{port}"),
                _ => String::new(),
            };
            Some(Session { state: read(dir.join(&name).join("state")).unwrap_or_default(), number, iqn, portal })
        })
        .collect()
}

/// A WWID as the kernel gives it, written as multipath and `/dev/mapper`
/// write it.
fn wwid_as_multipath(kernel: &str) -> Option<String> {
    if let Some(naa) = kernel.strip_prefix("naa.") {
        return Some(format!("3{naa}"));
    }
    kernel.strip_prefix("eui.").map(|eui| format!("2{eui}"))
}

fn wwid_of(device: &str) -> Option<String> {
    let kernel = read(sys().join("block").join(device).join("device/wwid")).filter(|w| !w.is_empty());
    if let Some(wwid) = kernel.as_deref().and_then(wwid_as_multipath) {
        return Some(wwid);
    }
    run_for("scsi_id", &["--whitelisted", "--replace-whitespace", &format!("--device=/dev/{device}")], Duration::from_secs(5))
        .ok()
        .map(|said| said.trim().to_string())
        .filter(|w| !w.is_empty())
        .or(kernel)
}

/// The multipath device made of `device`, if there is one: (`dm-3`, its name).
fn multipath_over(device: &str) -> Option<(String, String)> {
    names_in(&sys().join("block").join(device).join("holders")).into_iter().find_map(|holder| {
        let dm = sys().join("block").join(&holder).join("dm");
        read(dm.join("uuid")).filter(|uuid| uuid.starts_with("mpath-")).and_then(|_| read(dm.join("name"))).map(|name| (holder, name))
    })
}

/// Every LUN this node sees over iSCSI or Fibre Channel, by its WWID.
/// `busy` says whether the node is using the device named.
fn luns(sessions: &[Session], busy: &dyn Fn(&str) -> bool) -> Vec<Value> {
    struct Lun {
        size: u64,
        vendor: String,
        model: String,
        transport: &'static str,
        targets: BTreeSet<String>,
        paths: Vec<Value>,
        alive: usize,
        multipath: Option<(String, String)>,
        devices: Vec<String>,
    }
    let mut all: BTreeMap<String, Lun> = BTreeMap::new();
    let block = sys().join("block");
    for device in names_in(&block).into_iter().filter(|d| d.starts_with("sd")) {
        let Ok(real) = std::fs::canonicalize(block.join(&device)) else { continue };
        let parts: Vec<String> = real.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let session = parts.iter().find_map(|p| p.strip_prefix("session").filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())));
        let rport = parts.iter().find(|p| p.starts_with("rport-"));
        let (transport, target, via) = if let Some(number) = session {
            let found = sessions.iter().find(|s| s.number == number);
            ("iscsi", found.map(|s| s.iqn.clone()), found.map(|s| s.portal.clone()))
        } else if let Some(rport) = rport {
            let port = read(sys().join("class/fc_remote_ports").join(rport).join("port_name")).map(|p| wwpn(&p));
            ("fc", port.clone(), port)
        } else {
            continue;
        };
        let Some(wwid) = wwid_of(&device) else { continue };
        let at = block.join(&device);
        let state = read(at.join("device/state")).unwrap_or_default();
        let alive = state == "running";
        let lun = all.entry(wwid).or_insert_with(|| Lun {
            size: read(at.join("size")).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) * 512,
            vendor: read(at.join("device/vendor")).unwrap_or_default(),
            model: read(at.join("device/model")).unwrap_or_default(),
            transport,
            targets: BTreeSet::new(),
            paths: Vec::new(),
            alive: 0,
            multipath: None,
            devices: Vec::new(),
        });
        lun.targets.extend(target.clone());
        lun.paths.push(json!({ "device": device, "state": state, "alive": alive, "target": target, "via": via }));
        lun.alive += alive as usize;
        if lun.multipath.is_none() {
            lun.multipath = multipath_over(&device);
        }
        lun.devices.push(device);
    }
    all.into_iter()
        .map(|(wwid, lun)| {
            // A device none of whose paths answers is not opened to ask:
            // multipath may hold the question for as long as it retries.
            let in_use = (lun.alive > 0).then(|| match &lun.multipath {
                Some((dm, _)) => busy(dm) || lun.devices.iter().any(|d| names_in(&block.join(d).join("holders")).iter().any(|h| h != dm)),
                None => lun.devices.iter().any(|d| busy(d)),
            });
            json!({
                "wwid": wwid,
                "sizeBytes": lun.size,
                "vendor": lun.vendor,
                "model": lun.model,
                "transport": lun.transport,
                "targets": lun.targets,
                "paths": lun.paths,
                "pathsAlive": lun.alive,
                "pathsDown": lun.paths.len() - lun.alive,
                "multipath": lun.multipath.as_ref().map(|(_, name)| name.clone()),
                "device": match &lun.multipath {
                    Some((_, name)) => format!("/dev/mapper/{name}"),
                    None => format!("/dev/{}", lun.devices[0]),
                },
                "inUse": in_use,
            })
        })
        .collect()
}

/// Whether the node is using `/dev/<device>`: the kernel is who is asked,
/// and the machines of this node that were given it.
fn busy(device: &str) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    let path = PathBuf::from(format!("/dev/{device}"));
    if matches!(std::fs::OpenOptions::new().read(true).custom_flags(libc::O_EXCL | libc::O_NONBLOCK).open(&path), Err(e) if e.raw_os_error() == Some(libc::EBUSY)) {
        return true;
    }
    crate::vm::state::VmState::list_all()
        .iter()
        .flat_map(|vm| vm.disks.iter())
        .filter(|d| d.device)
        .any(|d| std::fs::canonicalize(&d.path).map(|real| real == path).unwrap_or(false))
}

fn conf_text() -> String {
    format!(
        "{OURS}\n\
         # Caimanos leaves this file alone from now on; change it as you need.\n\
         defaults {{\n\
         \x20   user_friendly_names no\n\
         \x20   find_multipaths     yes\n\
         \x20   polling_interval    5\n\
         \x20   no_path_retry       12\n\
         }}\n"
    )
}

/// How multipath stands on this node. With `wanted`, a node that has the
/// tools and no configuration is given one, and its daemon started.
fn multipath(wanted: bool, news: &mut Vec<(Level, String)>) -> Value {
    if installed("multipath").is_none() {
        return json!({ "installed": false, "config": "none", "running": false, "note": "multipath-tools is not installed on this node" });
    }
    let conf = multipath_conf();
    let mut config = match read(&conf) {
        Some(text) if text.starts_with(OURS) => "caimanos",
        Some(_) => "administrator",
        None => "none",
    };
    let active = || run_for("systemctl", &["is-active", "--quiet", "multipathd"], Duration::from_secs(5)).is_ok();
    let mut running = active();
    let mut said = None;
    if wanted && config == "none" {
        let tmp = conf.with_extension("conf.caimanos");
        match std::fs::write(&tmp, conf_text()).and_then(|()| std::fs::rename(&tmp, &conf)) {
            Ok(()) => {
                config = "caimanos";
                let started = run_for("systemctl", &["enable", "--now", "multipathd"], Duration::from_secs(20)).and_then(|_| run_for("multipathd", &["reconfigure"], Duration::from_secs(20)));
                match started {
                    Ok(_) => news.push((Level::Info, format!("This node had no {}; Caimanos wrote a small one and multipath is running with it.", conf.display()))),
                    Err(why) => news.push((Level::Error, format!("Caimanos wrote {} on this node and multipath did not take it: {why}.", conf.display()))),
                }
                running = active();
            }
            Err(e) => said = Some(format!("{} could not be written: {e}", conf.display())),
        }
    } else if wanted && config == "caimanos" && !running {
        let _ = run_for("systemctl", &["start", "multipathd"], Duration::from_secs(20));
        running = active();
    }
    let note = said.or_else(|| match (config, running) {
        ("administrator", _) => Some(format!("{} is the administrator's; Caimanos does not touch it", conf.display())),
        (_, false) => Some("multipathd is not running".to_string()),
        _ => None,
    });
    json!({ "installed": true, "config": config, "running": running, "note": note })
}

// ---- iSCSI ----------------------------------------------------------------------

fn iscsiadm(args: &[&str], limit: u64) -> Result<String, String> {
    run_for("iscsiadm", args, Duration::from_secs(limit))
}

/// What a `sendtargets` answer says: (portal, iqn) of each line.
fn discovered(answer: &str) -> Vec<(String, String)> {
    answer
        .lines()
        .filter_map(|line| {
            let (portal, iqn) = line.trim().split_once(' ')?;
            Some((portal.split(',').next()?.to_string(), iqn.trim().to_string()))
        })
        .filter(|(portal, iqn)| !portal.is_empty() && !iqn.is_empty())
        .collect()
}

/// The targets behind a portal, asked without keeping anything of it.
fn discover(portal: &str) -> Result<Vec<String>, String> {
    let answer = iscsiadm(&["-m", "discovery", "-t", "sendtargets", "-p", portal, "-o", "nonpersistent"], 30)?;
    let mut found: Vec<String> = discovered(&answer).into_iter().map(|(_, iqn)| iqn).collect();
    found.sort();
    found.dedup();
    Ok(found)
}

/// Enter the way to `target` by `portal` in this node's iSCSI records, so
/// that it is taken again when the node starts, and log in.
fn log_in(target: &Target, portal: &str, logged: bool) -> Result<(), String> {
    let node = ["-m", "node", "-T", target.iqn.as_str(), "-p", portal];
    let with = |more: &[&str], limit: u64| iscsiadm(&[&node[..], more].concat(), limit);
    let set = |name: &str, value: &str| with(&["-o", "update", "-n", name, "-v", value], 10).map(|_| ());
    if with(&["-o", "show"], 10).is_err() {
        with(&["-o", "new"], 10)?;
    }
    set("node.startup", "automatic")?;
    // A portal that does not answer is given up on in seconds, not minutes:
    // it is tried again on the next round anyway.
    let _ = set("node.conn[0].timeo.login_timeout", "10");
    let _ = set("node.session.initial_login_retry_max", "2");
    if target.portals.len() > 1 {
        // With another way to the LUN, a way that stopped answering fails
        // soon and what was sent by it goes by the other.
        let _ = set("node.session.timeo.replacement_timeout", "15");
    }
    match (&target.chap_user, &target.chap_secret) {
        (Some(user), Some(secret)) => {
            set("node.session.auth.authmethod", "CHAP")?;
            set("node.session.auth.username", user)?;
            set("node.session.auth.password", secret)?;
        }
        _ => set("node.session.auth.authmethod", "None")?,
    }
    if logged {
        return Ok(());
    }
    with(&["--login"], 45).map(|_| ())
}

fn log_out(iqn: &str, portal: &str) -> Result<(), String> {
    let node = ["-m", "node", "-T", iqn, "-p", portal];
    let out = iscsiadm(&[&node[..], &["--logout"]].concat(), 30);
    let _ = iscsiadm(&[&node[..], &["-o", "delete"]].concat(), 10);
    out.map(|_| ())
}

/// The ways (iqn, portal) this node entered for the cluster.
fn entered_here() -> BTreeSet<(String, String)> {
    read(kept().join("entered.json")).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn keep_entered(ways: &BTreeSet<(String, String)>) {
    let dir = kept();
    let written = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join("entered.json.new"), serde_json::to_vec(ways).unwrap_or_default()))
        .and_then(|()| std::fs::rename(dir.join("entered.json.new"), dir.join("entered.json")));
    if let Err(e) = written {
        warn!("san: what this node entered could not be written down: {e}");
    }
}

/// Why each way that could not be taken could not, as last seen.
static FAILED: Mutex<BTreeMap<(String, String), String>> = Mutex::new(BTreeMap::new());

/// Log in where the cluster's targets say and this node is not logged in,
/// and out of what it entered for a target that is gone.
fn tend(targets: &[Target], news: &mut Vec<(Level, String)>) {
    let open = sessions();
    let mut mine = entered_here();
    let before = mine.clone();
    let mut wanted = BTreeSet::new();
    for target in targets {
        for portal in &target.portals {
            let way = (target.iqn.clone(), portal.clone());
            wanted.insert(way.clone());
            let session = open.iter().find(|s| s.iqn == target.iqn && &s.portal == portal);
            let logged = session.is_some();
            if let (Some(session), true) = (session, mine.contains(&way)) {
                if session.state == "LOGGED_IN" {
                    if FAILED.lock().unwrap().remove(&way).is_some() {
                        news.push((Level::Info, format!("This node is logged in to the target {} by {portal} again.", target.name)));
                    }
                } else {
                    // The node's iSCSI service keeps trying a session that
                    // broke; there is nothing to add to that but the news.
                    let why = format!("the session is {}, and the node keeps trying it", session.state);
                    if FAILED.lock().unwrap().insert(way.clone(), why.clone()).is_none() {
                        news.push((Level::Error, format!("This node lost the target {} ({}) by {portal}: {why}.", target.name, target.iqn)));
                    }
                }
                continue;
            }
            let was = FAILED.lock().unwrap().get(&way).cloned();
            match log_in(target, portal, logged) {
                Ok(()) => {
                    mine.insert(way.clone());
                    FAILED.lock().unwrap().remove(&way);
                    info!("san: logged in to {} by {portal}", target.iqn);
                    news.push((Level::Info, format!("This node logged in to the target {} ({}) by {portal}.", target.name, target.iqn)));
                }
                Err(why) => {
                    // Entered all the same: the node's own iSCSI service
                    // tries it when it starts, and it is this node's to
                    // take away when the target goes.
                    mine.insert(way.clone());
                    if was.as_deref() != Some(why.as_str()) {
                        news.push((Level::Error, format!("This node could not log in to the target {} ({}) by {portal}: {why}. It is tried again every half minute.", target.name, target.iqn)));
                    }
                    FAILED.lock().unwrap().insert(way, why);
                }
            }
        }
    }
    let gone: Vec<(String, String)> = mine.iter().filter(|way| !wanted.contains(*way)).cloned().collect();
    if !gone.is_empty() {
        let seen = luns(&sessions(), &busy);
        for way in gone {
            let (iqn, portal) = &way;
            let of_it = |lun: &&Value| lun["targets"].as_array().is_some_and(|t| t.iter().any(|t| t == iqn));
            if let Some(lun) = seen.iter().filter(of_it).find(|lun| lun["inUse"] != json!(false)) {
                let why = format!("the LUN {} is in use here", lun["wwid"].as_str().unwrap_or("?"));
                if FAILED.lock().unwrap().insert(way.clone(), why.clone()).as_deref() != Some(why.as_str()) {
                    news.push((Level::Warn, format!("The target {iqn} is no longer the cluster's, and this node stays logged in to it by {portal}: {why}.")));
                }
                continue;
            }
            // The multipath devices over nothing but this target go first,
            // or they would be left waiting for paths that never return.
            if !mine.iter().any(|(other, at)| other == iqn && at != portal) {
                for lun in seen.iter().filter(of_it).filter(|lun| lun["targets"].as_array().is_some_and(|t| t.len() == 1)) {
                    if let Some(name) = lun["multipath"].as_str() {
                        let _ = run_for("multipath", &["-f", name], Duration::from_secs(20));
                    }
                }
            }
            match log_out(iqn, portal) {
                Ok(()) => news.push((Level::Info, format!("The target {iqn} is no longer the cluster's; this node logged out of it by {portal}."))),
                Err(why) if open.iter().any(|s| &s.iqn == iqn && &s.portal == portal) => {
                    warn!("san: logging out of {iqn} by {portal}: {why}");
                    continue;
                }
                Err(_) => {}
            }
            FAILED.lock().unwrap().remove(&way);
            mine.remove(&way);
        }
    }
    FAILED.lock().unwrap().retain(|way, _| mine.contains(way));
    if mine != before {
        keep_entered(&mine);
    }
}

/// Have the kernel look again for LUNs behind what this node is connected to.
fn rescan() {
    if !sessions().is_empty() {
        let _ = iscsiadm(&["-m", "session", "--rescan"], 30);
    }
    for host in names_in(&sys().join("class/fc_host")) {
        let _ = std::fs::write(sys().join("class/scsi_host").join(&host).join("scan"), "- - -");
    }
    // The devices appear a moment after the scan returns.
    std::thread::sleep(Duration::from_secs(2));
}

/// What this node sees, as it says it in the record. With `act`, a node
/// that has something of a SAN and no multipath configuration is given one.
fn inventory(act: bool, has_targets: bool, news: &mut Vec<(Level, String)>) -> Value {
    let open = sessions();
    let seen = luns(&open, &busy);
    let ports = fc_ports();
    let multipath = multipath(act && (has_targets || !seen.is_empty() || !ports.is_empty()), news);
    let failures: Vec<Value> = FAILED.lock().unwrap().iter().map(|((iqn, portal), why)| json!({ "target": iqn, "portal": portal, "why": why })).collect();
    json!({
        "initiator": initiator(),
        "iscsiInstalled": installed("iscsiadm").is_some(),
        "fcPorts": ports,
        "sessions": open.iter().map(|s| json!({ "target": s.iqn, "portal": s.portal, "state": s.state })).collect::<Vec<_>>(),
        "multipath": multipath,
        "luns": seen,
        "failures": failures,
    })
}

async fn targets(cluster: &Cluster) -> Vec<Target> {
    let mut all: Vec<Target> = cluster.list(KEY).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect();
    all.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    all
}

async fn rescan_asked(cluster: &Cluster) -> Option<String> {
    cluster.get(RESCAN).await.and_then(|v| v.as_str().map(str::to_string))
}

/// Runs for the life of the API.
pub async fn run() {
    let mut said: Option<Value> = None;
    let mut last: Option<Instant> = None;
    let mut seen: Option<(Vec<Target>, Option<String>)> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let Some(cluster) = crate::cluster::current().await else {
            (said, last, seen) = (None, None, None);
            continue;
        };
        let now = (targets(&cluster).await, rescan_asked(&cluster).await);
        if seen.as_ref() == Some(&now) && last.is_some_and(|at| at.elapsed() < EVERY) {
            continue;
        }
        let again = seen.as_ref().is_some_and(|(_, asked)| asked != &now.1);
        let (all, asked) = now.clone();
        let done = tokio::task::spawn_blocking(move || {
            let mut news = Vec::new();
            tend(&all, &mut news);
            if again {
                rescan();
            }
            (inventory(true, !all.is_empty(), &mut news), news)
        })
        .await;
        let Ok((mut mine, news)) = done else { continue };
        for (level, text) in news {
            note(level, None, text);
        }
        // Which request to look again this answers, for whoever waits for it.
        mine["rescan"] = json!(asked);
        if said.as_ref() != Some(&mine) {
            let mut written = mine.clone();
            written["asOf"] = json!(Utc::now());
            if cluster.write(Command::Put { key: format!("node/{}/san", cluster.id()), value: written }).await.is_ok() {
                said = Some(mine);
            }
        }
        (last, seen) = (Some(Instant::now()), Some(now));
    }
}

// ---- over HTTP ---------------------------------------------------------------------

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn invalid(why: impl Into<String>) -> Response {
    refused(Refusal::Invalid(why.into()).into())
}

fn not_now(why: impl Into<String>) -> Response {
    refused(Refusal::NotNow(why.into()).into())
}

async fn here() -> Value {
    tokio::task::spawn_blocking(|| inventory(false, false, &mut Vec::new())).await.unwrap_or_else(|_| json!({}))
}

/// What every member sees: this one as it is now, the others as they last said.
pub(crate) async fn on_the_nodes(cluster: &Cluster) -> Vec<Value> {
    let mut nodes = Vec::new();
    for member in cluster.status().members {
        let seen = if member.id == cluster.id() { Some(here().await) } else { cluster.get(&format!("node/{}/san", member.id)).await };
        let mut shown = seen.unwrap_or_else(|| json!({ "silent": true, "luns": [], "sessions": [], "fcPorts": [], "failures": [] }));
        shown["node"] = json!(registry::node_name(cluster, member.id).await);
        shown["nodeId"] = json!(member.id.to_string());
        nodes.push(shown);
    }
    nodes
}

/// `GET /api/san/nodes`.
pub async fn nodes() -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        let mut alone = here().await;
        alone["node"] = json!("this node");
        return Json(json!({ "clustered": false, "nodes": [alone] })).into_response();
    };
    Json(json!({ "clustered": true, "nodes": on_the_nodes(&cluster).await })).into_response()
}

/// Every LUN any node sees, with who sees it and by how many paths.
fn by_wwid(nodes: &[Value]) -> Vec<Value> {
    let mut all: BTreeMap<String, Value> = BTreeMap::new();
    for node in nodes {
        for lun in node["luns"].as_array().into_iter().flatten() {
            let Some(wwid) = lun["wwid"].as_str() else { continue };
            let one = all.entry(wwid.to_string()).or_insert_with(|| {
                json!({
                    "wwid": wwid, "sizeBytes": lun["sizeBytes"], "vendor": lun["vendor"], "model": lun["model"],
                    "transport": lun["transport"], "targets": lun["targets"], "onNodes": [],
                })
            });
            if let Some(on) = one["onNodes"].as_array_mut() {
                on.push(json!({
                    "node": node["node"], "nodeId": node["nodeId"], "pathsAlive": lun["pathsAlive"], "pathsDown": lun["pathsDown"],
                    "multipath": lun["multipath"], "device": lun["device"], "inUse": lun["inUse"],
                }));
            }
        }
    }
    all.into_values()
        .map(|mut lun| {
            let seen = lun["onNodes"].as_array().map(Vec::len).unwrap_or(0);
            lun["seenBy"] = json!(seen);
            lun["nodes"] = json!(nodes.len());
            lun["everywhere"] = json!(seen == nodes.len());
            lun
        })
        .collect()
}

/// `GET /api/san/luns`.
pub async fn all_luns() -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        let mut alone = here().await;
        alone["node"] = json!("this node");
        return Json(json!({ "clustered": false, "luns": by_wwid(&[alone]) })).into_response();
    };
    Json(json!({ "clustered": true, "luns": by_wwid(&on_the_nodes(&cluster).await) })).into_response()
}

/// A target as an answer carries it: without its secret.
fn shown(target: &Target, nodes: &[Value]) -> Value {
    let on: Vec<Value> = nodes
        .iter()
        .map(|node| {
            let of_it = |all: &Value, key: &str| -> Vec<Value> { all.as_array().into_iter().flatten().filter(|one| one[key] == json!(target.iqn)).cloned().collect() };
            let sessions = of_it(&node["sessions"], "target");
            json!({
                "node": node["node"], "nodeId": node["nodeId"],
                "loggedIn": sessions.iter().filter(|s| s["state"] == "LOGGED_IN").count(),
                "sessions": sessions,
                "failures": of_it(&node["failures"], "target"),
            })
        })
        .collect();
    json!({
        "id": target.id, "name": target.name, "iqn": target.iqn, "portals": target.portals,
        "chap": target.chap_secret.is_some(), "chapUser": target.chap_user, "createdAt": target.created_at,
        "onNodes": on,
    })
}

/// `GET /api/san/targets`.
pub async fn list_targets() -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return Json(json!({ "clustered": false, "targets": [] })).into_response();
    };
    let nodes = on_the_nodes(&cluster).await;
    let all: Vec<Value> = targets(&cluster).await.iter().map(|t| shown(t, &nodes)).collect();
    Json(json!({ "clustered": true, "targets": all })).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRequest {
    pub name: String,
    pub portals: Vec<String>,
    #[serde(default)]
    pub iqn: Option<String>,
    #[serde(default)]
    pub chap_user: Option<String>,
    #[serde(default)]
    pub chap_secret: Option<String>,
}

/// `10.0.0.5` or `10.0.0.5:3261`, as `10.0.0.5:3260` or `10.0.0.5:3261`.
fn portal_of(asked: &str) -> Result<String, String> {
    let asked = asked.trim();
    let (address, port) = asked.split_once(':').unwrap_or((asked, "3260"));
    let address: std::net::Ipv4Addr = address.parse().map_err(|_| format!("a portal is an IPv4 address, with a port if it is not 3260: {asked:?} is not"))?;
    let port: u16 = port.parse().ok().filter(|p| *p != 0).ok_or_else(|| format!("{asked:?} has no port a portal can have"))?;
    Ok(format!("{address}:{port}"))
}

fn iqn_refused(iqn: &str) -> Option<String> {
    let known = ["iqn.", "eui.", "naa."].iter().any(|start| iqn.starts_with(start));
    let plain = iqn.len() <= 223 && iqn.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | ':' | '-' | '_'));
    (!known || !plain).then(|| format!("{iqn:?} is not the name of an iSCSI target: those begin with iqn., eui. or naa. and are lower-case letters, digits, dots, colons and hyphens"))
}

fn chap_refused(what: &str, value: &str, shortest: usize) -> Option<String> {
    let plain = value.chars().all(|c| c.is_ascii_graphic()) && !value.starts_with('-');
    (!plain || value.len() < shortest || value.len() > 255).then(|| format!("the CHAP {what} is {shortest} to 255 letters, digits and signs, without spaces, and does not begin with a hyphen"))
}

/// `POST /api/san/targets`: this member logs in first. Only a target it
/// could reach by one portal at least is entered.
pub async fn add_target(Json(req): Json<AddRequest>) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return invalid("this node is in no cluster; a target is entered for a cluster, whose nodes all log in to it");
    };
    let name = req.name.trim().to_string();
    if let Some(why) = crate::volumes::name_refused(&name).map(|w| w.replace("a volume's name", "a target's name")) {
        return invalid(why);
    }
    let mut portals = Vec::new();
    for asked in &req.portals {
        match portal_of(asked) {
            Ok(portal) if portals.contains(&portal) => {}
            Ok(portal) => portals.push(portal),
            Err(why) => return invalid(why),
        }
    }
    if portals.is_empty() {
        return invalid("a target has one portal at least: the address its server listens on");
    }
    let chap = match (req.chap_user.as_deref().map(str::trim).filter(|u| !u.is_empty()), req.chap_secret.as_deref().filter(|s| !s.is_empty())) {
        (None, None) => None,
        (Some(user), Some(secret)) => {
            if let Some(why) = chap_refused("user", user, 1).or_else(|| chap_refused("secret", secret, 12)) {
                return invalid(why);
            }
            Some((user.to_string(), secret.to_string()))
        }
        _ => return invalid("CHAP takes a user and a secret, both or neither"),
    };
    let iqn = match req.iqn.as_deref().map(str::trim).filter(|i| !i.is_empty()) {
        Some(iqn) => iqn.to_string(),
        None => {
            let first = portals[0].clone();
            let found = tokio::task::spawn_blocking(move || discover(&first)).await.unwrap_or_else(|e| Err(e.to_string()));
            match found {
                Ok(found) if found.len() == 1 => found[0].clone(),
                Ok(found) if found.is_empty() => return not_now(format!("{} offers this node no target. Give its name with the IQN if you know it", portals[0])),
                Ok(found) => return invalid(format!("{} offers {} targets; say which with its IQN: {}", portals[0], found.len(), found.join(", "))),
                Err(why) => return not_now(format!("{} could not be asked what targets it has: {why}. Give the target's IQN to enter it without asking", portals[0])),
            }
        }
    };
    if let Some(why) = iqn_refused(&iqn) {
        return invalid(why);
    }
    let all = targets(&cluster).await;
    if all.iter().any(|t| t.name == name) {
        return invalid(format!("there is a target called {name} already"));
    }
    if let Some(same) = all.iter().find(|t| t.iqn == iqn) {
        return invalid(format!("{iqn} is the target {} already", same.name));
    }
    let target = Target {
        id: format!("tg-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
        name,
        iqn,
        portals,
        chap_user: chap.as_ref().map(|c| c.0.clone()),
        chap_secret: chap.map(|c| c.1),
        created_at: Utc::now(),
    };
    let tried = {
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            let open = sessions();
            let mut mine = entered_here();
            let mut failed = Vec::new();
            for portal in &target.portals {
                let logged = open.iter().any(|s| s.iqn == target.iqn && &s.portal == portal);
                match log_in(&target, portal, logged) {
                    Ok(()) => {
                        mine.insert((target.iqn.clone(), portal.clone()));
                    }
                    Err(why) => failed.push((portal.clone(), why)),
                }
            }
            if failed.len() == target.portals.len() {
                for portal in &target.portals {
                    let _ = iscsiadm(&["-m", "node", "-T", &target.iqn, "-p", portal, "-o", "delete"], 10);
                }
            } else {
                keep_entered(&mine);
            }
            failed
        })
        .await
        .unwrap_or_default()
    };
    if tried.len() == target.portals.len() {
        let why: Vec<String> = tried.iter().map(|(portal, why)| format!("{portal}: {why}")).collect();
        return not_now(format!("this node could not log in to {} by any portal, and the target was not entered ({})", target.iqn, why.join("; ")));
    }
    let Ok(value) = serde_json::to_value(&target) else { return refused(anyhow::anyhow!("the target cannot be written down")) };
    match cluster.write(Command::Swap { key: format!("{KEY}{}", target.id), expect: None, value: Some(value) }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return not_now("the target was entered by someone else meanwhile; look at the list"),
        Err(e) => return refused(e.into()),
    }
    info!("san: target {} ({}) entered as {}", target.name, target.iqn, target.id);
    note(Level::Info, None, format!("The iSCSI target {} ({}, by {}) was added. Every node logs in to it by itself within a few seconds.", target.name, target.iqn, target.portals.join(" and ")));
    let nodes = on_the_nodes(&cluster).await;
    let mut made = shown(&target, &nodes);
    made["notReached"] = json!(tried.iter().map(|(portal, why)| json!({ "portal": portal, "why": why })).collect::<Vec<_>>());
    (axum::http::StatusCode::CREATED, Json(made)).into_response()
}

/// What of a target is in use, in a person's words; empty when nothing is.
async fn in_use(cluster: &Cluster, target: &Target, nodes: &[Value]) -> Vec<String> {
    let mut used = Vec::new();
    let mut wwids = BTreeSet::new();
    for node in nodes {
        for lun in node["luns"].as_array().into_iter().flatten() {
            if !lun["targets"].as_array().is_some_and(|t| t.iter().any(|t| t == &json!(target.iqn))) {
                continue;
            }
            let wwid = lun["wwid"].as_str().unwrap_or("?");
            wwids.insert(wwid.to_string());
            if lun["inUse"] == json!(true) {
                used.push(format!("the LUN {wwid} is in use on {}", node["node"].as_str().unwrap_or("a node")));
            }
        }
    }
    // A store made on one of its LUNs, whether a volume of it is active or not.
    for store in crate::stores::entered(cluster).await {
        if store.wwid.as_ref().is_some_and(|wwid| wwids.contains(wwid)) {
            used.push(format!("the store {} is on the LUN {}", store.name, store.wwid.as_deref().unwrap_or("?")));
        }
    }
    // A volume that is a device of this target, attached or not: the names
    // under /dev/disk/by-id and /dev/mapper carry the WWID.
    for volume in crate::volumes::book::Book::Cluster(cluster.clone()).all().await {
        if wwids.iter().any(|wwid| volume.path.contains(wwid.as_str()) || volume.path.contains(&wwid[1..])) {
            used.push(format!("the volume {} is a LUN of it", volume.name));
        }
    }
    used
}

/// `DELETE /api/san/targets/:id`: only one nothing of which is in use.
/// The entry goes, and each member logs out by itself.
pub async fn remove_target(UrlPath(asked): UrlPath<String>) -> Response {
    let Some(cluster) = crate::cluster::current().await else { return invalid("this node is in no cluster") };
    let all = targets(&cluster).await;
    let Some(target) = all.iter().find(|t| t.id == asked).or_else(|| all.iter().find(|t| t.name == asked)) else {
        return invalid(format!("there is no target called {asked}"));
    };
    let nodes = on_the_nodes(&cluster).await;
    let used = in_use(&cluster, target, &nodes).await;
    if !used.is_empty() {
        let more = if used.len() > 5 { format!(" and {} more", used.len() - 5) } else { String::new() };
        return not_now(format!("{}{more}. A target is removed when nothing of it is in use", used[..used.len().min(5)].join(", ")));
    }
    let Ok(value) = serde_json::to_value(target) else { return refused(anyhow::anyhow!("the target cannot be read")) };
    match cluster.write(Command::Swap { key: format!("{KEY}{}", target.id), expect: Some(value), value: None }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return not_now("the target changed meanwhile; try again"),
        Err(e) => return refused(e.into()),
    }
    note(Level::Info, None, format!("The iSCSI target {} ({}) was removed. Every node logs out of it by itself; what is on its LUNs stays as it is.", target.name, target.iqn));
    Json(json!({ "removed": target.name, "id": target.id })).into_response()
}

/// `POST /api/san/rescan`: every member looks again for LUNs, and the
/// answer waits a while for them to say what they found.
pub async fn rescan_all() -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        let _ = tokio::task::spawn_blocking(rescan).await;
        return Json(json!({ "clustered": false, "looked": ["this node"], "notYet": [] })).into_response();
    };
    let asked = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if let Err(e) = cluster.write(Command::Put { key: RESCAN.to_string(), value: json!(asked) }).await {
        return refused(e.into());
    }
    let began = Instant::now();
    loop {
        let (mut looked, mut not_yet) = (Vec::new(), Vec::new());
        for member in cluster.status().members {
            let answered = cluster.get(&format!("node/{}/san", member.id)).await.is_some_and(|said| said["rescan"] == json!(asked));
            let name = registry::node_name(&cluster, member.id).await;
            if answered { looked.push(name) } else { not_yet.push(name) }
        }
        if not_yet.is_empty() || began.elapsed() >= Duration::from_secs(60) {
            return Json(json!({ "clustered": true, "looked": looked, "notYet": not_yet })).into_response();
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `/sys` with two iSCSI sessions to one LUN, under multipath, a
    /// second LUN by one session only, a Fibre Channel port with a LUN,
    /// and the node's own disk.
    fn a_sys(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("caiman-san-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let put = |path: &str, text: &str| {
            let at = root.join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, format!("{text}\n")).unwrap();
        };
        let disk = |under: &str, name: &str, wwid: &str, state: &str| {
            let at = format!("devices/{under}/block/{name}");
            put(&format!("{at}/size"), "20971520");
            put(&format!("{at}/device/wwid"), wwid);
            put(&format!("{at}/device/state"), state);
            put(&format!("{at}/device/vendor"), "LIO-ORG ");
            put(&format!("{at}/device/model"), "lun-1");
            std::fs::create_dir_all(root.join(&at).join("holders")).unwrap();
            std::fs::create_dir_all(root.join("block")).unwrap();
            std::os::unix::fs::symlink(root.join(&at), root.join("block").join(name)).unwrap();
        };
        for (number, port) in [("1", "3260"), ("2", "3261")] {
            put(&format!("class/iscsi_session/session{number}/targetname"), "iqn.2026-12.lab.caiman:destino-1");
            put(&format!("class/iscsi_session/session{number}/state"), "LOGGED_IN");
            put(&format!("class/iscsi_connection/connection{number}:0/persistent_address"), "10.100.0.1");
            put(&format!("class/iscsi_connection/connection{number}:0/persistent_port"), port);
        }
        disk("platform/host2/session1/target2:0:0/2:0:0:0", "sda", "naa.6001405aaaa", "running");
        disk("platform/host3/session2/target3:0:0/3:0:0:0", "sdb", "naa.6001405aaaa", "transport-offline");
        disk("platform/host2/session1/target2:0:0/2:0:0:1", "sdc", "naa.6001405bbbb", "running");
        disk("pci0000:00/host5/rport-5:0-1/target5:0:0/5:0:0:0", "sdd", "naa.600a098cccc", "running");
        disk("pci0000:00/ata1/host0/target0:0:0/0:0:0:0", "sde", "naa.5000c500dddd", "running");
        for member in ["sda", "sdb"] {
            std::fs::create_dir_all(root.join(format!("block/{member}/holders/dm-0"))).unwrap();
        }
        put("block/dm-0/dm/uuid", "mpath-36001405aaaa");
        put("block/dm-0/dm/name", "36001405aaaa");
        put("class/fc_host/host5/port_name", "0x21000024ff3dc0a5");
        put("class/fc_host/host5/port_state", "Online");
        put("class/fc_remote_ports/rport-5:0-1/port_name", "0x500a09819cd1e2f3");
        root
    }

    #[test]
    fn what_a_node_sees_is_told_by_wwid_with_its_paths() {
        let root = a_sys("seen");
        std::env::set_var("CAIMAN_SYS_DIR", &root);
        let open = sessions();
        assert_eq!(open.len(), 2);
        assert_eq!(open[1], Session { number: "2".into(), iqn: "iqn.2026-12.lab.caiman:destino-1".into(), portal: "10.100.0.1:3261".into(), state: "LOGGED_IN".into() });

        let seen = luns(&open, &|device| device == "sdc");
        // The node's own disk is no LUN of a SAN.
        assert_eq!(seen.iter().map(|l| l["wwid"].as_str().unwrap()).collect::<Vec<_>>(), ["36001405aaaa", "36001405bbbb", "3600a098cccc"]);
        let two = &seen[0];
        assert_eq!((two["pathsAlive"].as_u64(), two["pathsDown"].as_u64()), (Some(1), Some(1)));
        assert_eq!(two["multipath"], "36001405aaaa");
        assert_eq!(two["device"], "/dev/mapper/36001405aaaa");
        assert_eq!(two["sizeBytes"], 10u64 << 30);
        assert_eq!(two["transport"], "iscsi");
        assert_eq!(two["targets"], json!(["iqn.2026-12.lab.caiman:destino-1"]));
        assert_eq!(two["paths"][1]["via"], "10.100.0.1:3261");
        assert_eq!(two["inUse"], false);
        assert_eq!((seen[1]["multipath"].clone(), seen[1]["device"].clone(), seen[1]["inUse"].clone()), (Value::Null, json!("/dev/sdc"), json!(true)));
        assert_eq!((seen[2]["transport"].clone(), seen[2]["paths"][0]["via"].clone()), (json!("fc"), json!("50:0a:09:81:9c:d1:e2:f3")));

        let ports = fc_ports();
        assert_eq!((ports.len(), ports[0]["wwpn"].clone(), ports[0]["state"].clone()), (1, json!("21:00:00:24:ff:3d:c0:a5"), json!("Online")));

        // The same LUNs told by two nodes, one of which misses one.
        let mut first = json!({ "node": "a", "nodeId": "1", "luns": seen });
        let second = json!({ "node": "b", "nodeId": "2", "luns": [first["luns"][0].clone()] });
        first["luns"][0]["pathsAlive"] = json!(2);
        let all = by_wwid(&[first, second]);
        assert_eq!(all.len(), 3);
        assert_eq!((all[0]["seenBy"].clone(), all[0]["everywhere"].clone()), (json!(2), json!(true)));
        assert_eq!((all[1]["seenBy"].clone(), all[1]["everywhere"].clone()), (json!(1), json!(false)));
        assert_eq!(all[0]["onNodes"][1]["node"], "b");
        std::env::remove_var("CAIMAN_SYS_DIR");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn what_is_typed_is_checked_before_any_node_is_asked() {
        assert_eq!(portal_of(" 10.100.0.1 ").unwrap(), "10.100.0.1:3260");
        assert_eq!(portal_of("10.100.0.1:3261").unwrap(), "10.100.0.1:3261");
        for bad in ["san.example", "10.100.0.1:0", "10.100.0.1:port", "-p", "10.100.0.1:3260 --logout", "::1"] {
            assert!(portal_of(bad).is_err(), "{bad}");
        }
        assert!(iqn_refused("iqn.2026-12.lab.caiman:destino-1").is_none());
        for bad in ["destino-1", "iqn.2026 -o delete", "--logout", "iqn.UPPER"] {
            assert!(iqn_refused(bad).is_some(), "{bad}");
        }
        assert!(chap_refused("secret", "twelve-chars", 12).is_none());
        assert!(chap_refused("secret", "short", 12).is_some());
        assert!(chap_refused("secret", "with a space in", 12).is_some());
        assert!(chap_refused("user", "-n", 1).is_some());
        assert_eq!(discovered("10.100.0.1:3260,1 iqn.2026-12.lab.caiman:destino-1\n10.100.0.1:3261,2 iqn.2026-12.lab.caiman:destino-1\n"), [
            ("10.100.0.1:3260".to_string(), "iqn.2026-12.lab.caiman:destino-1".to_string()),
            ("10.100.0.1:3261".to_string(), "iqn.2026-12.lab.caiman:destino-1".to_string()),
        ]);
        assert_eq!(wwid_as_multipath("naa.6001405aaaa").as_deref(), Some("36001405aaaa"));
        assert_eq!(wwid_as_multipath("t10.ATA  disk"), None);
    }

    #[test]
    fn no_answer_carries_the_secret_and_the_file_written_says_whose_it_is() {
        let target = Target {
            id: "tg-1".into(),
            name: "cabina".into(),
            iqn: "iqn.2026-12.lab.caiman:destino-1".into(),
            portals: vec!["10.100.0.1:3260".into(), "10.100.0.1:3261".into()],
            chap_user: Some("caiman".into()),
            chap_secret: Some("a-secret-of-16ch".into()),
            created_at: Utc::now(),
        };
        let nodes = [json!({
            "node": "a", "nodeId": "1",
            "sessions": [{ "target": target.iqn, "portal": "10.100.0.1:3260", "state": "LOGGED_IN" }, { "target": "iqn.other", "portal": "10.0.0.9:3260", "state": "LOGGED_IN" }],
            "failures": [{ "target": target.iqn, "portal": "10.100.0.1:3261", "why": "no answer in 45 s" }],
        })];
        let said = shown(&target, &nodes);
        assert!(!said.to_string().contains("a-secret-of-16ch"));
        assert_eq!((said["chap"].clone(), said["chapUser"].clone()), (json!(true), json!("caiman")));
        assert_eq!((said["onNodes"][0]["loggedIn"].clone(), said["onNodes"][0]["failures"][0]["portal"].clone()), (json!(1), json!("10.100.0.1:3261")));
        // What the record keeps does carry it: the members read it there.
        assert!(serde_json::to_string(&target).unwrap().contains("chapSecret"));
        assert!(conf_text().starts_with(OURS) && conf_text().contains("user_friendly_names no") && conf_text().contains("no_path_retry"));
    }
}
