//! A node's membership in the cluster.
//!
//! A node is in one of three situations: it has never been part of a cluster
//! (it answers peers but decides nothing), it founded one ([`Cluster::found`]),
//! or a member added it ([`Cluster::add_member`], called on any member).
//!
//! Changes to the shared state go through [`Cluster::write`] on any member;
//! the member that is not the leader passes the change on to it. A change is
//! reported done once a majority of the members has it on disk, and from then
//! on it survives the loss of any minority.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use openraft::error::{ClientWriteError, RaftError};
use openraft::{BasicNode, Config, Instant as _, ServerState};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::net::{peer_routes, Network};
use crate::store::{LogStore, StateMachine};
use crate::types::{Command, NodeId, Raft, Reply, TypeConfig};

/// The header every call between members carries.
pub const SECRET_HEADER: &str = "x-caiman-cluster";

/// How long a change may take to be confirmed before the caller is told.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// A member has not been heard from for this long: reported as not responding.
const SILENT_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: NodeId,
    /// The base URL of the member's API.
    pub addr: String,
    /// Counts towards the majority. A member being added does not yet.
    pub voter: bool,
    pub leader: bool,
    /// Whether the leader is hearing from it. `None` when asked of a node
    /// that is not the leader: only the leader knows.
    pub responding: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub id: NodeId,
    /// "leader", "follower", "candidate" or "learner"; "alone" for a node
    /// that is in no cluster.
    pub role: String,
    pub leader: Option<NodeId>,
    pub term: u64,
    /// Whether a majority of the members is reachable from the leader, as
    /// far as this node knows. Without one nothing can be changed.
    pub has_quorum: bool,
    pub members: Vec<Member>,
}

#[derive(Serialize, Deserialize)]
struct AddMember {
    id: NodeId,
    addr: String,
}

struct Inner {
    id: NodeId,
    addr: String,
    secret: String,
    raft: Arc<Raft>,
    machine: StateMachine,
    http: reqwest::Client,
}

#[derive(Clone)]
pub struct Cluster {
    inner: Arc<Inner>,
}

/// The id a node keeps for life, made up the first time it starts.
fn node_id(dir: &Path) -> Result<NodeId> {
    let path = dir.join("node-id");
    if let Ok(text) = std::fs::read_to_string(&path) {
        return text.trim().parse().with_context(|| format!("{} does not hold a node id", path.display()));
    }
    // Time and process id: unique enough among a handful of nodes set up by
    // hand, and never reused, which is what the protocol needs.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let id = (now.as_nanos() as u64 ^ (std::process::id() as u64) << 32) & 0x000F_FFFF_FFFF_FFFF | 1;
    std::fs::create_dir_all(dir)?;
    std::fs::write(&path, id.to_string()).with_context(|| format!("writing {}", path.display()))?;
    Ok(id)
}

impl Cluster {
    /// Start this node's part: open what it has on disk under `dir` and take
    /// up whatever role it had. `addr` is how the other members reach this
    /// node's API; `secret` is shared by all members and by nobody else.
    pub async fn start(dir: &Path, addr: &str, secret: &str) -> Result<Self> {
        let id = node_id(dir)?;
        let config = Config {
            cluster_name: "caiman".to_string(),
            heartbeat_interval: 500,
            election_timeout_min: 1500,
            election_timeout_max: 3000,
            ..Default::default()
        };
        let config = Arc::new(config.validate().context("cluster timing configuration")?);
        let log = LogStore::open(dir).context("opening the cluster log")?;
        let machine = StateMachine::open(dir).context("opening the cluster state")?;
        let raft = Raft::new(id, config, Network::new(secret), log, machine.clone())
            .await
            .map_err(|e| anyhow::anyhow!("starting the cluster member: {e}"))?;
        Ok(Cluster {
            inner: Arc::new(Inner {
                id,
                addr: addr.trim_end_matches('/').to_string(),
                secret: secret.to_string(),
                raft: Arc::new(raft),
                machine,
                http: reqwest::Client::new(),
            }),
        })
    }

    pub fn id(&self) -> NodeId {
        self.inner.id
    }

    /// How the other members reach this node.
    pub fn addr(&self) -> &str {
        &self.inner.addr
    }

    /// Whether `given` is the cluster's secret.
    pub fn knows(&self, given: &str) -> bool {
        same(given.as_bytes(), self.inner.secret.as_bytes())
    }

