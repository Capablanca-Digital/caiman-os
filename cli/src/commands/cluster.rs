//! `caimanos cluster …`, `caimanos node …` and `caimanos ping`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{self, Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const NODES: &[Column] = &[
    ("name", &["name", "hostname"]),
    ("status", &["status"]),
    ("address", &["addr", "address"]),
    ("cores", &["cpuCores", "cores", "cpu_cores"]),
    ("cpu %", &["cpuUsagePct", "cpu", "cpu_usage_pct"]),
    ("memory used mib", &["memUsedMib", "mem_used_mib"]),
    ("memory mib", &["memTotalMib", "mem_total_mib"]),
    ("machines", &["vmCount", "vm_count"]),
    ("up secs", &["uptimeSecs", "uptime_secs"]),
    ("clock from leader ms", &["clockAheadMs"]),
    ("clock kept", &["clockSynced"]),
];
const MEMBERS: &[Column] = &[
    ("id", &["id"]),
    ("name", &["name"]),
    ("address", &["addr"]),
    ("leader", &["leader"]),
    ("votes", &["voter"]),
    ("responding", &["responding"]),
    ("maintenance", &["maintenance"]),
    ("store silent secs", &["storeSilentSecs"]),
];

#[derive(Subcommand)]
pub enum Node {
    /// Every node, with what it is using.
    #[command(visible_alias = "ls")]
    List,
    /// One node, by name or address.
    Show { node: String },
    /// What a node used over the last hour, day, week or thirty days.
    /// Without a name, the node this is run on.
    Usage {
        #[arg(default_value = "here")]
        node: String,
        #[command(flatten)]
        asked: super::usage::Asked,
    },
    /// Empty a node: its machines go to the others while they run, and
    /// nothing new is put on it. For updating it or switching it off.
    Drain {
        node: String,
        /// Say how the emptying stands, and change nothing.
        #[arg(long, conflicts_with = "stop")]
        status: bool,
        /// Move nothing more after the machine being moved now. The
        /// node stays out of service.
        #[arg(long)]
        stop: bool,
        /// Come back at once instead of when the node is empty.
        #[arg(long)]
        no_wait: bool,
    },
    /// Put an emptied node back in service. No machine is brought back.
    Resume { node: String },
    /// The network cards of the nodes: whether each has a link and how
    /// fast, the bond and the bridge it is in, and where the node's own
    /// address is. Of one node when named. It changes nothing.
    Network { node: Option<String> },
    /// Make the bridge a node carries the networks of the site with, on a
    /// node that has none: plan it, make it, keep it or undo it.
    #[command(subcommand)]
    Bridge(Bridge),
    /// Put a second card beside the one a node's bridge goes out by: a
    /// bond of the two, so that the node stays reached when one fails.
    #[command(subcommand)]
    Bond(Bond),
    /// Change the size of the frames a node's bridge carries (its MTU).
    #[command(subcommand)]
    Mtu(Mtu),
    /// Restart an emptied node. The machines left on it are shut down
    /// first and started again when it is back.
    Restart {
        node: String,
        /// Go ahead although the cluster is left without a majority
        /// while the node is away.
        #[arg(long)]
        force: bool,
    },
    /// Switch off an emptied node. The machines left on it are shut down
    /// first. It has to be switched on by hand.
    Shutdown {
        node: String,
        /// Go ahead although the cluster is left without a majority
        /// while the node is off.
        #[arg(long)]
        force: bool,
    },
    /// Take a lost member out of the cluster, for good.
    #[command(visible_alias = "rm")]
    Remove {
        node: String,
        /// Also take out of the record the machines whose disk was on
        /// that node: they are gone with it.
        #[arg(long)]
        forget_machines: bool,
    },
}

