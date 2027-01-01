//! This node's place in a cluster of Caimanos nodes.
//!
//! A node is alone until an administrator founds a cluster on it
//! (`caiman-api cluster init`) or joins it to one (`cluster join`). What it
//! needs to take its place again after a restart is kept in two files: the
//! cluster's secret and the address the other members reach this node at.
//!
//! The consensus work is `caiman-cluster`'s. Here: the administrator's
//! commands, the routes members call on each other, and the list of nodes
//! the console shows.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::node::SECRET_HEADER;
use caiman_cluster::{Cluster, Status};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::node::metrics::NodeMetrics;
use crate::vm::state::VmState;

/// Where this node keeps its membership. `CAIMAN_CLUSTER_DIR` moves all of
/// it, which is how several nodes are run on one machine to test them.
fn place(default: &str, name: &str) -> String {
    match std::env::var("CAIMAN_CLUSTER_DIR") {
        Ok(dir) => format!("{}/{name}", dir.trim_end_matches('/')),
        Err(_) => default.to_string(),
    }
}

fn state_dir() -> String {
    place("/var/lib/caiman/cluster", "state")
}

/// Whether this node was made part of a cluster, even if the cluster is
/// not up in this process yet.
pub fn is_member() -> bool {
    std::path::Path::new(&secret_file()).exists()
}

pub fn secret_file() -> String {
    place("/etc/caiman/cluster-secret", "secret")
}

fn addr_file() -> String {
    place("/etc/caiman/cluster-addr", "addr")
}

fn slot() -> &'static RwLock<Option<Cluster>> {
    static SLOT: OnceLock<RwLock<Option<Cluster>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

pub(crate) async fn current() -> Option<Cluster> {
    slot().read().await.clone()
}

/// The secret members show each other.
pub(crate) fn secret() -> String {
    std::fs::read_to_string(secret_file()).unwrap_or_default().trim().to_string()
}

/// A secret nobody could guess, as text.
fn new_secret() -> Result<String> {
    use std::io::Read;
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).context("reading /dev/urandom")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn write_private(path: &str, content: &str) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::io::Write;
    if let Some(dir) = Path::new(path).parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true).create(true).truncate(true).mode(0o600)
        .open(path)
        .with_context(|| format!("writing {path}"))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// `http://host:port`, without a path: what members put in front of the
/// routes they call.
fn checked_addr(addr: &str) -> Result<String> {
    let addr = addr.trim().trim_end_matches('/');
    let rest = addr.strip_prefix("http://").or_else(|| addr.strip_prefix("https://"));
    match rest {
        Some(rest) if !rest.is_empty() && !rest.contains('/') && !rest.contains(char::is_whitespace) => Ok(addr.to_string()),
        _ => bail!("the address must look like http://10.0.0.1:8765"),
    }
}

/// A join token carries what a new node needs: the secret and a member to ask.
fn token_for(secret: &str, member: &str) -> String {
    format!("{secret}@{member}")
}

fn parse_token(token: &str) -> Result<(String, String)> {
    let (secret, member) = token.trim().split_once('@').context("that is not a join token")?;
    if secret.len() < 32 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("that is not a join token");
    }
    Ok((secret.to_string(), checked_addr(member)?))
}

async fn start(addr: &str, secret: &str) -> Result<Cluster> {
    let cluster = Cluster::start(Path::new(&state_dir()), addr, secret).await?;
    *slot().write().await = Some(cluster.clone());
    listen_for_members(&cluster);
    Ok(cluster)
}

/// What this API serves, kept for the members' own port.
static APP: std::sync::OnceLock<axum::Router> = std::sync::OnceLock::new();

/// Called once the API's routes exist: they are what members are served.
pub fn serve_members(app: axum::Router) {
    let _ = APP.set(app);
}

