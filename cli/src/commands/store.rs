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
}

fn size(bytes: Option<u64>) -> Option<String> {
    bytes.map(|b| format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64))
}

/// A store as the API gave it, with what a person reads added.
fn for_people(s: &Value) -> Value {
    let mut s = s.clone();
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
    Ok(answer["stores"].as_array().cloned().unwrap_or_default())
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
        Store::Remove { store } => {
            let found = find(run, &store).await?;
            let name = found["name"].as_str().unwrap_or("?").to_string();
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
    }
}
