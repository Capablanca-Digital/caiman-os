//! Telling about alerts outside the console: one HTTP POST of JSON to an
//! address the administrator gives, when an alert is raised and when it
//! is over. Slack, Teams, a pager or a script of one's own take it from
//! there; who is on duty and at what hour is theirs to decide.
//!
//! One node tells: the leader of a cluster that has a majority, or the
//! node itself when it is in no cluster. It does not hear of alerts as
//! they are judged: it compares the alerts the record holds with those it
//! has told about, which the record holds too, so a new leader goes on
//! where the last one was and tells nothing twice.
//!
//! Telling never holds anything back. An address that does not answer is
//! tried three times; then it is noted as an event, the alert counts as
//! told and it stays in the console as it was.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::alerts::{self, Alert};
use crate::events::{self, Level};

const HOOK: &str = "alert/out/hook";
const LAST: &str = "alert/out/last";
const TOLD: &str = "alert/told/";

/// How often the record is compared with what was told.
const EVERY: u64 = 30;
/// How long one try waits for an answer.
const PATIENCE: u64 = 8;
/// The waits between one try and the next: three tries in all.
const WAITS: [u64; 2] = [2, 6];
const LONGEST_URL: usize = 2000;

/// Where to tell. The address and the header can carry a secret (the
/// address of a Slack webhook is one), so no answer of the API gives
/// them back: only the host, and the header's name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hook {
    pub url: String,
    /// One header to send with each notice, name and value.
    #[serde(default)]
    pub header: Option<(String, String)>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// `PUT /api/alerts/notice`: what is not said stays as it was.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    #[serde(default)]
    pub url: Option<String>,
    /// `Name: value`; empty takes the header away.
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// The address without what may be secret in it: `https://hooks.example.com`.
fn host_of(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => match (u.host_str(), u.port()) {
            (Some(host), Some(port)) => format!("{}://{host}:{port}", u.scheme()),
            (Some(host), None) => format!("{}://{host}", u.scheme()),
            _ => "an address".into(),
        },
        Err(_) => "an address".into(),
    }
}

fn checked_url(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.len() > LONGEST_URL {
        return Err(format!("the address is longer than {LONGEST_URL} characters"));
    }
    let url = reqwest::Url::parse(text).map_err(|_| format!("\"{text}\" is not an address: say it whole, like https://hooks.example.com/alerts"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err("the address begins with http:// or https:// and names a host".into());
    }
    Ok(url.to_string())
}

fn checked_header(text: &str) -> Result<Option<(String, String)>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let Some((name, value)) = text.split_once(':') else {
        return Err("a header is a name, a colon and a value: \"Authorization: Bearer abc\"".into());
    };
    let (name, value) = (name.trim(), value.trim());
    let fine = reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_ok() && reqwest::header::HeaderValue::from_str(value).is_ok();
    if !fine || value.is_empty() || value.len() > 1000 {
        return Err("that header cannot be sent: a name without spaces, and a value of one line".into());
    }
    if ["host", "content-length", "content-type"].contains(&name.to_ascii_lowercase().as_str()) {
        return Err(format!("the header {name} is set by the notice itself"));
    }
    Ok(Some((name.to_string(), value.to_string())))
}

/// What is asked, over what there was.
fn changed(was: Option<Hook>, asked: &Asked) -> Result<Hook, String> {
    let url = match (&asked.url, &was) {
        (Some(url), _) => checked_url(url)?,
        (None, Some(was)) => was.url.clone(),
        (None, None) => return Err("say where to tell: url, an http:// or https:// address".into()),
    };
    let header = match &asked.header {
        Some(header) => checked_header(header)?,
        None => was.as_ref().and_then(|w| w.header.clone()),
    };
    let enabled = asked.enabled.unwrap_or_else(|| was.as_ref().is_none_or(|w| w.enabled));
    Ok(Hook { url, header, enabled })
}

