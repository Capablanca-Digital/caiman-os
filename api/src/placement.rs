//! On which node a machine should be.
//!
//! One answer for every time the question comes up: a machine is made
//! and nobody said where, a node is lost and its machines must go
//! somewhere, a node is to be emptied. Before this the answers were "the
//! node that was asked" and "the node with fewest machines", and neither
//! looked at whether the machine fitted.
//!
//! A node is counted by what its machines were given, not by what they
//! use this minute: three machines that have just started use little and
//! will not go on doing so. So the sum is over the record: every machine
//! that is meant to be running, with the memory and processors it was
//! made with.
//!
//! Nothing here asks anybody anything. Who may be chosen at all (a node
//! that answers, writes to the store, carries the machine's network, is
//! not being emptied) is for the caller to say, by what it passes.

use std::collections::BTreeMap;

/// What a node has, as it said itself. A node that has not said (one
/// that runs an earlier version) is `None` where this is looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capacity {
    pub cores: u32,
    pub mem_mib: u64,
}

/// Where in the record a node says what it has.
pub fn capacity_key(id: u64) -> String {
    format!("node/{id}/capacity")
}

/// What this node has: its processors and its memory.
pub fn of_this_node() -> Option<Capacity> {
    let cores = std::thread::available_parallelism().ok()?.get() as u32;
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let total_kb: u64 = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(Capacity { cores, mem_mib: total_kb / 1024 })
}

/// What is already on the nodes, or promised to them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Load {
    pub machines: u32,
    pub vcpus: u32,
    pub mem_mib: u64,
    /// The groups of the machines there that must be kept apart.
    pub apart: Vec<String>,
}

/// How full a node may be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Limits {
    /// Memory that may be given to machines, in hundredths of what is
    /// left once the node has kept its own. 100: never more than there is.
    pub memory_pct: u32,
    /// Processors of machines for each processor of the node.
    pub vcpus_per_core: u32,
    /// Disk that may be promised to machines and volumes, in hundredths
    /// of what a node's disk, or the shared store, holds (see `space`).
    pub disk_pct: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self { memory_pct: 100, vcpus_per_core: 4, disk_pct: 100 }
    }
}

/// What a node keeps for itself: its system, this program, the monitors.
/// A sixteenth of its memory, and never less than a gibibyte.
pub fn kept_by_the_node(mem_mib: u64) -> u64 {
    (mem_mib / 16).max(1024)
}

/// The machine to be placed.
#[derive(Clone, Debug, Default)]
pub struct Wanted<'a> {
    pub vcpus: u32,
    pub mem_mib: u64,
    /// A group whose machines are not to share a node, if it is in one.
    pub apart: Option<&'a str>,
    /// The only nodes it may be on, if it was tied to some.
    pub only_on: Option<&'a [u64]>,
}

/// Why a node was not chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unfit {
    NotAllowedThere,
    Memory { free_mib: u64 },
    Processors { vcpus: u32, most: u32 },
    SharesItsGroup,
}

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unfit::NotAllowedThere => write!(f, "it is tied to other nodes"),
            Unfit::Memory { free_mib } => write!(f, "{free_mib} MiB left for machines"),
            Unfit::Processors { vcpus, most } => write!(f, "{vcpus} processors given to machines already, of at most {most}"),
            Unfit::SharesItsGroup => write!(f, "a machine it must be kept apart from is there"),
        }
    }
}

/// Where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub node: u64,
    /// It shares the node with one it was to be kept apart from, because
    /// no node was free of them and running together beats not running.
    pub not_apart: bool,
}

