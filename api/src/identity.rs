//! Who a cluster is: an identifier that never changes and the name its
//! administrators give it.
//!
//! Until now a cluster had neither. The console asked each person to type
//! a name for it when connecting, kept in that browser alone, so two
//! people could call one cluster two things, and nothing told two
//! clusters apart for sure. The identifier is drawn at random once, when
//! the cluster is founded, or by the leader the first time a cluster
//! founded by an earlier version runs this one; it is never drawn again
//! and cannot be changed. The name, and the label and colour the console
//! shows with it, are the administrators' to set.
//!
//! All of it is one entry of the cluster's record, so it is the same on
//! every member and outlives restarts and changes of leader. A node in no
//! cluster has none.

use std::time::Duration;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::events::{note, Level};

const KEY: &str = "cluster/identity";

/// The longest name, and the longest label.
pub const NAME_LENGTH: usize = 40;
pub const LABEL_LENGTH: usize = 16;

/// The colours the console knows.
pub const TINTS: [&str; 6] = ["red", "amber", "green", "teal", "blue", "purple"];

/// What the record holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    /// `cl-` and sixteen hexadecimal digits, drawn once.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the cluster is for: "Production", "Test"...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<String>,
}

fn new_id() -> anyhow::Result<String> {
    use std::io::Read;
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes))?;
    Ok(format!("cl-{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// A name as it may be kept, or why not. Letters, digits, `.`, `_` and
/// `-`, starting with a letter or a digit: a name goes into addresses and
/// into "cluster/user", so it has no space and no `/`.
pub fn checked_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a cluster's name cannot be empty".into());
    }
    if name.chars().count() > NAME_LENGTH {
        return Err(format!("a cluster's name has at most {NAME_LENGTH} characters"));
    }
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if !name.chars().all(fits) || !name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return Err("a cluster's name is made of letters, digits, '.', '_' and '-', and starts with a letter or a digit".into());
    }
    Ok(name.to_string())
}

/// A label as it may be kept (`None`: no label), or why not.
fn checked_label(label: &str) -> Result<Option<String>, String> {
    let label = label.trim();
    if label.chars().count() > LABEL_LENGTH {
        return Err(format!("a label has at most {LABEL_LENGTH} characters"));
    }
    if label.chars().any(|c| c.is_control()) {
        return Err("a label is one line of text".into());
    }
    Ok(Some(label.to_string()).filter(|l| !l.is_empty()))
}

fn checked_tint(tint: &str) -> Result<Option<String>, String> {
    let tint = tint.trim();
    if tint.is_empty() || tint == "none" {
        return Ok(None);
    }
    match TINTS.contains(&tint) {
        true => Ok(Some(tint.to_string())),
        false => Err(format!("the colour is one of {}, or none", TINTS.join(", "))),
    }
}

async fn stored(cluster: &Cluster) -> (Option<Value>, Option<Identity>) {
    let raw = cluster.get(KEY).await;
    let identity = raw.clone().and_then(|v| serde_json::from_value(v).ok());
    (raw, identity)
}

/// The cluster's identity, if it has been given one.
pub async fn of(cluster: &Cluster) -> Option<Identity> {
    stored(cluster).await.1
}

/// Gives the cluster its identifier if it has none, with `name` if one
/// was asked for. Written only where nothing is: of two nodes that try at
/// once one wins, and the other finds the winner's.
pub async fn give(cluster: &Cluster, name: Option<String>) -> anyhow::Result<Identity> {
    if let Some(identity) = of(cluster).await {
        return Ok(identity);
    }
    let new = Identity { id: new_id()?, name, label: None, tint: None };
    let swap = Command::Swap { key: KEY.into(), expect: None, value: serde_json::to_value(&new).ok() };
    let reply = cluster.write(swap).await?;
    if reply.applied {
        info!("identity: this cluster is {}", new.id);
        return Ok(new);
    }
    of(cluster).await.ok_or_else(|| anyhow::anyhow!("the cluster's record holds an identity that cannot be read"))
}

