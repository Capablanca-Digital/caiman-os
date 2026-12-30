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
    },
    /// Take a machine back from a tenant: it is the provider's again.
    Take {
        /// The machine, by its name or id.
        machine: String,
        #[arg(long, value_name = "TENANT")]
        from: String,
    },
}

/// A tenant with what it has beside its name, as a row shows it.
fn row(tenant: &Value) -> Value {
    let mut row = tenant.clone();
    for what in ["machines", "volumes", "users", "tokens"] {
        row[what] = tenant["has"][what].clone();
    }
    row
}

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
        Tenant::Remove { name } => {
            let answer = run.api.delete(&format!("/api/tenants/{name}")).await?;
            told(run, &answer, format!("The tenant {name} is removed."));
        }
        Tenant::Give { machine: which, to } => {
            let id = machine(run, &which).await?;
            let answer = run.api.put(&format!("/api/tenants/{to}/machines/{id}"), None).await?;
            told(run, &answer, format!("{which} is now of the tenant {to}."));
        }
        Tenant::Take { machine: which, from } => {
            let id = machine(run, &which).await?;
            let answer = run.api.put(&format!("/api/tenants/{from}/machines/{id}"), Some(json!({ "back": true }))).await?;
            told(run, &answer, format!("{which} is the provider's again."));
        }
    }
    Ok(())
}
