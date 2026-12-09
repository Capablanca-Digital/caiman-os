//! `caimanos network …`

use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::fail::Done;
use crate::output::Column;
use crate::Run;

const LIST: &[Column] = &[
    ("name", &["name"]),
    ("vlan", &["vlan"]),
    ("range", &["cidr"]),
    ("gateway", &["gateway"]),
    ("machines", &["machines"]),
    ("nodes that carry it", &["nodes"]),
    ("nodes that do not", &["nodesWithout"]),
];

#[derive(Subcommand)]
pub enum Network {
    /// The networks of the site machines can be connected to.
    #[command(visible_alias = "ls")]
    List,
    /// Name a network of the site.
    Create {
        /// Lower-case letters, digits and hyphens.
        name: String,
        /// The VLAN its machines are tagged with. Without it: untagged.
        #[arg(long, value_name = "ID")]
        vlan: Option<u16>,
        /// The range Caimanos gives addresses from: 10.20.0.0/24. Without it: the site's DHCP.
        #[arg(long, value_name = "RANGE")]
        cidr: Option<String>,
        #[arg(long, value_name = "ADDRESS")]
        gateway: Option<String>,
    },
    /// Forget a network. Refused while machines are on it.
    #[command(visible_alias = "rm")]
    Delete { name: String },
}

pub async fn run(run: &mut Run, command: Network) -> Done {
    match command {
        Network::List => {
            let answer = run.api.get("/api/networks").await?;
            let rows = answer["networks"].as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                run.out.say("No networks of the site are named. Machines go on the internal network (see: caimanos cluster network).");
            }
            run.out.rows(&answer, &rows, LIST);
        }
        Network::Create { name, vlan, cidr, gateway } => {
            let mut body = Map::new();
            body.insert("name".into(), json!(name));
            for (key, value) in [("vlan", vlan.map(|v| json!(v))), ("cidr", cidr.map(|v| json!(v))), ("gateway", gateway.map(|v| json!(v)))] {
                if let Some(value) = value {
                    body.insert(key.into(), value);
                }
            }
            let made = run.api.post("/api/networks", Some(Value::Object(body))).await?;
            run.out.say(format!("Network {name} is named."));
            if !made.is_null() {
                run.out.one(&made, LIST);
            }
        }
        Network::Delete { name } => {
            run.confirm(&format!("The network {name} will be forgotten."), &name)?;
            run.api.delete(&format!("/api/networks/{name}")).await?;
            run.out.say(format!("Network {name} is forgotten."));
        }
    }
    Ok(())
}