#[derive(Subcommand)]
pub enum Cluster {
    /// The members: who leads, who answers, whether there is a majority.
    Status,
    /// What all the nodes together used over the last hour, day, week or
    /// thirty days.
    Usage(super::usage::Asked),
    /// Found a cluster on this node.
    Init {
        /// The address the other nodes will reach this one at.
        #[arg(long, value_name = "ADDRESS")]
        addr: String,
        /// What to call the cluster. It can be given, or changed, later
        /// with `cluster name`.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
    },
    /// The cluster's identifier, its name, and the label and colour the
    /// console shows with it.
    Identity,
    /// Give the cluster a name, or another one. Letters, digits, '.', '_'
    /// and '-'.
    Name {
        name: String,
    },
    /// The label and the colour the console shows with the cluster's
    /// name, for every person who opens it.
    Mark {
        /// What the cluster is for: Production, Test... "" takes it away.
        #[arg(long, value_name = "TEXT")]
        label: Option<String>,
        /// red, amber, green, teal, blue or purple; none takes it away.
        #[arg(long, value_name = "COLOUR")]
        colour: Option<String>,
    },
    /// Whether what the internal networks carry between nodes goes
    /// encrypted, node by node; with `on` or `off`, turn it on or off for
    /// the whole cluster. Machines notice nothing while it changes.
    Encryption {
        #[arg(value_parser = ["on", "off"])]
        turn: Option<String>,
    },
    /// Join this node to a cluster, with a token from one of its members.
    ///
    /// Here --token is the token `cluster token` gave on a member, and not
    /// a session: the session is the saved one, or root's on the node.
    #[command(after_help = "  --token <TOKEN>  The token `caimanos cluster token` gave on a member of the cluster.")]
    Join {
        /// The address the other nodes will reach this one at.
        #[arg(long, value_name = "ADDRESS")]
        addr: String,
        /// Taken from the --token of the line (see `Cli::run`): one option
        /// of that name is all a command line can have.
        #[arg(skip)]
        token: String,
    },
    /// A token for one more node to join with. Good once, for an hour.
    Token,
    /// The address that follows the cluster's leader.
    #[command(subcommand)]
    Address(Address),
    /// Whether members talk to each other over TLS.
    #[command(subcommand)]
    Secure(Secure),
    /// How long before a silent node is given up for lost.
    #[command(subcommand)]
    Timing(Timing),
    /// The shared store, as each node sees it.
    Storage,
    /// The machines' internal network between the nodes.
    Network,
}

#[derive(Subcommand)]
pub enum Bridge {
    /// What would be done, order by order, and the file as it would be
    /// left; or why this node is not changed. It changes nothing.
    Plan {
        node: String,
        /// The card the bridge goes over. Left out, the one the node's
        /// way out goes through.
        #[arg(long)]
        card: Option<String>,
    },
    /// Make it. The node's address moves from the card to the bridge. It
    /// is undone by itself after a minute unless the node hears a
    /// majority of the members, or, on a node that is alone, unless it is
    /// told to keep it (caimanos node bridge keep).
    Make {
        node: String,
        #[arg(long)]
        card: Option<String>,
        /// Do not wait to see what becomes of it.
        #[arg(long)]
        no_wait: bool,
    },
    /// Keep a bridge just made on a node that is in no cluster.
    Keep { node: String },
    /// Undo a bridge just made, without waiting for the minute.
    Back { node: String },
    /// The change under way on the node, or the last one.
    Show { node: String },
}

#[derive(Subcommand)]
pub enum Bond {
    /// What would be done, order by order, and the file as it would be
    /// left; or why this node is not changed. It changes nothing.
    Plan {
        node: String,
        /// The card to put beside the one the bridge goes out by.
        #[arg(long)]
        card: String,
        /// active-backup: one card works and the other takes over, and
        /// the switch needs nothing. lacp: both work, and the switch has
        /// to be set up for it.
        #[arg(long, default_value = "active-backup")]
        mode: String,
    },
    /// Make it. It is undone by itself after a minute unless the node
    /// hears a majority of the members, or, on a node that is alone,
    /// unless it is told to keep it (caimanos node bridge keep).
    Make {
        node: String,
        #[arg(long)]
        card: String,
        #[arg(long, default_value = "active-backup")]
        mode: String,
        /// Do not wait to see what becomes of it.
        #[arg(long)]
        no_wait: bool,
    },
}

#[derive(Subcommand)]
pub enum Mtu {
    /// What would be done and the file as it would be left; or why this
    /// node is not changed. It changes nothing.
    Plan { node: String, mtu: u32 },
    /// Change it, under the same guard as the bridge.
    Make {
        node: String,
        mtu: u32,
        /// Do not wait to see what becomes of it.
        #[arg(long)]
        no_wait: bool,
    },
}

#[derive(Subcommand)]
pub enum Address {
    /// The address and which node holds it.
    Show,
    /// Give the cluster this address.
    Set { address: String },
    /// Take the address away.
    Clear,
}

#[derive(Subcommand)]
pub enum Secure {
    /// How members talk to each other now.
    Show,
    /// Move the members to TLS. There is no going back from the command line.
    Now,
}

#[derive(Subcommand)]
pub enum Timing {
    /// The profile in use, and any change under way.
    Show,
    /// Change the profile: patient, normal or fast.
    Set { profile: String },
}

/// The members' names by id and by address, as far as the API can tell.
/// Only for showing: a missing name is no reason to fail a command.
pub async fn names(run: &mut Run) -> (std::collections::HashMap<u64, String>, std::collections::HashMap<String, String>) {
    let (mut by_id, mut by_address) = (std::collections::HashMap::new(), std::collections::HashMap::new());
    if let Ok(answer) = run.api.get("/api/cluster/overlay").await {
        for node in answer["nodes"].as_array().into_iter().flatten() {
            let Some(name) = node["name"].as_str().filter(|n| !n.is_empty()) else { continue };
            if let Some(id) = node["id"].as_u64() {
                by_id.insert(id, name.to_string());
            }
            if let Some(address) = node["overlay"]["address"].as_str() {
                by_address.insert(address.to_string(), name.to_string());
            }
        }
    }
    (by_id, by_address)
}

