//! `caimanos auth token …`: what a program comes in with.

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[
    ("name", &["name"]),
    ("role", &["role"]),
    ("state", &["shownState"]),
    ("expires", &["shownExpires"]),
    ("last used", &["lastUsed"]),
    ("made by", &["createdBy"]),
    ("begins", &["begins"]),
    ("tenant", &["tenant"]),
];

#[derive(Subcommand)]
pub enum Token {
    /// The tokens there are. Never the tokens themselves: nobody can read
    /// one back.
    #[command(visible_alias = "ls")]
    List,
    /// One token, by its name.
    Show { name: String },
    /// Make a token for a program. It is printed once, now, and cannot be
    /// read again: give it to the program (as CAIMANOS_TOKEN, or as
    /// "Authorization: Bearer …"). Whatever its role, a token never
    /// manages users, tokens or sign-in sources.
    Add {
        /// What the token is called: 2 to 32 lower-case letters, digits,
        /// '.', '-' and '_'. Say what uses it: backup, pipeline.
        name: String,
        /// What it may do: viewer looks, operator runs machines, admin
        /// also changes nodes, stores, networks and the cluster.
        #[arg(long, value_parser = ["viewer", "operator", "admin"])]
        role: String,
        /// How long it lasts: 90d, 12h, 30m, or never. Without it: 90d.
        #[arg(long, value_name = "HOW LONG")]
        expires: Option<String>,
    },
    /// Keep a token out without removing it: the program that has it is
    /// refused on every node.
    Disable { name: String },
    /// Let a disabled token in again.
    Enable { name: String },
    /// Remove a token. The program that has it is refused on every node,
    /// and the token cannot be brought back: make another.
    #[command(visible_alias = "rm")]
    Remove { name: String },
}

fn told(run: &mut Run, answer: &Value, said: String) {
    run.out.say(said);
    if run.out.format != Format::Table {
        run.out.whatever(answer);
    }
}

fn dressed(mut row: Value) -> Value {
    row["shownState"] = json!(if row["active"] != true { "disabled" } else if row["expired"] == true { "EXPIRED" } else { "active" });
    row["shownExpires"] = json!(row["expires"].as_str().map(str::to_string).unwrap_or_else(|| "NEVER".into()));
    row
}

pub async fn run(run: &mut Run, command: Token) -> Done {
    match command {
        Token::List => {
            let answer = run.api.get("/api/auth/tokens").await?;
            let rows: Vec<Value> = answer["tokens"].as_array().cloned().unwrap_or_default().into_iter().map(dressed).collect();
            run.out.rows(&answer, &rows, LIST);
            if run.out.format == Format::Table && rows.iter().any(|r| r["expires"].is_null()) {
                run.out.say("expires NEVER: that token is good until someone disables or removes it.".to_string());
            }
        }
        Token::Show { name } => {
            let answer = run.api.get("/api/auth/tokens").await?;
            let token = answer["tokens"]
                .as_array()
                .and_then(|all| all.iter().find(|t| t["name"] == name.as_str() || t["id"] == name.as_str()))
                .cloned()
                .ok_or_else(|| Fail::usage(format!("there is no token {name}; see: caimanos auth token list")))?;
            run.out.whatever(&token);
        }
        Token::Add { name, role, expires } => {
            let mut asked = json!({ "name": name, "role": role });
            if let Some(expires) = expires {
                asked["expires"] = json!(expires);
            }
            let answer = run.api.post("/api/auth/tokens", Some(asked)).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
                return Ok(());
            }
            let until = match answer["expires"].as_str() {
                Some(at) => format!("It lasts until {at}."),
                None => "It never expires: it is good until someone disables or removes it.".into(),
            };
            run.out.say(format!("The token {name} is made, as {role}. {until}\nThis is the only time it is shown; keep it where the program reads it and nowhere else:"));
            // With --quiet it is all that is printed: T=$(caimanos -q auth token add …)
            run.out.plain(answer["token"].as_str().unwrap_or_default());
        }
        Token::Disable { name } => {
            let answer = run.api.put(&format!("/api/auth/tokens/{name}"), Some(json!({ "active": false }))).await?;
            told(run, &answer, format!("The token {name} is disabled: the program that has it is refused on every node."));
        }
        Token::Enable { name } => {
            let answer = run.api.put(&format!("/api/auth/tokens/{name}"), Some(json!({ "active": true }))).await?;
            told(run, &answer, format!("The token {name} is enabled again."));
        }
        Token::Remove { name } => {
            let answer = run.api.delete(&format!("/api/auth/tokens/{name}")).await?;
            told(run, &answer, format!("The token {name} is removed: the program that has it is refused on every node."));
        }
    }
    Ok(())
}
