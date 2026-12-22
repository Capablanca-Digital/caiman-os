//! Alerts: a rule says what to watch and when it is too much, and an
//! alert is a rule that holds right now for one node or one machine.
//!
//! A rule looks at the whole of the time it names, never at one reading:
//! an alert is raised when the measure has been above the mark for that
//! time (four readings in five at least, and their average), so a burst
//! raises nothing, however high; and it goes away by itself once the
//! average of that same time is back at the mark or under it.
//!
//! Each node judges what it reads itself: its own processor and memory and
//! the processor of the machines that run on it, from the readings
//! `usage_history` already holds in memory. Nothing is read anew for this.
//!
//! Rules and the alerts that hold are kept in the cluster's record, so
//! every node shows the same; a node in no cluster keeps them in a file.
//! A node without a majority cannot write there: it goes on judging, and
//! writes what it holds when it can. Each alert raised and each one over
//! is an event, so what happened stays in the account of `events`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use caiman_cluster::types::Command;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::events::{self, Level};
use crate::vm::state::VmState;

const RULES: &str = "alert/rule/";
const NOW: &str = "alert/now/";
const FILE: &str = "/var/lib/caiman/alerts.json";
/// How often each node judges, in seconds.
const EVERY: u64 = 60;
/// The shortest and the longest time a rule may name, in seconds. The
/// longest is what is held in memory at one reading every 20 s.
const SHORTEST: i64 = 60;
const LONGEST: i64 = 3540;
/// The part of the readings of its time a rule needs before it says
/// anything: a node just started is not judged on its first minute.
const ENOUGH: f64 = 0.8;
const MOST_RULES: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    Cpu,
    Memory,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    /// `nodes`, `vms`, `node:NAME` or `vm:NAME` (a machine's name or id).
    pub on: String,
    pub measure: Measure,
    /// Percent.
    pub above: f64,
    pub for_secs: i64,
    /// `warn` or `error`.
    pub level: Level,
    pub enabled: bool,
    /// One that comes with Caimanos: it can be changed and switched off,
    /// not removed.
    #[serde(default)]
    pub builtin: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Alert {
    /// `<rule>/<subject>`.
    pub id: String,
    pub rule: String,
    /// `node` or `vm`.
    pub kind: String,
    /// The node's name or the machine's id.
    pub subject: String,
    pub name: String,
    /// The node that judges it.
    pub node: String,
    /// Seconds since 1970.
    pub since: i64,
    pub measure: Measure,
    pub above: f64,
    pub for_secs: i64,
    pub level: Level,
    /// The average that raised it, in percent.
    pub value: f64,
}

/// The rules Caimanos comes with.
fn builtin() -> Vec<Rule> {
    let rule = |id: &str, measure, above, for_secs, level| Rule {
        id: id.into(), on: "nodes".into(), measure, above, for_secs, level, enabled: true, builtin: true,
    };
    vec![
        rule("node-cpu", Measure::Cpu, 90.0, 600, Level::Warn),
        rule("node-memory", Measure::Memory, 90.0, 600, Level::Warn),
        rule("node-memory-high", Measure::Memory, 97.0, 300, Level::Error),
    ]
}

/// The built-in rules as they were changed, then the others, by id.
fn merged(stored: Vec<Rule>) -> Vec<Rule> {
    let mut by_id: BTreeMap<String, Rule> = stored.into_iter().map(|r| (r.id.clone(), r)).collect();
    let mut all: Vec<Rule> = builtin()
        .into_iter()
        .map(|b| match by_id.remove(&b.id) {
            Some(changed) => Rule { builtin: true, ..changed },
            None => b,
        })
        .collect();
    all.extend(by_id.into_values().map(|r| Rule { builtin: false, ..r }));
    all
}

fn minutes(secs: i64) -> String {
    if secs % 60 == 0 { format!("{} min", secs / 60) } else { format!("{secs} s") }
}

fn measure_word(measure: Measure) -> &'static str {
    match measure {
        Measure::Cpu => "processor",
        Measure::Memory => "memory",
    }
}

fn on_words(on: &str) -> String {
    match on.split_once(':') {
        Some(("node", name)) => format!("the node {name}"),
        Some(("vm", name)) => format!("the machine {name}"),
        _ if on == "vms" => "every machine".into(),
        _ => "every node".into(),
    }
}