/// The host in `http://10.0.0.7:8765`.
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', ':']).next().unwrap_or(rest)
}

/// The line above the table of `cluster encryption`.
fn encryption_in_words(on: bool, whole: bool, just_asked: bool, nodes: usize) -> String {
    match (on, whole) {
        (true, true) => "On. Everything the internal networks carry between nodes goes encrypted.".to_string(),
        (true, false) if nodes < 2 => "On. This cluster has one node: there is nothing between nodes yet.".to_string(),
        (true, false) if just_asked => "On. The nodes change one by one, in seconds; ask again to see how they stand.".to_string(),
        (true, false) => "On, but not everything goes encrypted yet: see the nodes below.".to_string(),
        (false, _) if just_asked => "Off. The nodes go back to sending in the clear one by one, in seconds.".to_string(),
        (false, _) => "Off. What the internal networks carry between nodes crosses the cluster's network as the machines sent it.".to_string(),
    }
}

fn must_be_clustered(answer: &Value) -> Done {
    if answer["clustered"] == false {
        return Err(Fail::new(fail::NOT_NOW, "this node is not in a cluster (see: caimanos cluster init)"));
    }
    Ok(())
}

pub async fn run(run: &mut Run, command: Cluster) -> Done {
    match command {
        Cluster::Usage(asked) => super::usage::show(run, "/api/usage/cluster", &asked).await?,
        Cluster::Status => {
            let answer = run.api.get("/api/cluster/members").await?;
            must_be_clustered(&answer)?;
            let status = &answer["status"];
            let mut members = status["members"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                let (by_id, _) = names(run).await;
                for member in &mut members {
                    if let (true, Some(name)) = (member["name"].is_null(), member["id"].as_u64().and_then(|id| by_id.get(&id))) {
                        member["name"] = json!(name);
                    }
                }
            }
            let quorum = [&status["hasQuorum"], &status["has_quorum"]].into_iter().find(|v| !v.is_null()).and_then(Value::as_bool);
            let silent = members.iter().filter(|m| m["responding"] == false).count();
            run.out.say(match (quorum, silent) {
                (Some(false), _) => "The cluster has NO majority: nothing can be changed until more members answer.".to_string(),
                (_, 0) => format!("{} members, all answering.", members.len()),
                (_, n) => format!("{} members, {n} not answering.", members.len()),
            });
            run.out.rows(&answer, &members, MEMBERS);
        }
        Cluster::Init { addr, name } => {
            let made = run.api.post("/api/cluster/init", Some(json!({ "addr": addr, "name": name }))).await?;
            run.out.say(match made["cluster"]["name"].as_str() {
                Some(name) => format!("This node now leads {name}, a cluster of one. For another node to join it:"),
                None => "This node now leads a cluster of one. For another node to join it:".to_string(),
            });
            show_token(run, &made);
        }
        Cluster::Identity => {
            let answer = run.api.get("/api/cluster/identity").await?;
            must_be_clustered(&answer)?;
            if run.out.format == Format::Table {
                let or = |v: &Value, none: &str| v.as_str().map(str::to_string).unwrap_or_else(|| none.to_string());
                run.out.say(format!("Name:        {}", or(&answer["name"], "(none yet; give it one with: caimanos cluster name NAME)")));
                run.out.say(format!("Identifier:  {}", or(&answer["id"], "(not given yet; the leader gives it within seconds)")));
                run.out.say(format!("Label:       {}", or(&answer["label"], "(none)")));
                run.out.say(format!("Colour:      {}", or(&answer["tint"], "(none)")));
            } else {
                run.out.whatever(&answer);
            }
        }
        Cluster::Name { name } => {
            let answer = run.api.put("/api/cluster/identity", Some(json!({ "name": name }))).await?;
            run.out.say(format!("This cluster is called {} now.", answer["name"].as_str().unwrap_or(&name)));
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
        Cluster::Encryption { turn } => {
            let answer = match turn.as_deref() {
                Some(turn) => run.api.put("/api/cluster/encryption", Some(json!({ "on": turn == "on" }))).await?,
                None => run.api.get("/api/cluster/encryption").await?,
            };
            must_be_clustered(&answer)?;
            let nodes = answer["nodes"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                run.out.say(encryption_in_words(answer["on"] == true, answer["whole"] == true, turn.is_some(), nodes.len()));
            }
            let others = nodes.len().saturating_sub(1);
            let rows: Vec<Value> = nodes
                .iter()
                .map(|node| {
                    let mut row = node.clone();
                    row["encrypts"] = json!(format!("{} of {others}", node["sends"].as_array().map_or(0, Vec::len)));
                    row
                })
                .collect();
            run.out.rows(&answer, &rows, &[("node", &["name"]), ("address", &["address"]), ("state", &["state"]), ("encrypts to", &["encrypts"]), ("why not", &["why"])]);
        }
        Cluster::Mark { label, colour } => {
            if label.is_none() && colour.is_none() {
                return Err(Fail::usage("say what to change: --label TEXT, --colour COLOUR, or both"));
            }
            let mut ask = json!({});
            if let Some(label) = label {
                ask["label"] = json!(label);
            }
            if let Some(colour) = colour {
                ask["tint"] = json!(colour.to_lowercase());
            }
            let answer = run.api.put("/api/cluster/identity", Some(ask)).await?;
            let word = |v: &Value| v.as_str().map(str::to_string).unwrap_or_else(|| "none".to_string());
            run.out.say(format!("Label: {}. Colour: {}.", word(&answer["label"]), word(&answer["tint"])));
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
        Cluster::Join { addr, token } => {
            let joined = run.api.post("/api/cluster/join", Some(json!({ "addr": addr, "joinToken": token }))).await?;
            run.out.say("This node has joined the cluster.");
            if run.out.format != Format::Table {
                run.out.whatever(&joined);
            }
        }
        Cluster::Token => {
            let answer = run.api.get("/api/cluster/token").await?;
            show_token(run, &answer);
        }
        Cluster::Address(Address::Show) => {
            let answer = run.api.get("/api/cluster/address").await?;
            must_be_clustered(&answer)?;
            run.out.whatever(&answer);
        }
        Cluster::Address(Address::Set { address }) => {
            let answer = run.api.put("/api/cluster/address", Some(json!({ "address": address }))).await?;
            run.out.say(format!("The cluster's address is {address}. The leader takes it within seconds."));
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
        Cluster::Address(Address::Clear) => {
            run.confirm("The cluster will have no address of its own: whoever uses it loses the console until they use a node's.", "clear")?;
            run.api.put("/api/cluster/address", Some(json!({ "address": null }))).await?;
            run.out.say("The cluster has no address of its own now.");
        }
        Cluster::Secure(Secure::Show) => {
            let answer = run.api.get("/api/cluster/security").await?;
            must_be_clustered(&answer)?;
            run.out.whatever(&answer);
        }
        Cluster::Secure(Secure::Now) => {
            run.confirm("Members will talk to each other over TLS only. A member that is down now will need to be up to follow.", "secure")?;
            let answer = run.api.put("/api/cluster/security", None).await?;
            run.out.say("The change to TLS is under way. See it with: caimanos cluster secure show");
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
        Cluster::Timing(Timing::Show) => {
            let answer = run.api.get("/api/cluster/timing").await?;
            must_be_clustered(&answer)?;
            run.out.whatever(&answer);
        }
        Cluster::Timing(Timing::Set { profile }) => {
            let profile = profile.to_lowercase();
            if !["patient", "normal", "fast"].contains(&profile.as_str()) {
                return Err(Fail::usage(format!("\"{profile}\" is not a profile: use patient, normal or fast")));
            }
            let answer = run.api.put("/api/cluster/timing", Some(json!({ "profile": profile }))).await?;
            run.out.say(format!("Changing to {profile}. It takes effect when every member has confirmed; see: caimanos cluster timing show"));
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
        Cluster::Storage => {
            let answer = run.api.get("/api/cluster/storage").await?;
            run.out.whatever(&answer);
        }
        Cluster::Network => {
            let answer = run.api.get("/api/cluster/overlay").await?;
            if run.out.format == Format::Table {
                let head = json!({ "on": answer["on"], "network": answer["network"], "gateway": answer["gateway"], "guestMtu": answer["guest_mtu"], "encrypted": answer["encrypted"] });
                run.out.whatever(&head);
                let nodes = answer["nodes"].as_array().cloned().unwrap_or_default();
                if !nodes.is_empty() {
                    run.out.plain("");
                    run.out.rows(&answer, &nodes, &[("node", &["name"]), ("reaches the others", &["overlay.state"]), ("from", &["overlay.address"]), ("why not", &["overlay.why"])]);
                }
            } else {
                run.out.whatever(&answer);
            }
        }
    }
    Ok(())
}

/// Whether this can be the token of a join, of either kind: both name the
/// member to ask after an `@`, and no session has one.
pub fn looks_like_a_join_token(token: &str) -> bool {
    token.split_once('@').is_some_and(|(secret, member)| !secret.is_empty() && !member.is_empty())
}

fn show_token(run: &mut Run, answer: &Value) {
    if run.out.format != Format::Table {
        return run.out.whatever(answer);
    }
    match answer["joinToken"].as_str() {
        Some(token) => {
            run.out.plain(token);
            run.out.say("On the node that joins:  caimanos cluster join --addr <its address> --token <the line above>");
        }
        None => run.out.whatever(answer),
    }
}

fn say_how_it_stands(run: &mut Run, node: &str, how: &Value) {
    let state = how["state"].as_str().unwrap_or("?");
    if state == "in service" {
        run.out.say(format!("{node} is in service."));
        return;
    }
    let mut line = format!("{node}: {state}; {} of {} machines went to other nodes", how["moved"], how["total"]);
    if let Some(now) = how["now"].as_str() {
        line.push_str(&format!("; moving {now}"));
    }
    run.out.say(line);
    for stays in how["stays"].as_array().into_iter().flatten() {
        run.out.say(format!("  stays: {} ({})", stays["name"].as_str().unwrap_or("?"), stays["why"].as_str().unwrap_or("?")));
    }
}

const LINKS: &[Column] = &[
    ("node", &["node"]),
    ("link", &["name"]),
    ("kind", &["kind"]),
    ("state", &["state"]),
    ("speed", &["speed"]),
    ("mtu", &["mtu"]),
    ("in", &["inside"]),
    ("address", &["address"]),
    ("notes", &["notes"]),
];

/// One line for each link of each node, in the words a person reads.
/// A node that told of nothing has one line saying so.
fn links_shown(answer: &Value, only: Option<&str>) -> Vec<Value> {
    let mut rows = Vec::new();
    for node in answer["nodes"].as_array().into_iter().flatten() {
        let name = node["node"].as_str().unwrap_or("?");
        if only.is_some_and(|o| o != name) {
            continue;
        }
        let wiring = &node["wiring"];
        let Some(links) = wiring["links"].as_array() else {
            rows.push(json!({ "node": name, "name": "-", "notes": "this node has not said what it has" }));
            continue;
        };
        let old = node["notResponding"] == json!(true);
        for link in links {
            let state = match (link["up"] == json!(true), link["carrier"] == json!(true)) {
                (false, _) => "down",
                (true, false) => "no link",
                (true, true) => "up",
            };
            let speed = match link["speedMbps"].as_u64() {
                Some(s) if s >= 1000 && s % 1000 == 0 => format!("{} Gb/s", s / 1000),
                Some(s) => format!("{s} Mb/s"),
                None => "-".into(),
            };
            let mut notes = Vec::new();
            if let Some(mode) = link["mode"].as_str() {
                notes.push(mode.to_string());
            }
            if wiring["bridge"] == link["name"] {
                notes.push(if link["vlans"] == json!(true) { "the machines' bridge, tells VLANs apart".into() } else { "the machines' bridge, does not tell VLANs apart".to_string() });
            }
            if wiring["gatewayThrough"] == link["name"] {
                notes.push(format!("way out via {}", wiring["gateway"].as_str().unwrap_or("?")));
            }
            if old {
                notes.push(format!("as it said at {}: it is not responding", node["saidAt"].as_str().unwrap_or("?")));
            }
            let addresses: Vec<&str> = link["addresses"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            rows.push(json!({
                "node": name, "name": link["name"], "kind": link["kind"], "state": state, "speed": speed, "mtu": link["mtu"],
                "inside": link["inside"], "address": if addresses.is_empty() { "-".to_string() } else { addresses.join(", ") },
                "notes": if notes.is_empty() { "-".to_string() } else { notes.join("; ") },
            }));
        }
    }
    rows
}

fn orders(plan: &Value, which: &str) -> Vec<String> {
    plan[which].as_array().into_iter().flatten().map(|order| order.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).collect()
}

/// What became of a change, in a line.
fn change_said(node: &str, change: &Value) -> String {
    let what = match change["what"].as_str() {
        Some(what) => what.to_string(),
        None => format!("{} over {}", change["bridge"].as_str().unwrap_or("the bridge"), change["card"].as_str().unwrap_or("the card")),
    };
    match change["state"].as_str().unwrap_or("?") {
        "applying" => format!("{node}: {what} is being made."),
        "waiting" => format!("{node}: {what} is made and waits to be kept; it is undone at {} otherwise.", change["until"].as_str().unwrap_or("?")),
        "kept" => format!("{node}: {what} is kept, and written for the next start (since {}).", change["at"].as_str().unwrap_or("?")),
        "back" => format!("{node}: {what} was undone at {}: {}. The node is as it was.", change["at"].as_str().unwrap_or("?"), change["why"].as_str().unwrap_or("?")),
        "failed" => format!("{node}: {what} could not be made: {}.", change["why"].as_str().unwrap_or("?")),
        other => format!("{node}: {other}"),
    }
}

/// The plan of a change to a node's network, shown; or why there is none.
async fn rewire_plan(run: &mut Run, node: &str, path: &str) -> Done {
    let answer = run.api.get(path).await?;
    if run.out.format != Format::Table {
        run.out.whatever(&answer);
        return Ok(());
    }
    if let Some(why) = answer["refused"].as_str() {
        run.out.say(format!("{node} is not changed: {why}."));
        return Ok(());
    }
    let plan = &answer["plan"];
    let addresses: Vec<&str> = plan["addresses"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    match plan["kind"].as_str() {
        Some("bond") | Some("mtu") => run.out.plain(format!("{node}: {}.", plan["what"].as_str().unwrap_or("?"))),
        _ => run.out.plain(format!(
            "{node}: {} would be made over {}, and {} would move from the card to it.",
            plan["bridge"].as_str().unwrap_or("?"),
            plan["card"].as_str().unwrap_or("?"),
            addresses.join(", ")
        )),
    }
    run.out.plain("\nThe orders, in this order:");
    for order in orders(plan, "steps") {
        run.out.plain(format!("  {order}"));
    }
    run.out.plain(format!("\nUndone with these, after {} seconds unless it is kept:", plan["waitSecs"]));
    for order in orders(plan, "undo") {
        run.out.plain(format!("  {order}"));
    }
    run.out.plain(format!("\nOnce kept, {} is left like this (what it holds now stays beside it, as {}.before-caimanos):\n", plan["file"].as_str().unwrap_or("?"), plan["file"].as_str().unwrap_or("?")));
    run.out.plain(plan["written"].as_str().unwrap_or("").trim_end());
    run.out.say("Nothing was touched.");
    Ok(())
}

/// A change to a node's network asked for, and what became of it.
async fn rewire_make(run: &mut Run, node: &str, path: &str, asked: Value, no_wait: bool) -> Done {
    let began = run.api.post(path, Some(asked)).await?;
    let alone = began["confirmsItself"] == json!(false);
    if run.out.format == Format::Table {
        run.out.say(format!("{node}: making {}. The node may not answer for a moment.", began["plan"]["what"].as_str().unwrap_or("the change")));
        if alone {
            run.out.say(format!("{node} is in no cluster with others, so nothing confirms it: within {} seconds, caimanos node bridge keep {node}; otherwise it is undone.", began["waitSecs"]));
        }
    }
    if no_wait || alone {
        if run.out.format != Format::Table {
            run.out.whatever(&began);
        }
        return Ok(());
    }
    // While the node's way out changes it may not answer: that is no
    // failure, and the guard decides anyway.
    let mut last = Value::Null;
    for _ in 0..45 {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let Ok(answer) = run.api.get(&format!("/api/nodes/{node}/bridge")).await else { continue };
        last = answer["change"].clone();
        if !matches!(last["state"].as_str(), Some("applying" | "waiting")) {
            break;
        }
    }
    if run.out.format != Format::Table {
        run.out.whatever(&last);
    } else if last.is_null() {
        run.out.say(format!("{node} has not answered since. Its guard undoes the change by itself if the node does not hear the others; see caimanos node bridge show {node}."));
    } else {
        run.out.say(change_said(node, &last));
    }
    if matches!(last["state"].as_str(), Some("back" | "failed")) {
        return Err(Fail::new(fail::NOT_NOW, format!("the change of {node}'s network was not kept")));
    }
    Ok(())
}

async fn bridge(run: &mut Run, what: &Bridge) -> Done {
    let with = |node: &str, card: &Option<String>| match card {
        Some(card) => format!("/api/nodes/{node}/bridge?card={card}"),
        None => format!("/api/nodes/{node}/bridge"),
    };
    match what {
        Bridge::Plan { node, card } => return rewire_plan(run, node, &with(node, card)).await,
        Bridge::Make { node, card, no_wait } => return rewire_make(run, node, &format!("/api/nodes/{node}/bridge"), json!({ "card": card }), *no_wait).await,
        Bridge::Keep { node } | Bridge::Back { node } => {
            let keep = matches!(what, Bridge::Keep { .. });
            let answer = run.api.post(&format!("/api/nodes/{node}/bridge/{}", if keep { "keep" } else { "back" }), None).await?;
            if run.out.format == Format::Table {
                run.out.say(change_said(node, &answer));
            } else {
                run.out.whatever(&answer);
            }
        }
        Bridge::Show { node } => {
            let answer = run.api.get(&format!("/api/nodes/{node}/bridge")).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&answer["change"]);
            } else if answer["change"].is_null() {
                run.out.say(format!("{node}: its network was not changed from Caimanos."));
            } else {
                run.out.say(change_said(node, &answer["change"]));
            }
        }
    }
    Ok(())
}

pub async fn node(run: &mut Run, command: Node) -> Done {
    if let Node::Usage { node, asked } = &command {
        return super::usage::show(run, &format!("/api/usage/nodes/{node}"), asked).await;
    }
    if let Node::Bridge(what) = &command {
        return bridge(run, what).await;
    }
    if let Node::Bond(what) = &command {
        return match what {
            Bond::Plan { node, card, mode } => rewire_plan(run, node, &format!("/api/nodes/{node}/bond?card={card}&mode={mode}")).await,
            Bond::Make { node, card, mode, no_wait } => rewire_make(run, node, &format!("/api/nodes/{node}/bond"), json!({ "card": card, "mode": mode }), *no_wait).await,
        };
    }
    if let Node::Mtu(what) = &command {
        return match what {
            Mtu::Plan { node, mtu } => rewire_plan(run, node, &format!("/api/nodes/{node}/mtu?mtu={mtu}")).await,
            Mtu::Make { node, mtu, no_wait } => rewire_make(run, node, &format!("/api/nodes/{node}/mtu"), json!({ "mtu": mtu }), *no_wait).await,
        };
    }
    if let Node::Network { node } = &command {
        let answer = run.api.get("/api/nodes/network").await?;
        let rows = links_shown(&answer, node.as_deref());
        if let (Some(node), true) = (node, rows.is_empty()) {
            return Err(Fail::new(fail::NOT_FOUND, format!("there is no node called \"{node}\"")));
        }
        run.out.rows(&answer, &rows, LINKS);
        for told in answer["nodes"].as_array().into_iter().flatten() {
            let name = told["node"].as_str().unwrap_or("?");
            if node.as_deref().is_some_and(|o| o != name) || !told["wiring"]["links"].is_array() {
                continue;
            }
            if told["wiring"]["bridge"].is_null() && run.out.format == Format::Table {
                run.out.say(format!("{name} has no bridge for the machines: it carries no network of the site (see the networks guide, \"What a node needs\")."));
            }
        }
        return Ok(());
    }
    match &command {
        Node::Drain { node, status, stop, no_wait } => {
            if *stop {
                run.api.post(&format!("/api/nodes/{node}/drain/stop"), None).await?;
                run.out.say(format!("{node} moves nothing more after the machine it is moving. It stays out of service (caimanos node resume {node})."));
                return Ok(());
            }
            if !*status {
                let plan = run.api.post(&format!("/api/nodes/{node}/drain"), None).await?;
                run.out.say(format!("Emptying {node}: {} of its {} machines are to go to other nodes; {} stay.", plan["toMove"], plan["machines"], plan["stay"]));
            }
            let mut how = run.api.get(&format!("/api/nodes/{node}/drain")).await?;
            // Asked of another node than the one being emptied, the answer
            // can be a moment behind: begun is not "in service".
            let mut early = 0;
            while !*status && !*no_wait && (how["state"] == json!("draining") || (how["state"] == json!("in service") && early < 5)) {
                early += 1;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                how = run.api.get(&format!("/api/nodes/{node}/drain")).await?;
            }
            if run.out.format == Format::Table {
                say_how_it_stands(run, node, &how);
            } else {
                run.out.whatever(&how);
            }
            return Ok(());
        }
        Node::Resume { node } => {
            run.api.post(&format!("/api/nodes/{node}/resume"), None).await?;
            run.out.say(format!("{node} is back in service. No machine was brought back to it."));
            return Ok(());
        }
        Node::Restart { node, force } | Node::Shutdown { node, force } => {
            let restart = matches!(command, Node::Restart { .. });
            let (verb, path) = if restart { ("Restart", "restart") } else { ("Switch off", "shutdown") };
            let after = if restart { "started again when it is back" } else { "left stopped until someone switches the node on" };
            run.confirm(&format!("{verb} {node}? The machines still on it are shut down first and {after}."), node)?;
            let said = run.api.post(&format!("/api/nodes/{node}/{path}"), Some(json!({ "force": force }))).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&said);
                return Ok(());
            }
            let stopping: Vec<String> = said["stopping"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let machines = if stopping.is_empty() { "No machine was running on it.".to_string() } else { format!("Shutting down first: {}.", stopping.join(", ")) };
            let then = if restart {
                format!("When it is back it stays out of service (caimanos node resume {node}).")
            } else {
                "It has to be switched on by hand.".to_string()
            };
            run.out.say(format!("{node} is {}. {machines} {then}", said["state"].as_str().unwrap_or("going off")));
            return Ok(());
        }
        Node::Remove { node, forget_machines } => {
            run.confirm(&format!("Take {node} out of the cluster for good? To come back it has to join again as a new node."), node)?;
            let query = if *forget_machines { "?forget=true" } else { "" };
            let said = run.api.delete(&format!("/api/nodes/{node}{query}")).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&said);
                return Ok(());
            }
            let forgotten: Vec<String> = said["forgotten"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let machines = if forgotten.is_empty() { String::new() } else { format!(" Taken out of the record with it: {}.", forgotten.join(", ")) };
            run.out.say(format!("{node} is out of the cluster.{machines}"));
            return Ok(());
        }
        _ => {}
    }
    let all = run.api.get("/api/nodes").await?;
    let mut rows = all.as_array().cloned().unwrap_or_default();
    if run.out.format == Format::Table && rows.iter().any(|n| n["addr"].is_null() && n["address"].is_null()) {
        let (_, by_address) = names(run).await;
        for node in &mut rows {
            let name = [&node["name"], &node["hostname"]].into_iter().find_map(|v| v.as_str()).unwrap_or_default().to_string();
            if let Some((address, _)) = by_address.iter().find(|(_, n)| **n == name) {
                node["address"] = json!(address);
            }
        }
    }
    match command {
        Node::List => run.out.rows(&all, &rows, NODES),
        Node::Show { node } => {
            let found = rows
                .iter()
                .find(|n| ["name", "hostname", "addr", "address", "id"].iter().any(|k| n[*k] == node.as_str() || n[*k].as_u64().is_some_and(|id| id.to_string() == node)))
                .ok_or_else(|| Fail::new(fail::NOT_FOUND, format!("there is no node called \"{node}\"")))?;
            if run.out.format == Format::Table {
                run.out.whatever(found);
            } else {
                run.out.one(found, NODES);
            }
        }
        Node::Usage { .. } | Node::Network { .. } | Node::Bridge(_) | Node::Bond(_) | Node::Mtu(_) | Node::Drain { .. } | Node::Resume { .. } | Node::Restart { .. } | Node::Shutdown { .. } | Node::Remove { .. } => {}
    }
    Ok(())
}

pub async fn ping(run: &mut Run) -> Done {
    let started = std::time::Instant::now();
    let answer = run.api.get("/health").await?;
    let took = started.elapsed().as_millis();
    run.out.say(format!("{} answers in {took} ms.", run.api.base));
    let mut shown = answer.clone();
    if let Some(fields) = shown.as_object_mut() {
        fields.insert("api".into(), json!(run.api.base));
        fields.insert("cli".into(), json!(env!("CARGO_PKG_VERSION")));
    }
    run.out.whatever(&shown);
    Ok(())
}

#[cfg(test)]
mod links_tests {
    use super::*;

    #[test]
    fn the_links_of_the_nodes_are_told_one_a_line_in_plain_words() {
        let answer = json!({ "nodes": [
            { "node": "nodo-1", "wiring": { "bridge": "vmbr0", "gateway": "10.0.0.1", "gatewayThrough": "vmbr0", "links": [
                { "name": "eno1", "kind": "card", "mtu": 1500, "up": true, "carrier": true, "speedMbps": 10000, "inside": "vmbr0" },
                { "name": "eno2", "kind": "card", "mtu": 1500, "up": true, "carrier": false },
                { "name": "eno3", "kind": "card", "mtu": 1500, "up": false, "carrier": false },
                { "name": "vmbr0", "kind": "bridge", "mtu": 1500, "up": true, "carrier": true, "vlans": true, "addresses": ["10.0.0.11/24"] },
            ] } },
            { "node": "nodo-2", "wiring": null },
            { "node": "nodo-3", "notResponding": true, "saidAt": "2026-12-27T23:00:00Z", "wiring": { "links": [
                { "name": "eth0", "kind": "card", "mtu": 1500, "up": true, "carrier": true, "speedMbps": 100, "addresses": ["10.0.0.13/24"] },
            ] } },
        ] });
        let rows = links_shown(&answer, None);
        let of = |node: &str, link: &str| rows.iter().find(|r| r["node"] == node && r["name"] == link).unwrap().clone();
        assert_eq!((of("nodo-1", "eno1")["state"].as_str(), of("nodo-1", "eno1")["speed"].as_str()), (Some("up"), Some("10 Gb/s")));
        assert_eq!((of("nodo-1", "eno2")["state"].as_str(), of("nodo-1", "eno2")["speed"].as_str()), (Some("no link"), Some("-")));
        assert_eq!(of("nodo-1", "eno3")["state"], "down");
        let bridge = of("nodo-1", "vmbr0");
        assert_eq!(bridge["address"], "10.0.0.11/24");
        assert!(bridge["notes"].as_str().unwrap().contains("tells VLANs apart") && bridge["notes"].as_str().unwrap().contains("way out via 10.0.0.1"));
        assert!(of("nodo-2", "-")["notes"].as_str().unwrap().contains("has not said"));
        assert_eq!(of("nodo-3", "eth0")["speed"], "100 Mb/s");
        assert!(of("nodo-3", "eth0")["notes"].as_str().unwrap().contains("not responding"));
        // One node only, when asked.
        assert!(links_shown(&answer, Some("nodo-3")).iter().all(|r| r["node"] == "nodo-3"));
        assert!(links_shown(&answer, Some("nodo-9")).is_empty());
    }
}
