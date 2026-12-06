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
    /// How to reach it securely. Absent from a node of an older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<SecureEnd>,
}

/// What a member publishes about how to reach it securely.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SecureEnd {
    /// Of its certificate; see [`crate::tls`].
    pub fingerprint: String,
    pub port: u16,
    /// Its address in the membership, which this goes with.
    pub addr: String,
}

/// What a node needs to be let in over the secure port, and gets back.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Trust {
    /// Whether the members talk only over their secure port.
    pub secure: bool,
    pub fingerprints: BTreeSet<String>,
}

/// How this node calls the others: where, and with what.
pub struct Way {
    pub(crate) http: reqwest::Client,
    pub(crate) secret: String,
    /// Members' secure ends, by their address in the membership.
    ends: std::sync::RwLock<BTreeMap<String, SecureEnd>>,
    /// Whether the cluster has moved to the secure port.
    secure: std::sync::atomic::AtomicBool,
    /// `CAIMAN_CLUSTER_PLAIN`: the way back in if the secure port fails.
    forced_plain: bool,
}

impl Way {
    /// Where to call the member whose address in the membership is `addr`.
    pub fn to(&self, addr: &str) -> String {
        let addr = addr.trim_end_matches('/');
        if self.forced_plain || !self.secure.load(std::sync::atomic::Ordering::Relaxed) {
            return addr.to_string();
        }
        match self.ends.read().unwrap().get(addr) {
            Some(end) => secure_url(addr, end.port),
            None => addr.to_string(),
        }
    }
}

/// `http://host:8765` and a port make `https://host:port`.
fn secure_url(addr: &str, port: u16) -> String {
    let rest = addr.split_once("://").map(|(_, r)| r).unwrap_or(addr);
    let host = rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest);
    format!("https://{host}:{port}")
}

/// A request that came in over the secure port, from a member whose
/// certificate the cluster knows. Put on the request by [`Cluster::serve_secure`];
/// nothing on the network can put it there.
#[derive(Clone, Copy, Debug)]
pub struct FromMember;

const TRANSPORT_KEY: &str = "cluster/transport";

fn end_key(id: NodeId) -> String {
    format!("node/{id}/tls")
}

