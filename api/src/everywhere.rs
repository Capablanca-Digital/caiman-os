//! This cluster and the clusters linked with it, in one answer.
//!
//! `GET /api/everywhere/clusters` says which they are and how each is;
//! `GET /api/everywhere/vms`, `/nodes` and `/events` put together what
//! each has. All are asked at once and each for a few seconds at most, so
//! one that is silent delays the others by nothing. What a cluster last
//! answered is kept on this node and shown, marked with its hour, while
//! it does not answer.
//!
//! Each linked cluster is asked on behalf of whoever asks here, with a
//! pass (see `passes`): it answers what it grants, or refuses.

use crate::auth::Claims;
use crate::links::{self, Peer};
use crate::passes::{self, Unanswered};
use axum::extract::Path;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caiman_cluster::Cluster;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// How long a linked cluster is waited for before the answer goes
/// without it.
const PATIENCE: Duration = Duration::from_secs(4);

fn kept() -> &'static Mutex<HashMap<(String, String), (DateTime<Utc>, Value)>> {
    static KEPT: std::sync::OnceLock<Mutex<HashMap<(String, String), (DateTime<Utc>, Value)>>> = std::sync::OnceLock::new();
    KEPT.get_or_init(Default::default)
}

fn failed(status: StatusCode, error: impl Into<String>) -> Response {
    (status, Json(json!({ "error": error.into() }))).into_response()
}

/// What one cluster answered, or why there is nothing from it.
struct Said {
    /// `answering`; `stale`, what it last answered; `silent`, never
    /// answered this node; `refused`, it grants nothing or undid the link.
    state: &'static str,
    as_of: Option<DateTime<Utc>>,
    data: Option<Value>,
}