async fn one(key: &str) -> Option<Value> {
    alerts::kept(key).await.into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

async fn hook() -> Option<Hook> {
    one(HOOK).await.and_then(|v| serde_json::from_value(v).ok())
}

/// What a notice says. `state` is `raised`, `over` or `test`. `text` is
/// the whole of it in one line, where Slack and Teams look for it.
fn notice(state: &str, alert: &Alert, text: &str, from: &str, now: i64) -> Value {
    let mut said = json!({
        "state": state,
        "text": text,
        "id": alert.id,
        "rule": alert.rule,
        "level": if alert.level == Level::Error { "error" } else { "warn" },
        "kind": alert.kind,
        "subject": alert.subject,
        "name": alert.name,
        "measure": alert.measure,
        "above": alert.above,
        "forSecs": alert.for_secs,
        "value": alert.value,
        "since": alert.since,
        "node": alert.node,
        "at": now,
        "from": from,
    });
    if state == "over" {
        said["lastedSecs"] = json!((now - alert.since).max(0));
    }
    said
}

/// What to tell: the alerts that hold and were not told, the oldest
/// first, and those told that hold no longer. Both by the alert's id.
fn to_tell(told: &HashMap<String, Alert>, holds: &HashMap<String, Alert>) -> (Vec<String>, Vec<String>) {
    let mut raised: Vec<&Alert> = holds.iter().filter(|(id, a)| told.get(*id).is_none_or(|t| t.since != a.since)).map(|(_, a)| a).collect();
    raised.sort_by(|a, b| a.since.cmp(&b.since).then(a.id.cmp(&b.id)));
    let mut over: Vec<String> = told.keys().filter(|id| !holds.contains_key(*id)).cloned().collect();
    over.sort();
    (raised.into_iter().map(|a| a.id.clone()).collect(), over)
}

fn why(e: reqwest::Error) -> String {
    if e.is_timeout() {
        format!("no answer in {PATIENCE} s")
    } else if e.is_connect() {
        "it could not be reached".into()
    } else {
        // Never the address: it may be the secret.
        e.without_url().to_string()
    }
}

/// One POST. The answer's code when it took the notice.
async fn post(hook: &Hook, said: &Value) -> Result<u16, String> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(PATIENCE))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("caimanos/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let mut request = http.post(&hook.url).json(said);
    if let Some((name, value)) = &hook.header {
        request = request.header(name.as_str(), value.as_str());
    }
    match request.send().await {
        Ok(answer) if answer.status().is_success() => Ok(answer.status().as_u16()),
        Ok(answer) => Err(format!("it answered {}", answer.status().as_u16())),
        Err(e) => Err(why(e)),
    }
}

/// Up to `tries` POSTs, with a wait between them.
async fn deliver(hook: &Hook, said: &Value, tries: usize) -> Result<u16, String> {
    let mut last = Err("it was not tried".to_string());
    for n in 0..tries.max(1) {
        if n > 0 {
            tokio::time::sleep(Duration::from_secs(WAITS[(n - 1).min(WAITS.len() - 1)])).await;
        }
        last = post(hook, said).await;
        if last.is_ok() {
            break;
        }
    }
    last
}

/// What this node remembers between one telling and the next.
#[derive(Default)]
struct Mind {
    /// Told, and the record could not be written to say so: not again.
    done: HashSet<String>,
    /// The last notice did not go, and that was noted.
    failing: bool,
}

fn mind() -> &'static Mutex<Mind> {
    static MIND: OnceLock<Mutex<Mind>> = OnceLock::new();
    MIND.get_or_init(Default::default)
}

async fn tells_here() -> bool {
    match crate::cluster::current().await {
        Some(cluster) => {
            let status = cluster.status();
            status.leader == Some(status.id) && status.has_quorum
        }
        None => true,
    }
}

fn alerts_under(prefix: &str, kept: Vec<(String, Value)>) -> HashMap<String, Alert> {
    kept.into_iter().filter_map(|(k, v)| Some((k.strip_prefix(prefix)?.to_string(), serde_json::from_value(v).ok()?))).collect()
}

