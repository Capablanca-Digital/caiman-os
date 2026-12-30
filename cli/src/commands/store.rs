//! `caimanos store …`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{self, Done, Fail};
use crate::output::Column;
use crate::Run;

const LIST: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("protocol", &["protocol"]),
    ("from", &["from"]),
    ("mounted by", &["mountedBy"]),
    ("ready on", &["ready"]),
    ("size", &["size"]),
    ("free", &["free"]),
];

const ONE: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("protocol", &["protocol"]),
    ("from", &["from"]),
    ("options", &["options"]),
    ("mounted by", &["mountedBy"]),
    ("path on every node", &["path"]),
    ("ready on", &["ready"]),
    ("size", &["size"]),
    ("free", &["free"]),
];

/// The nodes of a replicated store.
const POOLS: &[Column] = &[("node", &["node"]), ("disk", &["device"]), ("for copies", &["size"]), ("promised", &["promised"]), ("left", &["left"]), ("DRBD", &["drbd"]), ("why not", &["reason"])];

const NODES: &[Column] = &[("node", &["node"]), ("ready", &["isReady"]), ("free", &["free"]), ("why not", &["reason"])];

#[derive(Subcommand)]
pub enum Store {
    /// Every store of the cluster: the places, seen by all nodes, where the
    /// disks of machines that any node may run are kept.
    #[command(visible_alias = "ls")]
    List,
    /// One store, by name or id, and how it stands on each node.
    Show { store: String },
    /// Add a store. Every node mounts it by itself, now and each time it
    /// starts.
    #[command(subcommand)]
    Add(Add),
    /// Remove a store that holds no machine and no volume. Every node
    /// unmounts it; what is on the server stays as it is.
    #[command(visible_alias = "rm")]
    Remove { store: String },
    /// The disks that nodes give a replicated store.
    #[command(subcommand)]
    Pool(Pool),
}

#[derive(Subcommand)]
pub enum Pool {
    /// A node gives a replicated store one of its disks, whole, to keep
    /// copies of volumes on.
    Add {
        /// The replicated store, by name or id.
        store: String,
        /// The node that has the disk.
        #[arg(long)]
        node: String,
        /// The disk, by its path on that node: /dev/sdb.
        #[arg(long, value_name = "PATH")]
        device: String,
        /// Destroy what the disk holds, if it holds something. Asks for
        /// the path again.
        #[arg(long)]
        erase: bool,
    },
    /// A node takes its disk back from a replicated store, when it keeps
    /// no copy on it.
    #[command(visible_alias = "rm")]
    Remove {
        store: String,
        #[arg(long)]
        node: String,
    },
}

#[derive(Subcommand)]
pub enum Add {
    /// An NFS export.
    Nfs {
        /// Lower-case letters, digits and hyphens.
        #[arg(long)]
        name: String,
        /// The server's name or address.
        #[arg(long)]
        server: String,
        /// The path it exports: /srv/store.
        #[arg(long, value_name = "PATH")]
        export: String,
        /// How to mount it. Without it: vers=4.2,hard,noatime.
        #[arg(long, value_name = "OPTIONS")]
        options: Option<String>,
    },
    /// A LUN that every node sees by iSCSI or Fibre Channel (see:
    /// caimanos san luns). A volume group is made on it, and each volume
    /// of the store is a logical volume, active only where its machine
    /// runs.
    Lun {
        /// Lower-case letters, digits and hyphens.
        #[arg(long)]
        name: String,
        /// The LUN, as caimanos san luns shows it.
        #[arg(long)]
        wwid: String,
        /// Destroy what the LUN holds, if it holds something. Asks for
        /// the WWID again.
        #[arg(long)]
        erase: bool,
    },
    /// A store kept on the nodes' own disks: each volume is on two or
    /// three nodes at once, and stays whole when one of them is lost.
    /// It needs no server and no SAN. It starts with no disk (see:
    /// caimanos store pool add).
    Replicated {
        /// Lower-case letters, digits and hyphens.
        #[arg(long)]
        name: String,
    },
}

fn size(bytes: Option<u64>) -> Option<String> {
    bytes.map(|b| format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64))
}

