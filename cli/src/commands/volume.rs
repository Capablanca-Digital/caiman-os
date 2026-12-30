//! `caimanos volume …`

use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::fail::{self, Done, Fail};
use crate::output::Column;
use crate::Run;

const LIST: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("backend", &["backend"]),
    ("size", &["size"]),
    ("node", &["nodeName"]),
    ("store", &["storeName"]),
    ("attached to", &["attachedName", "attachedTo"]),
    ("goes with it", &["withMachine"]),
];
const ONE: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("backend", &["backend"]),
    ("size", &["size"]),
    ("node", &["nodeName"]),
    ("store", &["storeName"]),
    ("path", &["path"]),
    ("cache", &["cache"]),
    ("guest sees", &["guestSees"]),
    ("attached to", &["attachedName", "attachedTo"]),
    ("goes with it", &["withMachine"]),
    ("made", &["createdAt"]),
];

/// The nodes of a replicated volume.
const COPIES: &[Column] = &[("node", &["node"]), ("keeps", &["keeps"]), ("state", &["state"]), ("writer", &["writes"])];

const SPACE: &[Column] = &[
    ("place", &["place"]),
    ("size", &["total"]),
    ("for disks", &["forDisks"]),
    ("promised", &["promised"]),
    ("left", &["left"]),
];

#[derive(Subcommand)]
pub enum Volume {
    /// Every volume of the cluster.
    #[command(visible_alias = "ls")]
    List,
    /// How much disk each node and the shared store hold, how much of it
    /// is promised to machines and volumes, and how much is left to promise.
    Space,
    /// One volume, by id or by name.
    Show { volume: String },
    /// Make a volume, attached to nothing.
    Create {
        /// Lower-case letters, digits and hyphens.
        name: String,
        /// shared: a file on the shared store, for any node. local: a file
        /// on one node. device: a block device of one node. With --device
        /// it is device; otherwise it must be said. replicated: on the own
        /// disks of two or three nodes at once, in a replicated store
        /// (with --store and --size).
        #[arg(long, value_parser = ["shared", "local", "device", "replicated"])]
        backend: Option<String>,
        /// A new empty volume of this size: 10G, 500G.
        #[arg(long, value_name = "SIZE", conflicts_with = "device")]
        size: Option<String>,
        /// A block device of the node, such as an LVM volume: /dev/vg/data.
        #[arg(long, value_name = "PATH")]
        device: Option<String>,
        /// host: through the node's cache. direct: past it. As the backend
        /// has it when not given (a file host, a device direct).
        #[arg(long, value_parser = ["host", "direct"])]
        cache: Option<String>,
        /// For a local or device volume: the node it is on. Without it: the
        /// node the API is asked through.
        #[arg(long, value_name = "NODE")]
        node: Option<String>,
        /// For a shared volume: the store it is kept on (see: caimanos
        /// store list). Without it: the store called shared.
        #[arg(long, value_name = "STORE")]
        store: Option<String>,
        /// For a volume on a store that is on a LUN: leave in it what the
        /// LUN held there, which may be what a deleted volume had.
        /// Without it the new volume is zeroed whole, which takes as
        /// long as writing its size.
        #[arg(long)]
        no_erase: bool,
        /// For a replicated volume: how many nodes keep a copy, 2 or 3.
        /// With 2, a third node takes part with no copy, to break the
        /// tie when the two cannot see each other.
        #[arg(long, value_parser = clap::value_parser!(u8).range(2..=3))]
        copies: Option<u8>,
    },
    /// Delete a volume attached to nothing. A file goes with what it holds;
    /// a device is forgotten and left as it is.
    #[command(visible_alias = "rm")]
    Delete { volume: String },
    /// Attach a volume to a stopped machine. The guest sees it the next
    /// time it starts, at /dev/disk/by-id/virtio-<serial>.
    Attach {
        volume: String,
        /// The machine, by id or by name.
        #[arg(long, value_name = "VM")]
        to: String,
    },
    /// Detach a volume from its machine, which must be stopped. The volume
    /// is kept.
    Detach { volume: String },
}

/// A size a person reads.
fn size(bytes: Option<u64>) -> String {
    match bytes {
        Some(b) if b % (1 << 30) == 0 => format!("{} GiB", b >> 30),
        Some(b) => format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64),
        None => "?".into(),
    }
}