/// What this cluster itself answers to `path`, asked as `me`.
async fn here(me: &Claims, path: &str) -> Option<Value> {
    use tower::ServiceExt;
    let api = passes::inside().get().cloned()?;
    let mut request = axum::http::Request::builder().method(Method::GET).uri(path).body(axum::body::Body::empty()).ok()?;
    request.extensions_mut().insert(me.clone());
    let answer = api.oneshot(request).await.ok()?;
    if !answer.status().is_success() {
        return None;
    }
    let bytes = axum::body::to_bytes(answer.into_body(), 64 * 1024 * 1024).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// What the linked cluster `peer` answers to `path`, or what it last did.
async fn there(cluster: &Cluster, peer: &Peer, me: &Claims, path: &str) -> Said {
    let key = (peer.id.clone(), path.to_string());
    let refused = || {
        // What it no longer shows is not shown from memory either.
        kept().lock().unwrap().remove(&key);
        Said { state: "refused", as_of: None, data: None }
    };
    if peer.undone.is_some() || passes::lesser(&me.role, &peer.gets).is_none() {
        return refused();
    }
    let got = passes::carried(cluster, peer, me, Method::GET, path, None, Default::default(), PATIENCE).await;
    match got {
        Ok(answer) if answer.status.is_success() => match serde_json::from_slice::<Value>(&answer.body) {
            Ok(data) => {
                let now = Utc::now();
                kept().lock().unwrap().insert(key, (now, data.clone()));
                Said { state: "answering", as_of: Some(now), data: Some(data) }
            }
            Err(_) => last(&key),
        },
        Ok(answer) if answer.status == StatusCode::FORBIDDEN || answer.status == StatusCode::UNAUTHORIZED => refused(),
        Ok(_) | Err(Unanswered::There) | Err(Unanswered::Here(_)) => last(&key),
    }
}

fn last(key: &(String, String)) -> Said {
    match kept().lock().unwrap().get(key).cloned() {
        Some((at, data)) => Said { state: "stale", as_of: Some(at), data: Some(data) },
        None => Said { state: "silent", as_of: None, data: None },
    }
}

/// The linked clusters, when this node is in a cluster that has any.
async fn linked() -> Option<(Cluster, Vec<Peer>)> {
    let cluster = crate::cluster::current().await?;
    let peers = links::all(&cluster).await;
    Some((cluster, peers))
}

fn second_hand(me: &Claims) -> Option<Response> {
    (me.provider == passes::PROVIDER).then(|| failed(StatusCode::FORBIDDEN, "A linked cluster answers for itself, not for the clusters linked with it"))
}

/// `GET /api/everywhere/clusters`: this cluster and each linked one, with
/// how it is and the role whoever asks has there.
pub async fn clusters(Extension(me): Extension<Claims>) -> Response {
    if let Some(refused) = second_hand(&me) {
        return refused;
    }
    let mut all = Vec::new();
    let Some((cluster, peers)) = linked().await else {
        return Json(json!({ "clustered": false, "clusters": all })).into_response();
    };
    if let Some(own) = crate::identity::of(&cluster).await {
        all.push(json!({ "id": own.id, "name": own.name, "label": own.label, "tint": own.tint, "own": true, "state": "answering", "asOf": Utc::now(), "role": me.role }));
    }
    let asked = futures::future::join_all(peers.iter().map(|peer| there(&cluster, peer, &me, "/api/cluster/identity"))).await;
    for (peer, said) in peers.iter().zip(asked) {
        let of_it = said.data.unwrap_or_default();
        all.push(json!({
            "id": peer.id,
            "name": of_it["name"].as_str().map(str::to_string).or(peer.name.clone()),
            "label": of_it["label"], "tint": of_it["tint"],
            "own": false, "state": said.state, "asOf": said.as_of,
            "role": passes::lesser(&me.role, &peer.gets).unwrap_or("none"),
        }));
    }
    Json(json!({ "clustered": true, "clusters": all })).into_response()
}

/// `GET /api/everywhere/vms`, `/nodes`, `/events`: what this cluster and
/// each linked one has, each row saying which cluster it is of.
pub async fn list(Extension(me): Extension<Claims>, Path(what): Path<String>) -> Response {
    if let Some(refused) = second_hand(&me) {
        return refused;
    }
    let path = match what.as_str() {
        "vms" => "/api/vms",
        "nodes" => "/api/nodes",
        "events" => "/api/events?limit=50",
        _ => return failed(StatusCode::NOT_FOUND, "what there is everywhere: clusters, vms, nodes, events"),
    };
    let mut clusters = Vec::new();
    let mut rows = Vec::new();
    let mut put = |id: &str, name: &Option<String>, data: Option<Value>| {
        let from = match data {
            Some(Value::Array(rows)) => rows,
            Some(mut said) => match said["events"].take() {
                Value::Array(rows) => rows,
                _ => Vec::new(),
            },
            None => Vec::new(),
        };
        for mut row in from {
            if let Some(row) = row.as_object_mut() {
                row.insert("cluster".into(), json!({ "id": id, "name": name }));
            }
            rows.push(row);
        }
    };
    let own = here(&me, path).await;
    match linked().await {
        Some((cluster, peers)) => {
            let identity = crate::identity::of(&cluster).await;
            let (id, name) = identity.map(|i| (i.id, i.name)).unwrap_or_default();
            clusters.push(json!({ "id": id, "name": name, "own": true, "state": "answering", "asOf": Utc::now() }));
            put(&id, &name, own);
            let asked = futures::future::join_all(peers.iter().map(|peer| there(&cluster, peer, &me, path))).await;
            for (peer, said) in peers.iter().zip(asked) {
                clusters.push(json!({ "id": peer.id, "name": peer.name, "own": false, "state": said.state, "asOf": said.as_of }));
                put(&peer.id, &peer.name, said.data);
            }
        }
        None => {
            clusters.push(json!({ "id": "", "name": null, "own": true, "state": "answering", "asOf": Utc::now() }));
            put("", &None, own);
        }
    }
    let mut answer = serde_json::Map::new();
    answer.insert("clusters".into(), Value::Array(clusters));
    answer.insert(what, Value::Array(rows));
    Json(Value::Object(answer)).into_response()
}
