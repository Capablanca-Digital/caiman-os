//! `caimanos audit`

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[("when", &["at"]), ("node", &["node"]), ("who", &["who"]), ("as", &["role"]), ("by", &["via"]), ("from", &["from"]), ("asked", &["asked"]), ("ended", &["ended"]), ("why", &["why"])];
const CHECKED: &[Column] = &[("node", &["node"]), ("holds", &["holds"]), ("lines", &["lines"]), ("files", &["files"]), ("first", &["first"]), ("last", &["last"]), ("where it breaks", &["where"])];
/// The fields of an entry, in the order a file written out has them.
const FIELDS: &[&str] = &["at", "node", "who", "role", "via", "from", "method", "path", "about", "status", "outcome", "why"];

#[derive(Args, Clone, Default)]
pub struct Narrow {
    /// Only what this user, or this token (token:NAME), asked.
    #[arg(long, value_name = "NAME")]
    pub who: Option<String>,
    /// From this time on: 2026-12-26, 2026-12-26T10:00:00Z, or how long ago as 30m, 24h, 7d.
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,
    /// Up to this time, written the same way.
    #[arg(long, value_name = "WHEN")]
    pub until: Option<String>,
    /// Only what ended this way.
    #[arg(long, value_enum, value_name = "HOW")]
    pub outcome: Option<Ended>,
    /// Only entries with all these words, anywhere in them.
    #[arg(long, value_name = "WORDS")]
    pub find: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Ended {
    /// It was done.
    Done,
    /// It was not let in: nobody known, or not theirs to ask.
    Refused,
    /// It was let in and did not end well.
    Failed,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
pub enum FileFormat {
    Csv,
    Json,
}

#[derive(Subcommand)]
pub enum Audit {
    /// Who asked for what on every node, and how it ended: every change, every sign-in, every refusal.
    List {
        #[command(flatten)]
        narrow: Narrow,
        /// How many, at most: the newest.
        #[arg(short = 'n', long, default_value_t = 50, value_name = "N")]
        limit: usize,
    },
    /// Every node walks its audit and says whether a line was changed or taken out of the middle.
    Verify,
    /// Write the audit out, to hand to someone: every entry asked for, oldest first.
    Export {
        #[command(flatten)]
        narrow: Narrow,
        /// What to write.
        #[arg(long, value_enum, default_value = "csv")]
        format: FileFormat,
        /// The file to write. Without it, it is printed.
        #[arg(long, value_name = "FILE")]
        out: Option<std::path::PathBuf>,
        /// How many, at most: the newest.
        #[arg(short = 'n', long, default_value_t = 100_000, value_name = "N")]
        limit: usize,
    },
}

/// A value as it goes in a query: everything but letters, digits and a few signs is escaped.
fn in_a_query(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn path_of(narrow: &Narrow, limit: usize) -> String {
    let mut path = format!("/api/audit?limit={limit}");
    let ended = narrow.outcome.map(|ended| match ended {
        Ended::Done => "done",
        Ended::Refused => "refused",
        Ended::Failed => "failed",
    });
    for (name, value) in [("who", narrow.who.as_deref()), ("since", narrow.since.as_deref()), ("until", narrow.until.as_deref()), ("outcome", ended), ("find", narrow.find.as_deref())] {
        if let Some(value) = value {
            path.push_str(&format!("&{name}={}", in_a_query(value)));
        }
    }
    path
}

/// To the second, which is what a person reads: 2026-12-07 14:29:01
fn short(at: &Value) -> Value {
    at.as_str().and_then(|at| at.get(..19)).map(|at| json!(at.replace('T', " "))).unwrap_or(Value::Null)
}

fn not_answering(run: &mut Run, answer: &Value, theirs: &str) {
    let missing: Vec<&str> = answer["missing"].as_array().map(|m| m.iter().filter_map(|n| n.as_str()).collect()).unwrap_or_default();
    if !missing.is_empty() {
        run.out.say(format!("NOT ANSWERING: {}. {theirs}", missing.join(", ")));
    }
}

/// A field as it goes in a CSV file. What begins like a formula is kept
/// from being read as one by a spreadsheet.
fn in_csv(value: &Value) -> String {
    let mut text = match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.starts_with(['=', '+', '-', '@']) {
        text.insert(0, '\'');
    }
    if text.contains([',', '"', '\n', '\r']) {
        text = format!("\"{}\"", text.replace('"', "\"\""));
    }
    text
}

fn as_csv(rows: &[Value]) -> String {
    let mut text = format!("{}\n", FIELDS.join(","));
    for row in rows {
        text.push_str(&FIELDS.iter().map(|field| in_csv(&row[*field])).collect::<Vec<_>>().join(","));
        text.push('\n');
    }
    text
}

pub async fn run(run: &mut Run, command: Audit) -> Done {
    match command {
        Audit::List { narrow, limit } => {
            let answer = run.api.get(&path_of(&narrow, limit)).await?;
            let mut rows = answer["entries"].as_array().cloned().unwrap_or_default();
            rows.reverse();
            if run.out.format == Format::Table {
                not_answering(run, &answer, "What was asked of them is not in this list.");
                for row in &mut rows {
                    row["at"] = short(&row["at"]);
                    let about = row["about"].as_str().map(|name| format!(" ({name})")).unwrap_or_default();
                    row["asked"] = json!(format!("{} {}{about}", row["method"].as_str().unwrap_or(""), row["path"].as_str().unwrap_or("")));
                    row["ended"] = json!(format!("{} {}", row["outcome"].as_str().unwrap_or(""), row["status"]));
                }
            }
            run.out.rows(&answer, &rows, LIST);
        }
        Audit::Verify => {
            let answer = run.api.get("/api/audit/verify").await?;
            let mut rows = answer["nodes"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                for row in &mut rows {
                    let broken = row["broken"].clone();
                    row["holds"] = json!(if broken.is_null() { "yes" } else { "NO" });
                    row["first"] = short(&row["first"]);
                    row["last"] = short(&row["last"]);
                    if !broken.is_null() {
                        row["where"] = json!(format!("{} line {}: {}", broken["file"].as_str().unwrap_or("?"), broken["line"], broken["why"].as_str().unwrap_or("")));
                    }
                }
            }
            run.out.rows(&answer, &rows, CHECKED);
            if run.out.format == Format::Table {
                not_answering(run, &answer, "Their audit was not walked.");
                let cut: Vec<&str> = rows.iter().filter(|n| n["broken"].is_null() && n["fromTheStart"] == false && n["lines"].as_u64().unwrap_or(0) > 0).filter_map(|n| n["node"].as_str()).collect();
                if !cut.is_empty() {
                    run.out.say(format!("On {} the oldest line kept is not the first ever written: older months were removed.", cut.join(", ")));
                }
                run.out.say("This shows a line changed or taken out of the middle. It does not show lines taken off the end, nor whole files removed.");
            }
            if answer["holds"] != true {
                return Err(Fail::other("the audit does not hold on every node"));
            }
        }
        Audit::Export { narrow, format, out, limit } => {
            let answer = run.api.get(&path_of(&narrow, limit)).await?;
            let mut rows = answer["entries"].as_array().cloned().unwrap_or_default();
            rows.reverse();
            let text = match format {
                FileFormat::Csv => as_csv(&rows),
                FileFormat::Json => format!("{}\n", serde_json::to_string_pretty(&rows).unwrap_or_default()),
            };
            let missing: Vec<&str> = answer["missing"].as_array().map(|m| m.iter().filter_map(|n| n.as_str()).collect()).unwrap_or_default();
            match out {
                Some(file) => {
                    std::fs::write(&file, text).map_err(|e| Fail::other(format!("{} could not be written: {e}", file.display())))?;
                    run.out.say(format!("Wrote {} entries to {}.", rows.len(), file.display()));
                    not_answering(run, &answer, "What was asked of them is not in the file.");
                }
                None => run.out.plain(text.trim_end()),
            }
            if !missing.is_empty() {
                return Err(Fail::other(format!("not every node answered ({}): the audit written out is not whole", missing.join(", "))));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_asked_goes_in_the_query_escaped() {
        let narrow = Narrow { who: Some("token:pipeline".into()), since: Some("2026-12-26T10:00:00+01:00".into()), find: Some("delete vm-1".into()), outcome: Some(Ended::Refused), until: None };
        assert_eq!(path_of(&narrow, 20), "/api/audit?limit=20&who=token%3Apipeline&since=2026-12-26T10%3A00%3A00%2B01%3A00&outcome=refused&find=delete%20vm-1");
        assert_eq!(path_of(&Narrow::default(), 50), "/api/audit?limit=50");
    }

    #[test]
    fn a_csv_keeps_each_entry_in_its_line_and_no_formula() {
        let rows = [json!({ "at": "2026-12-26T10:00:00Z", "node": "nodo-1", "who": "=cmd()", "method": "POST", "path": "/api/vms", "status": 409, "outcome": "failed", "why": "A machine called \"web\", already" })];
        let text = as_csv(&rows);
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("at,node,who,role,via,from,method,path,about,status,outcome,why"));
        assert_eq!(lines.next(), Some("2026-12-26T10:00:00Z,nodo-1,'=cmd(),,,,POST,/api/vms,,409,failed,\"A machine called \"\"web\"\", already\""));
        assert_eq!(lines.next(), None);
    }
}
