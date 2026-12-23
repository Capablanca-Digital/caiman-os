//! `caimanos backup`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[("id", &["id"]), ("machine", &["machineName"]), ("taken", &["taken"]), ("disks", &["diskCount"]), ("size", &["size"]), ("added", &["added"]), ("store", &["store"]), ("by", &["by"]), ("note", &["note"])];
const ONE: &[Column] = &[
    ("id", &["id"]),
    ("machine", &["machineName"]),
    ("machine id", &["machineId"]),
    ("taken", &["taken"]),
    ("by", &["by"]),
    ("on node", &["node"]),
    ("store", &["store"]),
    ("processors", &["cpus"]),
    ("memory MiB", &["memMib"]),
    ("size", &["size"]),
    ("read", &["read"]),
    ("added to the store", &["added"]),
    ("took s", &["seconds"]),
    ("note", &["note"]),
];
const DISKS: &[Column] = &[("disk", &["id"]), ("size", &["size"]), ("pieces", &["chunks"]), ("new", &["newChunks"])];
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
    Show { id: String },
    /// Read every piece of a backup again, to know it can be restored.
    Verify { id: String },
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
    },
    /// The backups, restores and readings again that are going on now,
    /// on every node, and how far each has gone.
    Running,
    /// Call off one of them, by its id as `backup running` gives it. It
    /// stops within a moment and nothing of it is kept.
    #[command(alias = "call-off")]
    Cancel { job: String },
    /// Delete one backup. The others stay whole.
    #[command(alias = "remove")]
    Delete { id: String },
    /// Where backups go.
    #[command(subcommand)]
    Store(Store),
}

#[derive(Subcommand)]
pub enum Store {
    /// The stores of backups, as the node you ask has them.
    #[command(visible_alias = "ls")]
    List,
    /// Add a store of backups: a directory an NFS server exports, empty or
    /// one that was a store of backups before. Not one where machines keep
    /// their disks.
    Add {
        name: String,
        /// Where it is: SERVER:/EXPORT.
        #[arg(long, value_name = "SERVER:/EXPORT")]
        nfs: String,
        /// What it is mounted with, if not vers=4.2,hard,noatime.
        #[arg(long)]
        options: Option<String>,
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

fn for_people(b: &Value) -> Value {
    let mut b = b.clone();
    b["taken"] = json!(taken(&b["takenAt"]));
    for (key, shown) in [("bytes", "size"), ("readBytes", "read"), ("storedBytes", "added")] {
        b[shown] = json!(size(b[key].as_u64().unwrap_or(0)));
    }
    b["diskCount"] = json!(b["disks"].as_array().map(Vec::len).unwrap_or(0));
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
    s["from"] = json!(format!("{}:{}", s["server"].as_str().unwrap_or(""), s["export"].as_str().unwrap_or("")));
    s["ready"] = json!(if s["available"] == json!(true) { "yes" } else { "NO" });
    for (key, shown) in [("totalBytes", "size"), ("freeBytes", "free")] {
        if let Some(bytes) = s[key].as_u64() {
            s[shown] = json!(size(bytes));
        }
    }
    s
}

pub async fn run(run: &mut Run, command: Backup) -> Done {
    match command {
        Backup::Take { vm, to, note } => {
            let found = super::vm::find(run, &vm).await?;
            let (id, name) = (found["id"].as_str().unwrap_or(&vm).to_string(), found["name"].as_str().unwrap_or(&vm).to_string());
            let mut body = json!({});
            if let Some(to) = to { body["store"] = json!(to); }
            if let Some(note) = note { body["note"] = json!(note); }
            let made = run.api.post_long(&format!("/api/vms/{id}/backups"), Some(body)).await?;
            let b = for_people(&made);
            let how = match (made["running"] == json!(true), made["stoppedMs"].as_u64()) {
                (true, Some(ms)) => format!(" It ran meanwhile, and was stopped for {ms} ms."),
                (true, None) => " It was paused, and still is.".to_string(),
                _ => String::new(),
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
        Backup::Show { id } => {
            let found = run.api.get(&format!("/api/backups/{id}")).await?;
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
        Backup::Verify { id } => {
            let read = run.api.post_long(&format!("/api/backups/{id}/verify"), None).await?;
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
        Backup::Restore { id, over: true, disk, .. } => {
            let found = run.api.get(&format!("/api/backups/{id}")).await?;
            let b = for_people(&found);
            let machine = b["machineName"].as_str().unwrap_or("its machine").to_string();
            let which = match &disk {
                Some(disk) => format!("The disk {disk} of {machine}"),
                None => format!("Every disk of {machine} that the backup has"),
            };
            run.confirm(&format!("{which} will be put back as it was {}. What was written there since is lost. This cannot be undone.", b["taken"].as_str().unwrap_or("when the backup was taken")), &machine)?;
            let mut body = json!({ "over": true });
            if let Some(disk) = disk { body["disk"] = json!(disk); }
            let done = run.api.post_long(&format!("/api/backups/{id}/restore"), Some(body)).await?;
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
        Backup::Restore { id, name, store, node, disk, .. } => {
            if disk.is_some() {
                return Err(Fail::usage("One disk alone is put back over the machine the backup was taken of: say --over, without --as."));
            }
            let name = name.unwrap_or_default();
            let mut body = json!({ "name": name });
            if let Some(store) = store { body["storage"] = json!(store); }
            if let Some(node) = node { body["node"] = json!(node); }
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
        Backup::Delete { id } => {
            let found = run.api.get(&format!("/api/backups/{id}")).await?;
            let b = for_people(&found);
            run.confirm(
                &format!("The backup {id} of {}, taken {}, will be deleted. This cannot be undone.", b["machineName"].as_str().unwrap_or("its machine"), b["taken"].as_str().unwrap_or("")),
                &id,
            )?;
            run.api.delete(&format!("/api/backups/{id}")).await?;
            run.out.say(format!("Deleted the backup {id}. The room its pieces take in the store is not given back yet."));
        }
        Backup::Store(Store::List) => {
            let answer = run.api.get("/api/backups/stores").await?;
            let rows: Vec<Value> = answer["stores"].as_array().map(|all| all.iter().map(store_for_people).collect()).unwrap_or_default();
            if rows.is_empty() && run.out.format == Format::Table {
                run.out.say("There is no store of backups yet. Add one with: caimanos backup store add NAME --nfs SERVER:/EXPORT");
            } else {
                run.out.rows(&answer["stores"], &rows, STORES);
            }
        }
        Backup::Store(Store::Add { name, nfs, options }) => {
            let Some((server, export)) = nfs.split_once(":/").map(|(s, e)| (s.to_string(), format!("/{e}"))) else {
                return Err(Fail::usage("Say where it is as SERVER:/EXPORT, such as 10.0.0.5:/srv/backups."));
            };
            let mut body = json!({ "name": name, "server": server, "export": export });
            if let Some(options) = options { body["options"] = json!(options); }
            let made = run.api.post("/api/backups/stores", Some(body)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
            let holds = made["backups"].as_u64().unwrap_or(0);
            run.out.say(format!(
                "Added the store of backups {name} ({server}:{export}). Every node mounts it by itself within half a minute.{}",
                if holds > 0 { format!(" It was one before, and holds {holds} backup(s).") } else { String::new() }
            ));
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
