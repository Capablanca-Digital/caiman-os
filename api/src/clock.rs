//! The clocks of the nodes.
//!
//! A machine takes its time from the node it starts on, and its clock is
//! moved on by the two nodes' clocks when it is handed from one to the
//! other. So a node whose clock is off hands its error to every machine,
//! and nothing in the machine says why. Two things are watched here, for
//! `alerts` to raise:
//!
//! - how far the clock of each node is from the leader's, which the
//!   leader asks every minute; and
//! - whether each node's system says its clock is kept by the network
//!   (NTP), which each node knows of itself. This is the one that sees
//!   every node being wrong together.
//!
//! Nothing here sets a clock: that is the system's to do.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::alerts::Verdict;

/// How long the readings of a node's clock are kept: the longest time a
/// rule may name, and a little more.
const KEPT_SECS: i64 = 3700;
/// How often the leader reads them (as `alerts` judges), with some slack:
/// a rule needs a reading for each of these in its time.
const EVERY_SECS: i64 = 60;

/// Whether this node's system says its clock is kept by the network:
/// what `timedatectl` shows as "System clock synchronized". Nothing
/// where the system will not say.
pub fn synced() -> Option<bool> {
    // SAFETY: a zeroed `timex` asks for nothing to be changed (modes 0),
    // and the call only fills it in.
    let mut asked: libc::timex = unsafe { std::mem::zeroed() };
    let state = unsafe { libc::adjtimex(&mut asked) };
    (state >= 0).then_some(asked.status & libc::STA_UNSYNC == 0)
}

/// How many times a node's clock is asked for one reading.
const ASKED_TIMES: usize = 3;

/// How far ahead of this node's clock the clock of the node at `at` is,
/// in milliseconds. Nothing when it does not answer.
///
/// An answer says the other clock somewhere between the question and
/// its return, and the middle is taken: so the reading can be wrong by
/// up to half of what the answer took. It is asked a few times and the
/// quickest answer is the one believed.
pub async fn ahead_ms(http: &reqwest::Client, at: &str) -> Option<i64> {
    let mut answers = Vec::new();
    for _ in 0..ASKED_TIMES {
        match once(http, at).await {
            Some(answer) => answers.push(answer),
            // Silent: asking again would only wait again.
            None => break,
        }
    }
    quickest(&answers)
}

/// Of the answers (how long each took, and the clock it gave), the one
/// that took least, if any was quick enough to say anything.
fn quickest(answers: &[(i64, i64)]) -> Option<i64> {
    // An answer that took long says little about when it was given.
    answers.iter().filter(|(took, _)| *took < 1000).min_by_key(|(took, _)| *took).map(|(_, ahead)| *ahead)
}

/// One question: how long the answer took, and how far ahead the clock
/// it gave is of this node's at the middle of that time.
async fn once(http: &reqwest::Client, at: &str) -> Option<(i64, i64)> {
    let (asked_at, asked) = (chrono::Utc::now().timestamp_millis(), std::time::Instant::now());
    let theirs = http
        .get(format!("{at}/cluster/fit"))
        .header(caiman_cluster::node::SECRET_HEADER, crate::cluster::secret())
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .ok()?
        .json::<serde_json::Value>()
        .await
        .ok()?;
    let took = asked.elapsed().as_millis() as i64;
    Some((took, theirs["nowMs"].as_i64()? - (asked_at + took / 2)))
}

/// What the leader has read of each node's clock: when, and how many
/// seconds from its own, whichever way.
fn read() -> &'static Mutex<HashMap<String, Vec<(i64, f64)>>> {
    static READ: OnceLock<Mutex<HashMap<String, Vec<(i64, f64)>>>> = OnceLock::new();
    READ.get_or_init(Default::default)
}

/// The leader read a node's clock, or could not.
pub fn note(node: &str, now: i64, ahead_ms: Option<i64>) {
    let mut read = read().lock().unwrap_or_else(|e| e.into_inner());
    let of = read.entry(node.to_string()).or_default();
    if let Some(ms) = ahead_ms {
        of.push((now, ms.abs() as f64 / 1000.0));
    }
    of.retain(|(at, _)| now - at <= KEPT_SECS);
}

/// Only these nodes are in the cluster, or this node leads no more.
pub fn only(nodes: &[String]) {
    read().lock().unwrap_or_else(|e| e.into_inner()).retain(|name, _| nodes.contains(name));
}