/// A rule as a person says it.
pub fn says(rule: &Rule) -> String {
    format!("{} of {} above {} % for {}", measure_word(rule.measure), on_words(&rule.on), rule.above, minutes(rule.for_secs))
}

fn with_words(rule: &Rule) -> Value {
    let mut v = serde_json::to_value(rule).unwrap_or(Value::Null);
    v["says"] = json!(says(rule));
    v
}

/// What is asked for when a rule is added or changed. In a change, what
/// is left out stays as it was.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    on: Option<String>,
    measure: Option<Measure>,
    above: Option<f64>,
    for_secs: Option<i64>,
    level: Option<Level>,
    enabled: Option<bool>,
}

/// `rule` with what was asked put in, if the result makes sense.
fn checked(mut rule: Rule, asked: &Asked) -> Result<Rule, String> {
    if rule.builtin && (asked.on.as_ref().is_some_and(|on| *on != rule.on) || asked.measure.is_some_and(|m| m != rule.measure)) {
        return Err(format!("{} comes with Caimanos: its mark, its time and its level can be changed and it can be switched off, but not what it watches. Add a rule of your own for that", rule.id));
    }
    if let Some(on) = &asked.on { rule.on = on.trim().to_string(); }
    if let Some(m) = asked.measure { rule.measure = m; }
    if let Some(a) = asked.above { rule.above = a; }
    if let Some(f) = asked.for_secs { rule.for_secs = f; }
    if let Some(l) = asked.level { rule.level = l; }
    if let Some(e) = asked.enabled { rule.enabled = e; }
    let named = |name: &str| !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    let about_a_machine = match rule.on.split_once(':') {
        None if rule.on == "nodes" => false,
        None if rule.on == "vms" => true,
        Some(("node", name)) if named(name) => false,
        Some(("vm", name)) if named(name) => true,
        _ => return Err(format!("\"{}\" is not something to watch: say nodes, vms, node:NAME or vm:NAME", rule.on)),
    };
    if about_a_machine && rule.measure == Measure::Memory {
        return Err("there is no rule on the memory of a machine: what is measured is the memory the node has handed it, not what its system uses, and an idle machine already shows nearly all of it".into());
    }
    if !(rule.above >= 1.0 && rule.above < 100.0) {
        return Err(format!("the mark is a percentage from 1 to 99, and {} is not", rule.above));
    }
    if !(SHORTEST..=LONGEST).contains(&rule.for_secs) {
        return Err(format!("the time is from 1 to {} minutes, and {} s is not", LONGEST / 60, rule.for_secs));
    }
    if rule.level == Level::Info {
        return Err("the level of a rule is warn or error".into());
    }
    Ok(rule)
}

/// Whether a rule is about this node (`machine` nothing) or this machine
/// (its id and its name).
fn applies(rule: &Rule, node: &str, machine: Option<(&str, &str)>) -> bool {
    match (rule.on.split_once(':'), machine) {
        (None, None) => rule.on == "nodes",
        (None, Some(_)) => rule.on == "vms",
        (Some(("node", name)), None) => name == node,
        (Some(("vm", name)), Some((id, called))) => name == id || name == called,
        _ => false,
    }
}

#[derive(Debug, PartialEq)]
enum Verdict {
    /// Not enough readings to say.
    Unknown,
    /// Above the mark for the whole time, or nearly.
    Over(f64),
    /// The average of the time is at the mark or under it.
    Under(f64),
    /// The average is above the mark and it has not been so for the whole
    /// time: an alert is not raised, and one that holds goes on.
    Between,
}

/// The average of the readings of a rule's time against its mark.
fn judge(readings: &[Option<f64>], above: f64) -> Verdict {
    let there: Vec<f64> = readings.iter().flatten().copied().collect();
    if readings.is_empty() || (there.len() as f64) < readings.len() as f64 * ENOUGH {
        return Verdict::Unknown;
    }
    let mean = there.iter().sum::<f64>() / there.len() as f64;
    // The average alone would let half the time at full load pass for the
    // whole of it: nearly every reading has to be above the mark as well.
    let high = there.iter().filter(|v| **v > above).count() as f64;
    if mean <= above {
        Verdict::Under(mean)
    } else if high >= readings.len() as f64 * ENOUGH {
        Verdict::Over(mean)
    } else {
        Verdict::Between
    }
}

