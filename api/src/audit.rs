//! Who asked for what, and how it ended.
//!
//! The events tell what happened, in words, and keep the last few hundred.
//! This is the other account: one line for every request that changes
//! something and for every sign-in, whether it was done, refused or
//! failed, with who asked, as what, from where and through which door.
//! It is written at the door of the API, so a route that is added is in
//! it without anyone remembering to write it there.
//!
//! Each node keeps its own, in files that are only added to, one a month,
//! under [`DIR`]. A node with no majority still writes, which is when it
//! matters most. What a request carried is never kept: no password, no
//! secret, no passphrase. Only names.
//!
//! Every line carries the SHA-256 of the line before it, so a line that
//! is changed or taken out of the middle shows: [`check_in`] walks the
//! chain and says where it breaks. It does not show lines taken off the
//! end, nor whole files removed, and root on the node can do both.
//!
//! Files older than [`DAYS`] days are removed, a whole month at a time.

use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use axum::extract::{ConnectInfo, Query};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::Claims;

const DIR: &str = "/var/lib/caiman/audit";
/// How long a month of it is kept, unless CAIMAN_AUDIT_DAYS says.
const DAYS: i64 = 365;
/// Requests of nobody known (no session, a wrong password) noted in one
/// minute, at most: the door is open to anyone, and the disk is not.
const OF_NOBODY_A_MINUTE: u32 = 60;
/// How much of an answer is read to say why it failed.
const WHY_AT_MOST: usize = 16 * 1024;
const SHOWN_AT_MOST: usize = 200;
const LISTED_USUALLY: usize = 200;
const LISTED_AT_MOST: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// It was done.
    Done,
    /// It was not let in: nobody known, or not theirs to ask.
    Refused,
    /// It was let in and did not end well.
    Failed,
}

impl Outcome {
    fn of(status: StatusCode) -> Self {
        match status {
            s if s.is_success() || s.is_redirection() || s.is_informational() => Outcome::Done,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => Outcome::Refused,
            _ => Outcome::Failed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub at: DateTime<Utc>,
    /// The node that was asked.
    pub node: String,
    /// Who asked. For a sign-in that failed, the name that was typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The door they came in by: `local` (the administrator's password),
    /// `node` (root on the node itself), `user`, `source:NAME`, `token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// The address the request came from, as this node saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub method: String,
    pub path: String,
    /// The name of what it is about, where the path only has an ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    pub status: u16,
    pub outcome: Outcome,
    /// Why it was refused or failed, as it was answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The SHA-256 of the line before this one; empty on the first ever.
    #[serde(default)]
    pub prev: String,
}

/// Text that came from outside, fit to be kept in a line: no control
/// characters, and no longer than a name or a reason needs to be.
pub fn shown(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(SHOWN_AT_MOST).collect()
}

fn this_node() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "node".into())
}

fn dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CAIMAN_AUDIT_DIR") {
        return dir.into();
    }
    // The tests of other modules pass through the door too: what they
    // note goes nowhere near a real node's.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("caiman-audit-tests-{}", std::process::id()));
    }
    DIR.into()
}

fn days() -> i64 {
    std::env::var("CAIMAN_AUDIT_DAYS").ok().and_then(|d| d.trim().parse::<i64>().ok()).filter(|d| *d >= 1).unwrap_or(DAYS)
}

fn hash(line: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, line.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The files of `dir`, oldest month first.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|all| all.filter_map(|f| f.ok()).map(|f| f.path()).filter(|p| month_of(p).is_some()).collect())
        .unwrap_or_default();
    files.sort();
    files
}

/// The first day of the month a file is of, by its name: `2026-12.log`.
fn month_of(file: &Path) -> Option<NaiveDate> {
    let name = file.file_name()?.to_str()?.strip_suffix(".log")?;
    let (year, month) = name.split_once('-')?;
    if year.len() != 4 || month.len() != 2 {
        return None;
    }
    NaiveDate::from_ymd_opt(year.parse().ok()?, month.parse().ok()?, 1)
}

fn file_for(dir: &Path, at: DateTime<Utc>) -> PathBuf {
    dir.join(format!("{:04}-{:02}.log", at.year(), at.month()))
}

