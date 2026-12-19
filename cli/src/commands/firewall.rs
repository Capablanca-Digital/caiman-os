//! `caimanos firewall …`: what may reach each machine.

use crate::Fail;
use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::fail::Done;
use crate::output::Column;
use crate::Run;

const GROUPS: &[Column] = &[("group", &["name"]), ("machines", &["machineNames"]), ("rules", &["ruleCount"]), ("description", &["description"])];
const RULES: &[Column] = &[("group", &["group"]), ("rule", &["id"]), ("from", &["fromText"]), ("protocol", &["protocol"]), ("ports", &["portsText"])];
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
}

#[derive(Subcommand)]
pub enum Rule {
    /// Let traffic into the machines of a group.
    Add {
        /// The group whose machines take it.
        group: String,
        /// Where from: a group, a range such as 10.20.0.0/24, an address, or any.
        #[arg(long, value_name = "FROM", default_value = "any")]
        from: String,
        /// tcp, udp or icmp. Without it: everything.
        #[arg(long, value_name = "PROTOCOL")]
        proto: Option<String>,
        /// 5432, 8000-8100, 80,443. With tcp or udp.
        #[arg(long, value_name = "PORTS")]
        ports: Option<String>,
    },
    /// Give a group all its rules at once, from a file, in place of the
    /// ones it has. One rule a line: FROM, then PROTOCOL, then PORTS, as
    /// in `10.20.0.0/24 tcp 5432` or `web udp 53,123` or `any icmp`.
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
        Firewall::Rule(Rule::Add { group, from, proto, ports }) => {
            let mut body = Map::new();
            body.insert("from".into(), json!(from));
            for (key, value) in [("protocol", proto), ("ports", ports)] {
                if let Some(value) = value {
                    body.insert(key.into(), json!(value));
                }
            }
            let made = run.api.post(&format!("/api/firewall/groups/{group}/rules"), Some(Value::Object(body))).await?;
            run.out.say(format!("Rule {} is added to the group {group}: its machines take {}.", made["id"].as_str().unwrap_or(""), made["says"].as_str().unwrap_or("it")));
            run.out.one(&made, &RULES[1..]);
        }
        Firewall::Rule(Rule::Set { group, file }) => {
            let text = if file == "-" { std::io::read_to_string(std::io::stdin()) } else { std::fs::read_to_string(&file) }.map_err(|e| Fail::usage(format!("{file} cannot be read: {e}")))?;
            let mut rules = Vec::new();
            for (n, line) in text.lines().enumerate() {
                let words: Vec<&str> = line.split_whitespace().collect();
                let rule = match words.as_slice() {
                    [] => continue,
                    [first, ..] if first.starts_with('#') => continue,
                    [from] => json!({ "from": from }),
                    [from, protocol] => json!({ "from": from, "protocol": protocol }),
                    [from, protocol, ports] => json!({ "from": from, "protocol": protocol, "ports": ports }),
                    _ => return Err(Fail::usage(format!("line {} of {file} has more than FROM PROTOCOL PORTS: {line}", n + 1))),
                };
                rules.push(rule);
            }
            let set = run.api.put(&format!("/api/firewall/groups/{group}/rules"), Some(json!({ "rules": rules }))).await?;
            run.out.say(format!("The group {group} has {} rules now, in place of the ones it had.", set["rules"].as_u64().unwrap_or(0)));
        }
        Firewall::Rule(Rule::Delete { group, id }) => {
            run.api.delete(&format!("/api/firewall/groups/{group}/rules/{id}")).await?;
            run.out.say(format!("Rule {id} of the group {group} is removed."));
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
