//! Plans: backups that are taken by themselves, and how many are kept.
//!
//! A plan says which machines, to which store of backups, at what time
//! of which days, and how many of the backups it takes are kept. Plans
//! are kept under `backup/plan/<id>`, in the cluster's record or in this
//! node's file when it is in no cluster.
//!
//! The leader of a cluster with a majority carries a plan out when its
//! time comes (a node in no cluster carries out its own): it asks the
//! node that has each machine for a backup, one machine after another,
//! then deletes the backups of that plan that it no longer keeps, and at
//! the end cleans the store. What it has done for a time is written
//! down under `backup/slot/<id>` after each machine, so a node that
//! becomes leader half way goes on where the other was and repeats
//! nothing. A plan stops no machine: one that cannot be taken as it is,
//! a running one on a store that shares no blocks, is passed over and
//! an event says why.
//!
//! Times are in UTC, as every time Caimanos writes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::alerts::{keep, kept};
use crate::backup_repo::{Backup, There};
use crate::backups::{self, TakeRequest};
use crate::events::{note, Level};
use crate::registry::Refusal;

const KEY: &str = "backup/plan/";
/// How the last time went, whoever asked for it.
const RAN: &str = "backup/ran/";
/// What was done for the plan's last time of its own: what keeps a new
/// leader from doing it again.
const SLOT: &str = "backup/slot/";
const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
/// A plan whose time passed this long ago, with nobody to carry it out,
/// is left for its next time.
const LATE_AT_MOST_HOURS: i64 = 12;
/// What cleaning by itself leaves alone: pieces newer than this.
/// For how many days a plan locks the copies it sends to its second
/// store, when it is not said.
const LOCK_DAYS_AWAY: u32 = 14;
const SETTLED: Duration = Duration::from_secs(24 * 3600);

/// How many of a plan's backups of one machine are kept: the newest
/// `last`, and the newest of each of the last `daily` days, `weekly`
/// weeks and `monthly` months that have one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Keep {
    #[serde(default)]
    pub last: u32,
    #[serde(default)]
    pub daily: u32,
    #[serde(default)]
    pub weekly: u32,
    #[serde(default)]
    pub monthly: u32,
}

impl Default for Keep {
    fn default() -> Self {
        Keep { last: 0, daily: 7, weekly: 4, monthly: 6 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// `bp-1a2b3c4d`.
    pub id: String,
    pub name: String,
    /// `all`, `node:NAME`, or names or ids of machines with commas between.
    pub machines: String,
    /// The store of backups, by its id.
    pub store: String,
    /// `HH:MM`, in UTC.
    pub at: String,
    /// `mon`...`sun`; every day when there is none.
    #[serde(default)]
    pub days: Vec<String>,
    #[serde(default)]
    pub keep: Keep,
    /// A second store, by its id: each backup the plan takes is copied
    /// there once it is taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub also_to: Option<String>,
    /// What is kept in that second store; what `keep` says when not said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_there: Option<Keep>,
    /// For how many days each backup is locked: its copy in the second
    /// store when the plan has one, and the backup itself when not. With
    /// a second store and nothing said it is `LOCK_DAYS_AWAY`; 0 is no lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_days: Option<u32>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    /// When it was last changed: a time that had passed by then is not
    /// made up for.
    pub changed_at: DateTime<Utc>,
}

/// What a plan has done for one of its times.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ran {
    /// The time it was for; none when someone asked for it by hand.
    #[serde(default)]
    slot: Option<DateTime<Utc>>,
    /// Machine id to `done`, `skipped: why` or `failed: why`.
    #[serde(default)]
    machines: BTreeMap<String, String>,
    /// The names those machines had.
    #[serde(default)]
    names: BTreeMap<String, String>,
    /// Machine id to `done` or `failed: why`, for the copy to the plan's
    /// second store.
    #[serde(default)]
    away: BTreeMap<String, String>,
    #[serde(default)]
    finished: Option<DateTime<Utc>>,
}

/// What is asked to make a plan or change one: what is not said stays.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    name: Option<String>,
    machines: Option<String>,
    store: Option<String>,
    at: Option<String>,
    days: Option<Vec<String>>,
    keep: Option<Keep>,
    /// A store's name or id; an empty one takes the second store off.
    also_to: Option<String>,
    keep_there: Option<Keep>,
    lock_days: Option<u32>,
    enabled: Option<bool>,
}

fn refused(e: anyhow::Error) -> Response {
    (crate::registry::status_of(&e), Json(json!({ "error": format!("{e:#}") }))).into_response()
}

fn invalid(why: impl Into<String>) -> Response {
    refused(Refusal::Invalid(why.into()).into())
}