/// A node's clock against a rule: apart by more than `above` seconds at
/// every reading of the last `for_secs`, with no reading missing.
pub fn apart(node: &str, above: f64, for_secs: i64, now: i64) -> Verdict {
    let read = read().lock().unwrap_or_else(|e| e.into_inner());
    judged(read.get(node).map(Vec::as_slice).unwrap_or(&[]), above, for_secs, now)
}

fn judged(readings: &[(i64, f64)], above: f64, for_secs: i64, now: i64) -> Verdict {
    let Some(&(last_at, last)) = readings.last() else { return Verdict::Unknown };
    // Not read lately: a node that does not answer is another rule's.
    if now - last_at > 2 * EVERY_SECS {
        return Verdict::Unknown;
    }
    if last <= above {
        return Verdict::Under(last);
    }
    let lately: Vec<f64> = readings.iter().filter(|(at, _)| now - at <= for_secs).map(|(_, apart)| *apart).collect();
    let whole = readings.first().is_some_and(|(at, _)| now - at >= for_secs - EVERY_SECS / 2) && lately.len() as i64 >= for_secs / EVERY_SECS;
    if whole && lately.iter().all(|apart| *apart > above) { Verdict::Over(last) } else { Verdict::Between }
}

/// Since when this node's clock is not kept by the network.
fn loose() -> &'static Mutex<Option<i64>> {
    static LOOSE: OnceLock<Mutex<Option<i64>>> = OnceLock::new();
    LOOSE.get_or_init(Default::default)
}

/// For how many seconds this node's clock has not been kept by the
/// network: 0 if it is, nothing where the system does not say.
pub fn loose_for(now: i64) -> Option<i64> {
    loose_since(synced(), now)
}

fn loose_since(synced: Option<bool>, now: i64) -> Option<i64> {
    let mut since = loose().lock().unwrap_or_else(|e| e.into_inner());
    match synced? {
        true => {
            *since = None;
            Some(0)
        }
        false => Some((now - *since.get_or_insert(now)).max(1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_is_apart_when_every_reading_of_the_time_says_so() {
        let now = 10_000;
        // Never read, or not lately.
        assert_eq!(judged(&[], 1.0, 120, now), Verdict::Unknown);
        assert_eq!(judged(&[(now - 300, 5.0)], 1.0, 120, now), Verdict::Unknown);
        // Within the mark now: under, whatever came before.
        assert_eq!(judged(&[(now - 120, 5.0), (now - 60, 5.0), (now, 0.2)], 1.0, 120, now), Verdict::Under(0.2));
        // Apart, but not for the whole of the time yet.
        assert_eq!(judged(&[(now, 3.0)], 1.0, 120, now), Verdict::Between);
        assert_eq!(judged(&[(now - 60, 3.0), (now, 3.0)], 1.0, 120, now), Verdict::Between);
        assert_eq!(judged(&[(now - 120, 0.1), (now - 60, 3.0), (now, 3.0)], 1.0, 120, now), Verdict::Between);
        // Apart at every reading of it.
        assert_eq!(judged(&[(now - 120, 3.0), (now - 60, 3.2), (now, 3.1)], 1.0, 120, now), Verdict::Over(3.1));
        // Behind counts as ahead does: `note` keeps how far, not which way.
        note("n-test", now, Some(-2500));
        assert_eq!(apart("n-test", 1.0, 120, now), Verdict::Between);
        only(&[]);
        assert_eq!(apart("n-test", 1.0, 120, now), Verdict::Unknown);
    }

    #[test]
    fn the_quickest_answer_is_the_one_believed() {
        assert_eq!(quickest(&[]), None);
        // The first answer opened the connection and took long: the next ones say it better.
        assert_eq!(quickest(&[(240, 110), (3, 4), (5, -2)]), Some(4));
        // None quick enough to say anything.
        assert_eq!(quickest(&[(1000, 7), (1500, -300)]), None);
        assert_eq!(quickest(&[(1500, -300), (999, 12)]), Some(12));
    }

    #[test]
    fn a_loose_clock_is_counted_from_when_it_was_first_seen_so() {
        assert_eq!(loose_since(None, 100), None);
        assert_eq!(loose_since(Some(true), 100), Some(0));
        assert_eq!(loose_since(Some(false), 100), Some(1));
        assert_eq!(loose_since(Some(false), 400), Some(300));
        assert_eq!(loose_since(Some(true), 500), Some(0));
        assert_eq!(loose_since(Some(false), 600), Some(1));
        loose_since(Some(true), 700);
    }

    #[test]
    fn this_system_says_whether_its_clock_is_kept_or_does_not_say() {
        // Either answer is right here; what matters is that asking changes nothing and does not fail badly.
        let _ = synced();
    }
}