/// Runs for the life of the API: a cluster founded before clusters had an
/// identifier is given one, once, by its leader.
pub async fn run() {
    loop {
        if let Some(cluster) = crate::cluster::current().await {
            let status = cluster.status();
            if status.has_quorum && status.leader == Some(cluster.id()) && of(&cluster).await.is_none() {
                match give(&cluster, None).await {
                    Ok(identity) => note(
                        Level::Info,
                        None,
                        format!("This cluster was given its identifier, {}. It has no name yet: an administrator can give it one.", identity.id),
                    ),
                    Err(e) => warn!("identity: the cluster could not be given its identifier yet: {e:#}"),
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn described(identity: Option<Identity>) -> Value {
    match identity {
        Some(i) => json!({ "clustered": true, "id": i.id, "name": i.name, "label": i.label, "tint": i.tint, "tints": TINTS }),
        // A cluster whose leader has not given it one yet.
        None => json!({ "clustered": true, "id": null, "name": null, "label": null, "tint": null, "tints": TINTS }),
    }
}

/// `GET /api/cluster/identity`
pub async fn get() -> Json<Value> {
    match crate::cluster::current().await {
        Some(cluster) => Json(described(of(&cluster).await)),
        None => Json(json!({ "clustered": false })),
    }
}

/// What may be asked for. A field left out stays as it is; a label or a
/// colour given empty is taken away.
#[derive(Deserialize)]
pub struct Ask {
    name: Option<String>,
    label: Option<String>,
    tint: Option<String>,
}

/// What `ask` makes of `identity`, or why it cannot be.
fn asked_for(identity: &Identity, ask: &Ask) -> Result<Identity, String> {
    let mut new = identity.clone();
    if let Some(name) = &ask.name {
        new.name = Some(checked_name(name)?);
    }
    if let Some(label) = &ask.label {
        new.label = checked_label(label)?;
    }
    if let Some(tint) = &ask.tint {
        new.tint = checked_tint(tint)?;
    }
    Ok(new)
}

fn failed(status: StatusCode, error: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({ "error": error.into() }))).into_response()
}

/// `PUT /api/cluster/identity`: the name, the label, the colour. Never
/// the identifier.
pub async fn put(Json(ask): Json<Ask>) -> axum::response::Response {
    let Some(cluster) = crate::cluster::current().await else {
        return failed(StatusCode::BAD_REQUEST, "this node is in no cluster; a name is a cluster's");
    };
    let (mut raw, mut identity) = stored(&cluster).await;
    if identity.is_none() {
        // Not given one yet: now, so that the name has where to go.
        if let Err(e) = give(&cluster, None).await {
            return failed(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}"));
        }
        (raw, identity) = stored(&cluster).await;
    }
    let Some(identity) = identity else {
        return failed(StatusCode::SERVICE_UNAVAILABLE, "the cluster has no identifier yet; try again in a moment");
    };
    let new = match asked_for(&identity, &ask) {
        Ok(new) => new,
        Err(why) => return failed(StatusCode::BAD_REQUEST, why),
    };
    if new != identity {
        let swap = Command::Swap { key: KEY.into(), expect: raw, value: serde_json::to_value(&new).ok() };
        match cluster.write(swap).await {
            Ok(reply) if reply.applied => {
                if new.name != identity.name {
                    let now = new.name.as_deref().unwrap_or_default();
                    match identity.name.as_deref() {
                        Some(was) => note(Level::Info, None, format!("An administrator named this cluster {now} (it was {was}).")),
                        None => note(Level::Info, None, format!("An administrator named this cluster {now}.")),
                    }
                }
            }
            Ok(_) => return failed(StatusCode::CONFLICT, "the cluster's name was changed by someone else just now; look again"),
            Err(e) => return failed(StatusCode::SERVICE_UNAVAILABLE, format!("the cluster cannot be changed right now: {e:#}")),
        }
    }
    Json(described(Some(new))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn someone() -> Identity {
        Identity { id: "cl-0011223344556677".into(), name: None, label: None, tint: None }
    }

    fn ask(name: Option<&str>, label: Option<&str>, tint: Option<&str>) -> Ask {
        Ask { name: name.map(str::to_string), label: label.map(str::to_string), tint: tint.map(str::to_string) }
    }

    #[test]
    fn an_identifier_is_drawn_new_each_time() {
        let (a, b) = (new_id().unwrap(), new_id().unwrap());
        assert_ne!(a, b);
        assert!(a.starts_with("cl-") && a.len() == 19, "{a}");
        assert!(a[3..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn a_name_has_no_space_and_no_slash() {
        for good in ["madrid", "Madrid-2", "lab.01", "a", "prod_eu", "9lives"] {
            assert_eq!(checked_name(good).as_deref(), Ok(good), "{good}");
        }
        assert_eq!(checked_name("  madrid ").as_deref(), Ok("madrid"));
        for bad in ["", "   ", "mad rid", "madrid/ana", "-madrid", ".madrid", "madríd", "a@b", &"x".repeat(NAME_LENGTH + 1)] {
            assert!(checked_name(bad).is_err(), "{bad:?}");
        }
        assert!(checked_name(&"x".repeat(NAME_LENGTH)).is_ok());
    }

    #[test]
    fn what_is_left_out_stays_and_what_is_given_empty_goes() {
        let named = asked_for(&someone(), &ask(Some("madrid"), Some("Production"), Some("red"))).unwrap();
        assert_eq!((named.name.as_deref(), named.label.as_deref(), named.tint.as_deref()), (Some("madrid"), Some("Production"), Some("red")));
        // Only the label asked for: the rest as it was.
        let relabelled = asked_for(&named, &ask(None, Some("Test"), None)).unwrap();
        assert_eq!((relabelled.name.as_deref(), relabelled.label.as_deref(), relabelled.tint.as_deref()), (Some("madrid"), Some("Test"), Some("red")));
        let bare = asked_for(&named, &ask(None, Some(" "), Some("none"))).unwrap();
        assert_eq!((bare.name.as_deref(), bare.label, bare.tint), (Some("madrid"), None, None));
        // Nothing changes the identifier.
        assert_eq!(bare.id, someone().id);
    }

    #[test]
    fn a_wrong_colour_or_a_long_label_is_refused() {
        assert!(asked_for(&someone(), &ask(None, None, Some("pink"))).is_err());
        assert!(asked_for(&someone(), &ask(None, Some(&"x".repeat(LABEL_LENGTH + 1)), None)).is_err());
        assert!(asked_for(&someone(), &ask(None, Some("two\nlines"), None)).is_err());
        assert!(asked_for(&someone(), &ask(Some("a b"), None, None)).is_err());
    }

    #[test]
    fn an_identity_written_by_this_version_is_read_back() {
        let full = Identity { id: "cl-0011223344556677".into(), name: Some("madrid".into()), label: Some("Production".into()), tint: Some("red".into()) };
        let kept = serde_json::to_value(&full).unwrap();
        assert_eq!(serde_json::from_value::<Identity>(kept).unwrap(), full);
        // And one with only its identifier.
        assert_eq!(serde_json::from_value::<Identity>(json!({ "id": "cl-0011223344556677" })).unwrap(), someone());
    }
}
