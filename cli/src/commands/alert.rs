//! `caimanos alert`

use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const NOW: &[Column] = &[("level", &["level"]), ("on", &["name"]), ("what", &["says"]), ("now", &["now"]), ("since", &["since"]), ("node", &["node"]), ("seen by", &["seenBy"]), ("id", &["id"])];
const RULES: &[Column] = &[("id", &["id"]), ("on", &["on"]), ("measure", &["measure"]), ("above %", &["above"]), ("for", &["for"]), ("level", &["level"]), ("state", &["state"])];

#[derive(Subcommand)]
pub enum Alert {
    /// The alerts that hold now, the gravest first.
    List,
    /// Mark an alert as seen: it holds all the same, and no longer counts as waiting.
    Seen {
        /// The alert, as `alert list` gives it: node-cpu/nodo-2.
        id: String,
    },
    /// Take the seen mark off an alert.
    Unseen { id: String },
    /// The rules that raise them.
    #[command(subcommand)]
    Rule(Rule),
    /// Telling about alerts outside the console: a POST of JSON to an address of yours.
    #[command(subcommand)]
    Notice(Notice),
}

#[derive(Subcommand)]
pub enum Notice {
    /// Where alerts are told, and how the last notice went. The address itself is never shown again.
    Show,
    /// Say where to tell: each alert raised and each one over is posted there as JSON.
    Set {
        /// An http:// or https:// address: a Slack or Teams webhook, a pager, a script of yours.
        url: String,
        /// One header to send with each notice: "Authorization: Bearer abc". Empty takes it away.
        #[arg(long, value_name = "NAME: VALUE")]
        header: Option<String>,
    },
    /// Tell again, after `off`.
    On,
    /// Stop telling, and keep the address.
    Off,
    /// Send one notice that says it is a test, now, from the node you ask.
    Test,
    /// Forget the address.
    #[command(alias = "delete")]
    Remove,
}

#[derive(Subcommand)]
pub enum Rule {
    /// Every rule, those that come with Caimanos first.
    List,
    /// Add a rule: the average over a time, against a mark.
    Add {
        /// What to watch: nodes, vms, stores, node:NAME, vm:NAME or store:NAME.
        #[arg(long, value_name = "WHAT")]
        on: String,
        /// cpu, memory (nodes only), silent (a node that does not answer), network (a node that a network
        /// of the site does not reach), space (how full a store is) or
        /// backup (a machine that a plan of backups covers, without a backup for more than --above days), or
        /// backup-away (the same, for the second store of a plan that has one), clock (a node whose clock is
        /// more than --above seconds from the leader's), unsynced (a node whose system says its clock is
        /// not kept by the network, NTP) or given (a node whose machines were given more memory than the
        /// cluster's limit allows).
        #[arg(long, value_parser = ["cpu", "memory", "silent", "network", "given", "clock", "unsynced", "space", "backup", "backup-away"])]
        measure: String,
        /// The mark, in percent; in days for backup; in seconds for clock. Not for silent, network or unsynced.
        #[arg(long, value_name = "PERCENT")]
        above: Option<f64>,
        /// For how long: 10m, 90s. From 1 to 59 minutes; 10m if not said, 2m for silent and clock, 3m for network. Not for space or backup.
        #[arg(long = "for", value_name = "TIME")]
        time: Option<String>,
        #[arg(long, value_parser = ["warn", "error"], default_value = "warn")]
        level: String,
    },
    /// Change a rule's mark, time or level.
    Edit {
        id: String,
        #[arg(long, value_name = "PERCENT")]
        above: Option<f64>,
        #[arg(long = "for", value_name = "TIME")]
        time: Option<String>,
        #[arg(long, value_parser = ["warn", "error"])]
        level: Option<String>,
    },
    /// Switch a rule on.
    Enable { id: String },
    /// Switch a rule off: the alerts it raised go with it.
    Disable { id: String },
    /// Remove a rule of your own. One that comes with Caimanos can only be switched off.
    #[command(alias = "remove")]
    Delete { id: String },
}

/// `10m`, `90s` or a bare number of seconds.
pub fn seconds(text: &str) -> Result<i64, Fail> {
    let t = text.trim();
    let (digits, times) = match t.strip_suffix('m') {
        Some(d) => (d, 60),
        None => (t.strip_suffix('s').unwrap_or(t), 1),
    };
    digits.parse::<i64>().ok().filter(|n| *n > 0).map(|n| n * times).ok_or_else(|| Fail::usage(format!("\"{text}\" is not a time: say 10m or 90s.")))
}

fn time_words(secs: i64) -> String {
    if secs % 60 == 0 { format!("{} min", secs / 60) } else { format!("{secs} s") }
}

fn level_words(rule: &Value) -> &str {
    rule["level"].as_str().unwrap_or("warn")
}

