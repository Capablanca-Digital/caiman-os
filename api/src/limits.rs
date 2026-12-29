//! limits.rs -- how fast a network card of a machine may go.
//!
//! A card may be given a limit into the machine, out of it, or both. It
//! is kept with the card, so it goes wherever the machine goes, and the
//! node that runs the machine holds its tap to it with the kernel's own
//! traffic control:
//!
//! - into the machine, what the tap sends is queued and let out at the
//!   rate (`tbf`): the traffic is delayed, and comes out smooth;
//! - out of the machine, what the tap receives beyond the rate is
//!   dropped (`police`): there is nowhere to queue what has already been
//!   sent, and TCP slows down by itself.
//!
//! Nothing is asked of the monitor or of the machine's system. The node
//! looks every few seconds at the taps of the machines it runs and puts
//! right what is not as the cards say: a machine started, moved here or
//! recovered here is held within a look, and so is one whose node's API
//! was restarted.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

/// The least a card may be held to, in kilobits a second: under it a
/// machine can hardly be reached to take the limit away from inside.
pub const LEAST_KBPS: u64 = 64;
/// The most that is worth asking for: 100 Gbit/s.
pub const MOST_KBPS: u64 = 100_000_000;

/// A card's limits, in kilobits a second, as the machine sees them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    /// What the machine may receive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_kbps: Option<u64>,
    /// What the machine may send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_kbps: Option<u64>,
}

impl Limit {
    pub fn is_none(&self) -> bool {
        self.in_kbps.is_none() && self.out_kbps.is_none()
    }
}

/// A rate as a person writes it: `200M`, `1G`, `1.5G`, `500K`, a bare
/// number of megabits, or `none` for no limit. In kilobits a second.
pub fn parse(word: &str) -> Result<Option<u64>> {
    let w = word.trim().to_ascii_lowercase();
    if matches!(w.as_str(), "none" | "off" | "no" | "0") {
        return Ok(None);
    }
    let w = w.trim_end_matches("bit/s").trim_end_matches("bps").trim_end_matches("bit").trim();
    let (number, times) = match w.chars().last() {
        Some('k') => (&w[..w.len() - 1], 1.0),
        Some('m') => (&w[..w.len() - 1], 1_000.0),
        Some('g') => (&w[..w.len() - 1], 1_000_000.0),
        _ => (w, 1_000.0),
    };
    let Ok(n) = number.trim().parse::<f64>() else {
        bail!("\"{word}\" is not a rate: write it as 200M, 1G, 500K, a number of megabits a second, or none");
    };
    let kbps = (n * times).round();
    if !kbps.is_finite() || kbps < LEAST_KBPS as f64 || kbps > MOST_KBPS as f64 {
        bail!("a limit is between {LEAST_KBPS} kilobits and {} gigabits a second; \"{word}\" is not", MOST_KBPS / 1_000_000);
    }
    Ok(Some(kbps as u64))
}

/// A rate as it is shown: 200M, 1.5G, 500K.
pub fn shown(kbps: u64) -> String {
    let trim = |v: f64| format!("{v:.2}").trim_end_matches('0').trim_end_matches('.').to_string();
    if kbps >= 1_000_000 {
        format!("{}G", trim(kbps as f64 / 1_000_000.0))
    } else if kbps >= 1_000 {
        format!("{}M", trim(kbps as f64 / 1_000.0))
    } else {
        format!("{kbps}K")
    }
}

/// How much may go at once: 20 ms of the rate, and never less than a
/// whole segment of the largest kind a card hands over.
fn burst(kbps: u64) -> u64 {
    (kbps * 1000 / 8 / 50).clamp(32_000, 8_000_000)
}

/// One order for `tc`, and whether its failing matters: taking away what
/// is not there fails, and that is as it should be.
#[derive(Debug, Clone, PartialEq)]
pub struct Order {
    pub args: Vec<String>,
    pub must: bool,
}