async fn one_telling() {
    if !tells_here().await {
        mind().lock().unwrap_or_else(|e| e.into_inner()).done.clear();
        return;
    }
    let told = alerts_under(TOLD, alerts::kept(TOLD).await);
    let Some(hook) = hook().await.filter(|h| h.enabled) else {
        // Nowhere to tell: nothing counts as told, so that what holds
        // when an address is given is told then.
        for id in told.keys() {
            alerts::keep(&format!("{TOLD}{id}"), None).await;
        }
        return;
    };
    let holds = alerts_under(alerts::NOW, alerts::kept(alerts::NOW).await);
    let (raised, over) = to_tell(&told, &holds);
    if raised.is_empty() && over.is_empty() {
        return;
    }
    let rules = alerts::rules().await;
    let from = alerts::this_node();
    let mut tries = WAITS.len() + 1;
    let mut work: Vec<(&str, &Alert)> = raised.iter().filter_map(|id| Some(("raised", holds.get(id)?))).collect();
    work.extend(over.iter().filter_map(|id| Some(("over", told.get(id)?))));
    for (state, alert) in work {
        let mark = format!("{state}:{}:{}", alert.id, alert.since);
        if mind().lock().unwrap_or_else(|e| e.into_inner()).done.contains(&mark) {
            continue;
        }
        let now = chrono::Utc::now().timestamp();
        let text = match state {
            "raised" => alerts::raised_words(alert),
            _ if rules.iter().any(|r| r.enabled && r.id == alert.rule) => alerts::over_words(alert, now),
            _ => format!("Alert over{}: its rule was removed or switched off.", alerts::on_what(alert)),
        };
        // A machine is named by the event that carries the words; a
        // notice stands alone.
        let text = if alert.kind == "vm" { text.replacen(':', &format!(" on the machine {}:", alert.name), 1) } else { text };
        let went = deliver(&hook, &notice(state, alert, &text, &from, now), tries).await;
        let key = format!("{TOLD}{}", alert.id);
        let written = alerts::keep(&key, if state == "raised" { serde_json::to_value(alert).ok() } else { None }).await;
        {
            let mut m = mind().lock().unwrap_or_else(|e| e.into_inner());
            if !written {
                m.done.insert(mark);
            }
            match (&went, m.failing) {
                (Err(why), false) => {
                    m.failing = true;
                    events::note(Level::Warn, None, format!("The notice of an alert did not reach {}: {why}, tried {tries} times. The alert is in Alerts all the same; notices that fail after this one are not noted until one goes.", host_of(&hook.url)));
                }
                (Ok(_), true) => {
                    m.failing = false;
                    events::note(Level::Info, None, format!("Notices of alerts reach {} again.", host_of(&hook.url)));
                }
                _ => {}
            }
        }
        alerts::keep(LAST, Some(json!({ "at": now, "ok": went.is_ok(), "why": went.as_ref().err(), "state": state, "alert": alert.id, "from": from }))).await;
        // An address that is down is not waited for once per alert.
        if went.is_err() {
            tries = 1;
        }
    }
}

/// Runs for the life of the API.
pub async fn run() {
    tokio::time::sleep(Duration::from_secs(45)).await;
    loop {
        one_telling().await;
        tokio::time::sleep(Duration::from_secs(EVERY)).await;
    }
}

fn refuse(status: StatusCode, why: impl Into<String>) -> Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

const NO_MAJORITY: &str = "it could not be written: the cluster has no majority now";

async fn shown(hook: Option<Hook>) -> Value {
    match hook {
        Some(hook) => json!({
            "set": true,
            "to": host_of(&hook.url),
            "header": hook.header.as_ref().map(|(name, _)| name),
            "enabled": hook.enabled,
            "last": one(LAST).await,
        }),
        None => json!({ "set": false }),
    }
}

/// `GET /api/alerts/notice`: where alerts are told, without the secret.
pub async fn show() -> Json<Value> {
    Json(shown(hook().await).await)
}

