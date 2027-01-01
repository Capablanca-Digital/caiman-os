//! `caimanos backup`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[("id", &["id"]), ("machine", &["machineName"]), ("taken", &["taken"]), ("disks", &["diskCount"]), ("size", &["size"]), ("added", &["added"]), ("store", &["store"]), ("by", &["by"]), ("kept", &["kept"]), ("note", &["note"])];
const ONE: &[Column] = &[
    ("id", &["id"]),
    ("machine", &["machineName"]),
    ("machine id", &["machineId"]),
    ("taken", &["taken"]),
    ("by", &["by"]),
    ("on node", &["node"]),
    ("store", &["store"]),
    ("copied from", &["copiedFrom"]),
    ("processors", &["cpus"]),
    ("memory MiB", &["memMib"]),
    ("size", &["size"]),
    ("read", &["read"]),
    ("added to the store", &["added"]),
    ("took s", &["seconds"]),
    ("note", &["note"]),
    ("plan", &["plan"]),
    ("protected", &["kept"]),
    ("locked until", &["lockedTo"]),
];
const PLANS: &[Column] = &[("id", &["id"]), ("name", &["name"]), ("machines", &["machines"]), ("at UTC", &["at"]), ("days", &["on"]), ("keeps", &["keeps"]), ("store", &["storeName"]), ("also to", &["alsoToName"]), ("state", &["state"]), ("next", &["comes"]), ("last time", &["was"])];
const PLAN: &[Column] = &[("id", &["id"]), ("name", &["name"]), ("machines", &["machines"]), ("at UTC", &["at"]), ("days", &["on"]), ("keeps", &["keeps"]), ("store", &["storeName"]), ("also to", &["alsoToName"]), ("keeps there", &["keepsThere"]), ("locks for", &["locks"]), ("state", &["state"]), ("next", &["comes"]), ("last time", &["was"])];
const OUTCOMES: &[Column] = &[("machine", &["name"]), ("last time", &["outcome"]), ("to the second store", &["away"])];
const DISKS: &[Column] = &[("disk", &["id"]), ("size", &["size"]), ("pieces", &["chunks"]), ("new", &["newChunks"]), ("unwritten taken from", &["since"])];
const RUNNING: &[Column] = &[("id", &["id"]), ("what", &["what"]), ("machine", &["machine"]), ("backup", &["backup"]), ("store", &["store"]), ("node", &["node"]), ("done", &["gone"]), ("since", &["since"]), ("by", &["by"])];
const STORES: &[Column] = &[("id", &["id"]), ("name", &["name"]), ("from", &["from"]), ("ready here", &["ready"]), ("backups", &["backups"]), ("size", &["size"]), ("free", &["free"]), ("why not", &["reason"])];

