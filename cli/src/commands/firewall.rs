//! `caimanos firewall …`: what may reach each machine.

use crate::Fail;
use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::fail::Done;
use crate::output::Column;
use crate::Run;

const GROUPS: &[Column] = &[("group", &["name"]), ("machines", &["machineNames"]), ("rules", &["ruleCount"]), ("limits what goes out", &["limitOut"]), ("description", &["description"])];
const RULES: &[Column] = &[("group", &["group"]), ("rule", &["id"]), ("lets", &["direction"]), ("from or to", &["fromText"]), ("protocol", &["protocol"]), ("ports", &["portsText"]), ("note", &["note"])];
/// Services with a name: what each speaks, as protocol and ports. The
/// record keeps protocol and ports; the name is only a way to say them.
const SERVICES: &[(&str, &[(&str, &str)])] = &[
    ("ssh", &[("tcp", "22")]),
    ("http", &[("tcp", "80")]),
    ("https", &[("tcp", "443")]),
    ("web", &[("tcp", "80,443")]),
    ("dns", &[("udp", "53"), ("tcp", "53")]),
    ("postgresql", &[("tcp", "5432")]),
    ("mysql", &[("tcp", "3306")]),
    ("rdp", &[("tcp", "3389")]),
    ("ping", &[("icmp", "")]),
];

fn service_named(name: &str) -> Option<&'static [(&'static str, &'static str)]> {
    let name = name.to_ascii_lowercase();
    SERVICES.iter().find(|s| s.0 == name).map(|s| s.1)
}

/// The most rules a group takes: to read all of them, ask for that many.
const MOST: usize = 10_000;

/// A rule as the API takes it, made of the one there is and what is to
/// change in it.
fn edited(old: &Value, from: Option<&str>, to: Option<&str>, proto: Option<&str>, ports: Option<&str>, note: Option<&str>) -> Value {
    let mut body = Map::new();
    let end = |v: &Value| match v {
        Value::Object(o) => o.values().next().and_then(Value::as_str).unwrap_or("any").to_string(),
        _ => "any".to_string(),
    };
    match (from, to) {
        (_, Some(to)) => body.insert("to".into(), json!(to)),
        (Some(from), None) => body.insert("from".into(), json!(from)),
        (None, None) => body.insert(if old["out"].as_bool() == Some(true) { "to" } else { "from" }.into(), json!(end(&old["from"]))),
    };
    let protocol = proto.map(str::to_string).or_else(|| old["protocol"].as_str().map(str::to_string));
    if let Some(protocol) = protocol.filter(|p| p != "any") {
        body.insert("protocol".into(), json!(protocol));
    }
    let ports = ports.map(str::to_string).or_else(|| old["portsText"].as_str().map(str::to_string));
    if let Some(ports) = ports.filter(|p| !p.is_empty()) {
        body.insert("ports".into(), json!(ports));
    }
    let note = note.map(str::to_string).or_else(|| old["note"].as_str().map(str::to_string));
    if let Some(note) = note.filter(|n| !n.trim().is_empty()) {
        body.insert("note".into(), json!(note));
    }
    Value::Object(body)
}

const DROPPED: &[Column] = &[("way", &["way"]), ("address", &["address"]), ("protocol", &["protocol"]), ("port", &["port"]), ("frames", &["packets"]), ("seconds ago", &["secondsAgo"])];
const MACHINE: &[Column] = &[("machine", &["name"]), ("id", &["id"]), ("groups", &["groups"])];
const NODES: &[Column] = &[("node", &["name"]), ("can filter", &["ready"]), ("has these rules", &["current"]), ("why not", &["why"])];

#[derive(Subcommand)]
pub enum Firewall {
    /// The groups, with the machines in each.
    #[command(visible_alias = "ls")]
    List,
    /// The rules, of every group or of one.
    Rules { group: Option<String> },
    /// Whether each node has the rules loaded.
    Status,
    /// Groups of machines.
    #[command(subcommand)]
    Group(Group),
    /// What a group's machines take.
    #[command(subcommand)]
    Rule(Rule),
    /// What was dropped on its way to a machine and out of it: the last
    /// attempts the node that runs it remembers, and how many frames in all.
    Dropped {
        /// The machine's name or id.
        machine: String,
    },
    /// Put a machine in groups, or take it out of all of them.
    Vm {
        /// The machine's name or id.
        machine: String,
        /// A group it is to be in; repeat for several. They replace the ones it is in.
        #[arg(long = "group", value_name = "GROUP")]
        groups: Vec<String>,
        /// Take it out of every group: nothing filters what reaches it.
        #[arg(long, conflicts_with = "groups")]
        none: bool,
    },
}

