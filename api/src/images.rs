//! The images machines are made from, and where they are.
//!
//! An image used to be a file of the node that made the machine, and
//! whether another node had one of the same name was anybody's guess.
//! Now there is also a place for them on the shared store, which every
//! node that can use the store sees the same. An image found there can
//! be used by any of them, so a machine made from it can go wherever
//! there is most room; one that is only on a node keeps its machines
//! on that node.

use std::path::{Path, PathBuf};

use axum::extract::Path as InPath;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde_json::{json, Value};

use crate::vm::state::BASE_IMAGES_DIR;

/// The images every node of the cluster sees.
pub fn shared_dir() -> PathBuf {
    crate::shared::dir().join("images")
}

/// A plain file name, nothing that could lead out of the image store.
pub fn is_a_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Whether the image is on the shared store, for any node to use.
pub fn on_the_store(name: &str) -> bool {
    is_a_name(name) && shared_dir().join(name).is_file()
}

/// The file an image of that name is: the shared one if there is one,
/// this node's own otherwise.
pub fn file_of(name: &str) -> PathBuf {
    file_among(&shared_dir(), Path::new(BASE_IMAGES_DIR), name)
}

fn file_among(shared: &Path, own: &Path, name: &str) -> PathBuf {
    let on_the_store = shared.join(name);
    if on_the_store.is_file() {
        on_the_store
    } else {
        own.join(name)
    }
}

fn in_dir(dir: &Path, place: &str) -> Vec<Value> {
    let mut found: Vec<Value> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().ok()?;
            (meta.is_file() && is_a_name(&name)).then(|| json!({ "name": name, "sizeMib": meta.len() >> 20, "place": place }))
        })
        .collect();
    found.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    found
}

/// `GET /api/images`: the images on the shared store, and those only
/// this node has.
pub async fn list() -> Json<Value> {
    let shared = in_dir(&shared_dir(), "shared");
    let node = sysinfo::System::host_name().unwrap_or_else(|| "this node".into());
    let own: Vec<Value> = in_dir(Path::new(BASE_IMAGES_DIR), &node).into_iter().filter(|image| !shared.iter().any(|s| s["name"] == image["name"])).collect();
    Json(json!({ "images": shared.into_iter().chain(own).collect::<Vec<_>>() }))
}

/// `POST /api/images/:name/share`: copy one of this node's images to the
/// shared store, where every node finds it.
pub async fn share(InPath(name): InPath<String>) -> axum::response::Response {
    let refuse = |code: StatusCode, why: String| (code, Json(json!({ "error": why }))).into_response();
    if !is_a_name(&name) {
        return refuse(StatusCode::BAD_REQUEST, "an image is named by its file name".into());
    }
    let Some(cluster) = crate::cluster::current().await else {
        return refuse(StatusCode::CONFLICT, "this node is in no cluster, so it has no shared store".into());
    };
    if let Err(e) = crate::shared::ready(&cluster).await {
        return refuse(StatusCode::CONFLICT, format!("this node cannot use the shared store: {e:#}"));
    }
    if on_the_store(&name) {
        return Json(json!({ "name": name, "place": "shared", "already": true })).into_response();
    }
    let own = Path::new(BASE_IMAGES_DIR).join(&name);
    if !own.is_file() {
        return refuse(StatusCode::NOT_FOUND, format!("this node has no image called {name} (in {BASE_IMAGES_DIR})"));
    }
    // To the end, and off the threads that serve everyone else: an image
    // is gigabytes, and it crosses the network.
    let copying = tokio::spawn(async move {
        tokio::task::spawn_blocking(move || copy_to(&own, &shared_dir(), &name).map(|()| name)).await
    });
    match copying.await {
        Ok(Ok(Ok(name))) => {
            crate::events::note(crate::events::Level::Info, None, format!("The image {name} was put on the shared store: machines made from it can go on any node."));
            Json(json!({ "name": name, "place": "shared" })).into_response()
        }
        Ok(Ok(Err(e))) => refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("the image could not be copied to the shared store: {e}")),
        _ => refuse(StatusCode::INTERNAL_SERVER_ERROR, "copying the image ended badly".into()),
    }
}

/// Under another name until it is whole: nobody makes a machine from
/// half an image.
fn copy_to(own: &Path, shared: &Path, name: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(shared)?;
    let unfinished = shared.join(format!(".{name}.arriving"));
    let copied = std::process::Command::new("cp").arg("--sparse=always").arg(own).arg(&unfinished).status();
    if !copied.is_ok_and(|status| status.success()) {
        std::fs::copy(own, &unfinished)?;
    }
    std::fs::rename(&unfinished, shared.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_on_the_store_is_the_one_used_and_one_that_is_not_is_the_nodes_own() {
        let dir = std::env::temp_dir().join(format!("caiman-images-{}", std::process::id()));
        let (shared, own) = (dir.join("shared"), dir.join("own"));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("debian.img"), b"the node's").unwrap();
        assert_eq!(file_among(&shared, &own, "debian.img"), own.join("debian.img"));

        copy_to(&own.join("debian.img"), &shared, "debian.img").unwrap();
        assert_eq!(file_among(&shared, &own, "debian.img"), shared.join("debian.img"));
        assert_eq!(std::fs::read(shared.join("debian.img")).unwrap(), b"the node's");
        // Nothing half copied is left, and what is listed is what is whole.
        std::fs::write(shared.join(".other.img.arriving"), b"half").unwrap();
        let listed = in_dir(&shared, "shared");
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0]["name"].as_str(), listed[0]["place"].as_str()), (Some("debian.img"), Some("shared")));
        assert_eq!(file_among(&shared, &own, "only-here.img"), own.join("only-here.img"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_image_is_named_by_a_plain_file_name() {
        assert!(is_a_name("debian-12.img"));
        for bad in ["", ".hidden", "../x", "a/b", "a b"] {
            assert!(!is_a_name(bad), "{bad}");
        }
    }
}
