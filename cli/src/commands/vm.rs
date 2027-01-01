//! `caimanos vm …`

use clap::{Args, Subcommand};
use serde_json::{json, Map, Value};

use crate::fail::{self, Done, Fail};
use crate::output::Column;
use crate::Run;

const LIST: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("status", &["status"]),
    ("power", &["powerState"]),
    ("node", &["node", "ownerAddr"]),
    ("ip", &["ip"]),
    ("cpus", &["cpus"]),
    ("memory mib", &["memMib"]),
    ("network", &["network"]),
    ("storage", &["storeName", "storage"]),
];
const ONE: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("status", &["status"]),
    ("power", &["powerState"]),
    ("node", &["node", "ownerAddr"]),
    ("ip", &["ip"]),
    ("mac", &["mac"]),
    ("network", &["network"]),
    ("vlan", &["vlan"]),
    ("cpus", &["cpus"]),
    ("memory mib", &["memMib"]),
    ("disk gib", &["diskSizeGib"]),
    ("storage", &["storeName", "storage"]),
    ("firmware", &["firmware"]),
    ("clock", &["clock"]),
    ("fault", &["fault", "error"]),
];

#[derive(Subcommand)]
pub enum Nic {
    /// The network cards of a machine, its first one first.
    #[command(visible_alias = "ls")]
    List { vm: String },
    /// One more network card for a stopped machine, on a network of the
    /// site. Its first card stays the one its way out goes by. With
    /// --trunk the card carries several networks at once, each with its
    /// VLAN tag, for a machine that routes or filters between them: an
    /// administrator's to give, set up from inside the machine, and not
    /// looked into by the machines' firewall.
    Add {
        vm: String,
        /// The network of the site the card goes on (see: caimanos network list).
        #[arg(long, value_name = "NAME", required_unless_present = "trunk", conflicts_with_all = ["trunk", "networks", "native"])]
        network: Option<String>,
        /// A fixed address on that network. Without it the card asks the
        /// site's DHCP.
        #[arg(long, value_name = "ADDRESS", conflicts_with = "trunk")]
        ip: Option<String>,
        /// Make it a trunk.
        #[arg(long, requires = "networks")]
        trunk: bool,
        /// The networks a trunk carries with their VLAN tags: v20,dmz.
        #[arg(long, value_name = "NAMES", value_delimiter = ',', requires = "trunk")]
        networks: Vec<String>,
        /// The one network a trunk carries without a tag, if any.
        #[arg(long, value_name = "NAME", requires = "trunk")]
        native: Option<String>,
    },
    /// Take a card away from a stopped machine, by its number in
    /// `vm nic list`. Never the first one.
    #[command(visible_alias = "rm")]
    Remove { vm: String, card: u8 },
    /// Hold a card to a speed, the first one (0) included, with the
    /// machine running or stopped. It goes with the machine wherever it
    /// runs. A direction not named stays as it is.
    Set {
        vm: String,
        /// The card's number in `vm nic list`.
        card: u8,
        /// The most the machine may receive through it: 200M, 1G, 500K,
        /// or none to take the limit away.
        #[arg(long, value_name = "RATE")]
        limit_in: Option<String>,
        /// The most the machine may send through it.
        #[arg(long, value_name = "RATE")]
        limit_out: Option<String>,
    },
    /// Copy everything a card carries to a card of another machine on the
    /// same node, such as one that runs an analyzer, until taken away
    /// with --off. For administrators. While it is set neither machine
    /// is moved to another node.
    Mirror {
        vm: String,
        /// The card's number in `vm nic list`.
        card: u8,
        /// The machine that receives the copy.
        #[arg(long, value_name = "MACHINE", required_unless_present = "off")]
        to: Option<String>,
        /// The card of that machine; its first when not said. One of its
        /// own, on no network it needs, is best: it is filled with frames
        /// meant for others.
        #[arg(long, value_name = "CARD", default_value_t = 0)]
        to_card: u8,
        /// Stop copying.
        #[arg(long, conflicts_with = "to")]
        off: bool,
    },
    /// Write down what a card carries, to be read with Wireshark: waits
    /// for it to end and fetches the pcap file. For administrators; the
    /// machine must be running. With no filter, everything is kept.
    Capture {
        vm: String,
        /// The card's number in `vm nic list`.
        card: u8,
        /// How long, at most 300.
        #[arg(long, default_value_t = 30)]
        seconds: u64,
        /// Only what goes to or comes from this address.
        #[arg(long, value_name = "ADDRESS")]
        host: Option<String>,
        /// Only TCP and UDP to or from this port.
        #[arg(long)]
        port: Option<u16>,
        /// The most its file may hold, at most 100.
        #[arg(long, default_value_t = 100)]
        megabytes: u64,
        /// Where to leave the file. MACHINE-nicN.pcap here when not said.
        #[arg(long, short = 'w', value_name = "FILE")]
        write: Option<std::path::PathBuf>,
        /// End the one that is running now, and fetch what it has.
        #[arg(long, conflicts_with_all = ["host", "port"])]
        stop: bool,
    },
}


const NICS: &[Column] = &[
    ("card", &["n"]),
    ("network", &["network"]),
    ("address", &["ip"]),
    ("mac", &["mac"]),
    ("tap", &["tap"]),
    ("in mbit/s", &["inMbps"]),
    ("out mbit/s", &["outMbps"]),
    ("dropped in", &["droppedIn"]),
    ("dropped out", &["droppedOut"]),
    ("limit in", &["limitIn"]),
    ("limit out", &["limitOut"]),
    ("capturing", &["capturing"]),
    ("mirrored to", &["mirroredTo"]),
];

/// A rate in kilobits a second as it is shown: 200M, 1.5G, 500K.
fn rate_shown(kbps: u64) -> String {
    let trim = |v: f64| format!("{v:.2}").trim_end_matches('0').trim_end_matches('.').to_string();
    if kbps >= 1_000_000 {
        format!("{}G", trim(kbps as f64 / 1_000_000.0))
    } else if kbps >= 1_000 {
        format!("{}M", trim(kbps as f64 / 1_000.0))
    } else {
        format!("{kbps}K")
    }
}

/// The cards as the API gave them, with the words a person reads where
/// it gave nothing.
fn cards_shown(cards: &Value) -> Vec<Value> {
    cards
        .as_array()
        .into_iter()
        .flatten()
        .map(|card| {
            let mut shown = card.clone();
            let first = card["first"] == json!(true);
            if card["network"].is_null() {
                shown["network"] = json!("internal");
            }
            if card["ip"].is_null() {
                shown["ip"] = json!(if (first && card["network"].is_null()) || card["trunk"].is_object() { "-" } else { "DHCP" });
            }
            // What it carries, as the machine sees it; a dash for a card
            // nobody is reading, which is one of a machine that is not running.
            for key in ["inMbps", "outMbps", "droppedIn", "droppedOut"] {
                let read = &card["traffic"][key];
                shown[key] = if read.is_null() { json!("-") } else { read.clone() };
            }
            if let Some(tagged) = card["trunk"]["networks"].as_array() {
                let tagged = tagged.iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join(",");
                shown["network"] = json!(match card["trunk"]["native"].as_str() {
                    Some(native) => format!("trunk: {tagged} + {native} untagged"),
                    None => format!("trunk: {tagged}"),
                });
            }
            shown["mirroredTo"] = json!(match &card["mirror"] {
                Value::Null => "-".to_string(),
                m => format!(
                    "{}:{}{}",
                    m["toName"].as_str().or(m["to"].as_str()).unwrap_or("?"),
                    m["card"],
                    if m["state"] == json!("copying") { String::new() } else { format!(" ({})", m["state"].as_str().unwrap_or("waiting")) }
                ),
            });
            shown["capturing"] = json!(if card["capturing"] == json!(true) { "YES" } else { "-" });
            for (key, from) in [("limitIn", "inKbps"), ("limitOut", "outKbps")] {
                shown[key] = json!(card["limit"][from].as_u64().map(rate_shown).unwrap_or_else(|| "-".into()));
            }
            shown
        })
        .collect()
}

#[derive(Subcommand)]
pub enum Disk {
    /// The disks of a machine, the one it starts from first.
    #[command(visible_alias = "ls")]
    List { vm: String },
    /// One more disk for a stopped machine: a new empty one (--size) or a
    /// block device of its node (--device).
    Add {
        vm: String,
        /// A new empty disk of this size, beside the machine's first: 10G, 500G.
        #[arg(long, value_name = "SIZE", conflicts_with = "device")]
        size: Option<String>,
        /// A block device of the machine's node, such as an LVM volume:
        /// /dev/vg/data. The machine stays on that node.
        #[arg(long, value_name = "PATH")]
        device: Option<String>,
        /// host: through the node's cache. direct: past it. As the kind
        /// of disk has it when not given (a file host, a device direct).
        #[arg(long, value_parser = ["host", "direct"])]
        cache: Option<String>,
    },
    /// Take a disk away from a stopped machine. One made with --size is
    /// deleted; a device of the node is left as it is.
    #[command(visible_alias = "rm")]
    Remove { vm: String, disk: String },
}

