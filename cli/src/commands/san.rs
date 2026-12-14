//! `caimanos san …`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{self, Done, Fail};
use crate::output::Column;
use crate::Run;

const NODES: &[Column] = &[
    ("node", &["node"]),
    ("iscsi initiator", &["initiator"]),
    ("fc ports", &["ports"]),
    ("sessions", &["open"]),
    ("luns", &["seen"]),
    ("multipath", &["paths"]),
    ("note", &["said"]),
];

const LUNS: &[Column] = &[
    ("wwid", &["wwid"]),
    ("size", &["size"]),
    ("from", &["from"]),
    ("by", &["transport"]),
    ("seen by", &["seen"]),
    ("paths on each node", &["paths"]),
    ("in use", &["used"]),
];

const TARGETS: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("iqn", &["iqn"]),
    ("portals", &["by"]),
    ("chap", &["withChap"]),
    ("logged in", &["logged"]),
];

const ON_NODES: &[Column] = &[("node", &["node"]), ("logged in by", &["by"]), ("not by", &["notBy"])];

#[derive(Subcommand)]
pub enum San {
    /// What each node is to a SAN: its iSCSI initiator name and Fibre
    /// Channel ports, to give to the array, and what it is connected to.
    Nodes,
    /// Every LUN any node sees, by its WWID, and by how many paths each
    /// node sees it. A LUN is for the cluster when every node sees it.
    Luns,
    /// The cluster's iSCSI targets.
    #[command(subcommand)]
    Target(Target),
    /// Have every node look again for LUNs: after giving it one on the
    /// array, or growing one.
    Rescan,
}

#[derive(Subcommand)]
pub enum Target {
    /// Every iSCSI target, and which nodes are logged in to it.
    #[command(visible_alias = "ls")]
    List,
    /// Enter an iSCSI target. Every node logs in to it by itself, now and
    /// each time it starts.
    Add {
        /// Lower-case letters, digits and hyphens.
        #[arg(long)]
        name: String,
        /// An address the target listens on, with its port if it is not
        /// 3260. Give it once for each way to the target.
        #[arg(long = "portal", value_name = "ADDRESS[:PORT]", required = true)]
        portals: Vec<String>,
        /// The target's name. Without it the first portal is asked, and
        /// must offer one target only.
        #[arg(long)]
        iqn: Option<String>,
        /// The user the target asks for, when it asks (CHAP).
        #[arg(long, requires = "chap_secret_file")]
        chap_user: Option<String>,
        /// A file whose first line is the CHAP secret, or - to read it
        /// from standard input. It is never given on the command line.
        #[arg(long, value_name = "FILE", requires = "chap_user")]
        chap_secret_file: Option<String>,
    },
    /// Remove a target nothing of which is in use. Every node logs out of
    /// it; what is on its LUNs stays as it is.
    #[command(visible_alias = "rm")]
    Remove { target: String },
}

fn size(bytes: Option<u64>) -> Option<String> {
    bytes.map(|b| format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64))
}

fn count(value: &Value) -> usize {
    value.as_array().map(Vec::len).unwrap_or(0)
}