/// Where this node listens for members: `CAIMAN_CLUSTER_LISTEN`, or the
/// port after the API's own.
fn members_listen_addr() -> std::net::SocketAddr {
    if let Some(addr) = std::env::var("CAIMAN_CLUSTER_LISTEN").ok().and_then(|a| a.parse().ok()) {
        return addr;
    }
    let api: std::net::SocketAddr =
        std::env::var("CAIMAN_API_LISTEN").ok().and_then(|a| a.parse().ok()).unwrap_or_else(|| ([0, 0, 0, 0], 8765).into());
    std::net::SocketAddr::new(api.ip(), api.port().wrapping_add(1))
}

/// Open the port only members are let in at, over TLS, each known by its
/// key. The cluster moves to it when every member has one.
fn listen_for_members(cluster: &Cluster) {
    let cluster = cluster.clone();
    tokio::spawn(async move {
        let app = loop {
            match APP.get() {
                Some(app) => break app.clone(),
                None => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        };
        let addr = members_listen_addr();
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                info!("cluster: listening for members on {addr}, over TLS");
                if let Err(e) = cluster.serve_secure(listener, app).await {
                    warn!("cluster: the members' port stopped: {e:#}");
                }
            }
            Err(e) => {
                warn!("cluster: cannot listen for members on {addr}: {e}");
                crate::events::note(
                    crate::events::Level::Error,
                    None,
                    format!("This node cannot open its secure port for members ({addr}): {e}. The cluster cannot move to secure connections until it can."),
                );
            }
        }
    });
}

/// The client and the address to call the member at `addr` with: its
/// secure port once the cluster has moved there.
pub(crate) async fn to(addr: &str) -> (reqwest::Client, String) {
    match current().await {
        Some(cluster) => (cluster.http(), cluster.reach(addr)),
        None => (reqwest::Client::new(), addr.trim_end_matches('/').to_string()),
    }
}

/// Requests between members that came in at the API's own port. Once the
/// cluster has moved to the secure port they are refused there, all of
/// them: a node that asks to join does so at the secure port too.
pub async fn members_only_at_their_port(request: Request, next: axum::middleware::Next) -> Response {
    let path = request.uri().path();
    if path.starts_with("/cluster/") && request.extensions().get::<caiman_cluster::node::FromMember>().is_none() {
        if let Some(cluster) = current().await {
            if cluster.is_secure() {
                return (StatusCode::FORBIDDEN, "members of this cluster talk over their secure port").into_response();
            }
        }
    }
    next.run(request).await
}

/// `GET /api/cluster/security`
pub async fn security() -> Json<Value> {
    let Some(cluster) = current().await else {
        return Json(json!({ "clustered": false }));
    };
    let mut waiting = Vec::new();
    for member in cluster.not_ready_for_secure().await {
        waiting.push(crate::timing::name_of(&cluster, member.id).await);
    }
    Json(json!({
        "clustered": true,
        "secure": cluster.is_secure(),
        "waitingFor": waiting,
        "fingerprint": cluster.fingerprint(),
        "forcedPlain": std::env::var("CAIMAN_CLUSTER_PLAIN").is_ok_and(|v| !v.is_empty() && v != "0"),
    }))
}

/// `PUT /api/cluster/security`: move the cluster to its secure port.
pub async fn make_secure() -> Result<Json<Value>, Failure> {
    let Some(cluster) = current().await else {
        return Err(refused(anyhow::anyhow!("this node is in no cluster")));
    };
    if !cluster.is_secure() {
        cluster.make_secure().await.map_err(refused)?;
        crate::events::note(
            crate::events::Level::Info,
            None,
            "An administrator moved the cluster to secure connections. Members now talk only over TLS, each known by its own key.",
        );
    }
    // This node's copy of the record may not show the move for a moment
    // yet; it was made, so say so.
    let Json(mut answer) = security().await;
    answer["secure"] = json!(true);
    answer["waitingFor"] = json!([]);
    Ok(Json(answer))
}

/// At start-up: take this node's place again if it has one.
pub async fn resume() {
    let (Ok(secret), Ok(addr)) = (std::fs::read_to_string(secret_file()), std::fs::read_to_string(addr_file())) else {
        return; // never founded nor joined: a single node
    };
    match start(addr.trim(), secret.trim()).await {
        Ok(cluster) => info!("cluster: member {} at {}", cluster.id(), cluster.addr()),
        Err(e) => warn!("cluster: could not take this node's place again: {e:#}"),
    }
}