fn file() -> std::path::PathBuf {
    std::env::var_os("CAIMAN_ALERTS_FILE").map(Into::into).unwrap_or_else(|| FILE.into())
}

fn read_file() -> BTreeMap<String, Value> {
    std::fs::read_to_string(file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_file(all: &BTreeMap<String, Value>) -> bool {
    let (path, text) = (file(), serde_json::to_string(all).unwrap_or_default());
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, text).is_ok() && std::fs::rename(tmp, path).is_ok()
}

/// What is kept under `prefix`: in the cluster's record, or in this
/// node's file when it is in no cluster.
async fn kept(prefix: &str) -> Vec<(String, Value)> {
    match crate::cluster::current().await {
        Some(cluster) => cluster.list(prefix).await,
        None => read_file().into_iter().filter(|(k, _)| k.starts_with(prefix)).collect(),
    }
}

/// Keep `value` under `key`, or with nothing take the key away. False
/// when it could not be written: there is no majority, or the disk said no.
async fn keep(key: &str, value: Option<Value>) -> bool {
    match crate::cluster::current().await {
        Some(cluster) => {
            let command = match value {
                Some(value) => Command::Put { key: key.to_string(), value },
                None => Command::Delete { key: key.to_string() },
            };
            cluster.status().has_quorum && cluster.write(command).await.is_ok()
        }
        None => {
            let mut all = read_file();
            match value {
                Some(value) => { all.insert(key.to_string(), value); }
                None => { all.remove(key); }
            }
            write_file(&all)
        }
    }
}

async fn rules() -> Vec<Rule> {
    merged(kept(RULES).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect())
}

/// What this node holds between one judging and the next.
#[derive(Default)]
struct Held {
    /// The alerts this node judges and that hold, by key.
    alerts: HashMap<String, Alert>,
    /// When each was last judged: one whose machine is no longer read
    /// here is let go after a while, not at once, so that the node the
    /// machine moved to can take it over.
    judged: HashMap<String, i64>,
    /// Keys to take out of the record, not yet taken out.
    over: HashSet<String>,
}

fn held() -> &'static Mutex<Held> {
    static HELD: OnceLock<Mutex<Held>> = OnceLock::new();
    HELD.get_or_init(Default::default)
}

fn this_node() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "node".into())
}

fn raised_words(alert: &Alert) -> String {
    let what = format!("{} above {} % for {}, now {:.0} %", measure_word(alert.measure), alert.above, minutes(alert.for_secs), alert.value);
    if alert.kind == "vm" { format!("Alert: {what}.") } else { format!("Alert on {}: {what}.", alert.name) }
}

fn over_words(alert: &Alert, now: i64) -> String {
    let lasted = minutes(((now - alert.since).max(60) / 60) * 60);
    let what = format!("{} back under {} %, after {lasted}", measure_word(alert.measure), alert.above);
    if alert.kind == "vm" { format!("Alert over: {what}.") } else { format!("Alert over on {}: {what}.", alert.name) }
}

/// One thing this node reads: itself or a machine, with its readings of
/// the last hour as (processor %, memory %).
struct Read {
    kind: &'static str,
    subject: String,
    name: String,
}

/// The readings of a measure of one thing read, over a time in seconds.
type Readings<'a> = &'a dyn Fn(&Read, Measure, i64) -> Vec<Option<f64>>;
/// Something to note as an event: its level, the machine it is about, the words.
type Said = (Level, Option<(String, String)>, String);

