//! This cluster and the clusters linked with it, seen together.

use clap::Subcommand;
use serde_json::{json, Value};

use crate::output::{Column, Format};
use crate::{Done, Run};

const CLUSTERS: &[Column] = &[
    ("cluster", &["name", "id"]),
    ("state", &["stateWords"]),
    ("as of", &["asOf"]),
    ("your role there", &["role"]),
    ("label", &["label"]),
    ("id", &["id"]),
];

const VMS: &[Column] = &[
    ("cluster", &["clusterName"]),
    ("id", &["id"]),
    ("name", &["name"]),
    ("status", &["status"]),
    ("power", &["powerState"]),
    ("node", &["node", "ownerAddr"]),
    ("ip", &["ip"]),
    ("cpus", &["cpus"]),
    ("memory mib", &["memMib"]),
];

const NODES: &[Column] = &[
    ("cluster", &["clusterName"]),
    ("name", &["hostname", "name"]),
    ("status", &["status"]),
    ("address", &["ip"]),
    ("cores", &["cpuCores"]),
    ("cpu %", &["cpuUsagePct"]),
    ("memory used mib", &["memUsedMib"]),
    ("memory mib", &["memTotalMib"]),
    ("machines", &["vmCount"]),
];

#[derive(Subcommand)]
pub enum Everywhere {
    /// This cluster and each linked one: how it is, and your role there.
    Clusters,
    /// The machines of this cluster and of every linked one.
    Vms,
    /// The nodes of this cluster and of every linked one.
    Nodes,
}

/// In words, how a cluster is.
fn in_words(cluster: &Value) -> &'static str {
    if cluster["own"] == json!(true) {
        return "this one";
    }
    match cluster["state"].as_str().unwrap_or("") {
        "answering" => "answering",
        "stale" => "NOT answering: what it last said",
        "silent" => "NOT answering",
        "refused" => "grants you nothing, or undid the link",
        _ => "not asked yet",
    }
}

/// One line for each cluster that is not answering just now, so that
/// nobody takes its rows, or their absence, for the present.
fn warn(run: &mut Run, answer: &Value) {
    for cluster in answer["clusters"].as_array().into_iter().flatten() {
        let name = cluster["name"].as_str().or(cluster["id"].as_str()).unwrap_or("?");
        match cluster["state"].as_str().unwrap_or("") {
            "stale" => run.out.say(format!("{name} does not answer: its rows are what it said at {}.", cluster["asOf"].as_str().unwrap_or("an earlier time"))),
            "silent" => run.out.say(format!("{name} does not answer: nothing of it is listed.")),
            "refused" => run.out.say(format!("{name} grants you nothing, or undid the link: nothing of it is listed.")),
            _ => {}
        }
    }
}

async fn listed(run: &mut Run, what: &str, columns: &[Column]) -> Done {
    let answer = run.api.get(&format!("/api/everywhere/{what}")).await?;
    let mut rows = answer[what].as_array().cloned().unwrap_or_default();
    if run.out.format == Format::Table {
        for row in &mut rows {
            row["clusterName"] = row["cluster"]["name"].as_str().or(row["cluster"]["id"].as_str()).map(|n| json!(n)).unwrap_or(json!("-"));
        }
        warn(run, &answer);
    }
    run.out.rows(&answer, &rows, columns);
    Ok(())
}

pub async fn run(run: &mut Run, command: Everywhere) -> Done {
    match command {
        Everywhere::Clusters => {
            let answer = run.api.get("/api/everywhere/clusters").await?;
            let mut clusters = answer["clusters"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                for cluster in &mut clusters {
                    cluster["stateWords"] = json!(in_words(cluster));
                }
            }
            run.out.rows(&answer, &clusters, CLUSTERS);
            Ok(())
        }
        Everywhere::Vms => listed(run, "vms", VMS).await,
        Everywhere::Nodes => listed(run, "nodes", NODES).await,
    }
}
