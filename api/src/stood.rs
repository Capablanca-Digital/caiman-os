//! A machine this node's API stops for a moment, for a backup, a snapshot
//! or a copy sent to another cluster, is let go on by the same code that
//! stopped it. If the API dies in between, nothing would: the machine would
//! stand still until a person saw it. So a note is left beside the machine
//! before it is stopped and taken away when it goes on, and an API that
//! starts lets go on every machine it finds stopped with that note.
//!
//! A machine without the note is never touched here: one a person paused
//! stays paused, and so does one in the middle of moving to another node.

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::events::{note, Level};
use crate::vm::runner::order;
use crate::vm::state::VmState;

const NOTE: &str = "stopped-for";
const MONITOR: Duration = Duration::from_secs(30);
/// The maps of written blocks of sends to another cluster are called this.
const SEND_MAPS: &str = "send-";

#[derive(Serialize, Deserialize)]
struct Why {
    why: String,
    at: DateTime<Utc>,
}

fn path(id: &str) -> PathBuf {
    VmState::dir(id).join(NOTE)
}

fn left(id: &str) -> Option<Why> {
    serde_json::from_slice(&std::fs::read(path(id)).ok()?).ok()
}

fn forget(id: &str) {
    let _ = std::fs::remove_file(path(id));
}

/// Give the monitor an order that stops the machine (`pause`, `save …`),
/// with the note of what it is stopped for left first. `why` reads after
/// "stopped for": "a backup".
pub async fn still(id: &str, why: &str, line: &str, within: Duration) -> anyhow::Result<String> {
    let said = Why { why: why.to_string(), at: Utc::now() };
    // Written whole or not at all, and on the disk before the machine stops.
    let (at, tmp) = (path(id), path(id).with_extension("new"));
    let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec(&said).unwrap_or_default())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &at)
    })
    .await;
    if !matches!(written, Ok(Ok(()))) {
        anyhow::bail!("this node could not note that it stops the machine: is the disk it keeps its machines on full?");
    }
    order(id, line, within).await
}

/// Let it go on, and take the note away: whether or not it went on, it is
/// no longer this that holds it (who asks marks it paused if it did not).
pub async fn go_on(id: &str, within: Duration) -> anyhow::Result<String> {
    let said = order(id, "resume", within).await;
    forget(id);
    said
}

/// Once, as the API starts: what an API that died left stopped goes on.
pub async fn run() {
    for s in VmState::list_all() {
        let stopped = left(&s.id);
        if let Some(why) = &stopped {
            match order(&s.id, "status", MONITOR).await.as_deref() {
                Ok("stopped") if s.power_state != "Paused" => {
                    let secs = (Utc::now() - why.at).num_seconds().max(0);
                    match order(&s.id, "resume", MONITOR).await {
                        Ok(_) => note(
                            Level::Warn,
                            Some((&s.id, &s.name)),
                            format!("Found stopped as the API of this node started: it had been stopped for {} when the API ended, {secs} s ago. It goes on; what it was stopped for was not finished.", why.why),
                        ),
                        Err(e) => {
                            let mut held = s.clone();
                            held.power_state = "Paused".to_string();
                            let _ = held.update();
                            note(
                                Level::Error,
                                Some((&s.id, &s.name)),
                                format!("Found stopped as the API of this node started (stopped for {}, {secs} s ago), and it could not be let go on: {e:#}. It is paused: caimanos vm continue {}.", why.why, s.name),
                            );
                        }
                    }
                }
                // Running, paused by a person since, or with no monitor: nothing to let go on.
                _ => {}
            }
            forget(&s.id);
        }
        // No send outlives the API that was at it: its maps of written blocks go.
        if let Ok(said) = order(&s.id, "changed status", MONITOR).await {
            let disks: Vec<serde_json::Value> = serde_json::from_str(&said).unwrap_or_default();
            let mut tags: Vec<String> = disks
                .iter()
                .flat_map(|d| d["maps"].as_array().cloned().unwrap_or_default())
                .filter_map(|m| m["store"].as_str().filter(|t| t.starts_with(SEND_MAPS)).map(str::to_string))
                .collect();
            tags.sort();
            tags.dedup();
            for tag in tags {
                let _ = order(&s.id, &format!("changed forget {tag}"), MONITOR).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_says_why_and_when() {
        let said = serde_json::to_vec(&Why { why: "a backup".into(), at: Utc::now() }).unwrap();
        let read: Why = serde_json::from_slice(&said).unwrap();
        assert_eq!(read.why, "a backup");
        assert!((Utc::now() - read.at).num_seconds() < 5);
    }
}
