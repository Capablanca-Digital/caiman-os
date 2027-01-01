//! A machine goes from this cluster to one linked with it, switched off.
//!
//! The cluster that has it asks the other whether it fits, sends its
//! disks over the link in pieces, each with its sum, and the other reads
//! every disk again, whole, before it makes the machine, switched off.
//! Only when that one says the machine is made does this one delete its
//! own; with `clone`, it keeps it. If anything fails before, what
//! arrived is discarded there and the machine here is as it was.
//!
//! Here, on the node that has the machine: `POST /api/vms/:id/send`.
//! There, for whoever comes with a pass: `/api/arrivals`.

use std::collections::BTreeMap;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::Path as UrlPath;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::Claims;
use crate::events::{note, Level};
use crate::registry::{self, Refusal};
use crate::vm::runner::{Arriving, CloneDisk, CreateVmRequest};
use crate::vm::state::{ExtraNic, VmState};

/// The size of what is sent at once. Every piece of a disk but its last
/// is this long.
pub const PIECE: u64 = 4 << 20;
/// The largest body of a piece, for the route that takes them.
pub const PIECE_BODY: usize = (PIECE as usize) + 1024;
/// The sum of a piece, with it.
const SUM: &str = "x-caiman-sum";
/// What an arrival nobody sent anything to for this long is: abandoned.
const ABANDONED: Duration = Duration::from_secs(3600);
/// A question that is answered at once.
const SOON: Duration = Duration::from_secs(60);
/// How long a machine handed over running may stand still while the last
/// it wrote crosses: past it, the move is given up and it goes on where it was.
const STOPPED_FOR_THE_LAST: Duration = Duration::from_secs(8);
/// The other cluster reads every disk again and makes the machine.
const AT_THE_END: Duration = Duration::from_secs(4 * 3600);

fn sha256(data: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, data).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// What a disk is, said in one line: the sum of each of its pieces in
/// order, with a piece of nothing but zeros said as such. The same on
/// both sides whatever each file system keeps of the holes.
fn whole(sums: &[Option<String>]) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for (n, sum) in sums.iter().enumerate() {
        ctx.update(format!("{n}:{}\n", sum.as_deref().unwrap_or("zeros")).as_bytes());
    }
    ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn pieces_of(bytes: u64) -> u64 {
    bytes.div_ceil(PIECE)
}

/// Piece `n` of `file`, which is `bytes` long; `None` if it is all zeros.
fn piece(file: &std::fs::File, bytes: u64, n: u64, into: &mut Vec<u8>) -> std::io::Result<bool> {
    let at = n * PIECE;
    let len = PIECE.min(bytes.saturating_sub(at)) as usize;
    into.resize(len, 0);
    file.read_exact_at(into, at)?;
    Ok(into.iter().any(|b| *b != 0))
}

fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MiB", (bytes >> 20).max(1))
    }
}

fn refused(e: anyhow::Error) -> Response {
    (registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn failed(status: StatusCode, why: impl Into<String>) -> Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

fn invalid(why: impl Into<String>) -> anyhow::Error {
    Refusal::Invalid(why.into()).into()
}

fn not_now(why: impl Into<String>) -> anyhow::Error {
    Refusal::NotNow(why.into()).into()
}

async fn off<T: Send + 'static>(work: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| anyhow::anyhow!("it ended badly: {e}"))?
}

// ---- what is said from one cluster to the other ----------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferedDisk {
    /// "boot", "disk-1"...
    pub id: String,
    pub bytes: u64,
}

/// What the cluster that has a machine says of it to the one it would go to.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    /// The machine as its node has it.
    pub machine: Value,
    /// The groups it is in, for what may reach it.
    #[serde(default)]
    pub groups: Vec<String>,
    pub disks: Vec<OfferedDisk>,
    /// The name it is given there. Its own when nothing is said.
    #[serde(default)]
    pub name: Option<String>,
    /// The store its disks go to there; `local` for the node's own disk.
    #[serde(default)]
    pub storage: Option<String>,
    /// The network it is put on there. The one of the same name when
    /// nothing is said.
    #[serde(default)]
    pub network: Option<String>,
    /// It takes whatever address it is given there instead of keeping its own.
    #[serde(default)]
    pub new_address: bool,
    /// It stays here too: what arrives is another machine.
    #[serde(default)]
    pub clone: bool,
    /// It runs, and is to be handed over running: it keeps its
    /// identifier and its address, on a network of the site that both
    /// clusters reach.
    #[serde(default)]
    pub live: bool,
    /// The node that has the machine, and the network it is on as that
    /// cluster names it: the cluster that receives it asks for that node
    /// on the network before anything is sent.
    #[serde(default)]
    pub sender: Option<Sender>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sender {
    pub cluster: String,
    pub node: u64,
    pub name: String,
    #[serde(default)]
    pub network: Option<crate::networks::Network>,
    /// The networks of its cards beyond the first, as that cluster has them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more: Vec<crate::networks::Network>,
}

/// How to name here the network a machine is on in the cluster it comes from.
fn to_name_it(net: &crate::networks::Network) -> String {
    let mut order = format!("caimanos network create {}", net.name);
    if let Some(vlan) = net.vlan {
        order.push_str(&format!(" --vlan {vlan}"));
    }
    if let Some(cidr) = &net.cidr {
        order.push_str(&format!(" --cidr {cidr}"));
    }
    if let Some(gateway) = &net.gateway {
        order.push_str(&format!(" --gateway {gateway}"));
    }
    order
}

/// Whether the node that has the machine is heard here on `net`: a
/// network of the same name in both clusters is the same network only
/// if frames cross between their nodes. Says why not, and what to do.
async fn hears(net: &crate::networks::Network, sender: &Sender, from: &str) -> Result<(), String> {
    if !crate::reach::on() {
        return Ok(());
    }
    let heard = crate::reach::ask(net.vlan).await;
    let wire = net.vlan.map(|v| format!("VLAN {v}")).unwrap_or_else(|| "untagged".into());
    match heard.iter().find(|a| a.who.cluster == sender.cluster && a.who.node == sender.node) {
        Some(_) => Ok(()),
        None => {
            let others: Vec<String> = heard.iter().map(|a| a.who.name.clone()).collect();
            let who = if others.is_empty() { "nobody answered on it".to_string() } else { format!("on it this node hears only {}", others.join(", ")) };
            Err(format!(
                "the network {n} is named in both clusters, but this node asked for {node} of {from} on it ({wire}) and it did not answer; {who}. The two clusters are not on the same wire for that network: see that the bridge of every node of both has a port on it and that the switch ports between them carry it ({wire}); caimanos network check {n}, in each cluster, says who is heard on it. Then send the machine again",
                n = net.name,
                node = sender.name,
            ))
        }
    }
}

// ---- there: a machine arrives ---------------------------------------------------------------

struct Arrival {
    id: String,
    from: String,
    stage: PathBuf,
    offer: Offer,
    was: VmState,
    name: String,
    storage: String,
    network: Option<String>,
    keeps_id: Option<String>,
    keeps_ip: Option<String>,
    touched: Mutex<Instant>,
    /// Once the machine is made and a monitor waits for it to be handed
    /// over running: what it is here, and where each of its disks is now.
    landing: Mutex<Option<Landing>>,
}

/// The note left beside a machine made to be handed over running, for
/// as long as nobody has said that it runs: an API that starts and finds
/// one has forgotten the arrival it was of.
const HALFWAY: &str = "arriving-running.json";