struct Inner {
    id: NodeId,
    addr: String,
    secret: String,
    raft: Arc<Raft>,
    machine: StateMachine,
    way: Arc<Way>,
    identity: crate::tls::Identity,
    trusted: crate::tls::Trusted,
    /// Fingerprints trusted before the record says so: the members a node
    /// was told of when it asked to join, and a node this one is adding.
    told: std::sync::RwLock<BTreeSet<String>>,
    /// The port this node's secure listener is on, once it has one.
    secure_port: std::sync::atomic::AtomicU32,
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
        let identity = crate::tls::Identity::open(&dir.join("tls")).context("this node's key")?;
        let trusted = crate::tls::Trusted::default();
        trusted.set([identity.fingerprint()].into());
        // One client for both: it shows this node's certificate to a secure
        // port and is an ordinary client to a plain one.
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(identity.client(&trusted)?)
            .build()
            .context("the client for calling members")?;
        let way = Arc::new(Way {
            http,
            secret: secret.to_string(),
            ends: Default::default(),
            secure: Default::default(),
            forced_plain: std::env::var("CAIMAN_CLUSTER_PLAIN").is_ok_and(|v| !v.is_empty() && v != "0"),
        });
        let raft = Raft::new(id, config, Network::new(way.clone()), log, machine.clone())
            .await
            .map_err(|e| anyhow::anyhow!("starting the cluster member: {e}"))?;
        let cluster = Cluster {
            inner: Arc::new(Inner {
                id,
                addr: addr.trim_end_matches('/').to_string(),
                secret: secret.to_string(),
                raft: Arc::new(raft),
                machine,
                way,
                identity,
                trusted,
                told: Default::default(),
                secure_port: Default::default(),
            }),
        };
        cluster.look_at_the_record().await;
        let keeper = cluster.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if Arc::strong_count(&keeper.inner) == 1 {
                    return; // nobody else holds this member any more
                }
                keeper.look_at_the_record().await;
                keeper.publish_own_end().await;
            }
        });
        Ok(cluster)
    }

    /// Take from the record who the members are by their keys, where their
    /// secure ports are and whether the cluster has moved to them.
    async fn look_at_the_record(&self) {
        let members: BTreeSet<NodeId> = self.status().members.iter().map(|m| m.id).collect();
        let (ends, secure) = self
            .inner
            .machine
            .read(|data| {
                let ends: Vec<(NodeId, SecureEnd)> = data
                    .range("node/".to_string()..)
                    .take_while(|(k, _)| k.starts_with("node/"))
                    .filter(|(k, _)| k.ends_with("/tls"))
                    .filter_map(|(k, v)| {
                        let id = k.trim_start_matches("node/").trim_end_matches("/tls").parse().ok()?;
                        Some((id, serde_json::from_value(v.clone()).ok()?))
                    })
                    .collect();
                (ends, data.get(TRANSPORT_KEY).and_then(|v| v.as_str()) == Some("tls"))
            })
            .await;
        // A key the record still holds for a node that is no longer a
        // member opens nothing.
        let mut trusted: BTreeSet<String> =
            ends.iter().filter(|(id, _)| members.contains(id)).map(|(_, end)| end.fingerprint.clone()).collect();
        // What this node was told before the record said it is dropped once
        // the record says who the members are: the record is the truth.
        if members.contains(&self.inner.id) && members.iter().all(|id| ends.iter().any(|(end_id, _)| end_id == id)) {
            self.inner.told.write().unwrap().clear();
        }
        trusted.insert(self.inner.identity.fingerprint());
        trusted.extend(self.inner.told.read().unwrap().iter().cloned());
        self.inner.trusted.set(trusted);
        *self.inner.way.ends.write().unwrap() = ends.into_iter().map(|(_, end)| (end.addr.clone(), end)).collect();
        self.inner.way.secure.store(secure, std::sync::atomic::Ordering::Relaxed);
    }

    /// Say in the record how to reach this node securely, once it listens
    /// there and is in a cluster.
    async fn publish_own_end(&self) {
        let port = self.inner.secure_port.load(std::sync::atomic::Ordering::Relaxed) as u16;
        let status = self.status();
        if port == 0 || status.role == "alone" || !status.has_quorum {
            return;
        }
        let mine = SecureEnd { fingerprint: self.inner.identity.fingerprint(), port, addr: self.inner.addr.clone() };
        let stored: Option<SecureEnd> = self.get(&end_key(self.inner.id)).await.and_then(|v| serde_json::from_value(v).ok());
        if stored.as_ref() != Some(&mine) {
            if let Ok(value) = serde_json::to_value(&mine) {
                let _ = self.write(Command::Put { key: end_key(self.inner.id), value }).await;
            }
        }
    }

    /// The fingerprint of this node's certificate.
    pub fn fingerprint(&self) -> String {
        self.inner.identity.fingerprint()
    }

    /// Whether the members talk only over their secure port.
    pub fn is_secure(&self) -> bool {
        !self.inner.way.forced_plain && self.inner.way.secure.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The members that have not said yet how to reach them securely. The
    /// cluster can move to the secure port when there are none.
    pub async fn not_ready_for_secure(&self) -> Vec<Member> {
        let mut waiting = Vec::new();
        for member in self.status().members {
            let end: Option<SecureEnd> = self.get(&end_key(member.id)).await.and_then(|v| serde_json::from_value(v).ok());
            if !end.is_some_and(|end| end.addr == member.addr) {
                waiting.push(member);
            }
        }
        waiting
    }

    /// Move the cluster to the secure port. From then on a member calls
    /// the others there and nowhere else.
    pub async fn make_secure(&self) -> Result<()> {
        let waiting = self.not_ready_for_secure().await;
        if !waiting.is_empty() {
            let who: Vec<String> = waiting.into_iter().map(|m| m.addr).collect();
            bail!("not every member has a secure port yet: waiting for {}", who.join(", "));
        }
        self.write(Command::Put { key: TRANSPORT_KEY.into(), value: serde_json::json!("tls") }).await?;
        self.look_at_the_record().await;
        Ok(())
    }

    /// Where to call the member whose address in the membership is `addr`:
    /// its secure port once the cluster has moved there.
    pub fn reach(&self, addr: &str) -> String {
        self.inner.way.to(addr)
    }

    /// The client to call members with. It carries this node's certificate.
    pub fn http(&self) -> reqwest::Client {
        self.inner.way.http.clone()
    }

    /// For a connection to a member made by hand, such as a WebSocket.
    pub fn tls_client(&self) -> Result<rustls::ClientConfig> {
        self.inner.identity.client(&self.inner.trusted)
    }

    /// Serve `app` to the other members on `listener`, over TLS, to those
    /// whose certificate the cluster knows and to nobody else. Every
    /// request is marked [`FromMember`] and given the cluster's secret, so
    /// that what `app` asks of a member's call is already there.
    pub async fn serve_secure(&self, listener: tokio::net::TcpListener, app: Router) -> Result<()> {
        use hyper_util::rt::{TokioExecutor, TokioIo};
        use tower::ServiceExt;
        let port = listener.local_addr()?.port();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(self.inner.identity.server(&self.inner.trusted)?));
        let secret = axum::http::HeaderValue::from_str(&self.inner.secret).context("the cluster secret as a header")?;
        self.inner.secure_port.store(port as u32, std::sync::atomic::Ordering::Relaxed);
        loop {
            let (tcp, remote) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    tracing::warn!("cluster: accepting a member's connection: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let (acceptor, app, secret, trusted) = (acceptor.clone(), app.clone(), secret.clone(), self.inner.trusted.clone());
            tokio::spawn(async move {
                // A stranger is turned away here, before a byte of HTTP.
                let Ok(Ok(tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await else { return };
                let Some(who) = tls.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| crate::tls::fingerprint(c.as_ref())) else {
                    return;
                };
                let service = hyper::service::service_fn(move |mut request: hyper::Request<hyper::body::Incoming>| {
                    // Looked at again at every request: a member put out
                    // while its connection was open is not served on it.
                    let still_a_member = trusted.has(&who);
                    request.headers_mut().insert(SECRET_HEADER, secret.clone());
                    request.extensions_mut().insert(FromMember);
                    request.extensions_mut().insert(axum::extract::ConnectInfo(remote));
                    let app = app.clone();
                    async move {
                        if !still_a_member {
                            let mut refused = axum::response::Response::new(axum::body::Body::empty());
                            *refused.status_mut() = StatusCode::FORBIDDEN;
                            return Ok(refused);
                        }
                        app.oneshot(request.map(axum::body::Body::new)).await
                    }
                });
                let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(TokioIo::new(tls), service)
                    .await;
            });
        }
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
        let http = &self.inner.way.http;
        let status: Status = ask(http.get(format!("{member}/cluster/raft/status")))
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
        // Who the members are by their keys, so that this node lets the
        // leader in when it comes with the cluster's record. A cluster of
        // an older version does not answer this, and does not need it.
        if let Ok(answer) = ask(http.get(format!("{member}/cluster/raft/trust"))).await {
            if let Ok(trust) = answer.json::<Trust>().await {
                self.inner.told.write().unwrap().extend(trust.fingerprints);
                self.look_at_the_record().await;
            }
        }
        let port = self.inner.secure_port.load(std::sync::atomic::Ordering::Relaxed) as u16;
        let end = (port != 0).then(|| SecureEnd { fingerprint: self.fingerprint(), port, addr: self.inner.addr.clone() });
        let add = AddMember { id: self.inner.id, addr: self.inner.addr.clone(), end };
        let response = ask(http.post(format!("{}/cluster/raft/add-member", leader.addr)).json(&add))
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
        self.add_member_with(id, addr, None).await
    }

    /// As [`Cluster::add_member`], with how to reach the node securely. A
    /// cluster that has moved to the secure port takes in no node without.
    pub async fn add_member_with(&self, id: NodeId, addr: &str, end: Option<SecureEnd>) -> Result<()> {
        let addr = addr.trim_end_matches('/');
        if self.is_secure() && end.is_none() {
            bail!("this cluster's members talk over a secure port, and the node at {addr} did not say how to reach its own; it needs a newer version");
        }
        if let Some(end) = &end {
            // In the record before the node is a member, so that whoever
            // leads can reach it; trusted here at once, for the same reason.
            self.inner.told.write().unwrap().insert(end.fingerprint.clone());
            self.write(Command::Put { key: end_key(id), value: serde_json::to_value(end)? }).await?;
            self.look_at_the_record().await;
        }
        // First as a learner that only receives, until it has the whole log:
        // a member that counted from the start would hold up every decision
        // while it caught up.
        match self.inner.raft.add_learner(id, BasicNode::new(addr), true).await {
            Ok(_) => {}
            Err(e) => return self.or_forward("add-member", &AddMember { id, addr: addr.to_string(), end }, e).await,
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
            Ok(_) => {
                // Its key opens nothing from now on.
                let _ = self.write(Command::Delete { key: end_key(id) }).await;
                Ok(())
            }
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
            .way
            .http
            .post(format!("{}/cluster/raft/{path}", self.reach(&leader.addr)))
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
            .route("/cluster/raft/trust", get(peer_trust))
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

async fn peer_trust(State(cluster): State<Cluster>) -> Json<Trust> {
    Json(Trust { secure: cluster.is_secure(), fingerprints: cluster.inner.trusted.all() })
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
    cluster.add_member_with(add.id, &add.addr, add.end).await.map(Json).map_err(failure)
}

async fn forwarded_remove(State(cluster): State<Cluster>, Json(id): Json<NodeId>) -> Result<Json<()>, Failure> {
    if !cluster.inner.raft.is_leader() {
        return Err(failure(anyhow::anyhow!("this node is not the leader")));
    }
    cluster.remove_member(id).await.map(Json).map_err(failure)
}
