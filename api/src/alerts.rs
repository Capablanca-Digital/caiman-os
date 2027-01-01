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
pub(crate) const NOW: &str = "alert/now/";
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
    /// A node that does not answer the leader.
    Silent,
    /// A node that a network of the site does not reach: it hears none
    /// of the other nodes in it, and they hear each other.
    Network,
    /// The part of a store that is used.
    Space,
    /// For how many days a machine that a plan of backups covers has had
    /// no backup.
    Backup,
    /// For how many days a machine has had no backup in the second store
    /// of a plan that covers it and has one.
    #[serde(rename = "backup-away")]
    BackupAway,
    /// The memory a node's machines were given, in hundredths of what
    /// the cluster's limit lets it give them (see `placement`). Over a
    /// hundred: the node is past the limit.
    Given,
    /// How many seconds a node's clock is from the leader's.
    Clock,
    /// A node whose system says its clock is not kept by the network
    /// (NTP): each node says it of itself.
    Unsynced,
}

impl Measure {
    /// Whether it is the leader that judges it, for the whole cluster:
    /// what a node cannot say of itself, and what belongs to no one node.
    fn the_leader_s(self) -> bool {
        matches!(self, Measure::Silent | Measure::Network | Measure::Space | Measure::Backup | Measure::BackupAway | Measure::Given | Measure::Clock)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    /// `nodes`, `vms`, `stores`, `node:NAME`, `vm:NAME` (a machine's name
    /// or id) or `store:NAME`.
    pub on: String,
    pub measure: Measure,
    /// Percent. Nothing for a node that is silent.
    pub above: f64,
    /// Nothing for the space of a store, which is judged as it is read.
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
    /// `node`, `vm` or `store`.
    pub kind: String,
    /// The node's name, or the id of the machine or of the store.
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
    /// The average that raised it, in percent; for a silent node, the
    /// seconds it had been silent.
    pub value: f64,
    /// Who marked it as seen, and when: it holds all the same, and no
    /// longer counts as waiting for someone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<i64>,
}

/// The rules Caimanos comes with.
fn builtin() -> Vec<Rule> {
    let rule = |id: &str, on: &str, measure, above, for_secs, level| Rule {
        id: id.into(), on: on.into(), measure, above, for_secs, level, enabled: true, builtin: true,
    };
    vec![
        rule("node-cpu", "nodes", Measure::Cpu, 90.0, 600, Level::Warn),
        rule("node-memory", "nodes", Measure::Memory, 90.0, 600, Level::Warn),
        rule("node-memory-high", "nodes", Measure::Memory, 97.0, 300, Level::Error),
        rule("node-silent", "nodes", Measure::Silent, 0.0, 120, Level::Error),
        rule("node-network", "nodes", Measure::Network, 0.0, 180, Level::Error),
        rule("node-over-limit", "nodes", Measure::Given, 100.0, 0, Level::Warn),
        rule("node-clock", "nodes", Measure::Clock, 1.0, 120, Level::Warn),
        rule("node-clock-high", "nodes", Measure::Clock, 2.0, 120, Level::Error),
        rule("node-clock-unsynced", "nodes", Measure::Unsynced, 0.0, 600, Level::Warn),
        rule("store-space", "stores", Measure::Space, 85.0, 0, Level::Warn),
        rule("store-space-high", "stores", Measure::Space, 95.0, 0, Level::Error),
        rule("vm-backup", "vms", Measure::Backup, 2.0, 0, Level::Warn),
        rule("vm-backup-away", "vms", Measure::BackupAway, 2.0, 0, Level::Warn),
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
        Measure::Silent => "silence",
        Measure::Network => "network",
        Measure::Space => "space",
        Measure::Backup => "backup",
        Measure::BackupAway => "backup-away",
        Measure::Given => "given",
        Measure::Clock => "clock",
        Measure::Unsynced => "unsynced",
    }
}

fn on_words(on: &str) -> String {
    match on.split_once(':') {
        Some(("node", name)) => format!("the node {name}"),
        Some(("vm", name)) => format!("the machine {name}"),
        Some(("store", name)) => format!("the store {name}"),
        _ if on == "vms" => "every machine".into(),
        _ if on == "stores" => "every store".into(),
        _ => "every node".into(),
    }
}

fn days(many: f64) -> String {
    if many == 1.0 { "1 day".into() } else { format!("{many} days") }
}

/// What holds, without what it is about: "processor above 90 % for 10 min".
fn what_words(measure: Measure, above: f64, for_secs: i64) -> String {
    match measure {
        Measure::Silent => format!("not answering for {}", minutes(for_secs)),
        Measure::Network => format!("not reached by a network of the site for {}", minutes(for_secs)),
        Measure::Space => format!("more than {above} % used"),
        Measure::Backup => format!("no backup for more than {}", days(above)),
        Measure::BackupAway => format!("no backup in the second store for more than {}", days(above)),
        Measure::Given => "more memory given to its machines than the cluster's limit allows".to_string(),
        Measure::Clock => format!("clock more than {above} s from the leader's for {}", minutes(for_secs)),
        Measure::Unsynced => format!("clock not kept by the network (NTP) for {}", minutes(for_secs)),
        _ => format!("{} above {above} % for {}", measure_word(measure), minutes(for_secs)),
    }
}

/// A rule as a person says it.
pub fn says(rule: &Rule) -> String {
    match rule.measure {
        Measure::Silent => format!("{} not answering for {}", on_words(&rule.on), minutes(rule.for_secs)),
        Measure::Network => format!("{} not reached by a network of the site for {}", on_words(&rule.on), minutes(rule.for_secs)),
        Measure::Space => format!("{} more than {} % used", on_words(&rule.on), rule.above),
        Measure::Backup => format!("{} that a plan covers, without a backup for more than {}", on_words(&rule.on), days(rule.above)),
        Measure::BackupAway => format!("{} that a plan with a second store covers, without a backup there for more than {}", on_words(&rule.on), days(rule.above)),
        Measure::Given => format!("{} whose machines were given more memory than the cluster's limit allows", on_words(&rule.on)),
        Measure::Clock => format!("clock of {} more than {} s from the leader's for {}", on_words(&rule.on), rule.above, minutes(rule.for_secs)),
        Measure::Unsynced => format!("clock of {} not kept by the network (NTP) for {}", on_words(&rule.on), minutes(rule.for_secs)),
        _ => format!("{} of {} above {} % for {}", measure_word(rule.measure), on_words(&rule.on), rule.above, minutes(rule.for_secs)),
    }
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
    let kind = match rule.on.split_once(':') {
        None if ["nodes", "vms", "stores"].contains(&rule.on.as_str()) => rule.on.trim_end_matches('s'),
        Some((kind @ ("node" | "vm" | "store"), name)) if named(name) => kind,
        _ => return Err(format!("\"{}\" is not something to watch: say nodes, vms, stores, node:NAME, vm:NAME or store:NAME", rule.on)),
    };
    match (rule.measure, kind) {
        (Measure::Cpu, "node" | "vm") | (Measure::Memory | Measure::Silent | Measure::Network | Measure::Given | Measure::Clock | Measure::Unsynced, "node") | (Measure::Space, "store") | (Measure::Backup | Measure::BackupAway, "vm") => {}
        (Measure::Backup | Measure::BackupAway, _) => return Err("backup and backup-away are measures of a machine: say vms or vm:NAME".into()),
        (Measure::Memory, "vm") => return Err("there is no rule on the memory of a machine: what is measured is the memory the node has handed it, not what its system uses, and an idle machine already shows nearly all of it".into()),
        (Measure::Space, _) => return Err("space is the measure of a store: say stores or store:NAME".into()),
        (Measure::Silent, _) => return Err("silent is the measure of a node: say nodes or node:NAME".into()),
        (Measure::Network, _) => return Err("network is the measure of a node: say nodes or node:NAME".into()),
        (Measure::Given, _) => return Err("given is the measure of a node: say nodes or node:NAME".into()),
        (Measure::Clock | Measure::Unsynced, _) => return Err("clock and unsynced are measures of a node: say nodes or node:NAME".into()),
        (_, _) => return Err(format!("a store has one measure, space: {} is of nodes{}", measure_word(rule.measure), if rule.measure == Measure::Cpu { " and machines" } else { "" })),
    }
    if matches!(rule.measure, Measure::Silent | Measure::Network | Measure::Unsynced) {
        rule.above = 0.0;
    } else if rule.measure == Measure::Given {
        // The mark is the limit itself, which `caimanos drs set` moves.
        rule.above = 100.0;
    } else if rule.measure == Measure::Clock {
        if !(rule.above >= 0.1 && rule.above <= 3600.0) {
            return Err(format!("the mark of a rule on clocks is in seconds, from 0.1 to 3600, and {} is not", rule.above));
        }
    } else if matches!(rule.measure, Measure::Backup | Measure::BackupAway) {
        if !(rule.above >= 1.0 && rule.above <= 365.0 && rule.above.fract() == 0.0) {
            return Err(format!("the mark of a rule on backups is a whole number of days from 1 to 365, and {} is not", rule.above));
        }
    } else if !(rule.above >= 1.0 && rule.above < 100.0) {
        return Err(format!("the mark is a percentage from 1 to 99, and {} is not", rule.above));
    }
    if matches!(rule.measure, Measure::Space | Measure::Backup | Measure::BackupAway | Measure::Given) {
        // Judged as it is read: how full a store is does not come in bursts.
        rule.for_secs = 0;
    } else if !(SHORTEST..=LONGEST).contains(&rule.for_secs) {
        return Err(format!("the time is from 1 to {} minutes, and {} s is not", LONGEST / 60, rule.for_secs));
    }
    if rule.level == Level::Info {
        return Err("the level of a rule is warn or error".into());
    }
    Ok(rule)
}

/// Whether a rule is about something read: a node, a machine or a store,
/// by its id and its name, judged here or by the leader.
fn applies(rule: &Rule, one: &Read) -> bool {
    if rule.measure.the_leader_s() != one.by_the_leader {
        return false;
    }
    match rule.on.split_once(':') {
        None => rule.on.trim_end_matches('s') == one.kind,
        Some((kind, name)) => kind == one.kind && (name == one.subject || name == one.name),
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Verdict {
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
pub(crate) async fn kept(prefix: &str) -> Vec<(String, Value)> {
    match crate::cluster::current().await {
        Some(cluster) => cluster.list(prefix).await,
        None => read_file().into_iter().filter(|(k, _)| k.starts_with(prefix)).collect(),
    }
}

/// Keep `value` under `key`, or with nothing take the key away. False
/// when it could not be written: there is no majority, or the disk said no.
pub(crate) async fn keep(key: &str, value: Option<Value>) -> bool {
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

pub(crate) async fn rules() -> Vec<Rule> {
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

pub(crate) fn this_node() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "node".into())
}

/// "on nodo-2", "on the store shared"; nothing for a machine, which the
/// event names by itself.
pub(crate) fn on_what(alert: &Alert) -> String {
    match alert.kind.as_str() {
        "vm" => String::new(),
        "store" => format!(" on the store {}", alert.name),
        _ => format!(" on {}", alert.name),
    }
}

pub(crate) fn raised_words(alert: &Alert) -> String {
    let what = match alert.measure {
        Measure::Silent => format!("it has not answered for {}", minutes((alert.value as i64 / 60).max(1) * 60)),
        Measure::Network => format!("a network of the site has not reached it for {}: it hears none of the other nodes in it, and they hear each other. No machine of that network is placed, moved or recovered there. The Networks page says which", minutes((alert.value as i64 / 60).max(1) * 60)),
        Measure::Space => format!("{:.0} % used, more than {} %", alert.value, alert.above),
        Measure::Backup => format!("no backup for {:.1} days, more than {}", alert.value, days(alert.above)),
        Measure::BackupAway => format!("no backup in the second store of its plan for {:.1} days, more than {}", alert.value, days(alert.above)),
        Measure::Given => format!("its machines were given {:.0} % of the memory the cluster's limit lets it give them. No machine is placed there, and one made or started there by name is refused. Move or stop machines, or raise the limit (caimanos drs set --memory-pct)", alert.value),
        Measure::Clock => format!("its clock is {:.1} s from the leader's, more than {} s. A machine that starts on it takes its time, and past 2 s no machine is moved to or from it while running. Set its time (NTP)", alert.value, alert.above),
        Measure::Unsynced => format!("its system says its clock has not been kept by the network (NTP) for {}: nothing corrects it if it drifts, and the machines that start on it take its time", minutes((alert.value as i64 / 60).max(1) * 60)),
        _ => format!("{}, now {:.0} %", what_words(alert.measure, alert.above, alert.for_secs), alert.value),
    };
    format!("Alert{}: {what}.", on_what(alert))
}

pub(crate) fn over_words(alert: &Alert, now: i64) -> String {
    let lasted = minutes(((now - alert.since).max(60) / 60) * 60);
    let what = match alert.measure {
        Measure::Silent => "it answers again".to_string(),
        Measure::Network => "the networks of the site reach it again".to_string(),
        Measure::Space => format!("back under {} % used", alert.above),
        Measure::Backup => "it has a backup again".to_string(),
        Measure::BackupAway => "it has a backup in the second store again".to_string(),
        Measure::Given => "what its machines were given is within the cluster's limit again".to_string(),
        Measure::Clock => format!("its clock is back within {} s of the leader's", alert.above),
        Measure::Unsynced => "its clock is kept by the network again".to_string(),
        _ => format!("{} back under {} %", measure_word(alert.measure), alert.above),
    };
    format!("Alert over{}: {what}, after {lasted}.", on_what(alert))
}

/// One thing judged here: this node or a machine it runs; and where this
/// node leads, another node or a store.
struct Read {
    kind: &'static str,
    subject: String,
    name: String,
    by_the_leader: bool,
}

/// How one thing read stands against one rule.
type Judged<'a> = &'a dyn Fn(&Read, &Rule) -> Verdict;
/// Something to note as an event: its level, the machine it is about, the words.
type Said = (Level, Option<(String, String)>, String);

/// What one judging changes. Pure, so it can be tried without a node.
/// `judged` says how each thing read stands against each rule.
fn judging(
    h: &mut Held,
    rules: &[Rule],
    recorded: &HashMap<String, Alert>,
    read: &[Read],
    node: &str,
    now: i64,
    judged: Judged,
) -> Vec<Said> {
    let mut said = Vec::new();
    let mut looked = HashSet::new();
    for one in read {
        let machine = (one.kind == "vm").then_some((one.subject.as_str(), one.name.as_str()));
        for rule in rules.iter().filter(|r| r.enabled && applies(r, one)) {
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
            // Marked as seen, or no longer, through any node: the record says.
            if let (Some(mine), Some(theirs)) = (h.alerts.get_mut(&key), recorded.get(&key)) {
                mine.seen_by = theirs.seen_by.clone();
                mine.seen_at = theirs.seen_at;
            }
            let about = machine.map(|(id, name)| (id.to_string(), name.to_string()));
            match (judged(one, rule), h.alerts.contains_key(&key)) {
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
                        seen_by: None,
                        seen_at: None,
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
    let mut read = vec![Read { kind: "node", subject: node.clone(), name: node.clone(), by_the_leader: false }];
    for id in crate::usage_history::machines_read(now) {
        let name = VmState::load(&id).map(|s| s.name).unwrap_or_else(|_| id.clone());
        read.push(Read { kind: "vm", subject: id, name, by_the_leader: false });
    }
    let led = as_the_leader(now).await;
    let loose = crate::clock::loose_for(now);
    if let Some(led) = &led {
        read.extend(led.silent.keys().map(|name| Read { kind: "node", subject: name.clone(), name: name.clone(), by_the_leader: true }));
        // The leader is judged too where it can be the one at fault: a
        // network may not reach it, though it is never silent to itself.
        read.push(Read { kind: "node", subject: node.clone(), name: node.clone(), by_the_leader: true });
        read.extend(led.stores.iter().map(|(id, (name, _))| Read { kind: "store", subject: id.clone(), name: name.clone(), by_the_leader: true }));
    }
    // Machines without a backup: the leader's to say, or this node's when
    // it is in no cluster.
    let backed = match led.is_some() || crate::cluster::current().await.is_none() {
        true if rules.iter().any(|r| r.enabled && r.measure == Measure::Backup) => crate::backup_plans::ages(false).await,
        _ => HashMap::new(),
    };
    let away = match led.is_some() || crate::cluster::current().await.is_none() {
        true if rules.iter().any(|r| r.enabled && r.measure == Measure::BackupAway) => crate::backup_plans::ages(true).await,
        _ => HashMap::new(),
    };
    read.extend(backed.iter().map(|(id, (name, _))| Read { kind: "vm", subject: id.clone(), name: name.clone(), by_the_leader: true }));
    read.extend(away.iter().filter(|(id, _)| !backed.contains_key(*id)).map(|(id, (name, _))| Read { kind: "vm", subject: id.clone(), name: name.clone(), by_the_leader: true }));
    let judged = |one: &Read, rule: &Rule| -> Verdict {
        if matches!(rule.measure, Measure::Backup | Measure::BackupAway) {
            let of = if rule.measure == Measure::Backup { &backed } else { &away };
            return match of.get(&one.subject).and_then(|(_, days)| *days) {
                Some(days) if days > rule.above => Verdict::Over(days),
                Some(days) => Verdict::Under(days),
                None => Verdict::Unknown,
            };
        }
        let led = led.as_ref().filter(|_| one.by_the_leader);
        match (rule.measure, led) {
            (Measure::Silent, Some(led)) => silence(led.silent.get(&one.subject).copied().flatten(), rule.for_secs),
            (Measure::Network, Some(led)) => silence(led.unreached.get(&one.subject).copied().flatten(), rule.for_secs),
            (Measure::Space, Some(led)) => fullness(led.stores.get(&one.subject).and_then(|(_, used)| *used), rule.above),
            (Measure::Given, Some(led)) => match led.given.get(&one.subject) {
                Some(given) if *given > 100.0 => Verdict::Over(*given),
                Some(given) => Verdict::Under(*given),
                None => Verdict::Unknown,
            },
            (Measure::Clock, Some(_)) => crate::clock::apart(&one.subject, rule.above, rule.for_secs, now),
            // Each node says it of itself, in a cluster or alone.
            (Measure::Unsynced, _) if one.kind == "node" && !one.by_the_leader => silence(loose, rule.for_secs),
            (Measure::Silent | Measure::Network | Measure::Space | Measure::Backup | Measure::BackupAway | Measure::Given | Measure::Clock | Measure::Unsynced, _) => Verdict::Unknown,
            (measure, _) => {
                let machine = (one.kind == "vm").then_some(one.subject.as_str());
                let readings: Vec<Option<f64>> = crate::usage_history::lately(machine, rule.for_secs, now)
                    .into_iter()
                    .map(|p| p.and_then(|(cpu, mem)| if measure == Measure::Cpu { Some(cpu) } else { total.filter(|t| *t > 0.0).map(|t| mem / t * 100.0) }))
                    .collect();
                judge(&readings, rule.above)
            }
        }
    };
    let (said, mine, over) = {
        let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
        let said = judging(&mut h, &rules, &recorded, &read, &node, now, &judged);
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
        // And what the leader finds about a node or a store that is no
        // longer of the cluster, whoever raised it.
        let gone = led.is_some() && alert.measure.the_leader_s() && !read.iter().any(|one| one.by_the_leader && one.kind == alert.kind && one.subject == alert.subject);
        if (alert.node == node && !mine.contains_key(key) && !rule_there) || gone {
            keep(key, None).await;
        }
    }
}

/// What only the leader can say, read once a round.
struct Led {
    /// Every other member by name: for how many seconds it has not
    /// answered, 0 if it answers, nothing if it is not to be judged now.
    silent: HashMap<String, Option<i64>>,
    /// Every member by name: for how many seconds some network of the
    /// site has not reached it, 0 if they all do.
    unreached: HashMap<String, Option<i64>>,
    /// Every store by id: its name and the percent of it that is used,
    /// where that could be read.
    stores: HashMap<String, (String, Option<f64>)>,
    /// Every member that said what it has, by name: the memory its
    /// machines were given, in hundredths of what it may give them.
    given: HashMap<String, f64>,
}

/// Since when each member has not answered this leader.
fn quiet() -> &'static Mutex<HashMap<String, i64>> {
    static QUIET: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    QUIET.get_or_init(Default::default)
}

/// Since when some network has not reached each member, as this leader
/// has seen it.
fn cut() -> &'static Mutex<HashMap<String, i64>> {
    static CUT: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    CUT.get_or_init(Default::default)
}

/// For how long some network of the site has not reached each member.
async fn unreached(cluster: &caiman_cluster::Cluster, now: i64) -> HashMap<String, Option<i64>> {
    let mut cut_off = std::collections::BTreeSet::new();
    for network in crate::networks::all().await.into_iter().filter(|n| n.internal.is_none()) {
        let set_up = crate::networks::set_up_for(cluster, &network).await;
        cut_off.extend(crate::reach::cut_off(cluster, &network, &set_up).await);
    }
    let mut out = HashMap::new();
    for member in cluster.status().members {
        let name = crate::timing::name_of(cluster, member.id).await;
        let mut cut = cut().lock().unwrap_or_else(|e| e.into_inner());
        let secs = if cut_off.contains(&member.id) {
            (now - *cut.entry(name.clone()).or_insert(now)).max(1)
        } else {
            cut.remove(&name);
            0
        };
        out.insert(name, Some(secs));
    }
    cut().lock().unwrap_or_else(|e| e.into_inner()).retain(|name, _| out.contains_key(name));
    out
}

/// What this node sees as leader of a cluster with a majority; nothing
/// on any other node, so that each thing is judged in one place.
async fn as_the_leader(now: i64) -> Option<Led> {
    let cluster = crate::cluster::current().await?;
    let status = cluster.status();
    if status.leader != Some(status.id) || !status.has_quorum {
        quiet().lock().unwrap_or_else(|e| e.into_inner()).clear();
        cut().lock().unwrap_or_else(|e| e.into_inner()).clear();
        crate::clock::only(&[]);
        return None;
    }
    let mut silent = HashMap::new();
    for member in status.members.iter().filter(|m| m.id != status.id) {
        let name = crate::timing::name_of(&cluster, member.id).await;
        // A node whose API was stopped on purpose is silent because
        // someone wanted it so, and that was noted when it was done.
        let on_purpose = crate::guard::in_maintenance(&cluster, member.id).await;
        let mut quiet = quiet().lock().unwrap_or_else(|e| e.into_inner());
        let secs = match member.responding {
            Some(false) if !on_purpose => Some((now - *quiet.entry(name.clone()).or_insert(now)).max(1)),
            Some(true) => {
                quiet.remove(&name);
                Some(0)
            }
            _ => None,
        };
        silent.insert(name, secs);
    }
    quiet().lock().unwrap_or_else(|e| e.into_inner()).retain(|name, _| silent.contains_key(name));
    let mut stores = HashMap::new();
    let mut ids: Vec<(String, String)> = crate::stores::entered(&cluster).await.into_iter().map(|s| (s.id, s.name)).collect();
    if cluster.get("store/shared").await.is_some() {
        ids.push((crate::stores::DEFAULT.to_string(), crate::stores::DEFAULT.to_string()));
    }
    for (id, name) in ids {
        let standing = crate::stores::standing(&cluster, &id).await;
        let used = match (standing["totalBytes"].as_u64(), standing["freeBytes"].as_u64()) {
            (Some(total), Some(free)) if total > 0 => Some((total.saturating_sub(free)) as f64 / total as f64 * 100.0),
            _ => None,
        };
        stores.insert(id, (name, used));
    }
    let unreached = unreached(&cluster, now).await;
    let given = crate::registry::given_pct(&cluster).await;
    // The clock of every other member that answers, against this one's.
    let http = cluster.http();
    let mut read = Vec::new();
    for member in status.members.iter().filter(|m| m.id != status.id) {
        let name = crate::timing::name_of(&cluster, member.id).await;
        let ahead = match member.responding {
            Some(true) => crate::clock::ahead_ms(&http, &cluster.reach(&member.addr)).await,
            _ => None,
        };
        crate::clock::note(&name, now, ahead);
        read.push(name);
    }
    crate::clock::only(&read);
    Some(Led { silent, unreached, stores, given })
}

/// A node against a rule on silence: `secs` is for how long it has not
/// answered, 0 if it answers.
fn silence(secs: Option<i64>, for_secs: i64) -> Verdict {
    match secs {
        None => Verdict::Unknown,
        Some(0) => Verdict::Under(0.0),
        Some(secs) if secs >= for_secs => Verdict::Over(secs as f64),
        Some(_) => Verdict::Between,
    }
}

/// A store against a mark. It is over one point under the mark, not at
/// it: a store that sits at the mark would raise and clear all day.
fn fullness(used: Option<f64>, above: f64) -> Verdict {
    match used {
        None => Verdict::Unknown,
        Some(used) if used > above => Verdict::Over(used),
        Some(used) if used <= above - 1.0 => Verdict::Under(used),
        Some(_) => Verdict::Between,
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
        v["says"] = json!(what_words(a.measure, a.above, a.for_secs));
        v
    }).collect();
    let waiting = alerts.iter().filter(|a| a.seen_by.is_none()).count();
    Json(json!({ "alerts": shown, "waiting": waiting, "unwritten": unwritten, "rules": rules.len(), "rulesOn": rules.iter().filter(|r| r.enabled).count() }))
}

#[derive(Debug, Deserialize)]
pub struct Seen {
    pub id: String,
    /// `false` takes the mark off.
    #[serde(default)]
    pub seen: Option<bool>,
}

/// `POST /api/alerts/seen`: someone has it in hand. The alert holds all
/// the same and goes when what raised it goes; marked, it no longer
/// counts as waiting. For an operator as much as an administrator.
pub async fn mark_seen(Json(asked): Json<Seen>) -> Response {
    let key = format!("{NOW}{}", asked.id);
    let found = kept(NOW).await.into_iter().find(|(k, _)| *k == key).and_then(|(_, v)| serde_json::from_value::<Alert>(v).ok());
    let Some(mut alert) = found else {
        return refuse(StatusCode::NOT_FOUND, format!("no alert {} holds now", asked.id));
    };
    let seen = asked.seen.unwrap_or(true);
    if seen == alert.seen_by.is_some() {
        return Json(serde_json::to_value(&alert).unwrap_or(Value::Null)).into_response();
    }
    let who = events::asking().unwrap_or_else(|| "someone".into());
    alert.seen_by = seen.then(|| who.clone());
    alert.seen_at = seen.then(|| chrono::Utc::now().timestamp());
    if !keep(&key, serde_json::to_value(&alert).ok()).await {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "it could not be written: the cluster has no majority now");
    }
    // Where this node judges it, what it holds says the same at once.
    if let Some(mine) = held().lock().unwrap_or_else(|e| e.into_inner()).alerts.get_mut(&key) {
        mine.seen_by = alert.seen_by.clone();
        mine.seen_at = alert.seen_at;
    }
    let about = (alert.kind == "vm").then(|| (alert.subject.clone(), alert.name.clone()));
    let what = what_words(alert.measure, alert.above, alert.for_secs);
    let text = if seen { format!("Marked the alert{} as seen: {what}.", on_what(&alert)) } else { format!("Took the seen mark off the alert{}: {what}.", on_what(&alert)) };
    events::note(Level::Info, about.as_ref().map(|(id, name)| (id.as_str(), name.as_str())), text);
    Json(serde_json::to_value(&alert).unwrap_or(Value::Null)).into_response()
}

/// `GET /api/alerts/rules`
pub async fn list_rules() -> Json<Value> {
    Json(json!({ "rules": rules().await.iter().map(with_words).collect::<Vec<_>>() }))
}

/// `POST /api/alerts/rules`
pub async fn add_rule(Json(asked): Json<Asked>) -> Response {
    let (Some(_), Some(measure)) = (&asked.on, asked.measure) else {
        return refuse(StatusCode::BAD_REQUEST, "a rule says what it is on (nodes, vms, stores, node:NAME, vm:NAME or store:NAME) and its measure (cpu, memory, silent, network, given, clock, unsynced, space or backup)");
    };
    let above = match (asked.above, measure) {
        (Some(above), _) => above,
        (None, Measure::Silent | Measure::Network | Measure::Unsynced) => 0.0,
        (None, Measure::Given) => 100.0,
        (None, _) => return refuse(StatusCode::BAD_REQUEST, "a rule says its mark: above, in percent, in days for backups, or in seconds for clocks"),
    };
    let all = rules().await;
    if all.len() >= MOST_RULES {
        return refuse(StatusCode::CONFLICT, format!("there are {MOST_RULES} rules, the most there can be"));
    }
    let new = Rule {
        id: format!("a-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
        on: String::new(), measure, above, for_secs: if matches!(measure, Measure::Silent | Measure::Clock) { 120 } else if measure == Measure::Network { 180 } else { 600 }, level: Level::Warn, enabled: true, builtin: false,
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

    #[test]
    fn rules_on_the_clocks_of_nodes_are_of_nodes_with_a_mark_in_seconds_or_none() {
        let none = Asked { on: None, measure: None, above: None, for_secs: None, level: None, enabled: None };
        let clock = checked(rule("a-1", "nodes", Measure::Clock, 1.5, 120), &none).unwrap();
        assert_eq!(says(&clock), "clock of every node more than 1.5 s from the leader's for 2 min");
        assert!(checked(rule("a-1", "nodes", Measure::Clock, 0.0, 120), &none).unwrap_err().contains("seconds"));
        assert!(checked(rule("a-1", "vms", Measure::Clock, 1.0, 120), &none).unwrap_err().contains("of a node"));
        // Kept by the network or not: whatever mark it was given is dropped.
        let loose = checked(rule("a-2", "node:n2", Measure::Unsynced, 7.0, 600), &none).unwrap();
        assert_eq!(loose.above, 0.0);
        assert!(says(&loose).contains("not kept by the network (NTP) for 10 min"));
        assert!(checked(rule("a-2", "stores", Measure::Unsynced, 0.0, 600), &none).unwrap_err().contains("of a node"));
        // The leader judges how far apart two clocks are; each node says whether its own is kept.
        assert!(Measure::Clock.the_leader_s() && !Measure::Unsynced.the_leader_s());
    }

    fn read(kind: &'static str, subject: &str, name: &str) -> Read {
        Read { kind, subject: subject.into(), name: name.into(), by_the_leader: false }
    }

    fn led(kind: &'static str, subject: &str, name: &str) -> Read {
        Read { by_the_leader: true, ..read(kind, subject, name) }
    }

    fn node() -> Vec<Read> {
        vec![read("node", "n1", "n1")]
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
        let (n1, n2, web, db) = (read("node", "n1", "n1"), read("node", "n2", "n2"), read("vm", "vm-1", "web-1"), read("vm", "vm-2", "db"));
        assert!(applies(&nodes, &n1) && !applies(&nodes, &web));
        assert!(applies(&vms, &web) && !applies(&vms, &n1));
        assert!(applies(&one_node, &n2) && !applies(&one_node, &n1));
        assert!(applies(&one_vm, &web) && !applies(&one_vm, &db));
        assert!(applies(&rule("e", "vm:vm-2", Measure::Cpu, 90.0, 600), &db));
        // What the leader judges of a node is not what the node judges of
        // itself, and the other way round.
        let silent = rule("f", "nodes", Measure::Silent, 0.0, 120);
        assert!(applies(&silent, &led("node", "n2", "n2")) && !applies(&silent, &n2));
        assert!(!applies(&nodes, &led("node", "n2", "n2")));
        // A store by its name or its id.
        let (every, one) = (rule("g", "stores", Measure::Space, 85.0, 0), rule("h", "store:fast", Measure::Space, 85.0, 0));
        assert!(applies(&every, &led("store", "st-1", "fast")) && !applies(&every, &led("node", "n2", "n2")));
        assert!(applies(&one, &led("store", "st-1", "fast")) && !applies(&one, &led("store", "st-2", "slow")));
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
        // A rule on backups is of machines, in whole days, judged as read.
        let late = checked(base(), &ask(r#"{"on":"vms","measure":"backup","above":3}"#)).unwrap();
        assert_eq!((late.above, late.for_secs), (3.0, 0));
        assert!(checked(base(), &ask(r#"{"on":"nodes","measure":"backup","above":3}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"on":"vms","measure":"backup","above":1.5}"#)).is_err());
        assert!(checked(base(), &ask(r#"{"on":"vms","measure":"backup","above":400}"#)).is_err());
        // What a node was given is against the limit itself: no mark of
        // its own, no time, and of nodes only.
        let over = checked(base(), &ask(r#"{"on":"nodes","measure":"given","above":50,"forSecs":600}"#)).unwrap();
        assert_eq!((over.above, over.for_secs), (100.0, 0));
        assert!(checked(base(), &ask(r#"{"on":"vms","measure":"given"}"#)).unwrap_err().contains("measure of a node"));
        assert!(builtin().iter().any(|r| r.id == "node-over-limit" && r.measure == Measure::Given && r.level == Level::Warn));
        // The memory of a machine is not something to put a rule on.
        assert!(checked(base(), &ask(r#"{"on":"vms","measure":"memory"}"#)).unwrap_err().contains("memory of a machine"));
        assert!(checked(base(), &ask(r#"{"on":"vm:web-1"}"#)).is_ok());
        // Silence is of nodes and has no mark; space is of stores and has no time.
        let quiet = checked(base(), &ask(r#"{"measure":"silent","above":0,"forSecs":180}"#)).unwrap();
        assert_eq!((quiet.above, quiet.for_secs), (0.0, 180));
        assert!(checked(base(), &ask(r#"{"on":"vms","measure":"silent"}"#)).unwrap_err().contains("of a node"));
        let full = checked(base(), &ask(r#"{"on":"stores","measure":"space","above":80}"#)).unwrap();
        assert_eq!((full.above, full.for_secs), (80.0, 0));
        assert!(checked(base(), &ask(r#"{"measure":"space"}"#)).unwrap_err().contains("of a store"));
        assert!(checked(base(), &ask(r#"{"on":"store:fast"}"#)).unwrap_err().contains("one measure"));
        assert!(checked(base(), &ask(r#"{"on":"stores","measure":"space","above":100}"#)).is_err());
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
        assert_eq!(ids, ["node-cpu", "node-memory", "node-memory-high", "node-silent", "node-network", "node-over-limit", "node-clock", "node-clock-high", "node-clock-unsynced", "store-space", "store-space-high", "vm-backup", "vm-backup-away", "a-9"]);
        assert!(all[1].builtin && !all[1].enabled && all[1].above == 80.0);
        assert!(all[0].enabled && all[12].builtin && !all[13].builtin);
        assert_eq!(says(&all[11]), "every machine that a plan covers, without a backup for more than 2 days");
        assert_eq!(says(&all[0]), "processor of every node above 90 % for 10 min");
        assert_eq!(says(&all[13]), "processor of every machine above 95 % for 30 min");
        assert_eq!(says(&all[3]), "every node not answering for 2 min");
        assert_eq!(says(&all[4]), "every node not reached by a network of the site for 3 min");
        assert_eq!(says(&all[10]), "every store more than 95 % used");
        assert_eq!(says(&all[5]), "every node whose machines were given more memory than the cluster's limit allows");
        assert_eq!(says(&all[7]), "clock of every node more than 2 s from the leader's for 2 min");
    }

    #[test]
    fn an_alert_is_raised_once_and_goes_when_the_average_is_back() {
        let rules = vec![rule("r", "nodes", Measure::Cpu, 90.0, 600)];
        let mut h = Held::default();
        let none = HashMap::new();
        let high = |_: &Read, r: &Rule| judge(&[Some(95.0); 30], r.above);
        let low = |_: &Read, r: &Rule| judge(&[Some(40.0); 30], r.above);
        let few = |_: &Read, r: &Rule| judge(&[None; 30], r.above);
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
        let vm = || vec![read("node", "n1", "n1"), read("vm", "vm-1", "web-1")];
        let high = |_: &Read, r: &Rule| judge(&[Some(99.0); 30], r.above);
        let few = |_: &Read, r: &Rule| judge(&[None; 30], r.above);
        let mut first = Held::default();
        let said = judging(&mut first, &rules, &HashMap::new(), &vm(), "n1", 1000, &high);
        assert_eq!(said, vec![(Level::Warn, Some(("vm-1".to_string(), "web-1".to_string())), "Alert: processor above 90 % for 10 min, now 99 %.".to_string())]);
        // The machine moves: the other node has few readings of it yet,
        // takes the alert as it stands and says nothing.
        let recorded: HashMap<String, Alert> = first.alerts.clone();
        let mut second = Held::default();
        let there = vec![read("vm", "vm-1", "web-1")];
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
        let high = |_: &Read, r: &Rule| judge(&[Some(95.0); 30], r.above);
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
        let high = |_: &Read, r: &Rule| judge(&[Some(95.0); 30], r.above);
        let low = |_: &Read, r: &Rule| judge(&[Some(40.0); 30], r.above);
        let mut h = Held::default();
        judging(&mut h, &rules, &HashMap::new(), &node(), "n1", 1000, &high);
        let recorded = h.alerts.clone();
        judging(&mut h, &rules, &recorded, &node(), "n1", 1060, &low);
        // The record could not be written and still has it.
        assert!(judging(&mut h, &rules, &recorded, &node(), "n1", 1120, &low).is_empty());
        assert!(h.alerts.is_empty());
    }

    #[test]
    fn a_silent_node_is_told_by_the_leader_after_its_time_and_once() {
        let rules = merged(vec![]);
        let others = vec![read("node", "n1", "n1"), led("node", "n3", "n3")];
        let quiet_for = std::cell::Cell::new(Some(40));
        let judged = |one: &Read, r: &Rule| if one.by_the_leader && r.measure == Measure::Silent { silence(quiet_for.get(), r.for_secs) } else { Verdict::Unknown };
        let mut h = Held::default();
        let none = HashMap::new();
        assert!(judging(&mut h, &rules, &none, &others, "n1", 1000, &judged).is_empty());
        quiet_for.set(Some(130));
        let said = judging(&mut h, &rules, &none, &others, "n1", 1090, &judged);
        assert_eq!(said, vec![(Level::Error, None, "Alert on n3: it has not answered for 2 min.".to_string())]);
        assert_eq!(h.alerts["alert/now/node-silent/n3"].node, "n1");
        quiet_for.set(Some(190));
        assert!(judging(&mut h, &rules, &none, &others, "n1", 1150, &judged).is_empty());
        // Not to be judged, as when its API is stopped on purpose: it stays.
        quiet_for.set(None);
        assert!(judging(&mut h, &rules, &none, &others, "n1", 1210, &judged).is_empty());
        quiet_for.set(Some(0));
        let said = judging(&mut h, &rules, &none, &others, "n1", 1390, &judged);
        assert_eq!(said, vec![(Level::Info, None, "Alert over on n3: it answers again, after 5 min.".to_string())]);
        // Seen for the first time by a new leader, it is silent for a
        // second, not answering.
        assert_eq!(silence(Some(1), 120), Verdict::Between);
    }

    #[test]
    fn a_store_is_told_when_it_fills_and_not_again_at_the_mark() {
        let rules = merged(vec![]);
        let stores = vec![led("store", "st-1", "fast")];
        let used = std::cell::Cell::new(Some(86.4));
        let judged = |_: &Read, r: &Rule| fullness(used.get(), r.above);
        let mut h = Held::default();
        let none = HashMap::new();
        let said = judging(&mut h, &rules, &none, &stores, "n1", 1000, &judged);
        assert_eq!(said, vec![(Level::Warn, None, "Alert on the store fast: 86 % used, more than 85 %.".to_string())]);
        // Just under the mark: it holds. Unreadable: it holds.
        used.set(Some(84.6));
        assert!(judging(&mut h, &rules, &none, &stores, "n1", 1060, &judged).is_empty());
        used.set(None);
        assert!(judging(&mut h, &rules, &none, &stores, "n1", 1120, &judged).is_empty());
        assert_eq!(h.alerts.len(), 1);
        // Past the second mark the grave one comes too.
        used.set(Some(96.0));
        let said = judging(&mut h, &rules, &none, &stores, "n1", 1180, &judged);
        assert_eq!(said, vec![(Level::Error, None, "Alert on the store fast: 96 % used, more than 95 %.".to_string())]);
        used.set(Some(60.0));
        let said = judging(&mut h, &rules, &none, &stores, "n1", 1300, &judged);
        assert_eq!(said.len(), 2);
        assert!(said.iter().any(|s| s.2 == "Alert over on the store fast: back under 85 % used, after 5 min."));
        assert!(h.alerts.is_empty());
    }

    #[test]
    fn the_seen_mark_comes_from_the_record_and_goes_with_the_alert() {
        let rules = vec![rule("r", "nodes", Measure::Cpu, 90.0, 600)];
        let high = |_: &Read, r: &Rule| judge(&[Some(95.0); 30], r.above);
        let low = |_: &Read, r: &Rule| judge(&[Some(40.0); 30], r.above);
        let mut h = Held::default();
        judging(&mut h, &rules, &HashMap::new(), &node(), "n1", 1000, &high);
        // Someone marks it through another node: the record has it.
        let mut recorded = h.alerts.clone();
        let marked = recorded.get_mut("alert/now/r/n1").unwrap();
        marked.seen_by = Some("ana".into());
        marked.seen_at = Some(1030);
        assert!(judging(&mut h, &rules, &recorded, &node(), "n1", 1060, &high).is_empty());
        assert_eq!(h.alerts["alert/now/r/n1"].seen_by.as_deref(), Some("ana"));
        assert_eq!(h.alerts, recorded);
        // Over and raised again: it is a new alert, nobody has seen it.
        judging(&mut h, &rules, &recorded, &node(), "n1", 1700, &low);
        judging(&mut h, &rules, &HashMap::new(), &node(), "n1", 2400, &high);
        assert_eq!(h.alerts["alert/now/r/n1"].seen_by, None);
    }
}