pub(crate) fn order(must: bool, words: &str) -> Order {
    Order { args: words.split_whitespace().map(str::to_string).collect(), must }
}

/// The device that queues what a machine sends through `tap`: what
/// comes in from a tap cannot be queued where it comes in, so it is
/// sent through this one, which lets it out at the rate, and comes back
/// as if it had just come in from the tap.
pub fn queue_of(tap: &str) -> String {
    format!("cifb{}", tap.strip_prefix("caim").unwrap_or(tap))
}

/// The orders that leave `tap` held to `limit`, whatever it was held to
/// before: each direction is set or taken away. Both are queued and let
/// out at the rate, so TCP settles close under it; dropping what is over
/// (a `police` filter) left TCP at half the rate in the laboratory.
pub fn orders(tap: &str, limit: &Limit) -> Vec<Order> {
    let mut all = Vec::new();
    match limit.in_kbps {
        Some(k) => all.push(order(true, &format!("tc qdisc replace dev {tap} root tbf rate {k}kbit burst {} latency 50ms", burst(k)))),
        None => all.push(order(false, &format!("tc qdisc del dev {tap} root"))),
    }
    let queue = queue_of(tap);
    match limit.out_kbps {
        Some(k) => {
            // What is already there is not made again; the rest is ours
            // to replace.
            all.push(order(false, &format!("ip link add {queue} type ifb")));
            all.push(order(true, &format!("ip link set {queue} up")));
            all.push(order(true, &format!("tc qdisc replace dev {queue} root tbf rate {k}kbit burst {} latency 50ms", burst(k))));
            all.push(order(false, &format!("tc qdisc add dev {tap} clsact")));
            // After a mirror's filter (prio 5), which lets the frame go on.
            all.push(order(true, &format!(
                "tc filter replace dev {tap} ingress protocol all prio 10 handle 1 flower action mirred egress redirect dev {queue}"
            )));
        }
        None => {
            all.push(order(false, &format!("tc filter del dev {tap} ingress protocol all prio 10")));
            all.push(order(false, &format!("ip link del {queue}")));
        }
    }
    all
}

pub(crate) fn run(order: &Order) -> Result<()> {
    let out = std::process::Command::new(&order.args[0]).args(&order.args[1..]).output();
    match out {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) if order.must => bail!("{}: {}", order.args.join(" "), String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("").trim()),
        Err(e) if order.must => bail!("{} could not be run: {e}", order.args[0]),
        _ => Ok(()),
    }
}

/// Take away the queues of taps that are no longer here: a machine that
/// stopped or left takes its tap with it, not the queue beside it.
fn sweep() {
    let Ok(all) = std::fs::read_dir(crate::networks::sys()) else { return };
    for name in all.flatten().filter_map(|e| e.file_name().into_string().ok()) {
        let Some(rest) = name.strip_prefix("cifb") else { continue };
        if !std::path::Path::new(&format!("{}/caim{rest}", crate::networks::sys())).exists() {
            let _ = run(&order(false, &format!("ip link del {name}")));
        }
    }
}

/// Hold `tap` to `limit` now.
pub fn apply(tap: &str, limit: &Limit) -> Result<()> {
    for order in orders(tap, limit) {
        run(&order)?;
    }
    Ok(())
}

/// What each tap was last held to here, with the tap's number: a tap
/// made anew has another, and nothing of the old one's.
fn held() -> &'static Mutex<HashMap<String, (u64, Limit)>> {
    static HELD: OnceLock<Mutex<HashMap<String, (u64, Limit)>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What could not be done, so that it is said once and not at every look.
fn failed() -> &'static Mutex<std::collections::HashSet<(String, Limit)>> {
    static FAILED: OnceLock<Mutex<std::collections::HashSet<(String, Limit)>>> = OnceLock::new();
    FAILED.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

