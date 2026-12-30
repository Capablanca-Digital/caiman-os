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
/// How long taking a removed member's key from the record is tried for.
const FORGET_WITHIN: Duration = Duration::from_secs(30);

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

/// Where the routes of linked clusters live. Served at the secure port to
/// any node that shows a key, member or not, always as [`Asking`].
pub const LINK_ROUTES: &str = "/link/";

/// A request over the secure port from a node that is not a member: it
/// showed a certificate with this fingerprint and proved it holds the key.
/// All it may do is ask to join, or ask for what is under `/link/`: the
/// routes of clusters linked to this one, which decide for themselves, by
/// the fingerprint, whether to answer.
#[derive(Clone, Debug)]
pub struct Asking(pub String);

/// What a node asking to join is told once its code is found good.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Greeting {
    /// The members, by their fingerprints: who the new node is to let in.
    pub fingerprints: BTreeSet<String>,
    /// The cluster's shared secret. Members that talk over TLS do not use
    /// it; it is what lets them talk in clear again if TLS ever fails.
    pub secret: String,
}

#[derive(Serialize, Deserialize)]
struct JoinCode {
    code: String,
}

#[derive(Serialize, Deserialize)]
struct JoinAsk {
    code: String,
    id: NodeId,
    addr: String,
    port: u16,
}

/// A join token taken apart: a code good once, and the member that gave it,
/// by where it listens and by its fingerprint.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinToken {
    pub code: String,
    pub fingerprint: String,
    /// `host:port` of the member's secure port.
    pub at: String,
}

const TOKEN_KIND: &str = "caiman1";
/// How long a join token is good for.
const TOKEN_LIFE: Duration = Duration::from_secs(3600);

impl JoinToken {
    pub fn parse(token: &str) -> Result<Self> {
        let not_one = || anyhow::anyhow!("that is not a join token");
        let (head, at) = token.trim().split_once('@').ok_or_else(not_one)?;
        let parts: Vec<&str> = head.split('.').collect();
        let [kind, code, fingerprint] = parts[..] else { return Err(not_one()) };
        let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
        if kind != TOKEN_KIND || !hex(code, 32) || !hex(fingerprint, 64) || at.is_empty() || at.contains('/') || !at.contains(':') {
            return Err(not_one());
        }
        Ok(JoinToken { code: code.to_string(), fingerprint: fingerprint.to_string(), at: at.to_string() })
    }

    /// Whether `token` is of this kind at all, as opposed to the older one
    /// that carried the cluster's secret.
    pub fn looks_like(token: &str) -> bool {
        token.trim().starts_with("caiman1.")
    }
}

impl std::fmt::Display for JoinToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{TOKEN_KIND}.{}.{}@{}", self.code, self.fingerprint, self.at)
    }
}

