//! `caimanos logs`

use clap::{Args, ValueEnum};
use serde_json::Value;

use crate::fail::{Done, Fail};
use crate::output::Format;
use crate::Run;

#[derive(Clone, Copy, ValueEnum)]
pub enum Least {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Args)]
pub struct Logs {
    /// The node whose log is read. Without it: the node that is asked, or the one that has the machine.
    #[arg(long, value_name = "NODE")]
    pub node: Option<String>,
    /// What the monitor of this machine said (id or name), on the node that runs it or ran it last.
    #[arg(long, value_name = "VM", conflicts_with = "kernel")]
    pub vm: Option<String>,
    /// What the node's kernel said: KVM, disks, the network.
    #[arg(long)]
    pub kernel: bool,
    /// How many lines, at most: the newest.
    #[arg(short = 'n', long, default_value_t = 100, value_name = "N")]
    pub lines: usize,
    /// Only this level and the ones above it.
    #[arg(long, value_enum, value_name = "LEVEL")]
    pub level: Option<Least>,
    /// Only lines with all these words.
    #[arg(long, value_name = "WORDS")]
    pub find: Option<String>,
    /// From this time on: 2026-12-26, 2026-12-26T10:00:00Z, or how long ago as 30m, 24h, 7d.
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,
    /// Keep showing new lines as they are said. Ctrl-C to stop.
    #[arg(short, long)]
    pub follow: bool,
}

/// A value as it goes in a query.
fn in_a_query(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn path_of(command: &Logs, vm: Option<&str>, after: Option<&str>) -> String {
    let service = if vm.is_some() { "vm" } else if command.kernel { "kernel" } else { "api" };
    let mut path = format!("/api/logs?service={service}&lines={}", command.lines);
    let level = command.level.map(|least| match least {
        Least::Debug => "debug",
        Least::Info => "info",
        Least::Warn => "warn",
        Least::Error => "error",
    });
    for (name, value) in [("node", command.node.as_deref()), ("vm", vm), ("level", level), ("find", command.find.as_deref()), ("since", command.since.as_deref()), ("after", after)] {
        if let Some(value) = value {
            path.push_str(&format!("&{name}={}", in_a_query(value)));
        }
    }
    path
}

/// A line as a person reads it: 2026-12-26 13:26:45 WARN  what was said
fn shown(line: &Value) -> String {
    let at = line["at"].as_str().and_then(|at| at.get(..19)).map(|at| at.replace('T', " ")).unwrap_or_else(|| " ".repeat(19));
    let level = line["level"].as_str().map(str::to_uppercase).unwrap_or_default();
    format!("{at} {level:<5} {}", line["text"].as_str().unwrap_or(""))
}

pub async fn run(run: &mut Run, command: Logs) -> Done {
    let vm = match &command.vm {
        Some(wanted) => Some(super::vm::find(run, wanted).await?["id"].as_str().unwrap_or_default().to_string()),
        None => None,
    };
    let answer = run.api.get(&path_of(&command, vm.as_deref(), None)).await?;
    let lines = answer["lines"].as_array().cloned().unwrap_or_default();
    if !command.follow {
        if run.out.format != Format::Table {
            run.out.whatever(&answer);
            return Ok(());
        }
        if lines.is_empty() {
            run.out.say(format!("Nothing to show: {} said nothing that was asked for.", answer["node"].as_str().unwrap_or("the node")));
        }
        for line in &lines {
            run.out.plain(shown(line));
        }
        return Ok(());
    }
    // Following: print as it comes, and ask again for what came after.
    for line in &lines {
        println!("{}", shown(line));
    }
    let mut cursor = answer["cursor"].as_str().map(str::to_string);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let Some(after) = cursor.clone() else {
            return Err(Fail::other("this log cannot be followed: the node gave no place to go on from"));
        };
        let answer = run.api.get(&path_of(&command, vm.as_deref(), Some(&after))).await?;
        for line in answer["lines"].as_array().into_iter().flatten() {
            println!("{}", shown(line));
        }
        cursor = answer["cursor"].as_str().map(str::to_string).or(cursor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn asked() -> Logs {
        Logs { node: None, vm: None, kernel: false, lines: 100, level: None, find: None, since: None, follow: false }
    }

    #[test]
    fn what_is_asked_goes_in_the_query() {
        assert_eq!(path_of(&asked(), None, None), "/api/logs?service=api&lines=100");
        let narrow = Logs { node: Some("nodo-2".into()), kernel: true, level: Some(Least::Warn), find: Some("kvm disk".into()), since: Some("1h".into()), ..asked() };
        assert_eq!(path_of(&narrow, None, None), "/api/logs?service=kernel&lines=100&node=nodo-2&level=warn&find=kvm%20disk&since=1h");
        assert_eq!(path_of(&asked(), Some("vm-1a2b"), Some("f120")), "/api/logs?service=vm&lines=100&vm=vm-1a2b&after=f120");
    }

    #[test]
    fn a_line_is_shown_to_the_second_with_its_level() {
        assert_eq!(shown(&json!({ "at": "2026-12-26T13:26:45.280590Z", "level": "warn", "text": "heartbeat failed" })), "2026-12-26 13:26:45 WARN  heartbeat failed");
        assert_eq!(shown(&json!({ "text": "said as it died" })), format!("{}       said as it died", " ".repeat(19)));
    }
}
