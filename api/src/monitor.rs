//! Bringing back a virtual machine whose monitor died.
//!
//! High availability covers a node that dies. This covers the smaller and
//! more common thing: one machine's `caiman-vmm` ending badly on a node
//! that is otherwise fine. The node starts it again.
//!
//! It does not touch a machine that ended for a reason:
//! - its guest switched itself off (the monitor ended well);
//! - someone stopped or deleted it;
//! - the guard killed it because the node lost the shared store (another
//!   node will run it);
//! - it is being brought back from a lost node (that has its own retry).
//!
//! And it does not go on for ever. A machine that keeps dying is started
//! again after 5 seconds, then 30, then two minutes. After that the node
//! gives up, leaves the machine marked with the last thing its monitor
//! said, and waits for a person. A machine that stays up ten minutes has
//! its count forgotten.
//!
//! It works the same on a node that is in no cluster.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tracing::{error, info, warn};

use crate::vm::state::{VmState, VmStatus};

const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How long to wait before each new start; when they run out, give up.
const WAITS: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(30), Duration::from_secs(120)];
/// A machine that stayed up this long is not one that keeps dying.
const SETTLED: Duration = Duration::from_secs(600);

#[derive(Default)]
struct Tally {
    /// Starts made by this module since the machine last settled.
    starts: usize,
    last_start: Option<Instant>,
    /// When the next start is due.
    due: Option<Instant>,
}

#[derive(Default)]
struct Book {
    /// Machines seen running at the last look, with their process.
    running: HashMap<String, u32>,
    tallies: HashMap<String, Tally>,
    /// How each machine's monitor ended, when this API was there to see it.
    ended: HashMap<String, bool>,
    /// Machines stopped, killed or deleted on purpose.
    on_purpose: HashSet<String>,
}

fn book() -> &'static Mutex<Book> {
    static BOOK: std::sync::OnceLock<Mutex<Book>> = std::sync::OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// A machine is being stopped, killed or deleted on purpose.
pub fn on_purpose(id: &str) {
    let mut book = book().lock().unwrap();
    book.on_purpose.insert(id.to_string());
    book.tallies.remove(id);
}

/// A machine is being started, by anyone: an old "on purpose" that was
/// never matched to an end must not excuse the next one.
pub fn starting(id: &str) {
    book().lock().unwrap().on_purpose.remove(id);
}

/// A machine was started by a person: whatever was counted against it is
/// forgotten.
pub fn started_by_hand(id: &str) {
    let mut book = book().lock().unwrap();
    book.on_purpose.remove(id);
    book.tallies.remove(id);
}

/// This API saw the machine's monitor end, and how.
pub fn saw_end(id: &str, ended_well: bool) {
    book().lock().unwrap().ended.insert(id.to_string(), ended_well);
}

/// What to do about a monitor that ended badly, given how many times this
/// module has already started the machine and how long ago the last was.
#[derive(Debug, PartialEq)]
enum Next {
    StartIn(Duration),
    GiveUp,
}

fn next(starts: usize, since_last_start: Option<Duration>) -> Next {
    // It stayed up long enough: this is a new trouble, not the same one.
    let starts = if since_last_start.is_some_and(|d| d >= SETTLED) { 0 } else { starts };
    match WAITS.get(starts) {
        Some(wait) => Next::StartIn(*wait),
        None => Next::GiveUp,
    }
}

/// A line of a monitor's log as a person would read it: without the colour
/// codes a terminal would have swallowed.
pub fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ ... up to the letter that ends the sequence.
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out.trim().chars().take(200).collect()
}

/// The last thing a machine's monitor wrote.
pub fn last_words(id: &str) -> String {
    std::fs::read_to_string(format!("{}/{id}.vmm.log", crate::vm::state::STATE_DIR))
        .ok()
        .and_then(|log| log.lines().rev().map(plain).find(|l| !l.is_empty()))
        .unwrap_or_else(|| "it said nothing".into())
}

