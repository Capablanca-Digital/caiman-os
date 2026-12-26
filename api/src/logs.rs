//! What the services of a node said, read without going to the node.
//!
//! The API of each node writes to the node's journal, and the monitor of
//! each machine to a file of its own beside the machine's state. Both
//! were read by signing in to the node. Here each node reads its own and
//! any node passes the question on to the one it is about.
//!
//! Three things can be read: `api` (this service), `kernel` (what the
//! node's kernel said: KVM, disks, the network) and `vm` (the monitor of
//! one machine, on the node that runs it or ran it last). An
//! administrator's to read: paths, addresses and the node's own trouble
//! are in there.

use std::time::Duration;

use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const LINES_USUALLY: usize = 200;
const LINES_AT_MOST: usize = 5000;
/// How far back is looked for lines that pass a filter.
const LOOKED_AT_MOST: usize = 50_000;
/// How much of the end of a monitor's file is read.
const FILE_AT_MOST: u64 = 4 * 1024 * 1024;
const TEXT_AT_MOST: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn named(word: &str) -> Option<Self> {
        Some(match word {
            "TRACE" => Level::Trace,
            "DEBUG" => Level::Debug,
            "INFO" => Level::Info,
            "WARN" => Level::Warn,
            "ERROR" => Level::Error,
            _ => return None,
        })
    }

    /// The journal's own priority, 0 (emergency) to 7 (debug).
    fn of_priority(priority: u8) -> Self {
        match priority {
            0..=3 => Level::Error,
            4 => Level::Warn,
            5 | 6 => Level::Info,
            _ => Level::Debug,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    /// When it was said, where that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
    pub text: String,
}

/// What is asked. `service` is `api` (the usual), `kernel` or `vm`, and
/// `vm` then says which machine, by its ID.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Wanted {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
    /// This level and the ones above it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
    /// Words that must all be in the line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find: Option<String>,
    /// From this time on, written as the audit takes it: a day, a time, or `30m`, `24h`, `7d`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Only what came after the `cursor` of an earlier answer: for following.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// Why it could not be read, as it is answered.
struct No(StatusCode, String);

impl No {
    fn bad(why: impl Into<String>) -> Self {
        No(StatusCode::BAD_REQUEST, why.into())
    }
    fn answer(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn this_node() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "node".into())
}

/// The unit the API runs as, whose journal is read.
fn unit() -> String {
    std::env::var("CAIMAN_API_UNIT").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| "caiman-api".into())
}

/// A line without the colours a terminal would be told to give it.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for end in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&end) {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// A line as a service wrote it, `TIME LEVEL the rest`, taken apart. A
/// line that is not written so is all text.
fn read(line: &str) -> Line {
    let line = plain(line);
    let mut rest = line.trim();
    let mut at = None;
    if let Some((first, after)) = rest.split_once(char::is_whitespace) {
        if let Ok(time) = DateTime::parse_from_rfc3339(first) {
            at = Some(time.with_timezone(&Utc));
            rest = after.trim_start();
        }
    }
    let mut level = None;
    if let Some((first, after)) = rest.split_once(char::is_whitespace) {
        if let Some(named) = Level::named(first) {
            level = Some(named);
            rest = after.trim_start();
        }
    }
    Line { at, level, text: rest.chars().take(TEXT_AT_MOST).collect() }
}