/// The hash the next line is to carry: that of the last line written, in
/// whichever file it is.
fn last_hash_in(dir: &Path) -> String {
    for file in files_in(dir).into_iter().rev() {
        if let Some(line) = std::fs::read_to_string(&file).ok().and_then(|all| all.lines().rev().find(|l| !l.is_empty()).map(str::to_string)) {
            return hash(&line);
        }
    }
    String::new()
}

/// Add `entry` to the files of `dir`, after the line whose hash is `last`
/// (found on disk when not known yet). Returns the line written.
fn append_in(dir: &Path, last: &mut Option<String>, mut entry: Entry) -> std::io::Result<String> {
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    entry.prev = match last {
        Some(last) => last.clone(),
        None => last_hash_in(dir),
    };
    let line = serde_json::to_string(&entry).map_err(std::io::Error::other)?;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(file_for(dir, entry.at))?;
    file.write_all(format!("{line}\n").as_bytes())?;
    file.sync_data()?;
    *last = Some(hash(&line));
    Ok(line)
}

fn book() -> &'static Mutex<Option<String>> {
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    &LAST
}

/// Note one. It is on disk when this returns. If it cannot be written the
/// request is answered all the same, and the node's own log says so.
pub fn write(entry: Entry) {
    let mut last = book().lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = append_in(&dir(), &mut last, entry) {
        // Whatever was half written, the next line looks at the disk again.
        *last = None;
        tracing::error!("the audit could not be written in {}: {e}", dir().display());
    }
}

/// Whether one more request of nobody known is noted in this minute. The
/// one that goes over says so in place of itself; the rest are dropped.
fn of_nobody(mut entry: Entry) -> Option<Entry> {
    static SEEN: Mutex<(i64, u32)> = Mutex::new((0, 0));
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let minute = entry.at.timestamp() / 60;
    if seen.0 != minute {
        *seen = (minute, 0);
    }
    seen.1 += 1;
    match seen.1 {
        n if n <= OF_NOBODY_A_MINUTE => Some(entry),
        n if n == OF_NOBODY_A_MINUTE + 1 => {
            entry.why = Some(format!("More than {OF_NOBODY_A_MINUTE} requests of nobody known in this minute: the rest of the minute is not noted."));
            Some(entry)
        }
        _ => None,
    }
}

// ---- at the door ------------------------------------------------------------------------

/// A request as it stood at the door, before it was answered.
pub struct Asked {
    at: DateTime<Utc>,
    method: Method,
    path: String,
    from: Option<String>,
    about: Option<String>,
}

