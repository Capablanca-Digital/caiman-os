//! `caimanos user …`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[("name", &["name"]), ("role", &["role"]), ("active", &["active"]), ("source", &["shownSource"]), ("last login", &["lastLogin"]), ("created", &["created"]), ("tenant", &["tenant"])];

#[derive(Subcommand)]
pub enum User {
    /// Every user, and the administrator the node was set up with.
    #[command(visible_alias = "ls")]
    List,
    /// Add a user. The password is asked for, or read from standard input.
    Add {
        /// 2 to 32 lower-case letters, digits, '.', '-' and '_'.
        name: String,
        /// admin changes anything; operator runs machines and their disks;
        /// viewer looks.
        #[arg(long, value_parser = ["admin", "operator", "viewer"])]
        role: String,
        /// Read the password from standard input instead of asking for it.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Give a user another role. What they have open ends.
    Role {
        name: String,
        #[arg(value_parser = ["admin", "operator", "viewer"])]
        role: String,
    },
    /// Keep a user from signing in, without removing it. What they have
    /// open ends.
    Disable { name: String },
    /// Let a disabled user sign in again.
    Enable { name: String },
    /// Give a user a new password, without knowing the old one. What they
    /// have open ends. Your own is changed with: caimanos auth passwd
    Passwd {
        name: String,
        /// Read the password from standard input instead of asking for it.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Remove a user.
    #[command(visible_alias = "rm")]
    Remove { name: String },
}

/// A new password, typed twice at a terminal or read once from standard input.
pub fn new_password(prompt: &str, from_stdin: bool) -> Done<String> {
    let new = super::auth::secret(prompt, from_stdin)?;
    if !from_stdin {
        let again = super::auth::secret("Once more: ", false)?;
        if again != new {
            return Err(Fail::usage("the two do not match; nothing was changed"));
        }
    }
    Ok(new)
}

fn told(run: &mut Run, answer: &Value, said: String) {
    run.out.say(said);
    if run.out.format != Format::Table {
        run.out.whatever(answer);
    }
}

pub async fn run(run: &mut Run, command: User) -> Done {
    match command {
        User::List => {
            let answer = run.api.get("/api/users").await?;
            let mut rows = answer["users"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                // To the second, which is what a person reads.
                for row in &mut rows {
                    // Where the password is checked: here, or in a directory.
                    let through = match (row["source"].as_str(), row["left"].as_str()) {
                        (Some(source), Some(_)) => format!("{source} (no longer let in)"),
                        (Some(source), None) => source.to_string(),
                        (None, _) if row["builtIn"] == true => "local (built in)".into(),
                        (None, _) => "local".into(),
                    };
                    row["shownSource"] = json!(through);
                    for field in ["lastLogin", "created"] {
                        if let Some(short) = row[field].as_str().and_then(|at| at.get(..19)).map(|at| at.replace('T', " ")) {
                            row[field] = json!(short);
                        }
                    }
                }
            }
            run.out.rows(&answer, &rows, LIST);
        }
        User::Add { name, role, password_stdin } => {
            let password = new_password(&format!("Password for {name} (12 characters or more): "), password_stdin)?;
            let answer = run.api.post("/api/users", Some(json!({ "name": name, "role": role, "password": password }))).await?;
            told(run, &answer, format!("The user {name} is added as {role}."));
        }
        User::Role { name, role } => {
            let answer = run.api.put(&format!("/api/users/{name}"), Some(json!({ "role": role }))).await?;
            told(run, &answer, format!("The user {name} is now {role}."));
        }
        User::Disable { name } => {
            let answer = run.api.put(&format!("/api/users/{name}"), Some(json!({ "active": false }))).await?;
            told(run, &answer, format!("The user {name} is disabled: it cannot sign in, and what it had open is over."));
        }
        User::Enable { name } => {
            let answer = run.api.put(&format!("/api/users/{name}"), Some(json!({ "active": true }))).await?;
            told(run, &answer, format!("The user {name} can sign in again."));
        }
        User::Passwd { name, password_stdin } => {
            let password = new_password(&format!("New password for {name} (12 characters or more): "), password_stdin)?;
            let answer = run.api.put(&format!("/api/users/{name}/password"), Some(json!({ "password": password }))).await?;
            told(run, &answer, format!("The user {name} has a new password."));
        }
        User::Remove { name } => {
            let answer = run.api.delete(&format!("/api/users/{name}")).await?;
            told(run, &answer, format!("The user {name} is removed."));
        }
    }
    Ok(())
}
