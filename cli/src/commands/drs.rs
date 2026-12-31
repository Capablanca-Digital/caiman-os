//! `caimanos drs …`: evening the nodes out.

use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::fail::{Done, Fail};
use crate::output::Format;
use crate::Run;

#[derive(Subcommand)]
pub enum Drs {
    /// How full each node is, how far apart they are, and which moves
    /// would bring them closer.
    Status,
    /// Make the first move advised, without stopping the machine.
    Apply {
        /// Go on, move after move, until the nodes are close enough.
        #[arg(long)]
        all: bool,
    },
    /// Change how machines are placed in this cluster. What is not
    /// named stays as it is.
    Set {
        /// Who makes the moves. off: nobody, and none is advised.
        /// recommend: you, from what is advised. auto: the cluster itself.
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// How hard the nodes are kept even. low: only what is far out of
        /// balance (more than 40 % of a node apart), and seldom. medium:
        /// above 20 %. high: above 10 %, and often.
        #[arg(long, value_name = "LEVEL")]
        level: Option<String>,
        /// Memory that may be given to machines, in hundredths of what a
        /// node has left for them. 100: never more than there is.
        #[arg(long, value_name = "PERCENT")]
        memory_pct: Option<u32>,
        /// Processors of machines for each processor of a node.
        #[arg(long, value_name = "N")]
        vcpus_per_core: Option<u32>,
        /// Disk that may be promised to machines and volumes, in
        /// hundredths of what a node's disk or the shared store holds.
        /// 100: never more than there is (see: caimanos volume space).
        #[arg(long, value_name = "PERCENT")]
        disk_pct: Option<u32>,
    },
}

fn say(run: &mut Run, now: &Value) {
    if now["clustered"] == json!(false) {
        run.out.say("This node is in no cluster: there is nothing to even out.");
        return;
    }
    let (mode, level) = (now["mode"].as_str().unwrap_or("?"), now["level"].as_str().unwrap_or("?"));
    run.out.say(match mode {
        "off" => "Evening the nodes out is off: no move is advised or made.".to_string(),
        "auto" => format!("The cluster evens the nodes out by itself, at the {level} level."),
        _ => format!("Moves that even the nodes out are advised, at the {level} level, and made when you say."),
    });
    run.out.say(format!(
        "At that level: when nodes are more than {} % apart (they are {} % now), and a move brings them {} % closer or more.",
        now["withinPct"],
        now["apartPct"].as_u64().map_or("?".to_string(), |p| p.to_string()),
        now["worthPct"]
    ));
    if mode == "auto" {
        run.out.say(format!(
            "By itself: once they have been that far apart for {} min, at most {} moves an hour ({} made in the last hour).",
            now["lastingSecs"].as_u64().unwrap_or(0).div_ceil(60),
            now["perHour"],
            now["movedThisHour"]
        ));
    }
    run.out.say(format!("Memory promised up to {} % of a node's; {} processors of machines for each of the node.", now["memoryPct"], now["vcpusPerCore"]));
    if let Some(disk) = now["diskPct"].as_u64() {
        run.out.say(format!("Disk promised up to {disk} % of what a node's disk or the shared store holds (see: caimanos volume space)."));
    }
    for node in now["nodes"].as_array().into_iter().flatten() {
        run.out.say(format!(
            "  {:<12} {:>3} % full  {} machines, {} MiB and {} processors given{}",
            node["name"].as_str().unwrap_or("?"),
            node["fullPct"].as_u64().map_or("?".to_string(), |p| p.to_string()),
            node["machines"],
            node["memGivenMib"],
            node["vcpusGiven"],
            if node["takesMachines"] == json!(false) { "  (takes no machines now)" } else { "" }
        ));
        if let Some(over) = node["memOverMib"].as_u64() {
            run.out.say(format!(
                "  {:<12} OVER THE LIMIT by {over} MiB: it may give its machines {} MiB. Nothing more is made, started or moved there without --force.",
                "", node["memForMachinesMib"]
            ));
        }
    }
    let advice: Vec<&Value> = now["advice"].as_array().into_iter().flatten().collect();
    for left in now["leftAlone"].as_array().into_iter().flatten() {
        run.out.say(format!("  left alone for an hour: {} ({})", left["name"].as_str().unwrap_or("?"), left["why"].as_str().unwrap_or("?")));
    }
    if advice.is_empty() && mode != "off" {
        run.out.say("No move is advised.");
    }
    for (at, a) in advice.iter().enumerate() {
        run.out.say(format!(
            "  {}. move {} from {} to {}: {} % apart, then {} %",
            at + 1,
            a["name"].as_str().unwrap_or("?"),
            a["from"].as_str().unwrap_or("?"),
            a["to"].as_str().unwrap_or("?"),
            a["apartBeforePct"],
            a["apartAfterPct"]
        ));
    }
    if !advice.is_empty() && mode != "auto" {
        run.out.say("Do the first with: caimanos drs apply   (all of them: --all)");
    }
}

pub async fn run(run: &mut Run, command: Drs) -> Done {
    match command {
        Drs::Status => {
            let now = run.api.get("/api/drs").await?;
            if run.out.format == Format::Table {
                say(run, &now);
            } else {
                run.out.whatever(&now);
            }
        }
        Drs::Apply { all } => {
            let done = run.api.post("/api/drs/apply", Some(json!({ "all": all }))).await?;
            let moved: Vec<&Value> = done["moved"].as_array().into_iter().flatten().collect();
            if run.out.format != Format::Table {
                run.out.whatever(&done);
            } else if moved.is_empty() && done["stopped"].is_null() {
                run.out.say("No move is advised: nothing was moved.");
            } else {
                for m in &moved {
                    run.out.say(format!("Moved {} from {} to {} while running.", m["name"].as_str().unwrap_or("?"), m["from"].as_str().unwrap_or("?"), m["to"].as_str().unwrap_or("?")));
                }
            }
            if let Some(why) = done["stopped"].as_str() {
                return Err(Fail::other(format!("stopped there: {why}")));
            }
        }
        Drs::Set { mode, level, memory_pct, vcpus_per_core, disk_pct } => {
            let mut change = Map::new();
            if let Some(mode) = mode {
                if !matches!(mode.as_str(), "off" | "recommend" | "auto") {
                    return Err(Fail::usage("the mode is off, recommend or auto"));
                }
                change.insert("mode".into(), json!(mode));
            }
            if let Some(level) = level {
                if !matches!(level.as_str(), "low" | "medium" | "high") {
                    return Err(Fail::usage("the level is low, medium or high"));
                }
                change.insert("level".into(), json!(level));
            }
            for (key, value) in [("memoryPct", memory_pct), ("vcpusPerCore", vcpus_per_core), ("diskPct", disk_pct)] {
                if let Some(value) = value {
                    change.insert(key.into(), json!(value));
                }
            }
            if change.is_empty() {
                return Err(Fail::usage("give --mode, --level, --memory-pct, --vcpus-per-core or --disk-pct"));
            }
            run.api.put("/api/drs", Some(Value::Object(change))).await?;
            let now = run.api.get("/api/drs").await?;
            say(run, &now);
        }
    }
    Ok(())
}