fn fits(wanted: &Wanted, node: u64, capacity: Option<&Capacity>, load: &Load, limits: &Limits, keep_apart: bool) -> Result<(), Unfit> {
    if wanted.only_on.is_some_and(|nodes| !nodes.contains(&node)) {
        return Err(Unfit::NotAllowedThere);
    }
    if keep_apart && wanted.apart.is_some_and(|group| load.apart.iter().any(|g| g == group)) {
        return Err(Unfit::SharesItsGroup);
    }
    // A node that did not say what it has is taken at its word that it is
    // there: nothing to count against.
    let Some(capacity) = capacity else { return Ok(()) };
    let for_machines = capacity.mem_mib.saturating_sub(kept_by_the_node(capacity.mem_mib)) * limits.memory_pct as u64 / 100;
    let free_mib = for_machines.saturating_sub(load.mem_mib);
    if wanted.mem_mib > free_mib {
        return Err(Unfit::Memory { free_mib });
    }
    let most = capacity.cores * limits.vcpus_per_core;
    if load.vcpus + wanted.vcpus > most {
        return Err(Unfit::Processors { vcpus: load.vcpus, most });
    }
    Ok(())
}

/// What a node may give to machines of its memory, under `limits`.
pub fn for_machines(capacity: &Capacity, limits: &Limits) -> u64 {
    capacity.mem_mib.saturating_sub(kept_by_the_node(capacity.mem_mib)) * limits.memory_pct as u64 / 100
}

/// Whether a machine of `vcpus` and `mem_mib` goes on a node that holds
/// `load` without passing the limits: the count that chooses a node,
/// for when somebody named the node. A node that did not say what it has
/// is not counted against.
pub fn has_room(capacity: Option<&Capacity>, load: &Load, limits: &Limits, vcpus: u32, mem_mib: u64) -> Result<(), Unfit> {
    fits(&Wanted { vcpus, mem_mib, ..Default::default() }, 0, capacity, load, limits, false)
}

/// By how much what a node's machines were given passes what it may give
/// them, in MiB. None when it does not, or the node did not say what it has.
pub fn over(capacity: Option<&Capacity>, load: &Load, limits: &Limits) -> Option<u64> {
    let most = for_machines(capacity?, limits);
    (load.mem_mib > most).then(|| load.mem_mib - most)
}

/// How much room the node would have left with the machine on it: the
/// smaller of what is left of its memory and of its processors, in
/// thousandths. A node that did not say what it has comes after every
/// one that did, the emptier by count of machines first.
fn room(wanted: &Wanted, capacity: Option<&Capacity>, load: &Load, limits: &Limits) -> (u8, i64) {
    let Some(capacity) = capacity else { return (0, -(load.machines as i64)) };
    let for_machines = (capacity.mem_mib.saturating_sub(kept_by_the_node(capacity.mem_mib)) * limits.memory_pct as u64 / 100).max(1);
    let most = (capacity.cores * limits.vcpus_per_core).max(1) as u64;
    let memory = for_machines.saturating_sub(load.mem_mib + wanted.mem_mib) * 1000 / for_machines;
    let processors = most.saturating_sub((load.vcpus + wanted.vcpus) as u64) * 1000 / most;
    (1, memory.min(processors) as i64)
}

/// The node for `wanted` among `able`, which are the nodes that may be
/// chosen at all. The one left with most room; of two alike, the lower
/// number, so that everybody who works it out gets the same.
///
/// With `must_be_apart`, a machine that cannot be kept apart from its
/// group is not placed. Without, it is placed with them, and that is said.
///
/// When none will do: why not, node by node.
pub fn place(
    wanted: &Wanted,
    able: &[u64],
    capacity: &BTreeMap<u64, Capacity>,
    load: &BTreeMap<u64, Load>,
    limits: &Limits,
    must_be_apart: bool,
) -> Result<Chosen, Vec<(u64, Unfit)>> {
    let nothing = Load::default();
    let best = |keep_apart: bool| -> Result<u64, Vec<(u64, Unfit)>> {
        let mut why_not = Vec::new();
        let mut best: Option<((u8, i64), u64)> = None;
        for &node in able {
            let (has, holds) = (capacity.get(&node), load.get(&node).unwrap_or(&nothing));
            match fits(wanted, node, has, holds, limits, keep_apart) {
                Ok(()) => {
                    let room = room(wanted, has, holds, limits);
                    if best.is_none_or(|(most, at)| room > most || (room == most && node < at)) {
                        best = Some((room, node));
                    }
                }
                Err(unfit) => why_not.push((node, unfit)),
            }
        }
        best.map(|(_, node)| node).ok_or(why_not)
    };
    match best(true) {
        Ok(node) => Ok(Chosen { node, not_apart: false }),
        Err(why_not) if must_be_apart || wanted.apart.is_none() => Err(why_not),
        Err(why_not) => best(false).map(|node| Chosen { node, not_apart: true }).map_err(|_| why_not),
    }
}