/// A node as the API gave it, with what a person reads added.
fn node_for_people(n: &Value) -> Value {
    let mut n = n.clone();
    let ports: Vec<String> = n["fcPorts"].as_array().into_iter().flatten().filter_map(|p| p["wwpn"].as_str().map(str::to_string)).collect();
    n["ports"] = json!(if ports.is_empty() { "none".to_string() } else { ports.join(" ") });
    let logged = n["sessions"].as_array().into_iter().flatten().filter(|s| s["state"] == "LOGGED_IN").count();
    n["open"] = json!(if logged == count(&n["sessions"]) { logged.to_string() } else { format!("{logged} of {}", count(&n["sessions"])) });
    n["seen"] = json!(count(&n["luns"]));
    n["paths"] = json!(match (n["multipath"]["installed"].as_bool(), n["multipath"]["running"].as_bool(), n["multipath"]["config"].as_str()) {
        (Some(false), _, _) => "not installed".to_string(),
        (_, Some(true), Some("caimanos")) => "running".to_string(),
        (_, Some(true), Some("administrator")) => "running, own configuration".to_string(),
        (_, Some(true), _) => "running, no configuration".to_string(),
        (Some(true), _, _) => "not running".to_string(),
        _ => "?".to_string(),
    });
    let mut said: Vec<String> = Vec::new();
    if n["silent"] == json!(true) {
        said.push("the node has not said yet".into());
    }
    if n["iscsiInstalled"] == json!(false) {
        said.push("open-iscsi is not installed".into());
    }
    for failure in n["failures"].as_array().into_iter().flatten() {
        said.push(format!("{}: {}", failure["portal"].as_str().unwrap_or("?"), failure["why"].as_str().unwrap_or("?")));
    }
    n["said"] = json!(said.join("; "));
    n
}

fn lun_for_people(raw: &Value) -> Value {
    let mut l = raw.clone();
    l["size"] = json!(size(l["sizeBytes"].as_u64()));
    l["from"] = json!(format!("{} {}", l["vendor"].as_str().unwrap_or("").trim(), l["model"].as_str().unwrap_or("").trim()).trim());
    let on: Vec<&Value> = raw["onNodes"].as_array().into_iter().flatten().collect();
    l["seen"] = json!(if l["everywhere"] == json!(true) { format!("{} of {} nodes", l["seenBy"], l["nodes"]) } else { format!("{} of {} nodes ONLY", l["seenBy"], l["nodes"]) });
    l["paths"] = json!(on
        .iter()
        .map(|n| {
            let (alive, down) = (n["pathsAlive"].as_u64().unwrap_or(0), n["pathsDown"].as_u64().unwrap_or(0));
            let multipath = if n["multipath"].is_null() { "" } else { " mp" };
            let down = if down > 0 { format!(" ({down} down)") } else { String::new() };
            format!("{} {alive}{down}{multipath}", n["node"].as_str().unwrap_or("?"))
        })
        .collect::<Vec<_>>()
        .join(", "));
    let users: Vec<&str> = on.iter().filter(|n| n["inUse"] == json!(true)).filter_map(|n| n["node"].as_str()).collect();
    l["used"] = json!(if users.is_empty() { "no".to_string() } else { format!("on {}", users.join(", ")) });
    l
}

fn target_for_people(raw: &Value) -> Value {
    let mut t = raw.clone();
    let portals: Vec<&str> = raw["portals"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    t["by"] = json!(portals.join(" "));
    t["withChap"] = json!(if t["chap"] == json!(true) { format!("user {}", t["chapUser"].as_str().unwrap_or("?")) } else { "no".to_string() });
    let on: Vec<&Value> = raw["onNodes"].as_array().into_iter().flatten().collect();
    let whole = on.iter().filter(|n| n["loggedIn"].as_u64() == Some(portals.len() as u64)).count();
    let some = on.iter().filter(|n| n["loggedIn"].as_u64().unwrap_or(0) > 0).count();
    t["logged"] = json!(if whole == some { format!("{whole} of {} nodes", on.len()) } else { format!("{some} of {} nodes, {whole} by every portal", on.len()) });
    t
}

fn on_nodes(t: &Value) -> Vec<Value> {
    t["onNodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| {
            let by: Vec<&str> = n["sessions"].as_array().into_iter().flatten().filter(|s| s["state"] == "LOGGED_IN").filter_map(|s| s["portal"].as_str()).collect();
            let not: Vec<String> = t["portals"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|p| !by.contains(p))
                .map(|p| {
                    let why = n["failures"].as_array().into_iter().flatten().find(|f| f["portal"] == json!(p)).and_then(|f| f["why"].as_str());
                    match why {
                        Some(why) => format!("{p} ({why})"),
                        None => p.to_string(),
                    }
                })
                .collect();
            json!({ "node": n["node"], "by": by.join(" "), "notBy": not.join("; ") })
        })
        .collect()
}