async fn plans() -> Vec<Plan> {
    let mut all: Vec<Plan> = kept(KEY).await.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

async fn ran(under: &str, id: &str) -> Ran {
    kept(&format!("{under}{id}")).await.into_iter().find(|(key, _)| key == &format!("{under}{id}")).and_then(|(_, v)| serde_json::from_value(v).ok()).unwrap_or_default()
}

/// The hour and minute of `HH:MM`.
fn time_of(at: &str) -> Option<(u32, u32)> {
    let (h, m) = at.split_once(':')?;
    let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
    (at.len() == 5 && h < 24 && m < 60).then_some((h, m))
}

/// Why a plan cannot be with the vaults there are, if it cannot.
async fn refused_by_a_vault(plan: &Plan, says_what_is_kept_there: bool) -> Option<String> {
    if backups::is_a_vault(&plan.store).await {
        return Some("the first store of a plan is one of the cluster, where backups are taken: a vault is its second (--also-to)".into());
    }
    if let Some(there) = &plan.also_to {
        if backups::is_encrypted(&plan.store).await && !backups::is_encrypted(there).await {
            return Some("a backup of an encrypted store is not copied to one that is not: the second store of this plan is encrypted too, or the first is not".into());
        }
    }
    match &plan.also_to {
        Some(there) if says_what_is_kept_there && backups::is_a_vault(there).await => {
            Some("a vault keeps each backup until the day of its lock and lets go of it by itself: say for how long with --lock-days, and not --keep-there".into())
        }
        _ => None,
    }
}

/// The plan as asked, or why not. `stores` are the stores of backups
/// there are, (id, name); `others` the names taken.
fn checked(mut plan: Plan, asked: Asked, stores: &[(String, String)], others: &[String]) -> Result<Plan, String> {
    if let Some(name) = asked.name {
        plan.name = name.trim().to_string();
    }
    if plan.name.is_empty() || plan.name.len() > 40 || !plan.name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("a plan's name is 1 to 40 letters, digits, hyphens and underscores".into());
    }
    if others.contains(&plan.name) {
        return Err(format!("there is a plan called {} already", plan.name));
    }
    if let Some(machines) = asked.machines {
        plan.machines = machines.split(',').map(str::trim).filter(|m| !m.is_empty()).collect::<Vec<_>>().join(",");
    }
    if plan.machines.is_empty() {
        return Err("say which machines: all, node:NAME, or their names with commas between".into());
    }
    if plan.machines.starts_with("node:") && (plan.machines.len() == 5 || plan.machines.contains(',')) {
        return Err("the machines of one node are said as node:NAME, and nothing else with it".into());
    }
    if let Some(store) = asked.store {
        plan.store = store.trim().to_string();
    }
    plan.store = match (plan.store.as_str(), stores) {
        ("", [only]) => only.0.clone(),
        ("", []) => return Err("there is no store of backups yet: add one first (caimanos backup store add NAME --nfs SERVER:/EXPORT)".into()),
        ("", _) => return Err(format!("there are {} stores of backups; say which one: {}", stores.len(), stores.iter().map(|s| s.1.as_str()).collect::<Vec<_>>().join(", "))),
        (asked, _) => stores.iter().find(|(id, name)| id == asked || name == asked).map(|s| s.0.clone()).ok_or_else(|| format!("there is no store of backups called {asked}"))?,
    };
    if let Some(at) = asked.at {
        plan.at = at.trim().to_string();
    }
    if time_of(&plan.at).is_none() {
        return Err(format!("the time of a plan is HH:MM in UTC, such as 02:30: {:?} is not", plan.at));
    }
    if let Some(days) = asked.days {
        let mut days: Vec<String> = days.iter().flat_map(|d| d.split(',')).map(|d| d.trim().to_lowercase()).filter(|d| !d.is_empty()).collect();
        if let Some(wrong) = days.iter().find(|d| !DAYS.contains(&d.as_str())) {
            return Err(format!("{wrong:?} is not a day: those are {}", DAYS.join(", ")));
        }
        days.sort_by_key(|d| DAYS.iter().position(|x| x == d));
        days.dedup();
        plan.days = if days.len() == 7 { Vec::new() } else { days };
    }
    if let Some(keep) = asked.keep {
        plan.keep = keep;
    }
    let Keep { last, daily, weekly, monthly } = plan.keep;
    if last + daily + weekly + monthly == 0 {
        return Err("a plan keeps something: say how many of the last, or of how many days, weeks or months".into());
    }
    if [last, daily, weekly, monthly].iter().any(|n| *n > 1000) {
        return Err("a plan keeps at most 1000 of each kind".into());
    }
    if let Some(also) = asked.also_to {
        plan.also_to = match also.trim() {
            "" => None,
            also => Some(stores.iter().find(|(id, name)| id == also || name == also).map(|s| s.0.clone()).ok_or_else(|| format!("there is no store of backups called {also}"))?),
        };
    }
    if plan.also_to.as_deref() == Some(plan.store.as_str()) {
        return Err("the second store of a plan is another one than its first".into());
    }
    if let Some(there) = asked.keep_there {
        plan.keep_there = Some(there);
    }
    if plan.also_to.is_none() {
        if asked.keep_there.is_some() {
            return Err("what is kept there is said of a plan with a second store (--also-to STORE)".into());
        }
        plan.keep_there = None;
    }
    if let Some(Keep { last, daily, weekly, monthly }) = plan.keep_there {
        if last + daily + weekly + monthly == 0 {
            return Err("a plan keeps something in its second store too: say how many of the last, or of how many days, weeks or months".into());
        }
        if [last, daily, weekly, monthly].iter().any(|n| *n > 1000) {
            return Err("a plan keeps at most 1000 of each kind".into());
        }
    }
    if let Some(days) = asked.lock_days {
        if days > backups::LOCK_AT_MOST_DAYS {
            return Err(format!("a plan locks its backups for at most {} days", backups::LOCK_AT_MOST_DAYS));
        }
        plan.lock_days = Some(days);
    }
    if let Some(enabled) = asked.enabled {
        plan.enabled = enabled;
    }
    Ok(plan)
}

