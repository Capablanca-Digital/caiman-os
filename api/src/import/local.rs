//! Import a disk image that is already on the node.
//!
//!   GET  /api/imports/files   images waiting in the import directory
//!   POST /api/imports         convert one and create a virtual machine from it
//!   GET  /api/imports         imports started since the API came up
//!   GET  /api/imports/:id     one of them, with its progress
//!
//! The image is converted to the raw disk the VMM takes (qcow2 or raw in,
//! see caiman-bridge) and the virtual machine boots from it through UEFI
//! firmware, as it did where it came from. Converting a large disk takes
//! minutes, so the request returns at once and the import is followed by
//! asking for its state.
//!
//! All of this is for the administrator only (see auth::is_allowed).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum::{extract::{Json, Path as UrlPath}, http::StatusCode, response::IntoResponse};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{info, warn};

use crate::vm::runner::{new_vm_id, spawn_vm_on, CreateVmRequest, PreparedDisk};
use crate::vm::state::VmState;

/// Where an administrator puts images to import. Nothing outside it is read.
pub const IMPORTS_DIR: &str = "/var/lib/caiman/imports";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImportFile {
    pub name: String,
    pub size_bytes: u64,
    /// "qcow2" or "raw"; absent when the image cannot be imported.
    pub format: Option<String>,
    pub virtual_size_bytes: Option<u64>,
    /// Why it cannot be imported.
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRequest {
    /// File name in the import directory.
    pub image: String,
    /// Name of the new virtual machine.
    pub name: String,
    pub cpus: Option<u8>,
    pub mem_mib: Option<u64>,
    /// "default" or "compat" (old boot loaders, the RHEL 8 family).
    pub firmware: Option<String>,
    pub disk_bus: Option<String>,
    pub net_model: Option<String>,
    pub net_mode: Option<String>,
    pub root_password: Option<String>,
    pub ssh_keys: Option<Vec<String>>,
    /// Give the machine a screen.
    pub display: Option<bool>,
    /// What the clock on its board shows: "utc" or a time zone.
    pub clock: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    Converting,
    Creating,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub image: String,
    pub name: String,
    pub stage: Stage,
    pub format: Option<String>,
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Bytes of real data written; the rest of the disk is holes.
    pub written_bytes: Option<u64>,
    pub vm_id: Option<String>,
    pub error: Option<String>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

type Jobs = Arc<Mutex<HashMap<String, Job>>>;

fn jobs() -> &'static Jobs {
    static JOBS: OnceLock<Jobs> = OnceLock::new();
    JOBS.get_or_init(Default::default)
}

fn update(id: &str, change: impl FnOnce(&mut Job)) {
    if let Some(job) = jobs().lock().unwrap().get_mut(id) {
        change(job);
    }
}

/// An image is named, never located: a plain file name looked up in the
/// import directory. A link that leads out of the directory is refused.
pub fn resolve_image(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !plain {
        return Err("the image must be a file name in the import directory".into());
    }
    let dir = dir.canonicalize().map_err(|_| format!("the import directory {} does not exist", dir.display()))?;
    let path = dir.join(name).canonicalize().map_err(|_| format!("no image called {name} in the import directory"))?;
    if path.parent() != Some(dir.as_path()) || !path.is_file() {
        return Err(format!("{name} is not a file in the import directory"));
    }
    Ok(path)
}

pub fn files_in(dir: &Path) -> Vec<ImportFile> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut files: Vec<ImportFile> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = resolve_image(dir, &name).ok()?;
            let size_bytes = path.metadata().ok()?.len();
            Some(match caiman_bridge::inspect(&path) {
                Ok(info) => ImportFile {
                    name,
                    size_bytes,
                    format: Some(info.format.as_str().into()),
                    virtual_size_bytes: Some(info.virtual_size),
                    error: None,
                },
                Err(e) => ImportFile { name, size_bytes, format: None, virtual_size_bytes: None, error: Some(e.to_string()) },
            })
        })
        .collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    files
}