/// Whether a monitor this API did not see end, ended well: it says so in
/// the last lines it wrote.
fn log_says_it_ended_well(id: &str) -> bool {
    std::fs::read_to_string(format!("{}/{id}.vmm.log", crate::vm::state::STATE_DIR))
        .map(|log| log.lines().rev().take(5).any(|l| l.contains(" shutdown")))
        .unwrap_or(false)
}

/// Whether this node is the one that should be running the machine.
async fn wanted_here(id: &str) -> bool {
    match crate::cluster::current().await {
        // Alone, a machine that died without being asked to is wanted.
        None => true,
        Some(cluster) => crate::registry::wanted_running_here(&cluster, id).await,
    }
}

async fn look() {
    // The node is being restarted or switched off: what ends now is ended
    // on purpose, and nothing is started.
    if crate::power::going_off() {
        return;
    }
    let now = Instant::now();
    let alive: HashMap<String, u32> =
        VmState::list_all().into_iter().filter(|vm| vm.is_alive()).filter_map(|vm| vm.pid.map(|pid| (vm.id, pid))).collect();

    // Which machines ended since the last look, and how.
    let ended: Vec<(String, Option<bool>, bool)> = {
        let mut book = book().lock().unwrap();
        // Two ways of knowing. A monitor this API started tells it when it
        // ends, however briefly it lived: one that dies at once, before any
        // look saw it running, must not go unnoticed. One started by an
        // earlier run of this API tells nobody, and is missed at a look.
        let mut gone: Vec<String> = book.running.iter().filter(|(id, pid)| alive.get(*id) != Some(pid)).map(|(id, _)| id.clone()).collect();
        for id in book.ended.keys() {
            if !alive.contains_key(id) && !gone.contains(id) {
                gone.push(id.clone());
            }
        }
        let ended = gone
            .into_iter()
            .map(|id| {
                let how = book.ended.remove(&id);
                let on_purpose = book.on_purpose.remove(&id);
                (id, how, on_purpose)
            })
            .collect();
        book.running = alive.clone();
        ended
    };

    for (id, how, on_purpose) in ended {
        if alive.contains_key(&id) {
            continue; // already running again under another process
        }
        if on_purpose || crate::guard::killed_by_the_guard(&id) {
            continue;
        }
        let ended_well = match how {
            Some(ended_well) => ended_well,
            // Started by an earlier run of this API: nobody was waiting for
            // it, so the record has to be told here.
            None => {
                let ended_well = log_says_it_ended_well(&id);
                crate::registry::exited(&id, ended_well).await;
                ended_well
            }
        };
        if ended_well || !wanted_here(&id).await {
            book().lock().unwrap().tallies.remove(&id);
            continue;
        }
        let decision = {
            let mut book = book().lock().unwrap();
            let tally = book.tallies.entry(id.clone()).or_default();
            let decision = next(tally.starts, tally.last_start.map(|at| now.duration_since(at)));
            match decision {
                Next::StartIn(wait) => {
                    if tally.last_start.is_some_and(|at| now.duration_since(at) >= SETTLED) {
                        tally.starts = 0;
                    }
                    tally.due = Some(now + wait);
                }
                Next::GiveUp => tally.due = None,
            }
            (decision, tally.starts)
        };
        let name = VmState::load(&id).map(|s| s.name).unwrap_or_default();
        if let (Next::StartIn(wait), starts) = &decision {
            crate::events::note(
                crate::events::Level::Warn,
                Some((&id, &name)),
                format!("Its monitor ended badly. Starting it again in {} s (start {} of {}). It said: {}", wait.as_secs(), starts + 1, WAITS.len(), last_words(&id)),
            );
        }
        match decision {
            (Next::StartIn(wait), starts) => warn!(
                "monitor: the monitor of {id} ({name}) ended badly; starting it again in {} s (start {} of {}). It said: {}",
                wait.as_secs(),
                starts + 1,
                WAITS.len(),
                last_words(&id)
            ),
            (Next::GiveUp, _) => {
                let said = last_words(&id);
                error!(
                    "monitor: {id} ({name}) ended badly again after {} starts; leaving it for a person. It said: {said}",
                    WAITS.len()
                );
                crate::events::note(
                    crate::events::Level::Error,
                    Some((&id, &name)),
                    format!("Its monitor ended badly {} times in a row. Left stopped for a person to look at. It said: {said}", WAITS.len() + 1),
                );
                if let Ok(mut state) = VmState::load(&id) {
                    state.status = VmStatus::Error;
                    state.power_state = "Failed".into();
                    state.fault = Some(format!(
                        "Its monitor ended badly {} times in a row and it was left stopped. The last thing it said: {said}",
                        WAITS.len() + 1
                    ));
                    let _ = state.update();
                }
            }
        }
    }

    // Starts that are due.
    let due: Vec<String> = {
        let book = book().lock().unwrap();
        book.tallies.iter().filter(|(_, t)| t.due.is_some_and(|at| at <= now)).map(|(id, _)| id.clone()).collect()
    };
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    for id in due {
        {
            let mut book = book().lock().unwrap();
            if let Some(tally) = book.tallies.get_mut(&id) {
                tally.due = None;
                tally.starts += 1;
                tally.last_start = Some(now);
            }
        }
        if alive.contains_key(&id) || !wanted_here(&id).await {
            continue;
        }
        match crate::vm::runner::restart_vm(&id, &hostname).await {
            Ok(state) => {
                info!("monitor: {id} started again");
                crate::events::note(crate::events::Level::Info, Some((&id, &state.name)), "Started again after its monitor ended badly.");
            }
            // It will be seen not running at the next look only if it ran;
            // a start that could not even be made counts as a bad end.
            Err(e) => {
                warn!("monitor: {id} could not be started again: {e:#}");
                let mut book = book().lock().unwrap();
                book.running.insert(id.clone(), 0);
                book.ended.insert(id, false);
            }
        }
    }
}