#[derive(Subcommand)]
pub enum Snapshot {
    /// The snapshots of a machine, the oldest first.
    #[command(visible_alias = "ls")]
    List { vm: String },
    /// Keep a machine as it is now, every disk of it. Made at once where
    /// the file system shares blocks between files (XFS with reflink,
    /// btrfs); a whole copy of each disk elsewhere, as on a store on a
    /// LUN, and then only of a stopped machine. A running one is stopped
    /// for the moment it takes.
    Take {
        vm: String,
        /// What to call it: before-upgrade.
        #[arg(long, value_name = "NAME")]
        name: String,
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
        /// Of a running machine: what it has in memory too. Going back
        /// to the snapshot then leaves it as it was at that moment,
        /// running. It is stopped while its memory is written.
        #[arg(long)]
        memory: bool,
    },
    /// Put a stopped machine's disks, processors and memory size back as
    /// a snapshot has them. What its disks hold now is lost. A snapshot
    /// taken with --memory leaves the machine suspended at that moment:
    /// `start` goes on from there.
    Revert {
        vm: String,
        /// The snapshot, by its name or its id.
        snapshot: String,
        /// Of a snapshot taken with --memory: go back to its disks alone,
        /// and the machine starts afresh from them.
        #[arg(long)]
        disks_only: bool,
    },
    /// Delete one snapshot. The machine and its other snapshots stay.
    #[command(visible_alias = "rm")]
    Delete { vm: String, snapshot: String },
}

const SNAPSHOTS: &[Column] = &[
    ("snapshot", &["name"]),
    ("id", &["id"]),
    ("taken", &["takenAt"]),
    ("by", &["by"]),
    ("holds", &["holds"]),
    ("size", &["size"]),
    ("copy", &["copy"]),
    ("description", &["description"]),
];

/// Snapshots as the API gave them, with what a person reads.
fn snapshots_shown(snapshots: &Value) -> Vec<Value> {
    let one = |s: &Value| {
        let mut s = with_sizes(&json!([s])).pop().unwrap_or_default();
        s["id"] = snapshots_id(&s);
        let disks = s["disks"].as_array().map_or(0, Vec::len);
        let disks = if disks == 1 { "1 disk".to_string() } else { format!("{disks} disks") };
        s["holds"] = json!(if s["memory"] == json!(true) { format!("{disks}, memory") } else { disks });
        s["copy"] = json!(if s["sharedBlocks"] == json!(true) { "shared blocks" } else { "whole" });
        s["takenAt"] = json!(s["takenAt"].as_str().unwrap_or("").chars().take(19).collect::<String>().replace('T', " "));
        s
    };
    match snapshots {
        Value::Array(all) => all.iter().map(one).collect(),
        other => vec![one(other)],
    }
}

/// `with_sizes` is for disks, where "boot" takes the id's place.
fn snapshots_id(shown: &Value) -> Value {
    shown["disks"].as_array().and(shown.get("id")).cloned().unwrap_or_default()
}

const DISKS: &[Column] = &[
    ("disk", &["id"]),
    ("kind", &["kind"]),
    ("size", &["size"]),
    ("cache", &["cache"]),
    ("path", &["path"]),
];

/// "10G" or "10" as gibibytes: a disk is not made by the megabyte.
pub fn gibibytes(text: &str) -> Result<u64, Fail> {
    let t = text.trim();
    let number = t.strip_suffix(['g', 'G']).unwrap_or(t);
    number.trim().parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| Fail::usage(format!("\"{text}\" is not a disk size (use 10G or 10, in GiB)")))
}

/// The disks as the API gave them, with a size a person reads.
fn with_sizes(disks: &Value) -> Vec<Value> {
    disks
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let mut d = d.clone();
            let size = match d["bytes"].as_u64() {
                Some(bytes) if bytes % (1 << 30) == 0 => format!("{} GiB", bytes >> 30),
                Some(bytes) => format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64),
                None => "?".into(),
            };
            d["size"] = json!(size);
            if d["boot"] == json!(true) {
                d["id"] = json!("boot");
            }
            d
        })
        .collect()
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Vm {
    /// Every machine of the cluster.
    #[command(visible_alias = "ls")]
    List,
    /// One machine, by id or by name.
    Show { vm: String },
    /// Make a machine and start it.
    Create(Create),
    /// Start a stopped machine.
    Start {
        vm: String,
        /// Start it even if its node is left past the cluster's limits
        /// of memory and processors (see: caimanos drs status). For an
        /// administrator of the cluster; it is noted who did.
        #[arg(long)]
        force: bool,
    },
    /// Ask the machine to shut down. Its system decides, and the machine
    /// is stopped once it has switched itself off.
    #[command(visible_alias = "shutdown")]
    Stop {
        vm: String,
        /// Wait up to this many seconds for it to be off.
        #[arg(long, value_name = "SECONDS")]
        wait: Option<u64>,
    },
    /// Ask the machine to shut down, and start it again when it has.
    Reboot { vm: String },
    /// End it at once and start it again, as the reset button would.
    Reset { vm: String },
    /// Hold the running machine where it is, in memory. Nothing is saved.
    Pause { vm: String },
    /// Let a paused machine go on.
    #[command(visible_alias = "resume")]
    Continue { vm: String },
    /// Change a stopped machine: its processors or memory, its name, the
    /// kind of network card or disk its system sees. Where it may be
    /// (--apart, --nodes) can be changed while it runs.
    Set {
        vm: String,
        #[arg(long)]
        cpus: Option<u8>,
        /// In MiB, or with a unit: 512M, 2G.
        #[arg(long, value_name = "SIZE")]
        memory: Option<String>,
        /// Another name. The name its own system uses is not touched.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The network card its system sees. e1000 only for a machine
        /// that starts from its own disk; a system without the driver
        /// for the new one (cloud images of Linux often have no e1000)
        /// starts with no network.
        #[arg(long, value_name = "MODEL", value_parser = ["virtio", "e1000"])]
        net_model: Option<String>,
        /// What its disks are on. nvme only for a machine that starts
        /// from its own disk; a system without the driver for the new
        /// one does not start.
        #[arg(long, value_name = "BUS", value_parser = ["virtio", "nvme"])]
        disk_bus: Option<String>,
        /// Give it a screen, or take it away: a plain graphics card its
        /// firmware and its system draw on, which `vm screenshot` reads.
        /// Only for a machine that starts from its own disk.
        #[arg(long, value_name = "on|off", value_parser = ["on", "off"])]
        display: Option<String>,
        /// What the clock on its board shows: "utc" (what Linux expects)
        /// or a time zone such as Europe/Madrid, whose wall clock it
        /// then shows, summer and winter (what Windows expects). The
        /// time the system sets the clock to is kept either way.
        #[arg(long, value_name = "utc|ZONE")]
        clock: Option<String>,
        /// Put it on another network: a named network of the site, or
        /// "default" for the internal one. Without --ip it takes the
        /// address that network gives.
        #[arg(long, value_name = "NAME")]
        network: Option<String>,
        /// Another address on its network, or "auto". A machine that
        /// starts from its own disk takes it by being set up again at
        /// its next start, the first time: new SSH host keys, and the
        /// root password, keys and host name it was made with.
        #[arg(long, value_name = "ADDRESS")]
        ip: Option<String>,
        /// Keep it on another node than the other machines of this
        /// group (two replicas of one service, say). "none" takes it out
        /// of its group. Changes nothing now: it counts the next time
        /// the machine is placed or moved.
        #[arg(long, value_name = "GROUP")]
        apart: Option<String>,
        /// The only nodes it may be on, separated by commas. "any" unties it.
        #[arg(long, value_name = "NODES")]
        nodes: Option<String>,
    },
    /// Make a new machine with a copy of every disk of a stopped machine,
    /// or of one of its snapshots.
    Clone {
        vm: String,
        /// The name of the new machine.
        #[arg(long, value_name = "NAME")]
        name: String,
        /// Copy the disks this snapshot of the machine holds, by its name
        /// or id, instead of the machine's as they are now. The machine
        /// may be running then. The memory a snapshot holds is not used.
        #[arg(long, value_name = "SNAPSHOT")]
        snapshot: Option<String>,
        /// Make it even if its node is left past the cluster's limits.
        /// For an administrator of the cluster.
        #[arg(long)]
        force: bool,
    },
    /// The machine's disks: see them, give it one more, take one away.
    #[command(subcommand)]
    Disk(Disk),
    /// The machine's network cards: see them, give it one more on a
    /// network of the site, take one away.
    #[command(subcommand)]
    Nic(Nic),
    /// The machine as it was at a moment: keep it, go back to it.
    #[command(subcommand)]
    Snapshot(Snapshot),
    /// Save the running machine to disk and end it. `start` goes on from where it was.
    Suspend { vm: String },
    /// Stop it at once, as pulling the plug would.
    Kill { vm: String },
    /// Delete the machine and its disk.
    #[command(visible_alias = "rm")]
    Delete { vm: String },
    /// Move a machine on shared storage to another node. A stopped one
    /// arrives stopped. A running one keeps running while it is copied
    /// and stops only for a moment at the end.
    Move {
        vm: String,
        /// The node to move it to: its address or host name.
        #[arg(long, value_name = "NODE")]
        to: String,
        /// The longest a running machine should be stopped, in
        /// milliseconds (300 unless said).
        #[arg(long, value_name = "MS")]
        downtime: Option<u64>,
        /// Finish even if the machine writes to memory too fast to be
        /// moved within that: it is stopped for as long as it takes.
        #[arg(long)]
        allow_stop: bool,
        /// Suspend it, send it and resume it instead: stopped for seconds.
        #[arg(long, conflicts_with = "allow_stop")]
        with_stop: bool,
        /// Compare every page of memory on arrival before it may run
        /// there. Slower; for testing.
        #[arg(long)]
        verify: bool,
        /// Say where the time the machine was stopped went.
        #[arg(long)]
        timing: bool,
        /// Send its memory as it is, not packed: spares the node it is
        /// on a processor for the seconds of the move, and sends more.
        #[arg(long)]
        no_compress: bool,
        /// Move a running machine even if the node it goes to is left
        /// past the cluster's limits. For an administrator of the cluster.
        #[arg(long)]
        force: bool,
    },
    /// Send a machine to a cluster linked with this one. Its disks go
    /// over the link and are read again there, whole, before the machine
    /// is made; only then is it deleted here. With --clone it stays here
    /// too. Switched off, or with --live as it runs: a copy of it
    /// (--clone --live), or the machine itself, handed over running, if
    /// it is on a network of the site that both clusters have.
    Send {
        vm: String,
        /// The linked cluster it goes to, by its name (caimanos link list).
        #[arg(long, value_name = "CLUSTER")]
        to: String,
        /// Keep it here too: what arrives there is a copy.
        #[arg(long)]
        clone: bool,
        /// The name it has there. Its own unless said.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The store of that cluster its disks go to; local for the disk
        /// of the node that takes it.
        #[arg(long, value_name = "STORE")]
        storage: Option<String>,
        /// The network of that cluster it goes on; default for the
        /// machines' own. The one of the same name unless said.
        #[arg(long, value_name = "NETWORK")]
        network: Option<String>,
        /// Let it be given an address there instead of keeping its own.
        #[arg(long)]
        new_address: bool,
        /// It is running and goes on running: with --clone, the copy is
        /// of it as it stood at one moment, as after a power cut.
        #[arg(long)]
        live: bool,
    },
    /// What is on the machine's screen now, saved as a PNG. For a
    /// machine that has a screen (`vm set --display on`) and is running.
    Screenshot {
        vm: String,
        /// The file to write; the machine's name and ".png" when not given.
        #[arg(short = 'f', long, value_name = "FILE")]
        file: Option<std::path::PathBuf>,
    },
    /// Press keys on the machine's keyboard, one after another: a key by
    /// itself (`enter`, `f8`, `a`) or several held together
    /// (`ctrl+alt+delete`, `win+r`). For a machine that has a screen.
    Key {
        vm: String,
        /// The keys: enter, esc, tab, space, backspace, delete, insert,
        /// home, end, pageup, pagedown, up, down, left, right, f1 to f12,
        /// a letter or a digit, with ctrl, alt, altgr, shift or win held
        /// before a plus sign. Or a key by the name browsers give it
        /// (NumpadEnter, IntlBackslash).
        #[arg(required = true, value_name = "KEYS")]
        keys: Vec<String>,
    },
    /// Type a text on the machine's keyboard, as on a keyboard with the
    /// US layout: the machine reads keys, not letters, so one set to
    /// another layout reads some of them as other characters.
    Type {
        vm: String,
        text: String,
        /// Press Enter after the text.
        #[arg(long)]
        enter: bool,
    },
    /// Move the machine's mouse, click or turn its wheel.
    Mouse {
        vm: String,
        /// Move it by so many points: right and down, or left and up with
        /// a minus sign (--move=-200,-100).
        #[arg(long = "move", value_name = "RIGHT,DOWN", allow_hyphen_values = true)]
        by: Option<String>,
        /// Click a button, after moving.
        #[arg(long, value_parser = ["left", "right", "middle"], value_name = "BUTTON")]
        click: Option<String>,
        /// Turn the wheel so many notches down, or up with a minus sign.
        #[arg(long, value_name = "NOTCHES", allow_hyphen_values = true)]
        wheel: Option<i32>,
    },
    /// What the machine has written to its console.
    Log {
        vm: String,
        /// Only the last N lines.
        #[arg(short = 'n', long, value_name = "N")]
        lines: Option<usize>,
    },
    /// What the machine used over the last hour, day, week or thirty
    /// days, on whichever nodes it ran.
    Usage {
        vm: String,
        #[command(flatten)]
        asked: super::usage::Asked,
        /// What its network cards carried, in megabits a second, instead
        /// of processor and memory.
        #[arg(long)]
        network: bool,
        /// With --network: one card alone, by its number in `vm nic list`.
        /// A machine with one card has nothing kept apart for it.
        #[arg(long, value_name = "N", requires = "network")]
        card: Option<u8>,
    },
    /// What has happened to this machine.
    History {
        vm: String,
        #[arg(short = 'n', long, default_value_t = 50, value_name = "N")]
        limit: usize,
    },
}