/// The time a plan is due for at `now`, if it has one that nobody has to
/// make up for: today's once it has passed, or yesterday's if that is
/// not long ago.
fn due(plan: &Plan, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (h, m) = time_of(&plan.at)?;
    [0, 1].into_iter().find_map(|back| {
        let day = now.date_naive() - chrono::Duration::days(back);
        let at = day.and_hms_opt(h, m, 0)?.and_utc();
        let its_day = plan.days.is_empty() || plan.days.iter().any(|d| d == DAYS[day.weekday().num_days_from_monday() as usize]);
        (its_day && at <= now && now - at < chrono::Duration::hours(LATE_AT_MOST_HOURS) && at >= plan.changed_at).then_some(at)
    })
}

/// When a plan comes next after `now`.
fn next(plan: &Plan, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (h, m) = time_of(&plan.at)?;
    (0..8).find_map(|ahead| {
        let day = now.date_naive() + chrono::Duration::days(ahead);
        let at = day.and_hms_opt(h, m, 0)?.and_utc();
        let its_day = plan.days.is_empty() || plan.days.iter().any(|d| d == DAYS[day.weekday().num_days_from_monday() as usize]);
        (its_day && at > now).then_some(at)
    })
}

/// Which of `backups` (id, when taken), the newest first, are kept.
fn keeps(backups: &[(String, DateTime<Utc>)], keep: Keep) -> BTreeSet<String> {
    let mut kept: BTreeSet<String> = backups.iter().take(keep.last as usize).map(|b| b.0.clone()).collect();
    // The newest of each period, for the periods nearest to now that have one.
    let mut by = |period: &dyn Fn(NaiveDate) -> (i32, u32), many: u32| {
        let mut seen = BTreeSet::new();
        for (id, at) in backups {
            if seen.len() as u32 >= many && !seen.contains(&period(at.date_naive())) {
                break;
            }
            if seen.insert(period(at.date_naive())) {
                kept.insert(id.clone());
            }
        }
    };
    by(&|d| (d.year(), d.ordinal()), keep.daily);
    by(&|d| (d.iso_week().year(), d.iso_week().week()), keep.weekly);
    by(&|d| (d.year(), d.month()), keep.monthly);
    kept
}

/// Whether a plan is of this machine.
fn covers(machines: &str, id: &str, name: &str, node: Option<&str>) -> bool {
    match machines {
        "all" => true,
        one if one.starts_with("node:") => node == Some(&one[5..]),
        names => names.split(',').any(|n| n == id || n == name),
    }
}

/// The machines of a plan now, (id, name), by name.
async fn covered(plan: &Plan) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = match crate::cluster::current().await {
        Some(cluster) => {
            let mut all = Vec::new();
            for r in crate::registry::records(&cluster).await {
                let node = crate::timing::name_of(&cluster, r.owner).await;
                if covers(&plan.machines, &r.id, &r.name, Some(&node)) {
                    all.push((r.id, r.name));
                }
            }
            all
        }
        None => {
            let node = crate::alerts::this_node();
            tokio::task::spawn_blocking(crate::vm::state::VmState::list_all).await.unwrap_or_default().into_iter().filter(|s| covers(&plan.machines, &s.id, &s.name, Some(&node))).map(|s| (s.id, s.name)).collect()
        }
    };
    all.sort_by(|a, b| a.1.cmp(&b.1));
    all
}

/// Whether this node is the one that carries plans out now.
async fn carries_out() -> bool {
    match crate::cluster::current().await {
        Some(cluster) => {
            let status = cluster.status();
            status.leader == Some(status.id) && status.has_quorum
        }
        None => true,
    }
}

/// Plans being carried out by this node, so that none is twice at once.
static CARRYING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

struct Carried(String);

impl Drop for Carried {
    fn drop(&mut self) {
        CARRYING.lock().unwrap().remove(&self.0);
    }
}

/// Write down what was done, with what another node may have written
/// meanwhile for the same time: a machine that either took stays taken.
async fn write_down(plan: &Plan, mine: &Ran) {
    let mut both = mine.clone();
    if mine.slot.is_none() {
        keep(&format!("{RAN}{}", plan.id), serde_json::to_value(&both).ok()).await;
        return;
    }
    let theirs = ran(SLOT, &plan.id).await;
    if theirs.slot == mine.slot {
        for (machine, outcome) in theirs.machines {
            let ours = both.machines.entry(machine).or_insert_with(|| outcome.clone());
            if outcome == "done" {
                *ours = outcome;
            }
        }
        both.names.extend(theirs.names);
        for (machine, outcome) in theirs.away {
            let ours = both.away.entry(machine).or_insert_with(|| outcome.clone());
            if outcome == "done" {
                *ours = outcome;
            }
        }
    }
    keep(&format!("{SLOT}{}", plan.id), serde_json::to_value(&both).ok()).await;
    keep(&format!("{RAN}{}", plan.id), serde_json::to_value(&both).ok()).await;
}