/// A store as the API gave it, with what a person reads added.
fn for_people(s: &Value) -> Value {
    let mut s = s.clone();
    if s["protocol"] == json!("replicated") {
        let nodes: Vec<Value> = s["nodes"].as_array().cloned().unwrap_or_default();
        let with_disk: Vec<&Value> = nodes.iter().filter(|n| n["bytes"].is_u64()).collect();
        let sum = |key: &str| with_disk.iter().filter_map(|n| n[key].as_u64()).sum::<u64>();
        let (total, promised) = (sum("bytes"), sum("promisedBytes"));
        s["from"] = json!("the nodes' own disks");
        s["ready"] = json!(format!("{} of {} nodes give a disk", with_disk.len(), nodes.len()));
        s["size"] = json!(size(Some(total)));
        s["free"] = json!(size(Some(total.saturating_sub(promised))));
        return s;
    }
    s["from"] = match (s["wwid"].as_str(), s["server"].as_str(), s["export"].as_str()) {
        (Some(wwid), _, _) => json!(format!("LUN {wwid}")),
        (_, Some(server), Some(export)) => json!(format!("{server}:{export}")),
        _ => json!("mounted by hand on each node"),
    };
    s["ready"] = json!(format!("{} of {} nodes", s["readyOn"], s["nodes"]));
    s["size"] = json!(size(s["totalBytes"].as_u64()));
    s["free"] = json!(size(s["freeBytes"].as_u64()));
    s
}

async fn all(run: &mut Run) -> Done<Vec<Value>> {
    let answer = run.api.get("/api/stores").await?;
    if answer["clustered"] == json!(false) {
        return Err(Fail::new(fail::NOT_FOUND, "this node is in no cluster, so it has no stores: its machines' disks are on its own disk"));
    }
    let mut stores = answer["stores"].as_array().cloned().unwrap_or_default();
    // A node from before replicated stores does not know the question.
    if let Ok(replicated) = run.api.get("/api/replicated/stores").await {
        stores.extend(replicated.as_array().cloned().unwrap_or_default());
    }
    Ok(stores)
}

async fn find_replicated(run: &mut Run, wanted: &str) -> Done<Value> {
    let found = find(run, wanted).await?;
    match found["protocol"] == json!("replicated") {
        true => Ok(found),
        false => Err(Fail::usage(format!("{} is not a replicated store: nodes give disks to replicated stores only", found["name"].as_str().unwrap_or(wanted)))),
    }
}

async fn find(run: &mut Run, wanted: &str) -> Done<Value> {
    let stores = all(run).await?;
    stores
        .iter()
        .find(|s| s["id"] == wanted)
        .or_else(|| stores.iter().find(|s| s["name"] == wanted))
        .cloned()
        .ok_or_else(|| Fail::new(fail::NOT_FOUND, format!("there is no store with the id or name \"{wanted}\"")))
}

fn show(run: &mut Run, store: &Value) {
    run.out.one(&for_people(store), ONE);
    if store["protocol"] == json!("replicated") {
        let nodes: Vec<Value> = store["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| {
                let mut n = n.clone();
                n["size"] = json!(size(n["bytes"].as_u64()));
                n["promised"] = json!(size(n["promisedBytes"].as_u64()));
                n["left"] = json!(size(n["bytes"].as_u64().map(|b| b.saturating_sub(n["promisedBytes"].as_u64().unwrap_or(0)))));
                n
            })
            .collect();
        if run.out.format == crate::output::Format::Table && !nodes.is_empty() {
            run.out.plain("");
            run.out.rows(&store["nodes"], &nodes, POOLS);
        }
        return;
    }
    let nodes: Vec<Value> = store["onNodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| {
            let mut n = n.clone();
            n["isReady"] = json!(if n["available"] == json!(true) { "yes" } else { "no" });
            n["free"] = json!(size(n["freeBytes"].as_u64()));
            n
        })
        .collect();
    if run.out.format == crate::output::Format::Table && !nodes.is_empty() {
        run.out.plain("");
        run.out.rows(&store["onNodes"], &nodes, NODES);
    }
}

