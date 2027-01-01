//! `caimanos tenant …`

use clap::Subcommand;
use serde_json::{json, Value};

use crate::fail::{Done, Fail};
use crate::output::{Column, Format};
use crate::Run;

const LIST: &[Column] = &[("name", &["name"]), ("active", &["active"]), ("machines", &["machines"]), ("volumes", &["volumes"]), ("users", &["users"]), ("tokens", &["tokens"]), ("id", &["id"]), ("description", &["description"])];

#[derive(Subcommand)]
pub enum Tenant {
    /// Every tenant, and how much each has.
    #[command(visible_alias = "ls")]
    List,
    /// One tenant.
    Show { name: String },
    /// Make a tenant. It starts with nothing: add its first user with
    /// `caimanos --tenant NAME user add WHO --role admin`.
    #[command(visible_alias = "add")]
    Create {
        /// 2 to 24 lower-case letters, digits and '-'.
        name: String,
        #[arg(long)]
        description: Option<String>,
    },
    /// Say what a tenant is for.
    Describe { name: String, description: String },
    /// Switch a tenant off: nobody of it comes in, on any node, and
    /// nothing is made in it. Its machines go on as they are.
    Disable { name: String },
    /// Switch a tenant on again.
    Enable { name: String },
    /// The most a tenant may be given, counted by what its machines and
    /// volumes were given. With no limit named: what it may have and what
    /// it has. A limit takes a number, or `none` to lift it; those that
    /// are not named stay as they were.
    Quota {
        name: String,
        /// How many machines.
        #[arg(long, value_name = "N|none")]
        machines: Option<String>,
        /// How many processors, over all its machines.
        #[arg(long, value_name = "N|none")]
        cpus: Option<String>,
        /// How much memory, over all its machines, as 8G or 512M.
        #[arg(long, value_name = "SIZE|none")]
        memory: Option<String>,
        /// How much disk, over its machines and volumes, as 100G.
        #[arg(long, value_name = "SIZE|none")]
        disk: Option<String>,
        /// How many internal networks of its own.
        #[arg(long, value_name = "N|none")]
        networks: Option<String>,
        /// How much its backups may add to the stores in all, as 200G.
        /// With that much kept, no more are taken of its machines.
        #[arg(long, value_name = "SIZE|none")]
        backups: Option<String>,
    },
    /// Let the machines of a tenant on a network of the site, or no
    /// longer. A tenant has internal networks of its own without this
    /// (caimanos --tenant NAME network list).
    Network {
        #[command(subcommand)]
        command: OnNetwork,
    },
    /// Let a tenant take backups of its machines to a store of backups,
    /// or no longer. Without one, a tenant takes no backups.
    Backups {
        #[command(subcommand)]
        command: OnStore,
    },
    /// What the tenant asked within may be given, and what it has: for
    /// an account of a tenant, its own; for the provider, with --tenant.
    Usage,
    /// Remove a tenant that has nothing: no machines, volumes, users or tokens.
    #[command(visible_alias = "rm")]
    Remove { name: String },
    /// Give a machine of the provider to a tenant, with the disks and
    /// snapshots that go with it.
    Give {
        /// The machine, by its name or id.
        machine: String,
        #[arg(long, value_name = "TENANT")]
        to: String,
        /// The network of the tenant its first card goes on as it is
        /// given. Needed for a machine on the machines' own network,
        /// which is the provider's; the machine must be stopped.
        #[arg(long, value_name = "NETWORK")]
        network: Option<String>,
    },
    /// Take a machine back from a tenant: it is the provider's again.
    Take {
        /// The machine, by its name or id.
        machine: String,
        #[arg(long, value_name = "TENANT")]
        from: String,
        /// The network of the provider its first card goes on as it is
        /// taken (`default` for the machines' own). Needed for a machine
        /// on a network of the tenant; the machine must be stopped.
        #[arg(long, value_name = "NETWORK")]
        network: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum OnStore {
    /// Let TENANT take backups to the store of backups STORE.
    Allow { tenant: String, store: String },
    /// No longer. Refused while the tenant has backups in it.
    Disallow { tenant: String, store: String },
}

#[derive(Subcommand)]
pub enum OnNetwork {
    /// Let the machines of TENANT on the network of the site NETWORK.
    Allow { tenant: String, network: String },
    /// No longer. Refused while a machine of the tenant is on it.
    Disallow { tenant: String, network: String },
}

/// A tenant with what it has beside its name, as a row shows it.
fn row(tenant: &Value) -> Value {
    let mut row = tenant.clone();
    for what in ["machines", "volumes", "users", "tokens"] {
        row[what] = tenant["has"][what].clone();
    }
    row
}

/// A limit as it was typed: a number, a size in the unit `per` (M or
/// G), or none.
fn limit(typed: &str, per: Option<char>) -> Done<Value> {
    if typed.eq_ignore_ascii_case("none") {
        return Ok(Value::Null);
    }
    let wrong = || Fail::usage(format!("{typed}: give {} or none", match per { Some('M') => "a size, as 8G or 512M", Some(_) => "a size, as 100G", None => "a number" }));
    let (digits, unit) = match typed.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((at, _)) => typed.split_at(at),
        None => (typed, ""),
    };
    let n: u64 = digits.parse().map_err(|_| wrong())?;
    let n = match (per, unit.to_ascii_uppercase().as_str()) {
        (None, "") => n,
        (Some('M'), "M" | "MIB") => n,
        (Some('M'), "G" | "GIB") => n.checked_mul(1024).ok_or_else(wrong)?,
        (Some('G'), "G" | "GIB") => n,
        (Some('G'), "T" | "TIB") => n.checked_mul(1024).ok_or_else(wrong)?,
        _ => return Err(wrong()),
    };
    Ok(json!(n))
}

/// What a tenant may have and has, a line for each thing.
fn quota_rows(tenant: &Value) -> Vec<Value> {
    [("machines", "machines", ""), ("processors", "cpus", ""), ("memory", "memMib", " MiB"), ("disk", "diskGib", " GiB"), ("networks", "networks", ""), ("backups", "backupGib", " GiB")]
        .into_iter()
        .map(|(what, key, unit)| {
            let most = match tenant["quota"][key].as_u64() {
                Some(n) => format!("{n}{unit}"),
                None => "no limit".to_string(),
            };
            json!({ "what": what, "given": format!("{}{unit}", tenant["given"][key].as_u64().unwrap_or(0)), "most": most })
        })
        .collect()
}

const QUOTA: &[Column] = &[("what", &["what"]), ("given", &["given"]), ("most", &["most"])];

fn told(run: &mut Run, answer: &Value, said: String) {
    run.out.say(said);
    if run.out.format != Format::Table {
        run.out.whatever(answer);
    }
}

/// The id of the machine called `which`, among all of them.
async fn machine(run: &mut Run, which: &str) -> Done<String> {
    let vms = run.api.get("/api/vms").await?;
    let all = vms.as_array().cloned().unwrap_or_default();
    let found: Vec<&Value> = all.iter().filter(|vm| vm["id"] == json!(which) || vm["name"] == json!(which)).collect();
    match found.as_slice() {
        [one] => Ok(one["id"].as_str().unwrap_or(which).to_string()),
        [] => Err(Fail::usage(format!("there is no machine {which}"))),
        _ => Err(Fail::usage(format!("more than one machine is called {which}: name it by its id"))),
    }
}

pub async fn run(run: &mut Run, command: Tenant) -> Done {
    match command {
        Tenant::List => {
            let answer = run.api.get("/api/tenants").await?;
            let rows: Vec<Value> = answer["tenants"].as_array().map(|all| all.iter().map(row).collect()).unwrap_or_default();
            run.out.rows(&answer, &rows, LIST);
        }
        Tenant::Show { name } => {
            let answer = run.api.get(&format!("/api/tenants/{name}")).await?;
            run.out.rows(&answer, &[row(&answer)], LIST);
        }
        Tenant::Create { name, description } => {
            let answer = run.api.post("/api/tenants", Some(json!({ "name": name, "description": description }))).await?;
            told(run, &answer, format!("The tenant {name} is made ({}). It has nobody yet: caimanos --tenant {name} user add WHO --role admin", answer["id"].as_str().unwrap_or("")));
        }
        Tenant::Describe { name, description } => {
            let answer = run.api.put(&format!("/api/tenants/{name}"), Some(json!({ "description": description }))).await?;
            told(run, &answer, format!("The tenant {name} is described."));
        }
        Tenant::Disable { name } => {
            let answer = run.api.put(&format!("/api/tenants/{name}"), Some(json!({ "active": false }))).await?;
            told(run, &answer, format!("The tenant {name} is switched off: its accounts and tokens are out, and nothing is made in it. Its machines go on as they are."));
        }
        Tenant::Enable { name } => {
            let answer = run.api.put(&format!("/api/tenants/{name}"), Some(json!({ "active": true }))).await?;
            told(run, &answer, format!("The tenant {name} is switched on again."));
        }
        Tenant::Quota { name, machines, cpus, memory, disk, networks, backups } => {
            let mut answer = run.api.get(&format!("/api/tenants/{name}")).await?;
            if machines.is_some() || cpus.is_some() || memory.is_some() || disk.is_some() || networks.is_some() || backups.is_some() {
                let mut quota = match answer["quota"].clone() {
                    Value::Object(quota) => Value::Object(quota),
                    _ => json!({}),
                };
                for (key, typed, per) in [("machines", &machines, None), ("cpus", &cpus, None), ("memMib", &memory, Some('M')), ("diskGib", &disk, Some('G')), ("networks", &networks, None), ("backupGib", &backups, Some('G'))] {
                    if let Some(typed) = typed {
                        quota[key] = limit(typed, per)?;
                    }
                }
                answer = run.api.put(&format!("/api/tenants/{name}"), Some(json!({ "quota": quota }))).await?;
                run.out.say(format!("What the tenant {name} may be given is set. What it has already stays, also where it is more."));
            }
            run.out.rows(&answer, &quota_rows(&answer), QUOTA);
        }
        Tenant::Usage => {
            let answer = run.api.get("/api/tenant").await?;
            run.out.rows(&answer, &quota_rows(&answer), QUOTA);
        }
        Tenant::Remove { name } => {
            let answer = run.api.delete(&format!("/api/tenants/{name}")).await?;
            told(run, &answer, format!("The tenant {name} is removed."));
        }
        Tenant::Network { command } => {
            let (tenant, network, yes) = match command {
                OnNetwork::Allow { tenant, network } => (tenant, network, true),
                OnNetwork::Disallow { tenant, network } => (tenant, network, false),
            };
            let path = format!("/api/tenants/{tenant}/networks/{network}");
            let answer = if yes { run.api.put(&path, None).await? } else { run.api.delete(&path).await? };
            told(run, &answer, if yes { format!("The machines of the tenant {tenant} may be on the network {network}.") } else { format!("The tenant {tenant} is no longer let on the network {network}.") });
        }
        Tenant::Backups { command } => {
            let (tenant, store, yes) = match command {
                OnStore::Allow { tenant, store } => (tenant, store, true),
                OnStore::Disallow { tenant, store } => (tenant, store, false),
            };
            let path = format!("/api/tenants/{tenant}/backup-stores/{store}");
            let answer = if yes { run.api.put(&path, None).await? } else { run.api.delete(&path).await? };
            told(run, &answer, if yes { format!("The tenant {tenant} may take backups of its machines to the store {store}.") } else { format!("The tenant {tenant} is no longer let on the store of backups {store}.") });
        }
        Tenant::Give { machine: which, to, network } => {
            let id = machine(run, &which).await?;
            let answer = run.api.put(&format!("/api/tenants/{to}/machines/{id}"), network.map(|network| json!({ "network": network }))).await?;
            told(run, &answer, format!("{which} is now of the tenant {to}."));
        }
        Tenant::Take { machine: which, from, network } => {
            let id = machine(run, &which).await?;
            let answer = run.api.put(&format!("/api/tenants/{from}/machines/{id}"), Some(json!({ "back": true, "network": network }))).await?;
            told(run, &answer, format!("{which} is the provider's again."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_a_number_a_size_or_none() {
        assert_eq!(limit("4", None).unwrap(), json!(4));
        assert_eq!(limit("none", None).unwrap(), Value::Null);
        assert_eq!(limit("8G", Some('M')).unwrap(), json!(8192));
        assert_eq!(limit("512M", Some('M')).unwrap(), json!(512));
        assert_eq!(limit("100G", Some('G')).unwrap(), json!(100));
        assert_eq!(limit("2T", Some('G')).unwrap(), json!(2048));
        for (typed, per) in [("4G", None), ("8", Some('M')), ("100M", Some('G')), ("x", None), ("", None)] {
            assert!(limit(typed, per).is_err(), "{typed}");
        }
    }
}