/// Carry a plan out: for the time `slot`, or now because someone asked.
async fn carry_out(plan: Plan, slot: Option<DateTime<Utc>>) {
    if !CARRYING.lock().unwrap().insert(plan.id.clone()) {
        return;
    }
    let _carried = Carried(plan.id.clone());
    let mut done = match slot {
        Some(slot) => {
            let was = ran(SLOT, &plan.id).await;
            if was.slot == Some(slot) && was.finished.is_some() {
                return;
            }
            if was.slot == Some(slot) { was } else { Ran { slot: Some(slot), ..Default::default() } }
        }
        None => Ran::default(),
    };
    for (id, name) in covered(&plan).await {
        if done.machines.contains_key(&id) {
            continue;
        }
        // A leader that is one no longer leaves the rest to the new one.
        if slot.is_some() && !carries_out().await {
            return;
        }
        let asked = TakeRequest { store: Some(plan.store.clone()), note: Some(format!("plan {}", plan.name)), plan: Some(plan.id.clone()), whole: false };
        let answer = backups::take_wherever(id.clone(), asked).await;
        let status = answer.status();
        let said = axum::body::to_bytes(answer.into_body(), 1 << 20).await.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
        let why = said["error"].as_str().unwrap_or("it did not say why").to_string();
        let outcome = match status {
            s if s.is_success() => "done".to_string(),
            StatusCode::CONFLICT | StatusCode::BAD_REQUEST => {
                note(Level::Warn, Some((&id, &name)), format!("Passed over by the plan {}, and not backed up: {why}.", plan.name));
                format!("skipped: {why}")
            }
            _ => {
                note(Level::Error, Some((&id, &name)), format!("The plan {} could not back it up: {why}.", plan.name));
                format!("failed: {why}")
            }
        };
        let taken = outcome == "done";
        done.machines.insert(id.clone(), outcome);
        done.names.insert(id.clone(), name.clone());
        write_down(&plan, &done).await;
        if taken {
            if let (None, Some(days), Some(backup)) = (&plan.also_to, plan.lock_days.filter(|d| *d > 0), said["id"].as_str()) {
                lock_here(&plan, backup, days).await;
            }
            // Sent away before the older ones are deleted here: what is
            // owed to the second store is still here to be sent.
            if plan.also_to.is_some() {
                let sent = send_away(&plan, &id, &name).await;
                done.away.insert(id.clone(), sent);
                write_down(&plan, &done).await;
            }
            thin(&plan, &plan.store, plan.keep, &id, &name).await;
            if let Some(there) = &plan.also_to {
                thin(&plan, there, plan.keep_there.unwrap_or(plan.keep), &id, &name).await;
            }
        }
    }
    let mut cleaned = clean(&plan.store).await;
    if let Some(there) = &plan.also_to {
        cleaned.push_str(&clean(there).await);
    }
    done.finished = Some(Utc::now());
    write_down(&plan, &done).await;
    let count = |what: &str| done.machines.values().filter(|o| o.starts_with(what)).count();
    let (taken, skipped, failed) = (count("done"), count("skipped"), count("failed"));
    let not_sent = done.away.values().filter(|o| o.starts_with("failed")).count();
    let level = if failed + not_sent > 0 { Level::Error } else if skipped > 0 { Level::Warn } else { Level::Info };
    let away = match plan.also_to {
        Some(_) => format!(" Copied to its second store: {} of them, {not_sent} not.", done.away.len() - not_sent),
        None => String::new(),
    };
    note(level, None, format!("The plan {} was carried out: {taken} machine(s) backed up, {skipped} passed over, {failed} failed.{away}{cleaned}", plan.name));
}

/// Lock the backup the plan has just taken, in its own store.
async fn lock_here(plan: &Plan, backup: &str, days: u32) {
    let Ok(repo) = backups::repo_of(&plan.store).await else { return };
    let (backup, until) = (backup.to_string(), Utc::now() + chrono::Duration::days(days as i64));
    let locked = tokio::task::spawn_blocking(move || repo.find(&backup).map(|(_, dir)| repo.lock(&dir, until).is_ok())).await;
    if !matches!(locked, Ok(Some(true))) {
        note(Level::Warn, None, format!("The plan {} could not lock the backup it has just taken for {days} days.", plan.name));
    }
}

/// Copy to the plan's second store the backups of one machine that it
/// owes it: the one just taken, and those before it that did not get
/// there. `done`, or `failed: why`.
async fn send_away(plan: &Plan, id: &str, name: &str) -> String {
    let Some(there) = plan.also_to.clone() else { return "done".into() };
    let (near, far) = match (backups::repo_of(&plan.store).await, backups::repo_of(&there).await) {
        (Ok(near), Ok(far)) => (near, far),
        (Err(e), _) | (_, Err(e)) => {
            note(Level::Error, Some((id, name)), format!("The plan {} backed it up and could not copy the backup to its second store: {e:#}.", plan.name));
            return format!("failed: {e:#}");
        }
    };
    let (plan_id, machine) = (plan.id.clone(), id.to_string());
    let owed = tokio::task::spawn_blocking(move || {
        let mine = |b: &Backup| b.plan.as_deref() == Some(plan_id.as_str());
        let there: Vec<Backup> = far.list(Some(&machine)).into_iter().filter(mine).collect();
        // Those older than the newest that got there are not sent after
        // it: what is kept there may have let them go already.
        let newest = there.iter().map(|b| b.taken_at).max();
        let mut owed: Vec<Backup> = near.list(Some(&machine)).into_iter().filter(mine).filter(|b| newest.is_none_or(|n| b.taken_at > n) && !there.iter().any(|t| t.id == b.id)).collect();
        owed.sort_by_key(|b| b.taken_at);
        owed
    })
    .await
    .unwrap_or_default();
    let days = plan.lock_days.unwrap_or(LOCK_DAYS_AWAY);
    for backup in owed {
        // Counted from when it was taken, so that one sent late is not
        // kept longer than the others.
        let given = There { plan: Some(plan.id.clone()), locked_until: (days > 0).then(|| backup.taken_at + chrono::Duration::days(days as i64)) };
        if let Err(e) = backups::copied(&backup.id, Some(&plan.store), &there, given).await {
            // The event that says why is written by the copy itself.
            return format!("failed: {e:#}");
        }
    }
    "done".into()
}

