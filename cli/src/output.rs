//! Showing an answer: a table for people, JSON or YAML for programs, or
//! bare values for a shell script.

use clap::ValueEnum;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Format {
    /// A table, for reading.
    Table,
    /// The API's answer as JSON, complete.
    Json,
    /// The same as YAML.
    Yaml,
    /// Only the values of the columns named with -c, one line per row.
    Value,
}

/// A column: its heading, and the fields of the answer it may come from
/// (the first one present wins). A field is a path: `overlay.state`.
pub type Column = (&'static str, &'static [&'static str]);

pub struct Out {
    pub format: Format,
    /// The columns asked for with -c; empty means the usual ones.
    pub columns: Vec<String>,
    pub quiet: bool,
    pub text: String,
}

impl Out {
    pub fn new(format: Format, columns: Vec<String>, quiet: bool) -> Self {
        Self { format, columns, quiet, text: String::new() }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        self.text.push_str(text.as_ref());
        self.text.push('\n');
    }

    /// Something said to a person; a program asking for JSON is not told.
    pub fn say(&mut self, text: impl AsRef<str>) {
        if self.format == Format::Table && !self.quiet {
            self.line(text);
        }
    }

    /// Plain text that is itself the answer (a token, a log).
    pub fn plain(&mut self, text: impl AsRef<str>) {
        self.line(text);
    }

    /// A list of things. `raw` is what JSON and YAML show: the whole answer.
    pub fn rows(&mut self, raw: &Value, rows: &[Value], usual: &[Column]) {
        match self.format {
            Format::Json => self.line(serde_json::to_string_pretty(raw).unwrap_or_default()),
            Format::Yaml => self.text.push_str(&serde_yaml::to_string(raw).unwrap_or_default()),
            Format::Value => {
                for row in rows {
                    let values: Vec<String> = self.chosen(usual).iter().map(|(_, from)| cell(row, from)).collect();
                    self.line(values.join(" "));
                }
            }
            Format::Table => {
                let chosen = self.chosen(usual);
                if rows.is_empty() {
                    return self.say("Nothing to show.");
                }
                let mut table = comfy_table::Table::new();
                table.load_preset(comfy_table::presets::NOTHING);
                table.set_header(chosen.iter().map(|(title, _)| title.to_uppercase()));
                for row in rows {
                    table.add_row(chosen.iter().map(|(_, from)| cell(row, from)));
                }
                for line in table.to_string().lines() {
                    self.line(line.trim_end());
                }
            }
        }
    }

    /// One thing, field by field.
    pub fn one(&mut self, raw: &Value, usual: &[Column]) {
        match self.format {
            Format::Json => self.line(serde_json::to_string_pretty(raw).unwrap_or_default()),
            Format::Yaml => self.text.push_str(&serde_yaml::to_string(raw).unwrap_or_default()),
            Format::Value => {
                let values: Vec<String> = self.chosen(usual).iter().map(|(_, from)| cell(raw, from)).collect();
                self.line(values.join(" "));
            }
            Format::Table => {
                let chosen = self.chosen(usual);
                let width = chosen.iter().map(|(title, _)| title.chars().count()).max().unwrap_or(0);
                for (title, from) in &chosen {
                    self.line(format!("{title:<width$}  {}", cell(raw, from)));
                }
            }
        }
    }

    /// An answer with no usual columns: every field it has.
    pub fn whatever(&mut self, raw: &Value) {
        match self.format {
            Format::Json => self.line(serde_json::to_string_pretty(raw).unwrap_or_default()),
            Format::Yaml => self.text.push_str(&serde_yaml::to_string(raw).unwrap_or_default()),
            Format::Value => {
                let wanted = self.columns.clone();
                let values: Vec<String> = wanted.iter().map(|name| text_of(at(raw, name))).collect();
                self.line(values.join(" "));
            }
            Format::Table => {
                let mut flat = Vec::new();
                flatten("", raw, &mut flat);
                let width = flat.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
                for (key, value) in flat {
                    self.line(format!("{key:<width$}  {value}"));
                }
            }
        }
    }

    /// The usual columns, or the ones named with -c: by heading (any case)
    /// or, failing that, as a field of the answer.
    fn chosen(&self, usual: &[Column]) -> Vec<(String, Vec<String>)> {
        if self.columns.is_empty() {
            return usual.iter().map(|(t, f)| (t.to_string(), f.iter().map(|s| s.to_string()).collect())).collect();
        }
        self.columns
            .iter()
            .map(|name| match usual.iter().find(|(title, _)| title.eq_ignore_ascii_case(name)) {
                Some((title, from)) => (title.to_string(), from.iter().map(|s| s.to_string()).collect()),
                None => (name.clone(), vec![name.clone()]),
            })
            .collect()
    }
}

/// The field at a path such as `overlay.state`.
pub fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(value, |v, key| &v[key])
}

fn cell(row: &Value, from: &[impl AsRef<str>]) -> String {
    from.iter().map(|path| at(row, path.as_ref())).find(|v| !v.is_null()).map_or_else(|| "-".into(), text_of)
}

pub fn text_of(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(s) if s.is_empty() => "-".into(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => format!("{f:.1}"),
            _ => n.to_string(),
        },
        Value::Array(items) if items.is_empty() => "-".into(),
        Value::Array(items) => items.iter().map(text_of).collect::<Vec<_>>().join(", "),
        Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn flatten(prefix: &str, value: &Value, into: &mut Vec<(String, String)>) {
    match value {
        Value::Object(fields) => {
            for (key, inner) in fields {
                let name = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
                flatten(&name, inner, into);
            }
        }
        Value::Array(items) if items.iter().any(Value::is_object) => {
            for (i, inner) in items.iter().enumerate() {
                flatten(&format!("{prefix}[{i}]"), inner, into);
            }
        }
        other => into.push((prefix.to_string(), text_of(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const COLS: &[Column] = &[("id", &["id"]), ("name", &["name"]), ("memory", &["memMib", "mem_mib"]), ("net", &["overlay.state"])];

    fn shown(format: Format, columns: &[&str]) -> String {
        let mut out = Out::new(format, columns.iter().map(|s| s.to_string()).collect(), false);
        let rows = vec![json!({"id": "vm-1", "name": "web", "mem_mib": 1024, "overlay": {"state": "up"}}), json!({"id": "vm-2", "name": "db"})];
        out.rows(&json!(rows), &rows, COLS);
        out.text
    }

    #[test]
    fn a_table_has_headings_and_a_dash_where_nothing_is_known() {
        let text = shown(Format::Table, &[]);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].contains("ID") && lines[0].contains("MEMORY"));
        assert!(lines[1].contains("vm-1") && lines[1].contains("1024") && lines[1].contains("up"));
        assert!(lines[2].contains("vm-2") && lines[2].trim_end().ends_with('-'));
    }

    #[test]
    fn bare_values_are_one_line_a_row_for_a_script_to_read() {
        assert_eq!(shown(Format::Value, &["id"]), "vm-1\nvm-2\n");
        // By heading in any case, or by a field of the answer that is no usual column.
        assert_eq!(shown(Format::Value, &["NAME", "overlay.state"]), "web up\ndb -\n");
    }

    #[test]
    fn json_is_the_whole_answer_not_only_the_columns() {
        let back: Value = serde_json::from_str(&shown(Format::Json, &["id"])).unwrap();
        assert_eq!(back[0]["overlay"]["state"], "up");
    }

    #[test]
    fn an_answer_with_no_usual_columns_shows_every_field() {
        let mut out = Out::new(Format::Table, vec![], false);
        out.whatever(&json!({"clustered": true, "applied": {"take": 45}, "members": [{"id": 1}, {"id": 2}]}));
        let lines: Vec<&str> = out.text.lines().collect();
        assert_eq!(lines, ["applied.take   45", "clustered      yes", "members[0].id  1", "members[1].id  2"]);
    }
}
