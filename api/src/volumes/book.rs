//! Where volumes are written down.
//!
//! In a cluster: the cluster's record, under `vol/<id>`, every change a
//! conditional write ("replace this value"), as with machines. On a node
//! in no cluster: one file per volume in a directory of the node, with the
//! same conditional writes kept by a lock.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use caiman_cluster::types::Command;
use caiman_cluster::Cluster;
use serde_json::Value;

use super::Volume;
use crate::registry::Refusal;

const VOL: &str = "vol/";

pub enum Book {
    Cluster(Cluster),
    /// A node in no cluster: the directory its volumes are written in.
    Alone(PathBuf),
}

/// Where a node in no cluster writes its volumes down.
pub fn alone_dir() -> PathBuf {
    std::env::var_os("CAIMAN_VOLUME_BOOK").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/lib/caiman/volume-book"))
}

/// Held for every read-compare-write of a node in no cluster.
static ALONE: Mutex<()> = Mutex::new(());

fn parse(value: &Value) -> Option<Volume> {
    serde_json::from_value(value.clone()).ok()
}

impl Book {
    pub async fn here() -> Book {
        match crate::cluster::current().await {
            Some(cluster) => Book::Cluster(cluster),
            None => Book::Alone(alone_dir()),
        }
    }

    /// This node, as volumes name nodes: its member number, or none.
    pub fn me(&self) -> Option<u64> {
        match self {
            Book::Cluster(cluster) => Some(cluster.id()),
            Book::Alone(_) => None,
        }
    }

    pub fn cluster(&self) -> Option<&Cluster> {
        match self {
            Book::Cluster(cluster) => Some(cluster),
            Book::Alone(_) => None,
        }
    }

    /// A change may be made: in a cluster, only by a node with the majority.
    pub fn may_write(&self) -> Result<()> {
        match self {
            Book::Cluster(cluster) if !cluster.status().has_quorum => Err(Refusal::NoMajority.into()),
            _ => Ok(()),
        }
    }

    /// The volume, with the value kept for it, for a conditional write.
    pub async fn get(&self, id: &str) -> Option<(Value, Volume)> {
        let value = match self {
            Book::Cluster(cluster) => cluster.get(&format!("{VOL}{id}")).await?,
            Book::Alone(dir) => {
                let _held = ALONE.lock().unwrap();
                read(dir, id)?
            }
        };
        let volume = parse(&value)?;
        Some((value, volume))
    }

    pub async fn all(&self) -> Vec<Volume> {
        let mut all: Vec<Volume> = match self {
            Book::Cluster(cluster) => cluster.list(VOL).await.iter().filter_map(|(_, v)| parse(v)).collect(),
            Book::Alone(dir) => {
                let _held = ALONE.lock().unwrap();
                let names = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str().map(str::to_string));
                names.filter_map(|n| n.strip_suffix(".json").map(str::to_string)).filter_map(|id| read(dir, &id)).filter_map(|v| parse(&v)).collect()
            }
        };
        all.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        all
    }

    /// Write `new` (or nothing, to take the volume out) for `id`, if what is
    /// kept for it is still `expect` (None: nothing is kept). True if written.
    pub async fn swap(&self, id: &str, expect: Option<&Value>, new: Option<&Volume>) -> Result<bool> {
        self.may_write()?;
        let new = new.map(serde_json::to_value).transpose()?;
        match self {
            Book::Cluster(cluster) => {
                let reply = cluster.write(Command::Swap { key: format!("{VOL}{id}"), expect: expect.cloned(), value: new }).await?;
                Ok(reply.applied)
            }
            Book::Alone(dir) => {
                let _held = ALONE.lock().unwrap();
                if read(dir, id).as_ref() != expect {
                    return Ok(false);
                }
                let path = dir.join(format!("{id}.json"));
                match new {
                    Some(value) => {
                        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
                        let fresh = dir.join(format!(".{id}.json.new"));
                        std::fs::write(&fresh, serde_json::to_vec_pretty(&value)?).with_context(|| format!("writing {}", fresh.display()))?;
                        std::fs::rename(&fresh, &path).with_context(|| format!("writing {}", path.display()))?;
                    }
                    None => std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?,
                }
                Ok(true)
            }
        }
    }
}

fn read(dir: &Path, id: &str) -> Option<Value> {
    let text = std::fs::read(dir.join(format!("{id}.json"))).ok()?;
    serde_json::from_slice(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volumes::Kind;

    fn volume(id: &str, name: &str) -> Volume {
        Volume {
            id: id.into(),
            name: name.into(),
            backend: Kind::Local,
            node: None,
            path: format!("/x/{id}.img"),
            bytes: 1 << 30,
            cache: None,
            serial: id.into(),
            attached_to: None,
            with_machine: false,
            created_at: chrono::Utc::now(),
            tenant: None,
        }
    }

    #[tokio::test]
    async fn alone_a_change_is_made_only_over_what_was_read() {
        let dir = std::env::temp_dir().join(format!("caiman-volume-book-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let book = Book::Alone(dir.clone());
        assert!(book.me().is_none() && book.all().await.is_empty() && book.get("vol-1").await.is_none());

        let one = volume("vol-1", "b");
        assert!(book.swap("vol-1", None, Some(&one)).await.unwrap());
        // Made already: a second "make" does nothing.
        assert!(!book.swap("vol-1", None, Some(&one)).await.unwrap());
        let (kept, read) = book.get("vol-1").await.unwrap();
        assert_eq!(read, one);

        let mut attached = one.clone();
        attached.attached_to = Some("vm-1".into());
        assert!(book.swap("vol-1", Some(&kept), Some(&attached)).await.unwrap());
        // Over what it was before: refused.
        assert!(!book.swap("vol-1", Some(&kept), Some(&one)).await.unwrap());
        assert!(!book.swap("vol-1", Some(&kept), None).await.unwrap());

        book.swap("vol-2", None, Some(&volume("vol-2", "a"))).await.unwrap();
        assert_eq!(book.all().await.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["vol-2", "vol-1"], "by name");

        let (kept, _) = book.get("vol-1").await.unwrap();
        assert!(book.swap("vol-1", Some(&kept), None).await.unwrap());
        assert!(book.get("vol-1").await.is_none());
        assert_eq!(book.all().await.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
