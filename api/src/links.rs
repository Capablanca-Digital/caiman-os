//! Links: what two clusters agree to know of each other.
//!
//! A link is kept in the record of both clusters. With it each knows who
//! the other is (its identifier and name), where to reach it (the secure
//! port of each of its nodes, and the fingerprint of the certificate each
//! shows there), the public key it will sign passes with, and the most
//! each lets the other's people do. There is no manager above the two and
//! no record they share: a broken link stops nothing inside a cluster.
//!
//! Making one takes an administrator on each side. One asks its cluster
//! for an invitation, good once and for an hour; the other presents it.
//! The invitation carries the fingerprint of the node that gave it, so
//! the cluster that presents it knows who it is talking to before it says
//! anything, and the code in it is what lets a node nobody knows yet be
//! heard, once.
//!
//! Two linked clusters talk the way members do, TLS 1.3 with a
//! certificate on both sides, at the same port, but a node of another
//! cluster is never a member: it reaches the routes under `/link/` and no
//! other, and those are never given the cluster's secret. Each call says
//! who calls by the key the connection proved, looked up among the
//! fingerprints kept for that link.
//!
//! A link has two directions and each side governs its own: what a
//! cluster grants the other's people is its to change, and to take away.
//! Undoing a link on one side cuts both ways as soon as the other asks.
//!
//! What a grant lets a person do arrives with the passes, in the next
//! piece. Here the links are made, kept current as nodes come and go,
//! shown, changed and undone.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caiman_cluster::node::Asking;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};

const PEERS: &str = "link/peer/";
const INVITATIONS: &str = "link/invitation/";
const SIGNING_KEY: &str = "link/signing-key";
const TOKEN_KIND: &str = "caimanlink1";
/// How long an invitation is good for.
const INVITATION_LIFE: Duration = Duration::from_secs(3600);
/// How long a call to another cluster may take before it counts as silent.
const PATIENCE: Duration = Duration::from_secs(4);
/// How often the leader asks each linked cluster how it is.
const EVERY: Duration = Duration::from_secs(60);

/// The most a cluster lets the people of another do in it.
pub const GRANTS: [&str; 4] = ["none", "viewer", "operator", "admin"];

fn checked_grant(grant: Option<&str>) -> Result<String, String> {
    let grant = grant.map(str::trim).filter(|g| !g.is_empty()).unwrap_or("none").to_lowercase();
    match GRANTS.contains(&grant.as_str()) {
        true => Ok(grant),
        false => Err(format!("what is granted is one of {}", GRANTS.join(", "))),
    }
}

/// Where a node of a cluster is reached, and the key it is known by there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct End {
    /// `host:port` of its secure port.
    pub at: String,
    pub fingerprint: String,
}

/// What a cluster says of itself to one it is linked with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub ends: Vec<End>,
    /// The public key it signs passes with, Ed25519, in base64.
    pub key: String,
    /// The most it lets the people of the cluster it is talking to do.
    pub gives: String,
}

/// A link, as this cluster keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub ends: Vec<End>,
    pub key: String,
    /// What this cluster grants the other's people.
    pub gives: String,
    /// What the other grants this cluster's people, as it last said.
    pub gets: String,
    pub since: DateTime<Utc>,
    /// When the other side said it has no link with this cluster: it
    /// undid it there. The link stays listed, cut, until it is undone
    /// here too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone: Option<DateTime<Utc>>,
}

impl Peer {
    pub fn called(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.id.clone())
    }

    pub fn fingerprints(&self) -> BTreeSet<String> {
        self.ends.iter().map(|e| e.fingerprint.clone()).collect()
    }
}

/// An invitation taken apart: a code good once, and the node that gave
/// it, by where it listens and by its fingerprint.
#[derive(Clone, Debug, PartialEq)]
struct Invitation {
    code: String,
    fingerprint: String,
    at: String,
}

impl Invitation {
    fn parse(text: &str) -> Result<Self, String> {
        let not_one = || "that is not an invitation to link clusters".to_string();
        let (head, at) = text.trim().split_once('@').ok_or_else(not_one)?;
        let parts: Vec<&str> = head.split('.').collect();
        let [kind, code, fingerprint] = parts[..] else { return Err(not_one()) };
        let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
        if kind != TOKEN_KIND || !hex(code, 32) || !hex(fingerprint, 64) || at.is_empty() || at.contains('/') || !at.contains(':') {
            return Err(not_one());
        }
        Ok(Invitation { code: code.to_string(), fingerprint: fingerprint.to_string(), at: at.to_string() })
    }
}

impl std::fmt::Display for Invitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{TOKEN_KIND}.{}.{}@{}", self.code, self.fingerprint, self.at)
    }
}

fn random_hex(bytes: usize) -> anyhow::Result<String> {
    let mut buffer = vec![0u8; bytes];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut buffer).map_err(|_| anyhow::anyhow!("no randomness"))?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

/// Where a code is kept: under its hash, so that reading the record gives
/// nobody a code to use.
fn invitation_key(code: &str) -> String {
    format!("{INVITATIONS}{}", caiman_cluster::tls::fingerprint(code.as_bytes()))
}

fn peer_key(id: &str) -> String {
    format!("{PEERS}{id}")
}

fn now_secs() -> u64 {
    Utc::now().timestamp().max(0) as u64
}

fn host_of(addr: &str) -> &str {
    let rest = addr.split_once("://").map(|(_, r)| r).unwrap_or(addr);
    rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest)
}

// ---- what this cluster is and has ---------------------------------------------------------

