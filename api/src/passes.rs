//! A person of one cluster asking a linked cluster for something.
//!
//! The person signs in to their own cluster, as always. When they ask it
//! for something of a linked cluster (`/api/at/CLUSTER/…`), their cluster
//! vouches for them with a pass: who they are, which role they hold at
//! home, which cluster the pass is for and until when, signed with the
//! key whose public half the two clusters exchanged when they linked. A
//! pass is good for five minutes and for one cluster.
//!
//! The cluster that receives it attends the person with the lesser of two
//! roles: the one they hold at home and the one its link grants. No user,
//! password or token is ever copied from one cluster to the other.
//!
//! What a pass never does is decide who comes in: users, tokens, sign-in
//! sources, passwords, the token that joins a node and the links
//! themselves are managed by signing in to that cluster. And it reaches
//! one cluster, not the clusters that one is linked with.

use crate::auth::{self, tokens, Claims};
use crate::links;
use axum::extract::{Path, Request};
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router};
use base64::Engine;
use caiman_cluster::node::Asking;
use ring::signature::{Ed25519KeyPair, UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::OnceLock;
use std::time::Duration;

/// How the audit and a session say that someone came with a pass.
pub const PROVIDER: &str = "link";
/// Where a cluster asks another on behalf of a person, at the secure port.
pub const FOR_PEERS: &str = "/link/as";
/// Where a person asks their own cluster for something of a linked one.
const AT: &str = "/api/at/";
const HEADER: HeaderName = HeaderName::from_static("x-caiman-pass");
/// How long a pass is good for.
const LIFE_SECS: i64 = 300;
/// How far ahead the clock of the cluster that signed may run.
const AHEAD_SECS: i64 = 60;
/// How long a linked cluster is waited for.
const PATIENCE: Duration = Duration::from_secs(60);
const CONNECTING: Duration = Duration::from_secs(4);
/// The most that is carried either way: what the API takes and gives is
/// descriptions and lists, not disks.
const AT_MOST: usize = 16 * 1024 * 1024;

const SECOND_HAND: &str = "A linked cluster is reached from a cluster linked with it, not through a third";
pub const KEPT_FROM: &str = "Who comes in to a cluster is decided by signing in to it, not from a linked one: its users, tokens, sign-in sources, passwords, the token that joins a node and its links";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pass {
    /// Who, as their own cluster knows them.
    sub: String,
    /// The cluster that vouches, and the one the pass is for.
    from: String,
    to: String,
    /// The role held at home, and how they signed in there.
    role: String,
    provider: String,
    iat: i64,
    exp: i64,
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

fn sealed(pass: &Pass, pair: &Ed25519KeyPair) -> String {
    let said = serde_json::to_vec(pass).expect("a pass is plain data");
    format!("{}.{}", b64().encode(&said), b64().encode(pair.sign(&said).as_ref()))
}

/// The pass in `text`, if `key` signed it and it holds at `now`.
fn opened(text: &str, key: &str, now: i64) -> Result<Pass, &'static str> {
    const BAD: &str = "the pass is not one this cluster can read";
    let (said, signature) = text.split_once('.').ok_or(BAD)?;
    let said = b64().decode(said).map_err(|_| BAD)?;
    let signature = b64().decode(signature).map_err(|_| BAD)?;
    let key = base64::engine::general_purpose::STANDARD.decode(key).map_err(|_| "the key of that cluster cannot be read")?;
    UnparsedPublicKey::new(&ED25519, key).verify(&said, &signature).map_err(|_| "the pass was not signed by the cluster it says it is from")?;
    let pass: Pass = serde_json::from_slice(&said).map_err(|_| BAD)?;
    if pass.exp <= now {
        return Err("the pass has expired: the clocks of the two clusters may be apart");
    }
    if pass.iat > now + AHEAD_SECS || pass.exp - pass.iat > LIFE_SECS {
        return Err("the pass is from later than now: the clocks of the two clusters are apart");
    }
    Ok(pass)
}

/// Whether `pass` is from the cluster `from` and for the cluster `to`: a
/// pass a cluster signed for another is no pass here.
fn is_between(pass: &Pass, from: &str, to: &str) -> bool {
    pass.from == from && pass.to == to
}

fn rank(role: &str) -> u8 {
    match role {
        "admin" => 3,
        "operator" => 2,
        "none" => 0,
        // Read-only, and any role this build does not know.
        _ => 1,
    }
}

/// The lesser of the role held at home and the role the link grants;
/// nothing when the link grants nothing.
pub fn lesser(at_home: &str, granted: &str) -> Option<&'static str> {
    match rank(at_home).min(rank(granted)) {
        0 => None,
        1 => Some(auth::ROLE_VIEWER),
        2 => Some(auth::ROLE_OPERATOR),
        _ => Some(auth::ROLE_ADMIN),
    }
}

