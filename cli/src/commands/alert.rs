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
        /// cpu, memory (nodes only), silent (a node that does not answer) or space (how full a store is).
        #[arg(long, value_parser = ["cpu", "memory", "silent", "space"])]
        measure: String,
        /// The mark, in percent. Not for silent.
        #[arg(long, value_name = "PERCENT")]
        above: Option<f64>,
        /// For how long: 10m, 90s. From 1 to 59 minutes; 10m if not said, 2m for silent. Not for space.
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
                if row["measure"] == json!("silent") {
                    row["above"] = json!("-");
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
                (None, "silent") => {}
                (Some(above), _) => { body.insert("above".into(), json!(above)); }
                (None, _) => return Err(Fail::usage("Say the mark: --above, in percent.")),
            }
            match (time, measure.as_str()) {
                (Some(_), "space") => return Err(Fail::usage("How full a store is is judged as it is read: there is no --for for space.")),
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