/// One entry of the journal, as `journalctl -o json` writes it: the line
/// and the microsecond it was taken at. The message is text, or a list
/// of bytes when it has what the journal will not write as text.
fn of_the_journal(entry: &str, kernel: bool) -> Option<(u64, Line)> {
    let entry: Value = serde_json::from_str(entry).ok()?;
    let message = match &entry["MESSAGE"] {
        Value::String(text) => text.clone(),
        Value::Array(bytes) => String::from_utf8_lossy(&bytes.iter().filter_map(|b| b.as_u64().map(|b| b as u8)).collect::<Vec<u8>>()).into_owned(),
        _ => return None,
    };
    let micros: u64 = entry["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
    let taken = DateTime::<Utc>::from_timestamp_micros(micros as i64);
    let mut line = read(&message);
    if kernel {
        // The kernel writes no time or level of its own in the line.
        line = Line { at: None, level: None, text: plain(&message).chars().take(TEXT_AT_MOST).collect() };
        line.level = entry["PRIORITY"].as_str().and_then(|p| p.parse::<u8>().ok()).map(Level::of_priority);
    }
    // What systemd itself says about the unit (started, stopped, left-over
    // processes) has no level in the line, but the journal gave it one.
    // Without it these lines would pass every level asked for and fill a
    // list of warnings. A line of the service's own with no level keeps
    // none: what it says as it dies has to stay in sight.
    if !kernel && line.level.is_none() && entry["_PID"].as_str() == Some("1") {
        line.level = entry["PRIORITY"].as_str().and_then(|p| p.parse::<u8>().ok()).map(Level::of_priority);
    }
    // The journal's time is the node's own clock at the moment it was said.
    line.at = taken.or(line.at);
    Some((micros, line))
}

struct Narrowed {
    lines: usize,
    level: Option<Level>,
    words: Vec<String>,
    since: Option<DateTime<Utc>>,
}

impl Narrowed {
    fn of(wanted: &Wanted) -> Result<Self, No> {
        let since = match wanted.since.as_deref().filter(|s| !s.trim().is_empty()) {
            None => None,
            Some(text) => Some(crate::audit::when(text, Utc::now()).ok_or_else(|| No::bad("since is not a time: give 2026-12-26, 2026-12-26T10:00:00Z, or how long ago as 30m, 24h or 7d"))?),
        };
        Ok(Self {
            lines: wanted.lines.unwrap_or(LINES_USUALLY).clamp(1, LINES_AT_MOST),
            level: wanted.level,
            words: wanted.find.as_deref().unwrap_or_default().split_whitespace().map(str::to_lowercase).collect(),
            since,
        })
    }

    fn filters(&self) -> bool {
        self.level.is_some() || !self.words.is_empty()
    }

    fn passes(&self, line: &Line) -> bool {
        // A line with no level of its own is not dropped for it: what a
        // monitor says as it dies has none.
        if self.level.zip(line.level).is_some_and(|(least, has)| has < least) {
            return false;
        }
        if self.since.zip(line.at).is_some_and(|(since, at)| at < since) {
            return false;
        }
        let text = line.text.to_lowercase();
        self.words.iter().all(|word| text.contains(word.as_str()))
    }

    /// The newest `lines` of those that pass, oldest first.
    fn chosen(&self, lines: Vec<Line>) -> Vec<Line> {
        let mut kept: Vec<Line> = lines.into_iter().filter(|line| self.passes(line)).collect();
        let from = kept.len().saturating_sub(self.lines);
        kept.drain(..from);
        kept
    }
}

/// The journal of this node: the API's own, or the kernel's.
async fn journal(kernel: bool, wanted: &Wanted, n: &Narrowed) -> Result<Value, No> {
    let after: Option<u64> = match wanted.after.as_deref() {
        None => None,
        Some(cursor) => Some(cursor.strip_prefix('j').and_then(|m| m.parse().ok()).ok_or_else(|| No::bad("after is not a cursor of this log"))?),
    };
    let looked = if n.filters() || after.is_some() { LOOKED_AT_MOST } else { n.lines };
    let mut ask = tokio::process::Command::new("journalctl");
    ask.args(["--no-pager", "-o", "json", "-n", &looked.to_string()]);
    if kernel {
        ask.arg("-k");
    } else {
        ask.args(["-u", &unit()]);
    }
    // Whichever is later: there is nothing asked for before either.
    let from = [after.map(|micros| micros / 1_000_000), n.since.map(|since| since.timestamp().max(0) as u64)].into_iter().flatten().max();
    if let Some(from) = from {
        ask.args(["--since", &format!("@{from}")]);
    }
    ask.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let said = match tokio::time::timeout(Duration::from_secs(20), ask.output()).await {
        Err(_) => return Err(No(StatusCode::GATEWAY_TIMEOUT, format!("the journal of {} did not answer in 20 seconds", this_node()))),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => return Err(No(StatusCode::NOT_IMPLEMENTED, format!("{} has no journal that can be read here: journalctl is not on it", this_node()))),
        Ok(Err(e)) => return Err(No(StatusCode::INTERNAL_SERVER_ERROR, format!("the journal of {} could not be read: {e}", this_node()))),
        Ok(Ok(said)) => said,
    };
    if !said.status.success() {
        let why = String::from_utf8_lossy(&said.stderr).trim().chars().take(300).collect::<String>();
        return Err(No(StatusCode::INTERNAL_SERVER_ERROR, format!("the journal of {} could not be read: {why}", this_node())));
    }
    let entries: Vec<(u64, Line)> = String::from_utf8_lossy(&said.stdout).lines().filter_map(|entry| of_the_journal(entry, kernel)).filter(|(micros, _)| after.is_none_or(|after| *micros > after)).collect();
    let cursor = entries.last().map(|(micros, _)| *micros).or(after);
    let lines = n.chosen(entries.into_iter().map(|(_, line)| line).collect());
    Ok(json!({ "node": this_node(), "service": if kernel { "kernel" } else { "api" }, "lines": lines, "cursor": cursor.map(|micros| format!("j{micros}")) }))
}

/// Whether `id` is written as the ID of a machine is: it goes into the
/// name of a file.
fn is_an_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The end of a file: what follows `after` bytes if that many are still
/// there, or else its last [`FILE_AT_MOST`]. Whole lines only, and how
/// long the file is now.
fn end_of(path: &std::path::Path, after: Option<u64>) -> std::io::Result<(String, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    // A file shorter than where it was left was started again: a machine
    // that starts gets a new one.
    let from = match after {
        Some(after) if after <= len => after,
        _ => len.saturating_sub(FILE_AT_MOST),
    };
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(FILE_AT_MOST).read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // Started in the middle of a line: that line is not shown in part.
    if after.is_none() && from > 0 {
        text = text.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or_default();
    }
    // A line still being written is left for the next time.
    let whole = text.rfind('\n').map(|end| end + 1).unwrap_or(0);
    let left = (text.len() - whole) as u64;
    text.truncate(whole);
    Ok((text, from + bytes.len() as u64 - left))
}

fn monitor_in(dir: &str, id: &str, wanted: &Wanted, n: &Narrowed) -> Result<Value, No> {
    if !is_an_id(id) {
        return Err(No::bad("vm is the ID of a machine, as vm-1a2b3c4d"));
    }
    let after: Option<u64> = match wanted.after.as_deref() {
        None => None,
        Some(cursor) => Some(cursor.strip_prefix('f').and_then(|m| m.parse().ok()).ok_or_else(|| No::bad("after is not a cursor of this log"))?),
    };
    let path = std::path::Path::new(dir).join(format!("{id}.vmm.log"));
    let (text, cursor) = match end_of(&path, after) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(No(StatusCode::NOT_FOUND, format!("the monitor of {id} has written nothing on {}: the machine never started there", this_node()))),
        Err(e) => return Err(No(StatusCode::INTERNAL_SERVER_ERROR, format!("what the monitor of {id} wrote could not be read: {e}"))),
    };
    let lines = n.chosen(text.lines().map(read).filter(|line| !line.text.is_empty()).collect());
    Ok(json!({ "node": this_node(), "service": "vm", "vm": id, "lines": lines, "cursor": format!("f{cursor}") }))
}