// -- Evening the nodes out ---------------------------------------------------

/// How full a node is, in thousandths: the fuller of its memory and its
/// processors, by what its machines were given.
pub fn fullness(capacity: &Capacity, load: &Load, limits: &Limits) -> u32 {
    let for_machines = (capacity.mem_mib.saturating_sub(kept_by_the_node(capacity.mem_mib)) * limits.memory_pct as u64 / 100).max(1);
    let most = (capacity.cores * limits.vcpus_per_core).max(1) as u64;
    let memory = load.mem_mib * 1000 / for_machines;
    let processors = load.vcpus as u64 * 1000 / most;
    memory.max(processors).min(u32::MAX as u64) as u32
}

/// How far apart the fullest and the emptiest of `nodes` are, in
/// thousandths, and which they are. Nodes that did not say what they
/// have are left out; fewer than two that did, and there is nothing to
/// even out.
pub fn spread(nodes: &[u64], capacity: &BTreeMap<u64, Capacity>, load: &BTreeMap<u64, Load>, limits: &Limits) -> Option<(u32, u64, u64)> {
    let nothing = Load::default();
    let how_full: Vec<(u32, u64)> = nodes.iter().filter_map(|id| Some((fullness(capacity.get(id)?, load.get(id).unwrap_or(&nothing), limits), *id))).collect();
    if how_full.len() < 2 {
        return None;
    }
    let fullest = how_full.iter().copied().max_by_key(|(full, id)| (*full, std::cmp::Reverse(*id)))?;
    let emptiest = how_full.iter().copied().min_by_key(|(full, id)| (*full, *id))?;
    Some((fullest.0 - emptiest.0, fullest.1, emptiest.1))
}

/// A machine that could be moved to even the nodes out.
#[derive(Clone, Debug)]
pub struct Movable {
    pub id: String,
    pub on: u64,
    pub vcpus: u32,
    pub mem_mib: u64,
    pub apart: Option<String>,
    pub only_on: Option<Vec<u64>>,
}

/// One move that would leave the nodes more even.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advice {
    pub id: String,
    pub from: u64,
    pub to: u64,
    /// The distance between fullest and emptiest before and after, in
    /// thousandths.
    pub before: u32,
    pub after: u32,
}

fn take(load: &mut BTreeMap<u64, Load>, m: &Movable) {
    if let Some(there) = load.get_mut(&m.on) {
        there.machines = there.machines.saturating_sub(1);
        there.vcpus = there.vcpus.saturating_sub(m.vcpus);
        there.mem_mib = there.mem_mib.saturating_sub(m.mem_mib);
        if let Some(at) = m.apart.as_ref().and_then(|group| there.apart.iter().position(|g| g == group)) {
            there.apart.remove(at);
        }
    }
}