fn bad(msg: impl ToString) -> axum::response::Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg.to_string() }))).into_response()
}

pub async fn list_files() -> impl IntoResponse {
    Json(json!({ "directory": IMPORTS_DIR, "files": files_in(Path::new(IMPORTS_DIR)) }))
}

pub async fn list_jobs() -> impl IntoResponse {
    let mut all: Vec<Job> = jobs().lock().unwrap().values().cloned().collect();
    all.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Json(json!(all))
}

pub async fn get_job(UrlPath(id): UrlPath<String>) -> impl IntoResponse {
    match jobs().lock().unwrap().get(&id) {
        Some(job) => Json(json!(job)).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({ "error": "no such import" }))).into_response(),
    }
}

pub async fn start(Json(req): Json<ImportRequest>) -> impl IntoResponse {
    if req.name.trim().is_empty() {
        return bad("the virtual machine needs a name");
    }
    let source = match resolve_image(Path::new(IMPORTS_DIR), &req.image) {
        Ok(path) => path,
        Err(e) => return bad(e),
    };
    // Refuse what cannot be read now, not minutes into a conversion.
    let info = match caiman_bridge::inspect(&source) {
        Ok(info) => info,
        Err(e) => return bad(format!("{}: {e}", req.image)),
    };

    // The machine starts on this node once its disk is converted: whether
    // the node has room for it is said now, not minutes into that.
    if let Some(cluster) = crate::cluster::current().await {
        if let Some(why) = crate::registry::no_room_on(&cluster, cluster.id(), req.cpus.unwrap_or(1) as u32, req.mem_mib.unwrap_or(2048), None).await {
            return (StatusCode::CONFLICT, Json(json!({ "error": format!("{why}. Give it less memory, or make room on this node first") }))).into_response();
        }
    }

    let job = Job {
        id: format!("imp-{}", &uuid::Uuid::new_v4().to_string()[..8]),
        image: req.image.clone(),
        name: req.name.trim().to_string(),
        stage: Stage::Converting,
        format: Some(info.format.as_str().into()),
        done_bytes: 0,
        total_bytes: info.virtual_size,
        written_bytes: None,
        vm_id: None,
        error: None,
        started_at: chrono::Utc::now(),
        finished_at: None,
    };
    jobs().lock().unwrap().insert(job.id.clone(), job.clone());
    info!("import {}: {} ({}, {} bytes) as {}", job.id, job.image, info.format.as_str(), info.virtual_size, job.name);

    let id = job.id.clone();
    tokio::spawn(async move {
        if let Err(e) = run(&id, source, req).await {
            warn!("import {id} failed: {e}");
            update(&id, |j| {
                j.stage = Stage::Failed;
                j.error = Some(e);
                j.finished_at = Some(chrono::Utc::now());
            });
        }
    });
    (StatusCode::ACCEPTED, Json(json!(job))).into_response()
}