/// Runs for the life of the API.
pub async fn run() {
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        look().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_that_keeps_dying_is_started_three_times_and_then_left() {
        assert_eq!(next(0, None), Next::StartIn(Duration::from_secs(5)));
        assert_eq!(next(1, Some(Duration::from_secs(8))), Next::StartIn(Duration::from_secs(30)));
        assert_eq!(next(2, Some(Duration::from_secs(40))), Next::StartIn(Duration::from_secs(120)));
        assert_eq!(next(3, Some(Duration::from_secs(130))), Next::GiveUp);
        assert_eq!(next(9, Some(Duration::from_secs(1))), Next::GiveUp);
    }

    #[test]
    fn a_machine_that_stayed_up_starts_from_the_beginning() {
        // Three starts behind it, but the last one held for ten minutes.
        assert_eq!(next(3, Some(SETTLED)), Next::StartIn(Duration::from_secs(5)));
        assert_eq!(next(3, Some(SETTLED - Duration::from_secs(1))), Next::GiveUp);
    }

    #[test]
    fn a_log_line_is_read_without_its_colour_codes() {
        let line = "\u{1b}[2m2026-12-06T12:48:22.109770Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m caiman_vmm: VM running";
        assert_eq!(plain(line), "2026-12-06T12:48:22.109770Z  INFO caiman_vmm: VM running");
        assert_eq!(plain("  Error: disk is in use  "), "Error: disk is in use");
        assert_eq!(plain("\u{1b}[0m"), "");
    }

    #[test]
    fn what_is_done_on_purpose_is_not_counted() {
        on_purpose("vm-test-purpose");
        assert!(book().lock().unwrap().on_purpose.contains("vm-test-purpose"));
        started_by_hand("vm-test-purpose");
        let book = book().lock().unwrap();
        assert!(!book.on_purpose.contains("vm-test-purpose"));
        assert!(!book.tallies.contains_key("vm-test-purpose"));
    }
}