fn changes(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// One piece of a disk that is arriving from a linked cluster:
/// `PUT /api/arrivals/ID/disks/DISK/N`.
fn is_a_piece(method: &Method, path: &str) -> bool {
    let mut parts = path.strip_prefix("/api/arrivals/").unwrap_or_default().split('/');
    *method == Method::PUT && parts.next().is_some_and(|id| !id.is_empty()) && parts.next() == Some("disks") && parts.count() == 2
}

/// The machine a path is about, if it is about one: `/api/vms/ID/…`.
fn machine_in(path: &str) -> Option<&str> {
    path.strip_prefix("/api/vms/")?.split('/').next().filter(|id| !id.is_empty())
}

async fn name_of_machine(id: &str) -> Option<String> {
    let cluster = crate::cluster::current().await?;
    crate::registry::record(&cluster, id).await.map(|r| r.name)
}

impl Asked {
    pub fn of<B>(request: &axum::http::Request<B>) -> Self {
        Self {
            at: Utc::now(),
            method: request.method().clone(),
            path: request.uri().path().to_string(),
            from: request.extensions().get::<ConnectInfo<SocketAddr>>().map(|from| from.0.ip().to_string()),
            about: None,
        }
    }

    /// Look up now the name of what is to be changed: once it is deleted
    /// nobody knows it.
    pub async fn named(mut self) -> Self {
        if changes(&self.method) {
            if let Some(id) = machine_in(&self.path) {
                self.about = name_of_machine(id).await;
            }
        }
        self
    }

    fn entry(&self, claims: Option<&Claims>, status: StatusCode, why: Option<String>) -> Entry {
        Entry {
            at: self.at,
            node: this_node(),
            who: claims.map(|c| shown(&c.sub)),
            role: claims.map(|c| c.role.clone()),
            via: claims.map(|c| c.provider.clone()),
            from: self.from.clone(),
            method: self.method.to_string(),
            path: shown(&self.path),
            about: self.about.clone(),
            status: status.as_u16(),
            outcome: Outcome::of(status),
            why: why.map(|w| shown(&w)),
            prev: String::new(),
        }
    }

    /// Nobody known asked, and was sent away. Noted when it was to change
    /// something: a console left open asks to read all night.
    pub fn unknown(&self, why: &str) {
        if changes(&self.method) {
            if let Some(entry) = of_nobody(self.entry(None, StatusCode::UNAUTHORIZED, Some(why.to_string()))) {
                write(entry);
            }
        }
    }

    /// Someone known asked for what is not theirs. Always noted, a read too.
    pub fn refused(&self, claims: &Claims, why: &str) {
        write(self.entry(Some(claims), StatusCode::FORBIDDEN, Some(why.to_string())));
    }

    /// It was let in and answered. Noted when it was to change something.
    pub async fn answered(&self, claims: &Claims, response: Response) -> Response {
        if !changes(&self.method) {
            return response;
        }
        let status = response.status();
        // A disk arrives in thousands of pieces: the offer and the end of an
        // arrival are noted, and of its pieces only the ones that failed.
        if status.is_success() && is_a_piece(&self.method, &self.path) {
            return response;
        }
        let (response, why) = if status.is_client_error() || status.is_server_error() { why_of(response).await } else { (response, None) };
        write(self.entry(Some(claims), status, why));
        response
    }
}

/// The reason an answer gives for not having done it, and the answer as
/// it was. Only a short answer is read: a long one is passed on untouched.
async fn why_of(response: Response) -> (Response, Option<String>) {
    use axum::body::HttpBody;
    let short = response.body().size_hint().upper().is_some_and(|most| most <= WHY_AT_MOST as u64);
    if !short {
        return (response, None);
    }
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, WHY_AT_MOST).await else {
        return (Response::from_parts(parts, axum::body::Body::empty()), None);
    };
    let why = match serde_json::from_slice::<Value>(&bytes) {
        Ok(said) => said["error"].as_str().or(said["message"].as_str()).map(str::to_string),
        Err(_) => std::str::from_utf8(&bytes).ok().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string),
    };
    (Response::from_parts(parts, axum::body::Body::from(bytes)), why)
}

/// Someone signed in, or tried to. `who` is the name as it was typed.
pub fn sign_in(from: Option<SocketAddr>, who: &str, session: Option<&Claims>, status: StatusCode, why: Option<&str>) {
    let entry = Entry {
        at: Utc::now(),
        node: this_node(),
        who: Some(shown(who)).filter(|w| !w.is_empty()),
        role: session.map(|c| c.role.clone()),
        via: session.map(|c| c.provider.clone()),
        from: from.map(|f| f.ip().to_string()),
        method: "POST".into(),
        path: "/auth/token".into(),
        about: None,
        status: status.as_u16(),
        outcome: Outcome::of(status),
        why: why.map(shown),
        prev: String::new(),
    };
    match session {
        Some(_) => write(entry),
        None => {
            if let Some(entry) = of_nobody(entry) {
                write(entry)
            }
        }
    }
}

/// Root on the node itself was given the administrator's session at the
/// door only root may open, or someone else was turned away there.
pub fn at_the_door_of_the_node(who: &str, let_in: bool) {
    let status = if let_in { StatusCode::OK } else { StatusCode::FORBIDDEN };
    write(Entry {
        at: Utc::now(),
        node: this_node(),
        who: Some(who.to_string()),
        role: let_in.then(|| crate::auth::ROLE_ADMIN.to_string()),
        via: Some(crate::auth::PROVIDER_OF_THE_NODE.to_string()),
        from: None,
        method: "POST".into(),
        path: "/auth/bootstrap".into(),
        about: None,
        status: status.as_u16(),
        outcome: Outcome::of(status),
        why: (!let_in).then(|| "Only root on this node comes in with no password".to_string()),
        prev: String::new(),
    });
}