#[derive(Args)]
pub struct Create {
    /// The machine's name.
    pub name: String,
    #[arg(long, default_value_t = 1)]
    pub cpus: u8,
    /// Memory: 1024 (MiB), 2G, 512M.
    #[arg(long, default_value = "1024", value_name = "SIZE")]
    pub memory: String,
    /// The base image, by its file name: one on the shared store (see
    /// `caimanos image list`) or in the node's own image store.
    #[arg(long, value_name = "FILE")]
    pub image: Option<String>,
    /// Grow the disk to this many GiB.
    #[arg(long, value_name = "GIB")]
    pub disk: Option<u64>,
    /// A named network of the site. Without it: the internal network.
    /// Repeat it for a machine with more than one network card, one on
    /// each network, the first one named being its first card's: the
    /// one its way out goes by. `default` is the internal network, and
    /// only the first card can be on it. More than one needs --firmware.
    #[arg(long, value_name = "NAME")]
    pub network: Vec<String>,
    /// A fixed address on that network: the first one, when there are several.
    #[arg(long, value_name = "ADDRESS")]
    pub ip: Option<String>,
    /// The node to make it on. Without it: the one with most room, when
    /// its image and its disk are on the shared store; the one asked
    /// otherwise.
    #[arg(long, value_name = "NODE")]
    pub node: Option<String>,
    /// Make it even if its node is left past the cluster's limits of
    /// memory and processors. For an administrator of the cluster.
    #[arg(long)]
    pub force: bool,
    /// Where its disk goes: local, shared (the default when the node has the shared store), or another store by name (see: caimanos store list).
    #[arg(long, value_name = "WHERE")]
    pub storage: Option<String>,
    /// On a replicated store: how many nodes keep a copy of its disk, 2 (the default, with a third node to break ties) or 3.
    #[arg(long, value_name = "2|3")]
    pub copies: Option<u8>,
    /// A public key allowed to log in as root: the key itself or a file holding it. May be repeated.
    #[arg(long = "ssh-key", value_name = "KEY|FILE")]
    pub ssh_keys: Vec<String>,
    /// A file holding the root password (a password on the command line would be seen by others).
    #[arg(long, value_name = "FILE")]
    pub root_password_file: Option<String>,
    /// Boot through UEFI firmware from the image's own disk: "default", or a firmware file.
    #[arg(long, value_name = "NAME", default_missing_value = "default", num_args = 0..=1)]
    pub firmware: Option<String>,
    /// virtio (the default) or nvme. Needs --firmware.
    #[arg(long, value_name = "BUS")]
    pub disk_bus: Option<String>,
    /// virtio (the default) or e1000. Needs --firmware.
    #[arg(long, value_name = "MODEL")]
    pub net_model: Option<String>,
    /// Let the machine run virtual machines of its own.
    #[arg(long)]
    pub nested: bool,
    /// Give the machine a screen (see `vm set --display`). Needs --firmware.
    #[arg(long)]
    pub display: bool,
    /// What the clock on its board shows: "utc" (the usual) or a time
    /// zone such as Europe/Madrid (see `vm set --clock`).
    #[arg(long, value_name = "utc|ZONE")]
    pub clock: Option<String>,
}

/// `1024`, `512M`, `2G` as MiB.
pub fn mebibytes(text: &str) -> Result<u64, Fail> {
    let t = text.trim();
    let (number, times) = match t.chars().last().map(|c| c.to_ascii_lowercase()) {
        Some('g') => (&t[..t.len() - 1], 1024),
        Some('m') => (&t[..t.len() - 1], 1),
        _ => (t, 1),
    };
    number.trim().parse::<u64>().ok().filter(|n| *n > 0).map(|n| n * times).ok_or_else(|| Fail::usage(format!("\"{text}\" is not a memory size (use 1024, 512M or 2G)")))
}