async fn run(job_id: &str, source: PathBuf, req: ImportRequest) -> Result<(), String> {
    let vm_id = new_vm_id();
    let dir = VmState::dir(&vm_id);
    let disk = dir.join("disk.img");
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;

    // The conversion is plain blocking file work; keep it off the async threads.
    let (id, out) = (job_id.to_string(), disk.clone());
    let converted = tokio::task::spawn_blocking(move || {
        caiman_bridge::import_disk(&source, &out, |done, total| {
            update(&id, |j| {
                j.done_bytes = done;
                j.total_bytes = total;
            })
        })
    })
    .await
    .map_err(|e| format!("the conversion stopped unexpectedly: {e}"))
    .and_then(|r| r.map_err(|e| e.to_string()));

    let stats = match converted {
        Ok((_, stats)) => stats,
        Err(e) => {
            // Half a disk is worse than none.
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
    };
    update(job_id, |j| {
        j.stage = Stage::Creating;
        j.done_bytes = stats.virtual_size;
        j.written_bytes = Some(stats.written);
    });

    let create = CreateVmRequest {
        copies: None,
        network: None,
        ip: None,
        more_networks: vec![],
        node: None,
        storage: None,
        name: req.name.trim().to_string(),
        cpus: req.cpus,
        mem_mib: req.mem_mib.or(Some(2048)),
        kernel: None,
        initrd: None,
        // An imported machine boots from its own disk, as it did at home.
        firmware: Some(req.firmware.unwrap_or_else(|| "default".into())),
        disk_bus: req.disk_bus,
        net_model: req.net_model,
        root_password: req.root_password,
        ssh_keys: req.ssh_keys,
        disk: None,
        base_image: None,
        uplink: None,
        cmdline: None,
        labels: Some(HashMap::from([("caiman.imported-from".to_string(), req.image.clone())])),
        net_mode: req.net_mode,
        nested_virt: None,
        display: req.display,
        clock: req.clock,
        disk_gib: None,
        clone_of: None,
        clone_disks: vec![],
        clone_takes: false,
        groups: vec![],
        placed_because: None,
        tenant: None,
        force: false,
        arriving: None,
    };
    let node = sysinfo::System::host_name().unwrap_or_else(|| "node".into());
    let prepared = PreparedDisk { vm_id: vm_id.clone(), path: disk.to_string_lossy().into_owned() };
    match spawn_vm_on(create, &node, Some(prepared)).await {
        Ok(vm) => {
            info!("import {job_id}: virtual machine {} created", vm.id);
            update(job_id, |j| {
                j.stage = Stage::Done;
                j.vm_id = Some(vm.id.clone());
                j.finished_at = Some(chrono::Utc::now());
            });
            Ok(())
        }
        Err(e) => {
            // Leave nothing of a machine that never existed.
            let _ = std::fs::remove_dir_all(&dir);
            for ext in ["pty", "vmm.log"] {
                let _ = std::fs::remove_file(dir.with_extension(ext));
            }
            Err(format!("the disk was converted but the virtual machine could not be created: {e:#}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-api-import-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("imports")).unwrap();
        dir
    }

    #[test]
    fn an_image_is_a_plain_file_name_inside_the_import_directory() {
        let root = scratch("resolve");
        let imports = root.join("imports");
        std::fs::write(imports.join("disk.qcow2"), b"x").unwrap();
        std::fs::write(root.join("secret"), b"not yours").unwrap();
        std::os::unix::fs::symlink(root.join("secret"), imports.join("link.raw")).unwrap();
        std::fs::create_dir(imports.join("folder")).unwrap();

        assert!(resolve_image(&imports, "disk.qcow2").is_ok());
        for name in ["", "../secret", "/etc/hostname", "a/b", ".hidden", "link.raw", "folder", "missing.raw", "disk.qcow2\0"] {
            assert!(resolve_image(&imports, name).is_err(), "{name:?} was accepted");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_list_says_what_each_file_is_and_why_one_cannot_be_imported() {
        let root = scratch("list");
        let imports = root.join("imports");
        std::fs::write(imports.join("b-plain.raw"), vec![0u8; 4096]).unwrap();
        let mut vmdk = b"KDMV\x01\x00\x00\x00".to_vec();
        vmdk.resize(4096, 0);
        std::fs::write(imports.join("a-vmware.vmdk"), vmdk).unwrap();
        std::fs::write(imports.join(".partial"), b"x").unwrap();

        let files = files_in(&imports);
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a-vmware.vmdk", "b-plain.raw"]);
        assert!(files[0].format.is_none() && files[0].error.as_deref().unwrap().contains("VMDK"));
        assert_eq!(files[1].format.as_deref(), Some("raw"));
        assert_eq!(files[1].virtual_size_bytes, Some(4096));
        assert!(files_in(&root.join("not-there")).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
}