/// The public half of the key this cluster signs passes with, made the
/// first time it is asked for. The private half stays in the record.
async fn public_key(cluster: &Cluster) -> anyhow::Result<String> {
    use base64::Engine;
    use ring::signature::KeyPair;
    Ok(base64::engine::general_purpose::STANDARD.encode(signing_pair(cluster).await?.public_key().as_ref()))
}

/// The key this cluster signs passes with, made the first time it is
/// asked for and kept in the record.
pub async fn signing_pair(cluster: &Cluster) -> anyhow::Result<ring::signature::Ed25519KeyPair> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    for _ in 0..2 {
        if let Some(kept) = cluster.get(SIGNING_KEY).await.and_then(|v| v["pkcs8"].as_str().map(str::to_string)) {
            let pkcs8 = b64.decode(kept).map_err(|_| anyhow::anyhow!("the key this cluster signs with cannot be read"))?;
            return ring::signature::Ed25519KeyPair::from_pkcs8(&pkcs8).map_err(|_| anyhow::anyhow!("the key this cluster signs with cannot be read"));
        }
        let made = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|_| anyhow::anyhow!("no randomness"))?;
        // Only where there is none: of two nodes that make one at once,
        // one wins and both read the winner's.
        cluster.write(Command::Swap { key: SIGNING_KEY.into(), expect: None, value: Some(json!({ "pkcs8": b64.encode(made.as_ref()) })) }).await?;
    }
    anyhow::bail!("the key this cluster signs with could not be kept")
}

/// What this cluster says of itself to `gives`' receiver.
async fn card(cluster: &Cluster, gives: &str) -> anyhow::Result<Card> {
    let identity = crate::identity::give(cluster, None).await?;
    let mut ends: Vec<End> =
        cluster.secure_ends().await.into_iter().map(|e| End { at: format!("{}:{}", host_of(&e.addr), e.port), fingerprint: e.fingerprint }).collect();
    ends.sort();
    if ends.is_empty() {
        anyhow::bail!("no member of this cluster has said where its secure port is");
    }
    Ok(Card { id: identity.id, name: identity.name, ends, key: public_key(cluster).await?, gives: gives.to_string() })
}

async fn peers(cluster: &Cluster) -> Vec<(Value, Peer)> {
    let mut all: Vec<(Value, Peer)> =
        cluster.list(PEERS).await.into_iter().filter_map(|(_, raw)| serde_json::from_value::<Peer>(raw.clone()).ok().map(|p| (raw, p))).collect();
    all.sort_by(|a, b| a.1.called().cmp(&b.1.called()));
    all
}

/// The link with the cluster `said` names, by its identifier or its name.
async fn found(cluster: &Cluster, said: &str) -> Option<(Value, Peer)> {
    let all = peers(cluster).await;
    all.iter().find(|(_, p)| p.id == said).or_else(|| all.iter().find(|(_, p)| p.name.as_deref() == Some(said))).cloned()
}

/// The link the node with `fingerprint` belongs to: who is calling.
async fn peer_of(cluster: &Cluster, fingerprint: &str) -> Option<(Value, Peer)> {
    peers(cluster).await.into_iter().find(|(_, p)| p.ends.iter().any(|e| e.fingerprint == fingerprint))
}

/// What a card just heard makes of a link; `None` if nothing changes.
/// The identifier and the signing key are never taken from a card: they
/// are what the link was made with.
fn brought_up_to_date(peer: &Peer, heard: &Card) -> Option<Peer> {
    let mut new = peer.clone();
    let mut ends = heard.ends.clone();
    ends.sort();
    if !ends.is_empty() {
        new.ends = ends;
    }
    new.name = heard.name.clone().or(new.name);
    if GRANTS.contains(&heard.gives.as_str()) {
        new.gets = heard.gives.clone();
    }
    new.undone = None;
    (new != *peer).then_some(new)
}

async fn keep(cluster: &Cluster, raw: Value, new: &Peer) -> bool {
    let swap = Command::Swap { key: peer_key(&new.id), expect: Some(raw), value: serde_json::to_value(new).ok() };
    matches!(cluster.write(swap).await, Ok(reply) if reply.applied)
}

// ---- how a linked cluster is, as last asked ---------------------------------------------

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Seen {
    /// answering, no-majority, silent or refused.
    state: &'static str,
    asked_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answered_at: Option<DateTime<Utc>>,
}

static SEEN: Mutex<Option<HashMap<String, Seen>>> = Mutex::new(None);

fn remember(id: &str, state: &'static str) -> Seen {
    let now = Utc::now();
    let mut all = SEEN.lock().unwrap();
    let all = all.get_or_insert_with(HashMap::new);
    let before = all.get(id).and_then(|s| s.answered_at);
    let seen = Seen { state, asked_at: now, answered_at: if state == "silent" || state == "refused" { before } else { Some(now) } };
    all.insert(id.to_string(), seen.clone());
    seen
}

