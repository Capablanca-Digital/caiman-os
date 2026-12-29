//! Copying what a card carries to a card of another machine.
//!
//! An analyzer or an intrusion detector is a machine like any other; to
//! see what another machine says, every frame of that machine's card is
//! copied to one of its own. The copy is made by the kernel of the node
//! (`tc`, a `mirred` action on the card's tap, both ways), so both
//! machines must be on the same node, and while a mirror is set neither
//! is moved to another by hand or by the balancer.
//!
//! The mirror is kept with the card that is copied, like its limit. The
//! node that runs the machine sets it at each look and takes it away
//! when either tap is gone; a mirror whose other end is not on the node
//! waits, and says so.
//!
//! This shows what a machine says to others: an administrator's to set,
//! and noted with who did.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::limits::{order, run, Order};
use crate::vm::state::VmState;

/// Where the frames of a card are copied to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mirror {
    /// The machine that receives them, by its id.
    pub to: String,
    /// The card of that machine, as `vm nic list` numbers it.
    pub card: u8,
}

/// Before the limit's own filter, which sends the frame elsewhere and
/// ends the looking.
const PRIO: u32 = 5;

/// The orders that leave what `tap` carries copied to `to`, or not
/// copied at all.
pub fn orders(tap: &str, to: Option<&str>) -> Vec<Order> {
    match to {
        Some(to) => vec![
            // The hooks of the tap are there or are made.
            order(false, &format!("tc qdisc add dev {tap} clsact")),
            // What the machine sends, and what it is sent. `continue`
            // lets the frame go on to whatever else looks at it.
            order(true, &format!("tc filter replace dev {tap} ingress protocol all prio {PRIO} handle 1 flower action mirred egress mirror dev {to} continue")),
            order(true, &format!("tc filter replace dev {tap} egress protocol all prio {PRIO} handle 1 flower action mirred egress mirror dev {to} continue")),
        ],
        None => vec![
            order(false, &format!("tc filter del dev {tap} ingress protocol all prio {PRIO}")),
            order(false, &format!("tc filter del dev {tap} egress protocol all prio {PRIO}")),
        ],
    }
}

/// What was last set here: tap → (its number, the tap copied to, that
/// tap's number). A tap made anew has another number and nothing on it.
fn set() -> &'static Mutex<HashMap<String, (u64, String, u64)>> {
    static SET: OnceLock<Mutex<HashMap<String, (u64, String, u64)>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Why a mirror is not copying, for those that are not: tap → words.
fn waiting() -> &'static Mutex<HashMap<String, String>> {
    static WAITING: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    WAITING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn number_of(tap: &str) -> Option<u64> {
    std::fs::read_to_string(format!("{}/{tap}/ifindex", crate::networks::sys())).ok()?.trim().parse().ok()
}

/// The cards of a machine that are mirrored: (card, its tap, where to).
pub fn of(state: &VmState) -> Vec<(u8, String, Mirror)> {
    let mut all = Vec::new();
    if let Some(m) = &state.mirror {
        all.push((0, state.tap.clone().unwrap_or_else(|| crate::firewall::tap_of(&state.id)), m.clone()));
    }
    all.extend(state.nics.iter().filter_map(|nic| nic.mirror.clone().map(|m| (nic.n, crate::nics::tap_of(&state.id, nic.n), m))));
    all
}

/// The tap of the card `card` of `machine`, when it has such a card.
fn tap_of(machine: &VmState, card: u8) -> Option<String> {
    crate::nics::taps(machine).into_iter().find(|(n, _)| *n == card).map(|(_, tap)| tap)
}

/// One mirror as it should be now: the tap it copies to, or why it
/// cannot copy. `here` is every machine this node has.
fn wanted(mirror: &Mirror, here: &[VmState]) -> Result<String, String> {
    let Some(other) = here.iter().find(|v| v.id == mirror.to) else {
        return Err("the machine it copies to is not on this node".into());
    };
    let Some(tap) = tap_of(other, mirror.card) else {
        return Err(format!("{} has no card {}", other.name, mirror.card));
    };
    // A stopped machine keeps its tap, with nobody behind it.
    if other.status != crate::vm::state::VmStatus::Active || number_of(&tap).is_none() {
        return Err(format!("{} is not running", other.name));
    }
    Ok(tap)
}