fn say_failed(tap: &str, wanted: &Limit, e: &anyhow::Error) {
    if failed().lock().unwrap_or_else(|e| e.into_inner()).insert((tap.to_string(), *wanted)) {
        tracing::warn!("limits: {tap} could not be held to its limit (it is tried again at every look): {e:#}");
    }
}

fn done(tap: &str, wanted: &Limit) {
    failed().lock().unwrap_or_else(|e| e.into_inner()).retain(|(t, l)| !(t == tap && l == wanted));
}

/// What is to be done about one tap: `wanted` is what its card says,
/// `number` the tap's own, `before` what was last done here.
#[derive(Debug, PartialEq)]
pub enum Todo {
    Nothing,
    Apply,
}

pub fn todo(wanted: &Limit, number: u64, before: Option<&(u64, Limit)>) -> Todo {
    match before {
        Some((n, limit)) if *n == number && limit == wanted => Todo::Nothing,
        // Never held here, and no limit wanted: a tap nobody touched.
        None if wanted.is_none() => Todo::Nothing,
        // A tap made anew with no limit wanted has nothing on it either.
        Some((n, _)) if *n != number && wanted.is_none() => Todo::Nothing,
        _ => Todo::Apply,
    }
}

fn number_of(tap: &str) -> Option<u64> {
    std::fs::read_to_string(format!("{}/{tap}/ifindex", crate::networks::sys())).ok()?.trim().parse().ok()
}

/// One look: `cards` is every card of every machine running here, as
/// (tap, what it says). What is not as it says is put right, and what
/// could not be is said once in the log and tried again at the next look.
pub fn keep(cards: &[(String, Limit)]) {
    sweep();
    let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
    held.retain(|tap, _| cards.iter().any(|(t, _)| t == tap));
    for (tap, wanted) in cards {
        let Some(number) = number_of(tap) else { continue };
        if todo(wanted, number, held.get(tap)) == Todo::Nothing {
            if wanted.is_none() { held.remove(tap); }
            continue;
        }
        match apply(tap, wanted) {
            Ok(()) => {
                tracing::info!("limits: {tap} held to in {:?} out {:?} kbit/s", wanted.in_kbps, wanted.out_kbps);
                done(tap, wanted);
                if wanted.is_none() { held.remove(tap); } else { held.insert(tap.clone(), (number, *wanted)); }
            }
            Err(e) => say_failed(tap, wanted, &e),
        }
    }
}

/// The same for the cards of one machine, at once: whether all of them
/// are now as they say.
pub fn keep_now(cards: &[(String, Limit)]) -> bool {
    let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
    let mut all = true;
    for (tap, wanted) in cards {
        let Some(number) = number_of(tap) else { continue };
        if todo(wanted, number, held.get(tap)) == Todo::Nothing { continue; }
        match apply(tap, wanted) {
            Ok(()) => {
                done(tap, wanted);
                if wanted.is_none() { held.remove(tap); } else { held.insert(tap.clone(), (number, *wanted)); }
            }
            Err(e) => {
                say_failed(tap, wanted, &e);
                all = false;
            }
        }
    }
    all
}