#[derive(Serialize, Deserialize)]
pub struct Hello {
    card: Card,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelloBack {
    card: Card,
    has_quorum: bool,
}

/// What a cluster answers one it has no link with.
pub const NO_LINK: &str = "this cluster has no link with the one that asks";

/// Ask a linked cluster how it is, at each of its nodes in turn until one
/// answers, and take what it says of itself into the link.
async fn ask(cluster: &Cluster, raw: Value, peer: &Peer) -> Seen {
    let state = async {
        let Ok(http) = cluster.http_for(peer.fingerprints()) else { return "silent" };
        let Ok(mine) = card(cluster, &peer.gives).await else { return "silent" };
        for end in &peer.ends {
            let sent = http.post(format!("https://{}/link/hello", end.at)).timeout(PATIENCE).json(&Hello { card: mine.clone() }).send().await;
            let Ok(answer) = sent else { continue };
            if answer.status() == StatusCode::FORBIDDEN {
                // Only its own words count: a node that serves no links at
                // all (an earlier version) refuses too, and says nothing.
                if answer.json::<Value>().await.ok().and_then(|v| v["error"].as_str().map(|e| e == NO_LINK)) != Some(true) {
                    continue;
                }
                // It answered, by a key this cluster knows, that there is
                // no link: it was undone there.
                if peer.undone.is_none() {
                    let cut = Peer { undone: Some(Utc::now()), ..peer.clone() };
                    if keep(cluster, raw.clone(), &cut).await {
                        note(Level::Warn, None, format!("The cluster {} says it has no link with this one: it was undone there. Nothing passes between the two until they are linked again.", peer.called()));
                    }
                }
                return "refused";
            }
            if !answer.status().is_success() {
                continue;
            }
            let Ok(back) = answer.json::<HelloBack>().await else { continue };
            if back.card.id != peer.id {
                warn!("links: the node at {} answered as {}, not as {}", end.at, back.card.id, peer.id);
                continue;
            }
            if let Some(new) = brought_up_to_date(peer, &back.card) {
                keep(cluster, raw.clone(), &new).await;
            }
            return if back.has_quorum { "answering" } else { "no-majority" };
        }
        "silent"
    };
    let state = state.await;
    remember(&peer.id, state)
}

/// Runs for the life of the API: the leader asks each linked cluster how
/// it is, so that each learns of the other's nodes as they come and go
/// even when nobody is looking.
pub async fn run() {
    loop {
        tokio::time::sleep(EVERY).await;
        let Some(cluster) = crate::cluster::current().await else { continue };
        let status = cluster.status();
        if !status.has_quorum || status.leader != Some(cluster.id()) {
            continue;
        }
        for (raw, peer) in peers(&cluster).await {
            ask(&cluster, raw, &peer).await;
        }
        // Invitations nobody used.
        let now = now_secs();
        for (key, kept) in cluster.list(INVITATIONS).await {
            if !kept["expires"].as_u64().is_some_and(|e| now < e) {
                let _ = cluster.write(Command::Delete { key }).await;
            }
        }
    }
}

// ---- what a person asks ------------------------------------------------------------------

fn failed(status: StatusCode, error: impl Into<String>) -> Response {
    (status, Json(json!({ "error": error.into() }))).into_response()
}

fn not_now(e: impl std::fmt::Display) -> Response {
    failed(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"))
}

/// The cluster, if it can be linked at all: its members talk over their
/// secure port, which is where another cluster reaches it.
async fn linkable() -> Result<Cluster, Response> {
    let Some(cluster) = crate::cluster::current().await else {
        return Err(failed(StatusCode::BAD_REQUEST, "this node is in no cluster; links are between clusters"));
    };
    if !cluster.is_secure() {
        return Err(failed(StatusCode::CONFLICT, "this cluster's members do not talk over their secure port yet; make it secure first (caimanos cluster secure now)"));
    }
    Ok(cluster)
}

fn shown(peer: &Peer, seen: Option<Seen>) -> Value {
    json!({
        "id": peer.id,
        "name": peer.name,
        "gives": peer.gives,
        "gets": peer.gets,
        "since": peer.since,
        "nodes": peer.ends.iter().map(|e| e.at.clone()).collect::<Vec<_>>(),
        "state": if peer.undone.is_some() { "refused" } else { seen.as_ref().map(|s| s.state).unwrap_or("unknown") },
        "undone": peer.undone,
        "askedAt": seen.as_ref().map(|s| s.asked_at),
        "answeredAt": seen.as_ref().and_then(|s| s.answered_at),
    })
}

/// `GET /api/links`: the links, each asked how it is just now. A cluster
/// that does not answer delays the others by nothing: all are asked at
/// once, each for a few seconds at most.
pub async fn list() -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return Json(json!({ "clustered": false, "links": [] })).into_response();
    };
    let all = peers(&cluster).await;
    let asked = futures::future::join_all(all.iter().map(|(raw, peer)| ask(&cluster, raw.clone(), peer))).await;
    // Read again: asking may have brought a link up to date.
    let mut links = Vec::new();
    for ((_, peer), seen) in all.iter().zip(asked) {
        let now = found(&cluster, &peer.id).await.map(|(_, p)| p).unwrap_or_else(|| peer.clone());
        links.push(shown(&now, Some(seen)));
    }
    let identity = crate::identity::of(&cluster).await;
    Json(json!({
        "clustered": true,
        "secure": cluster.is_secure(),
        "cluster": identity.map(|i| json!({ "id": i.id, "name": i.name })),
        "grants": GRANTS,
        "links": links,
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
pub struct Invite {
    /// What this cluster will grant the people of the one that links.
    #[serde(default)]
    grant: Option<String>,
}

/// `POST /api/links/invitation`: an invitation for one cluster to link
/// with this one. Good once, for an hour.
pub async fn invite(ask: Option<Json<Invite>>) -> Response {
    let cluster = match linkable().await {
        Ok(cluster) => cluster,
        Err(refused) => return refused,
    };
    let grant = match checked_grant(ask.as_ref().and_then(|a| a.grant.as_deref())) {
        Ok(grant) => grant,
        Err(why) => return failed(StatusCode::BAD_REQUEST, why),
    };
    // The node asked is the one the other cluster will call first.
    let Some(here) = cluster.secure_ends().await.into_iter().find(|e| e.fingerprint == cluster.fingerprint()) else {
        return failed(StatusCode::SERVICE_UNAVAILABLE, "this node has not said where its secure port is yet; try again in a moment");
    };
    let code = match random_hex(16) {
        Ok(code) => code,
        Err(e) => return not_now(e),
    };
    let expires = now_secs() + INVITATION_LIFE.as_secs();
    if let Err(e) = cluster.write(Command::Put { key: invitation_key(&code), value: json!({ "expires": expires, "grant": grant }) }).await {
        return not_now(e);
    }
    let invitation = Invitation { code, fingerprint: here.fingerprint, at: format!("{}:{}", host_of(&here.addr), here.port) };
    note(Level::Info, None, format!("An administrator made an invitation for another cluster to link with this one. It grants that cluster's people: {grant}. It is good once, for an hour."));
    Json(json!({ "invitation": invitation.to_string(), "grant": grant, "expiresAt": DateTime::<Utc>::from_timestamp(expires as i64, 0) })).into_response()
}

#[derive(Deserialize)]
pub struct Make {
    invitation: String,
    /// What this cluster will grant the people of the one that invited.
    #[serde(default)]
    grant: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct MakeAsk {
    code: String,
    card: Card,
}

/// `POST /api/links`: link with the cluster an invitation came from.
pub async fn make(Json(ask): Json<Make>) -> Response {
    let cluster = match linkable().await {
        Ok(cluster) => cluster,
        Err(refused) => return refused,
    };
    let invitation = match Invitation::parse(&ask.invitation) {
        Ok(invitation) => invitation,
        Err(why) => return failed(StatusCode::BAD_REQUEST, why),
    };
    let gives = match checked_grant(ask.grant.as_deref()) {
        Ok(grant) => grant,
        Err(why) => return failed(StatusCode::BAD_REQUEST, why),
    };
    let mine = match card(&cluster, &gives).await {
        Ok(card) => card,
        Err(e) => return not_now(e),
    };
    if mine.ends.iter().any(|e| e.fingerprint == invitation.fingerprint) {
        return failed(StatusCode::BAD_REQUEST, "that invitation is this cluster's own; it is for another cluster to present");
    }
    // The node the invitation names, by its key, and no other.
    let http = match cluster.http_for([invitation.fingerprint.clone()].into()) {
        Ok(http) => http,
        Err(e) => return not_now(e),
    };
    let sent = http
        .post(format!("https://{}/link/make", invitation.at))
        .timeout(Duration::from_secs(30))
        .json(&MakeAsk { code: invitation.code.clone(), card: mine })
        .send()
        .await;
    let answer = match sent {
        Ok(answer) => answer,
        Err(_) => {
            return failed(
                StatusCode::BAD_GATEWAY,
                format!("the node at {} did not answer as the one the invitation came from; it must be reachable from this node at its secure port", invitation.at),
            )
        }
    };
    if !answer.status().is_success() {
        let why = answer.json::<Value>().await.ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| "it refused".into());
        return failed(StatusCode::CONFLICT, format!("the other cluster refused: {why}"));
    }
    let Ok(back) = answer.json::<HelloBack>().await else {
        return failed(StatusCode::BAD_GATEWAY, "the other cluster's answer could not be read");
    };
    let theirs = back.card;
    let peer = Peer {
        id: theirs.id.clone(),
        name: theirs.name.clone(),
        ends: theirs.ends.clone(),
        key: theirs.key.clone(),
        gives: gives.clone(),
        gets: theirs.gives.clone(),
        since: Utc::now(),
        undone: None,
    };
    // Over one that was there: linking again is how a link that was cut
    // on the other side, or lost its nodes, is mended.
    if let Err(e) = cluster.write(Command::Put { key: peer_key(&peer.id), value: json!(peer) }).await {
        return failed(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the other cluster made the link, but this one could not keep it: {e:#}. Undo it there and link again."),
        );
    }
    info!("links: linked with {}", peer.id);
    note(
        Level::Info,
        None,
        format!("This cluster is linked with {}. It grants that cluster's people: {}. That cluster grants this one's: {}.", peer.called(), peer.gives, peer.gets),
    );
    let seen = remember(&peer.id, if back.has_quorum { "answering" } else { "no-majority" });
    Json(shown(&peer, Some(seen))).into_response()
}

#[derive(Deserialize)]
pub struct Grant {
    grant: String,
}

/// `PUT /api/links/:cluster`: change what this cluster grants the other's
/// people. The other learns of it the next time either asks.
pub async fn grant(Path(said): Path<String>, Json(wanted): Json<Grant>) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::BAD_REQUEST, "this node is in no cluster; links are between clusters");
    };
    let gives = match checked_grant(Some(&wanted.grant)) {
        Ok(grant) => grant,
        Err(why) => return failed(StatusCode::BAD_REQUEST, why),
    };
    let Some((raw, peer)) = found(&cluster, &said).await else {
        return failed(StatusCode::NOT_FOUND, format!("this cluster has no link with {said}"));
    };
    if peer.gives != gives {
        let new = Peer { gives: gives.clone(), ..peer.clone() };
        if !keep(&cluster, raw, &new).await {
            return failed(StatusCode::CONFLICT, "the link was changed by someone else just now; look again");
        }
        note(Level::Info, None, format!("An administrator changed what this cluster grants the people of {}: {} (it was {}).", peer.called(), gives, peer.gives));
        // Tell it now, rather than within the minute.
        if let Some((raw, new)) = found(&cluster, &peer.id).await {
            let seen = ask(&cluster, raw, &new).await;
            let now = found(&cluster, &peer.id).await.map(|(_, p)| p).unwrap_or(new);
            return Json(shown(&now, Some(seen))).into_response();
        }
    }
    Json(shown(&peer, None)).into_response()
}

// ---- a link whose nodes all changed ------------------------------------------------------

/// How long what a cluster signs to be known again holds.
const AGAIN_HOLDS_SECS: i64 = 300;

/// What a cluster says to be known again by one it is linked with: its
/// card as it is now, for whom, and when.
#[derive(Serialize, Deserialize)]
struct Again {
    card: Card,
    /// The identifier of the cluster it is said to.
    to: String,
    nonce: String,
    at: i64,
}

/// Words and the signature of the key the link was made with over them.
#[derive(Serialize, Deserialize)]
pub struct Signed {
    said: String,
    signature: String,
}

fn signed<T: Serialize>(what: &T, pair: &ring::signature::Ed25519KeyPair) -> Signed {
    use base64::Engine;
    let said = serde_json::to_string(what).expect("plain data");
    let signature = base64::engine::general_purpose::STANDARD.encode(pair.sign(said.as_bytes()).as_ref());
    Signed { said, signature }
}

/// What `signed` says, if the holder of `key` signed it.
fn read<T: serde::de::DeserializeOwned>(signed: &Signed, key: &str) -> Option<T> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let key = b64.decode(key).ok()?;
    let signature = b64.decode(&signed.signature).ok()?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(signed.said.as_bytes(), &signature).ok()?;
    serde_json::from_str(&signed.said).ok()
}

/// What is wrong with a card shown to be known again, if anything.
fn card_is_bad(card: &Card) -> bool {
    card.ends.is_empty() || card.ends.len() > 64 || card.name.as_deref().is_some_and(|n| crate::identity::checked_name(n).is_err())
}

#[derive(Deserialize)]
pub struct Refresh {
    /// `host:port` of the secure port of a node the other cluster has now.
    at: String,
}

/// `POST /api/links/:cluster/refresh`: the other cluster changed all its
/// nodes, or this one did, and neither knows the other's any more. A node
/// of the other is asked at `at`; it is believed only by the key the link
/// was made with, and this cluster is believed there the same way. The
/// link keeps what each grants.
pub async fn refresh(Path(said): Path<String>, Json(wanted): Json<Refresh>) -> Response {
    let cluster = match linkable().await {
        Ok(cluster) => cluster,
        Err(refused) => return refused,
    };
    let Some((raw, peer)) = found(&cluster, &said).await else {
        return failed(StatusCode::NOT_FOUND, format!("this cluster has no link with {said}"));
    };
    let at = wanted.at.trim().trim_start_matches("https://").to_string();
    if at.is_empty() || at.contains('/') || at.contains('@') || !at.contains(':') {
        return failed(StatusCode::BAD_REQUEST, "say where a node of that cluster listens at its secure port, as host:port (10.0.0.5:8766)");
    }
    let (mine, pair, nonce) = match (card(&cluster, &peer.gives).await, signing_pair(&cluster).await, random_hex(16)) {
        (Ok(mine), Ok(pair), Ok(nonce)) => (mine, pair, nonce),
        (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => return not_now(e),
    };
    let http = match cluster.http_for_anyone() {
        Ok(http) => http,
        Err(e) => return not_now(e),
    };
    let ask = Again { card: mine.clone(), to: peer.id.clone(), nonce: nonce.clone(), at: Utc::now().timestamp() };
    let sent = http.post(format!("https://{at}/link/again")).timeout(Duration::from_secs(30)).json(&signed(&ask, &pair)).send().await;
    let Ok(answer) = sent else {
        return failed(StatusCode::BAD_GATEWAY, format!("no node answered at {at}; it must be the secure port of a node of {}, reachable from this node", peer.called()));
    };
    let showed = answer.extensions().get::<reqwest::tls::TlsInfo>().and_then(|info| info.peer_certificate()).map(caiman_cluster::tls::fingerprint);
    if !answer.status().is_success() {
        let why = answer.json::<Value>().await.ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or_else(|| "it refused, and did not say why: it may run a version without this".into());
        return failed(StatusCode::CONFLICT, format!("the node at {at} refused: {why}"));
    }
    let not_proved = |why: &str| failed(StatusCode::CONFLICT, format!("the node at {at} did not prove to be of {}: {why}. The link stays as it was.", peer.called()));
    let Ok(back) = answer.json::<Signed>().await else {
        return not_proved("its answer could not be read");
    };
    let Some(back) = read::<AgainBack>(&back, &peer.key) else {
        return not_proved("what it answered is not signed with the key the link was made with");
    };
    if back.nonce != nonce || back.to != mine.id || back.card.id != peer.id {
        return not_proved("its answer is not to what was just asked");
    }
    if card_is_bad(&back.card) || !showed.is_some_and(|f| back.card.ends.iter().any(|e| e.fingerprint == f)) {
        return not_proved("the node that answered is not among those on the card it sent");
    }
    let new = brought_up_to_date(&peer, &back.card);
    if let Some(new) = &new {
        if !keep(&cluster, raw, new).await {
            return failed(StatusCode::CONFLICT, "the link was changed by someone else just now; look again");
        }
    }
    let now = new.unwrap_or(peer);
    let where_now = now.ends.iter().map(|e| e.at.clone()).collect::<Vec<_>>().join(", ");
    note(Level::Info, None, format!("An administrator refreshed the link with {} at {at}: it proved to be the same cluster by the key the link was made with. Its nodes are now at {where_now}.", now.called()));
    let seen = remember(&now.id, if back.has_quorum { "answering" } else { "no-majority" });
    Json(shown(&now, Some(seen))).into_response()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgainBack {
    card: Card,
    has_quorum: bool,
    /// The nonce of what it answers, and the cluster it answers.
    nonce: String,
    to: String,
}

/// `POST /link/again`: a linked cluster whose nodes this one may not know
/// any more shows its card, signed with the key the link was made with.
/// Who asks is not known by its certificate, so nothing is taken from it
/// before the signature holds.
pub async fn again_for_peers(asking: Option<Extension<Asking>>, Json(shown): Json<Signed>) -> Response {
    let fingerprint = match at_the_secure_port(asking) {
        Ok(fingerprint) => fingerprint,
        Err(refused) => return refused,
    };
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::FORBIDDEN, NO_LINK);
    };
    // Read once without believing it, only to know whose key to hold it to.
    let Some(claimed) = serde_json::from_str::<Again>(&shown.said).ok().map(|a| a.card.id) else {
        return failed(StatusCode::BAD_REQUEST, "that cannot be read");
    };
    let Some((raw, peer)) = peers(&cluster).await.into_iter().find(|(_, p)| p.id == claimed) else {
        return failed(StatusCode::FORBIDDEN, NO_LINK);
    };
    let Some(said) = read::<Again>(&shown, &peer.key) else {
        return failed(StatusCode::FORBIDDEN, "that is not signed with the key the link was made with");
    };
    let mine = match card(&cluster, &peer.gives).await {
        Ok(card) => card,
        Err(e) => return not_now(e),
    };
    if said.to != mine.id {
        return failed(StatusCode::FORBIDDEN, "that was said to another cluster");
    }
    if (Utc::now().timestamp() - said.at).abs() > AGAIN_HOLDS_SECS {
        return failed(StatusCode::FORBIDDEN, "that was signed more than five minutes from now: the clocks of the two clusters are apart");
    }
    if card_is_bad(&said.card) || !said.card.ends.iter().any(|e| e.fingerprint == fingerprint) {
        return failed(StatusCode::BAD_REQUEST, "the node that asks is not on the card it shows");
    }
    if let Some(new) = brought_up_to_date(&peer, &said.card) {
        if !keep(&cluster, raw, &new).await {
            return not_now("the link was being changed");
        }
        if new.ends != peer.ends {
            let where_now = new.ends.iter().map(|e| e.at.clone()).collect::<Vec<_>>().join(", ");
            note(Level::Info, None, format!("The cluster {} refreshed its link with this one, and proved to be the same by the key the link was made with. Its nodes are now at {where_now}.", new.called()));
        }
    }
    remember(&peer.id, "answering");
    let pair = match signing_pair(&cluster).await {
        Ok(pair) => pair,
        Err(e) => return not_now(e),
    };
    Json(signed(&AgainBack { card: mine, has_quorum: cluster.status().has_quorum, nonce: said.nonce, to: said.card.id }, &pair)).into_response()
}

/// `DELETE /api/links/:cluster`: undo the link. The other cluster is told
/// if it answers; if it does not, it finds out the next time it asks.
pub async fn undo(Path(said): Path<String>) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::BAD_REQUEST, "this node is in no cluster; links are between clusters");
    };
    let Some((_, peer)) = found(&cluster, &said).await else {
        return failed(StatusCode::NOT_FOUND, format!("this cluster has no link with {said}"));
    };
    // Said before it is forgotten: afterwards this node's key is no
    // longer one the other should hear.
    let mut told = false;
    // Unless it was the other side that undid it: it knows.
    let cut_there = peer.undone.is_some();
    if cut_there {
        // Nothing to say.
    } else if let Ok(http) = cluster.http_for(peer.fingerprints()) {
        for end in &peer.ends {
            if let Ok(answer) = http.post(format!("https://{}/link/bye", end.at)).timeout(PATIENCE).send().await {
                told = answer.status().is_success();
                break;
            }
        }
    }
    if let Err(e) = cluster.write(Command::Delete { key: peer_key(&peer.id) }).await {
        return not_now(e);
    }
    if let Some(all) = SEEN.lock().unwrap().as_mut() {
        all.remove(&peer.id);
    }
    note(
        Level::Info,
        None,
        match told {
            _ if cut_there => format!("An administrator undid the link with {}, which that cluster had undone already.", peer.called()),
            true => format!("An administrator undid the link with {}. That cluster was told.", peer.called()),
            false => format!("An administrator undid the link with {}. That cluster did not answer: it finds out the next time it asks.", peer.called()),
        },
    );
    Json(json!({ "undone": peer.id, "name": peer.name, "told": told || cut_there, "undoneThere": cut_there })).into_response()
}