/// Where a code is kept: under its hash, so that reading the record does
/// not give anyone a code to use.
fn code_key(code: &str) -> String {
    format!("join/{}", crate::tls::fingerprint(code.as_bytes()))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Whether what the record holds under a code says it is still good.
fn still_good(stored: &serde_json::Value, now: u64) -> bool {
    stored["expires"].as_u64().is_some_and(|expires| now < expires)
}

/// The first step of joining, for a node that is in no cluster: ask the
/// member the token came from, and no other, who the members are. `dir` is
/// where this node keeps its key.
pub async fn greet(dir: &Path, token: &JoinToken) -> Result<Greeting> {
    let identity = crate::tls::Identity::open(&dir.join("tls")).context("this node's key")?;
    let http = reqwest::Client::builder()
        .use_preconfigured_tls(identity.client_to(&token.fingerprint)?)
        .build()
        .context("the client for asking to join")?;
    let answer = http
        .post(format!("https://{}/cluster/raft/join-hello", token.at))
        .timeout(Duration::from_secs(20))
        .json(&JoinCode { code: token.code.clone() })
        .send()
        .await
        .with_context(|| format!("reaching the member at {}; it must be the one the token came from, and its secure port open", token.at))?;
    if !answer.status().is_success() {
        bail!("the member at {} refused: {}", token.at, answer.text().await.unwrap_or_default());
    }
    answer.json().await.context("reading the member's answer")
}

const TRANSPORT_KEY: &str = "cluster/transport";

fn end_key(id: NodeId) -> String {
    format!("node/{id}/tls")
}

/// Whether a refusal to change who the members are is one that passes
/// by itself: a leader that has only just become one, or none yet.
fn not_yet(refusal: &str) -> bool {
    refusal.contains("must first commit the leader's own blank log") || refusal.contains("has no leader right now")
}

/// Marks a node that was put out of the cluster: its key is not taken
/// into the record again until it is made a member anew.
fn out_key(id: NodeId) -> String {
    format!("node/{id}/out")
}

/// The node whose key `command` would put in the record, if that is what
/// it does.
fn key_put_for(command: &Command) -> Option<NodeId> {
    match command {
        Command::Put { key, .. } => key.strip_prefix("node/")?.strip_suffix("/tls")?.parse().ok(),
        _ => None,
    }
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
        // A node that was put out does not put its key back. It can for a
        // moment: one that led when it was removed still leads until it
        // has stepped down, and what it writes then is written.
        if !status.members.iter().any(|m| m.id == self.inner.id) {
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

    /// A client to call nodes that are not members with: those of another
    /// cluster, known by `fingerprints` and by nothing else. It carries
    /// this node's certificate, which is how the other side knows who
    /// calls.
    pub fn http_for(&self, fingerprints: BTreeSet<String>) -> Result<reqwest::Client> {
        let only = crate::tls::Trusted::default();
        only.set(fingerprints);
        reqwest::Client::builder()
            .use_preconfigured_tls(self.inner.identity.client(&only)?)
            .build()
            .context("the client for calling another cluster")
    }

    /// A client to call a node of another cluster whose key is not known
    /// yet. It takes any certificate and keeps it with the answer
    /// (`reqwest::tls::TlsInfo`), for the caller to hold against what
    /// the node proves by other means; what an answer says is worth
    /// nothing until then.
    pub fn http_for_anyone(&self) -> Result<reqwest::Client> {
        reqwest::Client::builder()
            .use_preconfigured_tls(self.inner.identity.client_to_anyone()?)
            .tls_info(true)
            .build()
            .context("the client for calling a node not known yet")
    }

    /// Where each member listens for its secure port, and by which key it
    /// is known there: what another cluster needs to reach this one.
    pub async fn secure_ends(&self) -> Vec<SecureEnd> {
        let mut ends = Vec::new();
        for member in self.status().members {
            if let Some(end) = self.get(&end_key(member.id)).await.and_then(|v| serde_json::from_value::<SecureEnd>(v).ok()) {
                if end.addr == member.addr {
                    ends.push(end);
                }
            }
        }
        ends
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
        // Anyone with a key gets through the handshake; what it may ask is
        // decided below, at every request, by whose key it is.
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(self.inner.identity.server_for_anyone_with_a_key()?));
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
                let Ok(Ok(tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await else { return };
                let Some(who) = tls.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| crate::tls::fingerprint(c.as_ref())) else {
                    return;
                };
                let service = hyper::service::service_fn(move |mut request: hyper::Request<hyper::body::Incoming>| {
                    // Looked at again at every request: a member put out
                    // while its connection was open is not served on it.
                    let is_a_member = trusted.has(&who);
                    // A node that is not a member may ask to join, and that
                    // is all: nothing else of the cluster's is for it.
                    let may_ask = matches!(request.uri().path(), "/cluster/raft/join-hello" | "/cluster/raft/join-add");
                    // Or what another cluster asks of this one. Those
                    // routes are never given the cluster's secret, whoever
                    // calls: nothing asked there can pass for a member's.
                    let for_a_link = request.uri().path().starts_with(LINK_ROUTES);
                    request.headers_mut().remove(SECRET_HEADER);
                    if !for_a_link {
                        request.headers_mut().insert(SECRET_HEADER, secret.clone());
                    }
                    let may_ask = may_ask || for_a_link;
                    if is_a_member && !for_a_link {
                        request.extensions_mut().insert(FromMember);
                    } else {
                        request.extensions_mut().insert(Asking(who.clone()));
                    }
                    request.extensions_mut().insert(axum::extract::ConnectInfo(remote));
                    let app = app.clone();
                    async move {
                        if !is_a_member && !may_ask {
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
        let port = self.secure_port_once_open().await;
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

    /// This node's secure port, given a moment to open: a node asked to
    /// join as soon as it has started is still opening it, and one that
    /// says it has none is taken for a version that never had one. Zero
    /// if it does not open.
    async fn secure_port_once_open(&self) -> u16 {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let port = self.inner.secure_port.load(std::sync::atomic::Ordering::Relaxed) as u16;
            if port != 0 || std::time::Instant::now() >= until {
                return port;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A token for one node to join with: good once, for an hour, and only
    /// for a cluster that talks over its secure port.
    pub async fn new_join_token(&self) -> Result<JoinToken> {
        let port = self.inner.secure_port.load(std::sync::atomic::Ordering::Relaxed) as u16;
        if !self.is_secure() || port == 0 {
            bail!("this cluster's members do not talk over their secure port yet");
        }
        let mut bytes = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).map_err(|_| anyhow::anyhow!("no randomness"))?;
        let code: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let now = now_secs();
        // Codes nobody used go when the next one is made.
        for (key, stored) in self.list("join/").await {
            if !still_good(&stored, now) {
                let _ = self.write(Command::Delete { key }).await;
            }
        }
        self.write(Command::Put { key: code_key(&code), value: serde_json::json!({ "expires": now + TOKEN_LIFE.as_secs() }) }).await?;
        let rest = self.inner.addr.split_once("://").map(|(_, r)| r).unwrap_or(&self.inner.addr);
        let host = rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest);
        Ok(JoinToken { code, fingerprint: self.fingerprint(), at: format!("{host}:{port}") })
    }

    /// The second step of joining, after [`greet`]: let the members in and
    /// ask the one the token came from to add this node. The code is spent
    /// by this.
    pub async fn join_with(&self, token: &JoinToken, greeting: &Greeting) -> Result<()> {
        let port = self.secure_port_once_open().await;
        if port == 0 {
            bail!("this node's secure port is not open");
        }
        self.inner.told.write().unwrap().extend(greeting.fingerprints.iter().cloned());
        self.look_at_the_record().await;
        let ask = JoinAsk { code: token.code.clone(), id: self.inner.id, addr: self.inner.addr.clone(), port };
        let answer = self
            .inner
            .way
            .http
            .post(format!("https://{}/cluster/raft/join-add", token.at))
            .timeout(Duration::from_secs(90))
            .json(&ask)
            .send()
            .await
            .with_context(|| format!("asking the member at {}", token.at))?;
        if !answer.status().is_success() {
            bail!("the member at {} refused: {}", token.at, answer.text().await.unwrap_or_default());
        }
        Ok(())
    }

    /// Whether `code` is one this cluster gave and nobody has used.
    async fn code_is_good(&self, code: &str) -> Option<serde_json::Value> {
        let stored = self.get(&code_key(code)).await?;
        still_good(&stored, now_secs()).then_some(stored)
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
        // A member that has only just taken the lead (or founded the
        // cluster a moment ago) cannot change who the members are until
        // its first entry is agreed on. That passes by itself: asked again.
        let give_up = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            match self.add_member_once(id, addr, end.clone()).await {
                Err(e) if std::time::Instant::now() < give_up && not_yet(&format!("{e:#}")) => tokio::time::sleep(Duration::from_millis(300)).await,
                done => return done,
            }
        }
    }

    async fn add_member_once(&self, id: NodeId, addr: &str, end: Option<SecureEnd>) -> Result<()> {
        let addr = addr.trim_end_matches('/');
        if self.is_secure() && end.is_none() {
            bail!("this cluster's members talk over a secure port, and the node at {addr} did not say how to reach its own; it needs a newer version");
        }
        // A node that was put out and comes back is one that may publish
        // its key again.
        if self.get(&out_key(id)).await.is_some() {
            self.write(Command::Delete { key: out_key(id) }).await?;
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
    /// If this node leads the cluster, hand that to another member that
    /// answers. Nothing to do, and no error, if it does not lead.
    pub async fn lead_no_more(&self) -> Result<()> {
        let status = self.status();
        if status.leader != Some(self.inner.id) {
            return Ok(());
        }
        let Some(to) = status.members.iter().find(|m| m.id != self.inner.id && m.responding == Some(true)).map(|m| m.id) else {
            bail!("no other member answers to take the lead");
        };
        self.inner.raft.trigger().transfer_leader(to).await.map_err(|e| anyhow::anyhow!("handing the lead to node {to}: {e}"))
    }

    pub async fn remove_member(&self, id: NodeId) -> Result<()> {
        let before: BTreeSet<NodeId> = self.inner.raft.voter_ids().collect();
        let voters: BTreeSet<NodeId> = before.iter().copied().filter(|v| *v != id).collect();
        if voters.is_empty() {
            bail!("the last member cannot be removed");
        }
        if !before.contains(&id) {
            // Already out; what may be left is its key.
            return self.forget_the_key_of(id).await;
        }
        // The member that leads cannot see its own removal through: once
        // it is out it leads nothing, hears of no new leader, and its key
        // stays in the record because it has nobody to ask to take it
        // away. So it hands the lead over first, and whoever leads next
        // removes it, as it would any other member.
        if id == self.inner.id && self.status().leader == Some(id) && self.lead_no_more().await.is_ok() {
            let until = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < until && !self.status().leader.is_some_and(|leader| leader != id) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        // A member that has just taken the lead cannot change who the
        // members are until its first entry is agreed on, and for a moment
        // there may be no leader at all. Neither is a no: asked again.
        let give_up = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let tried: Result<()> = match self.inner.raft.change_membership(voters.clone(), false).await {
                Ok(_) => return self.forget_the_key_of(id).await,
                Err(e) => self.or_forward("remove-member", &id, e).await,
            };
            match tried {
                Ok(()) => return Ok(()),
                Err(e) if std::time::Instant::now() < give_up && not_yet(&format!("{e:#}")) => tokio::time::sleep(Duration::from_millis(300)).await,
                Err(e) => return Err(e),
            }
        }
    }

    /// Its key opens nothing from now on. This has to happen: a member put
    /// out whose key stayed in the record would still be let in. Right
    /// after a member goes the cluster may be choosing a leader again (it
    /// surely is when the one that went was leading), so a first refusal
    /// is not the answer; it is tried until done, and said if it was not.
    async fn forget_the_key_of(&self, id: NodeId) -> Result<()> {
        //
        // Marked as out first: the node itself may still be running, and
        // for a moment still be listened to, and would put its key back
        // as soon as it saw it gone.
        let give_up = std::time::Instant::now() + FORGET_WITHIN;
        let mut last = None;
        let mut marked = false;
        while std::time::Instant::now() < give_up {
            let step = if marked { Command::Delete { key: end_key(id) } } else { Command::Put { key: out_key(id), value: serde_json::Value::Bool(true) } };
            match self.write(step).await {
                Ok(_) if marked => return Ok(()),
                Ok(_) => {
                    marked = true;
                    continue;
                }
                Err(e) => last = Some(e),
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        bail!(
            "the member is out of the cluster, but its key could not be taken from the record ({}); until it is, that node is still let in. Remove it again to finish",
            last.map_or_else(|| "no reason given".to_string(), |e| format!("{e:#}"))
        )
    }

    /// The key of a node that was put out is not taken back. Whoever leads
    /// says so, for its own changes and for those passed on to it: it is
    /// where every change ends up.
    async fn not_the_key_of_one_put_out(&self, command: &Command) -> Result<()> {
        if let Some(id) = key_put_for(command) {
            if self.get(&out_key(id)).await.is_some() {
                bail!("node {id} was put out of this cluster; its key is not taken into the record");
            }
        }
        Ok(())
    }

    /// Change the shared state. Done when a majority has the change on disk.
    pub async fn write(&self, command: Command) -> Result<Reply> {
        self.not_the_key_of_one_put_out(&command).await?;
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
            .route("/cluster/raft/join-hello", post(join_hello))
            .route("/cluster/raft/join-add", post(join_add))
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

fn refusal(status: StatusCode, why: &str) -> Failure {
    (status, why.to_string())
}

const BAD_CODE: &str = "that join token is not good: it was used, it is over an hour old, or it is not from this cluster";

/// A node that is not a member asks who the members are, showing its code.
async fn join_hello(
    State(cluster): State<Cluster>,
    asking: Option<axum::Extension<Asking>>,
    Json(ask): Json<JoinCode>,
) -> Result<Json<Greeting>, Failure> {
    if asking.is_none() {
        return Err(refusal(StatusCode::FORBIDDEN, "asked for at the secure port only"));
    }
    if cluster.code_is_good(&ask.code).await.is_none() {
        return Err(refusal(StatusCode::FORBIDDEN, BAD_CODE));
    }
    Ok(Json(Greeting { fingerprints: cluster.inner.trusted.all(), secret: cluster.inner.secret.clone() }))
}

/// The same node asks to be added. Its code is spent first, so that it
/// adds one node and no more; who the node is, by its key, is what the
/// connection itself proved.
async fn join_add(
    State(cluster): State<Cluster>,
    asking: Option<axum::Extension<Asking>>,
    Json(ask): Json<JoinAsk>,
) -> Result<Json<()>, Failure> {
    let Some(axum::Extension(Asking(fingerprint))) = asking else {
        return Err(refusal(StatusCode::FORBIDDEN, "asked for at the secure port only"));
    };
    let Some(stored) = cluster.code_is_good(&ask.code).await else {
        return Err(refusal(StatusCode::FORBIDDEN, BAD_CODE));
    };
    // Named as stored: of two nodes that show the same code, one gets it.
    let spend = Command::Swap { key: code_key(&ask.code), expect: Some(stored), value: None };
    match cluster.write(spend).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return Err(refusal(StatusCode::FORBIDDEN, BAD_CODE)),
        Err(e) => return Err(failure(e)),
    }
    let addr = ask.addr.trim_end_matches('/').to_string();
    let end = SecureEnd { fingerprint, port: ask.port, addr: addr.clone() };
    cluster.add_member_with(ask.id, &addr, Some(end)).await.map(Json).map_err(failure)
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
    cluster.not_the_key_of_one_put_out(&command).await.map_err(failure)?;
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