/// The limits of a machine's cards, each with its tap.
pub fn of(state: &crate::vm::state::VmState) -> Vec<(String, Limit)> {
    let mut all = vec![(state.tap.clone().unwrap_or_else(|| crate::firewall::tap_of(&state.id)), state.limit.unwrap_or_default())];
    all.extend(state.nics.iter().map(|nic| (crate::nics::tap_of(&state.id, nic.n), nic.limit.unwrap_or_default())));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_is_read_as_a_person_writes_it() {
        assert_eq!(parse("200M").unwrap(), Some(200_000));
        assert_eq!(parse("1G").unwrap(), Some(1_000_000));
        assert_eq!(parse("1.5g").unwrap(), Some(1_500_000));
        assert_eq!(parse("500K").unwrap(), Some(500));
        assert_eq!(parse("50").unwrap(), Some(50_000));
        assert_eq!(parse("200Mbit/s").unwrap(), Some(200_000));
        assert_eq!(parse("none").unwrap(), None);
        assert_eq!(parse("0").unwrap(), None);
        assert!(parse("fast").unwrap_err().to_string().contains("not a rate"));
        assert!(parse("10K").unwrap_err().to_string().contains("between"));
        assert!(parse("500G").is_err());
        assert!(parse("-5M").is_err());
    }

    #[test]
    fn a_rate_is_shown_short() {
        assert_eq!(shown(200_000), "200M");
        assert_eq!(shown(1_500_000), "1.5G");
        assert_eq!(shown(500), "500K");
        assert_eq!(shown(parse("2.25M").unwrap().unwrap()), "2.25M");
    }

    #[test]
    fn each_direction_is_set_or_taken_away() {
        let both = orders("caim39590f52", &Limit { in_kbps: Some(200_000), out_kbps: Some(50_000) });
        let said: Vec<String> = both.iter().map(|o| o.args.join(" ")).collect();
        assert_eq!(said, [
            "tc qdisc replace dev caim39590f52 root tbf rate 200000kbit burst 500000 latency 50ms",
            "ip link add cifb39590f52 type ifb",
            "ip link set cifb39590f52 up",
            "tc qdisc replace dev cifb39590f52 root tbf rate 50000kbit burst 125000 latency 50ms",
            "tc qdisc add dev caim39590f52 clsact",
            "tc filter replace dev caim39590f52 ingress protocol all prio 10 handle 1 flower action mirred egress redirect dev cifb39590f52",
        ]);
        // Making what is already there may fail; the rest may not.
        assert_eq!(both.iter().map(|o| o.must).collect::<Vec<_>>(), [true, false, true, true, false, true]);

        let none = orders("caim39590f-2", &Limit::default());
        assert_eq!(none.iter().map(|o| o.args.join(" ")).collect::<Vec<_>>(), [
            "tc qdisc del dev caim39590f-2 root",
            "tc filter del dev caim39590f-2 ingress protocol all prio 10",
            "ip link del cifb39590f-2",
        ]);
        assert!(none.iter().all(|o| !o.must));
        // The queue's name fits where a device's must.
        assert!(queue_of("caim39590f-7").len() <= 15);
    }

    #[test]
    fn a_slow_limit_still_lets_whole_segments_through() {
        // 1 Mbit/s: 20 ms of it is 2.5 kB, less than two frames.
        assert_eq!(burst(1_000), 32_000);
        assert_eq!(burst(1_000_000), 2_500_000);
    }

    #[test]
    fn a_tap_is_touched_only_when_it_is_not_as_its_card_says() {
        let fifty = Limit { in_kbps: Some(50_000), out_kbps: None };
        assert_eq!(todo(&Limit::default(), 7, None), Todo::Nothing);
        assert_eq!(todo(&fifty, 7, None), Todo::Apply);
        assert_eq!(todo(&fifty, 7, Some(&(7, fifty))), Todo::Nothing);
        // The tap was made anew: what was on the old one is gone.
        assert_eq!(todo(&fifty, 9, Some(&(7, fifty))), Todo::Apply);
        // The limit changed, or was taken away.
        assert_eq!(todo(&Limit { in_kbps: Some(10_000), out_kbps: None }, 7, Some(&(7, fifty))), Todo::Apply);
        assert_eq!(todo(&Limit::default(), 7, Some(&(7, fifty))), Todo::Apply);
        assert_eq!(todo(&Limit::default(), 9, Some(&(7, fifty))), Todo::Nothing);
    }

    #[test]
    fn a_limit_is_kept_with_only_what_it_has() {
        let l: Limit = serde_json::from_str(r#"{"inKbps":200000}"#).unwrap();
        assert_eq!(l, Limit { in_kbps: Some(200_000), out_kbps: None });
        assert_eq!(serde_json::to_string(&l).unwrap(), r#"{"inKbps":200000}"#);
        assert!(Limit::default().is_none() && !l.is_none());
    }
}