/// What is asked of the linked cluster when `path` goes through this one:
/// `/api/at/lisboa/api/vms` asks for `/api/vms`. Any other path is itself.
pub fn beyond(path: &str) -> &str {
    path.strip_prefix(AT).and_then(|rest| rest.find('/').map(|at| &rest[at..])).unwrap_or(path)
}

/// Whether `path` asks for something of a linked cluster.
pub fn goes_beyond(path: &str) -> bool {
    path.starts_with(AT)
}

fn failed(status: StatusCode, error: impl Into<String>) -> Response {
    (status, Json(json!({ "error": error.into() }))).into_response()
}

/// Why what is asked is not given through a link, if it is not.
fn not_through_a_link(path: &str) -> Option<&'static str> {
    if goes_beyond(path) || path == "/api/everywhere" || path.starts_with("/api/everywhere/") {
        return Some(SECOND_HAND);
    }
    if !path.starts_with("/api/") {
        return Some("Only the API of a linked cluster is reached through a link");
    }
    tokens::is_kept_from(path).then_some(KEPT_FROM)
}

// ---- here, for a person of this cluster ---------------------------------------------------

/// `/api/at/:cluster/*rest`, any method: ask a linked cluster for `rest`
/// on behalf of whoever is signed in here.
pub async fn through(Extension(me): Extension<Claims>, Path((said, rest)): Path<(String, String)>, request: Request) -> Response {
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::NOT_FOUND, "this node is in no cluster, so it is linked with none");
    };
    let path = format!("/{rest}");
    if let Some(why) = not_through_a_link(&path) {
        return failed(StatusCode::FORBIDDEN, why);
    }
    // A pass names one person of one cluster: someone who came here with
    // a pass is not passed on.
    if me.provider == PROVIDER {
        return failed(StatusCode::FORBIDDEN, SECOND_HAND);
    }
    let Some(peer) = links::linked(&cluster, &said).await else {
        return failed(StatusCode::NOT_FOUND, format!("this cluster has no link with {said}"));
    };
    if peer.undone.is_some() {
        return failed(StatusCode::FORBIDDEN, format!("{} undid its link with this cluster", peer.called()));
    }
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, AT_MOST).await else {
        return failed(StatusCode::PAYLOAD_TOO_LARGE, "that is more than is carried to a linked cluster");
    };
    let asked = match parts.uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    match carried(&cluster, &peer, &me, parts.method, &asked, parts.headers.get(header::CONTENT_TYPE).cloned(), body, PATIENCE).await {
        Ok(Answer { status, kind, body }) => {
            // Here a 401 means the session with this cluster is no good,
            // and the console leaves on it. That one's is another matter.
            let status = if status == StatusCode::UNAUTHORIZED { StatusCode::FORBIDDEN } else { status };
            let mut back = (status, body).into_response();
            if let Some(kind) = kind {
                back.headers_mut().insert(header::CONTENT_TYPE, kind);
            }
            back
        }
        Err(Unanswered::Here(why)) => failed(StatusCode::SERVICE_UNAVAILABLE, why),
        Err(Unanswered::There) => failed(StatusCode::BAD_GATEWAY, format!("{} does not answer: none of its nodes was reached", peer.called())),
    }
}

