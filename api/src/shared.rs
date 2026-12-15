//! The cluster's shared store: where a machine's disk lives when any member
//! must be able to run it.
//!
//! It is a directory, `/var/lib/caiman/shared`, that the administrator
//! mounts from the same NFS export on every member. Caimanos mounts nothing;
//! it makes sure the directory is what it should be before trusting it. The
//! first member to use the store leaves a mark in it, a file holding an
//! identifier, and writes that identifier in the cluster's record. From
//! then on a member uses its directory only if it holds that same mark. A
//! member that forgot to mount, or mounted something else, has no mark or
//! another one, and is refused: its machines' disks would otherwise land on
//! its own disk under a path that says "shared".
//!
//! Only the disk and the cloud-init seed go there, under `<id>/`. What
//! belongs to the node that runs the machine (process, tap, console) stays
//! in `/var/lib/caiman/vms/<id>/`.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use axum::Json;
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde_json::{json, Value};

use crate::registry::Refusal;

const MARK: &str = ".caiman-store";
const KEY: &str = "store/shared";

pub fn dir() -> PathBuf {
    std::env::var_os("CAIMAN_SHARED_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/shared"))
}

/// Whether something is mounted at `dir`: it is on another device than the
/// directory that holds it.
fn is_mounted(dir: &Path) -> bool {
    let parent = dir.parent().unwrap_or(Path::new("/"));
    match (std::fs::metadata(dir), std::fs::metadata(parent)) {
        (Ok(here), Ok(above)) => here.dev() != above.dev(),
        _ => false,
    }
}

fn read_mark(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(MARK)).ok()?;
    Some(text.trim().to_string()).filter(|mark| !mark.is_empty())
}

/// The mark `dir` holds, if any. Reads one small file and nothing else.
pub fn mark_at(dir: &Path) -> Option<String> {
    read_mark(dir)
}

/// The mark of the store at `dir`, leaving one if it has none. Creating it
/// is exclusive, so of two members that arrive together one writes and the
/// other reads what was written.
pub(crate) fn mark_of(dir: &Path) -> Result<String> {
    if let Some(mark) = read_mark(dir) {
        return Ok(mark);
    }
    use std::io::Write;
    let fresh = uuid::Uuid::new_v4().to_string();
    match std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join(MARK)) {
        Ok(mut file) => {
            file.write_all(fresh.as_bytes())?;
            file.sync_all()?;
            Ok(fresh)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // The other member may still be writing it.
            for _ in 0..20 {
                if let Some(mark) = read_mark(dir) {
                    return Ok(mark);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            bail!("the mark in {} is empty", dir.display())
        }
        Err(e) => Err(e).with_context(|| format!("{} cannot be written to", dir.display())),
    }
}

/// What can be told about the directory without the cluster.
fn checked_dir(dir: &Path, must_be_mounted: bool) -> Result<()> {
    if !dir.is_dir() {
        bail!("there is no directory {}", dir.display());
    }
    if must_be_mounted && !is_mounted(dir) {
        bail!("nothing is mounted at {}; mount the cluster's NFS export there", dir.display());
    }
    Ok(())
}

fn must_be_mounted() -> bool {
    // Only for trying things out on one machine, where there is no export.
    std::env::var_os("CAIMAN_SHARED_UNMOUNTED").is_none()
}

/// The store, if this member may use it: its directory is mounted and holds
/// the mark the cluster knows.
pub async fn ready(cluster: &Cluster) -> Result<PathBuf> {
    ready_at(cluster, &dir(), must_be_mounted()).await
}

async fn ready_at(cluster: &Cluster, dir: &Path, must_be_mounted: bool) -> Result<PathBuf> {
    // Off the threads that serve requests: anything that touches the store
    // can wait a long time when a node has just died holding something
    // there, and a wait on those threads is the whole API not answering.
    let mark = {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            checked_dir(&dir, must_be_mounted)?;
            mark_of(&dir)
        })
        .await
        .context("looking at the shared store")??
    };
    let known = match cluster.get(KEY).await {
        Some(known) => Some(known),
        // Nobody has used the store yet: this member's mark becomes the
        // cluster's, unless another member gets there first.
        None => {
            let reply = cluster.write(Command::Swap { key: KEY.into(), expect: None, value: Some(json!(mark)) }).await?;
            if reply.applied { None } else { reply.previous }
        }
    };
    match known {
        None => Ok(dir.to_path_buf()),
        Some(known) if known == json!(mark) => Ok(dir.to_path_buf()),
        Some(known) => bail!(
            "{} holds store {mark}, and the cluster's store is {}; this member has something else mounted there",
            dir.display(),
            known.as_str().unwrap_or("?")
        ),
    }
}