/// What `vm create` sends: only what was said, so the API's own defaults stand.
pub fn request(c: &Create) -> Result<Value, Fail> {
    let mut body = Map::new();
    body.insert("name".into(), json!(c.name));
    body.insert("cpus".into(), json!(c.cpus));
    body.insert("memMib".into(), json!(mebibytes(&c.memory)?));
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            body.insert(key.into(), value);
        }
    };
    put("baseImage", c.image.as_ref().map(|v| json!(v)));
    put("diskGib", c.disk.map(|v| json!(v)));
    put("network", c.network.first().map(|v| json!(v)));
    put("moreNetworks", (c.network.len() > 1).then(|| json!(c.network[1..])));
    put("ip", c.ip.as_ref().map(|v| json!(v)));
    put("node", c.node.as_ref().map(|v| json!(v)));
    put("force", c.force.then(|| json!(true)));
    put("storage", c.storage.as_ref().map(|v| json!(v)));
    put("copies", c.copies.map(|v| json!(v)));
    put("firmware", c.firmware.as_ref().map(|v| json!(v)));
    put("diskBus", c.disk_bus.as_ref().map(|v| json!(v)));
    put("netModel", c.net_model.as_ref().map(|v| json!(v)));
    put("nestedVirt", c.nested.then_some(json!(true)));
    put("display", c.display.then_some(json!(true)));
    put("clock", c.clock.as_ref().map(|v| json!(v)));
    if !c.ssh_keys.is_empty() {
        let mut keys = Vec::new();
        for given in &c.ssh_keys {
            // A key reads "ssh-ed25519 AAAA… name"; anything else is a file.
            if given.contains(' ') {
                keys.push(given.trim().to_string());
            } else {
                let text = std::fs::read_to_string(given).map_err(|e| Fail::usage(format!("reading the key file {given}: {e}")))?;
                keys.extend(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string));
            }
        }
        put("sshKeys", Some(json!(keys)));
    }
    if let Some(file) = &c.root_password_file {
        let text = std::fs::read_to_string(file).map_err(|e| Fail::usage(format!("reading the password file {file}: {e}")))?;
        put("rootPassword", Some(json!(text.trim_end_matches(['\n', '\r']))));
    }
    Ok(Value::Object(body))
}

/// The machine meant by an id or a name.
pub async fn find(run: &mut Run, wanted: &str) -> Done<Value> {
    let all = run.api.get("/api/vms").await?;
    let all = all.as_array().cloned().unwrap_or_default();
    if let Some(vm) = all.iter().find(|vm| vm["id"] == wanted) {
        return Ok(vm.clone());
    }
    let named: Vec<&Value> = all.iter().filter(|vm| vm["name"] == wanted).collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(Fail::new(fail::NOT_FOUND, format!("there is no machine with the id or name \"{wanted}\""))),
        many => Err(Fail::usage(format!(
            "{} machines are named \"{wanted}\"; say which by its id: {}",
            many.len(),
            many.iter().filter_map(|vm| vm["id"].as_str()).collect::<Vec<_>>().join(", ")
        ))),
    }
}

/// Where a screenshot goes when no file is given: the machine's name,
/// with whatever a file name cannot hold made a dash.
fn screenshot_file(name: &str) -> std::path::PathBuf {
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect();
    format!("{}.png", if safe.trim_matches(|c| c == '.' || c == '-').is_empty() { "screen" } else { safe.as_str() }).into()
}

/// The key a short name means, by the name the machine's keyboard knows
/// it under. A name it does not know goes as it is: the API says so.
fn key_named(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let known = match lower.as_str() {
        "ctrl" | "control" => "ControlLeft",
        "alt" => "AltLeft",
        "altgr" => "AltRight",
        "shift" => "ShiftLeft",
        "win" | "meta" | "super" => "MetaLeft",
        "enter" | "return" => "Enter",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" => "Space",
        "backspace" => "Backspace",
        "del" | "delete" => "Delete",
        "ins" | "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" => "PageDown",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "menu" => "ContextMenu",
        "printscreen" | "prtsc" => "PrintScreen",
        "capslock" => "CapsLock",
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    let mut letters = lower.chars();
    match (letters.next(), letters.as_str()) {
        (Some(c), "") if c.is_ascii_lowercase() => format!("Key{}", c.to_ascii_uppercase()),
        (Some(c), "") if c.is_ascii_digit() => format!("Digit{c}"),
        (Some('f'), number) if number.parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => format!("F{number}"),
        _ => name.to_string(),
    }
}

/// Keys held together: each pressed in the order written, and released
/// in the other.
fn chord_events(chord: &str) -> Result<Vec<String>, String> {
    let keys: Vec<String> = chord.split('+').map(key_named).collect();
    if keys.iter().any(|k| k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric())) {
        return Err(format!("\"{chord}\" is not a key, nor keys joined with +"));
    }
    Ok(keys.iter().map(|k| format!("+{k}")).chain(keys.iter().rev().map(|k| format!("-{k}"))).collect())
}

/// The key that types `c` on a US keyboard, and whether Shift is held.
fn us_key(c: char) -> Option<(String, bool)> {
    const PLAIN: &str = "`-=[]\\;',./ ";
    const SHIFTED: &str = "~_+{}|:\"<>?";
    const NAMES: [&str; 12] = ["Backquote", "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash", "Semicolon", "Quote", "Comma", "Period", "Slash", "Space"];
    const OVER_DIGITS: &str = ")!@#$%^&*(";
    Some(match c {
        'a'..='z' => (format!("Key{}", c.to_ascii_uppercase()), false),
        'A'..='Z' => (format!("Key{c}"), true),
        '0'..='9' => (format!("Digit{c}"), false),
        '\n' => ("Enter".into(), false),
        '\t' => ("Tab".into(), false),
        _ => {
            if let Some(n) = PLAIN.chars().position(|p| p == c) {
                (NAMES[n].into(), false)
            } else if let Some(n) = SHIFTED.chars().position(|p| p == c) {
                (NAMES[n].into(), true)
            } else {
                (format!("Digit{}", OVER_DIGITS.chars().position(|p| p == c)?), true)
            }
        }
    })
}

fn typed_events(text: &str) -> Result<Vec<String>, String> {
    let mut events = Vec::new();
    for c in text.chars() {
        let (key, shift) = us_key(c).ok_or_else(|| format!("\"{c}\" is not on a US keyboard: type letters without accents, digits and signs"))?;
        if shift {
            events.push("+ShiftLeft".to_string());
        }
        events.extend([format!("+{key}"), format!("-{key}")]);
        if shift {
            events.push("-ShiftLeft".to_string());
        }
    }
    Ok(events)
}

fn mouse_events(by: Option<&str>, click: Option<&str>, wheel: Option<i32>) -> Result<Vec<String>, String> {
    let mut events = Vec::new();
    if let Some(by) = by {
        let moved = by.split_once(',').and_then(|(x, y)| Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?)));
        let (mut x, mut y) = moved.filter(|(x, y)| x.abs() <= 10_000 && y.abs() <= 10_000).ok_or_else(|| format!("--move {by}: give two numbers, right and down, such as 200,-100"))?;
        // In short steps: a system makes a long jump longer still (it
        // speeds the pointer up), and a pointer that crawls goes where it is sent.
        while (x, y) != (0, 0) {
            let (dx, dy) = (x.clamp(-20, 20), y.clamp(-20, 20));
            events.push(format!("m{dx},{dy}"));
            (x, y) = (x - dx, y - dy);
        }
    }
    if let Some(button) = click {
        let held = match button { "left" => 1, "right" => 2, _ => 4 };
        events.extend([format!("b{held}"), "b0".to_string()]);
    }
    if let Some(turns) = wheel {
        if turns == 0 || turns.abs() > 100 {
            return Err("--wheel: between 1 and 100 notches, or -1 and -100".into());
        }
        events.push(format!("w{turns}"));
    }
    if events.is_empty() {
        return Err("nothing to do with the mouse: --move, --click or --wheel".into());
    }
    Ok(events)
}

