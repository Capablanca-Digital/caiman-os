//! Links with other clusters: invite, link, see, change what is granted,
//! undo.

use clap::Subcommand;
use serde_json::{json, Value};

use crate::output::{Column, Format};
use crate::{Done, Fail, Run};

const LINKS: &[Column] = &[
    ("cluster", &["name", "id"]),
    ("state", &["state"]),
    ("we grant", &["gives"]),
    ("it grants", &["gets"]),
    ("nodes", &["nodeCount"]),
    ("since", &["since"]),
    ("id", &["id"]),
];

const GRANTS: [&str; 4] = ["none", "viewer", "operator", "admin"];

#[derive(Subcommand)]
pub enum Link {
    /// The clusters this one is linked with, and how each is right now.
    #[command(alias = "ls")]
    List,
    /// An invitation for another cluster to link with this one. Good once,
    /// for an hour. Give it to that cluster's administrator.
    Invite {
        /// The most this cluster lets the other's people do here: none,
        /// viewer, operator or admin. It can be changed later.
        #[arg(long, value_name = "ROLE", default_value = "none")]
        grant: String,
    },
    /// Link this cluster with the one an invitation came from.
    Add {
        /// The invitation, as `link invite` gave it on the other cluster.
        invitation: String,
        /// The most this cluster lets the other's people do here: none,
        /// viewer, operator or admin. It can be changed later.
        #[arg(long, value_name = "ROLE", default_value = "none")]
        grant: String,
    },
    /// Change the most this cluster lets the people of a linked one do.
    Grant {
        /// The linked cluster, by its name or its identifier.
        cluster: String,
        /// none, viewer, operator or admin.
        role: String,
    },
    /// Mend a link after one of the two clusters changed all its nodes.
    /// The other proves to be the same cluster by the key the link was
    /// made with; what each grants stays as it was.
    Refresh {
        /// The linked cluster, by its name or its identifier.
        cluster: String,
        /// Where a node it has now listens at its secure port: 10.0.0.5:8766.
        #[arg(long, value_name = "HOST:PORT")]
        at: String,
    },
    /// Undo the link with a cluster. Both ways stop.
    #[command(alias = "rm")]
    Remove {
        /// The linked cluster, by its name or its identifier.
        cluster: String,
    },
}

fn a_grant(said: &str) -> Done<String> {
    let grant = said.trim().to_lowercase();
    match GRANTS.contains(&grant.as_str()) {
        true => Ok(grant),
        false => Err(Fail::usage(format!("\"{said}\" is not something to grant: use none, viewer, operator or admin"))),
    }
}

/// In words, what a state of a link means.
fn in_words(state: &str) -> &str {
    match state {
        "answering" => "answering",
        "no-majority" => "answering, WITHOUT a majority",
        "silent" => "NOT answering",
        "refused" => "UNDONE on the other side",
        _ => "not asked yet",
    }
}

pub async fn run(run: &mut Run, command: Link) -> Done {
    match command {
        Link::List => {
            let answer = run.api.get("/api/links").await?;
            if answer["clustered"] != json!(true) {
                return Err(Fail::usage("this node is in no cluster; links are between clusters"));
            }
            let mut links = answer["links"].as_array().cloned().unwrap_or_default();
            if run.out.format == Format::Table {
                for link in &mut links {
                    link["nodeCount"] = json!(link["nodes"].as_array().map(Vec::len).unwrap_or(0));
                    link["state"] = json!(in_words(link["state"].as_str().unwrap_or("")));
                }
                run.out.say(match links.len() {
                    0 => "This cluster is linked with no other. To link it: caimanos link invite, on one; caimanos link add INVITATION, on the other.".to_string(),
                    1 => "Linked with 1 cluster.".to_string(),
                    n => format!("Linked with {n} clusters."),
                });
            }
            run.out.rows(&answer, &links, LINKS);
        }
        Link::Invite { grant } => {
            let grant = a_grant(&grant)?;
            let made = run.api.post("/api/links/invitation", Some(json!({ "grant": grant }))).await?;
            if run.out.format == Format::Table {
                run.out.say(format!("An invitation for one cluster, good once and for an hour. This cluster will grant its people: {grant}."));
                run.out.say("On the other cluster, an administrator runs:");
                run.out.say(format!("\n  caimanos link add {}\n", made["invitation"].as_str().unwrap_or("")));
                run.out.say("adding --grant ROLE for what that cluster lets this one's people do there.");
            } else {
                run.out.whatever(&made);
            }
        }
        Link::Add { invitation, grant } => {
            let grant = a_grant(&grant)?;
            let made = run.api.post_long("/api/links", Some(json!({ "invitation": invitation, "grant": grant }))).await?;
            let called = |v: &Value| v["name"].as_str().or(v["id"].as_str()).unwrap_or("the other cluster").to_string();
            run.out.say(format!(
                "Linked with {}. This cluster grants its people: {}. It grants this cluster's people: {}.",
                called(&made),
                made["gives"].as_str().unwrap_or("none"),
                made["gets"].as_str().unwrap_or("none")
            ));
            if run.out.format != Format::Table {
                run.out.whatever(&made);
            }
        }
        Link::Grant { cluster, role } => {
            let grant = a_grant(&role)?;
            let answer = run.api.put(&format!("/api/links/{cluster}"), Some(json!({ "grant": grant }))).await?;
            run.out.say(format!("This cluster now grants the people of {cluster}: {grant}."));
            if answer["state"] == json!("silent") {
                run.out.say(format!("{cluster} is not answering: it learns of the change when it does."));
            }
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
        Link::Refresh { cluster, at } => {
            let answer = run.api.post_long(&format!("/api/links/{cluster}/refresh"), Some(json!({ "at": at }))).await?;
            let ends: Vec<String> = answer["nodes"].as_array().map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect()).unwrap_or_default();
            run.out.say(format!("The link with {cluster} is refreshed: the node at {at} proved to be of the same cluster. Its nodes are at {}.", ends.join(", ")));
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
        Link::Remove { cluster } => {
            run.confirm(&format!("The link with {cluster} will be undone: nothing passes between the two clusters, either way, until they are linked again."), "undo")?;
            let answer = run.api.delete(&format!("/api/links/{cluster}")).await?;
            run.out.say(match answer["told"] == json!(true) {
                true if answer["undoneThere"] == json!(true) => format!("The link with {cluster} is undone. That cluster had undone it already."),
                true => format!("The link with {cluster} is undone. That cluster was told."),
                false => format!("The link with {cluster} is undone here. That cluster did not answer: it finds out the next time it asks."),
            });
            if run.out.format != Format::Table {
                run.out.whatever(&answer);
            }
        }
    }
    Ok(())
}