/// "Alerts are told to https://hooks.example.com, with the header X-Key."
fn told_words(answer: &Value) -> String {
    if answer["set"].as_bool() != Some(true) {
        return "Alerts are told nowhere: `caimanos alert notice set URL` says where.".into();
    }
    let to = answer["to"].as_str().unwrap_or("an address");
    let with = answer["header"].as_str().map(|name| format!(", with the header {name}")).unwrap_or_default();
    if answer["enabled"].as_bool() == Some(false) {
        format!("Telling alerts to {to} is switched off{with}: `caimanos alert notice on` tells again.")
    } else {
        format!("Alerts are told to {to}{with}.")
    }
}

pub async fn run(run: &mut Run, command: Alert) -> Done {
    match command {
        Alert::List => {
            let answer = run.api.get("/api/alerts").await?;
            let mut rows = answer["alerts"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                for row in &mut rows {
                    if let Some(since) = row["since"].as_i64() {
                        row["since"] = json!(super::usage::when(since));
                    }
                    row["now"] = match (row["measure"].as_str(), row["value"].as_f64()) {
                        (Some("silent"), _) => json!("silent"),
                        (Some("network"), _) => json!("not reached"),
                        (Some("given"), Some(value)) => json!(format!("{value:.0} % of its limit")),
                        (Some("unsynced"), _) => json!("not kept"),
                        (Some("clock"), Some(value)) => json!(format!("{value:.1} s")),
                        (Some("backup" | "backup-away"), Some(value)) => json!(format!("{value:.1} days")),
                        (_, Some(value)) => json!(format!("{value:.1} %")),
                        _ => json!("-"),
                    };
                }
                if rows.is_empty() {
                    run.out.say(format!("No alert holds now. {} of {} rules are on.", answer["rulesOn"].as_u64().unwrap_or(0), answer["rules"].as_u64().unwrap_or(0)));
                    return Ok(());
                }
                if answer["unwritten"].as_u64().unwrap_or(0) > 0 {
                    run.out.say("This node holds changes it has not been able to write to the cluster's record yet: the other nodes may show something else.");
                }
            }
            run.out.rows(&answer, &rows, NOW);
        }
        Alert::Seen { id } => {
            let now = run.api.post("/api/alerts/seen", Some(json!({ "id": id, "seen": true }))).await?;
            run.out.say(format!("Alert {id} is marked as seen by {}. It holds until what raised it is over.", now["seenBy"].as_str().unwrap_or("you")));
        }
        Alert::Unseen { id } => {
            run.api.post("/api/alerts/seen", Some(json!({ "id": id, "seen": false }))).await?;
            run.out.say(format!("Alert {id} is no longer marked as seen."));
        }
        Alert::Rule(Rule::List) => {
            let answer = run.api.get("/api/alerts/rules").await?;
            let mut rows = answer["rules"].as_array().cloned().unwrap_or_default();
            for row in &mut rows {
                row["for"] = match row["forSecs"].as_i64().unwrap_or(0) {
                    0 => json!("-"),
                    secs => json!(time_words(secs)),
                };
                if row["measure"] == json!("silent") || row["measure"] == json!("network") || row["measure"] == json!("given") || row["measure"] == json!("unsynced") {
                    row["above"] = json!("-");
                }
                if row["measure"] == json!("clock") {
                    row["above"] = json!(format!("{} s", row["above"].as_f64().unwrap_or(0.0)));
                }
                if row["measure"] == json!("backup") || row["measure"] == json!("backup-away") {
                    row["above"] = json!(format!("{} days", row["above"].as_f64().unwrap_or(0.0)));
                }
                row["state"] = json!(if row["enabled"].as_bool() == Some(true) { "on" } else { "off" });
            }
            run.out.rows(&answer, &rows, RULES);
        }
        Alert::Rule(Rule::Add { on, measure, above, time, level }) => {
            let mut body = Map::new();
            body.insert("on".into(), json!(on));
            body.insert("measure".into(), json!(measure));
            body.insert("level".into(), json!(level));
            match (above, measure.as_str()) {
                (Some(_), "silent") => return Err(Fail::usage("A node is silent or it is not: there is no --above for silent.")),
                (Some(_), "given") => return Err(Fail::usage("The mark of given is the cluster's limit itself (caimanos drs set --memory-pct): there is no --above for given.")),
                (None, "silent" | "network" | "unsynced" | "given") => {}
                (Some(_), "unsynced") => return Err(Fail::usage("A clock is kept by the network or it is not: there is no --above for unsynced.")),
                (None, "clock") => return Err(Fail::usage("Say the mark: --above, in seconds from the leader's clock.")),
                (Some(_), "network") => return Err(Fail::usage("A network reaches a node or it does not: there is no --above for network.")),
                (Some(above), _) => { body.insert("above".into(), json!(above)); }
                (None, "backup" | "backup-away") => return Err(Fail::usage("Say the mark: --above, in days without a backup.")),
                (None, _) => return Err(Fail::usage("Say the mark: --above, in percent.")),
            }
            match (time, measure.as_str()) {
                (Some(_), "given") => return Err(Fail::usage("What a node's machines were given is judged as it is read: there is no --for for given.")),
                (Some(_), "space") => return Err(Fail::usage("How full a store is is judged as it is read: there is no --for for space.")),
                (Some(_), "backup" | "backup-away") => return Err(Fail::usage("The mark of a rule on backups is already a time, in days: there is no --for for backup.")),
                (Some(time), _) => { body.insert("forSecs".into(), json!(seconds(&time)?)); }
                (None, _) => {}
            }
            let made = run.api.post("/api/alerts/rules", Some(Value::Object(body))).await?;
            run.out.say(format!("Rule {} is added: {}, level {}.", made["id"].as_str().unwrap_or(""), made["says"].as_str().unwrap_or(""), level_words(&made)));
        }
        Alert::Rule(Rule::Edit { id, above, time, level }) => {
            let mut body = Map::new();
            if let Some(above) = above { body.insert("above".into(), json!(above)); }
            if let Some(time) = time { body.insert("forSecs".into(), json!(seconds(&time)?)); }
            if let Some(level) = level { body.insert("level".into(), json!(level)); }
            if body.is_empty() {
                return Err(Fail::usage("Say what to change: --above, --for or --level."));
            }
            let now = run.api.put(&format!("/api/alerts/rules/{id}"), Some(Value::Object(body))).await?;
            run.out.say(format!("Rule {id} is changed: {}, level {}.", now["says"].as_str().unwrap_or(""), level_words(&now)));
        }
        Alert::Rule(Rule::Enable { id }) => {
            let now = run.api.put(&format!("/api/alerts/rules/{id}"), Some(json!({ "enabled": true }))).await?;
            run.out.say(format!("Rule {id} is on: {}.", now["says"].as_str().unwrap_or("")));
        }
        Alert::Rule(Rule::Disable { id }) => {
            run.api.put(&format!("/api/alerts/rules/{id}"), Some(json!({ "enabled": false }))).await?;
            run.out.say(format!("Rule {id} is off. The alerts it raised go within a minute."));
        }
        Alert::Rule(Rule::Delete { id }) => {
            run.api.delete(&format!("/api/alerts/rules/{id}")).await?;
            run.out.say(format!("Rule {id} is removed. The alerts it raised go within a minute."));
        }
        Alert::Notice(Notice::Show) => {
            let answer = run.api.get("/api/alerts/notice").await?;
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
                return Ok(());
            }
            run.out.say(told_words(&answer));
            let last = &answer["last"];
            if let Some(at) = last["at"].as_i64() {
                let what = format!("{}, {}", last["alert"].as_str().unwrap_or("an alert"), last["state"].as_str().unwrap_or("told"));
                run.out.say(match last["why"].as_str() {
                    Some(why) => format!("The last notice ({what}) at {} did not go: {why}.", super::usage::when(at)),
                    None => format!("The last notice ({what}) at {} went.", super::usage::when(at)),
                });
            }
        }
        Alert::Notice(Notice::Set { url, header }) => {
            let mut body = Map::new();
            body.insert("url".into(), json!(url));
            body.insert("enabled".into(), json!(true));
            if let Some(header) = header { body.insert("header".into(), json!(header)); }
            let now = run.api.put("/api/alerts/notice", Some(Value::Object(body))).await?;
            run.out.say(format!("{} Try it with `caimanos alert notice test`.", told_words(&now)));
        }
        Alert::Notice(Notice::On) => {
            let now = run.api.put("/api/alerts/notice", Some(json!({ "enabled": true }))).await?;
            run.out.say(told_words(&now));
        }
        Alert::Notice(Notice::Off) => {
            let now = run.api.put("/api/alerts/notice", Some(json!({ "enabled": false }))).await?;
            run.out.say(told_words(&now));
        }
        Alert::Notice(Notice::Test) => {
            let went = run.api.post("/api/alerts/notice/test", None).await?;
            run.out.say(format!("The test went from {} to {}, which answered {}.", went["from"].as_str().unwrap_or("this node"), went["to"].as_str().unwrap_or("the address"), went["answered"].as_u64().unwrap_or(0)));
        }
        Alert::Notice(Notice::Remove) => {
            run.api.delete("/api/alerts/notice").await?;
            run.out.say("Alerts are told nowhere now. They stay in `caimanos alert list` and in Havana.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::seconds;

    #[test]
    fn a_time_is_minutes_or_seconds() {
        assert_eq!(seconds("10m").ok(), Some(600));
        assert_eq!(seconds("90s").ok(), Some(90));
        assert_eq!(seconds("120").ok(), Some(120));
        assert!(seconds("soon").is_err() && seconds("0m").is_err() && seconds("-5m").is_err());
    }
}