#[derive(Subcommand)]
pub enum Group {
    /// Make a group. A machine put in it takes nothing until a rule allows it.
    Create {
        /// Lower-case letters, digits and hyphens.
        name: String,
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
    },
    /// Remove a group. Refused while machines are in it or rules name it.
    #[command(visible_alias = "rm")]
    Delete { name: String },
    /// Whether the group's machines open only what a rule lets out (on),
    /// or anything (off, as a group is made).
    LimitOut {
        name: String,
        #[arg(value_parser = ["on", "off"])]
        how: String,
    },
}

#[derive(Subcommand)]
pub enum Rule {
    /// Let traffic into the machines of a group, or with --to let them
    /// open towards somewhere.
    Add {
        /// The group whose machines take it, or open it.
        group: String,
        /// Where from: a group, a range such as 10.20.0.0/24 or 2001:db8::/64, an address, or any. That is any without --from or --to.
        #[arg(long, value_name = "FROM", conflicts_with = "to")]
        from: Option<String>,
        /// Where to, for a rule that lets the group's machines open: a group, a range, an address, or any.
        #[arg(long, value_name = "TO")]
        to: Option<String>,
        /// tcp, udp or icmp. Without it: everything.
        #[arg(long, value_name = "PROTOCOL")]
        proto: Option<String>,
        /// 5432, 8000-8100, 80,443. With tcp or udp.
        #[arg(long, value_name = "PORTS")]
        ports: Option<String>,
        /// In place of --proto and --ports, a service by its name: ssh, http, https, web (80 and 443), dns, postgresql, mysql, rdp, ping.
        #[arg(long, value_name = "SERVICE", conflicts_with_all = ["proto", "ports"])]
        service: Option<String>,
        /// A line to remember why the rule is there.
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
    },
    /// Change a rule where it is, by the id `firewall rules` shows. What
    /// is not said stays as it was. The nodes swap the old rule for the
    /// new one in one step.
    Edit {
        group: String,
        id: String,
        /// Where from: a group, a range, an address, or any.
        #[arg(long, value_name = "FROM", conflicts_with = "to")]
        from: Option<String>,
        /// Where to, which makes it a rule for what the group's machines open.
        #[arg(long, value_name = "TO")]
        to: Option<String>,
        /// tcp, udp, icmp, or any for everything. Said without --ports, the rule is for all its ports.
        #[arg(long, value_name = "PROTOCOL")]
        proto: Option<String>,
        /// 5432, 8000-8100, 80,443. With tcp or udp.
        #[arg(long, value_name = "PORTS")]
        ports: Option<String>,
        /// A service of one protocol by its name, in place of --proto and --ports.
        #[arg(long, value_name = "SERVICE", conflicts_with_all = ["proto", "ports"])]
        service: Option<String>,
        /// The rule's note; "" takes it away.
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
    },
    /// Give a group all its rules at once, from a file, in place of the
    /// ones it has. One rule a line: FROM, then PROTOCOL, then PORTS, as
    /// in `10.20.0.0/24 tcp 5432` or `web udp 53,123` or `any icmp`.
    /// A line that begins with `out` lets out, to what follows:
    /// `out any udp 53`.
    /// What follows a # after the rule is its note: `web tcp 5432 # the shop`.
    /// Empty lines and lines that begin with # are skipped.
    Set {
        group: String,
        /// The file with the rules; - for what is typed or piped in.
        #[arg(long, value_name = "FILE")]
        file: String,
    },
    /// Remove a rule, by the id `firewall rules` shows.
    #[command(visible_alias = "rm")]
    Delete { group: String, id: String },
}