/// The console of a machine was opened, or was not let be. It is a read
/// by its method and a root shell by what it is.
pub fn console(from: Option<SocketAddr>, id: &str, about: Option<String>, claims: Option<&Claims>, status: StatusCode, why: Option<&str>) {
    let entry = Entry {
        at: Utc::now(),
        node: this_node(),
        who: claims.map(|c| shown(&c.sub)),
        role: claims.map(|c| c.role.clone()),
        via: claims.map(|c| c.provider.clone()),
        from: from.map(|f| f.ip().to_string()),
        method: "GET".into(),
        path: shown(&format!("/api/vms/{id}/console/ws")),
        about,
        status: status.as_u16(),
        outcome: Outcome::of(status),
        why: why.map(shown),
        prev: String::new(),
    };
    match claims {
        Some(_) => write(entry),
        None => {
            if let Some(entry) = of_nobody(entry) {
                write(entry)
            }
        }
    }
}

/// The name of a machine for [`console`].
pub async fn machine_named(id: &str) -> Option<String> {
    name_of_machine(id).await
}

// ---- reading it back -----------------------------------------------------------------------

/// What a line could not be read as, or where the chain breaks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Broken {
    pub file: String,
    pub line: usize,
    pub why: String,
}

/// What walking the chain of one node found.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checked {
    pub lines: usize,
    pub files: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<DateTime<Utc>>,
    /// Whether the oldest line kept is the first ever written. If not,
    /// older months were removed, as they are when their time is up.
    pub from_the_start: bool,
    /// The first place where it does not hold, if there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broken: Option<Broken>,
}

/// Walk every line of `dir`, oldest first, and see that each carries the
/// hash of the one before. Stops at the first that does not.
pub fn check_in(dir: &Path) -> Checked {
    let mut found = Checked::default();
    let mut before: Option<String> = None;
    for file in files_in(dir) {
        found.files += 1;
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let all = match std::fs::read_to_string(&file) {
            Ok(all) => all,
            Err(e) => {
                found.broken = Some(Broken { file: name, line: 0, why: format!("the file cannot be read: {e}") });
                return found;
            }
        };
        for (n, line) in all.lines().enumerate().filter(|(_, l)| !l.is_empty()) {
            let broke = |why: &str| Some(Broken { file: name.clone(), line: n + 1, why: why.to_string() });
            let Ok(entry) = serde_json::from_str::<Entry>(line) else {
                found.broken = broke("this line is not an entry of the audit");
                return found;
            };
            match &before {
                Some(before) if *before != entry.prev => {
                    found.broken = broke("this line does not follow the one before it: one of the two was changed, or lines between them were taken out");
                    return found;
                }
                Some(_) => {}
                None => found.from_the_start = entry.prev.is_empty(),
            }
            before = Some(hash(line));
            found.lines += 1;
            found.first.get_or_insert(entry.at);
            found.last = Some(entry.at);
        }
    }
    found
}

/// Every entry kept in `dir`, oldest first. A line that cannot be read is
/// left out here; [`check_in`] is what says so.
fn read_in(dir: &Path, since: Option<DateTime<Utc>>, until: Option<DateTime<Utc>>) -> Vec<Entry> {
    let mut entries = Vec::new();
    for file in files_in(dir) {
        // A month that ends before `since` or starts after `until` has nothing asked for.
        if let Some(month) = month_of(&file) {
            let next = if month.month() == 12 { NaiveDate::from_ymd_opt(month.year() + 1, 1, 1) } else { NaiveDate::from_ymd_opt(month.year(), month.month() + 1, 1) };
            if since.zip(next).is_some_and(|(since, next)| next <= since.date_naive()) || until.is_some_and(|until| month > until.date_naive()) {
                continue;
            }
        }
        if let Ok(all) = std::fs::read_to_string(&file) {
            entries.extend(all.lines().filter_map(|line| serde_json::from_str::<Entry>(line).ok()));
        }
    }
    entries
}

/// Remove the months that ended more than `days` days before `today`.
fn prune_in(dir: &Path, today: NaiveDate, days: i64) -> Vec<String> {
    let mut removed = Vec::new();
    for file in files_in(dir) {
        let Some(month) = month_of(&file) else { continue };
        let next = if month.month() == 12 { NaiveDate::from_ymd_opt(month.year() + 1, 1, 1) } else { NaiveDate::from_ymd_opt(month.year(), month.month() + 1, 1) };
        let Some(next) = next else { continue };
        if (today - next).num_days() >= days && std::fs::remove_file(&file).is_ok() {
            removed.push(file.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string());
        }
    }
    removed
}