type Failure = (StatusCode, Json<Value>);

fn refused(e: anyhow::Error) -> Failure {
    (StatusCode::CONFLICT, Json(json!({ "error": format!("{e:#}") })))
}

#[derive(Deserialize)]
pub struct InitRequest {
    /// How the other nodes will reach this one.
    addr: String,
    /// What the cluster is called. It can be given, or changed, later.
    #[serde(default)]
    name: Option<String>,
}

/// Found a cluster with this node as its only member.
pub async fn init(Json(req): Json<InitRequest>) -> Result<Json<Value>, Failure> {
    let run = async {
        if current().await.is_some() {
            bail!("this node is already in a cluster");
        }
        let addr = checked_addr(&req.addr)?;
        let name = match req.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => Some(crate::identity::checked_name(name).map_err(|why| anyhow::anyhow!(why))?),
            None => None,
        };
        let secret = new_secret()?;
        write_private(&secret_file(), &secret)?;
        write_private(&addr_file(), &addr)?;
        let cluster = start(&addr, &secret).await?;
        cluster.found().await?;
        info!("cluster: founded by node {} at {addr}", cluster.id());
        // Who the cluster is, from its first moment. If this fails the
        // leader gives the identifier a little later, without the name.
        let identity = match crate::identity::give(&cluster, name).await {
            Ok(identity) => Some(identity),
            Err(e) => {
                warn!("cluster: founded, but it could not be given its identifier yet: {e:#}");
                None
            }
        };
        // A new cluster talks over its secure port from the start. It can
        // as soon as its one member has said where that is, which takes a
        // moment; a node that cannot open the port founds a cluster that
        // talks in clear, and says so.
        let mut token = None;
        for _ in 0..40 {
            if cluster.not_ready_for_secure().await.is_empty() && cluster.make_secure().await.is_ok() {
                token = cluster.new_join_token().await.ok();
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let secure = token.is_some();
        let token = token.map(|t| t.to_string()).unwrap_or_else(|| token_for(&secret, &addr));
        Ok(json!({
            "id": cluster.id(),
            "addr": addr,
            "joinToken": token,
            "secure": secure,
            "cluster": identity.as_ref().map(|i| json!({ "id": i.id, "name": i.name })),
        }))
    };
    run.await.map(Json).map_err(refused)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequest {
    addr: String,
    join_token: String,
}

/// Join the cluster a token came from.
pub async fn join(Json(req): Json<JoinRequest>) -> Result<Json<Value>, Failure> {
    let run = async {
        if current().await.is_some() {
            bail!("this node is already in a cluster");
        }
        let addr = checked_addr(&req.addr)?;
        if caiman_cluster::node::JoinToken::looks_like(&req.join_token) {
            return join_with_a_token(&addr, &req.join_token).await;
        }
        let (secret, member) = parse_token(&req.join_token)?;
        // In memory first: the files are written only once the cluster has
        // taken the node, so a failed attempt can simply be repeated.
        let cluster = Cluster::start(Path::new(&state_dir()), &addr, &secret).await?;
        // Members must be able to call this node back while it joins.
        *slot().write().await = Some(cluster.clone());
        // On its secure port too, and that takes a moment to open: a
        // cluster that has moved there reaches a new node nowhere else.
        listen_for_members(&cluster);
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Err(e) = cluster.join(&member).await {
            *slot().write().await = None;
            cluster.stop().await;
            // The likeliest reason by far, and the error alone does not say it.
            if format!("{e:#}").contains("403") {
                return Err(e.context("this token is of the older kind, which a cluster whose members talk over TLS no longer takes; get a new one on any member with: caiman-api cluster token"));
            }
            return Err(e);
        }
        write_private(&secret_file(), &secret)?;
        write_private(&addr_file(), &addr)?;
        info!("cluster: node {} at {addr} joined through {member}", cluster.id());
        Ok(json!({ "id": cluster.id(), "addr": addr }))
    };
    run.await.map(Json).map_err(refused)
}

/// Join a cluster that talks over its secure port, with a token good once.
/// Nothing is sent before the member the token names has shown its key.
async fn join_with_a_token(addr: &str, token: &str) -> Result<Value> {
    use caiman_cluster::node::{greet, JoinToken};
    let token = JoinToken::parse(token)?;
    let greeting = greet(Path::new(&state_dir()), &token).await?;
    let cluster = Cluster::start(Path::new(&state_dir()), addr, &greeting.secret).await?;
    *slot().write().await = Some(cluster.clone());
    listen_for_members(&cluster);
    // The members come to this node at its secure port; it has to be open.
    tokio::time::sleep(Duration::from_millis(700)).await;
    if let Err(e) = cluster.join_with(&token, &greeting).await {
        *slot().write().await = None;
        cluster.stop().await;
        return Err(e);
    }
    write_private(&secret_file(), &greeting.secret)?;
    write_private(&addr_file(), addr)?;
    // Joined when this node has the cluster's record and goes by it: asked
    // for a token a moment later, it must know to give the new kind.
    for _ in 0..40 {
        if cluster.is_secure() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    info!("cluster: node {} at {addr} joined through {}", cluster.id(), token.at);
    Ok(json!({ "id": cluster.id(), "addr": addr }))
}

/// The token another node needs to join. Administrators only.
pub async fn join_token() -> Result<Json<Value>, Failure> {
    let Some(cluster) = current().await else {
        return Err(refused(anyhow::anyhow!("this node is in no cluster")));
    };
    // A cluster on its secure port gives a token good once, for an hour.
    if cluster.is_secure() {
        let token = cluster.new_join_token().await.map_err(refused)?;
        return Ok(Json(json!({ "joinToken": token.to_string(), "goodFor": "one node, within the hour" })));
    }
    let secret = std::fs::read_to_string(secret_file()).context("reading the cluster secret").map_err(refused)?;
    Ok(Json(json!({ "joinToken": token_for(secret.trim(), cluster.addr()) })))
}

/// The members with who is answering. Only the leader knows that: asked
/// of another member the question is passed on, so the answer does not
/// depend on which node was asked. `responding` stays unknown if the
/// leader does not say.
pub async fn as_the_leader_sees_it(cluster: &Cluster) -> Status {
    let mut status = cluster.status();
    if let Some(leader) = status.members.iter().find(|m| m.leader && m.id != status.id) {
        let secret = std::fs::read_to_string(secret_file()).unwrap_or_default();
        let asked = cluster
            .http()
            .get(format!("{}/cluster/raft/status", cluster.reach(&leader.addr)))
            .header(SECRET_HEADER, secret.trim())
            .timeout(Duration::from_secs(2))
            .send()
            .await;
        if let Ok(response) = asked {
            if let Ok(from_leader) = response.json::<Status>().await {
                for member in &mut status.members {
                    member.responding =
                        from_leader.members.iter().find(|m| m.id == member.id).and_then(|m| m.responding);
                }
            }
        }
    }
    status
}

/// Who is in the cluster and how each is doing, as this node knows it.
pub async fn members() -> Json<Value> {
    let Some(cluster) = current().await else {
        return Json(json!({ "clustered": false }));
    };
    let status = as_the_leader_sees_it(&cluster).await;
    // What this node has seen for itself of each member on the shared store.
    let mut status = serde_json::to_value(&status).unwrap_or(Value::Null);
    if let Some(members) = status["members"].as_array_mut() {
        for member in members {
            let Some(id) = member["id"].as_u64() else { continue };
            if let (Some(fields), Value::Object(seen)) = (member.as_object_mut(), crate::guard::about(&cluster, id).await) {
                fields.extend(seen);
            }
            // Whether it is being emptied, or was, and how that stands.
            if let (Some(fields), Some(how)) = (member.as_object_mut(), crate::drain::of(&cluster, id).await) {
                fields.insert("drain".into(), json!(how));
            }
            // Whether an administrator restarted it or switched it off.
            if let (Some(fields), Some(off)) = (member.as_object_mut(), crate::power::of(&cluster, id).await) {
                fields.insert("off".into(), json!(off));
            }
        }
    }
    let identity = crate::identity::of(&cluster).await;
    Json(json!({
        "clustered": true,
        "status": status,
        "cluster": identity.map(|i| json!({ "id": i.id, "name": i.name, "label": i.label, "tint": i.tint })),
    }))
}

/// Each node's clock was read against the clock of the node that answers;
/// it is said against the leader's, so that every node says the same, and
/// the same as the alerts do. Where the leader's could not be read, none
/// is said.
fn against_the_leader(nodes: &mut [Value]) {
    let leader = nodes.iter().find(|n| n["leader"] == json!(true)).and_then(|n| n["clockAheadMs"].as_i64());
    for node in nodes {
        let ahead = node["clockAheadMs"].as_i64().zip(leader).map(|(its, leader)| its - leader);
        node["clockAheadMs"] = json!(ahead);
    }
}

fn local_node() -> Value {
    let mut node = serde_json::to_value(NodeMetrics::collect(VmState::list_all().len())).unwrap_or(Value::Null);
    if let Some(fields) = node.as_object_mut() {
        // Whether its system says its clock is kept by the network (NTP).
        fields.insert("clockSynced".into(), json!(crate::clock::synced()));
    }
    node
}

/// Every node of the cluster with its figures; alone, just this one.
pub async fn nodes() -> Json<Value> {
    let Some(cluster) = current().await else {
        return Json(json!([local_node()]));
    };
    let status: Status = cluster.status();
    let secret = std::fs::read_to_string(secret_file()).unwrap_or_default();
    let http = cluster.http();
    let cluster = &cluster;
    // The clocks first, and by themselves: each is read from how long its
    // answer takes, and gathering this node's own figures holds this
    // thread for a fifth of a second, which a question asked beside it
    // would count as the other node's.
    let clocks = futures::future::join_all(status.members.iter().map(|member| {
        let (http, me, at) = (http.clone(), cluster.id(), cluster.reach(&member.addr));
        async move { if member.id == me { Some(0) } else { crate::clock::ahead_ms(&http, &at).await } }
    }))
    .await;
    let asked = status.members.iter().zip(clocks).map(|(member, ahead)| {
        let (http, secret, me) = (http.clone(), secret.trim().to_string(), cluster.id());
        let at = cluster.reach(&member.addr);
        async move {
            let mut node = if member.id == me {
                // Off the threads that serve the others: it waits to count.
                tokio::task::spawn_blocking(local_node).await.ok()
            } else {
                // Each member reports its own figures; a member that does
                // not answer is listed all the same, as unreachable.
                let answer = http
                    .get(format!("{at}/cluster/node"))
                    .header(SECRET_HEADER, &secret)
                    .timeout(Duration::from_secs(2))
                    .send()
                    .await;
                match answer {
                    Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
                    _ => None,
                }
            };
            let reachable = node.is_some();
            // A silent member keeps the name it gave while it answered.
            let known = if reachable { String::new() } else { crate::timing::name_of(cluster, member.id).await };
            let node = node.get_or_insert_with(|| json!({ "hostname": known, "status": "UNREACHABLE" }));
            if let Some(fields) = node.as_object_mut() {
                if !reachable {
                    fields.insert("status".into(), json!("UNREACHABLE"));
                }
                fields.insert("clockAheadMs".into(), json!(ahead));
                fields.insert("clusterId".into(), json!(member.id.to_string()));
                fields.insert("clusterAddr".into(), json!(member.addr));
                fields.insert("leader".into(), json!(member.leader));
                fields.insert("voter".into(), json!(member.voter));
            }
            node.clone()
        }
    });
    let mut nodes = futures::future::join_all(asked).await;
    against_the_leader(&mut nodes);
    Json(Value::Array(nodes))
}

/// This node's own figures, for the other members.
pub async fn node_for_peers(headers: HeaderMap) -> Response {
    let given = headers.get(SECRET_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    match current().await {
        Some(cluster) if cluster.knows(given) => Json(local_node()).into_response(),
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

/// Everything under `/cluster/raft/`: the members' own conversation. The
/// cluster layer checks the secret; a node in no cluster has nothing to say.
pub async fn peers(request: Request) -> Response {
    use tower::ServiceExt;
    match current().await {
        Some(cluster) => match cluster.routes().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        },
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

// ---- the administrator's commands ---------------------------------------------

/// `caiman-api cluster <init|join|token|status> …`, run on the node itself.
/// It talks to the API running here, which holds the node's place.
pub async fn command(args: &[String]) -> Result<()> {
    let option = |name: &str| {
        args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
    };
    let api = std::env::var("CAIMAN_API").unwrap_or_else(|_| "http://127.0.0.1:8765".into());
    let http = reqwest::Client::new();
    let token = tokio::task::spawn_blocking(crate::auth::local::session).await?.map_err(|why| match why.as_str() {
        "not running" => anyhow::anyhow!("is caiman-api running? There is nobody to ask at {}", crate::auth::local::socket().display()),
        _ => anyhow::anyhow!("{why}"),
    })?;
    let call = |request: reqwest::RequestBuilder| async {
        let response = request.bearer_auth(&token).timeout(Duration::from_secs(90)).send().await?;
        let ok = response.status().is_success();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !ok {
            bail!("{}", body["error"].as_str().unwrap_or("the API refused"));
        }
        Ok(body)
    };

    match args.first().map(String::as_str) {
        Some("init") => {
            let addr = option("--addr").context("usage: caiman-api cluster init --addr http://THIS-NODE:8765 [--name NAME]")?;
            let made = call(http.post(format!("{api}/api/cluster/init")).json(&json!({ "addr": addr, "name": option("--name") }))).await?;
            match (made["cluster"]["name"].as_str(), made["cluster"]["id"].as_str()) {
                (Some(name), Some(id)) => println!("Cluster {name} founded ({id}). This node is member {}.", made["id"]),
                (None, Some(id)) => println!("Cluster founded ({id}). This node is member {}.", made["id"]),
                _ => println!("Cluster founded. This node is member {}.", made["id"]),
            }
            if made["secure"] == json!(true) {
                println!("Its members talk only over TLS, each known by its own key.");
                println!("To add a node, run on it, within the hour (the token is good once;\n`caiman-api cluster token` gives another):\n");
            } else {
                println!("This node could not open its secure port, so the cluster talks in clear.");
                println!("To add a node, run on it:\n");
            }
            println!("  caiman-api cluster join --addr http://THAT-NODE:8765 --token {}", made["joinToken"].as_str().unwrap_or(""));
        }
        Some("join") => {
            let usage = "usage: caiman-api cluster join --addr http://THIS-NODE:8765 --token TOKEN";
            let body = json!({ "addr": option("--addr").context(usage)?, "joinToken": option("--token").context(usage)? });
            let made = call(http.post(format!("{api}/api/cluster/join")).json(&body)).await?;
            println!("Joined. This node is member {}.", made["id"]);
        }
        Some("token") => {
            let made = call(http.get(format!("{api}/api/cluster/token"))).await?;
            println!("{}", made["joinToken"].as_str().unwrap_or(""));
        }
        Some("status") => {
            let got = call(http.get(format!("{api}/api/cluster/members"))).await?;
            if got["clustered"] != json!(true) {
                println!("This node is in no cluster.");
                return Ok(());
            }
            let status = &got["status"];
            println!("member {}, {}; majority: {}", status["id"], status["role"].as_str().unwrap_or("?"),
                if status["hasQuorum"] == json!(true) { "yes" } else { "NO" });
            for m in status["members"].as_array().into_iter().flatten() {
                let hears = match m["responding"].as_bool() {
                    Some(true) => "active",
                    Some(false) => "NOT RESPONDING",
                    None => "",
                };
                println!("  {:<18} {:<28} {}{} {}", m["id"], m["addr"].as_str().unwrap_or(""),
                    if m["leader"] == json!(true) { "leader" } else { "member" },
                    if m["voter"] == json!(true) { "" } else { " (joining)" }, hears);
            }
        }
        Some("address") => {
            let got = match args.get(1).map(String::as_str) {
                None => call(http.get(format!("{api}/api/cluster/address"))).await?,
                Some("none") => call(http.put(format!("{api}/api/cluster/address")).json(&json!({ "address": null }))).await?,
                Some(ip) => call(http.put(format!("{api}/api/cluster/address")).json(&json!({ "address": ip }))).await?,
            };
            match (got["address"].as_str(), got["heldBy"].as_str()) {
                (Some(ip), Some(node)) => println!("The cluster's address is {ip}, on {node}."),
                (Some(ip), None) => println!("The cluster's address is {ip}. No node holds it: the cluster has no majority."),
                _ => println!("The cluster has no address of its own. Give it one with: caiman-api cluster address 10.0.0.50"),
            }
        }
        Some("secure") => {
            let got = match args.get(1).map(String::as_str) {
                Some("now") => call(http.put(format!("{api}/api/cluster/security"))).await?,
                _ => call(http.get(format!("{api}/api/cluster/security"))).await?,
            };
            let waiting: Vec<&str> = got["waitingFor"].as_array().into_iter().flatten().filter_map(|w| w.as_str()).collect();
            if got["secure"] == json!(true) {
                println!("Members talk only over TLS, each known by its own key.");
            } else if got["forcedPlain"] == json!(true) {
                println!("CAIMAN_CLUSTER_PLAIN is set on this node: it talks to members in clear whatever the cluster says.");
            } else if waiting.is_empty() {
                println!("Members talk in clear. Every member has a secure port; move the cluster to it with: caiman-api cluster secure now");
            } else {
                println!("Members talk in clear. Not every member has a secure port yet: waiting for {}.", waiting.join(", "));
            }
            println!("This node's key: {}", got["fingerprint"].as_str().unwrap_or("?"));
        }
        _ => bail!("usage: caiman-api cluster <init|join|token|status|address [IP|none]|secure [now]>"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clocks_of_the_nodes_are_said_against_the_leader_s_whoever_answers() {
        // Asked to n1, whose clock is 3 s ahead of the others; n2 leads.
        let mut nodes = vec![
            json!({ "hostname": "n2", "leader": true, "clockAheadMs": -2990 }),
            json!({ "hostname": "n3", "leader": false, "clockAheadMs": -2985 }),
            json!({ "hostname": "n1", "leader": false, "clockAheadMs": 0 }),
            json!({ "hostname": "n4", "leader": false, "clockAheadMs": null }),
        ];
        against_the_leader(&mut nodes);
        let said: Vec<Value> = nodes.iter().map(|n| n["clockAheadMs"].clone()).collect();
        assert_eq!(said, [json!(0), json!(5), json!(2990), Value::Null]);
        // The leader does not answer: nothing to say it against.
        let mut nodes = vec![json!({ "leader": true, "clockAheadMs": null }), json!({ "leader": false, "clockAheadMs": 0 })];
        against_the_leader(&mut nodes);
        assert_eq!(nodes[1]["clockAheadMs"], Value::Null);
    }

    #[test]
    fn an_address_is_a_bare_origin() {
        assert_eq!(checked_addr("http://10.100.0.43:8765/").unwrap(), "http://10.100.0.43:8765");
        assert_eq!(checked_addr(" https://node-1:8765 ").unwrap(), "https://node-1:8765");
        for bad in ["10.100.0.43:8765", "http://", "http://node/api", "ftp://node", "http://no de"] {
            assert!(checked_addr(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_join_token_carries_the_secret_and_a_member() {
        let secret = "ab".repeat(32);
        let token = token_for(&secret, "http://10.100.0.43:8765");
        assert_eq!(parse_token(&token).unwrap(), (secret.clone(), "http://10.100.0.43:8765".to_string()));
        assert!(parse_token("http://10.100.0.43:8765").is_err());
        assert!(parse_token("short@http://10.100.0.43:8765").is_err());
        assert!(parse_token(&format!("{secret}@not-an-address")).is_err());
    }

    #[test]
    fn secrets_are_long_and_differ() {
        let (a, b) = (new_secret().unwrap(), new_secret().unwrap());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }
}