pub async fn run(run: &mut Run, command: Firewall) -> Done {
    match command {
        Firewall::List => {
            let answer = run.api.get("/api/firewall").await?;
            let mut rows = answer["groups"].as_array().cloned().unwrap_or_default();
            for row in &mut rows {
                row["ruleCount"] = json!(row["rules"].as_array().map_or(0, Vec::len));
            }
            if rows.is_empty() {
                run.out.say("There are no groups: nothing filters what reaches a machine. Make one with: caimanos firewall group create NAME");
            }
            run.out.rows(&answer, &rows, GROUPS);
        }
        Firewall::Rules { group } => {
            let answer = run.api.get("/api/firewall").await?;
            let mut rows = Vec::new();
            let mut found = group.is_none();
            for g in answer["groups"].as_array().into_iter().flatten() {
                if group.as_deref().is_some_and(|wanted| g["name"].as_str() != Some(wanted)) {
                    continue;
                }
                found = true;
                for rule in g["rules"].as_array().into_iter().flatten() {
                    let mut row = rule.clone();
                    row["group"] = g["name"].clone();
                    rows.push(row);
                }
            }
            if !found {
                return Err(crate::fail::Fail::new(crate::fail::NOT_FOUND, format!("there is no group named {}", group.unwrap_or_default())));
            }
            if rows.is_empty() {
                run.out.say("No rules: a machine in a group takes only the answers to what it started.");
            }
            run.out.rows(&answer, &rows, RULES);
        }
        Firewall::Status => {
            let answer = run.api.get("/api/firewall").await?;
            let rows = answer["nodes"].as_array().cloned().unwrap_or_default();
            if answer["clustered"].as_bool() == Some(false) {
                run.out.say("This node is in no cluster; rules between machines are kept in a cluster's record.");
            } else if answer["filtering"].as_bool() == Some(false) {
                run.out.say("No machine is in a group: nothing is filtered.");
            }
            run.out.rows(&answer, &rows, NODES);
        }
        Firewall::Group(Group::Create { name, description }) => {
            let mut body = Map::new();
            body.insert("name".into(), json!(name));
            if let Some(description) = description {
                body.insert("description".into(), json!(description));
            }
            let made = run.api.post("/api/firewall/groups", Some(Value::Object(body))).await?;
            run.out.say(format!("Group {name} is made. A machine put in it takes nothing until a rule allows it."));
            run.out.one(&made, &GROUPS[..1]);
        }
        Firewall::Group(Group::Delete { name }) => {
            run.confirm(&format!("The group {name} and its rules will be removed."), &name)?;
            run.api.delete(&format!("/api/firewall/groups/{name}")).await?;
            run.out.say(format!("Group {name} is removed."));
        }
        Firewall::Rule(Rule::Add { group, from, to, proto, ports, service, note }) => {
            // A service by its name is one rule, or one for each protocol it speaks.
            let whats: Vec<(Option<String>, Option<String>)> = match service {
                Some(name) => service_named(&name)
                    .ok_or_else(|| Fail::usage(format!("{name} is not a service this knows. It knows: {}. For anything else give --proto and --ports.", SERVICES.iter().map(|s| s.0).collect::<Vec<_>>().join(", "))))?
                    .iter()
                    .map(|(protocol, ports)| (Some(protocol.to_string()), (!ports.is_empty()).then(|| ports.to_string())))
                    .collect(),
                None => vec![(proto, ports)],
            };
            for (proto, ports) in whats {
                let mut body = Map::new();
                match &to {
                    Some(to) => body.insert("to".into(), json!(to)),
                    None => body.insert("from".into(), json!(from.clone().unwrap_or_else(|| "any".into()))),
                };
                for (key, value) in [("protocol", proto), ("ports", ports), ("note", note.clone())] {
                    if let Some(value) = value {
                        body.insert(key.into(), json!(value));
                    }
                }
                let made = run.api.post(&format!("/api/firewall/groups/{group}/rules"), Some(Value::Object(body))).await?;
                run.out.say(format!("Rule {} is added to the group {group}: its machines {} {}.", made["id"].as_str().unwrap_or(""), if made["direction"].as_str() == Some("out") { "may open" } else { "take" }, made["says"].as_str().unwrap_or("it")));
                run.out.one(&made, &RULES[1..]);
            }
        }
        Firewall::Rule(Rule::Edit { group, id, from, to, proto, ports, service, note }) => {
            let answer = run.api.get(&format!("/api/firewall?most={MOST}")).await?;
            let rules = answer["groups"].as_array().into_iter().flatten().find(|g| g["name"].as_str() == Some(&group)).ok_or_else(|| Fail::new(crate::fail::NOT_FOUND, format!("there is no group named {group}")))?;
            let old = rules["rules"].as_array().into_iter().flatten().find(|r| r["id"].as_str() == Some(&id)).ok_or_else(|| Fail::new(crate::fail::NOT_FOUND, format!("the group {group} has no rule {id}")))?;
            let (proto, ports) = match service {
                Some(name) => match service_named(&name) {
                    Some([(protocol, ports)]) => (Some(protocol.to_string()), Some(ports.to_string())),
                    Some(_) => return Err(Fail::usage(format!("{name} speaks more than one protocol, so it is more than one rule; change each with --proto and --ports"))),
                    None => return Err(Fail::usage(format!("{name} is not a service this knows. It knows: {}.", SERVICES.iter().map(|s| s.0).collect::<Vec<_>>().join(", ")))),
                },
                // A new protocol starts with all its ports.
                None if proto.is_some() => (proto, Some(ports.unwrap_or_default())),
                None => (None, ports),
            };
            let body = edited(old, from.as_deref(), to.as_deref(), proto.as_deref(), ports.as_deref(), note.as_deref());
            let now = run.api.put(&format!("/api/firewall/groups/{group}/rules/{id}"), Some(body)).await?;
            run.out.say(format!("Rule {id} of the group {group} is changed: its machines {} {}.", if now["direction"].as_str() == Some("out") { "may open" } else { "take" }, now["says"].as_str().unwrap_or("it")));
            run.out.one(&now, &RULES[1..]);
        }
        Firewall::Rule(Rule::Set { group, file }) => {
            let text = if file == "-" { std::io::read_to_string(std::io::stdin()) } else { std::fs::read_to_string(&file) }.map_err(|e| Fail::usage(format!("{file} cannot be read: {e}")))?;
            let mut rules = Vec::new();
            for (n, line) in text.lines().enumerate() {
                // After the rule, a # and its note.
                let (line, note) = match line.trim_start().split_once('#') {
                    Some((rule, note)) if !rule.trim().is_empty() => (rule, Some(note.trim()).filter(|n| !n.is_empty())),
                    _ => (line, None),
                };
                let words: Vec<&str> = line.split_whitespace().collect();
                // `out` first: the rule lets out, to what follows.
                let (end, words) = match words.as_slice() {
                    ["out", rest @ ..] if !rest.is_empty() => ("to", rest),
                    all => ("from", all),
                };
                let mut rule = Map::new();
                match words {
                    [] => continue,
                    [first, ..] if first.starts_with('#') => continue,
                    [other] => { rule.insert(end.into(), json!(other)); }
                    [other, protocol] => { rule.insert(end.into(), json!(other)); rule.insert("protocol".into(), json!(protocol)); }
                    [other, protocol, ports] => { rule.insert(end.into(), json!(other)); rule.insert("protocol".into(), json!(protocol)); rule.insert("ports".into(), json!(ports)); }
                    _ => return Err(Fail::usage(format!("line {} of {file} has more than FROM PROTOCOL PORTS: {line}", n + 1))),
                };
                if let Some(note) = note {
                    rule.insert("note".into(), json!(note));
                }
                rules.push(Value::Object(rule));
            }
            let set = run.api.put(&format!("/api/firewall/groups/{group}/rules"), Some(json!({ "rules": rules }))).await?;
            run.out.say(format!("The group {group} has {} rules now, in place of the ones it had.", set["rules"].as_u64().unwrap_or(0)));
        }
        Firewall::Rule(Rule::Delete { group, id }) => {
            run.api.delete(&format!("/api/firewall/groups/{group}/rules/{id}")).await?;
            run.out.say(format!("Rule {id} of the group {group} is removed."));
        }
        Firewall::Group(Group::LimitOut { name, how }) => {
            let on = how == "on";
            let now = run.api.put(&format!("/api/firewall/groups/{name}"), Some(json!({ "limitOut": on }))).await?;
            if on {
                let rules = now["rulesOut"].as_u64().unwrap_or(0);
                run.out.say(format!("The machines of {name} open only what a rule lets out now; the group has {rules} rule{} to let out. They still answer what they are let in.", if rules == 1 { "" } else { "s" }));
                run.out.say(format!("Looking up names needs a rule too, if it has none: caimanos firewall rule add {name} --to any --proto udp --ports 53"));
            } else {
                run.out.say(format!("The machines of {name} open anything again."));
            }
        }
        Firewall::Dropped { machine } => {
            let answer = run.api.get(&format!("/api/firewall/machines/{machine}/dropped")).await?;
            let name = answer["name"].as_str().unwrap_or(&machine).to_string();
            if answer["filtered"].as_bool() != Some(true) {
                run.out.say(format!("{name} is in no group: nothing is dropped for it."));
                run.out.rows(&answer, &[], DROPPED);
                return Ok(());
            }
            let mut rows = Vec::new();
            for (way, key) in [("in", "in"), ("out", "out")] {
                let side = &answer[key];
                if side.is_null() {
                    continue;
                }
                let count = side["dropped"].as_u64().map_or("an unknown number of".to_string(), |n| n.to_string());
                run.out.say(format!("{} {name}: {count} frames dropped since the rules were last loaded on {}.", if way == "in" { "On their way to" } else { "On their way out of" }, answer["node"].as_str().unwrap_or("its node")));
                for seen in side["last"].as_array().into_iter().flatten() {
                    let mut row = seen.clone();
                    row["way"] = json!(way);
                    rows.push(row);
                }
            }
            if answer["out"].is_null() {
                run.out.say(format!("Nothing {name} opens is dropped: none of its groups limits what goes out."));
            }
            run.out.rows(&answer, &rows, DROPPED);
        }
        Firewall::Vm { machine, groups, none } => {
            if groups.is_empty() && !none {
                return Err(crate::fail::Fail::usage("name the groups with --group, or say --none to take the machine out of all of them"));
            }
            let now = run.api.put(&format!("/api/firewall/machines/{machine}"), Some(json!({ "groups": groups }))).await?;
            let names: Vec<&str> = now["groups"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let name = now["name"].as_str().unwrap_or(&machine);
            if names.is_empty() {
                run.out.say(format!("{name} is in no group: nothing filters what reaches it."));
            } else {
                run.out.say(format!("{name} is in: {}. The other nodes learn it within 5 seconds.", names.join(", ")));
            }
            run.out.one(&now, MACHINE);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edited_rule_keeps_what_was_not_said() {
        let old = json!({ "id": "r-1", "from": { "group": "web" }, "protocol": "tcp", "ports": [[5432, 5432]], "portsText": "5432", "note": "the shop" });
        assert_eq!(edited(&old, None, None, None, None, None), json!({ "from": "web", "protocol": "tcp", "ports": "5432", "note": "the shop" }));
        assert_eq!(edited(&old, None, None, None, Some("5432-5440"), Some("")), json!({ "from": "web", "protocol": "tcp", "ports": "5432-5440" }));
        assert_eq!(edited(&old, Some("10.20.0.0/24"), None, Some("icmp"), Some(""), None), json!({ "from": "10.20.0.0/24", "protocol": "icmp", "note": "the shop" }));
        assert_eq!(edited(&old, None, None, Some("any"), Some(""), None), json!({ "from": "web", "note": "the shop" }));
        // A rule that lets out stays one, and can be turned round.
        let out = json!({ "id": "r-2", "from": "any", "out": true, "protocol": "udp", "portsText": "53" });
        assert_eq!(edited(&out, None, None, None, None, Some("names")), json!({ "to": "any", "protocol": "udp", "ports": "53", "note": "names" }));
        assert_eq!(edited(&out, Some("web"), None, None, None, None), json!({ "from": "web", "protocol": "udp", "ports": "53" }));
        let range = json!({ "id": "r-3", "from": { "cidr": "10.0.0.0/8" } });
        assert_eq!(edited(&range, None, None, None, None, None), json!({ "from": "10.0.0.0/8" }));
    }
}