/// What one judging changes. Pure, so it can be tried without a node.
/// `readings` gives, for a subject and a time, the measure's readings.
fn judging(
    h: &mut Held,
    rules: &[Rule],
    recorded: &HashMap<String, Alert>,
    read: &[Read],
    node: &str,
    now: i64,
    readings: Readings,
) -> Vec<Said> {
    let mut said = Vec::new();
    let mut looked = HashSet::new();
    for one in read {
        let machine = (one.kind == "vm").then_some((one.subject.as_str(), one.name.as_str()));
        for rule in rules.iter().filter(|r| r.enabled && applies(r, node, machine)) {
            let key = format!("{NOW}{}/{}", rule.id, one.subject);
            looked.insert(key.clone());
            h.judged.insert(key.clone(), now);
            // One another node raised, for a machine that runs here now,
            // goes on as it was.
            if !h.alerts.contains_key(&key) && !h.over.contains(&key) {
                if let Some(theirs) = recorded.get(&key) {
                    h.alerts.insert(key.clone(), Alert { node: node.to_string(), name: one.name.clone(), ..theirs.clone() });
                }
            }
            let about = machine.map(|(id, name)| (id.to_string(), name.to_string()));
            match (judge(&readings(one, rule.measure, rule.for_secs), rule.above), h.alerts.contains_key(&key)) {
                (Verdict::Over(mean), false) => {
                    let alert = Alert {
                        id: format!("{}/{}", rule.id, one.subject),
                        rule: rule.id.clone(),
                        kind: one.kind.into(),
                        subject: one.subject.clone(),
                        name: one.name.clone(),
                        node: node.to_string(),
                        since: now,
                        measure: rule.measure,
                        above: rule.above,
                        for_secs: rule.for_secs,
                        level: rule.level,
                        value: (mean * 10.0).round() / 10.0,
                    };
                    said.push((rule.level, about, raised_words(&alert)));
                    h.over.remove(&key);
                    h.alerts.insert(key, alert);
                }
                (Verdict::Under(_), true) => {
                    if let Some(alert) = h.alerts.remove(&key) {
                        said.push((Level::Info, about, over_words(&alert, now)));
                    }
                    h.over.insert(key);
                }
                _ => {}
            }
        }
    }
    // What was held and is not looked at any more: its rule is gone or
    // switched off, or its machine is not read here.
    let known: HashSet<&str> = rules.iter().filter(|r| r.enabled).map(|r| r.id.as_str()).collect();
    let stale: Vec<String> = h.alerts.iter()
        .filter(|(key, alert)| !looked.contains(*key) && (!known.contains(alert.rule.as_str()) || now - h.judged.get(*key).copied().unwrap_or(0) > alert.for_secs + 120))
        .map(|(key, _)| key.clone())
        .collect();
    for key in stale {
        h.alerts.remove(&key);
        h.over.insert(key);
    }
    h.judged.retain(|key, _| h.alerts.contains_key(key));
    said
}

/// A machine was deleted: its alerts go with it, and nothing is said.
pub fn forget(id: &str) {
    let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
    let gone: Vec<String> = h.alerts.iter().filter(|(_, a)| a.kind == "vm" && a.subject == id).map(|(k, _)| k.clone()).collect();
    for key in gone {
        h.alerts.remove(&key);
        h.over.insert(key);
    }
}

async fn one_judging() {
    let now = chrono::Utc::now().timestamp();
    let node = this_node();
    let rules = rules().await;
    let recorded: HashMap<String, Alert> = kept(NOW).await.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_value(v).ok()?))).collect();
    let total = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| crate::usage_history::node_memory(&m)).map(|(total, _)| total as f64);
    let mut read = vec![Read { kind: "node", subject: node.clone(), name: node.clone() }];
    for id in crate::usage_history::machines_read(now) {
        let name = VmState::load(&id).map(|s| s.name).unwrap_or_else(|_| id.clone());
        read.push(Read { kind: "vm", subject: id, name });
    }
    let readings = |one: &Read, measure: Measure, secs: i64| -> Vec<Option<f64>> {
        let machine = (one.kind == "vm").then_some(one.subject.as_str());
        crate::usage_history::lately(machine, secs, now)
            .into_iter()
            .map(|p| p.and_then(|(cpu, mem)| match measure {
                Measure::Cpu => Some(cpu),
                Measure::Memory => total.filter(|t| *t > 0.0).map(|t| mem / t * 100.0),
            }))
            .collect()
    };
    let (said, mine, over) = {
        let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
        let said = judging(&mut h, &rules, &recorded, &read, &node, now, &readings);
        // Only what was judged just now is written: one held for a machine
        // that left is the other node's to write.
        let mine: HashMap<String, Alert> = h.alerts.iter().filter(|(key, _)| h.judged.get(*key) == Some(&now)).map(|(k, a)| (k.clone(), a.clone())).collect();
        (said, mine, h.over.clone())
    };
    for (level, about, text) in said {
        events::note(level, about.as_ref().map(|(id, name)| (id.as_str(), name.as_str())), text);
    }
    // The record is brought to what this node holds. What could not be
    // written stays to be written at the next judging.
    for (key, alert) in &mine {
        if recorded.get(key) != Some(alert) {
            keep(key, serde_json::to_value(alert).ok()).await;
        }
    }
    for key in over {
        let theirs = recorded.get(&key).is_some_and(|a| a.node != node);
        if theirs || !recorded.contains_key(&key) || keep(&key, None).await {
            held().lock().unwrap_or_else(|e| e.into_inner()).over.remove(&key);
        }
    }
    // What the record says this node holds and it does not: left by an
    // API that was restarted while its rule was taken away.
    for (key, alert) in &recorded {
        let rule_there = rules.iter().any(|r| r.enabled && r.id == alert.rule);
        if alert.node == node && !mine.contains_key(key) && !rule_there {
            keep(key, None).await;
        }
    }
}