/// Whether the machines this API found half way here as it started have
/// been seen to. Until then it cannot say that an arrival it does not
/// know left nothing.
static RESETTLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// As the API starts: a machine that was being handed over running when
/// the last one ended either runs, and is this cluster's, or does not,
/// and is deleted. The cluster it came from asks which.
async fn resettle() {
    for _ in 0..120 {
        if crate::cluster::current().await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    loop {
        let mut left_over = false;
        for s in VmState::list_all() {
            let file = VmState::dir(&s.id).join(HALFWAY);
            let Some(left) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            let from = left["from"]
                .as_str()
                .unwrap_or("another cluster")
                .to_string();
            let runs = s.is_alive()
                && crate::vm::runner::order(&s.id, "status", MONITOR)
                    .await
                    .is_ok_and(|said| said == "running");
            if runs {
                crate::monitor::started_by_hand(&s.id);
                let _ = registry::wanted(&s.id, registry::Desired::Running).await;
                if let Some(tag) = left["arrival"].as_str() {
                    let _ = crate::vm::runner::order(
                        &s.id,
                        &format!("changed forget send-{tag}"),
                        MONITOR,
                    )
                    .await;
                }
                crate::vm::runner::announce(&s);
                let _ = std::fs::remove_file(&file);
                note(Level::Warn, Some((&s.id, &s.name)), format!("It was being handed over running by the cluster {from} when the API of this node ended, and it runs: it is taken as this cluster's."));
            } else if crate::delete_here(&s.id).await.status().is_success()
                && !VmState::dir(&s.id).exists()
            {
                note(Level::Warn, Some((&s.id, &s.name)), format!("It was being handed over running by the cluster {from} when the API of this node ended, and it never ran here: what had been made of it was deleted. It is still in {from}."));
            } else {
                // Until it is gone this node does not say that it is.
                left_over = true;
            }
        }
        if !left_over {
            break;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    RESETTLED.store(true, Relaxed);
}

#[derive(Clone)]
struct Landing {
    machine: String,
    disks: BTreeMap<String, PathBuf>,
}

static ARRIVING: Mutex<Vec<Arc<Arrival>>> = Mutex::new(Vec::new());

fn arrival(id: &str) -> Option<Arc<Arrival>> {
    let found = ARRIVING.lock().unwrap().iter().find(|a| a.id == id).cloned();
    if let Some(a) = &found {
        *a.touched.lock().unwrap() = Instant::now();
    }
    found
}

fn forget(id: &str) -> Option<Arc<Arrival>> {
    let mut all = ARRIVING.lock().unwrap();
    let at = all.iter().position(|a| a.id == id)?;
    Some(all.remove(at))
}

async fn discard(a: Arc<Arrival>) {
    // A machine made to be handed over running, and never handed over.
    let landing = a.landing.lock().unwrap().take();
    if let Some(landing) = landing {
        let _ = crate::delete_here(&landing.machine).await;
    }
    let stage = a.stage.clone();
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(stage)).await;
}

/// How long a machine made here to be handed over running is kept once
/// the monitor that was to receive it is gone and nobody says anything
/// of it: the API of the node that had it may have ended in the middle.
const LEFT_HALF_WAY: Duration = Duration::from_secs(120);

/// What was begun and then left: nobody sent a piece of it for an hour;
/// or it was to be handed over running, the monitor that waited for it is
/// gone, and for two minutes nobody came to say why.
async fn sweep() {
    let quiet: Vec<Arc<Arrival>> =
        ARRIVING.lock().unwrap().iter().filter(|a| a.landing.lock().unwrap().is_some() && a.touched.lock().unwrap().elapsed() > LEFT_HALF_WAY).cloned().collect();
    for a in quiet {
        let Some(machine) = a.landing.lock().unwrap().as_ref().map(|l| l.machine.clone()) else { continue };
        // A monitor that answers is still receiving it, or holds it: left alone.
        if crate::vm::runner::order(&machine, "status", MONITOR).await.is_ok() {
            continue;
        }
        if a.touched.lock().unwrap().elapsed() <= LEFT_HALF_WAY {
            continue;
        }
        let Some(a) = forget(&a.id) else { continue };
        note(Level::Warn, None, format!("The machine {} was being handed over running by {}, the monitor that waited for it here ended, and for two minutes {} did not say what became of it: its API may have ended in the middle. What had been made of it here was removed; the machine is {}'s, and goes on there.", a.name, a.from, a.from, a.from));
        discard(a).await;
    }
    let left: Vec<Arc<Arrival>> = {
        let mut all = ARRIVING.lock().unwrap();
        let (left, kept): (Vec<_>, Vec<_>) = all.drain(..).partition(|a| a.touched.lock().unwrap().elapsed() > ABANDONED);
        *all = kept;
        left
    };
    for a in left {
        // One that was handed over and runs, with nobody having come to say so, is kept.
        if runs_here(&a).await {
            note(Level::Warn, None, format!("The machine {} arrived running from {}, which never came back to say so: it is taken as this cluster's.", a.name, a.from));
            let _ = settled(&a).await;
            continue;
        }
        note(Level::Warn, None, format!("The machine {} was arriving from {} and nothing more of it came for an hour: what had arrived was discarded.", a.name, a.from));
        discard(a).await;
    }
}

/// Only a linked cluster brings machines: the name of the cluster the
/// person is of.
fn from_a_link(me: &Claims) -> Option<String> {
    (me.provider == "link").then(|| me.sub.split('/').next().unwrap_or_default().to_string())
}

/// Beside where the node keeps its machines.
fn local_stages() -> PathBuf {
    VmState::dir("x").parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/var/lib/caiman"))
}

/// Where the disks of a machine that arrives are written first: in the
/// store they go to, under a name that says which node is at it.
fn stage_for(home: Option<&Path>, node: u64, id: &str) -> PathBuf {
    match home {
        Some(store) => store.join(format!(".arriving-{node}-{id}")),
        None => local_stages().join(format!(".arriving-{node}-{id}")),
    }
}

/// Once, a while after this node starts: what was arriving when it last
/// stopped is nobody's now, and is removed from this node and from the
/// stores it reaches.
pub async fn run() {
    resettle().await;
    tokio::time::sleep(Duration::from_secs(90)).await;
    let Some(cluster) = crate::cluster::current().await else { return };
    let mine = format!(".arriving-{}-", cluster.id());
    let mut places = vec![local_stages()];
    for store in crate::stores::entered(&cluster).await {
        places.push(crate::stores::dir_of(&store.id));
    }
    let live: Vec<PathBuf> = ARRIVING.lock().unwrap().iter().map(|a| a.stage.clone()).collect();
    let removed = tokio::task::spawn_blocking(move || {
        let mut removed = 0;
        for place in places {
            let Ok(entries) = std::fs::read_dir(&place) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_name().to_string_lossy().starts_with(&mine) && !live.contains(&path) && std::fs::remove_dir_all(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    })
    .await
    .unwrap_or(0);
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            sweep().await;
        }
    });
    if removed > 0 {
        note(Level::Info, None, format!("What was left of {removed} machine(s) that were arriving from another cluster when this node last stopped was removed. Nothing of them was made here."));
    }
}

/// `POST /api/arrivals`: a linked cluster asks whether a machine of its
/// own fits here, and if it does, room is made for its disks.
pub async fn begin(Extension(me): Extension<Claims>, Json(offer): Json<Offer>) -> Response {
    let Some(from) = from_a_link(&me) else {
        return failed(StatusCode::FORBIDDEN, "a machine arrives from a linked cluster: here it is sent with POST /api/vms/:id/send (caimanos vm send)");
    };
    sweep().await;
    match begun(from, offer).await {
        Ok(answer) => (StatusCode::CREATED, Json(answer)).into_response(),
        Err(e) => refused(e),
    }
}

async fn begun(from: String, offer: Offer) -> anyhow::Result<Value> {
    let Some(cluster) = crate::cluster::current().await else {
        return Err(not_now("this node is in no cluster"));
    };
    let was: VmState = serde_json::from_value(offer.machine.clone()).map_err(|e| invalid(format!("what was said of the machine is not read by this version: {e}")))?;
    if offer.disks.first().map(|d| d.id.as_str()) != Some("boot") || offer.disks.iter().any(|d| d.bytes == 0 || !d.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
        return Err(invalid("the machine has no disk to start from, or one of its disks is not said well"));
    }
    let name = offer.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&was.name).to_string();
    let records = registry::records(&cluster).await;
    if records.iter().any(|r| r.name == name) {
        return Err(invalid(format!("there is a machine named {name} in this cluster already: give the one that comes another name (--name)")));
    }
    // Processors and memory: on this node, which is the one that makes it.
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    if usize::from(was.cpus) > cores {
        return Err(not_now(format!("{name} has {} processors and the node that would take it has {cores}", was.cpus)));
    }
    let memory = sysinfo::System::new_with_specifics(sysinfo::RefreshKind::new().with_memory(sysinfo::MemoryRefreshKind::everything())).total_memory() >> 20;
    if memory > 0 && was.mem_mib > memory {
        return Err(not_now(format!("{name} has {} MiB of memory and the node that would take it has {memory}", was.mem_mib)));
    }
    // What may reach it: the groups of the same name. A machine that had
    // a filter never arrives without it.
    let here: Vec<String> = crate::firewall::groups(&cluster).await.into_iter().map(|g| g.name).collect();
    if let Some(missing) = offer.groups.iter().find(|g| !here.contains(g)) {
        return Err(invalid(format!("{name} is in the group {missing}, and this cluster has no group of that name: make it here first, so that the machine does not arrive open to what the group kept from it")));
    }
    if !offer.groups.is_empty() && !crate::firewall::able(&cluster).await.contains(&cluster.id()) {
        return Err(not_now(format!("{name} is in groups, and the node that would take it cannot load the rules between machines: it is not taken without them")));
    }
    // Its network: the one named, or the one of the same name.
    let network = offer.network.clone().or_else(|| was.network.clone()).map(|n| n.trim().to_string()).filter(|n| !n.is_empty() && n != "default");
    let found = match &network {
        Some(asked) => Some(crate::networks::find(asked).await.ok_or_else(|| {
            // The one it is on, missing here: how to add it, as it is there.
            let add = offer.sender.as_ref().and_then(|s| s.network.as_ref()).filter(|n| &n.name == asked && n.internal.is_none()).map(|n| format!(". To have the same network here, an administrator of this cluster adds it with: {}; this cluster then checks that it hears the node of {from} on it before the machine is sent", to_name_it(n))).unwrap_or_default();
            invalid(format!("this cluster has no network named {asked}: say which of its networks the machine goes on (--network), or default for the machines' own{add}"))
        })?),
        None => None,
    };
    if let Some(net) = found.as_ref().filter(|n| n.internal.is_some()) {
        return Err(invalid(format!("{} is an internal network of this cluster, and a machine from another cluster is not put on one yet: say a network of the site (--network), or default for the machines' own", net.name)));
    }
    // It stays on the network it is on: that network must truly reach here.
    // (One that comes from an internal network of its cluster was on no wire of the site.)
    let was_inside = offer.sender.as_ref().and_then(|s| s.network.as_ref()).is_some_and(|n| n.internal.is_some());
    if offer.live && was_inside {
        return Err(invalid(format!("{name} runs on an internal network of its cluster, which does not reach this one: a running machine is moved only on a network of the site that both clusters have. Send a copy of it (--clone --live), or send it switched off")));
    }
    // Before any disk is copied: this node must be able to put a machine
    // on that network at all.
    if let Some(net) = &found {
        crate::networks::attach(net, None, crate::networks::carrier_for(net).as_ref()).map_err(|why| invalid(format!("{name} cannot be put on the network {} here: {why}. Then send the machine again", net.name)))?;
    }
    if let (Some(net), Some(sender)) = (&found, &offer.sender) {
        if !was_inside && was.network.as_deref() == Some(net.name.as_str()) && net.vlan == was.vlan {
            hears(net, sender, &from).await.map_err(invalid)?;
        }
    }
    // Its other cards go with it: each of their networks, as it is there,
    // must be here under the same name, on the same wire, and reach.
    let said = |v: Option<u16>| v.map(|v| format!("VLAN {v}")).unwrap_or_else(|| "no VLAN".into());
    for nic in &was.nics {
        for asked in crate::nics::networks_of(nic) {
            let theirs = offer.sender.as_ref().and_then(|s| s.more.iter().find(|n| n.name == asked));
            if theirs.is_some_and(|n| n.internal.is_some()) {
                return Err(invalid(format!("the card {} of {name} is on {asked}, an internal network of its cluster, which does not reach this one: take that card away there first (caimanos vm nic remove {} {})", nic.n, was.name, nic.n)));
            }
            let Some(net) = crate::networks::find(&asked).await else {
                let add = theirs.map(|n| format!(". To have the same network here, an administrator of this cluster adds it with: {}", to_name_it(n))).unwrap_or_default();
                return Err(invalid(format!("the card {} of {name} is on the network {asked}, and this cluster has no network of that name{add}", nic.n)));
            };
            if net.internal.is_some() {
                return Err(invalid(format!("the card {} of {name} is on the network {asked}, which here is an internal network of this cluster: a machine from another cluster is not put on one yet", nic.n)));
            }
            if let Some(theirs) = theirs.filter(|t| t.vlan != net.vlan) {
                return Err(invalid(format!("the card {} of {name} is on the network {asked}, which is {} in {from} and {} here: they are not the same network", nic.n, said(theirs.vlan), said(net.vlan))));
            }
            crate::networks::attach(&net, None, crate::networks::carrier_for(&net).as_ref())
                .map_err(|why| invalid(format!("the card {} of {name} cannot be put on the network {asked} here: {why}. Then send the machine again", nic.n)))?;
            if let Some(sender) = &offer.sender {
                hears(&net, sender, &from).await.map_err(invalid)?;
            }
        }
    }
    if offer.live {
        // Handed over running, it goes on with the network card it has: on
        // the same wire, with the same address, or what it speaks to loses it.
        let Some(net) = &found else {
            return Err(invalid(format!("{name} runs on the machines' own network of its cluster, which does not reach this one: a running machine is moved only on a network of the site that both clusters have. Send a copy of it (--clone --live), or send it switched off")));
        };
        if net.vlan != was.vlan {
            let said = |v: Option<u16>| {
                v.map(|v| format!("VLAN {v}"))
                    .unwrap_or_else(|| "no VLAN".into())
            };
            return Err(invalid(format!("the network {} is {} here and {} where {name} runs: a running machine is moved only where its network is the same one", net.name, said(net.vlan), said(was.vlan))));
        }
        if offer.clone || offer.new_address {
            return Err(invalid(
                "a machine handed over running keeps its address and is not a copy",
            ));
        }
    }
    // Its address: the one it has, if it is of that network and free.
    let keeps_ip = match (offer.new_address, was.ip.as_deref()) {
        (true, _) | (_, None) => None,
        (false, Some(ip)) => {
            match &found {
                Some(net) => {
                    crate::networks::attach(net, Some(ip), crate::networks::carrier_here().as_ref()).map_err(|why| invalid(format!("{name} cannot keep its address {ip} on the network {}: {why}. Ask for a new address there", net.name)))?;
                }
                None => {
                    if let Err(why) = registry::address_is_free(&cluster, ip, true).await {
                        return Err(invalid(format!("{name} cannot keep its address: {why}. Ask for a new address there")));
                    }
                }
            }
            if found.is_some() {
                if let Err(why) = registry::address_is_free(&cluster, ip, false).await {
                    return Err(invalid(format!("{name} cannot keep its address: {why}. Ask for a new address there")));
                }
            }
            Some(ip.to_string())
        }
    };
    // Where its disks go, asked the way a new machine's place is.
    let home = crate::shared::home_for_new(offer.storage.as_deref(), false).await?;
    if home.as_deref().and_then(crate::lvm::store_of_home).is_some() {
        return Err(not_now("a machine does not arrive to a store on a LUN yet: name a store of files, or local"));
    }
    let storage = match (&home, offer.storage.as_deref().map(str::trim).filter(|s| !s.is_empty())) {
        (None, _) => "local".to_string(),
        (Some(_), Some(asked)) => asked.to_string(),
        (Some(_), None) => crate::stores::DEFAULT.to_string(),
    };
    // Its identifier, if nothing here has it.
    let keeps_id = (!offer.clone && registry::record(&cluster, &was.id).await.is_none() && !VmState::dir(&was.id).exists() && was.id.starts_with("vm-") && was.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| was.id.clone());
    if offer.live && keeps_id.is_none() {
        return Err(invalid(format!("this cluster has a machine with the identifier {} already, and one handed over running keeps its own: its network card's address comes from it", was.id)));
    }
    let id = format!("arr-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let stage = stage_for(home.as_deref(), cluster.id(), &id);
    let needed: u64 = offer.disks.iter().map(|d| d.bytes).sum();
    {
        let (stage, disks) = (stage.clone(), offer.disks.clone());
        off(move || {
            std::fs::create_dir_all(&stage).map_err(|e| anyhow::anyhow!("{} cannot be made: {e}", stage.display()))?;
            if let Some((_, free)) = crate::stores::space(&stage) {
                if free < needed {
                    let _ = std::fs::remove_dir_all(&stage);
                    return Err(not_now(format!("the disks of the machine are {} and there is room for {} where they would go", size(needed), size(free))));
                }
            }
            for d in &disks {
                let made = std::fs::File::create(stage.join(format!("{}.img", d.id))).and_then(|f| f.set_len(d.bytes));
                if let Err(e) = made {
                    let _ = std::fs::remove_dir_all(&stage);
                    return Err(anyhow::anyhow!("room for the disk {} could not be made: {e}", d.id));
                }
            }
            Ok(())
        })
        .await?;
    }
    let at = cluster.secure_ends().await.into_iter().find(|e| e.fingerprint == cluster.fingerprint()).map(|e| e.fingerprint);
    let answer = json!({
        "arrival": id, "name": name, "storage": storage, "network": network, "keepsId": keeps_id, "keepsAddress": keeps_ip,
        "node": crate::alerts::this_node(), "fingerprint": at, "piece": PIECE,
    });
    ARRIVING.lock().unwrap().push(Arc::new(Arrival { id, from, stage, offer, was, name, storage, network, keeps_id, keeps_ip, touched: Mutex::new(Instant::now()), landing: Mutex::new(None) }));
    Ok(answer)
}

/// `PUT /api/arrivals/:id/disks/:disk/:n`: one piece of a disk, with its
/// sum. It is written only if it is what the sum says.
pub async fn put_piece(Extension(me): Extension<Claims>, UrlPath((id, disk, n)): UrlPath<(String, String, u64)>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(from) = from_a_link(&me) else { return failed(StatusCode::FORBIDDEN, "only a linked cluster sends this") };
    let Some(a) = arrival(&id).filter(|a| a.from == from) else {
        return failed(StatusCode::NOT_FOUND, "this node is not waiting for that machine: it was called off, or abandoned for an hour, or this node was restarted");
    };
    let Some(d) = a.offer.disks.iter().find(|d| d.id == disk) else { return failed(StatusCode::NOT_FOUND, "the machine has no such disk") };
    let at = n.saturating_mul(PIECE);
    if at >= d.bytes || body.len() as u64 != PIECE.min(d.bytes - at) {
        return failed(StatusCode::BAD_REQUEST, "that piece is not of the size its place in the disk has");
    }
    let said = headers.get(SUM).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    // Once the machine is made its disks are where it keeps them.
    let landed = a.landing.lock().unwrap().as_ref().map(|l| l.disks.get(&disk).cloned());
    let again = landed.is_some();
    let file = match landed {
        Some(Some(file)) => file,
        Some(None) => return failed(StatusCode::NOT_FOUND, "the machine as it was made here has no such disk"),
        None => a.stage.join(format!("{disk}.img")),
    };
    let written = off(move || {
        if sha256(&body) != said {
            return Err(invalid("the piece that arrived is not the piece that was sent: its sum is another"));
        }
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&file).map_err(|e| anyhow::anyhow!("the disk being received cannot be opened: {e}"))?;
        file.write_all_at(&body, at).map_err(|e| anyhow::anyhow!("the piece could not be written: {e}"))?;
        if again {
            // The disk is not read whole again after this: the piece is, now.
            file.sync_data().map_err(|e| anyhow::anyhow!("the piece could not be made sure of on its store: {e}"))?;
            let mut back = vec![0u8; body.len()];
            file.read_exact_at(&mut back, at).map_err(|e| anyhow::anyhow!("the piece could not be read again: {e}"))?;
            if sha256(&back) != said {
                return Err(anyhow::anyhow!("the piece as it is on the disk here, read again, is not the piece that was sent"));
            }
        }
        Ok(())
    })
    .await;
    match written {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
pub struct Finish {
    /// Of each disk, what its pieces sum to (see `whole`).
    sums: BTreeMap<String, String>,
}

/// `POST /api/arrivals/:id/finish`: every piece was sent. Each disk is
/// read again, whole, and if it is what the other cluster says it sent,
/// the machine is made, switched off.
pub async fn finish(Extension(me): Extension<Claims>, UrlPath(id): UrlPath<String>, Json(said): Json<Finish>) -> Response {
    let Some(from) = from_a_link(&me) else { return failed(StatusCode::FORBIDDEN, "only a linked cluster sends this") };
    let Some(a) = arrival(&id).filter(|a| a.from == from) else {
        return failed(StatusCode::NOT_FOUND, "this node is not waiting for that machine");
    };
    // To the end, whoever asked or not: the cluster that sent it deletes
    // its own on this answer.
    let done = crate::events::spawn_for_who_asked(async move {
        let made = finished(&a, said, false).await;
        if let Some(a) = forget(&a.id) {
            discard(a).await;
        }
        made
    })
    .await;
    match done {
        Ok(Ok(answer)) => (StatusCode::CREATED, Json(answer)).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => failed(StatusCode::INTERNAL_SERVER_ERROR, format!("making the machine ended badly: {e}")),
    }
}

async fn finished(a: &Arc<Arrival>, said: Finish, to_run: bool) -> anyhow::Result<Value> {
    let began = Instant::now();
    for d in &a.offer.disks {
        let Some(expected) = said.sums.get(&d.id).cloned() else {
            return Err(invalid(format!("nothing was said of what the disk {} sums to", d.id)));
        };
        let (file, bytes, disk) = (a.stage.join(format!("{}.img", d.id)), d.bytes, d.id.clone());
        let touched = a.clone();
        let read = off(move || {
            let file = std::fs::File::open(&file).map_err(|e| anyhow::anyhow!("the disk {disk} that arrived cannot be read: {e}"))?;
            let mut buf = Vec::new();
            let mut sums = Vec::with_capacity(pieces_of(bytes) as usize);
            for n in 0..pieces_of(bytes) {
                let any = piece(&file, bytes, n, &mut buf).map_err(|e| anyhow::anyhow!("the disk {disk} that arrived cannot be read: {e}"))?;
                sums.push(any.then(|| sha256(&buf)));
                if n % 64 == 0 {
                    *touched.touched.lock().unwrap() = Instant::now();
                }
            }
            file.sync_all().map_err(|e| anyhow::anyhow!("the disk {disk} that arrived could not be made sure of on its store: {e}"))?;
            Ok(whole(&sums))
        })
        .await?;
        if read != expected {
            note(Level::Error, None, format!("The machine {} arrived from {} and its disk {}, read again here, is not what was sent. Nothing of it was kept.", a.name, a.from, d.id));
            return Err(anyhow::anyhow!("the disk {} as it is here, read again whole, is not the disk that was sent: nothing of the machine was kept here", d.id));
        }
    }
    let path_of = |disk: &str| a.stage.join(format!("{disk}.img")).to_string_lossy().into_owned();
    let was = &a.was;
    let clone_disks = a.offer.disks.iter().skip(1).map(|d| CloneDisk { source: path_of(&d.id), id: d.id.clone(), bytes: d.bytes, cache: was.disks.iter().find(|x| x.id == d.id).and_then(|x| x.cache.clone()) }).collect();
    let mut labels = was.labels.clone();
    labels.insert("caiman.arrived-from".into(), a.from.clone());
    let request = CreateVmRequest {
        copies: None,
        node: None,
        storage: Some(a.storage.clone()),
        name: a.name.clone(),
        cpus: Some(was.cpus),
        mem_mib: Some(was.mem_mib),
        kernel: Some(was.kernel.clone()),
        initrd: was.initrd.clone(),
        firmware: was.firmware.clone(),
        disk_bus: was.disk_bus.clone(),
        net_model: was.net_model.clone(),
        root_password: None,
        ssh_keys: None,
        disk: None,
        base_image: None,
        uplink: None,
        cmdline: None,
        labels: Some(labels),
        net_mode: if a.network.is_some() { was.net_mode.clone() } else { None },
        network: a.network.clone(),
        ip: if a.network.is_some() { a.keeps_ip.clone() } else { None },
        more_networks: vec![],
        nested_virt: Some(was.nested_virt),
        display: Some(was.display),
        clock: was.clock.clone(),
        disk_gib: None,
        clone_of: Some(path_of("boot")),
        clone_disks,
        clone_takes: true,
        groups: a.offer.groups.clone(),
        placed_because: None,
        tenant: None,
        force: false,
        arriving: Some(Arriving {
            id: a.keeps_id.clone(),
            ip: if a.network.is_none() { a.keeps_ip.clone() } else { None },
            limit: was.limit,
            // A copy with a new address takes new ones on every card.
            cards: was.nics.iter().map(|nic| ExtraNic { ip: nic.ip.clone().filter(|_| !a.offer.new_address), mirror: None, ..nic.clone() }).collect(),
        }),
    };
    let answer = crate::create_here(request).await;
    let status = answer.status();
    let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await.unwrap_or_default();
    let made: Value = serde_json::from_slice(&body).unwrap_or_default();
    if !status.is_success() {
        let why = made["error"].as_str().unwrap_or("the machine could not be made").to_string();
        return Err(if status == StatusCode::BAD_REQUEST { invalid(why) } else { not_now(why) });
    }
    let id = made["id"].as_str().unwrap_or_default().to_string();
    let bytes: u64 = a.offer.disks.iter().map(|d| d.bytes).sum();
    let as_what = if a.offer.clone { format!("A copy of the machine {} of the cluster {}", was.name, a.from) } else { format!("The machine {} of the cluster {}", was.name, a.from) };
    let named = if id == was.id { String::new() } else { format!(" There it is {}.", was.id) };
    if !to_run {
        note(
            Level::Info,
            Some((&id, &a.name)),
            format!("{as_what} arrived here, switched off: {} disk(s) of {} in all, each read again whole after it came ({} s).{named}", a.offer.disks.len(), size(bytes), began.elapsed().as_secs()),
        );
    }
    let address = match crate::cluster::current().await {
        Some(cluster) => registry::record(&cluster, &id).await.and_then(|r| r.ip),
        None => None,
    };
    Ok(json!({ "id": id, "name": a.name, "was": was.id, "address": address.or_else(|| made["ip"].as_str().map(str::to_string)), "node": crate::alerts::this_node(), "storage": a.storage, "network": a.network }))
}

#[derive(Deserialize)]
pub struct Receive {
    /// Of each disk, what its pieces sum to as they were sent so far.
    sums: BTreeMap<String, String>,
    /// The key of this move alone, for the two monitors to speak straight.
    key: String,
}

/// `POST /api/arrivals/:id/receive`: nearly all of a running machine's
/// disks is here. Each is read again whole; the machine is made, not yet
/// wanted running, and a monitor is started that waits for it to be
/// handed over. What comes back says where that monitor listens. The
/// pieces written since still come, to the disks where they are now.
pub async fn receive(
    Extension(me): Extension<Claims>,
    UrlPath(id): UrlPath<String>,
    Json(said): Json<Receive>,
) -> Response {
    let Some(from) = from_a_link(&me) else {
        return failed(StatusCode::FORBIDDEN, "only a linked cluster sends this");
    };
    let Some(a) = arrival(&id).filter(|a| a.from == from) else {
        return failed(
            StatusCode::NOT_FOUND,
            "this node is not waiting for that machine",
        );
    };
    if !a.offer.live || a.landing.lock().unwrap().is_some() {
        return failed(
            StatusCode::CONFLICT,
            "that machine was not said to come running, or a monitor waits for it already",
        );
    }
    if said.key.len() != 64 || !said.key.chars().all(|c| c.is_ascii_hexdigit()) {
        return failed(
            StatusCode::BAD_REQUEST,
            "the key of the move is 64 hexadecimal digits",
        );
    }
    let done = crate::events::spawn_for_who_asked(async move { received(&a, said).await }).await;
    match done {
        Ok(Ok(answer)) => (StatusCode::CREATED, Json(answer)).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => failed(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("getting ready to receive the machine ended badly: {e}"),
        ),
    }
}

async fn received(a: &Arc<Arrival>, said: Receive) -> anyhow::Result<Value> {
    let Some(cluster) = crate::cluster::current().await else {
        return Err(not_now("this node is in no cluster"));
    };
    let Ok(ip) = registry::host_of(cluster.addr()).parse::<std::net::IpAddr>() else {
        return Err(not_now("this node is not known to its cluster by an address, and the monitor that has the machine comes to one"));
    };
    let mut made = finished(a, Finish { sums: said.sums }, true).await?;
    let id = made["id"].as_str().unwrap_or_default().to_string();
    let made_here = async {
        let s = VmState::load(&id)
            .map_err(|_| not_now("the machine was made and this node does not find it"))?;
        let mut disks = BTreeMap::new();
        disks.insert(
            "boot".to_string(),
            PathBuf::from(s.disk_path.clone().unwrap_or_default()),
        );
        for d in &s.disks {
            disks.insert(d.id.clone(), PathBuf::from(&d.path));
        }
        if a.offer
            .disks
            .iter()
            .any(|d| !disks.get(&d.id).is_some_and(|p| p.is_file()))
        {
            return Err(not_now(
                "the machine as it was made here does not have every disk that came",
            ));
        }
        std::fs::write(
            VmState::dir(&id).join(HALFWAY),
            json!({ "arrival": a.id, "from": a.from }).to_string(),
        )
        .map_err(|e| {
            not_now(format!(
                "this node could not note that the machine is half way here: {e}"
            ))
        })?;
        *a.landing.lock().unwrap() = Some(Landing {
            machine: id.clone(),
            disks,
        });
        let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
        crate::vm::runner::await_vm(&id, &hostname, Some((ip, said.key.clone())))
            .await
            .map_err(|e| {
                not_now(format!(
                    "the monitor that was to receive the machine could not be started: {e:#}"
                ))
            })?;
        // It says which port it took once it has built the machine.
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(port) = std::fs::read_to_string(crate::vm::runner::incoming_port_path(&id))
                .ok()
                .and_then(|p| p.trim().parse::<u16>().ok())
            {
                return Ok(std::net::SocketAddr::new(ip, port).to_string());
            }
            if !VmState::load(&id).is_ok_and(|s| s.is_alive()) || Instant::now() >= until {
                let log = std::fs::read_to_string(format!(
                    "{}/{id}.vmm.log",
                    crate::vm::state::STATE_DIR
                ))
                .unwrap_or_default();
                let why = log
                    .lines()
                    .rev()
                    .find(|l| l.contains("Error") || l.contains("error"))
                    .unwrap_or("its log says nothing")
                    .to_string();
                return Err(not_now(format!(
                    "the monitor that was to receive the machine did not get to wait for it: {why}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    .await;
    match made_here {
        Ok(direct) => {
            made["direct"] = json!(direct);
            Ok(made)
        }
        Err(e) => {
            // Nothing of it stays: neither the machine nor what came.
            if let Some(a) = forget(&a.id) {
                if a.landing.lock().unwrap().is_none() {
                    let _ = crate::delete_here(&id).await;
                }
                discard(a).await;
            }
            Err(e)
        }
    }
}

/// Whether the machine that was to be handed over running runs here.
async fn runs_here(a: &Arc<Arrival>) -> bool {
    let landing = a.landing.lock().unwrap().clone();
    match landing {
        Some(l) => crate::vm::runner::order(&l.machine, "status", MONITOR)
            .await
            .is_ok_and(|said| said == "running"),
        None => false,
    }
}

/// The machine was handed over and runs here: it is this cluster's now.
async fn settled(a: &Arc<Arrival>) -> anyhow::Result<Value> {
    let Some(landing) = a.landing.lock().unwrap().take() else {
        return Err(not_now("no monitor waits for that machine"));
    };
    let id = landing.machine;
    let _ = std::fs::remove_file(VmState::dir(&id).join(HALFWAY));
    crate::monitor::started_by_hand(&id);
    let wanted = registry::wanted(&id, registry::Desired::Running).await;
    // The map of what its disks were sent by is no backup's.
    let _ = crate::vm::runner::order(&id, &format!("changed forget send-{}", a.id), MONITOR).await;
    if let Ok(s) = VmState::load(&id) {
        crate::vm::runner::announce(&s);
    }
    note(Level::Info, Some((&id, &a.name)), format!("The machine {} of the cluster {} arrived here running, handed over by the monitor it ran on there: {} disk(s) of {} in all.", a.was.name, a.from, a.offer.disks.len(), size(a.offer.disks.iter().map(|d| d.bytes).sum())));
    if let Err(e) = &wanted {
        note(Level::Error, Some((&id, &a.name)), format!("It arrived running and the cluster's record could not be made to say that it should run: {e:#}. If its node fails it is not started elsewhere until it is started once by hand."));
    }
    if let Some(a) = forget(&a.id) {
        discard(a).await;
    }
    Ok(json!({ "runs": true, "id": id }))
}

/// `POST /api/arrivals/:id/landed`: the cluster that had the machine asks
/// whether it runs here, having told the monitor here to run it. If it
/// does, it is this cluster's from now on.
pub async fn landed(
    Extension(me): Extension<Claims>,
    UrlPath(id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let Some(from) = from_a_link(&me) else {
        return failed(StatusCode::FORBIDDEN, "only a linked cluster sends this");
    };
    let Some(a) = arrival(&id).filter(|a| a.from == from) else {
        // An arrival this API does not know: it started after it, or it was
        // settled already. What this node has on its own disk says the rest,
        // once what was left half way has been seen to.
        let machine = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v["machine"].as_str().map(str::to_string));
        let Some(machine) = machine.filter(|m| {
            m.starts_with("vm-") && m.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        }) else {
            return failed(
                StatusCode::NOT_FOUND,
                "this node is not waiting for that machine",
            );
        };
        if !RESETTLED.load(Relaxed) {
            return failed(
                StatusCode::SERVICE_UNAVAILABLE,
                "this node has just started and has not yet looked at what was arriving",
            );
        }
        let there = VmState::dir(&machine).exists();
        let half_way = VmState::dir(&machine).join(HALFWAY).exists();
        let runs = there
            && !half_way
            && crate::vm::runner::order(&machine, "status", MONITOR)
                .await
                .is_ok_and(|said| said == "running");
        return Json(json!({ "runs": runs, "known": false, "there": there })).into_response();
    };
    if !runs_here(&a).await {
        return Json(json!({ "runs": false })).into_response();
    }
    match crate::events::spawn_for_who_asked(async move { settled(&a).await }).await {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => failed(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("taking the machine ended badly: {e}"),
        ),
    }
}

/// `DELETE /api/arrivals/:id`: the cluster that was sending gives up.
/// What comes back says whether anything was discarded here, and so
/// whether the machine can no longer run here: one that runs already is
/// not killed for this.
pub async fn give_up(Extension(me): Extension<Claims>, UrlPath(id): UrlPath<String>) -> Response {
    let Some(from) = from_a_link(&me) else {
        return failed(StatusCode::FORBIDDEN, "only a linked cluster sends this");
    };
    let Some(a) = arrival(&id).filter(|a| a.from == from) else {
        // Not known here. Once what an API that ended left half way has been
        // seen to, the machine itself says the rest: it is here, or it is not.
        if !RESETTLED.load(Relaxed) {
            return failed(
                StatusCode::SERVICE_UNAVAILABLE,
                "this node has just started and has not yet looked at what was arriving",
            );
        }
        return Json(json!({ "discarded": false, "known": false })).into_response();
    };
    if runs_here(&a).await {
        return Json(json!({ "discarded": false, "known": true, "runs": true })).into_response();
    }
    if let Some(a) = forget(&id) {
        discard(a).await;
    }
    Json(json!({ "discarded": true, "known": true })).into_response()
}

// ---- here: a machine leaves -----------------------------------------------------------------

static LEAVING: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The cluster `id` is being sent to, if it is: nothing else is done
/// with it meanwhile.
pub fn leaving(id: &str) -> Option<String> {
    LEAVING.lock().unwrap().iter().find(|(m, _)| m == id).map(|(_, to)| to.clone())
}

struct Marked(String);

impl Drop for Marked {
    fn drop(&mut self) {
        LEAVING.lock().unwrap().retain(|(m, _)| *m != self.0);
    }
}

fn mark(id: &str, to: &str) -> Option<Marked> {
    let mut all = LEAVING.lock().unwrap();
    if all.iter().any(|(m, _)| m == id) {
        return None;
    }
    all.push((id.to_string(), to.to_string()));
    Some(Marked(id.to_string()))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SendRequest {
    /// The linked cluster it goes to, by name or identifier.
    pub cluster: String,
    pub name: Option<String>,
    pub storage: Option<String>,
    pub network: Option<String>,
    pub new_address: bool,
    /// It stays here too.
    pub clone: bool,
    /// It is running, and goes on running while its disks are sent.
    pub live: bool,
    /// Who asks, as the node that was asked knows them: said from member
    /// to member, never read from a request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_as: Option<Claims>,
}

/// `POST /api/vms/:id/send`: send a machine that is switched off to a
/// linked cluster. It answers when the machine is made there, which
/// takes as long as sending its disks and reading them again.
pub async fn send(Extension(me): Extension<Claims>, UrlPath(id): UrlPath<String>, Json(req): Json<SendRequest>) -> Response {
    if me.provider == "link" {
        return failed(StatusCode::FORBIDDEN, "a machine is sent to another cluster by someone signed in to the cluster that has it");
    }
    let req = SendRequest { asked_as: Some(me), ..req };
    if let Some(answer) = registry::pass_on_with(&id, "send", serde_json::to_value(&req).ok()).await {
        return answer;
    }
    send_here(id, req).await
}

pub async fn send_for_peers(headers: HeaderMap, UrlPath(id): UrlPath<String>, Json(req): Json<SendRequest>) -> Response {
    if !registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    send_here(id, req).await
}

async fn send_here(id: String, req: SendRequest) -> Response {
    match crate::events::spawn_for_who_asked(async move { sent(&id, req).await }).await {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(e)) => refused(e),
        Err(e) => failed(StatusCode::INTERNAL_SERVER_ERROR, format!("sending the machine ended badly: {e}")),
    }
}

/// Why a machine as it is cannot be sent, if it cannot.
fn cannot_be_sent(s: &VmState, suspended: bool, snapshots: usize, req: &SendRequest) -> Option<String> {
    let name = &s.name;
    match (s.is_alive(), req.live, req.clone) {
        (true, false, _) => return Some(format!("{name} is running: shut it down first, or send a copy of it as it runs (--clone --live). A machine goes to another cluster switched off")),
        (true, true, _) if s.power_state == "Paused" => return Some(format!("{name} is paused: continue it first")),
        (true, true, false) if s.network.is_none() => {
            return Some(format!("{name} runs on the machines' own network of this cluster, which does not reach another: a running machine is moved only on a network of the site that both clusters have. Send a copy of it as it runs (--clone --live), or send it switched off"))
        }
        (true, true, false) if req.new_address || req.network.as_deref().is_some_and(|n| Some(n.trim()) != s.network.as_deref()) => {
            return Some(format!("{name} is handed over running with the network and the address it has: leave --network and --new-address out, or send it switched off"))
        }
        (false, true, _) => return Some(format!("{name} is not running: send it without --live")),
        _ => {}
    }
    if suspended {
        return Some(format!("{name} is suspended: part of what it had is in memory and not on its disks. Start it and shut it down first"));
    }
    let Some(boot) = s.disk_path.as_deref() else {
        return Some(format!("{name} has no disk of its own to send"));
    };
    if crate::replicated::of_path(boot).is_some() {
        return Some(format!("{name} is on a replicated store, and a machine is not sent from there yet"));
    }
    if crate::lvm::of_path(boot).is_some() {
        return Some(format!("{name} is on a store made of a LUN, and a machine is not sent from there yet"));
    }
    if let Some(d) = s.disks.iter().find(|d| d.device) {
        return Some(format!("the disk {} of {name} is a device of its node, and only disks that Caimanos made are sent", d.id));
    }
    // What is set on its card here is of this cluster: the other would not have it.
    if !req.clone && (s.mirror.is_some() || s.nics.iter().any(|n| n.mirror.is_some())) {
        return Some(format!("what the card of {name} carries is mirrored to another machine of this cluster, and that does not go with it: take the mirror away first, or send a clone"));
    }
    if snapshots > 0 {
        return Some(format!("{name} has {snapshots} snapshot(s), and they would not go with it: delete them first, or send a clone of the machine"));
    }
    None
}

/// Pieces still to send, at most, for the last round of a running
/// machine to be made: they are read with the machine stopped.
const LAST_ROUND: u64 = 32;
/// Rounds a running machine's disks are given to fall to that. They are
/// given fewer when it writes as much in a round as the round sent.
const ROUNDS: u32 = 8;

/// Whether rounds that each leave the share this one left of the one
/// before (`left` of `before` pieces) would still be above the last
/// round's size once the `rounds_to_come` are done: then they are not
/// begun, and the machine is not stopped again for them.
fn never_there(left: u64, before: u64, rounds_to_come: u32) -> bool {
    if before == 0 || left <= LAST_ROUND {
        return false;
    }
    let share = left as f64 / before as f64;
    left as f64 * share.powi(rounds_to_come as i32) > LAST_ROUND as f64
}
const MONITOR: Duration = Duration::from_secs(30);

/// A running machine stopped for a moment, to take what was written to
/// its disks since the last time. It goes on when this is let go of, or
/// dropped: nothing leaves a machine stopped for a copy.
struct Stopped {
    id: String,
    going: bool,
}

impl Stopped {
    async fn now(id: &str, name: &str) -> anyhow::Result<Self> {
        if let Err(e) = crate::stood::still(id, "a copy of it to be sent to another cluster", "pause", MONITOR).await {
            let _ = crate::stood::go_on(id, MONITOR).await;
            return Err(not_now(format!("{name} could not be stopped for a moment to see what it wrote ({e:#}), and goes on as it was")));
        }
        Ok(Self { id: id.to_string(), going: false })
    }

    async fn go_on(mut self, name: &str) -> anyhow::Result<()> {
        self.going = true;
        if let Err(e) = crate::stood::go_on(&self.id, MONITOR).await {
            if let Ok(mut left) = VmState::load(&self.id) {
                left.power_state = "Paused".to_string();
                let _ = left.update();
            }
            note(Level::Error, Some((&self.id, name)), format!("Stopped for a moment while a copy of it was sent, and it could not be let go on: {e:#}. It is paused: caimanos vm continue {name}."));
            return Err(not_now(format!("{name} could not be let go on ({e:#}). It is paused: caimanos vm continue {name}")));
        }
        Ok(())
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        if !self.going {
            let id = self.id.clone();
            tokio::spawn(async move {
                let _ = crate::stood::go_on(&id, MONITOR).await;
            });
        }
    }
}

/// With the machine stopped: the pieces of each of `files` written since
/// the map `tag` was last taken, and the map begun again from now.
async fn written_since(id: &str, name: &str, tag: &str, round: u32, files: &[(String, PathBuf)]) -> anyhow::Result<Vec<Vec<u64>>> {
    let unnoted = || not_now(format!("the monitor of {name} does not note what is written to its disks: it was started by an earlier version. Shut it down and start it once, or send it switched off"));
    let answer = crate::vm::runner::order(id, &format!("changed cut {tag}"), MONITOR).await.map_err(|_| unnoted())?;
    crate::vm::runner::order(id, &format!("changed keep {tag} round-{round}"), MONITOR).await.map_err(|_| unnoted())?;
    if round == 0 {
        // The first taking only begins the map.
        return Ok(files.iter().map(|_| Vec::new()).collect());
    }
    let noted = crate::changed::cut(&answer);
    files
        .iter()
        .map(|(_, path)| {
            let (_, since) = noted.iter().find(|(disk, _)| Path::new(disk) == path.as_path()).ok_or_else(unnoted)?;
            let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            Ok((0..pieces_of(bytes)).filter(|n| since.has(*n)).collect())
        })
        .collect()
}

/// What the other cluster answered, as an error of ours with its words.
fn theirs(peer: &str, answer: &crate::passes::Answer) -> anyhow::Error {
    let said: Value = serde_json::from_slice(&answer.body).unwrap_or_default();
    let why = said["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("it answered {}", answer.status));
    let why = format!("{peer} says: {why}");
    match answer.status {
        StatusCode::BAD_REQUEST => invalid(why),
        StatusCode::FORBIDDEN => invalid(format!("{why}. Sending a machine there takes the operator's role there, at least")),
        _ => not_now(why),
    }
}

async fn sent(id: &str, req: SendRequest) -> anyhow::Result<Value> {
    let Some(me) = req.asked_as.clone() else { return Err(invalid("who asks was not said")) };
    let Some(cluster) = crate::cluster::current().await else {
        return Err(not_now("this node is in no cluster, and a machine is sent to a cluster linked with this one"));
    };
    registry::may_change(id).await?;
    let s = VmState::load(id).map_err(|_| invalid(format!("there is no machine {id} on this node")))?;
    let asked = req.cluster.trim();
    let Some(mut peer) = crate::links::linked(&cluster, asked).await else {
        return Err(invalid(format!("this cluster is not linked with one named {asked} (caimanos link list)")));
    };
    let to = peer.called();
    let snapshots = {
        let s = s.clone();
        off(move || Ok(crate::snapshots::count(&s))).await.unwrap_or(0)
    };
    if let Some(why) = cannot_be_sent(&s, crate::vm::runner::is_suspended(id), snapshots, &req) {
        return Err(not_now(why));
    }
    // Its volumes made apart are other things than the machine.
    if !s.volumes.is_empty() {
        return Err(not_now(format!("{} has volumes attached that were made apart: detach them first", s.name)));
    }
    let book = crate::volumes::book::Book::here().await;
    for d in &s.disks {
        if let Some(volume) = &d.volume {
            if let Some((_, v)) = book.get(volume).await {
                if !v.with_machine {
                    return Err(not_now(format!("the volume {} is attached to {} and was made apart: it does not go with the machine. Detach it first", v.name, s.name)));
                }
            }
        }
    }
    let Some(marked) = mark(id, &to) else {
        return Err(not_now(format!("{} is being sent to {} already", s.name, leaving(id).unwrap_or_default())));
    };
    let record = registry::record(&cluster, id).await;
    let groups = record.as_ref().map(|r| r.groups.clone()).unwrap_or_default();
    let mut files = vec![("boot".to_string(), PathBuf::from(s.disk_path.clone().unwrap_or_default()))];
    files.extend(s.disks.iter().map(|d| (d.id.clone(), PathBuf::from(&d.path))));
    let mut disks = Vec::new();
    for (disk, path) in &files {
        let (path, disk) = (path.clone(), disk.clone());
        let bytes = off(move || std::fs::metadata(&path).map(|m| m.len()).map_err(|e| anyhow::anyhow!("the disk {} cannot be read: {e}", path.display()))).await?;
        disks.push(OfferedDisk { id: disk, bytes });
    }
    let total: u64 = disks.iter().map(|d| d.bytes).sum();
    // Its address is the one the cluster's record claimed for it.
    let mut machine = serde_json::to_value(&s)?;
    if machine["ip"].is_null() {
        if let Some(ip) = record.as_ref().and_then(|r| r.ip.clone()) {
            machine["ip"] = json!(ip);
        }
    }
    let sender = Some(Sender {
        cluster: crate::identity::of(&cluster).await.map(|i| i.id).unwrap_or_default(),
        node: cluster.id(),
        name: crate::timing::name_of(&cluster, cluster.id()).await,
        network: match &s.network {
            Some(name) => crate::networks::find(name).await,
            None => None,
        },
        more: {
            let mut more = Vec::new();
            for name in s.nics.iter().flat_map(crate::nics::networks_of) {
                if let Some(net) = crate::networks::find(&name).await {
                    more.push(net);
                }
            }
            more
        },
    });
    if req.live && !req.clone && s.is_alive() && sender.as_ref().and_then(|s| s.network.as_ref()).is_some_and(|n| n.internal.is_some()) {
        return Err(not_now(format!("{} runs on an internal network of this cluster, which does not reach another: a running machine is moved only on a network of the site that both clusters have. Send a copy of it as it runs (--clone --live), or send it switched off", s.name)));
    }
    let offer = Offer { machine, groups, disks: disks.clone(), name: req.name.clone(), storage: req.storage.clone(), network: req.network.clone(), new_address: req.new_address, clone: req.clone, live: req.live && !req.clone && s.is_alive(), sender };
    let ask = |peer: crate::links::Peer, method: Method, path: String, body: Bytes, sum: Option<String>, patience: Duration| {
        let (cluster, me) = (cluster.clone(), me.clone());
        async move { crate::passes::carried_with(&cluster, &peer, &me, method, &path, sum.is_none().then(|| axum::http::HeaderValue::from_static("application/json")), sum.map(|s| (SUM, s)), body, patience).await }
    };
    let unanswered = |to: &str| not_now(format!("{to} does not answer"));
    // Whether it fits there.
    let answer = match ask(peer.clone(), Method::POST, "/api/arrivals".into(), Bytes::from(serde_json::to_vec(&offer)?), None, SOON).await {
        Ok(answer) if answer.status.is_success() => answer,
        Ok(answer) => return Err(theirs(&to, &answer)),
        Err(crate::passes::Unanswered::Here(why)) => return Err(not_now(why)),
        Err(crate::passes::Unanswered::There) => return Err(unanswered(&to)),
    };
    let taken: Value = serde_json::from_slice(&answer.body).unwrap_or_default();
    let Some(arrival) = taken["arrival"].as_str().map(str::to_string) else {
        return Err(not_now(format!("{to} answered something this version does not read")));
    };
    // The node that took it is the one the rest is sent to.
    if let Some(fingerprint) = taken["fingerprint"].as_str() {
        if peer.ends.iter().any(|e| e.fingerprint == fingerprint) {
            peer.ends.retain(|e| e.fingerprint == fingerprint);
        }
    }
    let job = crate::backups::begin(if req.clone { "send a copy" } else { "send" }, &s.name, None, &to);
    let going = job.going();
    going.more(total);
    let began = Instant::now();
    let live = req.live && s.is_alive();
    // Handed over running, not copied: its monitor gives it to one there.
    let hand_over = live && !req.clone;
    let mut handed: Option<Value> = None;
    let tag = format!("send-{arrival}");
    let mut rounds: Vec<u64> = Vec::new();
    let mut stood_still_ms = 0u64;
    let carried = async {
        let mut sent_bytes = 0u64;
        // One piece, as it is on the disk now or as it was read before: sent
        // unless it is all zeros and `empties` are not to be.
        let put = |disk: String, n: u64, data: Vec<u8>, sum: Option<String>, empties: bool| {
            let (peer, to, arrival) = (peer.clone(), to.clone(), arrival.clone());
            let ask = &ask;
            async move {
                let len = data.len() as u64;
                if sum.is_none() && !empties {
                    return Ok::<u64, anyhow::Error>(0);
                }
                let header = sum.clone().unwrap_or_else(|| sha256(&data));
                let data = Bytes::from(data);
                let path = format!("/api/arrivals/{arrival}/disks/{disk}/{n}");
                let mut tries = 0;
                loop {
                    tries += 1;
                    match ask(peer.clone(), Method::PUT, path.clone(), data.clone(), Some(header.clone()), SOON).await {
                        Ok(answer) if answer.status.is_success() => break,
                        // A piece that arrived changed is sent again; anything else it says is final.
                        Ok(answer) if answer.status != StatusCode::BAD_REQUEST || tries >= 3 => return Err(theirs(&to, &answer)),
                        Err(crate::passes::Unanswered::Here(why)) => return Err(not_now(why)),
                        Err(crate::passes::Unanswered::There) if tries >= 5 => return Err(not_now(format!("{to} does not answer"))),
                        _ => tokio::time::sleep(Duration::from_secs(2 * tries)).await,
                    }
                }
                Ok(len)
            }
        };
        let read = |file: Arc<std::fs::File>, bytes: u64, n: u64| {
            off(move || {
                let mut buf = Vec::new();
                let any = piece(&file, bytes, n, &mut buf).map_err(|e| anyhow::anyhow!("the disk cannot be read: {e}"))?;
                let sum = any.then(|| sha256(&buf));
                Ok((buf, sum))
            })
        };
        // A running machine: from here on its monitor notes what it writes.
        if live {
            let stopped = Stopped::now(id, &s.name).await?;
            let begun = written_since(id, &s.name, &tag, 0, &files).await;
            stopped.go_on(&s.name).await?;
            begun?;
        }
        let mut opened = Vec::new();
        let mut of_disks: Vec<Vec<Option<String>>> = Vec::new();
        for ((disk, path), offered) in files.iter().zip(&disks) {
            let file = {
                let path = path.clone();
                Arc::new(off(move || std::fs::File::open(&path).map_err(|e| anyhow::anyhow!("the disk {} cannot be read: {e}", path.display()))).await?)
            };
            let mut of_disk = Vec::with_capacity(pieces_of(offered.bytes) as usize);
            for n in 0..pieces_of(offered.bytes) {
                if going.called_off() {
                    return Err(not_now("sending it was called off"));
                }
                let (data, sum) = read(file.clone(), offered.bytes, n).await?;
                let len = data.len() as u64;
                sent_bytes += put(disk.clone(), n, data, sum.clone(), false).await?;
                of_disk.push(sum);
                going.done.fetch_add(len, Relaxed);
            }
            opened.push(file);
            of_disks.push(of_disk);
        }
        // What it wrote meanwhile, round after round, until so little is
        // left that it can be read with the machine stopped for a moment.
        let mut round = 0u32;
        // What the round before sent: of the first, the pieces that were not empty.
        let mut before: u64 = of_disks.iter().map(|d| d.iter().filter(|sum| sum.is_some()).count() as u64).sum();
        let mut still = Duration::ZERO;
        while live {
            round += 1;
            if going.called_off() {
                return Err(not_now("sending it was called off"));
            }
            let stood = Instant::now();
            let stopped = Stopped::now(id, &s.name).await?;
            let written = match written_since(id, &s.name, &tag, round, &files).await {
                Ok(written) => written,
                Err(e) => {
                    stopped.go_on(&s.name).await?;
                    return Err(e);
                }
            };
            let left: u64 = written.iter().map(|w| w.len() as u64).sum();
            // It wrote as many pieces as were sent meanwhile, or more, and is
            // far from the last round: the rounds to come would be no smaller.
            let no_nearer = (left > 4 * LAST_ROUND && left >= before) || never_there(left, before, ROUNDS.saturating_sub(round));
            before = left;
            rounds.push(left);
            if left > LAST_ROUND && (round >= ROUNDS || no_nearer) {
                stopped.go_on(&s.name).await?;
                still += stood.elapsed();
                return Err(not_now(format!(
                    "{} writes to its disks faster than they get to {to}: after {round} round(s) {left} pieces of {} MiB were still to send. It goes on here as it was, and stood still {} ms in all for this; send it switched off, or when it writes less",
                    s.name,
                    PIECE >> 20,
                    still.as_millis()
                )));
            }
            let last = left <= LAST_ROUND;
            let mut held = Vec::new();
            // One that is handed over is not stopped here for its last
            // pieces: they are taken once its monitor has stopped it.
            if last && !hand_over {
                // Read now, as the machine stands still: this is the moment the copy is of.
                let began = Instant::now();
                for (at, pieces) in written.iter().enumerate() {
                    for n in pieces {
                        match read(opened[at].clone(), disks[at].bytes, *n).await {
                            Ok(read) => held.push((at, *n, read)),
                            Err(e) => {
                                stopped.go_on(&s.name).await?;
                                return Err(e);
                            }
                        }
                    }
                }
                stopped.go_on(&s.name).await?;
                stood_still_ms = began.elapsed().as_millis() as u64;
            } else {
                stopped.go_on(&s.name).await?;
            }
            still += stood.elapsed();
            going.more(written.iter().zip(&disks).map(|(w, d)| w.iter().map(|n| PIECE.min(d.bytes - n * PIECE)).sum::<u64>()).sum());
            // The last round's pieces are the ones read as it stood still;
            // any other round's are read one at a time as they are sent,
            // however many they are.
            let mut held = held.into_iter();
            for (at, pieces) in written.iter().enumerate() {
                for n in pieces {
                    if going.called_off() {
                        return Err(not_now("sending it was called off"));
                    }
                    let (data, sum) = match held.next() {
                        Some((_, _, read)) => read,
                        None => read(opened[at].clone(), disks[at].bytes, *n).await?,
                    };
                    let len = data.len() as u64;
                    // Sent even when it is all zeros now: it may not have been.
                    sent_bytes += put(files[at].0.clone(), *n, data, sum.clone(), true).await?;
                    of_disks[at][*n as usize] = sum;
                    going.done.fetch_add(len, Relaxed);
                }
            }
            if last {
                break;
            }
        }
        let sums: BTreeMap<String, String> = files.iter().zip(&of_disks).map(|((disk, _), of_disk)| (disk.clone(), whole(of_disk))).collect();
        if hand_over {
            // Every disk is read again there, the machine made, and a monitor
            // started that waits for this one's to hand it over.
            let Some(key) = registry::fresh_key() else { return Err(not_now("this node could not make a key for the move")) };
            let body = Bytes::from(serde_json::to_vec(&json!({ "sums": sums, "key": key }))?);
            let made: Value = match ask(peer.clone(), Method::POST, format!("/api/arrivals/{arrival}/receive"), body, None, AT_THE_END).await {
                Ok(answer) if answer.status.is_success() => serde_json::from_slice(&answer.body).unwrap_or_default(),
                Ok(answer) => return Err(theirs(&to, &answer)),
                Err(crate::passes::Unanswered::Here(why)) => return Err(not_now(why)),
                Err(crate::passes::Unanswered::There) => return Err(unanswered(&to)),
            };
            let Some(direct) = made["direct"].as_str().map(str::to_string) else {
                return Err(not_now(format!("{to} did not say where its monitor waits: it runs a version that does not take a running machine")));
            };
            // Answers when the move needs a decision or is over; called off, it is cut.
            let wait = || async {
                let waiting = crate::vm::runner::order(id, "migrate-wait", Duration::from_secs(2 * 3600));
                tokio::pin!(waiting);
                loop {
                    tokio::select! {
                        said = &mut waiting => {
                            let said = said.map_err(|e| not_now(format!("the monitor of {} no longer says how the move goes: {e:#}", s.name)))?;
                            return Ok::<Value, anyhow::Error>(serde_json::from_str(&said).unwrap_or_default());
                        }
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {
                            if going.called_off() {
                                let _ = crate::vm::runner::order(id, "migrate-cut", MONITOR).await;
                            }
                        }
                    }
                }
            };
            let kept = |went: &Value| not_now(format!("{} could not be handed to {to}: {}. It goes on running here", s.name, went["error"].as_str().unwrap_or("its monitor did not say why")));
            crate::vm::runner::order(id, &format!("migrate tcp:{direct} hold apart key={key}"), MONITOR).await.map_err(|e| not_now(format!("the monitor of {} could not start handing it over: {e:#}. It goes on running here", s.name)))?;
            let went = wait().await?;
            if went["phase"] != "ready" {
                return Err(kept(&went));
            }
            // Stopped, on both sides. The pieces written since the last round
            // cross now, and are read again there one by one.
            let give_back = |why: anyhow::Error| async move {
                let _ = crate::vm::runner::order(id, "migrate-abort", MONITOR).await;
                let _ = wait().await;
                why
            };
            let written = match written_since(id, &s.name, &tag, round + 1, &files).await {
                Ok(written) => written,
                Err(e) => return Err(give_back(e).await),
            };
            let left: u64 = written.iter().map(|w| w.len() as u64).sum();
            rounds.push(left);
            if left > 8 * LAST_ROUND || going.called_off() {
                let why = if going.called_off() { "sending it was called off".to_string() } else { format!("{} wrote {left} pieces of {} MiB to its disks while it was being handed over, more than can cross with it stopped. It goes on running here; send it when it writes less", s.name, PIECE >> 20) };
                return Err(give_back(not_now(why)).await);
            }
            going.more(written.iter().zip(&disks).map(|(w, d)| w.iter().map(|n| PIECE.min(d.bytes - n * PIECE)).sum::<u64>()).sum());
            // The machine stands still for as long as this takes: a cluster
            // that does not take the pieces at once is not waited for.
            let crossing = async {
                let mut crossed = 0;
                for (at, pieces) in written.iter().enumerate() {
                    for n in pieces {
                        let (data, sum) = read(opened[at].clone(), disks[at].bytes, *n).await?;
                        let len = data.len() as u64;
                        crossed += put(files[at].0.clone(), *n, data, sum, true).await?;
                        going.done.fetch_add(len, Relaxed);
                    }
                }
                Ok::<u64, anyhow::Error>(crossed)
            };
            match tokio::time::timeout(STOPPED_FOR_THE_LAST, crossing).await {
                Ok(Ok(crossed)) => sent_bytes += crossed,
                Ok(Err(e)) => return Err(give_back(e).await),
                Err(_) => {
                    return Err(give_back(not_now(format!("{to} did not take in {} s the last of what {} wrote, with the machine stopped for it. It goes on running here; send it again when {to} answers as it should", STOPPED_FOR_THE_LAST.as_secs(), s.name))).await)
                }
            }
            // From the word to run on, its monitor here ends: that is no fall
            // to start it again after, here or on another node.
            crate::monitor::on_purpose(id);
            let _ = registry::wanted(id, registry::Desired::Stopped).await;
            let stays = || async {
                crate::monitor::started_by_hand(id);
                let _ = registry::wanted(id, registry::Desired::Running).await;
            };
            if let Err(e) = crate::vm::runner::order(id, "migrate-commit", MONITOR).await {
                stays().await;
                return Err(give_back(not_now(format!("the monitor of {} did not take the word to go ahead: {e:#}. It goes on running here", s.name))).await);
            }
            let which = Bytes::from(json!({ "machine": id }).to_string());
            // What came of a word given to the monitor: it still says "ready"
            // for the instant before it takes the word. If the monitor is
            // gone, only the other cluster can say where the machine is.
            let decided = || async {
                loop {
                    match wait().await {
                        Ok(went) if went["phase"] == "ready" => tokio::time::sleep(Duration::from_millis(20)).await,
                        Ok(went) => return Ok::<Value, anyhow::Error>(went),
                        Err(e) => {
                            for _ in 0..15 {
                                let there = ask(peer.clone(), Method::POST, format!("/api/arrivals/{arrival}/landed"), which.clone(), None, SOON).await.ok().filter(|a| a.status.is_success()).and_then(|a| serde_json::from_slice::<Value>(&a.body).ok());
                                if there.is_some_and(|t| t["runs"] == true) {
                                    return Ok(json!({ "phase": "done", "settled": true }));
                                }
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                            return Err(not_now(format!("{e:#}, after it was told to hand {} over, and {to} does not say that it runs there. Here it is not running and is not started again by itself: look in {to} before starting it here, so that it never runs in both", s.name)));
                        }
                    }
                }
            };
            let mut went = decided().await?;
            let mut told = false;
            while went["phase"] == "unsure" {
                // The word to run was sent and not answered. Nothing here can
                // tell where the machine is: the other cluster is asked, and
                // until it answers the machine stays stopped.
                let there = ask(peer.clone(), Method::POST, format!("/api/arrivals/{arrival}/landed"), which.clone(), None, SOON).await.ok().filter(|a| a.status.is_success()).and_then(|a| serde_json::from_slice::<Value>(&a.body).ok());
                if there.as_ref().is_some_and(|t| t["runs"] == true) {
                    let _ = crate::vm::runner::order(id, "migrate-commit", MONITOR).await;
                    went = decided().await?;
                    handed = Some(json!({ "settledThere": true }));
                    continue;
                }
                // The node there started anew meanwhile and, by what it has
                // on its own disk and not by any record, the machine is not on it.
                if there.as_ref().is_some_and(|t| t["known"] == false && t["there"] == false) {
                    let _ = crate::vm::runner::order(id, "migrate-abort", MONITOR).await;
                    went = decided().await?;
                    continue;
                }
                // It does not run there, or nobody says. Only once what was
                // made there is gone does it go on here.
                let gone = ask(peer.clone(), Method::DELETE, format!("/api/arrivals/{arrival}"), Bytes::new(), None, SOON).await.ok().filter(|a| a.status.is_success()).and_then(|a| serde_json::from_slice::<Value>(&a.body).ok());
                if gone.as_ref().is_some_and(|g| g["discarded"] == true) {
                    let _ = crate::vm::runner::order(id, "migrate-abort", MONITOR).await;
                    went = decided().await?;
                    continue;
                }
                if !told {
                    told = true;
                    note(Level::Error, Some((id, &s.name)), format!("It was told to run in the cluster {to} and nothing came back, and {to} does not say whether it runs there. It stays stopped here, so that it never runs in both, and this node asks again every few seconds: see that {to} answers."));
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            if went["phase"] != "done" {
                // "failed": its monitor let it go on here.
                stays().await;
                return Err(kept(&went));
            }
            if went["settled"] == true {
                handed = Some(json!({ "settledThere": true }));
            }
            stood_still_ms = went["stoppedMs"].as_u64().unwrap_or(0);
            // It runs there. That cluster is told it is its own now.
            if handed.is_none() {
                let mut settled = false;
                for attempt in 0..5 {
                    if attempt > 0 {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    if let Ok(answer) = ask(peer.clone(), Method::POST, format!("/api/arrivals/{arrival}/landed"), which.clone(), None, SOON).await {
                        if answer.status.is_success() && serde_json::from_slice::<Value>(&answer.body).is_ok_and(|v| v["runs"] == true) {
                            settled = true;
                            break;
                        }
                    }
                }
                handed = Some(json!({ "settledThere": settled }));
            }
            return Ok((made, sent_bytes));
        }
        // Every disk is read again there, and the machine made.
        let body = Bytes::from(serde_json::to_vec(&json!({ "sums": sums }))?);
        match ask(peer.clone(), Method::POST, format!("/api/arrivals/{arrival}/finish"), body, None, AT_THE_END).await {
            Ok(answer) if answer.status.is_success() => Ok((serde_json::from_slice::<Value>(&answer.body).unwrap_or_default(), sent_bytes)),
            Ok(answer) => Err(theirs(&to, &answer)),
            Err(crate::passes::Unanswered::Here(why)) => Err(not_now(why)),
            // Not known: the machine may have been made there.
            Err(crate::passes::Unanswered::There) => Err(anyhow::anyhow!("{to} stopped answering while it made the machine: look there whether {} arrived before sending it again. It was not deleted here", s.name)),
        }
    }
    .await;
    drop(job);
    if live {
        // The map made for this is no backup's.
        let _ = crate::vm::runner::order(id, &format!("changed forget {tag}"), MONITOR).await;
    }
    let (made, sent_bytes) = match carried {
        Ok(made) => made,
        Err(e) => {
            let _ = ask(peer.clone(), Method::DELETE, format!("/api/arrivals/{arrival}"), Bytes::new(), None, SOON).await;
            note(Level::Warn, Some((id, &s.name)), format!("It was being sent to the cluster {to} and it did not get there: {e:#}. It is here as it was."));
            return Err(e);
        }
    };
    let there = made["id"].as_str().unwrap_or_default().to_string();
    let seconds = began.elapsed().as_secs_f64();
    let mut figures = format!("{} disk(s) of {} in all, {} sent, in {} s", disks.len(), size(total), size(sent_bytes), seconds.round());
    if hand_over {
        figures.push_str(&format!("; it went on running, {} round(s) for what it wrote meanwhile, and it was stopped {stood_still_ms} ms as it was handed over", rounds.len()));
    } else if live {
        figures.push_str(&format!("; it went on running, {} round(s) for what it wrote meanwhile, and the copy is of it as it stood for the last, {stood_still_ms} ms", rounds.len()));
    }
    let named = if there == id { String::new() } else { format!(" There it is {there}.") };
    let mut answer = json!({
        "cluster": to, "id": there, "name": made["name"], "was": id, "address": made["address"], "node": made["node"], "storage": made["storage"], "network": made["network"],
        "bytes": total, "sentBytes": sent_bytes, "seconds": seconds, "clone": req.clone, "deletedHere": false,
    });
    if live {
        answer["live"] = json!(true);
        answer["rounds"] = json!(rounds);
        answer["stoodStillMs"] = json!(stood_still_ms);
    }
    if req.clone {
        note(Level::Info, Some((id, &s.name)), format!("A copy of it was sent to the cluster {to}, where it is switched off: {figures}.{named}"));
        return Ok(answer);
    }
    let how_there = if hand_over { "it runs" } else { "it is switched off" };
    if let Some(handed) = &handed {
        answer["handedOver"] = json!(true);
        answer["settledThere"] = handed["settledThere"].clone();
        if handed["settledThere"] != true {
            note(Level::Error, Some((id, &s.name)), format!("It was handed over to the cluster {to} and runs there, but {to} did not answer to take it as its own: there it shows as switched off until it is told. Do not start it here."));
        }
    }
    // It is made there: now, and only now, it is deleted here.
    drop(marked);
    let deleted = crate::delete_here(id).await;
    if deleted.status().is_success() {
        answer["deletedHere"] = json!(true);
        note(Level::Info, Some((id, &s.name)), format!("It went to the cluster {to}, where {how_there}, and was deleted here: {figures}.{named}"));
    } else {
        let body = axum::body::to_bytes(deleted.into_body(), 1 << 20).await.unwrap_or_default();
        let why = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| "it could not be deleted".into());
        answer["notDeletedBecause"] = json!(why);
        note(Level::Error, Some((id, &s.name)), format!("It went to the cluster {to} and is made there, but it could not be deleted here: {why}. Delete it here by hand, and do not start it: the same machine would run in two clusters."));
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_that_would_not_get_there_are_not_begun() {
        // Halving each time, 2000 pieces get under 32 in seven rounds more.
        assert!(!never_there(2000, 4000, 7));
        // Leaving nine tenths each time they do not.
        assert!(never_there(3600, 4000, 7));
        // Few enough already, or nothing to compare with: go on.
        assert!(!never_there(20, 4000, 0));
        assert!(!never_there(500, 0, 7));
        // No round left and still too many.
        assert!(never_there(500, 4000, 0));
    }

    #[test]
    fn a_disk_sums_the_same_whatever_holes_each_side_keeps() {
        let dir = std::env::temp_dir().join(format!("caiman-moving-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = 2 * PIECE + 4096;
        // One written whole, zeros included; the other with a hole.
        let mut data = vec![0u8; bytes as usize];
        data[..PIECE as usize].iter_mut().enumerate().for_each(|(i, b)| *b = (i * 31) as u8 | 1);
        data[(2 * PIECE) as usize..].fill(7);
        let (full, sparse) = (dir.join("full.img"), dir.join("sparse.img"));
        std::fs::write(&full, &data).unwrap();
        let f = std::fs::File::create(&sparse).unwrap();
        f.set_len(bytes).unwrap();
        f.write_all_at(&data[..PIECE as usize], 0).unwrap();
        f.write_all_at(&data[(2 * PIECE) as usize..], 2 * PIECE).unwrap();
        let sums_of = |path: &Path| {
            let file = std::fs::File::open(path).unwrap();
            let mut buf = Vec::new();
            (0..pieces_of(bytes)).map(|n| piece(&file, bytes, n, &mut buf).unwrap().then(|| sha256(&buf))).collect::<Vec<_>>()
        };
        let (a, b) = (sums_of(&full), sums_of(&sparse));
        assert_eq!(a.len(), 3);
        assert!(a[0].is_some() && a[1].is_none() && a[2].is_some(), "the piece of zeros is said as such");
        assert_eq!(whole(&a), whole(&b));
        // One byte changed anywhere is another disk.
        f.write_all_at(&[9], PIECE + 5).unwrap();
        assert_ne!(whole(&sums_of(&sparse)), whole(&a));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_cannot_be_sent_is_said_before_anything_is_asked_of_the_other_cluster() {
        let mut s: VmState = serde_json::from_value(json!({
            "id": "vm-0a0b0c0d", "uuid": "u", "name": "web", "status": "SHUT_OFF", "pid": null, "powerState": "Stopped", "taskState": null, "cpus": 1, "memMib": 512, "flavor": null,
            "baseImage": null, "diskPath": "/var/lib/caiman/vms/vm-0a0b0c0d/disk.img", "diskSizeGib": null, "volumes": [], "ip": null, "mac": "02:ca:0a:0b:0c:0d", "uplink": "eth0", "tap": null,
            "netMode": null, "nodeName": "n", "hypervisor": "caiman-vmm", "zone": "z", "autostart": false, "pty": null, "consoleLog": null, "kernel": "k", "initrd": null, "labels": {},
            "projectId": null, "userId": null, "securityGroups": [], "launchedAt": null, "terminatedAt": null, "createdAt": "2026-01-01T00:00:00Z", "startedAt": null,
            "cpuUsagePct": 0.0, "memUsedMib": 0, "netRxMbps": 0.0, "netTxMbps": 0.0, "uptimeSecs": 0
        }))
        .expect("a machine as its node keeps it");
        assert_eq!(cannot_be_sent(&s, false, 0, &SendRequest::default()), None);
        assert!(cannot_be_sent(&s, true, 0, &SendRequest::default()).unwrap().contains("suspended"));
        assert!(cannot_be_sent(&s, false, 2, &SendRequest::default()).unwrap().contains("snapshot"));
        // One that is not running is not sent as if it were.
        assert!(cannot_be_sent(&s, false, 0, &SendRequest { live: true, clone: true, ..Default::default() }).unwrap().contains("not running"));
        // Its other cards and what a card is held to go with it; a mirror, on any card, does not.
        s.limit = Some(crate::limits::Limit { in_kbps: Some(1000), out_kbps: None });
        s.nics = vec![ExtraNic { n: 2, mac: "02:cd:00:00:00:02".into(), network: "lab".into(), ip: None, limit: None, mirror: None, trunk: None }];
        assert_eq!(cannot_be_sent(&s, false, 0, &SendRequest::default()), None);
        s.nics[0].mirror = Some(crate::mirrors::Mirror { to: "vm-00000001".into(), card: 0 });
        assert!(cannot_be_sent(&s, false, 0, &SendRequest::default()).unwrap().contains("mirrored"));
        assert_eq!(cannot_be_sent(&s, false, 0, &SendRequest { clone: true, ..Default::default() }), None);
        s.nics.clear();
        s.disk_path = None;
        assert!(cannot_be_sent(&s, false, 0, &SendRequest::default()).unwrap().contains("no disk"));
    }

    #[test]
    fn a_machine_is_sent_once_at_a_time_and_is_free_again_when_that_ends() {
        let first = mark("vm-moving-1", "lisboa").expect("free");
        assert_eq!(leaving("vm-moving-1").as_deref(), Some("lisboa"));
        assert!(mark("vm-moving-1", "roma").is_none());
        drop(first);
        assert_eq!(leaving("vm-moving-1"), None);
    }
}