/// The moves, in order, that would bring the nodes closer than `within`
/// thousandths of each other: at most `most` of them, each the one that
/// helps most at that point, always out of the fullest node, never to a
/// node the machine does not fit on or may not be on, never beside one
/// it is to be kept apart from. Nothing if they are that close already,
/// or no move helps enough.
///
/// A move must bring the nodes at least `worth` thousandths closer to be
/// worth stopping a machine for a moment: without that two nodes would
/// pass the same machine back and forth.
#[allow(clippy::too_many_arguments)]
pub fn advise(machines: &[Movable], able: &[u64], capacity: &BTreeMap<u64, Capacity>, load: &BTreeMap<u64, Load>, limits: &Limits, within: u32, worth: u32, most: usize) -> Vec<Advice> {
    let (mut machines, mut load) = (machines.to_vec(), load.clone());
    let nothing = Load::default();
    let mut advice = Vec::new();
    while advice.len() < most {
        let Some((before, fullest, _)) = spread(able, capacity, &load, limits) else { break };
        if before <= within {
            break;
        }
        // (how far apart after, memory moved, which machine, where to)
        let mut best: Option<(u32, u64, usize, u64)> = None;
        for (at, m) in machines.iter().enumerate().filter(|(_, m)| m.on == fullest) {
            let mut without = load.clone();
            take(&mut without, m);
            for &to in able.iter().filter(|to| **to != fullest) {
                let wanted = Wanted { vcpus: m.vcpus, mem_mib: m.mem_mib, apart: m.apart.as_deref(), only_on: m.only_on.as_deref() };
                if capacity.get(&to).is_none() || fits(&wanted, to, capacity.get(&to), without.get(&to).unwrap_or(&nothing), limits, true).is_err() {
                    continue;
                }
                let mut after = without.clone();
                put(&mut after, to, m.vcpus, m.mem_mib, m.apart.as_deref());
                let Some((apart_after, _, _)) = spread(able, capacity, &after, limits) else { continue };
                let this = (apart_after, m.mem_mib, at, to);
                if best.is_none_or(|b| (this.0, this.1, &machines[this.2].id, this.3) < (b.0, b.1, &machines[b.2].id, b.3)) {
                    best = Some(this);
                }
            }
        }
        let Some((after, _, at, to)) = best.filter(|(after, ..)| after + worth <= before) else { break };
        let moved = machines[at].clone();
        take(&mut load, &moved);
        put(&mut load, to, moved.vcpus, moved.mem_mib, moved.apart.as_deref());
        machines[at].on = to;
        advice.push(Advice { id: moved.id, from: fullest, to, before, after });
    }
    advice
}

/// Count a machine as being on `node` from now on.
pub fn put(load: &mut BTreeMap<u64, Load>, node: u64, vcpus: u32, mem_mib: u64, apart: Option<&str>) {
    let there = load.entry(node).or_default();
    there.machines += 1;
    there.vcpus += vcpus;
    there.mem_mib += mem_mib;
    if let Some(group) = apart {
        there.apart.push(group.to_string());
    }
}