#[derive(Subcommand)]
pub enum Backup {
    /// Take a backup of a machine now: every disk of it, and what it is
    /// made of. A stopped machine is taken as it is. A running one is
    /// stopped for a moment while its disks' blocks are shared with a
    /// copy, where its store can do that, and what is kept is its disks at
    /// that moment, as after a power cut. It waits until the backup is
    /// whole, which takes as long as reading its disks; `backup running`
    /// in another terminal says how far it has gone.
    Take {
        /// The machine, by its name or its id.
        vm: String,
        /// The store of backups, when there is more than one.
        #[arg(long, value_name = "STORE")]
        to: Option<String>,
        /// A line to remember it by.
        #[arg(long)]
        note: Option<String>,
        /// Read every disk whole, whatever was noted as written since
        /// the backup before. Slower, and the same backup: for when the
        /// notes are in doubt.
        #[arg(long)]
        whole: bool,
    },
    /// The backups there are, the newest first.
    #[command(visible_alias = "ls")]
    List {
        /// Only those of this machine, by its name or its id. One that no
        /// longer exists is found by the name it had.
        vm: Option<String>,
        #[arg(long)]
        store: Option<String>,
    },
    /// One backup, and its disks.
    Show {
        id: String,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// Read every piece of a backup again, to know it can be restored.
    Verify {
        id: String,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// Copy a backup to another store of backups, where it is the same
    /// backup under the same id: a second one somewhere else, taken
    /// without reading the machine's disks again. Only the pieces that
    /// store does not have yet are sent, each held to what it was when
    /// the backup was taken. It waits until all of it is there; stopped
    /// half way, asking again sends the rest.
    Copy {
        id: String,
        /// The store of backups it is copied to.
        #[arg(long, value_name = "STORE")]
        to: String,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// Make a new machine of a backup (--as NAME), and start it, as any
    /// new machine is: the machine it was taken of is not touched, and if
    /// that one is running with an address set inside it, the two will
    /// have the same. Or put the disks of the machine it was taken of
    /// back as the backup has them (--over): that machine must be
    /// stopped, and what its disks held since is gone.
    Restore {
        id: String,
        /// The name of the machine that is made.
        #[arg(long = "as", value_name = "NAME", required_unless_present = "over", conflicts_with = "over")]
        name: Option<String>,
        /// Put the disks of the machine the backup was taken of back as
        /// the backup has them, instead of making a new machine.
        #[arg(long, conflicts_with_all = ["store", "node"])]
        over: bool,
        /// With --over, only this disk: boot, disk-1...
        #[arg(long)]
        disk: Option<String>,
        /// The store its disks go to, or `local` for the node's own disk.
        #[arg(long)]
        store: Option<String>,
        /// The node that makes it.
        #[arg(long)]
        node: Option<String>,
        /// Make it even if its node is left past the cluster's limits.
        /// For an administrator of the cluster.
        #[arg(long, conflicts_with = "over")]
        force: bool,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// The backups, restores and readings again that are going on now,
    /// on every node, and how far each has gone.
    Running,
    /// Call off one of them, by its id as `backup running` gives it. It
    /// stops within a moment and nothing of it is kept.
    #[command(alias = "call-off")]
    Cancel { job: String },
    /// Delete one backup. The others stay whole. The room it took comes
    /// back when its store is cleaned: `backup store clean`, or by itself
    /// after a plan is carried out.
    #[command(alias = "remove")]
    Delete {
        id: String,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// Protect a backup: no plan deletes it, and nobody does until
    /// `backup unprotect`.
    Protect {
        id: String,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// Lock a backup: nobody deletes it from Caimanos for that many days
    /// from now, whatever their role and whatever a plan keeps. A lock is
    /// made longer and never shorter, and nothing takes it off. It holds
    /// against Caimanos, not against whoever is root where the store is.
    Lock {
        id: String,
        #[arg(long, value_name = "N")]
        days: u32,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// Take the protection off a backup.
    Unprotect {
        id: String,
        /// The store of backups it is in, where it is in more than one.
        #[arg(long, value_name = "STORE")]
        from: Option<String>,
    },
    /// Backups that are taken by themselves, and how many are kept.
    #[command(subcommand)]
    Plan(Plan),
    /// Where backups go.
    #[command(subcommand)]
    Store(Store),
    /// The key that the backups in an encrypted store are sealed with.
    #[command(subcommand)]
    Key(Key),
}

#[derive(Subcommand)]
pub enum Key {
    /// Make the cluster's key of backups. It is kept in the cluster and
    /// never shown. Write it out next, with `backup key export`: a key
    /// that is lost takes every encrypted backup with it. On a cluster
    /// that has one already, make a new one to take its place: it does
    /// once it is written out, and the one before is kept to open what
    /// it sealed.
    New,
    /// Whether the cluster has a key of backups, and when it was last
    /// written out. Never the key itself.
    Show,
    /// Write the key out to a file sealed with a passphrase, to be kept
    /// away from the cluster. The passphrase is asked for twice at the
    /// terminal. That file and its passphrase open every encrypted backup
    /// of this cluster, and are the only way back to them if the cluster
    /// is lost.
    Export {
        /// The file to write. One that is there is not written over.
        #[arg(long, value_name = "FILE")]
        to: std::path::PathBuf,
        /// Read the passphrase from standard input, once.
        #[arg(long)]
        passphrase_stdin: bool,
    },
    /// Give the cluster the keys of a file that `backup key export`
    /// wrote, on this cluster or on another. The passphrase is asked for.
    Import {
        file: std::path::PathBuf,
        /// Read the passphrase from standard input.
        #[arg(long)]
        passphrase_stdin: bool,
    },
}

#[derive(clap::Args)]
pub struct Keeps {
    /// Keep the newest N backups of each machine.
    #[arg(long, value_name = "N")]
    keep_last: Option<u32>,
    /// Keep the newest backup of each of the last N days that have one. 7 if nothing is said.
    #[arg(long, value_name = "N")]
    keep_daily: Option<u32>,
    /// The same for weeks, which begin on Monday. 4 if nothing is said.
    #[arg(long, value_name = "N")]
    keep_weekly: Option<u32>,
    /// The same for months. 6 if nothing is said.
    #[arg(long, value_name = "N")]
    keep_monthly: Option<u32>,
}

/// A second store for a plan, what is kept there and the lock.
#[derive(clap::Args)]
pub struct Away {
    /// A second store of backups: each backup of the plan is copied there
    /// once it is taken. `none` takes it off a plan that had one.
    #[arg(long, value_name = "STORE")]
    also_to: Option<String>,
    /// What is kept in the second store, when it is not what is kept in
    /// the first: last=N,daily=N,weekly=N,monthly=N, those that are wanted.
    #[arg(long, value_name = "WHAT")]
    keep_there: Option<String>,
    /// Lock each backup for N days from when it is taken: its copy in the
    /// second store, or the backup itself in a plan without one. 14 if
    /// nothing is said and there is a second store; 0 for no lock.
    #[arg(long, value_name = "N")]
    lock_days: Option<u32>,
}

impl Away {
    fn put_in(&self, body: &mut Value) -> Result<(), Fail> {
        if let Some(also) = &self.also_to {
            body["alsoTo"] = json!(if also == "none" { "" } else { also.as_str() });
        }
        if let Some(said) = &self.keep_there {
            let mut keep = json!({ "last": 0, "daily": 0, "weekly": 0, "monthly": 0 });
            for part in said.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                match part.split_once('=').and_then(|(key, n)| Some((key.trim(), n.trim().parse::<u32>().ok()?))) {
                    Some((key @ ("last" | "daily" | "weekly" | "monthly"), n)) => keep[key] = json!(n),
                    _ => return Err(Fail::usage(format!("--keep-there is said as last=N,daily=N,weekly=N,monthly=N, and {part:?} is not one of those."))),
                }
            }
            body["keepThere"] = keep;
        }
        if let Some(days) = self.lock_days {
            body["lockDays"] = json!(days);
        }
        Ok(())
    }
}

impl Keeps {
    /// What was said, over what there was: what is not said stays.
    fn over(&self, was: &Value) -> Option<Value> {
        let said = [self.keep_last, self.keep_daily, self.keep_weekly, self.keep_monthly];
        if said.iter().all(Option::is_none) {
            return None;
        }
        let mut keep = json!({});
        for (key, said) in ["last", "daily", "weekly", "monthly"].into_iter().zip(said) {
            keep[key] = json!(said.map(u64::from).or(was[key].as_u64()).unwrap_or(0));
        }
        Some(keep)
    }
}

#[derive(Subcommand)]
pub enum Plan {
    /// The plans there are, when each comes next and how its last time went.
    #[command(visible_alias = "ls")]
    List,
    /// One plan, and what it did with each machine the last time.
    Show { plan: String },
    /// Add a plan. When its time comes, each of its machines is backed
    /// up, one after another, by the node that has it; then the backups
    /// of this plan that it no longer keeps are deleted, and the store is
    /// cleaned. A plan stops no machine: a running one whose store cannot
    /// share blocks is passed over, and an event says so.
    Add {
        name: String,
        /// all, node:NAME, or names of machines with commas between.
        #[arg(long, value_name = "WHICH")]
        machines: String,
        /// The time of day, in UTC: 02:30.
        #[arg(long, value_name = "HH:MM")]
        at: String,
        /// Only on these days: mon,tue,wed,thu,fri,sat,sun. Every day if not said.
        #[arg(long, value_delimiter = ',')]
        days: Vec<String>,
        /// The store of backups, when there is more than one.
        #[arg(long, value_name = "STORE")]
        to: Option<String>,
        #[command(flatten)]
        keeps: Keeps,
        #[command(flatten)]
        away: Away,
    },
    /// Change a plan: what is not said stays as it was.
    Edit {
        plan: String,
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        #[arg(long, value_name = "WHICH")]
        machines: Option<String>,
        #[arg(long, value_name = "HH:MM")]
        at: Option<String>,
        /// mon,tue...; `every` for every day.
        #[arg(long, value_delimiter = ',')]
        days: Vec<String>,
        #[arg(long, value_name = "STORE")]
        to: Option<String>,
        #[command(flatten)]
        keeps: Keeps,
        #[command(flatten)]
        away: Away,
    },
    /// Switch a plan on again.
    Enable { plan: String },
    /// Switch a plan off: it is kept, and does nothing.
    Disable { plan: String },
    /// Carry a plan out now, whatever its time. It answers at once:
    /// `backup running` and `backup plan show` say how it goes.
    Run { plan: String },
    /// Remove a plan. The backups it took stay, and nothing deletes them
    /// by itself any more.
    #[command(alias = "delete")]
    Remove { plan: String },
}

#[derive(Subcommand)]
pub enum Store {
    /// Give back the room of the backups that were deleted: take away the
    /// pieces that no backup names any more. Not while a backup is being
    /// taken to that store.
    Clean {
        name: String,
        /// Only say what would go.
        #[arg(long)]
        dry_run: bool,
        /// Leave alone the pieces newer than this many hours. 24 if not
        /// said: a piece that new may be of a backup this node does not
        /// see whole yet.
        #[arg(long, value_name = "HOURS")]
        older_than: Option<f64>,
    },
    /// The stores of backups, as the node you ask has them.
    #[command(visible_alias = "ls")]
    List,
    /// Add a store of backups: a directory an NFS server exports, empty or
    /// one that was a store of backups before (--nfs), or a vault on a
    /// machine of its own (--vault, with --fingerprint and --token-file).
    /// Not a store where machines keep their disks.
    Add {
        name: String,
        /// Where it is: SERVER:/EXPORT.
        #[arg(long, value_name = "SERVER:/EXPORT", required_unless_present = "vault", conflicts_with = "vault")]
        nfs: Option<String>,
        /// A vault (caiman-vault) instead: https://ADDRESS:PORT. Backups
        /// are copied to it and nothing in Caimanos deletes from it.
        #[arg(long, value_name = "https://ADDRESS:PORT", requires_all = ["fingerprint", "token_file"])]
        vault: Option<String>,
        /// The fingerprint of the vault's certificate, as `caiman-vault
        /// fingerprint` prints it there.
        #[arg(long, value_name = "SHA256", requires = "vault")]
        fingerprint: Option<String>,
        /// A file with this cluster's token on the vault, as `caiman-vault
        /// token add` printed it there. The token is not shown again.
        #[arg(long, value_name = "FILE", requires = "vault")]
        token_file: Option<std::path::PathBuf>,
        /// What it is mounted with, if not vers=4.2,hard,noatime.
        #[arg(long)]
        options: Option<String>,
        /// Encrypted: every piece and what is said of each machine is
        /// sealed on the node with the cluster's key of backups before it
        /// leaves, so whoever reads the server's disk or the wire reads
        /// nothing. From its first day and for good; the key must have
        /// been written out once (`backup key export`).
        #[arg(long)]
        encrypted: bool,
    },
    /// Take a store of backups off the list. What it holds stays on its
    /// server, and comes back if it is added again.
    #[command(alias = "delete")]
    Remove { name: String },
}

/// "1.5 GiB", "340 MiB".
fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{} MiB", b >> 20),
        b => format!("{} KiB", b.div_ceil(1024)),
    }
}

/// "2026-12-22 23:10 UTC" of the moment as the API writes it.
fn taken(at: &Value) -> String {
    match at.as_str() {
        Some(at) if at.len() >= 16 => format!("{} UTC", at[..16].replace('T', " ")),
        _ => String::new(),
    }
}

/// `?store=NAME` when a store was named.
fn in_store(from: &Option<String>) -> String {
    from.as_deref().map(|store| format!("?store={}", store.replace(' ', "%20"))).unwrap_or_default()
}

fn for_people(b: &Value) -> Value {
    let mut b = b.clone();
    b["taken"] = json!(taken(&b["takenAt"]));
    for (key, shown) in [("bytes", "size"), ("readBytes", "read"), ("storedBytes", "added")] {
        b[shown] = json!(size(b[key].as_u64().unwrap_or(0)));
    }
    b["diskCount"] = json!(b["disks"].as_array().map(Vec::len).unwrap_or(0));
    if b["keyMissing"] == json!(true) {
        b["machineName"] = json!(format!("(sealed, {} missing)", b["key"].as_str().unwrap_or("its key")));
    }
    b["kept"] = json!(match (b["protected"] == json!(true), b["locked"] == json!(true)) {
        (true, true) => "protected, locked",
        (true, false) => "protected",
        (false, true) => "locked",
        _ => "",
    });
    if b["lockedUntil"].is_string() {
        b["lockedTo"] = json!(format!("{}{}", taken(&b["lockedUntil"]), if b["locked"] == json!(true) { "" } else { " (over)" }));
    }
    b
}

/// How far a job has gone: "1.2 GiB of 6.0 GiB (20 %)", or pieces.
fn gone(job: &Value) -> String {
    let (done, total) = (job["done"].as_u64().unwrap_or(0), job["total"].as_u64().unwrap_or(0));
    let said = match job["unit"].as_str() {
        Some("pieces") => format!("{done} of {total} pieces"),
        _ => format!("{} of {}", size(done), size(total)),
    };
    let off = if job["calledOff"] == json!(true) { ", called off" } else { "" };
    match total {
        0 => format!("starting{off}"),
        _ => format!("{said} ({} %){off}", done.min(total) * 100 / total),
    }
}

fn job_for_people(job: &Value) -> Value {
    let mut job = job.clone();
    job["gone"] = json!(gone(&job));
    job["since"] = json!(taken(&job["startedAt"]));
    job
}

fn store_for_people(s: &Value) -> Value {
    let mut s = s.clone();
    s["from"] = match s["url"].as_str() {
        Some(url) => json!(format!("vault {url}{}", if s["encrypted"] == json!(true) { ", encrypted" } else { "" })),
        None => json!(format!("{}:{}{}", s["server"].as_str().unwrap_or(""), s["export"].as_str().unwrap_or(""), if s["encrypted"] == json!(true) { ", encrypted" } else { "" })),
    };
    s["ready"] = json!(if s["available"] == json!(true) { "yes" } else { "NO" });
    for (key, shown) in [("totalBytes", "size"), ("freeBytes", "free")] {
        if let Some(bytes) = s[key].as_u64() {
            s[shown] = json!(size(bytes));
        }
    }
    s
}

fn plan_for_people(p: &Value) -> Value {
    let mut p = p.clone();
    p["on"] = json!(match p["days"].as_array() {
        Some(days) if !days.is_empty() => days.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(","),
        _ => "every day".to_string(),
    });
    let keep = &p["keep"];
    let kept: Vec<String> = [("last", "last"), ("daily", "days"), ("weekly", "weeks"), ("monthly", "months")].into_iter().filter_map(|(key, word)| keep[key].as_u64().filter(|n| *n > 0).map(|n| format!("{n} {word}"))).collect();
    p["keeps"] = json!(kept.join(", "));
    if p["alsoToName"].is_string() || p["alsoTo"].is_string() {
        let keep = &p["keepThere"];
        let kept: Vec<String> = [("last", "last"), ("daily", "days"), ("weekly", "weeks"), ("monthly", "months")].into_iter().filter_map(|(key, word)| keep[key].as_u64().filter(|n| *n > 0).map(|n| format!("{n} {word}"))).collect();
        p["keepsThere"] = json!(if p["alsoToVault"] == json!(true) { "each until its lock's day".to_string() } else { kept.join(", ") });
    }
    p["locks"] = json!(match p["lockDays"].as_u64() {
        Some(0) | None => "no lock".to_string(),
        Some(1) => "1 day".to_string(),
        Some(days) => format!("{days} days"),
    });
    p["state"] = json!(match (p["carryingOut"] == json!(true), p["enabled"] == json!(true)) {
        (true, _) => "running now",
        (_, true) => "on",
        _ => "off",
    });
    p["comes"] = json!(taken(&p["next"]));
    let last = &p["last"];
    p["was"] = json!(match (last["finished"].as_str(), last["done"].as_u64(), last["skipped"].as_u64(), last["failed"].as_u64()) {
        (Some(_), Some(done), Some(skipped), Some(failed)) => format!("{}: {done} done, {skipped} passed over, {failed} failed", taken(&last["finished"])),
        (None, Some(done), ..) if !last["machines"].as_array().is_none_or(Vec::is_empty) => format!("at it: {done} done so far"),
        _ => "never".to_string(),
    });
    p
}

/// What a plan does with its second store and its lock, for a sentence.
fn away_words(p: &Value) -> String {
    if let (Some(there), true) = (p["alsoToName"].as_str(), p["alsoToVault"] == json!(true)) {
        return format!(
            " Each backup is copied to the vault {there} too, which keeps each copy for {} from when it was taken, or for its own least time if that is longer, and then lets go of it by itself.",
            p["locks"].as_str().filter(|_| p["lockDays"].as_u64().unwrap_or(0) > 0).unwrap_or("its own least time")
        );
    }
    match (p["alsoToName"].as_str(), p["lockDays"].as_u64().unwrap_or(0)) {
        (Some(there), 0) => format!(" Each backup is copied to the store {there} too, which keeps {}, with no lock.", p["keepsThere"].as_str().unwrap_or("")),
        (Some(there), _) => format!(" Each backup is copied to the store {there} too, which keeps {}; each copy there is locked for {} from when it was taken.", p["keepsThere"].as_str().unwrap_or(""), p["locks"].as_str().unwrap_or("")),
        (None, 0) => String::new(),
        (None, _) => format!(" Each backup is locked for {} from when it is taken.", p["locks"].as_str().unwrap_or("")),
    }
}

async fn plan_called(run: &mut Run, asked: &str) -> Result<Value, Fail> {
    let answer = run.api.get("/api/backups/plans").await?;
    answer["plans"].as_array().into_iter().flatten().find(|p| p["id"] == json!(asked) || p["name"] == json!(asked)).cloned().ok_or_else(|| Fail::other(format!("There is no plan called {asked}. See them with: caimanos backup plan list")))
}

async fn plan(run: &mut Run, command: Plan) -> Done {
    match command {
        Plan::List => {
            let answer = run.api.get("/api/backups/plans").await?;
            let rows: Vec<Value> = answer["plans"].as_array().map(|all| all.iter().map(plan_for_people).collect()).unwrap_or_default();
            if rows.is_empty() && run.out.format == Format::Table {
                run.out.say("There are no plans yet. Add one with: caimanos backup plan add NAME --machines all --at 02:30");
            } else {
                run.out.rows(&answer["plans"], &rows, PLANS);
            }
        }
        Plan::Show { plan } => {
            let found = plan_called(run, &plan).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&found);
                return Ok(());
            }
            run.out.one(&plan_for_people(&found), PLAN);
            let outcomes: Vec<Value> = found["last"]["machines"].as_array().cloned().unwrap_or_default();
            if !outcomes.is_empty() {
                run.out.rows(&json!(outcomes), &outcomes, OUTCOMES);
            }
        }
        Plan::Add { name, machines, at, days, to, keeps, away } => {
            let mut body = json!({ "name": name, "machines": machines, "at": at });
            if !days.is_empty() { body["days"] = json!(days); }
            if let Some(to) = to { body["store"] = json!(to); }
            if let Some(keep) = keeps.over(&json!({})) { body["keep"] = keep; }
            away.put_in(&mut body)?;
            let made = run.api.post("/api/backups/plans", Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
            let p = plan_for_people(&made);
            run.out.say(format!(
                "The plan {} is added: {} at {} UTC, {}, to the store {}. It keeps {}.{} It comes next at {}.",
                p["name"].as_str().unwrap_or(""), p["machines"].as_str().unwrap_or(""), p["at"].as_str().unwrap_or(""), p["on"].as_str().unwrap_or(""), p["storeName"].as_str().unwrap_or(""), p["keeps"].as_str().unwrap_or(""), away_words(&p), p["comes"].as_str().unwrap_or("")
            ));
        }
        Plan::Edit { plan, name, machines, at, days, to, keeps, away } => {
            let was = plan_called(run, &plan).await?;
            let mut body = json!({});
            if let Some(name) = name { body["name"] = json!(name); }
            if let Some(machines) = machines { body["machines"] = json!(machines); }
            if let Some(at) = at { body["at"] = json!(at); }
            if days.iter().any(|d| d == "every") { body["days"] = json!([]); } else if !days.is_empty() { body["days"] = json!(days); }
            if let Some(to) = to { body["store"] = json!(to); }
            if let Some(keep) = keeps.over(&was["keep"]) { body["keep"] = keep; }
            away.put_in(&mut body)?;
            if body.as_object().is_some_and(|b| b.is_empty()) {
                return Err(Fail::usage("Say what to change: --name, --machines, --at, --days, --to, --also-to, --keep-there, --lock-days or one of --keep-last, --keep-daily, --keep-weekly, --keep-monthly."));
            }
            let now = run.api.put(&format!("/api/backups/plans/{}", was["id"].as_str().unwrap_or(&plan)), Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&now);
            }
            let p = plan_for_people(&now);
            run.out.say(format!(
                "The plan {} is changed: {} at {} UTC, {}, to the store {}. It keeps {}.{}",
                p["name"].as_str().unwrap_or(""), p["machines"].as_str().unwrap_or(""), p["at"].as_str().unwrap_or(""), p["on"].as_str().unwrap_or(""), p["storeName"].as_str().unwrap_or(""), p["keeps"].as_str().unwrap_or(""), away_words(&p)
            ));
        }
        Plan::Enable { plan } => {
            let was = plan_called(run, &plan).await?;
            run.api.put(&format!("/api/backups/plans/{}", was["id"].as_str().unwrap_or(&plan)), Some(json!({ "enabled": true }))).await?;
            run.out.say(format!("The plan {plan} is on."));
        }
        Plan::Disable { plan } => {
            let was = plan_called(run, &plan).await?;
            run.api.put(&format!("/api/backups/plans/{}", was["id"].as_str().unwrap_or(&plan)), Some(json!({ "enabled": false }))).await?;
            run.out.say(format!("The plan {plan} is off: it is kept, and does nothing until `caimanos backup plan enable {plan}`."));
        }
        Plan::Run { plan } => {
            let was = plan_called(run, &plan).await?;
            let said = run.api.post(&format!("/api/backups/plans/{}/run", was["id"].as_str().unwrap_or(&plan)), None).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&said);
            }
            run.out.say(format!("The plan {plan} is being carried out now, for {} machine(s). See how it goes with: caimanos backup running, and caimanos backup plan show {plan}", said["machines"]));
        }
        Plan::Remove { plan } => {
            let was = plan_called(run, &plan).await?;
            run.api.delete(&format!("/api/backups/plans/{}", was["id"].as_str().unwrap_or(&plan))).await?;
            run.out.say(format!("The plan {plan} is removed. The backups it took stay, and nothing deletes them by itself any more."));
        }
    }
    Ok(())
}