/// Runs for the life of the API.
pub async fn run() {
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        one_judging().await;
        tokio::time::sleep(Duration::from_secs(EVERY)).await;
    }
}

fn refuse(status: StatusCode, why: impl Into<String>) -> Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

const NO_MAJORITY: &str = "it could not be written: the cluster has no majority now, and the rules are the same on every node";

/// `GET /api/alerts`: the alerts that hold now, the gravest first.
pub async fn list() -> Json<Value> {
    let mut all: BTreeMap<String, Alert> = kept(NOW).await.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_value(v).ok()?))).collect();
    // What this node holds and has not written yet is true all the same.
    // One held for a machine that left is no longer this node's to tell.
    let now = chrono::Utc::now().timestamp();
    let (mine, over) = {
        let h = held().lock().unwrap_or_else(|e| e.into_inner());
        let fresh: HashMap<String, Alert> = h.alerts.iter().filter(|(key, _)| now - h.judged.get(*key).copied().unwrap_or(0) < 2 * EVERY as i64 + 30).map(|(k, a)| (k.clone(), a.clone())).collect();
        (fresh, h.over.clone())
    };
    let unwritten = mine.keys().filter(|k| !all.contains_key(*k)).count() + over.iter().filter(|k| all.get(*k).is_some_and(|a| a.node == this_node())).count();
    for (key, alert) in mine {
        all.entry(key).or_insert(alert);
    }
    let node = this_node();
    all.retain(|key, alert| !(over.contains(key) && alert.node == node));
    let mut alerts: Vec<Alert> = all.into_values().collect();
    alerts.sort_by(|a, b| (b.level == Level::Error).cmp(&(a.level == Level::Error)).then(a.since.cmp(&b.since)));
    let rules = rules().await;
    let shown: Vec<Value> = alerts.iter().map(|a| {
        let mut v = serde_json::to_value(a).unwrap_or(Value::Null);
        v["says"] = json!(format!("{} above {} % for {}", measure_word(a.measure), a.above, minutes(a.for_secs)));
        v
    }).collect();
    Json(json!({ "alerts": shown, "unwritten": unwritten, "rules": rules.len(), "rulesOn": rules.iter().filter(|r| r.enabled).count() }))
}

/// `GET /api/alerts/rules`
pub async fn list_rules() -> Json<Value> {
    Json(json!({ "rules": rules().await.iter().map(with_words).collect::<Vec<_>>() }))
}