// ---- what another cluster asks, at the secure port ------------------------------------------

fn at_the_secure_port(asking: Option<Extension<Asking>>) -> Result<String, Response> {
    match asking {
        Some(Extension(Asking(fingerprint))) => Ok(fingerprint),
        None => Err(failed(StatusCode::FORBIDDEN, "asked for at the secure port only")),
    }
}

/// Every link of this cluster.
pub async fn all(cluster: &Cluster) -> Vec<Peer> {
    peers(cluster).await.into_iter().map(|(_, peer)| peer).collect()
}

/// The link with the cluster called or identified `said`, if there is one.
pub async fn linked(cluster: &Cluster, said: &str) -> Option<Peer> {
    found(cluster, said).await.map(|(_, peer)| peer)
}

/// The link with the cluster one of whose nodes shows the key `fingerprint`.
pub async fn linked_by_key(cluster: &Cluster, fingerprint: &str) -> Option<Peer> {
    peer_of(cluster, fingerprint).await.map(|(_, peer)| peer)
}

/// Put before the routes of linked clusters: whoever asks elsewhere than at
/// the secure port is refused before anything of what it sent is read.
pub async fn secure_port_only(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    match request.extensions().get::<Asking>() {
        Some(_) => next.run(request).await,
        None => failed(StatusCode::FORBIDDEN, "asked for at the secure port only"),
    }
}

