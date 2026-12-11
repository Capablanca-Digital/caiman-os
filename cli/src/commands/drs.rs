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
        /// recommend: advise moves that even the nodes out. off: advise nothing.
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// How far apart the fullest and the emptiest node may be, in
        /// hundredths of a node, before moves are advised.
        #[arg(long, value_name = "PERCENT")]
        within: Option<u32>,
        /// Memory that may be given to machines, in hundredths of what a
        /// node has left for them. 100: never more than there is.
        #[arg(long, value_name = "PERCENT")]
        memory_pct: Option<u32>,
        /// Processors of machines for each processor of a node.
        #[arg(long, value_name = "N")]
        vcpus_per_core: Option<u32>,
    },
}

fn say(run: &mut Run, now: &Value) {
    if now["clustered"] == json!(false) {
        run.out.say("This node is in no cluster: there is nothing to even out.");
        return;
    }
    run.out.say(format!(
        "Advice is {}. Given when nodes are more than {} % apart; they are {} % apart now.",
        if now["mode"] == json!("off") { "off" } else { "on" },
        now["withinPct"],
        now["apartPct"].as_u64().map_or("?".to_string(), |p| p.to_string())
    ));
    run.out.say(format!("Memory promised up to {} % of a node's; {} processors of machines for each of the node.", now["memoryPct"], now["vcpusPerCore"]));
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
    }
    let advice: Vec<&Value> = now["advice"].as_array().into_iter().flatten().collect();
    if advice.is_empty() {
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
    if !advice.is_empty() {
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
        Drs::Set { mode, within, memory_pct, vcpus_per_core } => {
            let mut change = Map::new();
            if let Some(mode) = mode {
                if !matches!(mode.as_str(), "off" | "recommend") {
                    return Err(Fail::usage("the mode is recommend or off"));
                }
                change.insert("mode".into(), json!(mode));
            }
            for (key, value) in [("withinPct", within), ("memoryPct", memory_pct), ("vcpusPerCore", vcpus_per_core)] {
                if let Some(value) = value {
                    change.insert(key.into(), json!(value));
                }
            }
            if change.is_empty() {
                return Err(Fail::usage("give --mode, --within, --memory-pct or --vcpus-per-core"));
            }
            run.api.put("/api/drs", Some(Value::Object(change))).await?;
            let now = run.api.get("/api/drs").await?;
            say(run, &now);
        }
    }
    Ok(())
}
