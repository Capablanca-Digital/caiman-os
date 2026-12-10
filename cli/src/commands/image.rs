//! `caimanos image …`

use clap::Subcommand;

use crate::fail::Done;
use crate::output::Column;
use crate::Run;

const LIST: &[Column] = &[("name", &["name"]), ("size mib", &["sizeMib"]), ("where", &["place"])];

#[derive(Subcommand)]
pub enum Image {
    /// The images machines can be made from: those on the shared store,
    /// which every node has, and those only the node asked has.
    #[command(visible_alias = "ls")]
    List,
    /// Copy an image of the node asked to the shared store, so that a
    /// machine made from it can go on whichever node has most room.
    Share {
        /// Its file name.
        name: String,
    },
}

pub async fn run(run: &mut Run, command: Image) -> Done {
    match command {
        Image::List => {
            let answer = run.api.get("/api/images").await?;
            let rows = answer["images"].as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                run.out.say("No images: neither on the shared store nor on this node.");
            }
            run.out.rows(&answer, &rows, LIST);
        }
        Image::Share { name } => {
            let answer = run.api.post(&format!("/api/images/{name}/share"), None).await?;
            run.out.say(if answer["already"] == serde_json::json!(true) {
                format!("{name} is on the shared store already.")
            } else {
                format!("{name} is on the shared store now: machines made from it can go on any node.")
            });
        }
    }
    Ok(())
}