/// A volume as the API gave it, with what a person reads added.
fn for_people(v: &Value) -> Value {
    let mut v = v.clone();
    v["size"] = json!(size(v["bytes"].as_u64()));
    v["guestSees"] = json!(v["serial"].as_str().map(|s| format!("/dev/disk/by-id/virtio-{s}")));
    v["withMachine"] = json!(if v["withMachine"] == json!(true) { "yes" } else { "no" });
    v
}

/// One volume, and under it each node of a replicated one.
fn show(run: &mut Run, volume: &Value) {
    run.out.one(&for_people(volume), ONE);
    let copies: Vec<Value> = volume["copies"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let mut c = c.clone();
            c["keeps"] = json!(if c["copy"] == json!(true) { "a copy" } else { "no copy" });
            c["writes"] = json!(if c["writer"] == json!(true) { "yes" } else { "" });
            c
        })
        .collect();
    if run.out.format == crate::output::Format::Table && !copies.is_empty() {
        run.out.plain("");
        run.out.rows(&volume["copies"], &copies, COPIES);
    }
}

fn called(v: &Value) -> String {
    format!("{} ({})", v["name"].as_str().unwrap_or("?"), v["id"].as_str().unwrap_or("?"))
}

/// The volume a person means: by its id, or by a name only one has.
pub async fn find(run: &mut Run, wanted: &str) -> Done<Value> {
    let all = run.api.get("/api/volumes").await?;
    let all = all.as_array().cloned().unwrap_or_default();
    if let Some(v) = all.iter().find(|v| v["id"] == wanted) {
        return Ok(v.clone());
    }
    let named: Vec<&Value> = all.iter().filter(|v| v["name"] == wanted).collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(Fail::new(fail::NOT_FOUND, format!("there is no volume with the id or name \"{wanted}\""))),
        many => Err(Fail::usage(format!(
            "{} volumes are named \"{wanted}\"; say which by its id: {}",
            many.len(),
            many.iter().filter_map(|v| v["id"].as_str()).collect::<Vec<_>>().join(", ")
        ))),
    }
}

/// What is sent to make a volume.
pub fn request(name: &str, backend: Option<&str>, size: Option<&str>, device: Option<&str>, cache: Option<&str>, node: Option<&str>) -> Done<Value> {
    let backend = match (backend, device) {
        (Some(b), _) => b,
        (None, Some(_)) => "device",
        (None, None) => return Err(Fail::usage("say --backend shared, local or replicated, with --size; or give --device")),
    };
    let mut body = Map::new();
    body.insert("name".into(), json!(name));
    body.insert("backend".into(), json!(backend));
    match (backend, size, device) {
        ("device", None, Some(device)) => {
            body.insert("device".into(), json!(device));
        }
        ("device", _, _) => return Err(Fail::usage("a device volume is given by --device, the path of a block device of the node")),
        (_, Some(size), None) => {
            body.insert("sizeGib".into(), json!(super::vm::gibibytes(size)?));
        }
        (_, _, _) => return Err(Fail::usage(format!("a {backend} volume is given by --size, and no --device"))),
    }
    for (key, value) in [("cache", cache), ("node", node)] {
        if let Some(value) = value {
            body.insert(key.into(), json!(value));
        }
    }
    Ok(Value::Object(body))
}

