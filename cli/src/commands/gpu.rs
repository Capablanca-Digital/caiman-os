//! `caimanos gpu`

use clap::Subcommand;
use serde_json::json;

use crate::fail::Done;
use crate::output::{Column, Format};
use crate::Run;

const CARDS: &[Column] = &[("node", &["node"]), ("address", &["address"]), ("card", &["card"]), ("driver", &["driver"]), ("group", &["iommuGroup"]), ("standing", &["standing"]), ("why not", &["why"])];

#[derive(Subcommand)]
pub enum Gpu {
    /// The graphics cards of every node, and whether each could be handed whole to a machine.
    List,
}

pub async fn run(run: &mut Run, command: Gpu) -> Done {
    match command {
        Gpu::List => {
            let answer = run.api.get("/api/gpus").await?;
            let mut rows = answer["gpus"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                for row in &mut rows {
                    let ids = row["ids"].as_str().unwrap_or("");
                    row["card"] = json!(match row["model"].as_str() {
                        Some(model) => format!("{} {model}", row["maker"].as_str().unwrap_or("")),
                        None => format!("{} {ids}", row["maker"].as_str().unwrap_or("")),
                    });
                    row["standing"] = json!(match row["standing"].as_str() {
                        Some("node") => "the node's",
                        Some("free") => "free",
                        _ => "cannot",
                    });
                    for field in ["driver", "iommuGroup", "why"] {
                        if row[field].is_null() {
                            row[field] = json!("-");
                        }
                    }
                }
                let missing: Vec<&str> = answer["missing"].as_array().map(|m| m.iter().filter_map(|n| n.as_str()).collect()).unwrap_or_default();
                if !missing.is_empty() {
                    run.out.say(format!("NOT ANSWERING: {}. Their cards are not in this list.", missing.join(", ")));
                }
                let off: Vec<&str> = answer["nodes"].as_array().map(|n| n.iter().filter(|n| n["iommu"].as_bool() == Some(false)).filter_map(|n| n["node"].as_str()).collect()).unwrap_or_default();
                if !off.is_empty() {
                    run.out.say(format!("The IOMMU is off on {}: no device of theirs could be handed to a machine.", off.join(", ")));
                }
                if rows.is_empty() {
                    let nodes = answer["nodes"].as_array().map(Vec::len).unwrap_or(0);
                    run.out.say(format!("No node has a graphics card ({nodes} looked)."));
                    return Ok(());
                }
            }
            run.out.rows(&answer, &rows, CARDS);
        }
    }
    Ok(())
}