/// Delete the backups of this plan of one machine, in one of its stores,
/// that it no longer keeps there. A locked one waits for its day.
async fn thin(plan: &Plan, store: &str, keep: Keep, id: &str, name: &str) {
    let Ok(repo) = backups::repo_of(store).await else { return };
    let (plan_id, machine) = (plan.id.clone(), id.to_string());
    let gone = tokio::task::spawn_blocking(move || {
        let (mine, protected): (Vec<Backup>, Vec<Backup>) = repo.list(Some(&machine)).into_iter().filter(|b| b.plan.as_deref() == Some(&plan_id)).partition(|b| !b.protected);
        let stay = keeps(&mine.iter().map(|b| (b.id.clone(), b.taken_at)).collect::<Vec<_>>(), keep);
        let mut gone = 0;
        let now = Utc::now();
        for backup in mine.iter().filter(|b| !stay.contains(&b.id) && b.locked(now).is_none()) {
            if repo.find(&backup.id).is_some_and(|(_, dir)| repo.delete(&dir).is_ok()) {
                gone += 1;
            }
        }
        (gone, stay.len() + protected.len())
    })
    .await;
    if let Ok((gone, stay)) = gone {
        if gone > 0 {
            note(Level::Info, Some((id, name)), format!("The plan {} keeps {stay} of its backups of this machine: {gone} older one(s) were deleted.", plan.name));
        }
    }
}

/// Clean one of the plan's stores; a sentence for the event that says so, or nothing.
async fn clean(store: &str) -> String {
    let Ok(repo) = backups::repo_of(store).await else { return String::new() };
    match tokio::task::spawn_blocking(move || repo.clean(SETTLED, false, &Default::default())).await {
        Ok(Ok(found)) if found.pieces > 0 => format!(" Cleaning a store of it gave back {} MiB.", found.bytes >> 20),
        _ => String::new(),
    }
}

/// Runs for the life of the API: carries out the plans whose time has come.
pub async fn run() {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if !carries_out().await {
            continue;
        }
        let now = Utc::now();
        for plan in plans().await.into_iter().filter(|p| p.enabled) {
            if let Some(slot) = due(&plan, now) {
                carry_out(plan, Some(slot)).await;
            }
        }
    }
}

/// By the id of a machine: its name, and for how many days it has had no
/// backup, where its store could be read.
pub(crate) type Ages = HashMap<String, (String, Option<f64>)>;