/// Keys and mouse for a machine, a few at a time: its keyboard holds
/// only so many for a system that is slow to read them.
async fn send_input(run: &mut Run, vm: &Value, events: Vec<String>) -> Done {
    let path = format!("/api/vms/{}/console/input", id_of(vm));
    let mut first = true;
    for some in events.chunks(32) {
        if !std::mem::take(&mut first) {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        run.api.post(&path, Some(json!({ "events": some }))).await?;
    }
    Ok(())
}

fn id_of(vm: &Value) -> String {
    vm["id"].as_str().unwrap_or_default().to_string()
}

fn called(vm: &Value) -> String {
    format!("{} ({})", vm["name"].as_str().unwrap_or("?"), id_of(vm))
}

pub async fn run(run: &mut Run, command: Vm) -> Done {
    match command {
        Vm::List => {
            let all = run.api.get("/api/vms").await?;
            let mut rows = all.as_array().cloned().unwrap_or_default();
            by_node_name(run, &mut rows).await;
            run.out.rows(&all, &rows, LIST);
        }
        Vm::Show { vm } => {
            let vm = find(run, &vm).await?;
            let mut shown = vec![vm.clone()];
            by_node_name(run, &mut shown).await;
            // One on a replicated store: where its copies are, which only
            // the machine asked for by itself says.
            let copies = match vm["diskPath"].as_str().is_some_and(|d| d.starts_with("/dev/caiman-repl/")) {
                true => run.api.get(&format!("/api/vms/{}", id_of(&vm))).await.ok().map(|v| v["copies"].clone()).filter(|c| c.is_array()),
                false => None,
            };
            if run.out.format == crate::output::Format::Table {
                run.out.one(&shown[0], ONE);
                if let Some(copies) = &copies {
                    let each: Vec<String> = copies.as_array().into_iter().flatten().map(|c| format!("{} ({})", c["node"].as_str().unwrap_or("?"), c["state"].as_str().unwrap_or("?"))).collect();
                    run.out.say(format!("Copies: {}.", each.join(", ")));
                }
            } else {
                let mut vm = vm.clone();
                if let Some(copies) = copies {
                    vm["copies"] = copies;
                }
                run.out.one(&vm, ONE);
            }
        }
        Vm::Create(create) => {
            let made = run.api.post_long("/api/vms", Some(request(&create)?)).await?;
            run.out.say(format!("Created {}.", called(&made)));
            run.out.one(&made, ONE);
        }
        Vm::Start { vm, force: false } => act(run, &vm, "start", "Started").await?,
        Vm::Start { vm, force: true } => {
            let found = find(run, &vm).await?;
            let after = run.api.post(&format!("/api/vms/{}/start", id_of(&found)), Some(json!({ "force": true }))).await?;
            run.out.say(format!("Started {}, by force if its node had no room for it.", called(&found)));
            if run.out.format != crate::output::Format::Table {
                run.out.one(if after.is_object() { &after } else { &found }, ONE);
            }
        }
        Vm::Stop { vm, wait } => {
            act(run, &vm, "stop", "Asked to shut down").await?;
            if let Some(seconds) = wait {
                let found = find(run, &vm).await?;
                let until = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
                loop {
                    let now = run.api.get(&format!("/api/vms/{}", id_of(&found))).await?;
                    if now["status"].as_str() != Some("ACTIVE") {
                        run.out.say(format!("{} is off.", called(&found)));
                        break;
                    }
                    if std::time::Instant::now() >= until {
                        return Err(Fail::new(crate::fail::NOT_NOW, format!("{} is still running after {seconds} s. Its system may be ignoring the request: `vm kill` ends it at once.", called(&found))));
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }
        Vm::Reboot { vm } => act(run, &vm, "reboot", "Asked to shut down, to be started again:").await?,
        Vm::Reset { vm } => {
            let found = find(run, &vm).await?;
            run.confirm(&format!("{} will be ended at once and started again. What it had not written to disk is lost.", called(&found)), found["name"].as_str().unwrap_or("yes"))?;
            run.api.post(&format!("/api/vms/{}/reset", id_of(&found)), None).await?;
            run.out.say(format!("Reset {}.", called(&found)));
        }
        Vm::Pause { vm } => act(run, &vm, "pause", "Paused").await?,
        Vm::Continue { vm } => act(run, &vm, "continue", "Continued").await?,
        Vm::Set { vm, cpus, memory, name, net_model, disk_bus, display, clock, network, ip, apart, nodes } => {
            if apart.is_some() || nodes.is_some() {
                let mut rules = serde_json::Map::new();
                if let Some(group) = &apart {
                    rules.insert("apart".into(), json!(if group == "none" { "" } else { group.as_str() }));
                }
                if let Some(names) = &nodes {
                    let names: Vec<&str> = if names == "any" { Vec::new() } else { names.split(',').map(str::trim).filter(|n| !n.is_empty()).collect() };
                    rules.insert("nodes".into(), json!(names));
                }
                let found = find(run, &vm).await?;
                let now = run.api.put(&format!("/api/vms/{}/placement", id_of(&found)), Some(Value::Object(rules))).await?;
                let on: Vec<&str> = now["onlyOn"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
                run.out.say(format!(
                    "{}: {}; {}. It is not moved now.",
                    called(&found),
                    now["apart"].as_str().map_or("in no group".to_string(), |g| format!("kept apart from the others of the group {g}")),
                    if on.is_empty() { "on any node".to_string() } else { format!("only on {}", on.join(", ")) }
                ));
                if cpus.is_none() && memory.is_none() && name.is_none() && net_model.is_none() && disk_bus.is_none() && display.is_none() && clock.is_none() && network.is_none() && ip.is_none() {
                    return Ok(());
                }
            }
            let mut body = serde_json::Map::new();
            if let Some(cpus) = cpus {
                body.insert("cpus".into(), json!(cpus));
            }
            if let Some(memory) = &memory {
                body.insert("memMib".into(), json!(mebibytes(memory)?));
            }
            if let Some(name) = &name {
                body.insert("name".into(), json!(name));
            }
            if let Some(model) = &net_model {
                body.insert("netModel".into(), json!(model));
            }
            if let Some(bus) = &disk_bus {
                body.insert("diskBus".into(), json!(bus));
            }
            if let Some(display) = &display {
                body.insert("display".into(), json!(display == "on"));
            }
            if let Some(clock) = &clock {
                body.insert("clock".into(), json!(clock));
            }
            if let Some(network) = &network {
                body.insert("network".into(), json!(network));
            }
            if let Some(ip) = &ip {
                body.insert("ip".into(), json!(ip));
            }
            if body.is_empty() {
                return Err(Fail::usage("give --cpus, --memory, --name, --net-model, --disk-bus, --display, --clock, --network, --ip, --apart or --nodes"));
            }
            let found = find(run, &vm).await?;
            let after = run.api.put(&format!("/api/vms/{}", id_of(&found)), Some(Value::Object(body))).await?;
            run.out.say(format!("Changed {}.", called(&found)));
            // A machine that reads a seed takes it by reading it again.
            if (network.is_some() || ip.is_some()) && !after["firmware"].is_null() && (after["ip"] != found["ip"] || after["network"] != found["network"]) {
                run.out.say("Its system takes this at its next start. The first time, that sets it up again: new SSH host keys, and the root password, authorized keys and host name it was made with. Its disks are not touched.");
            }
            run.out.one(if after.is_object() { &after } else { &found }, ONE);
        }
        Vm::Clone { vm, name, snapshot, force } => {
            let found = find(run, &vm).await?;
            let mut asked = json!({ "name": name });
            if force {
                asked["force"] = json!(true);
            }
            if let Some(snapshot) = &snapshot {
                asked["snapshot"] = json!(snapshot);
            }
            let made = run.api.post(&format!("/api/vms/{}/clone", id_of(&found)), Some(asked)).await?;
            match &snapshot {
                Some(snapshot) => run.out.say(format!("Cloned {} as {}, from its snapshot {snapshot}.", called(&found), called(&made))),
                None => run.out.say(format!("Cloned {} as {}.", called(&found), called(&made))),
            }
            run.out.one(&made, ONE);
        }
        Vm::Disk(Disk::List { vm }) => {
            let found = find(run, &vm).await?;
            let disks = run.api.get(&format!("/api/vms/{}/disks", id_of(&found))).await?;
            run.out.rows(&disks, &with_sizes(&disks), DISKS);
        }
        Vm::Disk(Disk::Add { vm, size, device, cache }) => {
            let mut body = Map::new();
            match (&size, &device) {
                (Some(size), None) => body.insert("sizeGib".into(), json!(gibibytes(size)?)),
                (None, Some(device)) => body.insert("device".into(), json!(device)),
                _ => return Err(Fail::usage("give --size, for a new disk, or --device, for a block device of the node")),
            };
            if let Some(cache) = &cache {
                body.insert("cache".into(), json!(cache));
            }
            let found = find(run, &vm).await?;
            let disks = run.api.post(&format!("/api/vms/{}/disks", id_of(&found)), Some(Value::Object(body))).await?;
            run.out.say(format!("{} has one more disk. The guest sees it the next time it starts.", called(&found)));
            run.out.rows(&disks, &with_sizes(&disks), DISKS);
        }
        Vm::Disk(Disk::Remove { vm, disk }) => {
            let found = find(run, &vm).await?;
            run.confirm(&format!("Disk {disk} will be taken away from {}. If it was made for the machine, it is deleted with what it holds. This cannot be undone.", called(&found)), found["name"].as_str().unwrap_or("yes"))?;
            let disks = run.api.delete(&format!("/api/vms/{}/disks/{disk}", id_of(&found))).await?;
            run.out.say(format!("Took disk {disk} away from {}.", called(&found)));
            run.out.rows(&disks, &with_sizes(&disks), DISKS);
        }
        Vm::Nic(Nic::List { vm }) => {
            let found = find(run, &vm).await?;
            let cards = run.api.get(&format!("/api/vms/{}/nics", id_of(&found))).await?;
            run.out.rows(&cards, &cards_shown(&cards), NICS);
        }
        Vm::Nic(Nic::Mirror { vm, card, to, to_card, off }) => {
            let found = find(run, &vm).await?;
            let name = found["name"].as_str().unwrap_or(&vm).to_string();
            let path = format!("/api/vms/{}/nics/{card}/mirror", id_of(&found));
            let said = match (&to, off) {
                (Some(to), false) => {
                    let other = find(run, to).await?;
                    run.api.put(&path, Some(json!({ "to": id_of(&other), "toCard": to_card }))).await?
                }
                _ => run.api.delete(&path).await?,
            };
            if run.out.format != crate::output::Format::Table {
                run.out.whatever(&said);
                return Ok(());
            }
            if said["mirror"].is_null() {
                run.out.say(format!("What the card {card} of {name} carries is no longer copied."));
                return Ok(());
            }
            let now = said["cards"].as_array().and_then(|cards| cards.iter().find(|c| c["n"] == json!(card))).map(|c| c["mirror"].clone()).unwrap_or_default();
            run.out.say(format!(
                "What the card {card} of {name} carries is copied to the card {} of {}: {}. Neither machine is moved to another node while this lasts.",
                now["card"],
                now["toName"].as_str().unwrap_or(to.as_deref().unwrap_or("?")),
                now["state"].as_str().unwrap_or("set")
            ));
        }
        Vm::Nic(Nic::Capture { vm, card, seconds, host, port, megabytes, write, stop }) => {
            let found = find(run, &vm).await?;
            let name = found["name"].as_str().unwrap_or(&vm).to_string();
            let path = format!("/api/vms/{}/nics/{card}/capture", id_of(&found));
            let mut now = if stop {
                run.api.delete(&path).await?
            } else {
                let begun = run.api.post(&path, Some(json!({ "seconds": seconds, "megabytes": megabytes, "host": host, "port": port }))).await?;
                if run.out.format == crate::output::Format::Table {
                    eprintln!("Capturing the card {card} of {name} for up to {seconds} seconds. It is noted in the cluster's events who asked.");
                }
                begun
            };
            // It ends by itself; a look every second says when.
            let mut looks = 0;
            while now["capture"]["running"] == json!(true) {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                looks += 1;
                if looks > seconds + 30 {
                    return Err(crate::fail::Fail::other("the capture did not end when it should have: see caimanos vm nic list, and stop it with --stop"));
                }
                now = run.api.get(&path).await?;
            }
            let to = write.unwrap_or_else(|| format!("{name}-nic{card}.pcap").into());
            let bytes = run.api.fetch(&format!("{path}/file"), &to).await?;
            let c = &now["capture"];
            if run.out.format != crate::output::Format::Table {
                let mut said = now.clone();
                said["file"] = json!(to.display().to_string());
                run.out.whatever(&said);
                return Ok(());
            }
            run.out.say(format!(
                "{} frames in {} ({} bytes), {} s. It ended because {}.",
                c["packets"],
                to.display(),
                bytes,
                c["lastedSeconds"],
                c["ended"].as_str().unwrap_or("it was over")
            ));
            if c["passedOver"].as_u64().unwrap_or(0) > 0 {
                run.out.say(format!("{} other frames went by that were not asked for.", c["passedOver"]));
            }
            match c["missed"].as_u64().unwrap_or(0) {
                0 => run.out.say("None was missed.".to_string()),
                missed => run.out.say(format!("{missed} frames were MISSED: they came faster than they could be written. The file does not have them.")),
            }
        }
        Vm::Nic(Nic::Set { vm, card, limit_in, limit_out }) => {
            if limit_in.is_none() && limit_out.is_none() {
                return Err(crate::fail::Fail::usage("say what to hold the card to: --limit-in RATE, --limit-out RATE, or both (none takes a limit away)"));
            }
            let found = find(run, &vm).await?;
            let said = run.api.put(&format!("/api/vms/{}/nics/{card}", id_of(&found)), Some(json!({ "limitIn": limit_in, "limitOut": limit_out }))).await?;
            if run.out.format != crate::output::Format::Table {
                run.out.whatever(&said);
                return Ok(());
            }
            let word = |v: &Value| v.as_u64().map(rate_shown).unwrap_or_else(|| "no limit".into());
            let when = if said["running"] != json!(true) {
                "It is held to it when the machine starts."
            } else if said["held"] == json!(true) {
                "It is held to it from now."
            } else {
                "It is noted, but this node could not hold the card to it now: see the node's log. It tries again every few seconds."
            };
            run.out.say(format!("Card {card} of {}: {} into the machine, {} out of it. {when}", found["name"].as_str().unwrap_or(&vm), word(&said["limit"]["inKbps"]), word(&said["limit"]["outKbps"])));
        }
        Vm::Nic(Nic::Add { vm, trunk: true, networks, native, .. }) => {
            let found = find(run, &vm).await?;
            let done = run.api.post(&format!("/api/vms/{}/nics/trunk", id_of(&found)), Some(json!({ "networks": networks, "native": native }))).await?;
            run.out.say(format!(
                "{} has a trunk, the card {}, carrying {} with their VLAN tags{}. It is set up from inside the machine; Caimanos gives it no address, and the machines' firewall does not look into it.",
                called(&found),
                done["card"]["n"],
                done["card"]["trunk"]["networks"].as_array().map(|n| n.iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
                match done["card"]["network"].as_str().filter(|n| !n.is_empty()) {
                    Some(native) => format!(" and {native} without one"),
                    None => String::new(),
                }
            ));
            run.out.rows(&done["cards"], &cards_shown(&done["cards"]), NICS);
        }
        Vm::Nic(Nic::Add { vm, network, ip, .. }) => {
            let network = network.unwrap_or_default();
            let mut body = Map::new();
            body.insert("network".into(), json!(network));
            if let Some(ip) = &ip {
                body.insert("ip".into(), json!(ip));
            }
            let found = find(run, &vm).await?;
            let done = run.api.post(&format!("/api/vms/{}/nics", id_of(&found)), Some(Value::Object(body))).await?;
            run.out.say(format!("{} has one more network card, the card {} on the network {network}. {}", called(&found), done["card"]["n"], done["said"].as_str().unwrap_or("")));
            run.out.rows(&done["cards"], &cards_shown(&done["cards"]), NICS);
        }
        Vm::Nic(Nic::Remove { vm, card }) => {
            let found = find(run, &vm).await?;
            let done = run.api.delete(&format!("/api/vms/{}/nics/{card}", id_of(&found))).await?;
            run.out.say(format!("Took the card {card} away from {}. {}", called(&found), done["said"].as_str().unwrap_or("")));
            run.out.rows(&done["cards"], &cards_shown(&done["cards"]), NICS);
        }
        Vm::Snapshot(Snapshot::List { vm }) => {
            let found = find(run, &vm).await?;
            let all = run.api.get(&format!("/api/vms/{}/snapshots", id_of(&found))).await?;
            run.out.rows(&all, &snapshots_shown(&all), SNAPSHOTS);
        }
        Vm::Snapshot(Snapshot::Take { vm, name, description, memory }) => {
            let found = find(run, &vm).await?;
            let mut body = json!({ "name": name, "memory": memory });
            if let Some(description) = description {
                body["description"] = json!(description);
            }
            // A whole copy of every disk, where blocks are not shared.
            let taken = run.api.post_long(&format!("/api/vms/{}/snapshots", id_of(&found)), Some(body)).await?;
            let how = if taken["sharedBlocks"] == json!(true) { "It shares its blocks with the disks: it takes only what changes from now on." } else { "It is a whole copy of each disk." };
            let stopped = match taken["stoppedMs"].as_u64() {
                Some(ms) => format!(" The machine was stopped for {ms} ms and goes on."),
                None => String::new(),
            };
            let with = if taken["memory"] == json!(true) { ", with its memory" } else { "" };
            run.out.say(format!("Took the snapshot {name} of {}{with}. {how}{stopped}", called(&found)));
            run.out.rows(&taken, &snapshots_shown(&taken), SNAPSHOTS);
        }
        Vm::Snapshot(Snapshot::Revert { vm, snapshot, disks_only }) => {
            let found = find(run, &vm).await?;
            run.confirm(&format!("The disks of {} will be put back as the snapshot {snapshot} has them. What they hold now is lost. This cannot be undone.", called(&found)), found["name"].as_str().unwrap_or("yes"))?;
            let only = if disks_only { "?disksOnly=true" } else { "" };
            let done = run.api.post_long(&format!("/api/vms/{}/snapshots/{snapshot}/revert{only}", id_of(&found)), None).await?;
            run.out.say(format!("{} is as the snapshot {snapshot} has it. The snapshot is kept.", called(&found)));
            if done["wentBackWithMemory"] == json!(true) {
                run.out.say(format!("It is suspended at the moment the snapshot was taken: caimanos vm start {} goes on from there.", found["name"].as_str().unwrap_or(&vm)));
            }
            // Asked again, as `show` would: what the node answered is the
            // machine as it keeps it, without its node and its store's name.
            let after = find(run, &vm).await.unwrap_or(found);
            run.out.one(&after, ONE);
        }
        Vm::Snapshot(Snapshot::Delete { vm, snapshot }) => {
            let found = find(run, &vm).await?;
            run.confirm(&format!("The snapshot {snapshot} of {} will be deleted. The machine is not touched. This cannot be undone.", called(&found)), found["name"].as_str().unwrap_or("yes"))?;
            run.api.delete(&format!("/api/vms/{}/snapshots/{snapshot}", id_of(&found))).await?;
            run.out.say(format!("Deleted the snapshot {snapshot} of {}.", called(&found)));
        }
        Vm::Suspend { vm } => act(run, &vm, "suspend", "Suspended to disk").await?,
        Vm::Kill { vm } => {
            let found = find(run, &vm).await?;
            run.confirm(&format!("{} will be stopped at once, without shutting down.", called(&found)), found["name"].as_str().unwrap_or("yes"))?;
            run.api.post(&format!("/api/vms/{}/force-stop", id_of(&found)), None).await?;
            run.out.say(format!("Stopped {}.", called(&found)));
        }
        Vm::Delete { vm } => {
            let found = find(run, &vm).await?;
            // Its snapshots go with it; a machine that cannot say has none to name.
            let kept = run.api.get(&format!("/api/vms/{}/snapshots", id_of(&found))).await.ok().and_then(|all| all.as_array().map(Vec::len)).unwrap_or(0);
            let with = match kept {
                0 => String::new(),
                1 => ", and its one snapshot".into(),
                n => format!(", and its {n} snapshots"),
            };
            run.confirm(&format!("{} and its disk will be deleted{with}. This cannot be undone.", called(&found)), found["name"].as_str().unwrap_or("yes"))?;
            run.api.delete(&format!("/api/vms/{}", id_of(&found))).await?;
            run.out.say(format!("Deleted {}.", called(&found)));
        }
        Vm::Send { vm, to, clone, name, storage, network, new_address, live } => {
            let found = find(run, &vm).await?;
            let body = json!({ "cluster": to, "clone": clone, "name": name, "storage": storage, "network": network, "newAddress": new_address, "live": live });
            let sent = run.api.post_long(&format!("/api/vms/{}/send", id_of(&found)), Some(body)).await?;
            if run.out.format != crate::output::Format::Table {
                run.out.one(&sent, &[("id", &["id"]), ("cluster", &["cluster"]), ("address", &["address"])]);
                return Ok(());
            }
            let there = sent["cluster"].as_str().unwrap_or(&to);
            let mib = |v: &Value| v.as_u64().unwrap_or(0) >> 20;
            let figures = format!("{} MiB of disk, {} MiB sent, in {:.0} s", mib(&sent["bytes"]), mib(&sent["sentBytes"]), sent["seconds"].as_f64().unwrap_or(0.0));
            let as_what = match (sent["id"].as_str(), sent["was"].as_str()) {
                (Some(now), Some(was)) if now != was => format!(" There it is {now}."),
                _ => String::new(),
            };
            let address = sent["address"].as_str().map(|ip| format!(" Its address there is {ip}.")).unwrap_or_default();
            let handed = sent["handedOver"] == json!(true);
            let address = match sent["rounds"].as_array() {
                Some(rounds) if handed => format!(
                    "{address} It went on running: {} round(s) for what it wrote meanwhile, and it was stopped {} ms as it was handed over.",
                    rounds.len(),
                    sent["stoodStillMs"].as_u64().unwrap_or(0)
                ),
                Some(rounds) => format!(
                    "{address} {} went on running: {} round(s) for what it wrote meanwhile, and it stood still {} ms for the last.",
                    called(&found),
                    rounds.len(),
                    sent["stoodStillMs"].as_u64().unwrap_or(0)
                ),
                None => address,
            };
            if handed {
                run.out.say(format!("{} runs in {there} now: {figures}.{as_what}{address}", called(&found)));
                if sent["settledThere"] != json!(true) {
                    run.out.say(format!("{there} did not answer to take it as its own: it runs there and shows as switched off until it does. Do not start it here."));
                }
                if sent["deletedHere"] != json!(true) {
                    run.out.say(format!("It could NOT be deleted here: {}. Delete it here by hand and do not start it.", sent["notDeletedBecause"].as_str().unwrap_or("no reason was given")));
                }
            } else if clone {
                run.out.say(format!("A copy of {} is in {there}, switched off: {figures}.{as_what}{address}", called(&found)));
            } else if sent["deletedHere"] == json!(true) {
                run.out.say(format!("{} is in {there} now, switched off, and was deleted here: {figures}.{as_what}{address}", called(&found)));
            } else {
                run.out.say(format!("{} is in {there} now, switched off: {figures}.{as_what}{address}", called(&found)));
                run.out.say(format!("It could NOT be deleted here: {}. Delete it here by hand and do not start it.", sent["notDeletedBecause"].as_str().unwrap_or("no reason was given")));
            }
        }
        Vm::Move { vm, to, downtime, allow_stop, with_stop, verify, timing, no_compress, force } => {
            let found = find(run, &vm).await?;
            let mut body = json!({ "node": to, "allowStop": allow_stop, "withStop": with_stop, "verify": verify, "noCompress": no_compress });
            if force {
                body["force"] = json!(true);
            }
            if let Some(ms) = downtime {
                body["downtimeMs"] = json!(ms);
            }
            let moved = run.api.post(&format!("/api/vms/{}/move", id_of(&found)), Some(body)).await?;
            match moved["awayMs"].as_u64().filter(|_| moved["carried"] == json!(true)) {
                Some(away) if moved["live"] == json!(true) => run.out.say(format!(
                    "Moved {} to {to} while running. It was stopped for {away} ms; the move took {:.1} s.",
                    called(&found),
                    moved["seconds"].as_f64().unwrap_or(0.0)
                )),
                Some(away) => run.out.say(format!("Moved {} to {to} while running. It was away {:.1} s.", called(&found), away as f64 / 1000.0)),
                None => run.out.say(format!("Moved {} to {to}.", called(&found))),
            }
            if timing && moved["timeline"].is_object() {
                let t = &moved["timeline"];
                run.out.say(format!("  last pages sent with the machine stopped: {}; its state: {} bytes", t["lastPages"], t["stateBytes"]));
                for (who, title) in [("sender", "the monitor that had it"), ("receiver", "the monitor that took it"), ("api", "this node's API"), ("before", "before the stop")] {
                    let steps: Vec<String> = t[who].as_array().into_iter().flatten().map(|s| format!("{} {:.1} ms", s[0].as_str().unwrap_or("?"), s[1].as_f64().unwrap_or(0.0) / 1000.0)).collect();
                    run.out.say(format!("  {title}: {}", steps.join(", ")));
                }
                if let Some(direct) = moved["direct"].as_bool() {
                    run.out.say(format!("  its memory went {}", if direct { "straight from one monitor to the other" } else { "through the two nodes' APIs" }));
                }
                let (out, into) = (&t["copy"]["sending"], &t["copy"]["arriving"]);
                if let (Some(mib), Some(ms)) = (out["mib"].as_u64(), out["ms"].as_u64()) {
                    run.out.say(format!(
                        "  the first copy: {mib} MiB in {:.1} s ({} MiB/s); the sender spent {} ms reading memory and {} ms handing it over",
                        ms as f64 / 1000.0,
                        mib * 1000 / ms.max(1),
                        out["lookingAtMemoryMs"],
                        out["handingOverMs"]
                    ));
                    if let Some(wire) = out["wireMib"].as_u64().filter(|wire| *wire < mib) {
                        run.out.say(format!("  packed on the way: {wire} MiB went for those {mib}, and packing them took {} ms", out["packingMs"]));
                    }
                }
                if into.is_object() {
                    run.out.say(format!(
                        "  all that arrived: {} MiB; the receiver spent {} ms waiting for it and {} ms putting it in place",
                        into["mib"], into["waitingForPagesMs"], into["puttingInPlaceMs"]
                    ));
                }
            }
            if !moved.is_null() && run.out.format != crate::output::Format::Table {
                run.out.whatever(&moved);
            }
        }
        Vm::Screenshot { vm, file } => {
            use base64::Engine;
            let found = find(run, &vm).await?;
            let taken = run.api.get(&format!("/api/vms/{}/console/screen", id_of(&found))).await?;
            let picture = taken["png"].as_str().and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok()).filter(|png| png.starts_with(b"\x89PNG")).ok_or_else(|| Fail::other("the API answered without a picture"))?;
            let file = file.unwrap_or_else(|| screenshot_file(found["name"].as_str().unwrap_or(&vm)));
            std::fs::write(&file, &picture).map_err(|e| Fail::other(format!("writing {}: {e}", file.display())))?;
            run.out.say(format!("The screen of {}, {} x {}, is in {}.", called(&found), taken["width"], taken["height"], file.display()));
        }
        Vm::Key { vm, keys } => {
            let mut events = Vec::new();
            for chord in &keys {
                events.extend(chord_events(chord).map_err(Fail::usage)?);
            }
            let found = find(run, &vm).await?;
            send_input(run, &found, events).await?;
            run.out.say(format!("Pressed on {}: {}.", called(&found), keys.join(", ")));
        }
        Vm::Type { vm, text, enter } => {
            let mut events = typed_events(&text).map_err(Fail::usage)?;
            if enter {
                events.extend(chord_events("enter").map_err(Fail::usage)?);
            }
            if events.is_empty() {
                return Err(Fail::usage("nothing to type"));
            }
            let found = find(run, &vm).await?;
            send_input(run, &found, events).await?;
            run.out.say(format!("Typed on {}: {} characters{}.", called(&found), text.chars().count(), if enter { " and Enter" } else { "" }));
        }
        Vm::Mouse { vm, by, click, wheel } => {
            let events = mouse_events(by.as_deref(), click.as_deref(), wheel).map_err(Fail::usage)?;
            let found = find(run, &vm).await?;
            send_input(run, &found, events).await?;
            run.out.say(format!("Done with the mouse of {}.", called(&found)));
        }
        Vm::Log { vm, lines } => {
            let found = find(run, &vm).await?;
            let log = run.api.get(&format!("/api/vms/{}/console", id_of(&found))).await?;
            let all: Vec<String> = match &log {
                Value::Array(items) => items.iter().map(|l| l.as_str().unwrap_or_default().to_string()).collect(),
                Value::String(text) => text.lines().map(str::to_string).collect(),
                other => other["lines"].as_array().map(|a| a.iter().map(|l| l.as_str().unwrap_or_default().to_string()).collect()).unwrap_or_default(),
            };
            let from = lines.map_or(0, |n| all.len().saturating_sub(n));
            for line in &all[from..] {
                run.out.plain(line);
            }
        }
        Vm::Usage { vm, asked, network, card } => {
            let found = find(run, &vm).await?;
            if network {
                let name = found["name"].as_str().unwrap_or(&vm).to_string();
                super::usage::show_network(run, &format!("/api/usage/vms/{}/network", id_of(&found)), &name, card, &asked).await?;
            } else {
                super::usage::show(run, &format!("/api/usage/vms/{}", id_of(&found)), &asked).await?;
            }
        }
        Vm::History { vm, limit } => {
            let found = find(run, &vm).await?;
            super::events::show(run, Some(&id_of(&found)), limit).await?;
        }
    }
    Ok(())
}

/// In a table a person reads, the node is its name, not its address. The
/// API says where a machine is under `node`, or under `ownerAddr`.
async fn by_node_name(run: &mut Run, rows: &mut [Value]) {
    fn place(vm: &Value) -> Option<&str> {
        [&vm["node"], &vm["ownerAddr"]].into_iter().find_map(|v| v.as_str())
    }
    if run.out.format != crate::output::Format::Table || !rows.iter().any(|vm| place(vm).is_some_and(|n| n.contains("://"))) {
        return;
    }
    let (_, by_address) = super::cluster::names(run).await;
    for vm in rows {
        let name = place(vm).and_then(|url| by_address.get(super::cluster::host_of(url))).cloned();
        if let Some(name) = name {
            vm["node"] = json!(name);
        }
    }
}

async fn act(run: &mut Run, vm: &str, action: &str, done: &str) -> Done {
    let found = find(run, vm).await?;
    let after = run.api.post(&format!("/api/vms/{}/{action}", id_of(&found)), None).await?;
    run.out.say(format!("{done} {}.", called(&found)));
    if run.out.format != crate::output::Format::Table {
        run.out.one(if after.is_object() { &after } else { &found }, ONE);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn create(args: &[&str]) -> Create {
        let all = ["caimanos", "vm", "create"].iter().chain(args).copied();
        match crate::Cli::parse_from(all).command {
            crate::Command::Vm(Vm::Create(c)) => c,
            _ => unreachable!(),
        }
    }

    #[test]
    fn memory_is_read_in_the_ways_people_write_it() {
        assert_eq!(mebibytes("1024").unwrap(), 1024);
        assert_eq!(mebibytes("512M").unwrap(), 512);
        assert_eq!(mebibytes("2g").unwrap(), 2048);
        for bad in ["", "0", "two", "-1G", "1.5G"] {
            assert_eq!(mebibytes(bad).unwrap_err().code, fail::USAGE, "{bad}");
        }
    }

    #[test]
    fn a_machine_asked_for_on_several_networks_has_its_first_and_the_others() {
        let one = request(&create(&["web", "--network", "lab"])).unwrap();
        assert_eq!((one["network"].as_str(), one.get("moreNetworks")), (Some("lab"), None));
        let three = request(&create(&["web", "--firmware", "default", "--network", "default", "--network", "lab", "--network", "v20"])).unwrap();
        assert_eq!(three["network"], "default");
        assert_eq!(three["moreNetworks"], json!(["lab", "v20"]));
        assert!(request(&create(&["web"])).unwrap().get("network").is_none());
    }

    #[test]
    fn only_what_was_said_is_sent() {
        let body = request(&create(&["web"])).unwrap();
        assert_eq!(body, json!({ "name": "web", "cpus": 1, "memMib": 1024 }));
    }

    #[test]
    fn a_screen_is_asked_for_only_when_said_and_a_screenshot_has_a_file_name() {
        assert_eq!(request(&create(&["win", "--firmware", "--display"])).unwrap()["display"], json!(true));
        assert!(request(&create(&["web", "--firmware"])).unwrap().get("display").is_none());
        assert_eq!(request(&create(&["win", "--firmware", "--clock", "Europe/Madrid"])).unwrap()["clock"], json!("Europe/Madrid"));
        assert!(request(&create(&["web", "--firmware"])).unwrap().get("clock").is_none());
        assert_eq!(screenshot_file("win-2025"), std::path::PathBuf::from("win-2025.png"));
        assert_eq!(screenshot_file("mi máquina/1"), std::path::PathBuf::from("mi-máquina-1.png"));
        assert_eq!(screenshot_file("../.."), std::path::PathBuf::from("screen.png"));
    }

    #[test]
    fn keys_are_pressed_in_order_and_released_in_the_other() {
        assert_eq!(chord_events("ctrl+alt+delete").unwrap(), ["+ControlLeft", "+AltLeft", "+Delete", "-Delete", "-AltLeft", "-ControlLeft"]);
        assert_eq!(chord_events("Enter").unwrap(), ["+Enter", "-Enter"]);
        assert_eq!(chord_events("win+r").unwrap(), ["+MetaLeft", "+KeyR", "-KeyR", "-MetaLeft"]);
        assert_eq!(chord_events("F8").unwrap(), ["+F8", "-F8"]);
        assert_eq!(chord_events("5").unwrap(), ["+Digit5", "-Digit5"]);
        // A name of the keyboard's own goes as it is.
        assert_eq!(chord_events("NumpadEnter").unwrap(), ["+NumpadEnter", "-NumpadEnter"]);
        assert!(chord_events("ctrl+").is_err());
        assert!(chord_events("a b").is_err());
    }

    #[test]
    fn a_text_is_typed_as_on_a_us_keyboard() {
        assert_eq!(typed_events("aB1").unwrap(), ["+KeyA", "-KeyA", "+ShiftLeft", "+KeyB", "-KeyB", "-ShiftLeft", "+Digit1", "-Digit1"]);
        assert_eq!(typed_events("!? \\").unwrap(), ["+ShiftLeft", "+Digit1", "-Digit1", "-ShiftLeft", "+ShiftLeft", "+Slash", "-Slash", "-ShiftLeft", "+Space", "-Space", "+Backslash", "-Backslash"]);
        assert_eq!(typed_events("\"|").unwrap(), ["+ShiftLeft", "+Quote", "-Quote", "-ShiftLeft", "+ShiftLeft", "+Backslash", "-Backslash", "-ShiftLeft"]);
        assert!(typed_events("ñ").unwrap_err().contains("US keyboard"));
    }

    #[test]
    fn the_mouse_goes_in_short_steps_and_a_click_is_down_and_up() {
        assert_eq!(mouse_events(Some("45,-5"), Some("left"), None).unwrap(), ["m20,-5", "m20,0", "m5,0", "b1", "b0"]);
        assert_eq!(mouse_events(None, Some("right"), Some(-2)).unwrap(), ["b2", "b0", "w-2"]);
        assert!(mouse_events(None, None, None).is_err());
        assert!(mouse_events(Some("45"), None, None).is_err());
        match crate::Cli::parse_from(["caimanos", "vm", "mouse", "win", "--move", "-200,-100", "--wheel", "-1"]).command {
            crate::Command::Vm(Vm::Mouse { by, wheel, .. }) => assert_eq!((by.as_deref(), wheel), (Some("-200,-100"), Some(-1))),
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_screenshot_takes_its_file_beside_the_options_every_command_has() {
        // -o is how to show the answer, for every command: the file is -f.
        match crate::Cli::parse_from(["caimanos", "vm", "screenshot", "win", "-f", "/tmp/now.png", "-o", "json"]).command {
            crate::Command::Vm(Vm::Screenshot { vm, file }) => assert_eq!((vm.as_str(), file), ("win", Some("/tmp/now.png".into()))),
            _ => unreachable!(),
        }
    }

    #[test]
    fn everything_said_is_sent_under_the_names_the_api_knows() {
        let body = request(&create(&[
            "web", "--cpus", "4", "--memory", "8G", "--image", "debian-12.img", "--disk", "40", "--network", "lab", "--ip", "10.0.0.9",
            "--node", "nodo-2", "--storage", "local", "--firmware", "--nested", "--ssh-key", "ssh-ed25519 AAAA me@here",
        ]))
        .unwrap();
        assert_eq!(
            body,
            json!({
                "name": "web", "cpus": 4, "memMib": 8192, "baseImage": "debian-12.img", "diskGib": 40, "network": "lab",
                "ip": "10.0.0.9", "node": "nodo-2", "storage": "local", "firmware": "default", "nestedVirt": true,
                "sshKeys": ["ssh-ed25519 AAAA me@here"],
            })
        );
    }

    #[test]
    fn a_key_can_come_from_a_file_and_so_must_a_password() {
        let dir = std::env::temp_dir().join(format!("caimanos-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (keys, password) = (dir.join("keys.pub"), dir.join("pw"));
        std::fs::write(&keys, "# mine\nssh-ed25519 AAAA one\n\nssh-rsa BBBB two\n").unwrap();
        std::fs::write(&password, "s3cret words\n").unwrap();
        let body = request(&create(&["web", "--ssh-key", keys.to_str().unwrap(), "--root-password-file", password.to_str().unwrap()])).unwrap();
        assert_eq!(body["sshKeys"], json!(["ssh-ed25519 AAAA one", "ssh-rsa BBBB two"]));
        assert_eq!(body["rootPassword"], "s3cret words");
        assert_eq!(request(&create(&["web", "--ssh-key", "/no/such/file"])).unwrap_err().code, fail::USAGE);
        std::fs::remove_dir_all(dir).ok();
    }
}
