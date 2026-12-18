//! `caimanos auth …` and `caimanos config …`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{self, Done, Fail};
use crate::output::Format;
use crate::settings::Profile;
use crate::Run;

#[derive(Subcommand)]
pub enum Auth {
    /// Log in and keep the token for the next commands.
    Login {
        #[arg(short, long, default_value = "admin")]
        username: String,
        /// Read the password from standard input instead of asking for it.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Forget the saved token.
    Logout,
    /// Who the saved token says you are.
    Whoami,
    /// Alone: print the saved token of your own session (it lasts a day).
    /// With add, list, show, disable, enable or remove: the long-lived
    /// tokens an administrator makes for programs.
    Token {
        #[command(subcommand)]
        command: Option<super::token::Token>,
    },
    /// Change your own password: the administrator's if you are the
    /// administrator, your user's if you are a user. A user is asked for
    /// the current one; with --password-stdin it is the first line and the
    /// new one the second. Another user's is changed with: caimanos user passwd
    Passwd {
        /// Read the passwords from standard input instead of asking for them.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Where a password is checked besides the users Caimanos keeps
    /// itself: an LDAP directory, whose groups are given roles here.
    Source {
        #[command(subcommand)]
        command: super::source::Source,
    },
}

#[derive(Subcommand)]
pub enum Config {
    /// The saved profiles.
    #[command(visible_alias = "ls")]
    List,
    /// Save which API a profile talks to.
    Set {
        /// The API's address: http://10.0.0.250:8765
        #[arg(value_name = "URL")]
        url: String,
        /// The profile to save it in. Without it: the one in use.
        #[arg(long = "name", value_name = "NAME")]
        name: Option<String>,
    },
    /// Make a profile the one in use.
    Use { name: String },
    /// Forget a profile and its token.
    #[command(visible_alias = "rm")]
    Delete { name: String },
    /// Where the profiles are kept.
    Path,
}

/// A secret typed at the terminal without showing it, or read from
/// standard input when that is no terminal.
pub fn secret(prompt: &str, from_stdin: bool) -> Done<String> {
    use std::io::{BufRead, IsTerminal, Write};
    let terminal = std::io::stdin().is_terminal();
    if from_stdin || !terminal {
        if !from_stdin {
            return Err(Fail::usage("there is no terminal to ask at: give the password on standard input with --password-stdin"));
        }
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        return Ok(line.trim_end_matches(['\n', '\r']).to_string());
    }
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    let hidden = std::process::Command::new("stty").arg("-echo").status().is_ok_and(|s| s.success());
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if hidden {
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
    }
    read?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

pub async fn run(run: &mut Run, command: Auth) -> Done {
    match command {
        Auth::Login { username, password_stdin } => {
            let password = secret(&format!("Password for {username} at {}: ", run.api.base), password_stdin)?;
            let answer = run.api.log_in(&username, &password).await?;
            let token = answer["token"].as_str().ok_or_else(|| Fail::other("the API gave no token"))?;
            let role = answer["role"].as_str().unwrap_or("?").to_string();
            let profile = Profile {
                api: Some(run.api.base.clone()),
                token: Some(token.to_string()),
                username: Some(username.clone()),
                role: Some(role.clone()),
                expires: answer["expires"].as_str().map(str::to_string),
            };
            run.settings.profiles.insert(run.profile.clone(), profile);
            if run.settings.current.is_none() {
                run.settings.current = Some(run.profile.clone());
            }
            run.settings.save()?;
            run.out.say(format!("Logged in to {} as {username} ({role}). Saved in the profile \"{}\".", run.api.base, run.profile));
            match role.as_str() {
                "admin" => {}
                "operator" => run.out.say("An operator runs machines and their disks. Nodes, stores, networks and users are the administrator's."),
                _ => run.out.say("This account is read-only: it can look, not change."),
            }
            if run.out.format != Format::Table {
                run.out.whatever(&json!({ "api": run.api.base, "username": username, "role": role, "expires": answer["expires"], "profile": run.profile }));
            }
        }
        Auth::Logout => {
            let mut profile = run.settings.profile(&run.profile);
            let had = profile.token.take().is_some();
            (profile.username, profile.role, profile.expires) = (None, None, None);
            run.settings.profiles.insert(run.profile.clone(), profile);
            run.settings.save()?;
            run.out.say(if had { format!("The token of the profile \"{}\" is forgotten.", run.profile) } else { "There was no saved token.".into() });
        }
        Auth::Whoami => {
            let profile = run.settings.profile(&run.profile);
            if profile.token.is_none() {
                return Err(Fail::new(fail::REFUSED, format!("the profile \"{}\" has no saved token (log in with: caimanos auth login)", run.profile)));
            }
            run.out.whatever(&json!({ "profile": run.profile, "api": profile.api, "username": profile.username, "role": profile.role, "expires": profile.expires }));
        }
        Auth::Source { command } => return super::source::run(run, command).await,
        Auth::Token { command: Some(command) } => return super::token::run(run, command).await,
        Auth::Token { command: None } => {
            let profile = run.settings.profile(&run.profile);
            let token = profile.token.ok_or_else(|| Fail::new(fail::REFUSED, format!("the profile \"{}\" has no saved token (log in with: caimanos auth login)", run.profile)))?;
            run.out.plain(token);
        }
        Auth::Passwd { password_stdin } => {
            let me = run.api.get("/api/auth/me").await?;
            let name = me["username"].as_str().unwrap_or("admin").to_string();
            let answer = if me["builtIn"].as_bool().unwrap_or(true) {
                let new = super::user::new_password("New administrator password (12 characters or more): ", password_stdin)?;
                let answer = run.api.put("/api/auth/admin-password", Some(json!({ "password": new }))).await?;
                run.out.say(format!("The administrator password is changed {}.", answer["holds"].as_str().unwrap_or("")));
                answer
            } else {
                let current = secret(&format!("Current password of {name}: "), password_stdin)?;
                let new = super::user::new_password("New password (12 characters or more): ", password_stdin)?;
                let answer = run.api.put("/api/auth/password", Some(json!({ "current": current, "password": new }))).await?;
                run.out.say(format!("The password of {name} is changed."));
                answer
            };
            // What was open with the old password is over, this too. The
            // API gives a session to go on with: kept where the old one was.
            let mut profile = run.settings.profile(&run.profile);
            if let (Some(token), true) = (answer["token"].as_str(), profile.token.is_some()) {
                profile.token = Some(token.to_string());
                profile.expires = answer["expires"].as_str().map(str::to_string);
                run.settings.profiles.insert(run.profile.clone(), profile);
                run.settings.save()?;
            }
            if run.out.format != Format::Table {
                let mut shown = answer.clone();
                // The token is kept, not shown.
                if let Some(fields) = shown.as_object_mut() {
                    fields.remove("token");
                }
                run.out.whatever(&shown);
            }
        }
    }
    Ok(())
}

pub async fn config(run: &mut Run, command: Config) -> Done {
    match command {
        Config::List => {
            let current = run.settings.name_of(None);
            let rows: Vec<Value> = run
                .settings
                .profiles
                .iter()
                .map(|(name, p)| json!({ "name": name, "inUse": *name == current, "api": p.api, "username": p.username, "role": p.role, "expires": p.expires, "loggedIn": p.token.is_some() }))
                .collect();
            if rows.is_empty() {
                run.out.say(format!("No profiles are saved. Commands talk to this node ({}).", crate::settings::LOCAL_API));
            }
            run.out.rows(&json!(rows), &rows, &[("name", &["name"]), ("in use", &["inUse"]), ("api", &["api"]), ("user", &["username"]), ("role", &["role"]), ("logged in", &["loggedIn"]), ("expires", &["expires"])]);
        }
        Config::Set { url, name } => {
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(Fail::usage(format!("\"{url}\" is not an address of the API: it starts with http:// or https://")));
            }
            let name = name.unwrap_or_else(|| run.profile.clone());
            let mut profile = run.settings.profile(&name);
            let url = url.trim_end_matches('/').to_string();
            if profile.api.as_deref() != Some(&url) {
                // Another API: the token of the old one is not for it.
                profile = Profile { api: Some(url.clone()), ..Profile::default() };
            }
            run.settings.profiles.insert(name.clone(), profile);
            if run.settings.current.is_none() {
                run.settings.current = Some(name.clone());
            }
            run.settings.save()?;
            run.out.say(format!("The profile \"{name}\" talks to {url}."));
        }
        Config::Use { name } => {
            if !run.settings.profiles.contains_key(&name) {
                return Err(Fail::new(fail::NOT_FOUND, format!("there is no profile \"{name}\" (see: caimanos config list)")));
            }
            run.settings.current = Some(name.clone());
            run.settings.save()?;
            run.out.say(format!("Using the profile \"{name}\"."));
        }
        Config::Delete { name } => {
            if run.settings.profiles.remove(&name).is_none() {
                return Err(Fail::new(fail::NOT_FOUND, format!("there is no profile \"{name}\"")));
            }
            if run.settings.current.as_deref() == Some(&name) {
                run.settings.current = None;
            }
            run.settings.save()?;
            run.out.say(format!("The profile \"{name}\" is forgotten."));
        }
        Config::Path => run.out.plain(crate::settings::file().display().to_string()),
    }
    Ok(())
}