const BAD_INVITATION: &str = "that invitation is not good: it was used, it is over an hour old, or it is not from this cluster";

/// `POST /link/make`: a cluster nobody knows yet presents an invitation.
/// The code is spent first, so that it makes one link and no more.
pub async fn make_for_peers(asking: Option<Extension<Asking>>, Json(ask): Json<MakeAsk>) -> Response {
    let fingerprint = match at_the_secure_port(asking) {
        Ok(fingerprint) => fingerprint,
        Err(refused) => return refused,
    };
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::FORBIDDEN, BAD_INVITATION);
    };
    let key = invitation_key(&ask.code);
    let Some(kept) = cluster.get(&key).await.filter(|k| k["expires"].as_u64().is_some_and(|e| now_secs() < e)) else {
        return failed(StatusCode::FORBIDDEN, BAD_INVITATION);
    };
    let theirs = ask.card;
    // Who asks is one of the nodes it says it has: the key the connection
    // proved is among those on its card.
    if !theirs.ends.iter().any(|e| e.fingerprint == fingerprint) {
        return failed(StatusCode::BAD_REQUEST, "the node that asks is not on the card it shows");
    }
    if !theirs.id.starts_with("cl-") || theirs.id.len() > 40 || theirs.ends.len() > 64 || !GRANTS.contains(&theirs.gives.as_str()) {
        return failed(StatusCode::BAD_REQUEST, "that card cannot be read");
    }
    if let Some(name) = &theirs.name {
        if crate::identity::checked_name(name).is_err() {
            return failed(StatusCode::BAD_REQUEST, "that card cannot be read");
        }
    }
    let gives = kept["grant"].as_str().unwrap_or("none").to_string();
    let mine = match card(&cluster, &gives).await {
        Ok(card) => card,
        Err(e) => return not_now(e),
    };
    if mine.id == theirs.id {
        return failed(StatusCode::BAD_REQUEST, "a cluster is not linked with itself");
    }
    // Named as kept: of two clusters that show the same code, one gets it.
    match cluster.write(Command::Swap { key, expect: Some(kept), value: None }).await {
        Ok(reply) if reply.applied => {}
        Ok(_) => return failed(StatusCode::FORBIDDEN, BAD_INVITATION),
        Err(e) => return not_now(e),
    }
    let mut ends = theirs.ends.clone();
    ends.sort();
    let peer =
        Peer { id: theirs.id.clone(), name: theirs.name.clone(), ends, key: theirs.key.clone(), gives: gives.clone(), gets: theirs.gives.clone(), since: Utc::now(), undone: None };
    if let Err(e) = cluster.write(Command::Put { key: peer_key(&peer.id), value: json!(peer) }).await {
        return not_now(e);
    }
    info!("links: linked with {} by invitation", peer.id);
    note(
        Level::Info,
        None,
        format!("The cluster {} presented an invitation and is linked with this one. This cluster grants that one's people: {}. That cluster grants this one's: {}.", peer.called(), peer.gives, peer.gets),
    );
    remember(&peer.id, "answering");
    Json(HelloBack { card: mine, has_quorum: cluster.status().has_quorum }).into_response()
}