pub async fn run(run: &mut Run, command: Store) -> Done {
    match command {
        Store::List => {
            let stores = all(run).await?;
            let rows: Vec<Value> = stores.iter().map(for_people).collect();
            if rows.is_empty() {
                run.out.say("The cluster has no stores yet (see: caimanos store add nfs).");
            }
            run.out.rows(&json!(stores), &rows, LIST);
        }
        Store::Show { store } => {
            let found = find(run, &store).await?;
            show(run, &found);
        }
        Store::Add(Add::Nfs { name, server, export, options }) => {
            let mut body = json!({ "name": name, "protocol": "nfs", "server": server, "export": export });
            if let Some(options) = options {
                body["options"] = json!(options);
            }
            let made = run.api.post("/api/stores", Some(body)).await?;
            run.out.say(format!(
                "Added the store {} ({}). It is mounted on the node asked; the others mount it by themselves within half a minute (see: caimanos store show {}).",
                made["name"].as_str().unwrap_or("?"),
                made["id"].as_str().unwrap_or("?"),
                made["name"].as_str().unwrap_or("?")
            ));
            show(run, &made);
        }
        Store::Add(Add::Lun { name, wwid, erase }) => {
            let mut body = json!({ "name": name, "protocol": "lun", "wwid": wwid });
            if erase {
                run.confirm(&format!("Whatever the LUN {wwid} holds will be destroyed, on every node that sees it."), &wwid)?;
                body["erase"] = json!(wwid);
            }
            let made = run.api.post("/api/stores", Some(body)).await?;
            run.out.say(format!(
                "Added the store {} ({}) on the LUN {wwid}. Volumes are made on it with: caimanos volume create NAME --backend shared --store {} --size 10G",
                made["name"].as_str().unwrap_or("?"),
                made["id"].as_str().unwrap_or("?"),
                made["name"].as_str().unwrap_or("?")
            ));
            show(run, &made);
        }
        Store::Add(Add::Replicated { name }) => {
            let made = run.api.post("/api/replicated/stores", Some(json!({ "name": name }))).await?;
            let name = made["name"].as_str().unwrap_or("?");
            run.out.say(format!(
                "Added the replicated store {name} ({}). It has no disk yet. Give it one on each node that is to keep copies, two nodes at least: caimanos store pool add {name} --node NODE --device /dev/DISK",
                made["id"].as_str().unwrap_or("?")
            ));
            show(run, &made);
        }
        Store::Pool(Pool::Add { store, node, device, erase }) => {
            let found = find_replicated(run, &store).await?;
            let name = found["name"].as_str().unwrap_or("?").to_string();
            if erase {
                run.confirm(&format!("Whatever {device} of {node} holds will be destroyed."), &device)?;
            }
            let now = run.api.post_long(&format!("/api/replicated/stores/{}/pools", found["id"].as_str().unwrap_or_default()), Some(json!({ "node": node, "device": device, "erase": erase }))).await?;
            run.out.say(format!("{node} gives the store {name} the disk {device}."));
            show(run, &now);
        }
        Store::Pool(Pool::Remove { store, node }) => {
            let found = find_replicated(run, &store).await?;
            let name = found["name"].as_str().unwrap_or("?").to_string();
            run.confirm(&format!("{node} will take its disk back from the store {name}. Its volume group is removed from the disk."), &node)?;
            run.api.delete(&format!("/api/replicated/stores/{}/pools/{node}", found["id"].as_str().unwrap_or_default())).await?;
            run.out.say(format!("{node} gives the store {name} no disk now."));
        }
        Store::Remove { store } => {
            let found = find(run, &store).await?;
            let name = found["name"].as_str().unwrap_or("?").to_string();
            if found["protocol"] == json!("replicated") {
                run.confirm(&format!("The replicated store {name} will be removed from the cluster."), &name)?;
                run.api.delete(&format!("/api/replicated/stores/{}", found["id"].as_str().unwrap_or_default())).await?;
                run.out.say(format!("Removed the store {name}."));
                return Ok(());
            }
            let what = if found["protocol"] == json!("lun") {
                format!("The store {name} will be removed from the cluster and its volume group taken off the LUN, which is left free.")
            } else {
                format!("The store {name} will be removed from the cluster and unmounted on every node. What is on the server stays as it is.")
            };
            run.confirm(&what, &name)?;
            run.api.delete(&format!("/api/stores/{}", found["id"].as_str().unwrap_or_default())).await?;
            run.out.say(format!("Removed the store {name}."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_for_people() {
        let entered = for_people(&json!({ "id": "st-1", "name": "second", "server": "10.0.0.1", "export": "/srv/second", "readyOn": 2, "nodes": 3, "totalBytes": 10u64 << 30, "freeBytes": 5u64 << 29 }));
        assert_eq!(entered["from"], "10.0.0.1:/srv/second");
        assert_eq!(entered["ready"], "2 of 3 nodes");
        assert_eq!(entered["size"], "10.0 GiB");
        assert_eq!(entered["free"], "2.5 GiB");
        let by_hand = for_people(&json!({ "id": "shared", "name": "shared", "readyOn": 3, "nodes": 3 }));
        assert_eq!(by_hand["from"], "mounted by hand on each node");
        assert_eq!(for_people(&json!({ "id": "st-2", "name": "cabina", "protocol": "lun", "wwid": "36001405aaaa", "readyOn": 3, "nodes": 3 }))["from"], "LUN 36001405aaaa");
        assert_eq!(by_hand["size"], Value::Null);
        let replicated = for_people(&json!({ "id": "rs-1", "name": "propio", "protocol": "replicated", "nodes": [
            { "node": "a", "bytes": 10u64 << 30, "promisedBytes": 4u64 << 30 }, { "node": "b", "bytes": 10u64 << 30, "promisedBytes": 4u64 << 30 }, { "node": "c", "bytes": null }
        ] }));
        assert_eq!(replicated["from"], "the nodes' own disks");
        assert_eq!(replicated["ready"], "2 of 3 nodes give a disk");
        assert_eq!(replicated["size"], "20.0 GiB");
        assert_eq!(replicated["free"], "12.0 GiB");
    }
}