fn show_target(run: &mut Run, target: &Value) {
    run.out.one(&target_for_people(target), TARGETS);
    let nodes = on_nodes(target);
    if run.out.format == crate::output::Format::Table && !nodes.is_empty() {
        run.out.plain("");
        run.out.rows(&target["onNodes"], &nodes, ON_NODES);
    }
}

/// The first line of the file, or of standard input for `-`.
fn secret_from(file: &str) -> Done<String> {
    use std::io::BufRead;
    let mut line = String::new();
    if file == "-" {
        std::io::stdin().lock().read_line(&mut line)?;
    } else {
        line = std::fs::read_to_string(file).map_err(|e| Fail::usage(format!("the secret's file {file} cannot be read: {e}")))?;
    }
    let secret = line.lines().next().unwrap_or("").trim().to_string();
    if secret.is_empty() {
        return Err(Fail::usage("the CHAP secret is empty"));
    }
    Ok(secret)
}

async fn targets(run: &mut Run) -> Done<Vec<Value>> {
    let answer = run.api.get("/api/san/targets").await?;
    if answer["clustered"] == json!(false) {
        return Err(Fail::new(fail::NOT_FOUND, "this node is in no cluster; a target is entered for a cluster, whose nodes all log in to it"));
    }
    Ok(answer["targets"].as_array().cloned().unwrap_or_default())
}

