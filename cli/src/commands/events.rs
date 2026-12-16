//! `caimanos events`

use clap::Args;
use serde_json::Value;

use crate::fail::Done;
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[("when", &["at"]), ("level", &["level"]), ("node", &["node"]), ("machine", &["vmName", "vm_name", "vm"]), ("by", &["by"]), ("what", &["text"])];

#[derive(Args)]
pub struct Events {
    /// Only what happened to this machine (id or name).
    #[arg(long, value_name = "VM")]
    pub vm: Option<String>,
    /// How many, at most.
    #[arg(short = 'n', long, default_value_t = 50, value_name = "N")]
    pub limit: usize,
    /// Keep showing new events as they happen. Ctrl-C to stop.
    #[arg(short, long)]
    pub follow: bool,
}

/// The events asked for, oldest first.
async fn fetch(run: &mut Run, vm: Option<&str>, limit: usize) -> Done<(Value, Vec<Value>)> {
    let mut path = format!("/api/events?limit={limit}");
    if let Some(vm) = vm {
        path.push_str(&format!("&vm={vm}"));
    }
    let answer = run.api.get(&path).await?;
    let mut rows = answer["events"].as_array().cloned().unwrap_or_default();
    rows.sort_by(|a, b| a["at"].as_str().cmp(&b["at"].as_str()));
    Ok((answer, rows))
}

pub async fn show(run: &mut Run, vm: Option<&str>, limit: usize) -> Done {
    let (answer, mut rows) = fetch(run, vm, limit).await?;
    if run.out.format == Format::Table {
        // To the second, which is what a person reads: 2026-12-07 14:29:01
        for row in &mut rows {
            if let Some(short) = row["at"].as_str().and_then(|at| at.get(..19)).map(|at| at.replace('T', " ")) {
                row["at"] = serde_json::json!(short);
            }
        }
    }
    run.out.rows(&answer, &rows, LIST);
    Ok(())
}

pub async fn run(run: &mut Run, command: Events) -> Done {
    let vm = match &command.vm {
        Some(wanted) => Some(super::vm::find(run, wanted).await?["id"].as_str().unwrap_or_default().to_string()),
        None => None,
    };
    if !command.follow {
        return show(run, vm.as_deref(), command.limit).await;
    }
    // Following: print as it comes, one event a line, and remember what was
    // shown by its time and text.
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let (_, rows) = fetch(run, vm.as_deref(), command.limit).await?;
        for row in rows {
            let key = format!("{}|{}|{}", row["at"], row["node"], row["text"]);
            if seen.insert(key) {
                match run.out.format {
                    Format::Json | Format::Yaml => println!("{row}"),
                    _ => println!(
                        "{}  {:<5} {:<10} {:<14} {}",
                        row["at"].as_str().unwrap_or("-"),
                        row["level"].as_str().unwrap_or("-"),
                        row["node"].as_str().unwrap_or("-"),
                        [&row["vmName"], &row["vm_name"], &row["vm"]].into_iter().find_map(|v| v.as_str()).unwrap_or("-"),
                        row["text"].as_str().unwrap_or("-")
                    ),
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}