/// One look: every mirror of every machine running here is set as it
/// says, and what was set for a card that says so no longer is taken
/// away. `running` are the machines running here, `here` all it has.
pub fn keep(running: &[VmState], here: &[VmState]) {
    let mut set = set().lock().unwrap_or_else(|e| e.into_inner());
    let mut waits = HashMap::new();
    let mut seen = Vec::new();
    for machine in running {
        for (_, tap, mirror) in of(machine) {
            let Some(number) = number_of(&tap) else { continue };
            seen.push(tap.clone());
            match wanted(&mirror, here) {
                Ok(to) => {
                    let to_number = number_of(&to).unwrap_or(0);
                    if set.get(&tap) == Some(&(number, to.clone(), to_number)) {
                        continue;
                    }
                    match orders(&tap, Some(&to)).iter().try_for_each(run) {
                        Ok(()) => {
                            tracing::info!("mirrors: what {tap} carries is copied to {to}");
                            set.insert(tap, (number, to, to_number));
                        }
                        Err(e) => {
                            waits.insert(tap.clone(), format!("this node could not set it: {e:#}"));
                            set.remove(&tap);
                        }
                    }
                }
                Err(why) => {
                    if set.remove(&tap).is_some() {
                        let _ = orders(&tap, None).iter().try_for_each(run);
                        tracing::info!("mirrors: {tap} is no longer copied: {why}");
                    }
                    waits.insert(tap, why);
                }
            }
        }
    }
    // What was set for a card that is no longer mirrored, or is gone.
    let gone: Vec<String> = set.keys().filter(|tap| !seen.contains(tap)).cloned().collect();
    for tap in gone {
        set.remove(&tap);
        if number_of(&tap).is_some() {
            let _ = orders(&tap, None).iter().try_for_each(run);
            tracing::info!("mirrors: {tap} is no longer copied");
        }
    }
    *waiting().lock().unwrap_or_else(|e| e.into_inner()) = waits;
}

/// How the mirror of `tap` stands on this node: copying, or why not.
pub fn state_of(tap: &str) -> String {
    if set().lock().unwrap_or_else(|e| e.into_inner()).contains_key(tap) {
        return "copying".into();
    }
    match waiting().lock().unwrap_or_else(|e| e.into_inner()).get(tap) {
        Some(why) => format!("waiting: {why}"),
        None => "waiting".into(),
    }
}

/// Why `state` stays on this node, when a mirror holds it here: it is
/// copied, or it receives the copy.
pub fn holds(state: &VmState, here: &[VmState]) -> Option<String> {
    if let Some((n, _, mirror)) = of(state).into_iter().next() {
        let to = here.iter().find(|v| v.id == mirror.to).map(|v| v.name.clone()).unwrap_or(mirror.to);
        return Some(format!(
            "what its card {n} carries is copied to {to}, which must be on the same node. Take the mirror away first: caimanos vm nic mirror {} {n} --off",
            state.name
        ));
    }
    for other in here.iter().filter(|v| v.id != state.id) {
        if let Some((n, _, _)) = of(other).into_iter().find(|(_, _, m)| m.to == state.id) {
            return Some(format!(
                "it receives a copy of what the card {n} of {} carries, and must be on the same node. Take the mirror away first: caimanos vm nic mirror {} {n} --off",
                other.name, other.name
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mirror_copies_both_ways_and_lets_the_frame_go_on() {
        let said: Vec<String> = orders("caim39590f52", Some("caim0a0b0c-1")).iter().map(|o| o.args.join(" ")).collect();
        assert_eq!(said, [
            "tc qdisc add dev caim39590f52 clsact",
            "tc filter replace dev caim39590f52 ingress protocol all prio 5 handle 1 flower action mirred egress mirror dev caim0a0b0c-1 continue",
            "tc filter replace dev caim39590f52 egress protocol all prio 5 handle 1 flower action mirred egress mirror dev caim0a0b0c-1 continue",
        ]);
        let off = orders("caim39590f52", None);
        assert_eq!(off.iter().map(|o| o.args.join(" ")).collect::<Vec<_>>(), [
            "tc filter del dev caim39590f52 ingress protocol all prio 5",
            "tc filter del dev caim39590f52 egress protocol all prio 5",
        ]);
        assert!(off.iter().all(|o| !o.must));
    }

    #[test]
    fn a_mirror_to_a_machine_that_is_not_here_or_has_no_such_card_waits() {
        let here: Vec<VmState> = Vec::new();
        let why = wanted(&Mirror { to: "vm-0a0b0c0d".into(), card: 0 }, &here).unwrap_err();
        assert!(why.contains("not on this node"), "{why}");
    }

    #[test]
    fn the_mirror_is_looked_at_before_the_limit() {
        // The limit's filter sends the frame to its queue and ends the
        // looking: a mirror after it would see nothing.
        let limit = crate::limits::orders("caim39590f52", &crate::limits::Limit { in_kbps: None, out_kbps: Some(1000) });
        let its: Vec<String> = limit.iter().map(|o| o.args.join(" ")).filter(|o| o.contains("filter replace")).collect();
        assert_eq!(its.len(), 1);
        assert!(its[0].contains(" ingress protocol all prio 10 "), "{}", its[0]);
        assert!(PRIO < 10);
    }
}