/// Keep the audit to its days, for as long as the API runs.
pub async fn run() {
    loop {
        let removed = tokio::task::spawn_blocking(|| prune_in(&dir(), Utc::now().date_naive(), days())).await.unwrap_or_default();
        if !removed.is_empty() {
            crate::events::note(
                crate::events::Level::Info,
                None,
                format!("The audit of this node older than {} days was removed: {}.", days(), removed.join(", ")),
            );
        }
        tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
    }
}

/// What is asked of the list. The times are RFC 3339, a day
/// (`2026-12-26`), or how long ago (`30m`, `24h`, `7d`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Wanted {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    /// Words that must all be somewhere in the entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// A time as it is asked for, at `now`.
pub(crate) fn when(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let text = text.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Some(at.with_timezone(&Utc));
    }
    if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return day.and_hms_opt(0, 0, 0).map(|at| at.and_utc());
    }
    let unit = text.chars().last()?;
    let much: i64 = text[..text.len() - unit.len_utf8()].parse().ok().filter(|m| *m >= 0)?;
    let ago = match unit {
        'm' => chrono::Duration::try_minutes(much),
        'h' => chrono::Duration::try_hours(much),
        'd' => chrono::Duration::try_days(much),
        _ => None,
    }?;
    now.checked_sub_signed(ago)
}

struct Narrowed {
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    who: Option<String>,
    outcome: Option<Outcome>,
    words: Vec<String>,
    limit: usize,
}

fn narrowed(wanted: &Wanted, now: DateTime<Utc>) -> Result<Narrowed, String> {
    let time = |name: &str, text: &Option<String>| match text.as_deref().filter(|t| !t.trim().is_empty()) {
        None => Ok(None),
        Some(text) => when(text, now).map(Some).ok_or_else(|| format!("{name} is not a time: give 2026-12-26, 2026-12-26T10:00:00Z, or how long ago as 30m, 24h or 7d")),
    };
    Ok(Narrowed {
        since: time("since", &wanted.since)?,
        until: time("until", &wanted.until)?,
        who: wanted.who.as_deref().map(str::trim).filter(|w| !w.is_empty()).map(str::to_lowercase),
        outcome: wanted.outcome,
        words: wanted.find.as_deref().unwrap_or_default().split_whitespace().map(str::to_lowercase).collect(),
        limit: wanted.limit.unwrap_or(LISTED_USUALLY).clamp(1, LISTED_AT_MOST),
    })
}

fn is_wanted(entry: &Entry, n: &Narrowed) -> bool {
    if n.since.is_some_and(|since| entry.at < since) || n.until.is_some_and(|until| entry.at > until) {
        return false;
    }
    if n.outcome.is_some_and(|outcome| entry.outcome != outcome) {
        return false;
    }
    if n.who.as_deref().is_some_and(|who| entry.who.as_deref().map(str::to_lowercase).as_deref() != Some(who)) {
        return false;
    }
    if n.words.is_empty() {
        return true;
    }
    let all = [
        entry.who.as_deref(), entry.role.as_deref(), entry.via.as_deref(), entry.from.as_deref(), Some(entry.node.as_str()),
        Some(entry.method.as_str()), Some(entry.path.as_str()), entry.about.as_deref(), entry.why.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_lowercase();
    n.words.iter().all(|word| all.contains(word.as_str()))
}

/// The newest `limit` of what is wanted, newest first.
fn chosen(mut entries: Vec<Entry>, n: &Narrowed) -> Vec<Entry> {
    entries.retain(|entry| is_wanted(entry, n));
    entries.sort_by(|a, b| b.at.cmp(&a.at));
    entries.truncate(n.limit);
    entries
}

fn of_this_node(wanted: &Wanted) -> Result<Value, String> {
    let n = narrowed(wanted, Utc::now())?;
    let entries = chosen(read_in(&dir(), n.since, n.until), &n);
    Ok(json!({ "node": this_node(), "entries": entries }))
}

fn checked_here() -> Value {
    let mut said = serde_json::to_value(check_in(&dir())).unwrap_or_default();
    said["node"] = json!(this_node());
    said
}

/// What every other member answers to `path`, and who did not answer.
async fn of_the_others(path: &str, wanted: Option<&Wanted>, wait: u64) -> (Vec<Value>, Vec<String>) {
    let (mut said, mut missing) = (Vec::new(), Vec::new());
    let Some(cluster) = crate::cluster::current().await else { return (said, missing) };
    let secret = std::fs::read_to_string(crate::cluster::secret_file()).unwrap_or_default();
    let others: Vec<_> = cluster.status().members.into_iter().filter(|m| m.id != cluster.id()).collect();
    let asked = futures::future::join_all(others.iter().map(|member| {
        let mut ask = cluster
            .http()
            .get(format!("{}{path}", cluster.reach(&member.addr)))
            .header(caiman_cluster::node::SECRET_HEADER, secret.trim())
            .timeout(std::time::Duration::from_secs(wait));
        if let Some(wanted) = wanted {
            ask = ask.query(wanted);
        }
        ask.send()
    }))
    .await;
    for (member, answer) in others.iter().zip(asked) {
        let answered = match answer {
            Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
            _ => None,
        };
        match answered {
            Some(answered) => said.push(answered),
            None => missing.push(crate::timing::name_of(&cluster, member.id).await),
        }
    }
    missing.sort();
    (said, missing)
}

fn not_a_member() -> Response {
    StatusCode::FORBIDDEN.into_response()
}

fn bad(why: String) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
}