/// For the alerts: every machine of a plan that is on, by its id, with
/// its name and for how many days it has had no backup; with `away`, no
/// backup in the second store of a plan that has one. Looked at again
/// every few minutes, as it reads the stores.
pub(crate) async fn ages(away: bool) -> Ages {
    static NEAR: Mutex<Option<(std::time::Instant, Ages)>> = Mutex::new(None);
    static AWAY: Mutex<Option<(std::time::Instant, Ages)>> = Mutex::new(None);
    let last = if away { &AWAY } else { &NEAR };
    if let Some((at, found)) = last.lock().unwrap().as_ref() {
        if at.elapsed() < Duration::from_secs(300) {
            return found.clone();
        }
    }
    let now = Utc::now();
    let mut found = Ages::new();
    for plan in plans().await.into_iter().filter(|p| p.enabled) {
        // Away, only the plans with a second store are asked, and of it.
        let store = match (away, &plan.also_to) {
            (false, _) => plan.store.clone(),
            (true, Some(there)) => there.clone(),
            (true, None) => continue,
        };
        let newest: Option<HashMap<String, DateTime<Utc>>> = match backups::repo_of(&store).await {
            Ok(repo) => tokio::task::spawn_blocking(move || {
                let mut newest = HashMap::new();
                for backup in repo.list(None) {
                    let at = newest.entry(backup.machine_id).or_insert(backup.taken_at);
                    *at = (*at).max(backup.taken_at);
                }
                newest
            })
            .await
            .ok(),
            // A store that cannot be read says nothing of its backups.
            Err(_) => None,
        };
        for (id, name) in covered(&plan).await {
            // Without a backup yet, counted from when the plan was made.
            let days = newest.as_ref().map(|n| (now - n.get(&id).copied().unwrap_or(plan.created_at)).num_seconds().max(0) as f64 / 86400.0);
            let one = found.entry(id).or_insert((name, days));
            one.1 = match (one.1, days) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
    }
    *last.lock().unwrap() = Some((std::time::Instant::now(), found.clone()));
    found
}

// ---- over HTTP -----------------------------------------------------------------------

async fn shown(plan: &Plan, stores: &[(String, String)]) -> Value {
    let mut shown = serde_json::to_value(plan).unwrap_or(json!({}));
    shown["storeName"] = json!(stores.iter().find(|s| s.0 == plan.store).map(|s| s.1.as_str()));
    if let Some(there) = &plan.also_to {
        shown["alsoToName"] = json!(stores.iter().find(|s| s.0 == *there).map(|s| s.1.as_str()));
        shown["keepThere"] = json!(plan.keep_there.unwrap_or(plan.keep));
        // A vault keeps each until the day of its lock, and counts none.
        shown["alsoToVault"] = json!(backups::is_a_vault(there).await);
        shown["lockDays"] = json!(plan.lock_days.unwrap_or(LOCK_DAYS_AWAY));
    }
    shown["next"] = json!(plan.enabled.then(|| next(plan, Utc::now())).flatten());
    shown["carryingOut"] = json!(CARRYING.lock().unwrap().contains(&plan.id));
    let last = ran(RAN, &plan.id).await;
    let count = |what: &str| last.machines.values().filter(|o| o.starts_with(what)).count();
    shown["last"] = json!({ "for": last.slot, "finished": last.finished, "done": count("done"), "skipped": count("skipped"), "failed": count("failed"),
        "sentAway": last.away.values().filter(|o| *o == "done").count(), "notSentAway": last.away.values().filter(|o| *o != "done").count(),
        "machines": last.machines.iter().map(|(id, outcome)| json!({ "id": id, "name": last.names.get(id).unwrap_or(id), "outcome": outcome, "away": last.away.get(id) })).collect::<Vec<_>>() });
    shown
}

/// `GET /api/backups/plans`.
pub async fn list() -> Json<Value> {
    let stores = backups::stores_named().await;
    let mut all = Vec::new();
    for plan in plans().await {
        all.push(shown(&plan, &stores).await);
    }
    Json(json!({ "plans": all }))
}

async fn called(asked: &str) -> Result<Plan, Response> {
    plans().await.into_iter().find(|p| p.id == asked || p.name == asked).ok_or_else(|| invalid(format!("there is no plan called {asked}; see them with: caimanos backup plan list")))
}

/// `POST /api/backups/plans`.
pub async fn add(Json(asked): Json<Asked>) -> Response {
    let now = Utc::now();
    let fresh = Plan {
        id: format!("bp-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
        name: String::new(),
        machines: String::new(),
        store: String::new(),
        at: String::new(),
        days: Vec::new(),
        keep: Keep::default(),
        also_to: None,
        keep_there: None,
        lock_days: None,
        enabled: true,
        created_at: now,
        changed_at: now,
    };
    let stores = backups::stores_named().await;
    let others: Vec<String> = plans().await.into_iter().map(|p| p.name).collect();
    let says = asked.keep_there.is_some();
    let plan = match checked(fresh, asked, &stores, &others) {
        Ok(plan) => plan,
        Err(why) => return invalid(why),
    };
    if let Some(why) = refused_by_a_vault(&plan, says).await {
        return invalid(why);
    }
    if !keep(&format!("{KEY}{}", plan.id), serde_json::to_value(&plan).ok()).await {
        return refused(Refusal::NotNow("the plan could not be written down: the cluster has no majority right now, or this node's disk refused".into()).into());
    }
    note(Level::Info, None, format!("The plan of backups {} was added: {} at {} UTC{}.", plan.name, plan.machines, plan.at, if plan.days.is_empty() { " every day".to_string() } else { format!(" on {}", plan.days.join(", ")) }));
    (StatusCode::CREATED, Json(shown(&plan, &stores).await)).into_response()
}

/// `PUT /api/backups/plans/:id`.
pub async fn change(UrlPath(id): UrlPath<String>, Json(asked): Json<Asked>) -> Response {
    let was = match called(&id).await {
        Ok(plan) => plan,
        Err(no) => return no,
    };
    let stores = backups::stores_named().await;
    let others: Vec<String> = plans().await.into_iter().filter(|p| p.id != was.id).map(|p| p.name).collect();
    let says = asked.keep_there.is_some();
    let mut plan = match checked(was.clone(), asked, &stores, &others) {
        Ok(plan) => plan,
        Err(why) => return invalid(why),
    };
    if let Some(why) = refused_by_a_vault(&plan, says).await {
        return invalid(why);
    }
    if plan != was {
        plan.changed_at = Utc::now();
    }
    if !keep(&format!("{KEY}{}", plan.id), serde_json::to_value(&plan).ok()).await {
        return refused(Refusal::NotNow("the plan could not be written down: the cluster has no majority right now, or this node's disk refused".into()).into());
    }
    note(Level::Info, None, format!("The plan of backups {} was changed.", plan.name));
    Json(shown(&plan, &stores).await).into_response()
}

/// `DELETE /api/backups/plans/:id`. The backups it took stay.
pub async fn remove(UrlPath(id): UrlPath<String>) -> Response {
    let plan = match called(&id).await {
        Ok(plan) => plan,
        Err(no) => return no,
    };
    if !keep(&format!("{KEY}{}", plan.id), None).await {
        return refused(Refusal::NotNow("the plan could not be taken away: the cluster has no majority right now, or this node's disk refused".into()).into());
    }
    keep(&format!("{RAN}{}", plan.id), None).await;
    keep(&format!("{SLOT}{}", plan.id), None).await;
    note(Level::Info, None, format!("The plan of backups {} was removed. The backups it took stay, and nothing deletes them by itself any more.", plan.name));
    Json(json!({ "removed": plan.name, "id": plan.id })).into_response()
}

/// `POST /api/backups/plans/:id/run`: carry it out now, whatever its
/// time. It answers at once; `GET /api/backups/running` and the plan's
/// `last` say how it goes.
pub async fn run_now(UrlPath(id): UrlPath<String>) -> Response {
    let plan = match called(&id).await {
        Ok(plan) => plan,
        Err(no) => return no,
    };
    if CARRYING.lock().unwrap().contains(&plan.id) {
        return refused(Refusal::NotNow(format!("the plan {} is being carried out right now", plan.name)).into());
    }
    let machines = covered(&plan).await.len();
    let name = plan.name.clone();
    crate::events::spawn_for_who_asked(carry_out(plan, None));
    (StatusCode::ACCEPTED, Json(json!({ "started": name, "machines": machines }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    fn plan() -> Plan {
        Plan { id: "bp-1".into(), name: "nightly".into(), machines: "all".into(), store: "bs-1".into(), at: "02:30".into(), days: Vec::new(), keep: Keep::default(), also_to: None, keep_there: None, lock_days: None, enabled: true, created_at: at("2026-12-01T00:00:00Z"), changed_at: at("2026-12-01T00:00:00Z") }
    }

    #[test]
    fn a_plan_is_due_once_its_time_has_passed_and_not_long_after() {
        let p = plan();
        assert_eq!(due(&p, at("2026-12-23T02:29:59Z")), None, "yesterday's is too long ago, today's has not come");
        assert_eq!(due(&p, at("2026-12-23T02:30:00Z")), Some(at("2026-12-23T02:30:00Z")));
        assert_eq!(due(&p, at("2026-12-23T14:29:00Z")), Some(at("2026-12-23T02:30:00Z")));
        assert_eq!(due(&p, at("2026-12-23T14:31:00Z")), None, "nobody carried it out for twelve hours: left for its next time");
        // Late in the day, a leader that comes back after midnight makes up for it.
        let late = Plan { at: "23:00".into(), ..plan() };
        assert_eq!(due(&late, at("2026-12-24T01:00:00Z")), Some(at("2026-12-23T23:00:00Z")));
        // Only on its days: the 23rd of December of 2026 is a Wednesday.
        let some = Plan { days: vec!["mon".into(), "wed".into()], ..plan() };
        assert_eq!(due(&some, at("2026-12-23T03:00:00Z")), Some(at("2026-12-23T02:30:00Z")));
        assert_eq!(due(&some, at("2026-12-24T03:00:00Z")), None);
        assert_eq!(next(&some, at("2026-12-23T03:00:00Z")), Some(at("2026-12-28T02:30:00Z")));
        // A time that had passed when the plan was made or changed is not made up for.
        let new = Plan { changed_at: at("2026-12-23T02:45:00Z"), ..plan() };
        assert_eq!(due(&new, at("2026-12-23T03:00:00Z")), None);
        assert_eq!(next(&new, at("2026-12-23T03:00:00Z")), Some(at("2026-12-24T02:30:00Z")));
    }

    #[test]
    fn what_is_kept_is_the_newest_of_each_day_week_and_month() {
        // Two a day for forty days, the newest first.
        let all: Vec<(String, DateTime<Utc>)> =
            (0..40).flat_map(|d| [(d, 20), (d, 8)]).map(|(d, h)| (format!("d{d}h{h}"), at("2026-12-23T00:00:00Z") - chrono::Duration::days(d) + chrono::Duration::hours(h))).collect();
        let kept = keeps(&all, Keep { last: 3, daily: 0, weekly: 0, monthly: 0 });
        assert_eq!(kept.into_iter().collect::<Vec<_>>(), vec!["d0h20", "d0h8", "d1h20"]);
        let kept = keeps(&all, Keep { last: 0, daily: 3, weekly: 0, monthly: 0 });
        assert_eq!(kept.into_iter().collect::<Vec<_>>(), vec!["d0h20", "d1h20", "d2h20"]);
        // Weeks begin on Monday: the 23rd is a Wednesday, so the newest of
        // the weeks before are the Sundays 20th and 13th.
        let kept = keeps(&all, Keep { last: 0, daily: 0, weekly: 3, monthly: 0 });
        assert_eq!(kept.into_iter().collect::<Vec<_>>(), vec!["d0h20", "d10h20", "d3h20"]);
        // December and the last of November.
        let kept = keeps(&all, Keep { last: 0, daily: 0, weekly: 0, monthly: 2 });
        assert_eq!(kept.into_iter().collect::<Vec<_>>(), vec!["d0h20", "d23h20"]);
        // Together: each rule adds what it keeps.
        let kept = keeps(&all, Keep { last: 1, daily: 2, weekly: 2, monthly: 2 });
        assert_eq!(kept.into_iter().collect::<Vec<_>>(), vec!["d0h20", "d1h20", "d23h20", "d3h20"]);
        assert!(keeps(&[], Keep::default()).is_empty());
    }

    #[test]
    fn a_plan_is_checked_before_it_is_kept() {
        let stores = [("bs-1".to_string(), "copias".to_string())];
        let ask = |text: &str| serde_json::from_str::<Asked>(text).unwrap();
        let blank = || Plan { name: String::new(), machines: String::new(), store: String::new(), at: String::new(), ..plan() };
        let made = checked(blank(), ask(r#"{"name":"nightly","machines":" web , db ","at":"02:30","days":["sun","mon,sun"]}"#), &stores, &[]).unwrap();
        assert_eq!((made.machines.as_str(), made.store.as_str(), made.days.clone()), ("web,db", "bs-1", vec!["mon".to_string(), "sun".to_string()]));
        assert_eq!(made.keep, Keep { last: 0, daily: 7, weekly: 4, monthly: 6 });
        let refused = |text: &str| checked(blank(), ask(text), &stores, &["taken".to_string()]).unwrap_err();
        assert!(refused(r#"{"name":"a b","machines":"all","at":"02:30"}"#).contains("name"));
        assert!(refused(r#"{"name":"taken","machines":"all","at":"02:30"}"#).contains("already"));
        assert!(refused(r#"{"name":"p","at":"02:30"}"#).contains("which machines"));
        assert!(refused(r#"{"name":"p","machines":"node:","at":"02:30"}"#).contains("node:NAME"));
        assert!(refused(r#"{"name":"p","machines":"all","at":"2:30"}"#).contains("HH:MM"));
        assert!(refused(r#"{"name":"p","machines":"all","at":"24:00"}"#).contains("HH:MM"));
        assert!(refused(r#"{"name":"p","machines":"all","at":"02:30","days":["lunes"]}"#).contains("not a day"));
        assert!(refused(r#"{"name":"p","machines":"all","at":"02:30","store":"otra"}"#).contains("no store"));
        assert!(refused(r#"{"name":"p","machines":"all","at":"02:30","keep":{"last":0,"daily":0,"weekly":0,"monthly":0}}"#).contains("keeps something"));
        assert!(checked(blank(), ask(r#"{"name":"p","machines":"all","at":"02:30"}"#), &[], &[]).unwrap_err().contains("no store of backups yet"));
        // Changing one thing leaves the rest.
        let changed = checked(made.clone(), ask(r#"{"enabled":false,"keep":{"last":5}}"#), &stores, &[]).unwrap();
        assert_eq!((changed.enabled, changed.keep, changed.at.as_str()), (false, Keep { last: 5, daily: 0, weekly: 0, monthly: 0 }, "02:30"));
    }

    #[test]
    fn a_plan_takes_a_second_store_that_is_another_one_and_what_it_keeps_there() {
        let stores = [("bs-1".to_string(), "near".to_string()), ("bs-2".to_string(), "far".to_string())];
        let ask = |text: &str| serde_json::from_str::<Asked>(text).unwrap();
        let plain = checked(plan(), ask("{}"), &stores, &[]).unwrap();
        assert_eq!((plain.also_to, plain.keep_there, plain.lock_days), (None, None, None));
        let away = checked(plan(), ask(r#"{"alsoTo":"far","keepThere":{"daily":30,"monthly":12},"lockDays":21}"#), &stores, &[]).unwrap();
        assert_eq!((away.also_to.as_deref(), away.keep_there, away.lock_days), (Some("bs-2"), Some(Keep { last: 0, daily: 30, weekly: 0, monthly: 12 }), Some(21)));
        // Its own store, one there is not, keeping nothing there, and
        // what is kept there with nowhere to keep it.
        assert!(checked(plan(), ask(r#"{"alsoTo":"near"}"#), &stores, &[]).unwrap_err().contains("another one"));
        assert!(checked(plan(), ask(r#"{"alsoTo":"moon"}"#), &stores, &[]).unwrap_err().contains("no store of backups called moon"));
        assert!(checked(plan(), ask(r#"{"alsoTo":"far","keepThere":{}}"#), &stores, &[]).unwrap_err().contains("second store too"));
        assert!(checked(plan(), ask(r#"{"keepThere":{"daily":3}}"#), &stores, &[]).unwrap_err().contains("--also-to"));
        assert!(checked(plan(), ask(r#"{"lockDays":4000}"#), &stores, &[]).is_err());
        // Taken off, what was kept there goes with it; the lock stays the plan's.
        let off = checked(away.clone(), ask(r#"{"alsoTo":""}"#), &stores, &[]).unwrap();
        assert_eq!((off.also_to, off.keep_there, off.lock_days), (None, None, Some(21)));
        // Moving the first store onto the second is refused too.
        assert!(checked(away, ask(r#"{"store":"far"}"#), &stores, &[]).is_err());
    }

    #[test]
    fn a_plan_is_of_all_machines_those_of_a_node_or_those_named() {
        assert!(covers("all", "vm-1", "web", Some("n1")));
        assert!(covers("node:n1", "vm-1", "web", Some("n1")) && !covers("node:n1", "vm-1", "web", Some("n2")));
        assert!(covers("web,db", "vm-1", "web", None) && covers("vm-1", "vm-1", "web", None) && !covers("web,db", "vm-3", "cache", None));
    }
}