/// `POST /link/hello`: a linked cluster asks how this one is, and says
/// how it is itself.
pub async fn hello_for_peers(asking: Option<Extension<Asking>>, Json(said): Json<Hello>) -> Response {
    let fingerprint = match at_the_secure_port(asking) {
        Ok(fingerprint) => fingerprint,
        Err(refused) => return refused,
    };
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::FORBIDDEN, NO_LINK);
    };
    let Some((raw, peer)) = peer_of(&cluster, &fingerprint).await.filter(|(_, p)| p.id == said.card.id) else {
        return failed(StatusCode::FORBIDDEN, NO_LINK);
    };
    // Its nodes as it has them now, as long as the one that asks is among
    // them: a card cannot take the link away from who holds it.
    if said.card.ends.len() <= 64 && said.card.ends.iter().any(|e| e.fingerprint == fingerprint) {
        if let Some(new) = brought_up_to_date(&peer, &said.card) {
            if new.name.as_deref().map_or(true, |n| crate::identity::checked_name(n).is_ok()) {
                keep(&cluster, raw, &new).await;
            }
        }
    }
    match card(&cluster, &peer.gives).await {
        Ok(mine) => Json(HelloBack { card: mine, has_quorum: cluster.status().has_quorum }).into_response(),
        Err(e) => not_now(e),
    }
}