/// Why no node would do, for a person to read. `named` gives each node
/// its name.
pub fn said(why_not: &[(u64, Unfit)], named: impl Fn(u64) -> String) -> String {
    if why_not.is_empty() {
        return "no node is there to take it".into();
    }
    why_not.iter().map(|(node, unfit)| format!("{}: {unfit}", named(*node))).collect::<Vec<_>>().join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three nodes of 4 processors and 8 GiB, as the lab's.
    fn three() -> BTreeMap<u64, Capacity> {
        [1, 2, 3].into_iter().map(|id| (id, Capacity { cores: 4, mem_mib: 8192 })).collect()
    }

    fn small() -> Wanted<'static> {
        Wanted { vcpus: 2, mem_mib: 1024, ..Default::default() }
    }

    #[test]
    fn it_goes_where_most_room_is_left_and_two_alike_give_the_lower_number() {
        let (capacity, limits) = (three(), Limits::default());
        let mut load = BTreeMap::new();
        assert_eq!(place(&small(), &[3, 1, 2], &capacity, &load, &limits, true).unwrap().node, 1);
        put(&mut load, 1, 2, 1024, None);
        assert_eq!(place(&small(), &[3, 1, 2], &capacity, &load, &limits, true).unwrap().node, 2);
        put(&mut load, 2, 2, 1024, None);
        put(&mut load, 3, 1, 512, None);
        assert_eq!(place(&small(), &[1, 2, 3], &capacity, &load, &limits, true).unwrap().node, 3);
        // Few processors left weigh as little memory left does.
        let mut load = BTreeMap::new();
        put(&mut load, 1, 12, 512, None);
        put(&mut load, 2, 2, 2048, None);
        assert_eq!(place(&small(), &[1, 2], &capacity, &load, &limits, true).unwrap().node, 2);
    }

    #[test]
    fn what_was_given_is_what_counts_and_a_node_keeps_its_own() {
        let (capacity, limits) = (three(), Limits::default());
        assert_eq!(kept_by_the_node(8192), 1024);
        assert_eq!(kept_by_the_node(64 << 10), 4096);
        // 8192 less 1024 kept: 7168 for machines.
        let mut load = BTreeMap::new();
        put(&mut load, 1, 2, 6144, None);
        assert!(place(&small(), &[1], &capacity, &load, &limits, true).is_ok());
        put(&mut load, 1, 2, 1024, None);
        let why = place(&small(), &[1], &capacity, &load, &limits, true).unwrap_err();
        assert_eq!(why, vec![(1, Unfit::Memory { free_mib: 0 })]);
        assert_eq!(said(&why, |id| format!("nodo-{id}")), "nodo-1: 0 MiB left for machines");
        // More may be promised than there is, where that was asked for.
        let generous = Limits { memory_pct: 150, ..limits };
        assert!(place(&small(), &[1], &capacity, &load, &generous, true).is_ok());
    }

    #[test]
    fn processors_are_shared_out_up_to_a_limit() {
        let (capacity, limits) = (three(), Limits::default());
        let mut load = BTreeMap::new();
        put(&mut load, 1, 15, 1024, None);
        assert_eq!(place(&small(), &[1], &capacity, &load, &limits, true).unwrap_err(), vec![(1, Unfit::Processors { vcpus: 15, most: 16 })]);
        assert!(place(&Wanted { vcpus: 1, ..small() }, &[1], &capacity, &load, &limits, true).is_ok());
    }

    #[test]
    fn machines_of_a_group_are_kept_apart_or_said_not_to_be() {
        let (capacity, limits) = (three(), Limits::default());
        let replica = Wanted { apart: Some("db"), ..small() };
        let mut load = BTreeMap::new();
        // The emptiest node has one of the group: the next one is taken.
        put(&mut load, 1, 2, 1024, Some("db"));
        put(&mut load, 2, 4, 4096, None);
        put(&mut load, 3, 4, 5120, None);
        assert_eq!(place(&replica, &[1, 2, 3], &capacity, &load, &limits, true).unwrap(), Chosen { node: 2, not_apart: false });
        // One on every node: not placed when they must be apart,
        put(&mut load, 2, 2, 1024, Some("db"));
        put(&mut load, 3, 2, 1024, Some("db"));
        let why = place(&replica, &[1, 2, 3], &capacity, &load, &limits, true).unwrap_err();
        assert!(why.iter().all(|(_, unfit)| *unfit == Unfit::SharesItsGroup));
        // and placed with one of them when running matters more.
        assert_eq!(place(&replica, &[1, 2, 3], &capacity, &load, &limits, false).unwrap(), Chosen { node: 1, not_apart: true });
        // Another group, or none, is nothing to it.
        assert!(!place(&Wanted { apart: Some("web"), ..small() }, &[1, 2, 3], &capacity, &load, &limits, true).unwrap().not_apart);
    }

    #[test]
    fn a_machine_tied_to_some_nodes_goes_nowhere_else() {
        let (capacity, limits, load) = (three(), Limits::default(), BTreeMap::new());
        let tied = Wanted { only_on: Some(&[2, 3]), ..small() };
        assert_eq!(place(&tied, &[1, 2, 3], &capacity, &load, &limits, true).unwrap().node, 2);
        assert_eq!(place(&tied, &[1], &capacity, &load, &limits, true).unwrap_err(), vec![(1, Unfit::NotAllowedThere)]);
        assert_eq!(said(&[], |id| id.to_string()), "no node is there to take it");
    }

    fn machine(id: &str, on: u64, mem_mib: u64) -> Movable {
        Movable { id: id.into(), on, vcpus: 1, mem_mib, apart: None, only_on: None }
    }

    fn loaded(machines: &[Movable]) -> BTreeMap<u64, Load> {
        let mut load = BTreeMap::new();
        for m in machines {
            put(&mut load, m.on, m.vcpus, m.mem_mib, m.apart.as_deref());
        }
        load
    }

    #[test]
    fn nodes_far_apart_are_brought_closer_one_move_at_a_time_and_then_left_alone() {
        let (capacity, limits) = (three(), Limits::default());
        // Five machines on node 1, none elsewhere: 5120 of 7168 MiB.
        let machines: Vec<Movable> = (0..5).map(|i| machine(&format!("vm-{i}"), 1, 1024)).collect();
        let load = loaded(&machines);
        assert_eq!(fullness(&capacity[&1], &load[&1], &limits), 5120 * 1000 / 7168);
        let (apart, fullest, emptiest) = spread(&[1, 2, 3], &capacity, &load, &limits).unwrap();
        assert_eq!((apart, fullest, emptiest), (714, 1, 2));

        let advice = advise(&machines, &[1, 2, 3], &capacity, &load, &limits, 200, 30, 10);
        // Out of the full node, to the two others in turn, until they are close.
        assert!(advice.iter().all(|a| a.from == 1 && a.after < a.before));
        assert_eq!(advice.iter().map(|a| a.to).collect::<Vec<_>>(), vec![2, 3, 2]);
        assert!(advice.last().unwrap().after <= 200);
        // Asked for fewer, fewer are given; and what is close enough is left alone.
        assert_eq!(advise(&machines, &[1, 2, 3], &capacity, &load, &limits, 200, 30, 1).len(), 1);
        assert!(advise(&machines, &[1, 2, 3], &capacity, &load, &limits, 800, 30, 10).is_empty());
        let even = [machine("a", 1, 1024), machine("b", 2, 1024), machine("c", 3, 1024)];
        assert!(advise(&even, &[1, 2, 3], &capacity, &loaded(&even), &limits, 50, 30, 10).is_empty());
    }

    #[test]
    fn a_move_that_does_not_help_enough_is_not_advised() {
        let (capacity, limits) = (three(), Limits::default());
        // One big machine: wherever it goes, the nodes are as far apart.
        let one = [machine("big", 1, 4096)];
        assert!(advise(&one, &[1, 2, 3], &capacity, &loaded(&one), &limits, 100, 30, 10).is_empty());
        // A big one and a small one: only the small one's move helps.
        let two = [machine("big", 1, 4096), machine("small", 1, 1024)];
        let advice = advise(&two, &[1, 2], &capacity, &loaded(&two), &limits, 100, 30, 10);
        assert_eq!(advice.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), vec!["small"]);
        // And not even that one, where a move has to help more to be made.
        assert!(advise(&two, &[1, 2], &capacity, &loaded(&two), &limits, 100, 400, 10).is_empty());
    }

    #[test]
    fn evening_out_keeps_to_the_rules_of_each_machine() {
        let (capacity, limits) = (three(), Limits::default());
        let mut machines: Vec<Movable> = (0..4).map(|i| machine(&format!("vm-{i}"), 1, 1024)).collect();
        // Tied to node 1: they stay, however full it is.
        for m in &mut machines {
            m.only_on = Some(vec![1]);
        }
        assert!(advise(&machines, &[1, 2, 3], &capacity, &loaded(&machines), &limits, 100, 30, 10).is_empty());
        // Free to go to 3 only: none goes to 2.
        for m in &mut machines {
            m.only_on = Some(vec![1, 3]);
        }
        assert!(advise(&machines, &[1, 2, 3], &capacity, &loaded(&machines), &limits, 100, 30, 10).iter().all(|a| a.to == 3));
        // Of a group kept apart with one already on node 2: not to node 2.
        let mut machines: Vec<Movable> = (0..4).map(|i| machine(&format!("vm-{i}"), 1, 1024)).collect();
        machines[0].apart = Some("db".into());
        machines.push(Movable { apart: Some("db".into()), ..machine("db-2", 2, 256) });
        let advice = advise(&machines, &[1, 2, 3], &capacity, &loaded(&machines), &limits, 100, 30, 10);
        assert!(!advice.is_empty());
        assert!(advice.iter().all(|a| !(a.id == "vm-0" && a.to == 2)), "{advice:?}");
        // A node that is not among those that can be used is not moved to.
        assert!(advise(&machines, &[1, 3], &capacity, &loaded(&machines), &limits, 100, 30, 10).iter().all(|a| a.to == 3));
    }

    #[test]
    fn a_node_that_did_not_say_what_it_has_comes_last_and_is_not_refused() {
        let limits = Limits::default();
        let capacity: BTreeMap<u64, Capacity> = [(1, Capacity { cores: 4, mem_mib: 8192 })].into();
        let mut load = BTreeMap::new();
        put(&mut load, 1, 4, 5120, None);
        // The one that said is preferred while the machine fits there,
        assert_eq!(place(&small(), &[1, 2, 3], &capacity, &load, &limits, true).unwrap().node, 1);
        // and when it does not, the emptier of the others by count.
        put(&mut load, 1, 2, 2048, None);
        put(&mut load, 2, 1, 512, None);
        assert_eq!(place(&small(), &[1, 2, 3], &capacity, &load, &limits, true).unwrap().node, 3);
    }

    #[test]
    fn a_named_node_is_counted_as_a_chosen_one() {
        let limits = Limits::default();
        let has = Capacity { cores: 4, mem_mib: 8192 };
        // 8192 less the gibibyte the node keeps: 7168 for machines.
        assert_eq!(for_machines(&has, &limits), 7168);
        let load = Load { machines: 3, vcpus: 6, mem_mib: 6144, apart: vec![] };
        assert!(has_room(Some(&has), &load, &limits, 1, 1024).is_ok());
        assert_eq!(has_room(Some(&has), &load, &limits, 1, 1025), Err(Unfit::Memory { free_mib: 1024 }));
        assert_eq!(has_room(Some(&has), &load, &limits, 11, 512), Err(Unfit::Processors { vcpus: 6, most: 16 }));
        // More may be given when the limit says so, and a node that did not
        // say what it has is not counted against.
        assert!(has_room(Some(&has), &load, &Limits { memory_pct: 120, ..limits }, 1, 2048).is_ok());
        assert!(has_room(None, &load, &limits, 64, 1 << 20).is_ok());
    }

    #[test]
    fn a_node_given_more_than_it_may_is_over_by_that_much() {
        let limits = Limits::default();
        let has = Capacity { cores: 4, mem_mib: 8192 };
        let load = |mem_mib| Load { machines: 1, vcpus: 1, mem_mib, apart: vec![] };
        assert_eq!(over(Some(&has), &load(7168), &limits), None);
        assert_eq!(over(Some(&has), &load(7936), &limits), Some(768));
        assert_eq!(over(Some(&has), &load(7936), &Limits { memory_pct: 120, ..limits }), None);
        assert_eq!(over(None, &load(1 << 20), &limits), None);
    }
}