/// What a linked cluster answered.
pub struct Answer {
    pub status: StatusCode,
    pub kind: Option<HeaderValue>,
    pub body: axum::body::Bytes,
}

/// Why there is no answer: this cluster could not ask, or that one was
/// not reached.
pub enum Unanswered {
    Here(&'static str),
    There,
}

/// Ask the linked cluster `peer` for `asked` (a path of its API, with its
/// query) on behalf of `me`, with a pass signed now. Each of its nodes is
/// tried in turn; the first that answers, answers.
#[allow(clippy::too_many_arguments)]
pub async fn carried(
    cluster: &caiman_cluster::Cluster,
    peer: &links::Peer,
    me: &Claims,
    method: axum::http::Method,
    asked: &str,
    kind: Option<HeaderValue>,
    body: axum::body::Bytes,
    patience: Duration,
) -> Result<Answer, Unanswered> {
    carried_with(cluster, peer, me, method, asked, kind, None, body, patience).await
}

/// As [`carried`], with one more header of this cluster's own beside the pass.
#[allow(clippy::too_many_arguments)]
pub async fn carried_with(
    cluster: &caiman_cluster::Cluster,
    peer: &links::Peer,
    me: &Claims,
    method: axum::http::Method,
    asked: &str,
    kind: Option<HeaderValue>,
    more: Option<(&'static str, String)>,
    body: axum::body::Bytes,
    patience: Duration,
) -> Result<Answer, Unanswered> {
    let (Some(home), Ok(pair)) = (crate::identity::of(cluster).await, links::signing_pair(cluster).await) else {
        return Err(Unanswered::Here("this cluster cannot sign a pass right now"));
    };
    let now = chrono::Utc::now().timestamp();
    let pass = Pass { sub: me.sub.clone(), from: home.id, to: peer.id.clone(), role: me.role.clone(), provider: me.provider.clone(), iat: now, exp: now + LIFE_SECS };
    let Ok(pass) = HeaderValue::from_str(&sealed(&pass, &pair)) else {
        return Err(Unanswered::Here("the pass could not be written"));
    };
    let Ok(http) = cluster.http_for(peer.fingerprints()) else {
        return Err(Unanswered::Here("this node cannot call another cluster right now"));
    };
    for end in &peer.ends {
        let mut ask = http.request(method.clone(), format!("https://{}{FOR_PEERS}{asked}", end.at)).timeout(patience).header(HEADER, pass.clone());
        if let Some(kind) = &kind {
            ask = ask.header(header::CONTENT_TYPE, kind);
        }
        if let Some((name, value)) = &more {
            ask = ask.header(*name, value);
        }
        // A node that is not there is known in seconds; one that is there
        // is given the time a slow answer takes.
        let sent = match tokio::time::timeout(CONNECTING.min(patience), reachable(&end.at)).await {
            Ok(true) => ask.body(body.clone()).send().await,
            _ => continue,
        };
        let Ok(answer) = sent else { continue };
        let status = answer.status();
        let kind = answer.headers().get(header::CONTENT_TYPE).cloned();
        let Ok(body) = answer.bytes().await else { continue };
        return Ok(Answer { status, kind, body });
    }
    Err(Unanswered::There)
}

async fn reachable(at: &str) -> bool {
    tokio::net::TcpStream::connect(at).await.is_ok()
}

// ---- there, for a person of a linked cluster ----------------------------------------------

pub fn inside() -> &'static OnceLock<Router> {
    static INSIDE: OnceLock<Router> = OnceLock::new();
    &INSIDE
}

/// What a person with a pass is attended by: the API as the people of
/// this cluster have it, past the door that asks for a session.
pub fn serve(api: Router) {
    let _ = inside().set(api);
}

/// `/link/as/*rest`, any method, at the secure port: a linked cluster asks
/// for `rest` on behalf of one of its people, and shows a pass for them.
pub async fn for_peers(Extension(Asking(fingerprint)): Extension<Asking>, mut request: Request) -> Response {
    use tower::ServiceExt;
    let no_link = || failed(StatusCode::FORBIDDEN, links::NO_LINK);
    let Some(cluster) = crate::cluster::current().await else { return no_link() };
    let Some(peer) = links::linked_by_key(&cluster, &fingerprint).await.filter(|p| p.undone.is_none()) else { return no_link() };
    let Some(here) = crate::identity::of(&cluster).await else { return no_link() };
    let shown = request.headers_mut().remove(HEADER);
    let Some(shown) = shown.as_ref().and_then(|v| v.to_str().ok()) else {
        return failed(StatusCode::UNAUTHORIZED, "no pass was shown");
    };
    let pass = match opened(shown, &peer.key, chrono::Utc::now().timestamp()) {
        Ok(pass) => pass,
        Err(why) => return failed(StatusCode::UNAUTHORIZED, why),
    };
    if !is_between(&pass, &peer.id, &here.id) {
        return failed(StatusCode::UNAUTHORIZED, "the pass is for another cluster, or from another");
    }
    // What is asked, as this cluster's own people ask for it.
    let path = request.uri().path().strip_prefix(FOR_PEERS).unwrap_or_default().to_string();
    let asked = match request.uri().query() {
        Some(query) => format!("{path}?{query}"),
        None => path.clone(),
    };
    let Ok(uri) = asked.parse::<axum::http::Uri>() else {
        return failed(StatusCode::BAD_REQUEST, "that is not something to ask for");
    };
    *request.uri_mut() = uri;
    // From here on it is in the audit: who, from which cluster, and what.
    let who = format!("{}/{}", peer.called(), pass.sub);
    let noted = crate::audit::Asked::of(&request);
    let claims = |role: &str| Claims { sub: who.clone(), role: role.to_string(), provider: PROVIDER.into(), gen: 0, tenant: None, exp: pass.exp.max(0) as usize, iat: pass.iat.max(0) as usize };
    let Some(role) = lesser(&pass.role, &peer.gives) else {
        let why = format!("This cluster grants the people of {} nothing", peer.called());
        noted.refused(&claims("none"), &why);
        return failed(StatusCode::FORBIDDEN, why);
    };
    let claims = claims(role);
    let noted = noted.named().await;
    if let Some(why) = not_through_a_link(&path) {
        noted.refused(&claims, why);
        return failed(StatusCode::FORBIDDEN, why);
    }
    if !auth::is_allowed(role, request.method(), &path) {
        let why = match role == pass.role {
            true => format!("At {} this account's role is {role}, and this is for more", peer.called()),
            false => format!("This cluster grants the people of {} the role {role}, and this is for more", peer.called()),
        };
        noted.refused(&claims, &why);
        return failed(StatusCode::FORBIDDEN, why);
    }
    let Some(api) = inside().get().cloned() else {
        return failed(StatusCode::SERVICE_UNAVAILABLE, "this node is not ready");
    };
    // Asked anew, and not as the request that came: what the route at
    // the secure port took from its own path must not be taken for part
    // of what the route inside takes from its path.
    let (parts, body) = request.into_parts();
    let mut request = Request::new(body);
    *request.method_mut() = parts.method;
    *request.uri_mut() = parts.uri;
    *request.headers_mut() = parts.headers;
    if let Some(from) = parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>() {
        request.extensions_mut().insert(from.clone());
    }
    request.extensions_mut().insert(Asking(fingerprint.clone()));
    request.extensions_mut().insert(claims.clone());
    let answer = match crate::events::asked_by(who, api.oneshot(request)).await {
        Ok(answer) => answer,
        Err(never) => match never {},
    };
    noted.answered(&claims, answer).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Ed25519KeyPair, String) {
        use ring::signature::KeyPair;
        let made = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(made.as_ref()).unwrap();
        let public = base64::engine::general_purpose::STANDARD.encode(pair.public_key().as_ref());
        (pair, public)
    }

