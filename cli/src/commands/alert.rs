//! `caimanos alert`

use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const NOW: &[Column] = &[("level", &["level"]), ("on", &["name"]), ("what", &["says"]), ("now %", &["value"]), ("since", &["since"]), ("node", &["node"]), ("id", &["id"])];
const RULES: &[Column] = &[("id", &["id"]), ("on", &["on"]), ("measure", &["measure"]), ("above %", &["above"]), ("for", &["for"]), ("level", &["level"]), ("state", &["state"])];

#[derive(Subcommand)]
pub enum Alert {
    /// The alerts that hold now, the gravest first.
    List,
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
        /// What to watch: nodes, vms, node:NAME or vm:NAME.
        #[arg(long, value_name = "WHAT")]
        on: String,
        /// cpu or memory. Memory is for nodes only.
        #[arg(long, value_parser = ["cpu", "memory"])]
        measure: String,
        /// The mark, in percent.
        #[arg(long, value_name = "PERCENT")]
        above: f64,
        /// For how long the average must be above it: 10m, 90s. From 1 to 59 minutes.
        #[arg(long = "for", value_name = "TIME", default_value = "10m")]
        time: String,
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
        Alert::Rule(Rule::List) => {
            let answer = run.api.get("/api/alerts/rules").await?;
            let mut rows = answer["rules"].as_array().cloned().unwrap_or_default();
            for row in &mut rows {
                row["for"] = json!(time_words(row["forSecs"].as_i64().unwrap_or(0)));
                row["state"] = json!(if row["enabled"].as_bool() == Some(true) { "on" } else { "off" });
            }
            run.out.rows(&answer, &rows, RULES);
        }
        Alert::Rule(Rule::Add { on, measure, above, time, level }) => {
            let body = json!({ "on": on, "measure": measure, "above": above, "forSecs": seconds(&time)?, "level": level });
            let made = run.api.post("/api/alerts/rules", Some(body)).await?;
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