async fn of_this_node(wanted: Wanted) -> Result<Value, No> {
    let n = Narrowed::of(&wanted)?;
    match wanted.service.as_deref().unwrap_or("api") {
        "api" => journal(false, &wanted, &n).await,
        "kernel" => journal(true, &wanted, &n).await,
        "vm" => {
            let id = wanted.vm.clone().ok_or_else(|| No::bad("say which machine: vm=ID"))?;
            tokio::task::spawn_blocking(move || monitor_in(crate::vm::state::STATE_DIR, &id, &wanted, &n)).await.unwrap_or_else(|_| Err(No(StatusCode::INTERNAL_SERVER_ERROR, "it stopped unexpectedly".into())))
        }
        other => Err(No::bad(format!("there is no log called {other}: api, kernel or vm"))),
    }
}

/// The address of the member the question is for, if it is not this one:
/// the node that was named, or the one that has the machine.
async fn elsewhere(wanted: &Wanted) -> Result<Option<(String, String)>, No> {
    let Some(cluster) = crate::cluster::current().await else {
        return match wanted.node.as_deref() {
            Some(node) if node != this_node() => Err(No::bad(format!("this node is in no cluster: only {} can be read here", this_node()))),
            _ => Ok(None),
        };
    };
    let member = if let Some(node) = wanted.node.as_deref().filter(|n| !n.is_empty()) {
        Some(crate::registry::member_called(&cluster, node).await.map_err(|e| No::bad(format!("{e:#}")))?)
    } else if wanted.service.as_deref() == Some("vm") {
        match wanted.vm.as_deref().filter(|id| is_an_id(id)) {
            Some(id) => match crate::registry::record(&cluster, id).await {
                Some(record) => cluster.status().members.into_iter().find(|m| m.id == record.owner).map(|m| (m.id, m.addr)),
                None => None,
            },
            None => None,
        }
    } else {
        None
    };
    match member {
        Some((id, addr)) if id != cluster.id() => Ok(Some((crate::timing::name_of(&cluster, id).await, cluster.reach(&addr)))),
        _ => Ok(None),
    }
}