/// Where a new machine's disk goes: Some(directory of a store) or None
/// for this node's own disk. `asked` is the request's `storage`: "local",
/// "shared", or another store by its name or id.
pub async fn home_for_new(asked: Option<&str>, imported: bool) -> Result<Option<PathBuf>> {
    let invalid = |why: String| -> anyhow::Error { Refusal::Invalid(why).into() };
    let asked = asked.map(str::trim).filter(|a| !a.is_empty());
    if asked == Some("local") {
        return Ok(None);
    }
    if imported {
        return if asked.is_some() {
            Err(invalid("an imported disk stays on its node for now; it cannot be created on a store of the cluster".into()))
        } else {
            Ok(None)
        };
    }
    let Some(cluster) = crate::cluster::current().await else {
        return if asked.is_some() { Err(invalid("this node is in no cluster, so it has no stores".into())) } else { Ok(None) };
    };
    match asked {
        // Not asked for: the hand-mounted store when the cluster has it,
        // and otherwise the machine stays local.
        None => Ok(ready(&cluster).await.ok()),
        Some(name) => {
            let id = crate::stores::id_called(&cluster, name).await?;
            // A store on a LUN has no directories: what it gives is a
            // device, and a machine's own disk is not made on one yet.
            if crate::stores::find(&cluster, &id).await.is_some_and(|s| s.is_lun()) {
                return Err(invalid(format!(
                    "the store {name} is on a LUN and holds volumes only, for now: make the machine on another store and give it a volume of this one (caimanos volume create NAME --backend shared --store {name} --size 10G)"
                )));
            }
            match crate::stores::ready(&cluster, &id).await {
                Ok(dir) => Ok(Some(dir)),
                Err(e) if id == crate::stores::DEFAULT => Err(invalid(format!("the shared store cannot be used: {e:#}"))),
                Err(e) => Err(invalid(format!("{e:#}"))),
            }
        }
    }
}

/// Whether `path` is inside a store of the cluster: this one or one of
/// those the members mount themselves.
pub fn holds(path: &str) -> bool {
    crate::stores::id_of_path(path).is_some()
}

fn space(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some((stat.f_blocks as u64 * stat.f_frsize as u64, stat.f_bavail as u64 * stat.f_frsize as u64))
}

/// `GET /api/cluster/storage`: whether this member can use the store, and
/// if not, why.
pub async fn status() -> Json<Value> {
    let Some(cluster) = crate::cluster::current().await else {
        return Json(json!({ "clustered": false, "shared": { "available": false, "reason": "this node is in no cluster" } }));
    };
    let path = dir();
    let shared = match ready(&cluster).await {
        Ok(_) => {
            let (total, free) = space(&path).unwrap_or((0, 0));
            json!({ "available": true, "path": path, "totalBytes": total, "freeBytes": free })
        }
        Err(e) => json!({ "available": false, "path": path, "reason": format!("{e:#}") }),
    };
    Json(json!({ "clustered": true, "shared": shared }))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn alone() -> (Cluster, PathBuf) {
        let dir = std::env::temp_dir().join(format!("caiman-shared-{}", uuid::Uuid::new_v4()));
        let cluster = Cluster::start(&dir.join("cluster"), "http://127.0.0.1:1", &"ab".repeat(32)).await.unwrap();
        cluster.found().await.unwrap();
        for _ in 0..100 {
            if cluster.status().has_quorum {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        (cluster, dir)
    }

    #[tokio::test]
    async fn the_first_use_marks_the_store_and_the_cluster_remembers_it() {
        let (cluster, tmp) = alone().await;
        let store = tmp.join("store");
        std::fs::create_dir_all(&store).unwrap();

        assert_eq!(ready_at(&cluster, &store, false).await.unwrap(), store);
        let mark = read_mark(&store).expect("a mark was left");
        assert_eq!(cluster.get(KEY).await, Some(json!(mark)));
        // Again, and from what would be another member with the same export.
        assert!(ready_at(&cluster, &store, false).await.is_ok());

        // A member with an empty directory where the export should be: it
        // gets a mark of its own, which is not the cluster's.
        let unmounted = tmp.join("forgot-to-mount");
        std::fs::create_dir_all(&unmounted).unwrap();
        let refused = ready_at(&cluster, &unmounted, false).await.unwrap_err().to_string();
        assert!(refused.contains("something else mounted"), "{refused}");

        cluster.stop().await;
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn a_plain_directory_is_not_a_store() {
        let (cluster, tmp) = alone().await;
        let plain = tmp.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let refused = ready_at(&cluster, &plain, true).await.unwrap_err().to_string();
        assert!(refused.contains("nothing is mounted"), "{refused}");
        assert!(read_mark(&plain).is_none(), "a directory that is refused is not marked");
        let missing = ready_at(&cluster, &tmp.join("nowhere"), true).await.unwrap_err().to_string();
        assert!(missing.contains("no directory"), "{missing}");
        cluster.stop().await;
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn what_is_asked_for_decides_where_a_disk_goes() {
        // No cluster in this process: shared cannot be had, local always can.
        assert_eq!(home_for_new(None, false).await.unwrap(), None);
        assert_eq!(home_for_new(Some("local"), false).await.unwrap(), None);
        for (asked, imported) in [(Some("shared"), false), (Some("shared"), true), (Some("tape"), false)] {
            let e = home_for_new(asked, imported).await.unwrap_err();
            assert_eq!(crate::registry::status_of(&e), axum::http::StatusCode::BAD_REQUEST, "{asked:?}");
        }
    }
}