pub async fn run(run: &mut Run, command: Backup) -> Done {
    match command {
        Backup::Plan(command) => return plan(run, command).await,
        Backup::Protect { id, from } => {
            let now = run.api.put(&format!("/api/backups/{id}{}", in_store(&from)), Some(json!({ "protected": true }))).await?;
            run.out.say(format!("The backup {id} of {} is protected: no plan deletes it, and nobody does until `caimanos backup unprotect {id}`.", now["machineName"].as_str().unwrap_or("its machine")));
        }
        Backup::Lock { id, days, from } => {
            let now = run.api.post(&format!("/api/backups/{id}/lock{}", in_store(&from)), Some(json!({ "days": days }))).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&now);
            }
            run.out.say(format!(
                "The backup {id} of {} in the store {} is locked until {}: nobody deletes it from Caimanos before, and that cannot be taken back.",
                now["machineName"].as_str().unwrap_or("its machine"),
                now["store"].as_str().unwrap_or(""),
                taken(&now["lockedUntil"])
            ));
        }
        Backup::Unprotect { id, from } => {
            let now = run.api.put(&format!("/api/backups/{id}{}", in_store(&from)), Some(json!({ "protected": false }))).await?;
            run.out.say(format!("The backup {id} of {} is protected no longer.", now["machineName"].as_str().unwrap_or("its machine")));
        }
        Backup::Take { vm, to, note, whole } => {
            let found = super::vm::find(run, &vm).await?;
            let (id, name) = (found["id"].as_str().unwrap_or(&vm).to_string(), found["name"].as_str().unwrap_or(&vm).to_string());
            let mut body = json!({});
            if let Some(to) = to { body["store"] = json!(to); }
            if let Some(note) = note { body["note"] = json!(note); }
            if whole { body["whole"] = json!(true); }
            let made = run.api.post_long(&format!("/api/vms/{id}/backups"), Some(body)).await?;
            let b = for_people(&made);
            let how = match (made["running"] == json!(true), made["stoppedMs"].as_u64()) {
                (true, Some(ms)) => format!(" It ran meanwhile, and was stopped for {ms} ms."),
                (true, None) => " It was paused, and still is.".to_string(),
                _ => String::new(),
            };
            let by_notes = made["disks"].as_array().is_some_and(|d| d.iter().any(|d| d["since"].is_string()));
            let how = match (by_notes, made["compared"].as_u64(), made["missed"].as_u64().unwrap_or(0)) {
                (true, _, _) => format!(" Only what was written since the backup before was read: {}.{how}", b["read"].as_str().unwrap_or("")),
                (false, Some(_), missed) if missed > 0 => format!(
                    " Its disks were read whole, and {missed} piece(s) had been written without being noted: the backup is whole, and from now on the backups of {name} to this store read its disks whole. This is a fault of Caimanos: report it.{how}"
                ),
                (false, Some(pieces), _) => format!(" Its disks were read whole, and the {pieces} piece(s) noted as not written were as the backup before has them.{how}"),
                _ => how,
            };
            run.out.say(format!(
                "Backed up {name} to the store {}: {} in {} disk(s), {} added to the store, in {} s. It is {}.{how}",
                b["store"].as_str().unwrap_or(""),
                b["size"].as_str().unwrap_or(""),
                b["diskCount"],
                b["added"].as_str().unwrap_or(""),
                b["seconds"].as_f64().unwrap_or(0.0).round(),
                b["id"].as_str().unwrap_or("")
            ));
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
        }
        Backup::List { vm, store } => {
            let mut asked = Vec::new();
            if let Some(vm) = &vm {
                // By the name it has now, if it is still there; as given otherwise.
                let id = match super::vm::find(run, vm).await {
                    Ok(found) => found["id"].as_str().unwrap_or(vm).to_string(),
                    Err(_) => vm.clone(),
                };
                asked.push(format!("vm={id}"));
            }
            if let Some(store) = &store {
                asked.push(format!("store={store}"));
            }
            let query = if asked.is_empty() { String::new() } else { format!("?{}", asked.join("&")) };
            let answer = run.api.get(&format!("/api/backups{query}")).await?;
            let rows: Vec<Value> = answer["backups"].as_array().map(|all| all.iter().map(for_people).collect()).unwrap_or_default();
            if rows.is_empty() && run.out.format == Format::Table {
                run.out.say(match &vm {
                    Some(vm) => format!("There is no backup of {vm}."),
                    None => "There are no backups yet. Take one with: caimanos backup take MACHINE".to_string(),
                });
            } else {
                run.out.rows(&answer["backups"], &rows, LIST);
            }
            for unread in answer["unread"].as_array().into_iter().flatten() {
                run.out.say(format!("NOT READ: the store {}: {}.", unread["store"].as_str().unwrap_or("?"), unread["reason"].as_str().unwrap_or("it did not say why")));
            }
        }
        Backup::Copy { id, to, from } => {
            let mut body = json!({ "to": to });
            if let Some(from) = from { body["from"] = json!(from); }
            let done = run.api.post_long(&format!("/api/backups/{id}/copy"), Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&done);
            }
            run.out.say(format!(
                "Copied the backup {id} of {} from the store {} to the store {}: {} of its {} pieces were sent, {}, in {} s. It is the same backup in both.",
                done["backup"]["machineName"].as_str().unwrap_or("its machine"),
                done["from"].as_str().unwrap_or("?"),
                done["backup"]["store"].as_str().unwrap_or(&to),
                done["sentChunks"],
                done["chunks"],
                size(done["sentBytes"].as_u64().unwrap_or(0)),
                done["seconds"].as_f64().unwrap_or(0.0)
            ));
        }
        Backup::Show { id, from } => {
            let found = run.api.get(&format!("/api/backups/{id}{}", in_store(&from))).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&found);
                return Ok(());
            }
            run.out.one(&for_people(&found), ONE);
            let disks: Vec<Value> = found["disks"]
                .as_array()
                .map(|all| {
                    all.iter()
                        .map(|d| {
                            let mut d = d.clone();
                            d["size"] = json!(size(d["bytes"].as_u64().unwrap_or(0)));
                            d
                        })
                        .collect()
                })
                .unwrap_or_default();
            run.out.rows(&found["disks"], &disks, DISKS);
        }
        Backup::Verify { id, from } => {
            let read = run.api.post_long(&format!("/api/backups/{id}/verify{}", in_store(&from)), None).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&read);
            }
            let of = format!("{} of {}", id, read["backup"]["machineName"].as_str().unwrap_or("its machine"));
            if read["whole"] == json!(true) {
                run.out.say(format!("The backup {of} is whole: {} pieces, {}, read again in {} s.", read["chunks"], size(read["bytes"].as_u64().unwrap_or(0)), read["seconds"].as_f64().unwrap_or(0.0).round()));
            } else {
                let lists = read["listsChanged"].as_array().map(|l| l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                return Err(Fail::other(format!(
                    "The backup {of} is DAMAGED and cannot be restored whole: {} piece(s) missing, {} changed{}.",
                    read["missingCount"],
                    read["damagedCount"],
                    if lists.is_empty() { String::new() } else { format!(", and the list of pieces of {lists} is not the one it was taken with") }
                )));
            }
        }
        Backup::Restore { id, over: true, disk, from, .. } => {
            let found = run.api.get(&format!("/api/backups/{id}{}", in_store(&from))).await?;
            let b = for_people(&found);
            let machine = b["machineName"].as_str().unwrap_or("its machine").to_string();
            let which = match &disk {
                Some(disk) => format!("The disk {disk} of {machine}"),
                None => format!("Every disk of {machine} that the backup has"),
            };
            run.confirm(&format!("{which} will be put back as it was {}. What was written there since is lost. This cannot be undone.", b["taken"].as_str().unwrap_or("when the backup was taken")), &machine)?;
            let mut body = json!({});
            if let Some(disk) = disk { body["disk"] = json!(disk); }
            if let Some(from) = from { body["from"] = json!(from); }
            let done = run.api.post_long(&format!("/api/backups/{id}/restore-over"), Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&done);
            }
            let disks = done["disks"].as_array().map(|d| d.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            run.out.say(format!("Put {disks} of {machine} back as the backup {id} has them: {} written. It is stopped: caimanos vm start {machine}", size(done["writtenBytes"].as_u64().unwrap_or(0))));
        }
        Backup::Running => {
            let answer = run.api.get("/api/backups/running").await?;
            let rows: Vec<Value> = answer["running"].as_array().map(|all| all.iter().map(job_for_people).collect()).unwrap_or_default();
            if rows.is_empty() && run.out.format == Format::Table {
                run.out.say("No backup, restore or reading again is going on.");
            } else {
                run.out.rows(&answer["running"], &rows, RUNNING);
            }
            for node in answer["missing"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                run.out.say(format!("NOT ANSWERING: {node}; what it is doing is not here."));
            }
        }
        Backup::Cancel { job } => {
            let said = run.api.delete(&format!("/api/backups/running/{job}")).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&said);
            }
            run.out.say(format!("Called off {job}: the {} of {} on {}. Nothing of it is kept.", said["what"].as_str().unwrap_or("work"), said["machine"].as_str().unwrap_or("its machine"), said["node"].as_str().unwrap_or("its node")));
        }
        Backup::Restore { id, name, store, node, disk, from, force, .. } => {
            if disk.is_some() {
                return Err(Fail::usage("One disk alone is put back over the machine the backup was taken of: say --over, without --as."));
            }
            let name = name.unwrap_or_default();
            let mut body = json!({ "name": name });
            if let Some(store) = store { body["storage"] = json!(store); }
            if let Some(node) = node { body["node"] = json!(node); }
            if let Some(from) = from { body["from"] = json!(from); }
            if force { body["force"] = json!(true); }
            let made = run.api.post_long(&format!("/api/backups/{id}/restore"), Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
            run.out.say(format!(
                "Restored the backup {id} as the new machine {} ({}), on {}. It was started.",
                made["name"].as_str().unwrap_or(&name),
                made["id"].as_str().unwrap_or("?"),
                made["node"].as_str().or(made["nodeName"].as_str()).unwrap_or("this node")
            ));
        }
        Backup::Delete { id, from } => {
            let found = run.api.get(&format!("/api/backups/{id}{}", in_store(&from))).await?;
            let b = for_people(&found);
            run.confirm(
                &format!("The backup {id} of {}, taken {}, will be deleted from the store {}. This cannot be undone.", b["machineName"].as_str().unwrap_or("its machine"), b["taken"].as_str().unwrap_or(""), b["store"].as_str().unwrap_or("it is in")),
                &id,
            )?;
            run.api.delete(&format!("/api/backups/{id}{}", in_store(&from))).await?;
            run.out.say(format!("Deleted the backup {id}. The room it took comes back when its store is cleaned: by itself after a plan is carried out, or with `caimanos backup store clean`."));
        }
        Backup::Key(command) => return key(run, command).await,
        Backup::Store(Store::List) => {
            let answer = run.api.get("/api/backups/stores").await?;
            let rows: Vec<Value> = answer["stores"].as_array().map(|all| all.iter().map(store_for_people).collect()).unwrap_or_default();
            if rows.is_empty() && run.out.format == Format::Table {
                run.out.say("There is no store of backups yet. Add one with: caimanos backup store add NAME --nfs SERVER:/EXPORT");
            } else {
                run.out.rows(&answer["stores"], &rows, STORES);
            }
        }
        Backup::Store(Store::Add { name, vault: Some(url), fingerprint, token_file, encrypted, .. }) => {
            let file = token_file.unwrap_or_default();
            let token = std::fs::read_to_string(&file).map_err(|e| Fail::usage(format!("The token file {} could not be read: {e}.", file.display())))?;
            let mut body = json!({ "name": name, "vault": { "url": url, "fingerprint": fingerprint.unwrap_or_default(), "token": token.trim() } });
            if encrypted { body["encrypted"] = json!(true); }
            let made = run.api.post("/api/backups/stores", Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
            let holds = made["backups"].as_u64().unwrap_or(0);
            run.out.say(format!(
                "Added the vault at {url} as the {}store of backups {name}. It keeps each backup for {} days at the least, and nothing in Caimanos deletes from it.{}{} Copy to it with `caimanos backup copy ID --to {name}`, or give it to a plan with --also-to {name}.",
                if encrypted { "encrypted " } else { "" },
                made["minLockDays"],
                if encrypted { format!(" What goes to it is sealed with the key {} before it leaves the cluster: the vault cannot read it, and neither can this cluster without that key.", made["key"].as_str().unwrap_or("?")) } else { String::new() },
                if holds > 0 { format!(" It holds {holds} backup(s) of this cluster already.") } else { String::new() }
            ));
        }
        Backup::Store(Store::Add { name, nfs, options, encrypted, .. }) => {
            let nfs = nfs.unwrap_or_default();
            let Some((server, export)) = nfs.split_once(":/").map(|(s, e)| (s.to_string(), format!("/{e}"))) else {
                return Err(Fail::usage("Say where it is as SERVER:/EXPORT, such as 10.0.0.5:/srv/backups."));
            };
            let mut body = json!({ "name": name, "server": server, "export": export });
            if let Some(options) = options { body["options"] = json!(options); }
            if encrypted { body["encrypted"] = json!(true); }
            let made = run.api.post("/api/backups/stores", Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
            let holds = made["backups"].as_u64().unwrap_or(0);
            run.out.say(format!(
                "Added the {}store of backups {name} ({server}:{export}). Every node mounts it by itself within half a minute.{}{}",
                if encrypted { "encrypted " } else { "" },
                if holds > 0 { format!(" It was one before, and holds {holds} backup(s).") } else { String::new() },
                if encrypted { format!(" What goes to it is sealed with the key {}: without that key, written out and kept away from the cluster, its backups are lost with the cluster.", made["key"].as_str().unwrap_or("?")) } else { String::new() }
            ));
        }
        Backup::Store(Store::Clean { name, dry_run, older_than }) => {
            let mut body = json!({ "dry": dry_run });
            if let Some(hours) = older_than { body["olderThanHours"] = json!(hours); }
            let found = run.api.post_long(&format!("/api/backups/stores/{name}/clean"), Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&found);
            }
            let (pieces, room) = (found["pieces"].as_u64().unwrap_or(0), size(found["bytes"].as_u64().unwrap_or(0)));
            let young = match found["tooNew"].as_u64().unwrap_or(0) {
                0 => String::new(),
                n => format!(" {n} more that no backup names were left: they are newer than {} h.", older_than.unwrap_or(24.0)),
            };
            run.out.say(match (dry_run, pieces) {
                (_, 0) => format!("The store {name} has nothing to give back: every piece old enough is of some backup ({} in use).{young}", found["inUse"]),
                (true, _) => format!("Cleaning the store {name} would take away {pieces} piece(s) that no backup names and give back {room}. Nothing was taken away.{young}"),
                (false, _) => format!("Cleaned the store {name}: {pieces} piece(s) that no backup names were taken away, {room} given back, in {} s.{young}", found["seconds"].as_f64().unwrap_or(0.0).round()),
            });
        }
        Backup::Store(Store::Remove { name }) => {
            run.confirm(&format!("The store of backups {name} will be taken off the list. What it holds stays on its server."), &name)?;
            run.api.delete(&format!("/api/backups/stores/{name}")).await?;
            run.out.say(format!("Removed the store of backups {name}. Its backups stay on the server, and come back if it is added again."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_reads_as_a_person_says_it() {
        let b = for_people(&json!({ "takenAt": "2026-12-22T23:10:05.123Z", "bytes": 6u64 << 30, "readBytes": 700u64 << 20, "storedBytes": 2048, "disks": [{}, {}] }));
        assert_eq!(b["taken"], json!("2026-12-22 23:10 UTC"));
        assert_eq!((b["size"].as_str(), b["read"].as_str(), b["added"].as_str()), (Some("6.0 GiB"), Some("700 MiB"), Some("2 KiB")));
        assert_eq!(b["diskCount"], json!(2));
        assert_eq!(gone(&json!({ "done": 3u64 << 30, "total": 6u64 << 30, "unit": "bytes" })), "3.0 GiB of 6.0 GiB (50 %)");
        assert_eq!(gone(&json!({ "done": 10, "total": 40, "unit": "pieces", "calledOff": true })), "10 of 40 pieces (25 %), called off");
        assert_eq!(gone(&json!({ "done": 0, "total": 0 })), "starting");
        let s = store_for_people(&json!({ "server": "10.0.0.5", "export": "/srv/b", "available": false }));
        assert_eq!((s["from"].as_str(), s["ready"].as_str()), (Some("10.0.0.5:/srv/b"), Some("NO")));
    }
}

/// What the cluster says of its key of backups, for people.
fn key_said(key: &Value) -> String {
    if key["exists"] != json!(true) {
        return "The cluster has no key of backups. Make one with: caimanos backup key new".into();
    }
    let out = match key["exportedAt"].as_str() {
        Some(at) => format!("It was last written out {}{}.", taken(&json!(at)), key["exportedBy"].as_str().map(|by| format!(" by {by}")).unwrap_or_default()),
        None => "It was NEVER written out: if the cluster is lost, so is every encrypted backup. Write it out with: caimanos backup key export --to FILE".into(),
    };
    let older: Vec<&str> = key["older"].as_array().map(|a| a.iter().filter_map(|k| k["id"].as_str()).collect()).unwrap_or_default();
    let kept = if older.is_empty() { String::new() } else { format!(" It keeps {} too, to open what was sealed before.", older.join(", ")) };
    let waits = key["next"].as_str().map(|next| format!(" A new key, {next}, waits to be written out: it takes the place of this one when it is (caimanos backup key export --to FILE).")).unwrap_or_default();
    format!("The cluster's key of backups is {}, made {}. {out}{kept}{waits}", key["id"].as_str().unwrap_or("?"), taken(&key["createdAt"]))
}

async fn key(run: &mut Run, command: Key) -> Done {
    match command {
        Key::New => {
            let made = run.api.post("/api/backups/key", None).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
            run.out.say(match made["next"].as_str() {
                Some(next) => format!(
                    "Made a new key of backups, {next}. It is not in use yet: backups are sealed with {} until the new one is written out with `caimanos backup key export --to FILE`. From then on they are sealed with {next}; the one before is kept, to open what it sealed. The file written then holds both, and takes the place of any file written before.",
                    made["id"].as_str().unwrap_or("?")
                ),
                None => format!(
                    "Made the cluster's key of backups, {}. It is kept in the cluster and never shown. Write it out now with `caimanos backup key export --to FILE`, and keep that file and its passphrase away from the cluster: a key that is lost takes every encrypted backup with it.",
                    made["id"].as_str().unwrap_or("?")
                ),
            });
        }
        Key::Show => {
            let key = run.api.get("/api/backups/key").await?;
            if run.out.format != Format::Table {
                run.out.whatever(&key);
            }
            run.out.say(key_said(&key));
        }
        Key::Export { to, passphrase_stdin } => {
            if to.exists() {
                return Err(Fail::usage(format!("{} is there already, and is not written over: give another name.", to.display())));
            }
            let passphrase = super::auth::secret("A passphrase for the file, of 12 characters or more: ", passphrase_stdin)?;
            if !passphrase_stdin && super::auth::secret("The same again: ", false)? != passphrase {
                return Err(Fail::usage("The two were not the same. Nothing was written."));
            }
            let out = run.api.post("/api/backups/key/export", Some(json!({ "passphrase": passphrase }))).await?;
            let file = out["file"].as_str().ok_or_else(|| Fail::usage("The cluster gave no file."))?;
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let mut made = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&to).map_err(|e| Fail::usage(format!("{} could not be written: {e}.", to.display())))?;
                made.write_all(file.as_bytes()).and_then(|()| made.sync_all()).map_err(|e| Fail::usage(format!("{} could not be written: {e}.", to.display())))?;
            }
            if run.out.format != Format::Table {
                run.out.whatever(&out["key"]);
            }
            run.out.say(format!(
                "Wrote the key of backups {} to {}, sealed with the passphrase. Keep that file and the passphrase away from the cluster, and not together: the two open every encrypted backup of this cluster, and are the only way back to them if the cluster is lost. Neither is kept anywhere else.",
                out["key"]["id"].as_str().unwrap_or("?"),
                to.display()
            ));
        }
        Key::Import { file, passphrase_stdin } => {
            let text = std::fs::read_to_string(&file).map_err(|e| Fail::usage(format!("{} could not be read: {e}.", file.display())))?;
            let passphrase = super::auth::secret("The passphrase the file was sealed with: ", passphrase_stdin)?;
            let out = run.api.post("/api/backups/key/import", Some(json!({ "file": text, "passphrase": passphrase }))).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&out);
            }
            let added: Vec<&str> = out["added"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            run.out.say(match added.is_empty() {
                true => format!("The cluster had every key of that file already. {}", key_said(&out["key"])),
                false => format!("Took in {} from {}. {}", added.join(", "), file.display(), key_said(&out["key"])),
            });
        }
    }
    Ok(())
}