/// `POST /link/bye`: a linked cluster says it undid the link. It stays
/// listed here, cut, for an administrator to see and undo.
pub async fn bye_for_peers(asking: Option<Extension<Asking>>) -> Response {
    let fingerprint = match at_the_secure_port(asking) {
        Ok(fingerprint) => fingerprint,
        Err(refused) => return refused,
    };
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::FORBIDDEN, NO_LINK);
    };
    let Some((raw, peer)) = peer_of(&cluster, &fingerprint).await else {
        return failed(StatusCode::FORBIDDEN, NO_LINK);
    };
    if peer.undone.is_none() {
        let cut = Peer { undone: Some(Utc::now()), ..peer.clone() };
        if keep(&cluster, raw, &cut).await {
            note(Level::Warn, None, format!("The cluster {} undid its link with this one. Nothing passes between the two until they are linked again.", peer.called()));
        }
    }
    Json(json!({})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_key_of_the_link_signed_is_read() {
        use base64::Engine;
        use ring::signature::KeyPair;
        let pair = |_: u8| {
            let made = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
            ring::signature::Ed25519KeyPair::from_pkcs8(made.as_ref()).unwrap()
        };
        let public = |p: &ring::signature::Ed25519KeyPair| base64::engine::general_purpose::STANDARD.encode(p.public_key().as_ref());
        let (theirs, other) = (pair(1), pair(2));
        let card = Card { id: "cl-00000000000000aa".into(), name: Some("lisboa".into()), ends: vec![end(1)], key: public(&theirs), gives: "viewer".into() };
        let said = signed(&Again { card, to: "cl-00000000000000bb".into(), nonce: "n".into(), at: 10 }, &theirs);
        assert_eq!(read::<Again>(&said, &public(&theirs)).map(|a| a.to), Some("cl-00000000000000bb".to_string()));
        // Another cluster's key, or other words under the same signature.
        assert!(read::<Again>(&said, &public(&other)).is_none());
        let changed = Signed { said: said.said.replace("10.0.0.1", "10.0.0.9"), signature: said.signature.clone() };
        assert!(read::<Again>(&changed, &public(&theirs)).is_none());
    }

    fn end(n: u8) -> End {
        End { at: format!("10.0.0.{n}:8766"), fingerprint: format!("{n:064x}") }
    }

    fn a_peer() -> Peer {
        Peer {
            id: "cl-00000000000000aa".into(),
            name: Some("lisboa".into()),
            ends: vec![end(1), end(2)],
            key: "KEY".into(),
            gives: "viewer".into(),
            gets: "none".into(),
            since: Utc::now(),
            undone: None,
        }
    }

    fn a_card(ends: Vec<End>) -> Card {
        Card { id: "cl-00000000000000aa".into(), name: Some("lisboa".into()), ends, key: "KEY".into(), gives: "none".into() }
    }

    #[test]
    fn an_invitation_reads_back_as_it_was_written() {
        let invitation = Invitation { code: "0123456789abcdef0123456789abcdef".into(), fingerprint: "ab".repeat(32), at: "10.0.0.1:8766".into() };
        assert_eq!(Invitation::parse(&invitation.to_string()), Ok(invitation.clone()));
        assert_eq!(Invitation::parse(&format!("  {invitation}\n")), Ok(invitation));
    }

    #[test]
    fn what_is_not_an_invitation_is_refused() {
        let good = format!("caimanlink1.{}.{}@10.0.0.1:8766", "0".repeat(32), "a".repeat(64));
        assert!(Invitation::parse(&good).is_ok());
        for bad in [
            "",
            "hello",
            // A token to join a node is not one to link a cluster.
            &format!("caiman1.{}.{}@10.0.0.1:8766", "0".repeat(32), "a".repeat(64)),
            &format!("caimanlink1.{}.{}@10.0.0.1", "0".repeat(32), "a".repeat(64)),
            &format!("caimanlink1.{}.{}@10.0.0.1:8766/x", "0".repeat(32), "a".repeat(64)),
            &format!("caimanlink1.{}.{}@10.0.0.1:8766", "0".repeat(31), "a".repeat(64)),
            &format!("caimanlink1.{}.{}@10.0.0.1:8766", "0".repeat(32), "z".repeat(64)),
        ] {
            assert!(Invitation::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_grant_is_one_of_four_and_none_when_not_said() {
        assert_eq!(checked_grant(None).as_deref(), Ok("none"));
        assert_eq!(checked_grant(Some("")).as_deref(), Ok("none"));
        assert_eq!(checked_grant(Some(" Viewer ")).as_deref(), Ok("viewer"));
        assert_eq!(checked_grant(Some("admin")).as_deref(), Ok("admin"));
        assert!(checked_grant(Some("root")).is_err());
    }

    #[test]
    fn a_card_brings_the_nodes_the_name_and_the_grant_up_to_date() {
        let peer = a_peer();
        // The same: nothing to write.
        assert_eq!(brought_up_to_date(&peer, &a_card(vec![end(2), end(1)])), None);
        // A node more, another name, another grant.
        let mut heard = a_card(vec![end(1), end(2), end(3)]);
        heard.name = Some("lisboa-2".into());
        heard.gives = "operator".into();
        let new = brought_up_to_date(&peer, &heard).unwrap();
        assert_eq!(new.ends, vec![end(1), end(2), end(3)]);
        assert_eq!((new.name.as_deref(), new.gets.as_str()), (Some("lisboa-2"), "operator"));
        // What this cluster grants is not the card's to change.
        assert_eq!(new.gives, "viewer");
    }

    #[test]
    fn a_card_changes_neither_the_identifier_nor_the_key() {
        let peer = a_peer();
        let mut heard = a_card(vec![end(1), end(2)]);
        heard.id = "cl-00000000000000bb".into();
        heard.key = "ANOTHER".into();
        heard.gives = "root".into();
        assert_eq!(brought_up_to_date(&peer, &heard), None);
    }

    #[test]
    fn a_card_without_nodes_leaves_the_ones_known() {
        let peer = a_peer();
        assert_eq!(brought_up_to_date(&peer, &a_card(vec![])), None);
    }

    #[test]
    fn hearing_from_a_cluster_that_had_cut_the_link_mends_it() {
        let cut = Peer { undone: Some(Utc::now()), ..a_peer() };
        let new = brought_up_to_date(&cut, &a_card(vec![end(1), end(2)])).unwrap();
        assert_eq!(new.undone, None);
    }

    #[test]
    fn a_link_reads_back_as_it_was_kept() {
        let peer = a_peer();
        let kept = serde_json::to_value(&peer).unwrap();
        assert_eq!(serde_json::from_value::<Peer>(kept).unwrap(), peer);
    }
}