    /// Ask the cluster the member at `member` belongs to, to take this node
    /// in. This node must be running and in no cluster.
    pub async fn join(&self, member: &str) -> Result<()> {
        let member = member.trim_end_matches('/');
        let ask = |request: reqwest::RequestBuilder| {
            request.header(SECRET_HEADER, &self.inner.secret).timeout(Duration::from_secs(60)).send()
        };
        let status: Status = ask(self.inner.http.get(format!("{member}/cluster/raft/status")))
            .await
            .with_context(|| format!("reaching the member at {member}"))?
            .error_for_status()
            .with_context(|| format!("the member at {member} refused; is the join token right?"))?
            .json()
            .await
            .context("reading the member's answer")?;
        let leader = status
            .members
            .iter()
            .find(|m| m.leader)
            .context("that cluster has no leader right now; a majority of its members must be running")?;
        let add = AddMember { id: self.inner.id, addr: self.inner.addr.clone() };
        let response = ask(self.inner.http.post(format!("{}/cluster/raft/add-member", leader.addr)).json(&add))
            .await
            .with_context(|| format!("asking the leader at {}", leader.addr))?;
        if !response.status().is_success() {
            bail!("the leader at {} refused: {}", leader.addr, response.text().await.unwrap_or_default());
        }
        Ok(())
    }

    /// Make this node the first and only member of a new cluster. Refused if
    /// it already is in one.
    pub async fn found(&self) -> Result<()> {
        let me = BTreeMap::from([(self.inner.id, BasicNode::new(self.inner.addr.clone()))]);
        self.inner.raft.initialize(me).await.map_err(|e| anyhow::anyhow!("founding the cluster: {e}"))
    }

    /// Add the node `id` at `addr` to the cluster. It must be running and in
    /// no cluster. Returns once it has caught up and counts as a member.
    pub async fn add_member(&self, id: NodeId, addr: &str) -> Result<()> {
        let addr = addr.trim_end_matches('/');
        // First as a learner that only receives, until it has the whole log:
        // a member that counted from the start would hold up every decision
        // while it caught up.
        match self.inner.raft.add_learner(id, BasicNode::new(addr), true).await {
            Ok(_) => {}
            Err(e) => return self.or_forward("add-member", &AddMember { id, addr: addr.to_string() }, e).await,
        }
        let mut voters: BTreeSet<NodeId> = self.inner.raft.voter_ids().collect();
        voters.insert(id);
        self.inner
            .raft
            .change_membership(voters, false)
            .await
            .map_err(|e| anyhow::anyhow!("making node {id} a member: {e}"))?;
        Ok(())
    }

    /// Take the node `id` out of the cluster.
    pub async fn remove_member(&self, id: NodeId) -> Result<()> {
        let voters: BTreeSet<NodeId> = self.inner.raft.voter_ids().filter(|v| *v != id).collect();
        if voters.is_empty() {
            bail!("the last member cannot be removed");
        }
        match self.inner.raft.change_membership(voters, false).await {
            Ok(_) => Ok(()),
            Err(e) => self.or_forward("remove-member", &id, e).await,
        }
    }

    /// Change the shared state. Done when a majority has the change on disk.
    pub async fn write(&self, command: Command) -> Result<Reply> {
        // A leader that has lost its majority waits for it to come back;
        // whoever asked must not wait with it.
        let written = tokio::time::timeout(WRITE_TIMEOUT, self.inner.raft.client_write(command.clone())).await;
        match written {
            Ok(Ok(response)) => Ok(response.data),
            Ok(Err(e)) => self.or_forward("write", &command, e).await,
            Err(_) => bail!("the change was not confirmed by a majority of the members in time; it may still take effect"),
        }
    }