/// `PUT /api/alerts/notice`
pub async fn set(Json(asked): Json<Asked>) -> Response {
    let was = hook().await;
    let now = match changed(was.clone(), &asked) {
        Ok(now) => now,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    if was.as_ref() != Some(&now) {
        if !alerts::keep(HOOK, serde_json::to_value(&now).ok()).await {
            return refuse(StatusCode::SERVICE_UNAVAILABLE, NO_MAJORITY);
        }
        let to = host_of(&now.url);
        let text = match &was {
            None => format!("An administrator set where alerts are told: {to}."),
            Some(was) if was.enabled && !now.enabled => format!("An administrator switched off telling alerts to {to}."),
            Some(was) if !was.enabled && now.enabled => format!("An administrator switched on telling alerts to {to}."),
            Some(_) => format!("An administrator changed where alerts are told: {to}."),
        };
        events::note(Level::Info, None, text);
    }
    Json(shown(Some(now)).await).into_response()
}

/// `DELETE /api/alerts/notice`
pub async fn remove() -> Response {
    let Some(was) = hook().await else {
        return refuse(StatusCode::NOT_FOUND, "alerts are told nowhere");
    };
    if !alerts::keep(HOOK, None).await {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, NO_MAJORITY);
    }
    alerts::keep(LAST, None).await;
    events::note(Level::Info, None, format!("An administrator removed where alerts were told: {}.", host_of(&was.url)));
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/alerts/notice/test`: one notice that says it is a test,
/// sent now from the node that is asked, tried once.
pub async fn test() -> Response {
    let Some(hook) = hook().await else {
        return refuse(StatusCode::NOT_FOUND, "alerts are told nowhere: set an address first");
    };
    let now = chrono::Utc::now().timestamp();
    let from = alerts::this_node();
    let said = json!({ "state": "test", "text": format!("A test from Caimanos, sent by {from}: alerts will be told here."), "at": now, "from": from });
    let to = host_of(&hook.url);
    match deliver(&hook, &said, 1).await {
        Ok(code) => Json(json!({ "ok": true, "to": to, "answered": code, "from": from })).into_response(),
        Err(why) => (StatusCode::BAD_GATEWAY, Json(json!({ "error": format!("the test did not reach {to}: {why}"), "to": to, "from": from }))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::Measure;

    fn alert(id: &str, since: i64) -> Alert {
        let (rule, subject) = id.split_once('/').unwrap();
        Alert {
            id: id.into(), rule: rule.into(), kind: "node".into(), subject: subject.into(), name: subject.into(), node: "nodo-1".into(), since,
            measure: Measure::Cpu, above: 90.0, for_secs: 600, level: Level::Warn, value: 97.2, seen_by: None, seen_at: None,
        }
    }

    fn all(of: &[Alert]) -> HashMap<String, Alert> {
        of.iter().map(|a| (a.id.clone(), a.clone())).collect()
    }

    #[test]
    fn what_holds_is_told_once_and_what_ended_is_told_over() {
        let (a, b, c) = (alert("node-cpu/nodo-1", 100), alert("node-cpu/nodo-2", 50), alert("node-memory/nodo-3", 70));
        // Nothing told yet: all that holds, the oldest first.
        assert_eq!(to_tell(&all(&[]), &all(&[a.clone(), b.clone()])), (vec![b.id.clone(), a.id.clone()], vec![]));
        // Told and holding still: nothing, however its value or its mark of seen moved.
        let mut later = a.clone();
        later.value = 99.0;
        later.seen_by = Some("ana".into());
        assert_eq!(to_tell(&all(&[a.clone()]), &all(&[later])), (vec![], vec![]));
        // Told and gone: over. One that came meanwhile: raised.
        assert_eq!(to_tell(&all(&[a.clone(), b.clone()]), &all(&[b.clone(), c.clone()])), (vec![c.id.clone()], vec![a.id.clone()]));
        // Over and raised again between two looks: it is another alert.
        assert_eq!(to_tell(&all(&[a.clone()]), &all(&[alert("node-cpu/nodo-1", 400)])), (vec![a.id.clone()], vec![]));
    }

    #[test]
    fn a_notice_says_it_all_and_how_long_it_lasted() {
        let a = alert("node-cpu/nodo-2", 1000);
        let said = notice("raised", &a, "Alert on nodo-2: processor above 90 % for 10 min, now 97 %.", "nodo-1", 1060);
        assert_eq!(said["state"], "raised");
        assert_eq!(said["level"], "warn");
        assert_eq!(said["measure"], "cpu");
        assert_eq!(said["name"], "nodo-2");
        assert_eq!(said["since"], 1000);
        assert_eq!(said["from"], "nodo-1");
        assert!(said["text"].as_str().unwrap().starts_with("Alert on nodo-2"));
        assert!(said.get("lastedSecs").is_none());
        assert_eq!(notice("over", &a, "x", "nodo-1", 1900)["lastedSecs"], 900);
    }

    #[test]
    fn an_address_is_whole_and_never_given_back() {
        assert_eq!(checked_url(" https://hooks.example.com/services/T0/B0/secret ").ok().as_deref(), Some("https://hooks.example.com/services/T0/B0/secret"));
        assert!(checked_url("http://10.100.0.1:9099/alerts").is_ok());
        for bad in ["hooks.example.com", "ftp://example.com/x", "https://", "file:///etc/passwd", ""] {
            assert!(checked_url(bad).is_err(), "{bad}");
        }
        assert_eq!(host_of("https://hooks.example.com/services/T0/B0/secret?token=abc"), "https://hooks.example.com");
        assert_eq!(host_of("http://user:pass@10.100.0.1:9099/alerts"), "http://10.100.0.1:9099");
    }

    #[test]
    fn a_header_is_a_name_and_a_value() {
        assert_eq!(checked_header("Authorization: Bearer abc:def").ok(), Some(Some(("Authorization".into(), "Bearer abc:def".into()))));
        assert_eq!(checked_header("  ").ok(), Some(None));
        for bad in ["Authorization", "Two words: x", "X-Key:", "Host: other", "Content-Type: text/plain", "X-Key: a\nb"] {
            assert!(checked_header(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_is_not_said_stays() {
        assert!(changed(None, &Asked::default()).is_err());
        let first = changed(None, &Asked { url: Some("http://10.0.0.1/a".into()), header: Some("X-Key: k".into()), enabled: None }).unwrap();
        assert!(first.enabled && first.header.is_some());
        let off = changed(Some(first.clone()), &Asked { enabled: Some(false), ..Default::default() }).unwrap();
        assert_eq!((off.url.as_str(), off.header.clone(), off.enabled), ("http://10.0.0.1/a", first.header.clone(), false));
        let bare = changed(Some(off), &Asked { header: Some(String::new()), ..Default::default() }).unwrap();
        assert!(bare.header.is_none() && !bare.enabled);
    }
}