/// `GET /cluster/logs`: this node's own, for another member.
pub async fn for_peers(headers: HeaderMap, Query(wanted): Query<Wanted>) -> Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match of_this_node(wanted).await {
        Ok(said) => Json(said).into_response(),
        Err(no) => no.answer(),
    }
}

/// `GET /api/logs`: what a service of a node said. An administrator's.
pub async fn list(Query(wanted): Query<Wanted>) -> Response {
    let (name, at) = match elsewhere(&wanted).await {
        Err(no) => return no.answer(),
        Ok(None) => {
            return match of_this_node(wanted).await {
                Ok(said) => Json(said).into_response(),
                Err(no) => no.answer(),
            }
        }
        Ok(Some(there)) => there,
    };
    let Some(cluster) = crate::cluster::current().await else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let secret = std::fs::read_to_string(crate::cluster::secret_file()).unwrap_or_default();
    // The node is found: what is passed on is for it and no further.
    let passed = Wanted { node: None, ..wanted };
    let answer = cluster.http().get(format!("{at}/cluster/logs")).query(&passed).header(caiman_cluster::node::SECRET_HEADER, secret.trim()).timeout(Duration::from_secs(25)).send().await;
    match answer {
        Ok(answer) => {
            let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            match answer.json::<Value>().await {
                Ok(said) => (status, Json(said)).into_response(),
                Err(_) => No(StatusCode::BAD_GATEWAY, format!("{name} answered what could not be read")).answer(),
            }
        }
        Err(_) => No(StatusCode::BAD_GATEWAY, format!("{name} is not answering: its logs are read on it, and it cannot be asked now")).answer(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // As nodo-1 of the laboratory wrote it on 2026-12-26: with colours, so
    // the journal gives the message as bytes.
    const COLOURED: &str = "\u{1b}[2m2026-12-26T13:26:45.280590Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mopenraft::core::heartbeat::failure_log\u{1b}[0m\u{1b}[2m:\u{1b}[0m id=3977339700464495 target=3977267601303407 the target replied after 4 failed heartbeats";

    fn entry(message: Value, micros: u64, priority: &str) -> String {
        json!({ "MESSAGE": message, "__REALTIME_TIMESTAMP": micros.to_string(), "PRIORITY": priority }).to_string()
    }

    #[test]
    fn a_line_is_read_without_its_colours() {
        let line = read(COLOURED);
        assert_eq!(line.level, Some(Level::Info));
        assert_eq!(line.at.unwrap().to_rfc3339(), "2026-12-26T13:26:45.280590+00:00");
        assert_eq!(line.text, "openraft::core::heartbeat::failure_log: id=3977339700464495 target=3977267601303407 the target replied after 4 failed heartbeats");
        // What is not written that way is all text.
        assert_eq!(read("thread 'main' panicked at src/main.rs:1"), Line { at: None, level: None, text: "thread 'main' panicked at src/main.rs:1".into() });
        assert_eq!(read("WARN no time here").level, Some(Level::Warn));
    }

    #[test]
    fn the_journal_gives_text_or_bytes_and_both_are_read() {
        let bytes: Vec<u8> = COLOURED.bytes().collect();
        let (micros, line) = of_the_journal(&entry(json!(bytes), 1_798_291_605_280_590, "6"), false).unwrap();
        assert_eq!(micros, 1_798_291_605_280_590);
        assert_eq!((line.level, line.text.starts_with("openraft::")), (Some(Level::Info), true));
        let (_, line) = of_the_journal(&entry(json!("2026-12-26T13:26:43.275663Z  WARN heartbeat failed"), 1, "6"), false).unwrap();
        assert_eq!((line.level, line.text.as_str()), (Some(Level::Warn), "heartbeat failed"));
        // The kernel's lines have the journal's priority for a level.
        let (_, line) = of_the_journal(&entry(json!("kvm: vcpu 0: requested 27 ns lapic timer period limited to 200000 ns"), 2_000_000, "4"), true).unwrap();
        assert_eq!((line.level, line.at.unwrap().timestamp()), (Some(Level::Warn), 2));
        assert!(line.text.starts_with("kvm: vcpu 0"));
        // What systemd says about the unit takes the journal's priority;
        // what the service says with no level keeps none.
        let said_by = |pid: &str, text: &str| of_the_journal(&json!({ "MESSAGE": text, "__REALTIME_TIMESTAMP": "3000000", "PRIORITY": "6", "_PID": pid }).to_string(), false).unwrap().1.level;
        assert_eq!(said_by("1", "Started caiman-api.service - Caiman OS API Server."), Some(Level::Info));
        assert_eq!(said_by("4242", "thread 'main' panicked at src/main.rs:1"), None);
        assert!(of_the_journal("not json", false).is_none());
        assert!(of_the_journal(&json!({ "MESSAGE": null }).to_string(), false).is_none());
    }

    #[test]
    fn the_newest_that_pass_are_kept_oldest_first() {
        let lines: Vec<Line> = ["INFO one", "WARN two disk", "ERROR three disk", "said as it died", "DEBUG four"].iter().map(|l| read(l)).collect();
        let ask = |wanted: Wanted| Narrowed::of(&wanted).ok().unwrap().chosen(lines.clone()).into_iter().map(|l| l.text).collect::<Vec<_>>();
        assert_eq!(ask(Wanted::default()), ["one", "two disk", "three disk", "said as it died", "four"]);
        assert_eq!(ask(Wanted { lines: Some(2), ..Default::default() }), ["said as it died", "four"]);
        assert_eq!(ask(Wanted { level: Some(Level::Warn), ..Default::default() }), ["two disk", "three disk", "said as it died"], "a line with no level stays");
        assert_eq!(ask(Wanted { find: Some("DISK three".into()), ..Default::default() }), ["three disk"]);
        assert!(Narrowed::of(&Wanted { since: Some("soon".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn only_the_id_of_a_machine_names_a_file() {
        assert!(is_an_id("vm-39590f52"));
        for no in ["", "../etc/passwd", "vm-1/..", "vm 1", "a.b"] {
            assert!(!is_an_id(no), "{no}");
        }
        let n = Narrowed::of(&Wanted::default()).ok().unwrap();
        assert!(matches!(monitor_in("/tmp", "../etc/passwd", &Wanted::default(), &n), Err(No(StatusCode::BAD_REQUEST, _))));
        assert!(matches!(monitor_in("/tmp", "vm-never-was", &Wanted::default(), &n), Err(No(StatusCode::NOT_FOUND, _))));
    }

    #[test]
    fn a_monitor_is_read_and_followed_from_where_it_was_left() {
        let dir = std::env::temp_dir().join(format!("caiman-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("vm-1.vmm.log");
        std::fs::write(&file, "2026-12-26T10:00:00Z  INFO caiman_vmm: starting\n2026-12-26T10:00:01Z  WARN caiman_vmm: slow disk\nhalf a li").unwrap();
        let n = Narrowed::of(&Wanted::default()).ok().unwrap();
        let ask = |wanted: &Wanted| monitor_in(dir.to_str().unwrap(), "vm-1", wanted, &n).ok().unwrap();
        let first = ask(&Wanted::default());
        let texts = |said: &Value| said["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(texts(&first), ["caiman_vmm: starting", "caiman_vmm: slow disk"], "the line still being written waits");
        assert_eq!(first["lines"][1]["level"], "warn");
        let cursor = first["cursor"].as_str().unwrap().to_string();
        // Nothing new: nothing, and the same place.
        let again = ask(&Wanted { after: Some(cursor.clone()), ..Default::default() });
        assert_eq!((texts(&again).len(), again["cursor"].as_str()), (0, Some(cursor.as_str())));
        // The line is finished and another comes.
        std::fs::write(&file, "2026-12-26T10:00:00Z  INFO caiman_vmm: starting\n2026-12-26T10:00:01Z  WARN caiman_vmm: slow disk\nhalf a line\n2026-12-26T10:00:02Z ERROR caiman_vmm: gone\n").unwrap();
        let more = ask(&Wanted { after: Some(cursor), ..Default::default() });
        assert_eq!(texts(&more), ["half a line", "caiman_vmm: gone"]);
        // The machine starts again: the file is new and shorter, and is read from its start.
        std::fs::write(&file, "2026-12-26T11:00:00Z  INFO caiman_vmm: starting\n").unwrap();
        let anew = ask(&Wanted { after: more["cursor"].as_str().map(str::to_string), ..Default::default() });
        assert_eq!(texts(&anew), ["caiman_vmm: starting"]);
        assert!(matches!(monitor_in(dir.to_str().unwrap(), "vm-1", &Wanted { after: Some("j12".into()), ..Default::default() }, &n), Err(No(StatusCode::BAD_REQUEST, _))));
    }
}
