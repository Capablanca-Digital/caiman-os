//! This node's place in a cluster of Caimán nodes.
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

fn secret_file() -> String {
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
    Ok(cluster)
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
}

/// Found a cluster with this node as its only member.
pub async fn init(Json(req): Json<InitRequest>) -> Result<Json<Value>, Failure> {
    let run = async {
        if current().await.is_some() {
            bail!("this node is already in a cluster");
        }
        let addr = checked_addr(&req.addr)?;
        let secret = new_secret()?;
        write_private(&secret_file(), &secret)?;
        write_private(&addr_file(), &addr)?;
        let cluster = start(&addr, &secret).await?;
        cluster.found().await?;
        info!("cluster: founded by node {} at {addr}", cluster.id());
        Ok(json!({ "id": cluster.id(), "addr": addr, "joinToken": token_for(&secret, &addr) }))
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
        let (secret, member) = parse_token(&req.join_token)?;
        // In memory first: the files are written only once the cluster has
        // taken the node, so a failed attempt can simply be repeated.
        let cluster = Cluster::start(Path::new(&state_dir()), &addr, &secret).await?;
        // Members must be able to call this node back while it joins.
        *slot().write().await = Some(cluster.clone());
        if let Err(e) = cluster.join(&member).await {
            *slot().write().await = None;
            cluster.stop().await;
            return Err(e);
        }
        write_private(&secret_file(), &secret)?;
        write_private(&addr_file(), &addr)?;
        info!("cluster: node {} at {addr} joined through {member}", cluster.id());
        Ok(json!({ "id": cluster.id(), "addr": addr }))
    };
    run.await.map(Json).map_err(refused)
}

/// The token another node needs to join. Administrators only: it holds the secret.
pub async fn join_token() -> Result<Json<Value>, Failure> {
    let Some(cluster) = current().await else {
        return Err(refused(anyhow::anyhow!("this node is in no cluster")));
    };
    let secret = std::fs::read_to_string(secret_file()).context("reading the cluster secret").map_err(refused)?;
    Ok(Json(json!({ "joinToken": token_for(secret.trim(), cluster.addr()) })))
}

/// Who is in the cluster and how each is doing, as this node knows it.
pub async fn members() -> Json<Value> {
    let Some(cluster) = current().await else {
        return Json(json!({ "clustered": false }));
    };
    let mut status = cluster.status();
    // Only the leader knows who is answering. Asked of another member, pass
    // the question on, so the answer does not depend on which node was asked.
    if let Some(leader) = status.members.iter().find(|m| m.leader && m.id != status.id) {
        let secret = std::fs::read_to_string(secret_file()).unwrap_or_default();
        let asked = reqwest::Client::new()
            .get(format!("{}/cluster/raft/status", leader.addr))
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
    // What this node has seen for itself of each member on the shared store.
    let mut status = serde_json::to_value(&status).unwrap_or(Value::Null);
    if let Some(members) = status["members"].as_array_mut() {
        for member in members {
            let Some(id) = member["id"].as_u64() else { continue };
            if let (Some(fields), Value::Object(seen)) = (member.as_object_mut(), crate::guard::about(&cluster, id).await) {
                fields.extend(seen);
            }
        }
    }
    Json(json!({ "clustered": true, "status": status }))
}

fn local_node() -> Value {
    serde_json::to_value(NodeMetrics::collect(VmState::list_all().len())).unwrap_or(Value::Null)
}

/// Every node of the cluster with its figures; alone, just this one.
pub async fn nodes() -> Json<Value> {
    let Some(cluster) = current().await else {
        return Json(json!([local_node()]));
    };
    let status: Status = cluster.status();
    let secret = std::fs::read_to_string(secret_file()).unwrap_or_default();
    let http = reqwest::Client::new();
    let asked = status.members.iter().map(|member| {
        let (http, secret, me) = (http.clone(), secret.trim().to_string(), cluster.id());
        async move {
            let mut node = if member.id == me {
                Some(local_node())
            } else {
                // Each member reports its own figures; a member that does
                // not answer is listed all the same, as unreachable.
                let answer = http
                    .get(format!("{}/cluster/node", member.addr))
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
            let node = node.get_or_insert_with(|| json!({ "hostname": member.addr, "status": "UNREACHABLE" }));
            if let Some(fields) = node.as_object_mut() {
                if !reachable {
                    fields.insert("status".into(), json!("UNREACHABLE"));
                }
                fields.insert("clusterId".into(), json!(member.id.to_string()));
                fields.insert("clusterAddr".into(), json!(member.addr));
                fields.insert("leader".into(), json!(member.leader));
                fields.insert("voter".into(), json!(member.voter));
            }
            node.clone()
        }
    });
    Json(Value::Array(futures::future::join_all(asked).await))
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
    let token: Value = http
        .post(format!("{api}/auth/bootstrap"))
        .send().await
        .with_context(|| format!("is caiman-api running? could not reach {api}"))?
        .error_for_status().context("this command must be run on the node itself")?
        .json().await?;
    let token = token["token"].as_str().context("no administrator token")?.to_string();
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
            let addr = option("--addr").context("usage: caiman-api cluster init --addr http://THIS-NODE:8765")?;
            let made = call(http.post(format!("{api}/api/cluster/init")).json(&json!({ "addr": addr }))).await?;
            println!("Cluster founded. This node is member {}.", made["id"]);
            println!("To add a node, run on it:\n");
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
        _ => bail!("usage: caiman-api cluster <init|join|token|status|address [IP|none]>"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