    fn pass(now: i64) -> Pass {
        Pass { sub: "ana".into(), from: "cl-a".into(), to: "cl-b".into(), role: "operator".into(), provider: "password".into(), iat: now, exp: now + LIFE_SECS }
    }

    #[test]
    fn a_pass_is_read_by_the_key_that_signed_it_and_by_no_other() {
        let (ours, public) = pair();
        let (_, another) = pair();
        let text = sealed(&pass(1000), &ours);
        assert_eq!(opened(&text, &public, 1000), Ok(pass(1000)));
        assert!(opened(&text, &another, 1000).is_err());
        // Changed on the way: the role raised.
        let (said, signature) = text.split_once('.').unwrap();
        let raised = String::from_utf8(b64().decode(said).unwrap()).unwrap().replace("operator", "admin");
        assert!(opened(&format!("{}.{signature}", b64().encode(raised)), &public, 1000).is_err());
        for broken in ["", ".", "abc", "a.b", &format!("{said}.")] {
            assert!(opened(broken, &public, 1000).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn a_pass_holds_five_minutes_and_not_from_the_future() {
        let (ours, public) = pair();
        let text = sealed(&pass(1000), &ours);
        assert!(opened(&text, &public, 1000 + LIFE_SECS - 1).is_ok());
        assert!(opened(&text, &public, 1000 + LIFE_SECS).is_err());
        // The clock of the cluster that signed runs a little ahead: taken.
        assert!(opened(&text, &public, 1000 - AHEAD_SECS).is_ok());
        assert!(opened(&text, &public, 1000 - AHEAD_SECS - 1).is_err());
        // One made to last longer than a pass lasts is no pass.
        let long = Pass { exp: 1000 + 86_400, ..pass(1000) };
        assert!(opened(&sealed(&long, &ours), &public, 1000).is_err());
    }

    #[test]
    fn a_pass_for_one_cluster_is_none_for_a_third() {
        assert!(is_between(&pass(0), "cl-a", "cl-b"));
        assert!(!is_between(&pass(0), "cl-a", "cl-c"));
        assert!(!is_between(&pass(0), "cl-c", "cl-b"));
    }

    #[test]
    fn the_role_is_the_lesser_of_the_one_at_home_and_the_one_granted() {
        assert_eq!(lesser("admin", "admin"), Some("admin"));
        assert_eq!(lesser("admin", "operator"), Some("operator"));
        assert_eq!(lesser("operator", "admin"), Some("operator"));
        assert_eq!(lesser("admin", "viewer"), Some("viewer"));
        assert_eq!(lesser("viewer", "admin"), Some("viewer"));
        assert_eq!(lesser("operator", "viewer"), Some("viewer"));
        for at_home in ["admin", "operator", "viewer", "auditor"] {
            assert_eq!(lesser(at_home, "none"), None, "{at_home}");
        }
        // A role this build does not know reads, as it does at home.
        assert_eq!(lesser("auditor", "admin"), Some("viewer"));
        assert_eq!(lesser("admin", "something-new"), Some("viewer"));
    }

    #[test]
    fn what_goes_through_a_link_is_judged_by_what_is_asked_there() {
        assert_eq!(beyond("/api/at/lisboa/api/vms"), "/api/vms");
        assert_eq!(beyond("/api/at/cl-0123456789abcdef/api/vms/vm-1/start"), "/api/vms/vm-1/start");
        assert_eq!(beyond("/api/vms"), "/api/vms");
        assert_eq!(beyond("/api/at/lisboa"), "/api/at/lisboa");
        assert!(goes_beyond("/api/at/lisboa/api/vms") && !goes_beyond("/api/attic"));
        assert_eq!(not_through_a_link("/api/vms"), None);
        assert_eq!(not_through_a_link("/api/at/roma/api/vms"), Some(SECOND_HAND));
        assert_eq!(not_through_a_link("/api/everywhere/vms"), Some(SECOND_HAND));
        for kept in ["/api/users", "/api/users/ana", "/api/auth/tokens", "/api/auth/sources", "/api/auth/password", "/api/auth/admin-password", "/api/cluster/token", "/api/links", "/api/links/invitation"] {
            assert_eq!(not_through_a_link(kept), Some(KEPT_FROM), "{kept}");
        }
        assert!(not_through_a_link("/cluster/vms").is_some() && not_through_a_link("/auth/token").is_some());
    }
}