/// `POST /api/alerts/rules`
pub async fn add_rule(Json(asked): Json<Asked>) -> Response {
    let (Some(_), Some(measure), Some(above)) = (&asked.on, asked.measure, asked.above) else {
        return refuse(StatusCode::BAD_REQUEST, "a rule says what it is on (nodes, vms, node:NAME or vm:NAME), its measure (cpu or memory) and its mark (above, in percent)");
    };
    let all = rules().await;
    if all.len() >= MOST_RULES {
        return refuse(StatusCode::CONFLICT, format!("there are {MOST_RULES} rules, the most there can be"));
    }
    let new = Rule {
        id: format!("a-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
        on: String::new(), measure, above, for_secs: 600, level: Level::Warn, enabled: true, builtin: false,
    };
    let rule = match checked(new, &asked) {
        Ok(rule) => rule,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    if let Some(same) = all.iter().find(|r| r.on == rule.on && r.measure == rule.measure && r.above == rule.above && r.for_secs == rule.for_secs) {
        return refuse(StatusCode::CONFLICT, format!("the rule {} already says that", same.id));
    }
    if !keep(&format!("{RULES}{}", rule.id), serde_json::to_value(&rule).ok()).await {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, NO_MAJORITY);
    }
    events::note(Level::Info, None, format!("An administrator added the alert rule {}: {}.", rule.id, says(&rule)));
    (StatusCode::CREATED, Json(with_words(&rule))).into_response()
}

/// `PUT /api/alerts/rules/:id`
pub async fn change_rule(Path(id): Path<String>, Json(asked): Json<Asked>) -> Response {
    let Some(was) = rules().await.into_iter().find(|r| r.id == id) else {
        return refuse(StatusCode::NOT_FOUND, format!("there is no alert rule {id}"));
    };
    let rule = match checked(was.clone(), &asked) {
        Ok(rule) => rule,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    if rule == was {
        return Json(with_words(&rule)).into_response();
    }
    if !keep(&format!("{RULES}{id}"), serde_json::to_value(&rule).ok()).await {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, NO_MAJORITY);
    }
    let how = match (was.enabled, rule.enabled) {
        (true, false) => "switched off".to_string(),
        (false, true) => format!("switched on: {}", says(&rule)),
        _ => format!("{}, level {}", says(&rule), if rule.level == Level::Error { "error" } else { "warn" }),
    };
    events::note(Level::Info, None, format!("An administrator changed the alert rule {id}: now {how}."));
    Json(with_words(&rule)).into_response()
}

/// `DELETE /api/alerts/rules/:id`
pub async fn remove_rule(Path(id): Path<String>) -> Response {
    let Some(rule) = rules().await.into_iter().find(|r| r.id == id) else {
        return refuse(StatusCode::NOT_FOUND, format!("there is no alert rule {id}"));
    };
    if rule.builtin {
        return refuse(StatusCode::CONFLICT, format!("{id} comes with Caimanos: it can be switched off, not removed"));
    }
    if !keep(&format!("{RULES}{id}"), None).await {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, NO_MAJORITY);
    }
    events::note(Level::Info, None, format!("An administrator removed the alert rule {id}: {}.", says(&rule)));
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, on: &str, measure: Measure, above: f64, for_secs: i64) -> Rule {
        Rule { id: id.into(), on: on.into(), measure, above, for_secs, level: Level::Warn, enabled: true, builtin: false }
    }

    fn node() -> Vec<Read> {
        vec![Read { kind: "node", subject: "n1".into(), name: "n1".into() }]
    }

    #[test]
    fn the_average_is_what_counts_and_too_few_readings_say_nothing() {
        assert_eq!(judge(&[Some(91.0), Some(100.0), Some(94.0)], 90.0), Verdict::Over(95.0));
        // Half the time at full load is an average above the mark, and is
        // not the whole time above it: seen in the lab, at 79 s of 120.
        assert_eq!(judge(&[Some(1.0), Some(1.0), Some(1.0), Some(100.0), Some(100.0), Some(100.0)], 50.0), Verdict::Between);
        // One dip in five is let pass.
        assert_eq!(judge(&[Some(100.0), Some(100.0), Some(60.0), Some(100.0), Some(100.0)], 90.0), Verdict::Over(92.0));
        assert_eq!(judge(&[Some(100.0), Some(60.0), Some(60.0), Some(100.0), Some(100.0)], 80.0), Verdict::Between);
        // One burst in a quiet time raises nothing.
        let mut quiet = vec![Some(10.0); 29];
        quiet.push(Some(100.0));
        assert_eq!(judge(&quiet, 90.0), Verdict::Under(13.0));
        assert_eq!(judge(&[Some(90.0), Some(90.0)], 90.0), Verdict::Under(90.0));
        // Fewer than four in five of the readings: not judged.
        assert_eq!(judge(&[Some(99.0), None, None, Some(99.0), Some(99.0)], 90.0), Verdict::Unknown);
        assert_eq!(judge(&[Some(99.0), Some(99.0), None, Some(99.0), Some(99.0)], 90.0), Verdict::Over(99.0));
        assert_eq!(judge(&[], 90.0), Verdict::Unknown);
    }

    #[test]
    fn a_rule_is_about_what_it_names() {
        let (nodes, vms) = (rule("a", "nodes", Measure::Cpu, 90.0, 600), rule("b", "vms", Measure::Cpu, 90.0, 600));
        let (one_node, one_vm) = (rule("c", "node:n2", Measure::Cpu, 90.0, 600), rule("d", "vm:web-1", Measure::Cpu, 90.0, 600));
        assert!(applies(&nodes, "n1", None) && !applies(&nodes, "n1", Some(("vm-1", "web-1"))));
        assert!(applies(&vms, "n1", Some(("vm-1", "web-1"))) && !applies(&vms, "n1", None));
        assert!(applies(&one_node, "n2", None) && !applies(&one_node, "n1", None));
        assert!(applies(&one_vm, "n1", Some(("vm-1", "web-1"))) && !applies(&one_vm, "n1", Some(("vm-2", "db"))));
        assert!(applies(&rule("e", "vm:vm-2", Measure::Cpu, 90.0, 600), "n1", Some(("vm-2", "db"))));
    }

    #[test]
    fn what_is_asked_is_checked() {
        let base = || rule("a-1", "nodes", Measure::Cpu, 90.0, 600);
        let ask = |text: &str| serde_json::from_str::<Asked>(text).unwrap();
        assert_eq!(checked(base(), &ask(r#"{"above":85,"forSecs":900,"level":"error"}"#)).unwrap().above, 85.0);
        assert!(checked(base(), &ask(r#"{"above":100}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"above":0}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"forSecs":30}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"forSecs":7200}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"level":"info"}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"on":"everything"}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"on":"vm:a b"}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"on":"node:nodo-2","measure":"memory"}"#)).is_ok());
        // The memory of a machine is not something to put a rule on.
        assert!(checked(base(), &ask(r#"{"on":"vms","measure":"memory"}"#)).unwrap_err().contains("memory of a machine"));
        assert!(checked(base(), &ask(r#"{"on":"vm:web-1"}"#)).is_ok());
        // One that comes with Caimanos keeps what it watches.
        let own = builtin().remove(0);
        assert!(checked(own.clone(), &ask(r#"{"on":"vms"}"#)).is_err());
        assert!(checked(own.clone(), &ask(r#"{"measure":"memory"}"#)).is_err());
        let off = checked(own, &ask(r#"{"enabled":false,"above":80}"#)).unwrap();
        assert!(!off.enabled && off.above == 80.0 && off.builtin);
    }

    #[test]
    fn the_built_in_rules_are_always_there_as_they_were_changed() {
        let mut changed = builtin().remove(1);
        changed.above = 80.0;
        changed.enabled = false;
        let all = merged(vec![rule("a-9", "vms", Measure::Cpu, 95.0, 1800), changed]);
        let ids: Vec<&str> = all.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["node-cpu", "node-memory", "node-memory-high", "a-9"]);
        assert!(all[1].builtin && !all[1].enabled && all[1].above == 80.0);
        assert!(all[0].enabled && !all[3].builtin);
        assert_eq!(says(&all[0]), "processor of every node above 90 % for 10 min");
        assert_eq!(says(&all[3]), "processor of every machine above 95 % for 30 min");
    }

    #[test]
    fn an_alert_is_raised_once_and_goes_when_the_average_is_back() {
        let rules = vec![rule("r", "nodes", Measure::Cpu, 90.0, 600)];
        let mut h = Held::default();
        let none = HashMap::new();
        let high = |_: &Read, _: Measure, _: i64| vec![Some(95.0); 30];
        let low = |_: &Read, _: Measure, _: i64| vec![Some(40.0); 30];
        let few = |_: &Read, _: Measure, _: i64| vec![None; 30];
        let said = judging(&mut h, &rules, &none, &node(), "n1", 1000, &high);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, Level::Warn);
        assert_eq!(said[0].2, "Alert on n1: processor above 90 % for 10 min, now 95 %.");
        assert_eq!(h.alerts["alert/now/r/n1"].since, 1000);
        // Still high: nothing more is said, and it is the same alert.
        assert!(judging(&mut h, &rules, &none, &node(), "n1", 1060, &high).is_empty());
        // No readings: it stays as it is.
        assert!(judging(&mut h, &rules, &none, &node(), "n1", 1120, &few).is_empty());
        assert_eq!(h.alerts["alert/now/r/n1"].since, 1000);
        let said = judging(&mut h, &rules, &none, &node(), "n1", 1900, &low);
        assert_eq!(said, vec![(Level::Info, None, "Alert over on n1: processor back under 90 %, after 15 min.".to_string())]);
        assert!(h.alerts.is_empty() && h.over.contains("alert/now/r/n1"));
        // Low and not raised: nothing.
        assert!(judging(&mut h, &rules, &none, &node(), "n1", 1960, &low).is_empty());
    }

    #[test]
    fn a_machine_s_alert_names_it_and_follows_it_to_another_node() {
        let rules = vec![rule("r", "vms", Measure::Cpu, 90.0, 600)];
        let vm = || vec![Read { kind: "node", subject: "n1".into(), name: "n1".into() }, Read { kind: "vm", subject: "vm-1".into(), name: "web-1".into() }];
        let high = |_: &Read, _: Measure, _: i64| vec![Some(99.0); 30];
        let few = |_: &Read, _: Measure, _: i64| vec![None; 30];
        let mut first = Held::default();
        let said = judging(&mut first, &rules, &HashMap::new(), &vm(), "n1", 1000, &high);
        assert_eq!(said, vec![(Level::Warn, Some(("vm-1".to_string(), "web-1".to_string())), "Alert: processor above 90 % for 10 min, now 99 %.".to_string())]);
        // The machine moves: the other node has few readings of it yet,
        // takes the alert as it stands and says nothing.
        let recorded: HashMap<String, Alert> = first.alerts.clone();
        let mut second = Held::default();
        let there = vec![Read { kind: "vm", subject: "vm-1".into(), name: "web-1".into() }];
        assert!(judging(&mut second, &rules, &recorded, &there, "n2", 1100, &few).is_empty());
        let taken = &second.alerts["alert/now/r/vm-1"];
        assert_eq!((taken.node.as_str(), taken.since), ("n2", 1000));
        // The first node no longer reads it: it holds on for a while, so
        // as not to take the alert away under the other, then lets go.
        let only_node = node();
        assert!(judging(&mut first, &rules, &recorded, &only_node, "n1", 1100, &high).is_empty());
        assert!(first.alerts.contains_key("alert/now/r/vm-1"));
        assert!(judging(&mut first, &rules, &recorded, &only_node, "n1", 1000 + 600 + 121, &high).is_empty());
        assert!(first.alerts.is_empty());
    }

    #[test]
    fn a_rule_switched_off_or_removed_takes_its_alerts_with_it_in_silence() {
        let mut rules = vec![rule("r", "nodes", Measure::Cpu, 90.0, 600)];
        let high = |_: &Read, _: Measure, _: i64| vec![Some(95.0); 30];
        let mut h = Held::default();
        judging(&mut h, &rules, &HashMap::new(), &node(), "n1", 1000, &high);
        rules[0].enabled = false;
        assert!(judging(&mut h, &rules, &HashMap::new(), &node(), "n1", 1060, &high).is_empty());
        assert!(h.alerts.is_empty() && h.over.contains("alert/now/r/n1"));
        // Switched on again: it is raised anew.
        rules[0].enabled = true;
        assert_eq!(judging(&mut h, &rules, &HashMap::new(), &node(), "n1", 1120, &high).len(), 1);
        assert!(!h.over.contains("alert/now/r/n1"));
        assert!(judging(&mut h, &[], &HashMap::new(), &node(), "n1", 1180, &high).is_empty());
        assert!(h.alerts.is_empty());
    }

    #[test]
    fn an_alert_already_over_here_is_not_taken_back_from_the_record() {
        let rules = vec![rule("r", "nodes", Measure::Cpu, 90.0, 600)];
        let high = |_: &Read, _: Measure, _: i64| vec![Some(95.0); 30];
        let low = |_: &Read, _: Measure, _: i64| vec![Some(40.0); 30];
        let mut h = Held::default();
        judging(&mut h, &rules, &HashMap::new(), &node(), "n1", 1000, &high);
        let recorded = h.alerts.clone();
        judging(&mut h, &rules, &recorded, &node(), "n1", 1060, &low);
        // The record could not be written and still has it.
        assert!(judging(&mut h, &rules, &recorded, &node(), "n1", 1120, &low).is_empty());
        assert!(h.alerts.is_empty());
    }
}
