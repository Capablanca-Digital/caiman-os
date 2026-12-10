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
}

impl Default for Limits {
    fn default() -> Self {
        Self { memory_pct: 100, vcpus_per_core: 4 }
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
}