pub async fn run(run: &mut Run, command: Volume) -> Done {
    match command {
        Volume::List => {
            let all = run.api.get("/api/volumes").await?;
            let rows: Vec<Value> = all.as_array().into_iter().flatten().map(for_people).collect();
            if rows.is_empty() {
                run.out.say("There are no volumes yet (see: caimanos volume create).");
            }
            run.out.rows(&all, &rows, LIST);
        }
        Volume::Space => {
            let answer = run.api.get("/api/volumes/space").await?;
            let rows: Vec<Value> = answer["places"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| {
                    let mut p = p.clone();
                    for (shown, from) in [("total", "totalBytes"), ("forDisks", "forDisksBytes"), ("promised", "promisedBytes"), ("left", "leftBytes")] {
                        p[shown] = json!(size(p[from].as_u64()));
                    }
                    p
                })
                .collect();
            run.out.say(format!(
                "Disk is promised up to {} % of what each place holds (caimanos drs set --disk-pct). Counted: file volumes and the disks machines start from.",
                answer["diskPct"]
            ));
            run.out.rows(&answer, &rows, SPACE);
        }
        Volume::Show { volume } => {
            let found = find(run, &volume).await?;
            // Asked again by its id: that is where each copy's state is told.
            let found = run.api.get(&format!("/api/volumes/{}", found["id"].as_str().unwrap_or_default())).await.unwrap_or(found);
            show(run, &found);
        }
        Volume::Create { name, backend, size, device, cache, node, store, no_erase, copies } => {
            let replicated = backend.as_deref() == Some("replicated");
            if replicated && store.is_none() {
                return Err(Fail::usage("a replicated volume is made on a replicated store: say which with --store (see: caimanos store list)"));
            }
            if copies.is_some() && !replicated {
                return Err(Fail::usage("--copies is for a replicated volume"));
            }
            let mut body = request(&name, backend.as_deref(), size.as_deref(), device.as_deref(), cache.as_deref(), node.as_deref())?;
            if let Some(copies) = copies {
                body["copies"] = json!(copies);
            }
            if let Some(store) = store {
                body["store"] = json!(store);
            }
            if no_erase {
                body["erase"] = json!(false);
            }
            // A volume on a LUN is zeroed whole before the answer comes.
            let made = run.api.post_long("/api/volumes", Some(body)).await?;
            run.out.say(format!("Made the volume {}.", called(&made)));
            show(run, &made);
        }
        Volume::Delete { volume } => {
            let found = find(run, &volume).await?;
            let what = if found["backend"] == "device" {
                format!("The volume {} will be forgotten. The device {} is left as it is.", called(&found), found["path"].as_str().unwrap_or("?"))
            } else {
                format!("The volume {} will be deleted with what it holds. This cannot be undone.", called(&found))
            };
            run.confirm(&what, found["name"].as_str().unwrap_or("yes"))?;
            run.api.delete(&format!("/api/volumes/{}", found["id"].as_str().unwrap_or_default())).await?;
            run.out.say(if found["backend"] == "device" { format!("Forgot the volume {}.", called(&found)) } else { format!("Deleted the volume {}.", called(&found)) });
        }
        Volume::Attach { volume, to } => {
            let found = find(run, &volume).await?;
            let vm = super::vm::find(run, &to).await?;
            let disks = run.api.post(&format!("/api/volumes/{}/attach", found["id"].as_str().unwrap_or_default()), Some(json!({ "vm": vm["id"] }))).await?;
            run.out.say(format!(
                "Attached {} to {} ({}). The guest sees it the next time it starts, at /dev/disk/by-id/virtio-{}.",
                called(&found),
                vm["name"].as_str().unwrap_or("?"),
                vm["id"].as_str().unwrap_or("?"),
                found["serial"].as_str().unwrap_or("?")
            ));
            if run.out.format != crate::output::Format::Table {
                run.out.whatever(&disks);
            }
        }
        Volume::Detach { volume } => {
            let found = find(run, &volume).await?;
            run.api.post(&format!("/api/volumes/{}/detach", found["id"].as_str().unwrap_or_default()), None).await?;
            let from = found["attachedName"].as_str().or(found["attachedTo"].as_str()).unwrap_or("its machine");
            run.out.say(format!("Detached {} from {from}. The volume is kept.", called(&found)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_sent_to_make_one() {
        assert_eq!(request("data", Some("shared"), Some("10G"), None, None, None).unwrap(), json!({ "name": "data", "backend": "shared", "sizeGib": 10 }));
        assert_eq!(
            request("db", Some("local"), Some("20"), None, Some("direct"), Some("nodo-2")).unwrap(),
            json!({ "name": "db", "backend": "local", "sizeGib": 20, "cache": "direct", "node": "nodo-2" })
        );
        assert_eq!(request("lv", None, None, Some("/dev/vg/lv"), None, None).unwrap(), json!({ "name": "lv", "backend": "device", "device": "/dev/vg/lv" }));
        for wrong in [
            request("x", None, Some("10G"), None, None, None),
            request("x", Some("shared"), None, None, None, None),
            request("x", Some("device"), Some("1G"), None, None, None),
            request("x", Some("local"), None, Some("/dev/vg/lv"), None, None),
            request("x", Some("local"), Some("ten"), None, None, None),
        ] {
            assert_eq!(wrong.unwrap_err().code, fail::USAGE);
        }
    }

    #[test]
    fn shown_for_people() {
        let v = for_people(&json!({ "id": "vol-1", "bytes": 3u64 << 30, "serial": "disk-2", "withMachine": true }));
        assert_eq!((v["size"].as_str(), v["guestSees"].as_str(), v["withMachine"].as_str()), (Some("3 GiB"), Some("/dev/disk/by-id/virtio-disk-2"), Some("yes")));
        assert_eq!(size(Some(1536 << 20)), "1.5 GiB");
    }
}