pub async fn run(run: &mut Run, command: San) -> Done {
    match command {
        San::Nodes => {
            let answer = run.api.get("/api/san/nodes").await?;
            let rows: Vec<Value> = answer["nodes"].as_array().into_iter().flatten().map(node_for_people).collect();
            run.out.rows(&answer["nodes"], &rows, NODES);
        }
        San::Luns => {
            let answer = run.api.get("/api/san/luns").await?;
            let rows: Vec<Value> = answer["luns"].as_array().into_iter().flatten().map(lun_for_people).collect();
            if rows.is_empty() {
                run.out.say("No node sees a LUN by iSCSI or Fibre Channel (see: caimanos san nodes, caimanos san target add).");
            }
            run.out.rows(&answer["luns"], &rows, LUNS);
        }
        San::Rescan => {
            let answer = run.api.post("/api/san/rescan", None).await?;
            let names = |all: &Value| all.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
            if run.out.format != crate::output::Format::Table {
                run.out.whatever(&answer);
            } else if count(&answer["notYet"]) == 0 {
                run.out.say(format!("Looked again on {} (see: caimanos san luns).", names(&answer["looked"])));
            } else {
                run.out.say(format!("Looked again on {}. No word yet from {}.", names(&answer["looked"]), names(&answer["notYet"])));
            }
        }
        San::Target(Target::List) => {
            let all = targets(run).await?;
            let rows: Vec<Value> = all.iter().map(target_for_people).collect();
            if rows.is_empty() {
                run.out.say("The cluster has no iSCSI targets yet (see: caimanos san target add).");
            }
            run.out.rows(&json!(all), &rows, TARGETS);
        }
        San::Target(Target::Add { name, portals, iqn, chap_user, chap_secret_file }) => {
            let mut body = json!({ "name": name, "portals": portals });
            if let Some(iqn) = iqn {
                body["iqn"] = json!(iqn);
            }
            if let (Some(user), Some(file)) = (chap_user, chap_secret_file) {
                body["chapUser"] = json!(user);
                body["chapSecret"] = json!(secret_from(&file)?);
            }
            let made = run.api.post("/api/san/targets", Some(body)).await?;
            run.out.say(format!(
                "Added the target {} ({}). The node asked is logged in; the others log in by themselves within a few seconds (see: caimanos san target list, caimanos san luns).",
                made["name"].as_str().unwrap_or("?"),
                made["iqn"].as_str().unwrap_or("?")
            ));
            for missed in made["notReached"].as_array().into_iter().flatten() {
                run.out.say(format!("The node asked could not log in by {}: {}.", missed["portal"].as_str().unwrap_or("?"), missed["why"].as_str().unwrap_or("?")));
            }
            show_target(run, &made);
        }
        San::Target(Target::Remove { target }) => {
            let all = targets(run).await?;
            let found = all
                .iter()
                .find(|t| t["id"] == json!(target))
                .or_else(|| all.iter().find(|t| t["name"] == json!(target)))
                .cloned()
                .ok_or_else(|| Fail::new(fail::NOT_FOUND, format!("there is no target with the id or name \"{target}\"")))?;
            let name = found["name"].as_str().unwrap_or("?").to_string();
            run.confirm(&format!("The target {name} will be removed from the cluster and every node will log out of it. What is on its LUNs stays as it is."), &name)?;
            run.api.delete(&format!("/api/san/targets/{}", found["id"].as_str().unwrap_or_default())).await?;
            run.out.say(format!("Removed the target {name}."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_for_people() {
        let node = node_for_people(&json!({
            "node": "nodo-1", "initiator": "iqn.1993-08.org.debian:01:abc", "fcPorts": [],
            "sessions": [{ "state": "LOGGED_IN" }, { "state": "FAILED" }], "luns": [{}, {}, {}],
            "multipath": { "installed": true, "running": true, "config": "caimanos" },
            "failures": [{ "portal": "10.100.0.1:3261", "why": "the session is FAILED" }],
        }));
        assert_eq!((node["ports"].clone(), node["open"].clone(), node["seen"].clone(), node["paths"].clone()), (json!("none"), json!("1 of 2"), json!(3), json!("running")));
        assert_eq!(node["said"], "10.100.0.1:3261: the session is FAILED");

        let lun = lun_for_people(&json!({
            "wwid": "36001405aaaa", "sizeBytes": 10u64 << 30, "vendor": "LIO-ORG ", "model": "lun-1", "seenBy": 2, "nodes": 3, "everywhere": false,
            "onNodes": [
                { "node": "nodo-1", "pathsAlive": 2, "pathsDown": 0, "multipath": "36001405aaaa", "inUse": false },
                { "node": "nodo-2", "pathsAlive": 1, "pathsDown": 1, "multipath": null, "inUse": true },
            ],
        }));
        assert_eq!((lun["size"].clone(), lun["from"].clone(), lun["seen"].clone()), (json!("10.0 GiB"), json!("LIO-ORG lun-1"), json!("2 of 3 nodes ONLY")));
        assert_eq!(lun["paths"], "nodo-1 2 mp, nodo-2 1 (1 down)");
        assert_eq!(lun["used"], "on nodo-2");

        let target = json!({
            "id": "tg-1", "name": "cabina", "iqn": "iqn.x", "portals": ["10.100.0.1:3260", "10.100.0.1:3261"], "chap": false,
            "onNodes": [
                { "node": "nodo-1", "loggedIn": 2, "sessions": [{ "portal": "10.100.0.1:3260", "state": "LOGGED_IN" }, { "portal": "10.100.0.1:3261", "state": "LOGGED_IN" }], "failures": [] },
                { "node": "nodo-2", "loggedIn": 1, "sessions": [{ "portal": "10.100.0.1:3260", "state": "LOGGED_IN" }], "failures": [{ "portal": "10.100.0.1:3261", "why": "no answer in 45 s" }] },
            ],
        });
        let shown = target_for_people(&target);
        assert_eq!((shown["by"].clone(), shown["withChap"].clone(), shown["logged"].clone()), (json!("10.100.0.1:3260 10.100.0.1:3261"), json!("no"), json!("2 of 2 nodes, 1 by every portal")));
        let nodes = on_nodes(&target);
        assert_eq!((nodes[1]["by"].clone(), nodes[1]["notBy"].clone()), (json!("10.100.0.1:3260"), json!("10.100.0.1:3261 (no answer in 45 s)")));
    }
}
