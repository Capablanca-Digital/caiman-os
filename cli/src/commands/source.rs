//! `caimanos auth source …`: where a password is checked besides the
//! users Caimanos keeps itself.

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[
    ("order", &["order"]),
    ("name", &["name"]),
    ("kind", &["kind"]),
    ("active", &["active"]),
    ("servers", &["shownServers"]),
    ("encrypted", &["shownEncrypted"]),
    ("roles", &["shownRoles"]),
    ("users", &["users"]),
];

#[derive(Subcommand)]
pub enum Source {
    /// The sources, in the order they are asked.
    #[command(visible_alias = "ls")]
    List,
    /// One source, with everything that was said of it. The password of
    /// the account that looks people up is never shown.
    Show { name: String },
    /// Add an LDAP directory. Whoever it knows can sign in once one of
    /// their groups is given a role with: caimanos auth source map
    AddLdap {
        /// What the source is called here: 2 to 32 lower-case letters,
        /// digits, '.', '-' and '_'.
        name: String,
        /// ldaps://host[:port], or ldap://host[:port] with --start-tls.
        /// More than one: tried in turn.
        #[arg(long = "server", required = true, value_name = "URL")]
        servers: Vec<String>,
        /// The entry people are looked for under: ou=people,dc=example,dc=org
        #[arg(long, value_name = "DN")]
        base: String,
        /// The attribute that holds what someone types as their name.
        #[arg(long, default_value = "uid", value_name = "ATTRIBUTE")]
        name_attr: String,
        /// The account people are looked up with: one that can only read.
        /// Its password is asked for. Without it: looked up without one.
        #[arg(long, value_name = "DN")]
        bind_dn: Option<String>,
        /// Read that account's password from standard input instead of
        /// asking for it.
        #[arg(long, requires = "bind_dn")]
        bind_password_stdin: bool,
        /// Over ldap://: encrypt before anything is sent.
        #[arg(long, conflicts_with = "passwords_in_the_clear")]
        start_tls: bool,
        /// Over ldap://: send everything as it is. The password of whoever
        /// signs in crosses the network readable by anyone on the way.
        #[arg(long)]
        passwords_in_the_clear: bool,
        /// A file with the certificate, in PEM, of the authority that
        /// signs the servers'. Without it: the authorities the node
        /// already trusts.
        #[arg(long, value_name = "FILE")]
        ca: Option<String>,
        /// How someone's groups are found: memberof reads them from the
        /// person; search looks for the groups that name the person.
        #[arg(long, default_value = "memberof", value_parser = ["memberof", "search"])]
        groups_by: String,
        /// With memberof: the attribute of the person that holds them.
        #[arg(long, default_value = "memberOf", value_name = "ATTRIBUTE")]
        group_attr: String,
        /// With search: the entry groups are looked for under. Without
        /// it: the same as people.
        #[arg(long, value_name = "DN")]
        group_base: Option<String>,
        /// Its place among the sources; the lowest is asked first.
        /// Without it: after the ones there are.
        #[arg(long)]
        order: Option<u32>,
    },
    /// Add an Active Directory domain. People sign in with their logon
    /// name, alone or as name@example.org or EXAMPLE\name, and a group
    /// counts for whoever is in it directly or through another group.
    AddAd {
        /// What the source is called here: 2 to 32 lower-case letters,
        /// digits, '.', '-' and '_'.
        name: String,
        /// The domain: example.org
        #[arg(long)]
        domain: String,
        /// A domain controller: ldaps://dc1.example.org, or
        /// ldap://dc1.example.org with --start-tls. More than one: tried
        /// in turn.
        #[arg(long = "server", required = true, value_name = "URL")]
        servers: Vec<String>,
        /// The account people are looked up with, one that can only read:
        /// reader@example.org. Its password is asked for.
        #[arg(long, value_name = "ACCOUNT")]
        bind_user: String,
        /// Read that account's password from standard input instead of
        /// asking for it.
        #[arg(long)]
        bind_password_stdin: bool,
        /// Over ldap://: encrypt before anything is sent.
        #[arg(long)]
        start_tls: bool,
        /// A file with the certificate, in PEM, of the authority that
        /// signs the domain controllers'. Without it: the authorities the
        /// node already trusts.
        #[arg(long, value_name = "FILE")]
        ca: Option<String>,
        /// The entry people and groups are looked for under. Without it:
        /// all of the domain.
        #[arg(long, value_name = "DN")]
        base: Option<String>,
        /// The short name of the domain, as in EXAMPLE\name. Without it:
        /// the first part of the domain.
        #[arg(long)]
        netbios: Option<String>,
        /// Its place among the sources; the lowest is asked first.
        #[arg(long)]
        order: Option<u32>,
    },
    /// Add the accounts of the nodes themselves, checked by each node's
    /// PAM: someone signs in on the nodes where they have an account.
    /// Their role comes from their groups there; to begin with,
    /// caiman-admins, caiman-operators and caiman-viewers. root never
    /// signs in this way.
    AddPam {
        /// What the source is called here.
        #[arg(default_value = "node")]
        name: String,
        /// Its place among the sources; the lowest is asked first.
        #[arg(long)]
        order: Option<u32>,
    },
    /// Give a role to a group of the directory: whoever is in it signs in
    /// with that role. In several groups, the highest role counts.
    Map {
        name: String,
        /// The group's name, or all of its DN.
        group: String,
        #[arg(value_parser = ["admin", "operator", "viewer"])]
        role: String,
    },
    /// Take the role from a group. Whoever came in only through it has
    /// their sessions ended.
    Unmap { name: String, group: String },
    /// Whether this node reaches the directory and, with a user name, who
    /// the directory says they are and the role they would have. No
    /// password is asked for and nobody is signed in.
    Test { name: String, username: Option<String> },
    /// Ask the directory again, now, about whoever is signed in through
    /// it. It is asked by itself every five minutes.
    Recheck { name: String },
    /// Change the password of the account that looks people up.
    BindPasswd {
        name: String,
        /// Read it from standard input instead of asking for it.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Stop asking a source, without removing it. Whoever came in through
    /// it has their sessions ended.
    Disable { name: String },
    /// Ask a disabled source again.
    Enable { name: String },
    /// Remove a source. The users that came in through it are removed too.
    #[command(visible_alias = "rm")]
    Remove { name: String },
}

fn told(run: &mut Run, answer: &Value, said: String) {
    run.out.say(said);
    if run.out.format != Format::Table {
        run.out.whatever(answer);
    }
}

async fn one(run: &mut Run, name: &str) -> Done<Value> {
    let answer = run.api.get("/api/auth/sources").await?;
    answer["sources"]
        .as_array()
        .and_then(|all| all.iter().find(|s| s["name"] == name))
        .cloned()
        .ok_or_else(|| Fail::usage(format!("there is no source {name}; see: caimanos auth source list")))
}

fn roles_of(source: &Value) -> Vec<Value> {
    source["roles"].as_array().cloned().unwrap_or_default()
}

pub async fn run(run: &mut Run, command: Source) -> Done {
    match command {
        Source::List => {
            let answer = run.api.get("/api/auth/sources").await?;
            let mut rows = answer["sources"].as_array().cloned().unwrap_or_default();
            for row in &mut rows {
                let joined = |all: &Value| all.as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                row["shownServers"] = json!(joined(&row["servers"]));
                row["shownEncrypted"] = json!(if row["passwordsInTheClear"] == true { "NO" } else { "yes" });
                let roles: Vec<String> = roles_of(row).iter().map(|r| format!("{}={}", r["group"].as_str().unwrap_or("?"), r["role"].as_str().unwrap_or("?"))).collect();
                row["shownRoles"] = json!(if roles.is_empty() { "none: nobody can sign in".to_string() } else { roles.join(" ") });
            }
            run.out.rows(&answer, &rows, LIST);
            if run.out.format == Format::Table && rows.iter().any(|r| r["passwordsInTheClear"] == true) {
                run.out.say("encrypted NO: the password of whoever signs in through that source crosses the network as it is typed.".to_string());
            }
        }
        Source::Show { name } => {
            let source = one(run, &name).await?;
            run.out.whatever(&source);
        }
        Source::AddLdap { name, servers, base, name_attr, bind_dn, bind_password_stdin, start_tls, passwords_in_the_clear, ca, groups_by, group_attr, group_base, order } => {
            let ca = match ca {
                Some(file) => Some(std::fs::read_to_string(&file).map_err(|e| Fail::usage(format!("{file} cannot be read: {e}")))?),
                None => None,
            };
            let mut said = json!({
                "name": name, "kind": "ldap", "servers": servers, "base": base, "nameAttr": name_attr,
                "startTls": start_tls, "plaintext": passwords_in_the_clear,
                "groupsBy": groups_by, "groupAttr": group_attr,
            });
            if let Some(dn) = bind_dn {
                said["bindPassword"] = json!(super::auth::secret(&format!("Password of {dn}: "), bind_password_stdin)?);
                said["bindDn"] = json!(dn);
            }
            for (key, value) in [("ca", ca.map(Value::from)), ("groupBase", group_base.map(Value::from)), ("order", order.map(Value::from))] {
                if let Some(value) = value {
                    said[key] = value;
                }
            }
            let answer = run.api.post("/api/auth/sources", Some(said)).await?;
            told(run, &answer, format!("The source {name} is added. Nobody can sign in through it yet: give a role to a group with\n  caimanos auth source map {name} GROUP ROLE\nand see whether it answers with\n  caimanos auth source test {name}"));
        }
        Source::AddAd { name, domain, servers, bind_user, bind_password_stdin, start_tls, ca, base, netbios, order } => {
            let ca = match ca {
                Some(file) => Some(std::fs::read_to_string(&file).map_err(|e| Fail::usage(format!("{file} cannot be read: {e}")))?),
                None => None,
            };
            let password = super::auth::secret(&format!("Password of {bind_user}: "), bind_password_stdin)?;
            let mut said = json!({ "name": name, "kind": "ad", "domain": domain, "servers": servers, "startTls": start_tls, "bindDn": bind_user, "bindPassword": password });
            for (key, value) in [("ca", ca.map(Value::from)), ("base", base.map(Value::from)), ("netbios", netbios.map(Value::from)), ("order", order.map(Value::from))] {
                if let Some(value) = value {
                    said[key] = value;
                }
            }
            let answer = run.api.post("/api/auth/sources", Some(said)).await?;
            told(run, &answer, format!("The source {name} is added. Nobody can sign in through it yet: give a role to a group with\n  caimanos auth source map {name} GROUP ROLE\nand see whether it answers with\n  caimanos auth source test {name}"));
        }
        Source::AddPam { name, order } => {
            let mut said = json!({ "name": name, "kind": "pam" });
            if let Some(order) = order {
                said["order"] = json!(order);
            }
            let answer = run.api.post("/api/auth/sources", Some(said)).await?;
            told(
                run,
                &answer,
                format!(
                    "The source {name} is added. Whoever has an account on a node, and is there in the group caiman-admins, caiman-operators or caiman-viewers, signs in on that node.
Another group: caimanos auth source map {name} GROUP ROLE
See what a node says of someone: caimanos auth source test {name} USERNAME"
                ),
            );
        }
        Source::Map { name, group, role } => {
            let mut roles = roles_of(&one(run, &name).await?);
            roles.retain(|r| !r["group"].as_str().is_some_and(|g| g.eq_ignore_ascii_case(&group)));
            roles.push(json!({ "group": group, "role": role }));
            let answer = run.api.put(&format!("/api/auth/sources/{name}"), Some(json!({ "roles": roles }))).await?;
            told(run, &answer, format!("Whoever is in {group} signs in through {name} as {role}."));
        }
        Source::Unmap { name, group } => {
            let mut roles = roles_of(&one(run, &name).await?);
            let before = roles.len();
            roles.retain(|r| !r["group"].as_str().is_some_and(|g| g.eq_ignore_ascii_case(&group)));
            if roles.len() == before {
                return Err(Fail::usage(format!("the source {name} gives no role to {group}; see: caimanos auth source show {name}")));
            }
            let answer = run.api.put(&format!("/api/auth/sources/{name}"), Some(json!({ "roles": roles }))).await?;
            told(run, &answer, format!("{group} has no role through {name} any more."));
        }
        Source::Test { name, username } => {
            let answer = run.api.post(&format!("/api/auth/sources/{name}/test"), Some(json!({ "username": username }))).await?;
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            } else if answer["answers"] != true {
                let what = if answer["kind"] == "pam" { "PAM does not answer on this node".to_string() } else { format!("The directory of {name} does not answer this node") };
                run.out.say(format!("{what}: {}", answer["why"].as_str().unwrap_or("it did not say why")));
            } else {
                if answer["kind"] == "pam" {
                    run.out.say("PAM answers on this node. Every node has its own accounts: ask each one.".to_string());
                } else {
                    run.out.say(format!("The directory of {name} answers."));
                }
                if let Some(who) = answer["username"].as_str() {
                    if let Some(why) = answer["shut"].as_str() {
                        run.out.say(format!("{who} is there, and could not sign in: {why}."));
                    } else if answer["found"] == true {
                        let groups: Vec<&str> = answer["groups"].as_array().map(|g| g.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                        run.out.say(format!("{who} is {}", answer["dn"].as_str().unwrap_or("?")));
                        run.out.say(format!("  groups: {}", if groups.is_empty() { "none".into() } else { groups.join("; ") }));
                        match answer["role"].as_str() {
                            Some(role) => run.out.say(format!("  would sign in as {role}.")),
                            None => run.out.say("  could not sign in: none of those groups has a role here.".to_string()),
                        }
                    } else {
                        run.out.say(format!("It has nobody called {who}."));
                    }
                }
            }
            if answer["answers"] != true {
                return Err(Fail::other(format!("the source {name} does not answer")));
            }
        }
        Source::Recheck { name } => {
            let answer = run.api.post(&format!("/api/auth/sources/{name}/recheck"), None).await?;
            let said = if answer["answers"] == true {
                format!("Asked about {} user(s) of {name}; {} changed.", answer["askedAbout"], answer["changed"])
            } else {
                format!("The directory of {name} does not answer: nothing was changed.")
            };
            told(run, &answer, said);
        }
        Source::BindPasswd { name, password_stdin } => {
            let source = one(run, &name).await?;
            let Some(dn) = source["bindDn"].as_str() else {
                return Err(Fail::usage(format!("the source {name} looks people up without an account")));
            };
            let password = super::auth::secret(&format!("Password of {dn}: "), password_stdin)?;
            let answer = run.api.put(&format!("/api/auth/sources/{name}"), Some(json!({ "bindPassword": password }))).await?;
            told(run, &answer, format!("The source {name} has the new password of {dn}."));
        }
        Source::Disable { name } => {
            let answer = run.api.put(&format!("/api/auth/sources/{name}"), Some(json!({ "active": false }))).await?;
            told(run, &answer, format!("The source {name} is not asked any more: nobody signs in through it, and what its users had open is over."));
        }
        Source::Enable { name } => {
            let answer = run.api.put(&format!("/api/auth/sources/{name}"), Some(json!({ "active": true }))).await?;
            told(run, &answer, format!("The source {name} is asked again."));
        }
        Source::Remove { name } => {
            let answer = run.api.delete(&format!("/api/auth/sources/{name}")).await?;
            let gone = answer["users"].as_array().map_or(0, Vec::len);
            told(run, &answer, format!("The source {name} is removed, and with it {gone} user(s) that came in through it."));
        }
    }
    Ok(())
}