    /// If `error` says another node leads, ask that node; otherwise fail with it.
    async fn or_forward<Q: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &Q,
        error: RaftError<TypeConfig, ClientWriteError<TypeConfig>>,
    ) -> Result<R> {
        let Some(forward) = error.forward_to_leader() else {
            bail!("{error}");
        };
        let Some(leader) = &forward.leader_node else {
            bail!("the cluster has no leader right now; a majority of the members must be running");
        };
        let response = self
            .inner
            .http
            .post(format!("{}/cluster/raft/{path}", leader.addr))
            .header(SECRET_HEADER, &self.inner.secret)
            .timeout(Duration::from_secs(30))
            .json(body)
            .send()
            .await
            .with_context(|| format!("asking the leader at {}", leader.addr))?;
        if !response.status().is_success() {
            bail!("the leader at {} refused: {}", leader.addr, response.text().await.unwrap_or_default());
        }
        response.json().await.context("reading the leader's answer")
    }

    /// One value of the shared state, as this node has it. A node that is
    /// cut off answers with what it last knew.
    pub async fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.inner.machine.read(|data| data.get(key).cloned()).await
    }

    /// Every key that starts with `prefix`, with its value.
    pub async fn list(&self, prefix: &str) -> Vec<(String, serde_json::Value)> {
        self.inner
            .machine
            .read(|data| {
                data.range(prefix.to_string()..)
                    .take_while(|(k, _)| k.starts_with(prefix))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .await
    }

    pub fn status(&self) -> Status {
        let metrics = {
            use openraft::async_runtime::WatchReceiver;
            self.inner.raft.metrics().borrow_watched().clone()
        };
        let membership = metrics.membership_config.membership();
        let voters: BTreeSet<NodeId> = membership.voter_ids().collect();
        let in_cluster = membership.nodes().next().is_some();
        let role = match metrics.state {
            _ if !in_cluster => "alone",
            ServerState::Leader => "leader",
            ServerState::Follower => "follower",
            ServerState::Candidate => "candidate",
            ServerState::Learner => "learner",
            ServerState::Shutdown => "stopped",
        };

        let members: Vec<Member> = membership
            .nodes()
            .map(|(id, node)| {
                // The leader's own view of when each member last answered.
                let responding = metrics.heartbeat.as_ref().map(|acks| {
                    *id == metrics.id
                        || acks.get(id).and_then(|at| at.as_ref()).is_some_and(|at| at.elapsed() < SILENT_AFTER)
                });
                Member {
                    id: *id,
                    addr: node.addr.clone(),
                    voter: voters.contains(id),
                    leader: metrics.current_leader == Some(*id),
                    responding,
                }
            })
            .collect();

        let has_quorum = match metrics.state {
            ServerState::Leader => {
                let answering = members.iter().filter(|m| m.voter && m.responding == Some(true)).count();
                answering * 2 > voters.len()
            }
            // A follower that hears a leader is on the majority's side.
            _ => metrics.current_leader.is_some(),
        };

        Status {
            id: metrics.id,
            role: role.to_string(),
            leader: metrics.current_leader,
            term: metrics.current_term,
            has_quorum,
            members,
        }
    }

    /// The routes the other members call. Mount at the root of the node's
    /// API, outside its user authentication: they check the cluster secret.
    pub fn routes(&self) -> Router {
        let forwarded = Router::new()
            .route("/cluster/raft/write", post(forwarded_write))
            .route("/cluster/raft/add-member", post(forwarded_add))
            .route("/cluster/raft/remove-member", post(forwarded_remove))
            .route("/cluster/raft/status", get(peer_status))
            .with_state(self.clone());
        let secret = self.inner.secret.clone();
        peer_routes(self.inner.raft.clone()).merge(forwarded).layer(axum::middleware::from_fn(
            move |headers: HeaderMap, request: axum::extract::Request, next: axum::middleware::Next| {
                let secret = secret.clone();
                async move {
                    let given = headers.get(SECRET_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
                    if !same(given.as_bytes(), secret.as_bytes()) {
                        return Err(StatusCode::FORBIDDEN);
                    }
                    Ok(next.run(request).await)
                }
            },
        ))
    }

    /// Stop taking part. The node stays a member and takes up again on the
    /// next start.
    pub async fn stop(&self) {
        let _ = self.inner.raft.shutdown().await;
    }
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

type Failure = (StatusCode, String);

fn failure(e: anyhow::Error) -> Failure {
    (StatusCode::CONFLICT, format!("{e:#}"))
}

async fn peer_status(State(cluster): State<Cluster>) -> Json<Status> {
    Json(cluster.status())
}

async fn forwarded_write(State(cluster): State<Cluster>, Json(command): Json<Command>) -> Result<Json<Reply>, Failure> {
    // Only the leader's own answer: a second hop would mean two nodes
    // disagree about who leads, and the caller should hear that.
    let written = tokio::time::timeout(WRITE_TIMEOUT, cluster.inner.raft.client_write(command)).await;
    match written {
        Ok(Ok(response)) => Ok(Json(response.data)),
        Ok(Err(e)) => Err(failure(anyhow::anyhow!("{e}"))),
        Err(_) => Err(failure(anyhow::anyhow!("not confirmed by a majority of the members in time"))),
    }
}

async fn forwarded_add(State(cluster): State<Cluster>, Json(add): Json<AddMember>) -> Result<Json<()>, Failure> {
    if !cluster.inner.raft.is_leader() {
        return Err(failure(anyhow::anyhow!("this node is not the leader")));
    }
    cluster.add_member(add.id, &add.addr).await.map(Json).map_err(failure)
}

async fn forwarded_remove(State(cluster): State<Cluster>, Json(id): Json<NodeId>) -> Result<Json<()>, Failure> {
    if !cluster.inner.raft.is_leader() {
        return Err(failure(anyhow::anyhow!("this node is not the leader")));
    }
    cluster.remove_member(id).await.map(Json).map_err(failure)
}