/// `GET /cluster/audit`: this node's own entries, for another member.
pub async fn for_peers(headers: HeaderMap, Query(wanted): Query<Wanted>) -> Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return not_a_member();
    }
    match tokio::task::spawn_blocking(move || of_this_node(&wanted)).await {
        Ok(Ok(mine)) => Json(mine).into_response(),
        Ok(Err(why)) => bad(why),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `GET /api/audit`: what was asked of every node, newest first, and the
/// nodes that did not answer. An administrator's to read.
pub async fn list(Query(wanted): Query<Wanted>) -> Response {
    let n = match narrowed(&wanted, Utc::now()) {
        Ok(n) => n,
        Err(why) => return bad(why),
    };
    let mine = {
        let wanted = wanted.clone();
        match tokio::task::spawn_blocking(move || of_this_node(&wanted)).await {
            Ok(Ok(mine)) => mine,
            Ok(Err(why)) => return bad(why),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };
    let (mut nodes, missing) = of_the_others("/cluster/audit", Some(&wanted), 10).await;
    nodes.push(mine);
    let mut names: Vec<&str> = nodes.iter().filter_map(|n| n["node"].as_str()).collect();
    names.sort();
    let mut entries: Vec<Entry> = nodes.iter().flat_map(|n| n["entries"].as_array().cloned().unwrap_or_default()).filter_map(|e| serde_json::from_value(e).ok()).collect();
    entries.sort_by(|a, b| b.at.cmp(&a.at));
    entries.truncate(n.limit);
    Json(json!({ "entries": entries, "nodes": names, "missing": missing, "keptDays": days() })).into_response()
}

/// `GET /cluster/audit/verify`: this node's chain, walked, for another member.
pub async fn check_for_peers(headers: HeaderMap) -> Response {
    if !crate::registry::is_from_a_member(&headers).await {
        return not_a_member();
    }
    match tokio::task::spawn_blocking(checked_here).await {
        Ok(mine) => Json(mine).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `GET /api/audit/verify`: every node walks its own chain and says
/// whether it holds, and where it does not.
pub async fn check() -> Response {
    let mine = tokio::task::spawn_blocking(checked_here).await.unwrap_or_else(|_| json!({ "node": this_node() }));
    let (mut nodes, missing) = of_the_others("/cluster/audit/verify", None, 60).await;
    nodes.push(mine);
    nodes.sort_by(|a, b| a["node"].as_str().cmp(&b["node"].as_str()));
    let holds = missing.is_empty() && nodes.iter().all(|n| n["broken"].is_null());
    Json(json!({ "holds": holds, "nodes": nodes, "missing": missing })).into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_pieces_of_an_arrival_are_not_each_a_line() {
        assert!(super::is_a_piece(&axum::http::Method::PUT, "/api/arrivals/arr-1/disks/boot/832"));
        assert!(!super::is_a_piece(&axum::http::Method::POST, "/api/arrivals/arr-1/finish"));
        assert!(!super::is_a_piece(&axum::http::Method::POST, "/api/arrivals"));
        assert!(!super::is_a_piece(&axum::http::Method::DELETE, "/api/arrivals/arr-1"));
        assert!(!super::is_a_piece(&axum::http::Method::PUT, "/api/vms/vm-1/disks/boot/3"));
    }

    use super::*;

    fn place(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn one(at: &str, who: &str, method: &str, path: &str, status: u16) -> Entry {
        let status = StatusCode::from_u16(status).unwrap();
        Entry {
            at: DateTime::parse_from_rfc3339(at).unwrap().with_timezone(&Utc),
            node: "nodo-1".into(),
            who: Some(who.into()),
            role: Some("admin".into()),
            via: Some("local".into()),
            from: Some("10.0.0.9".into()),
            method: method.into(),
            path: path.into(),
            about: None,
            status: status.as_u16(),
            outcome: Outcome::of(status),
            why: None,
            prev: String::new(),
        }
    }

    fn filled(name: &str) -> PathBuf {
        let dir = place(name);
        let mut last = None;
        for (at, who, method, path, status) in [
            ("2026-11-30T23:59:00Z", "admin", "POST", "/api/vms", 201),
            ("2026-12-01T00:00:10Z", "ana", "DELETE", "/api/vms/vm-1", 403),
            ("2026-12-02T08:00:00Z", "ana", "POST", "/auth/token", 200),
            ("2026-12-02T08:05:00Z", "admin", "PUT", "/api/stores/main", 500),
        ] {
            append_in(&dir, &mut last, one(at, who, method, path, status)).unwrap();
        }
        dir
    }

    #[test]
    fn what_is_written_holds_and_is_one_file_a_month() {
        let dir = filled("holds");
        let names: Vec<String> = files_in(&dir).iter().map(|f| f.file_name().unwrap().to_str().unwrap().to_string()).collect();
        assert_eq!(names, ["2026-11.log", "2026-12.log"]);
        let found = check_in(&dir);
        assert_eq!((found.lines, found.files, found.from_the_start, found.broken.clone()), (4, 2, true, None), "{found:?}");
        assert_eq!(std::fs::metadata(dir.join("2026-12.log")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn it_goes_on_after_the_api_starts_again() {
        let dir = filled("again");
        // Nothing remembered: the last line is found on disk.
        append_in(&dir, &mut None, one("2026-12-03T00:00:00Z", "admin", "POST", "/api/vms/vm-1/start", 200)).unwrap();
        let found = check_in(&dir);
        assert_eq!((found.lines, found.broken), (5, None));
    }

    #[test]
    fn a_line_that_was_changed_shows() {
        let dir = filled("changed");
        let file = dir.join("2026-12.log");
        let all = std::fs::read_to_string(&file).unwrap();
        assert!(all.contains("\"who\":\"ana\",\"role\":\"admin\""));
        // Someone makes the refused delete look like somebody else's.
        std::fs::write(&file, all.replacen("\"who\":\"ana\"", "\"who\":\"eva\"", 1)).unwrap();
        let broken = check_in(&dir).broken.expect("it is seen");
        assert_eq!((broken.file.as_str(), broken.line), ("2026-12.log", 2), "the line after the one that was changed says so");
    }

    #[test]
    fn a_line_taken_out_of_the_middle_shows() {
        let dir = filled("taken");
        let file = dir.join("2026-12.log");
        let all = std::fs::read_to_string(&file).unwrap();
        let kept: Vec<&str> = all.lines().enumerate().filter(|(n, _)| *n != 1).map(|(_, l)| l).collect();
        std::fs::write(&file, format!("{}\n", kept.join("\n"))).unwrap();
        let broken = check_in(&dir).broken.expect("it is seen");
        assert_eq!((broken.file.as_str(), broken.line), ("2026-12.log", 2));
    }

    #[test]
    fn a_line_that_is_no_entry_shows() {
        let dir = filled("garbled");
        let file = dir.join("2026-11.log");
        std::fs::write(&file, "not an entry\n").unwrap();
        let broken = check_in(&dir).broken.expect("it is seen");
        assert_eq!((broken.file.as_str(), broken.line), ("2026-11.log", 1));
    }

    #[test]
    fn old_months_go_whole_and_the_rest_still_holds() {
        let dir = filled("old");
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        assert!(prune_in(&dir, today, 365).is_empty(), "nothing is a year old");
        assert!(prune_in(&dir, today, 30).is_empty(), "November ended 19 days ago");
        assert_eq!(prune_in(&dir, today, 19), ["2026-11.log"]);
        let found = check_in(&dir);
        assert_eq!((found.lines, found.from_the_start, found.broken), (3, false, None), "what is left holds, and says it is not from the start");
    }

    #[test]
    fn the_list_is_narrowed_and_newest_first() {
        let dir = filled("list");
        let now = DateTime::parse_from_rfc3339("2026-12-02T09:00:00Z").unwrap().with_timezone(&Utc);
        let ask = |wanted: Wanted| {
            let n = narrowed(&wanted, now).unwrap();
            chosen(read_in(&dir, n.since, n.until), &n).into_iter().map(|e| e.path).collect::<Vec<_>>()
        };
        assert_eq!(ask(Wanted::default()), ["/api/stores/main", "/auth/token", "/api/vms/vm-1", "/api/vms"]);
        assert_eq!(ask(Wanted { who: Some("ANA".into()), ..Default::default() }), ["/auth/token", "/api/vms/vm-1"]);
        assert_eq!(ask(Wanted { outcome: Some(Outcome::Refused), ..Default::default() }), ["/api/vms/vm-1"]);
        assert_eq!(ask(Wanted { outcome: Some(Outcome::Failed), ..Default::default() }), ["/api/stores/main"]);
        assert_eq!(ask(Wanted { find: Some("delete vm-1".into()), ..Default::default() }), ["/api/vms/vm-1"]);
        assert_eq!(ask(Wanted { since: Some("2h".into()), ..Default::default() }), ["/api/stores/main", "/auth/token"]);
        assert_eq!(ask(Wanted { since: Some("2026-12-01".into()), until: Some("2026-12-01T12:00:00Z".into()), ..Default::default() }), ["/api/vms/vm-1"]);
        assert_eq!(ask(Wanted { until: Some("2026-11-30T23:59:30Z".into()), ..Default::default() }), ["/api/vms"]);
        assert_eq!(ask(Wanted { limit: Some(1), ..Default::default() }), ["/api/stores/main"]);
        assert!(narrowed(&Wanted { since: Some("yesterday".into()), ..Default::default() }, now).is_err());
    }

    #[test]
    fn how_it_ended_is_read_from_the_status() {
        for (status, outcome) in [(200, Outcome::Done), (201, Outcome::Done), (204, Outcome::Done), (101, Outcome::Done), (401, Outcome::Refused), (403, Outcome::Refused), (429, Outcome::Refused), (404, Outcome::Failed), (409, Outcome::Failed), (500, Outcome::Failed)] {
            assert_eq!(Outcome::of(StatusCode::from_u16(status).unwrap()), outcome, "{status}");
        }
    }

    #[test]
    fn what_comes_from_outside_is_kept_to_one_short_line() {
        assert_eq!(shown("ana\n{\"who\":\"admin\"}"), "ana{\"who\":\"admin\"}");
        assert_eq!(shown(&"x".repeat(5000)).len(), SHOWN_AT_MOST);
        // And a name with a line break in it cannot make a second line.
        let dir = place("oneline");
        let mut entry = one("2026-12-02T08:00:00Z", "x", "POST", "/auth/token", 401);
        entry.who = Some(shown("eve\n{}"));
        let line = append_in(&dir, &mut None, entry).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(check_in(&dir).lines, 1);
    }

    #[test]
    fn only_what_changes_something_is_noted_when_it_is_answered() {
        assert!(changes(&Method::POST) && changes(&Method::PUT) && changes(&Method::DELETE) && changes(&Method::PATCH));
        assert!(!changes(&Method::GET) && !changes(&Method::HEAD) && !changes(&Method::OPTIONS));
        assert_eq!(machine_in("/api/vms/vm-1/start"), Some("vm-1"));
        assert_eq!(machine_in("/api/vms/vm-1"), Some("vm-1"));
        assert_eq!(machine_in("/api/vms"), None);
        assert_eq!(machine_in("/api/stores/main"), None);
    }

    #[tokio::test]
    async fn the_reason_of_a_failure_is_read_and_the_answer_is_passed_on_whole() {
        let answer = (StatusCode::CONFLICT, Json(json!({ "error": "The machine is running" }))).into_response();
        let (answer, why) = why_of(answer).await;
        assert_eq!(why.as_deref(), Some("The machine is running"));
        let body = axum::body::to_bytes(answer.into_body(), 1024).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["error"], "The machine is running");
    }
}
