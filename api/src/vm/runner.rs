//! vm/runner.rs -- spawn and manage caiman-vmm processes
//! v1.1.0: integra caiman-cni para red automatica (NAT/bridge)

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::os::unix::process::CommandExt;
use std::os::unix::fs::OpenOptionsExt;
use anyhow::{Context, Result};
use tokio::process::Command;
use tracing::{info, warn};
use chrono::Utc;
use uuid::Uuid;

use super::state::{VmState, VmStatus, STATE_DIR};

pub const VMM_BINARY: &str = "caiman-vmm";
pub const CNI_BINARY: &str = "caiman-cni";

/// Build the kernel cmdline for a managed VM.
///
/// Preserves the existing boot model per call site:
/// - root_disk: add root=/dev/vda rootfstype=ext4 (disk-boot). initrd-based VMs pass false.
/// - has_disk:  announce the virtio-blk device (:6).
/// - ip_config: NAT config from CNI; empty string when not applicable.
///
/// virtio-net (:5) is always announced: every API-managed VM gets a CNI tap.
fn build_vm_cmdline(root_disk: bool, has_disk: bool, ip_config: &str) -> String {
    let mut p: Vec<String> = vec![
        "earlycon=uart8250,io,0x3f8,115200n8".to_string(),
        "console=ttyS0,115200".to_string(),
    ];
    if root_disk {
        p.push("root=/dev/vda".to_string());
        p.push("rootfstype=ext4".to_string());
    }
    p.push("rw".to_string());
    p.push("reboot=k".to_string());
    p.push("panic=1".to_string());
    p.push("virtio_mmio.device=0x1000@0xd0000000:5".to_string()); // virtio-net
    if has_disk {
        p.push("virtio_mmio.device=0x1000@0xd0010000:6".to_string()); // virtio-blk
    }
    if !ip_config.is_empty() {
        p.push(ip_config.to_string());
        p.push("nameserver=1.1.1.1".to_string());
    }
    p.join(" ")
}

/// Firmware used when a request asks for `"default"`.
pub const FIRMWARE_DIR: &str = "/var/lib/caiman/firmware";
/// Firmware images by preference: the one Caiman builds, then the upstream
/// CloudHv build nodes set up by hand may still have.
const DEFAULT_FIRMWARE_NAMES: [&str; 2] = ["CAIMAN-UEFI.fd", "CLOUDHV.fd"];
/// For guests whose boot loader predates UEFI memory protection (RHEL 8).
const COMPAT_FIRMWARE_NAME: &str = "CAIMAN-UEFI-compat.fd";

/// The MAC of a VM's network card: locally administered, with the 32 bits of
/// the VM id as its last four octets (an id is `vm-` plus eight hex digits).
/// caiman-vmm is told this address, so what the API records, what the guest
/// sees and what the cloud-init seed matches on are the same thing.
fn mac_for(id: &str) -> String {
    let hex = id.trim_start_matches("vm-");
    let bits = match u32::from_str_radix(hex, 16) {
        Ok(bits) if hex.len() == 8 => bits,
        // Not one of our ids: spread whatever it is over the same 32 bits.
        _ => id.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193)),
    };
    let b = bits.to_be_bytes();
    format!("02:ca:{:02x}:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2], b[3])
}

fn is_valid_mac(mac: &str) -> bool {
    let parts: Vec<&str> = mac.split(':').collect();
    parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && u8::from_str_radix(p, 16).is_ok())
}

/// Files a request may name (kernel, initrd, disk, firmware) must live in
/// Caiman's own data directory. The VMM runs as root: without this a
/// request could boot, or attach as a disk, any file on the host.
const DATA_ROOT: &str = "/var/lib/caiman";

fn checked_path(what: &str, path: &str) -> Result<()> {
    use std::path::{Component, Path};
    let p = Path::new(path);
    let plain = p.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    anyhow::ensure!(
        p.is_absolute() && plain && p.starts_with(DATA_ROOT),
        "{what} must be a path under {DATA_ROOT}"
    );
    Ok(())
}

/// A base image is named, not located: it is looked up in the image store.
fn checked_image_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    anyhow::ensure!(ok, "base image must be a file name in the image store");
    Ok(())
}

/// Check a requested device model against the ones caiman-vmm offers.
/// `None` means the default (virtio), which is not passed on at all.
fn device_choice(what: &str, requested: Option<&str>, emulated: &str, firmware: bool) -> Result<Option<String>> {
    match requested {
        None | Some("virtio") => Ok(None),
        Some(m) if m == emulated => {
            // A host-kernel boot describes its devices on the kernel command
            // line, which only knows the virtio ones.
            anyhow::ensure!(firmware, "{what} \"{m}\" needs firmware boot");
            Ok(Some(m.to_string()))
        }
        Some(other) => anyhow::bail!("unknown {what} \"{other}\" (use \"virtio\" or \"{emulated}\")"),
    }
}

/// Arguments that select emulated devices in place of the virtio defaults.
fn device_args(disk_bus: Option<&str>, net_model: Option<&str>) -> Vec<String> {
    let mut a = Vec::new();
    if let Some(bus) = disk_bus {
        a.extend(["--disk-bus".to_string(), bus.to_string()]);
    }
    if let Some(model) = net_model {
        a.extend(["--net-model".to_string(), model.to_string()]);
    }
    a
}

fn seed_dir_for(id: &str) -> String {
    format!("/var/lib/caiman/vms/{id}/seed")
}

/// Turn what a request says about firmware into a file: `"default"`,
/// `"compat"`, or a path of the caller's choosing.
fn resolve_firmware(requested: &str) -> String {
    resolve_firmware_in(std::path::Path::new(FIRMWARE_DIR), requested)
}

fn resolve_firmware_in(dir: &std::path::Path, requested: &str) -> String {
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    match requested {
        "" | "default" => DEFAULT_FIRMWARE_NAMES
            .iter()
            .find(|name| dir.join(name).is_file())
            // None present: name the preferred one, so the error says which
            // file is missing.
            .map_or_else(|| path(DEFAULT_FIRMWARE_NAMES[0]), |name| path(name)),
        "compat" => path(COMPAT_FIRMWARE_NAME),
        other => other.to_string(),
    }
}

/// The part of the caiman-vmm command line that decides how the guest boots.
///
/// With firmware the guest brings its own bootloader, kernel and command
/// line, so none of the host-side ones are passed (caiman-vmm rejects the
/// combination) and the disk is mandatory.
fn boot_args(
    firmware: Option<&str>,
    kernel: &str,
    initrd: &str,
    cmdline: &str,
    disk: Option<&str>,
    seed_dir: Option<&str>,
) -> Result<Vec<String>> {
    let mut a: Vec<String> = Vec::new();
    match firmware {
        Some(fw) => {
            let disk = disk.context("firmware boot needs a disk")?;
            a.extend(["--firmware".into(), fw.into(), "--disk".into(), disk.into()]);
            if let Some(seed) = seed_dir {
                a.extend(["--cloud-init".into(), seed.into()]);
            }
        }
        None => {
            a.extend(["--kernel".into(), kernel.into()]);
            a.extend(["--cmdline".into(), cmdline.into()]);
            a.extend(["--initrd".into(), initrd.into()]);
            if let Some(d) = disk {
                a.extend(["--disk".into(), d.into()]);
            }
        }
    }
    Ok(a)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateVmRequest {
    pub name:       String,
    pub cpus:       Option<u8>,
    pub mem_mib:    Option<u64>,
    pub kernel:     Option<String>,
    pub initrd:     Option<String>,
    /// Boot the VM from its own disk through this firmware instead of a
    /// host-provided kernel. Either a path or `"default"`.
    pub firmware:   Option<String>,
    /// Firmware boot only: "virtio" (default) or "nvme". NVMe is what guests
    /// without virtio drivers, Windows above all, can boot from.
    pub disk_bus:   Option<String>,
    /// Firmware boot only: "virtio" (default) or "e1000".
    pub net_model:  Option<String>,
    /// Firmware boot only: root password to set in the guest at first boot.
    pub root_password: Option<String>,
    /// Firmware boot only: SSH public keys authorized for root.
    pub ssh_keys:   Option<Vec<String>>,
    pub disk:       Option<String>,
    pub base_image: Option<String>,
    pub uplink:    Option<String>,
    pub cmdline:   Option<String>,
    pub labels:    Option<HashMap<String, String>>,
    /// Network mode: "nat" (default) | "bridge" | "none"
    pub net_mode:  Option<String>,
}

// ── CNI integration ───────────────────────────────────────────────────────

/// Call caiman-cni ADD to setup network for a VM
/// Returns the TAP interface name and IP config string
async fn cni_add(vm_id: &str, net_mode: &str, uplink: &str) -> Result<(String, String)> {
    let tap_name = format!("caim{}", &vm_id[vm_id.len().saturating_sub(8)..]);

    let output = Command::new(CNI_BINARY)
        .env("CNI_COMMAND",     "ADD")
        .env("CNI_CONTAINERID", vm_id)
        .env("CNI_IFNAME",      "eth0")
        .env("CNI_NETNS",       "")
        .env("CNI_PATH",        "/usr/local/bin")
        .env("CAIMAN_NET_MODE", net_mode)
        .env("CAIMAN_UPLINK",   uplink)
        .output().await;

    match output {
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            // Extract CAIMAN_IP_CONFIG from stderr
            let ip_config = stderr.lines()
                .find(|l| l.starts_with("CAIMAN_IP_CONFIG="))
                .map(|l| l.trim_start_matches("CAIMAN_IP_CONFIG=").to_string())
                .unwrap_or_default();
            info!("CNI ADD: tap={tap_name} ip_config={ip_config}");
            Ok((tap_name, ip_config))
        }
        Err(e) => {
            warn!("caiman-cni not found, using fallback tap: {e}");
            // Fallback: create tap manually
            let _ = tokio::process::Command::new("ip")
                .args(["tuntap", "add", "dev", &tap_name, "mode", "tap"])
                .status().await;
            let _ = tokio::process::Command::new("ip")
                .args(["link", "set", &tap_name, "up"])
                .status().await;
            Ok((tap_name, String::new()))
        }
    }
}

/// Call caiman-cni DEL to cleanup network
async fn cni_del(vm_id: &str) {
    let _ = Command::new(CNI_BINARY)
        .env("CNI_COMMAND",     "DEL")
        .env("CNI_CONTAINERID", vm_id)
        .env("CNI_IFNAME",      "eth0")
        .env("CNI_NETNS",       "")
        .output().await;
    info!("CNI DEL: vm={vm_id}");
}

// ── VM lifecycle ──────────────────────────────────────────────────────────

/// Spawn caiman-vmm and return the VM state with PID
pub async fn spawn_vm(req: CreateVmRequest, node_name: &str) -> Result<VmState> {
    spawn_vm_on(req, node_name, None).await
}

/// A disk prepared for a virtual machine before it exists: an import puts
/// the converted disk in place first and creates the machine around it.
pub struct PreparedDisk {
    pub vm_id: String,
    pub path:  String,
}

/// A fresh identifier for a virtual machine.
pub fn new_vm_id() -> String {
    format!("vm-{}", &Uuid::new_v4().to_string()[..8])
}

pub async fn spawn_vm_on(req: CreateVmRequest, node_name: &str, prepared: Option<PreparedDisk>) -> Result<VmState> {
    for (what, path) in [("kernel", &req.kernel), ("initrd", &req.initrd), ("disk", &req.disk)] {
        if let Some(path) = path {
            checked_path(what, path)?;
        }
    }
    if let Some(fw) = req.firmware.as_deref().filter(|f| !matches!(*f, "" | "default" | "compat")) {
        checked_path("firmware", fw)?;
    }
    if let Some(image) = &req.base_image {
        checked_image_name(image)?;
    }
    let id      = prepared.as_ref().map(|p| p.vm_id.clone()).unwrap_or_else(new_vm_id);
    let cpus    = req.cpus.unwrap_or(1);
    let mem_mib = req.mem_mib.unwrap_or(256);
    let kernel  = req.kernel.clone().unwrap_or_else(|| "/var/lib/caiman/kernels/vmlinuz-alpine".into());
    // Create per-VM disk from base image
    let base = req.base_image.clone()
        .unwrap_or_else(|| "caiman-base-1.0.img".to_string());
    let firmware = req.firmware.as_deref().map(resolve_firmware);
    let disk_bus = device_choice("disk bus", req.disk_bus.as_deref(), "nvme", firmware.is_some())?;
    let net_model = device_choice("network model", req.net_model.as_deref(), "e1000", firmware.is_some())?;
    let disk = match prepared.map(|p| Ok(p.path)).unwrap_or_else(|| VmState::create_disk(&id, &base)) {
        Ok(path) => Some(path),
        // A firmware guest boots from its own disk: there is no shared fallback.
        Err(e) if firmware.is_some() => {
            return Err(e).with_context(|| format!("cloning base image {base} for firmware boot"));
        }
        Err(e) => {
            warn!("Failed to clone base image {base}: {e} -- using shared disk");
            req.disk.clone().or_else(|| Some("/var/lib/caiman/kernels/caiman-rootfs.img".into()))
        }
    };
    let initrd  = req.initrd.clone().unwrap_or_else(|| "/var/lib/caiman/kernels/caiman-initrd.img".into());
    let uplink  = req.uplink.clone().unwrap_or_else(detect_uplink);
    let net_mode = req.net_mode.clone().unwrap_or_else(|| "nat".into());

    let mac = mac_for(&id);

    // 1. Setup network via CNI
    let (tap_name, ip_config) = cni_add(&id, &net_mode, &uplink).await?;

    // 2. Write initial state
    let disk_id = disk.as_ref().map(|d| {
        format!("disk-{}", &uuid::Uuid::new_v4().to_string()[..8])
    });

    let mut state = VmState {
        id:            id.clone(),
        name:          req.name.clone(),
        status:        VmStatus::Booting,
        pid:           None,
        cpus,
        mem_mib,
        node_name:     node_name.to_string(),
        kernel:        kernel.clone(),
        initrd:        Some(initrd.clone()),
        firmware:      firmware.clone(),
        disk_bus:      disk_bus.clone(),
        net_model:     net_model.clone(),
        disk_path:     disk.clone(),
        base_image:    disk.clone(),
        disk_size_gib: None,
        volumes:       vec![],
        ip:            None,
        tap:           Some(tap_name.clone()),
        pty:           None,
        console_log:   None,
        power_state:   "Booting".to_string(),
        task_state:    None,
        flavor:        None,
        hypervisor:    "caiman-vmm".to_string(),
        zone: "caiman-zone-1".to_string(),
        autostart:     false,
        project_id:    None,
        user_id:       None,
        security_groups: vec![],
        launched_at:   None,
        terminated_at: None,
        uuid:          uuid::Uuid::new_v4().to_string(),
        net_mode:      Some(net_mode.clone()),
        mac:           mac.clone(),
        uplink:        uplink.clone(),
        labels:        req.labels.unwrap_or_default(),
        created_at:    Utc::now(),
        started_at:    None,
        cpu_usage_pct: 0.0,
        mem_used_mib:  0,
        net_rx_mbps:   0.0,
        net_tx_mbps:   0.0,
        uptime_secs:   0,
    };
    state.save()?;

    // 3. Build cmdline -- inject IP config if CNI provided it
    // Use caller-provided cmdline as-is; otherwise derive it from the VM's devices.
    // Preserves prior behavior: networked VMs are initrd-based (no root=), the
    // diskless-network fallback boots root=/dev/vda directly. virtio-net is now
    // always announced so the guest can see its CNI-provided interface.
    let cmdline = if let Some(ref cl) = req.cmdline {
        cl.clone()
    } else {
        let root_disk = ip_config.is_empty();
        build_vm_cmdline(root_disk, disk.is_some(), &ip_config)
    };

    // A firmware guest takes no command line from us: its address, name and
    // credentials go on the cloud-init seed disk instead.
    let seed_dir = match firmware {
        Some(_) => {
            let dir = seed_dir_for(&id);
            super::seed::write(std::path::Path::new(&dir), &super::seed::SeedSpec {
                instance_id:   id.clone(),
                hostname:      super::seed::hostname_from(&req.name),
                mac:           mac.clone(),
                net:           super::seed::parse_ip_config(&ip_config),
                root_password: req.root_password.clone(),
                ssh_keys:      req.ssh_keys.clone().unwrap_or_default(),
            })?;
            Some(dir)
        }
        None => None,
    };

    // 4. Spawn caiman-vmm with correct TAP
    let mut cmd = Command::new(VMM_BINARY);
    cmd.arg("--mem-mib").arg(mem_mib.to_string())
        .arg("--cpus").arg(cpus.to_string())
        .arg("--tap").arg(&tap_name)
        .arg("--uplink").arg(&uplink)
        .arg("--vm-id").arg(&id)
        .arg("--vm-name").arg(&req.name)
        .arg("--mac").arg(&mac)
        .arg("--uuid").arg(&state.uuid)
        .args(device_args(disk_bus.as_deref(), net_model.as_deref()))
        .args(boot_args(firmware.as_deref(), &kernel, &initrd, &cmdline, disk.as_deref(), seed_dir.as_deref())?);

    // Create PTY for serial console -- gives shell a real TTY
    let log_path = format!("/var/lib/caiman/vms/{id}/console.log");
    let err_path = format!("{STATE_DIR}/{id}.vmm.log");
    let log_stderr = std::fs::File::create(&err_path)
        .with_context(|| format!("creating vmm log {err_path}"))?;

    // Open PTY master/slave
    let pty_master = std::fs::OpenOptions::new()
        .read(true).write(true)
        .open("/dev/ptmx")
        .context("opening /dev/ptmx")?;

    // Grant and unlock PTY
    unsafe {
        let fd = std::os::unix::io::AsRawFd::as_raw_fd(&pty_master);
        libc::grantpt(fd);
        libc::unlockpt(fd);
        // Get slave PTY name and save it
        let slave_name = std::ffi::CStr::from_ptr(libc::ptsname(fd)).to_str().unwrap_or("").to_string();
        std::fs::write(&log_path, format!("PTY:{}
", slave_name))
            .with_context(|| format!("writing pty path to {log_path}"))?;
        // Save pty master fd for WebSocket streaming
        let pty_link = format!("{STATE_DIR}/{id}.pty");
        let _ = std::os::unix::fs::symlink(&slave_name, &pty_link);
        // Store PTY path -- will be saved to state after spawn
    }

    // Use PTY slave as stdout for VMM
    let pty_slave = {
        let fd = std::os::unix::io::AsRawFd::as_raw_fd(&pty_master);
        let slave_name = unsafe {
            std::ffi::CStr::from_ptr(libc::ptsname(fd)).to_str().unwrap_or("/dev/null").to_string()
        };
        std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(&slave_name)
            .unwrap_or_else(|_| std::fs::File::create("/dev/null").unwrap())
    };
    let pty_slave2 = pty_slave.try_clone()?;

    cmd.stdout(pty_slave).stderr(log_stderr).stdin(pty_slave2).kill_on_drop(false).process_group(0);
    unsafe {
        cmd.pre_exec(|| {
            // Become session leader, detach from controlling terminal
            libc::setsid();
            // Ignore SIGHUP from parent
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            // Ignore TTY signals so we don't get stopped on background read/write
            libc::signal(libc::SIGTTIN, libc::SIG_IGN);
            libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            Ok(())
        })
    };

    // Console socket bridge -- bidirectional PTY <-> Unix socket
    {
        use std::os::unix::io::IntoRawFd;
        let pty_fd = pty_master.into_raw_fd();
        let sock_path = format!("/var/lib/caiman/vms/{id}/console.sock");
        let _ = std::fs::remove_file(&sock_path);

        // broadcast: PTY output -> all connected WS clients
        let (bcast_tx, _bcast_init) = tokio::sync::broadcast::channel::<Vec<u8>>(256);
        let bcast_tx_reader = bcast_tx.clone();

        // ring buffer: last 64KB for late joiners
        let ringbuf: Arc<Mutex<std::collections::VecDeque<u8>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::with_capacity(65536)));
        let ringbuf_writer = Arc::clone(&ringbuf);

        // mpsc: client keystrokes -> PTY write thread
        let (write_tx, write_rx) = std::sync::mpsc::channel::<Vec<u8>>();

        // Thread: blocking PTY read -> broadcast + ringbuf
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            loop {
                let n = unsafe {
                    libc::read(pty_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                };
                if n <= 0 { break; }
                let chunk = &buf[..n as usize];
                // Always append to ring buffer regardless of receivers
                if let Ok(mut rb) = ringbuf_writer.lock() {
                    for &b in chunk {
                        if rb.len() >= 65536 { rb.pop_front(); }
                        rb.push_back(b);
                    }
                }
                // Ignore send errors -- no receivers yet is fine
                let _ = bcast_tx_reader.send(chunk.to_vec());
            }
        });

        // Thread: mpsc -> blocking PTY write
        std::thread::spawn(move || {
            for data in write_rx {
                unsafe {
                    libc::write(pty_fd, data.as_ptr() as *const libc::c_void, data.len());
                }
            }
        });

        // Task: Unix socket listener -- one slot per WS client
        tokio::spawn(async move {
            use tokio::net::UnixListener;
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let Ok(listener) = UnixListener::bind(&sock_path) else { return };

            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let (mut srx, mut stx) = tokio::io::split(stream);
                let mut brx = bcast_tx.subscribe();
                let wtx = write_tx.clone();
                let rb = Arc::clone(&ringbuf);

                // PTY output -> socket (send backlog first, then live)
                tokio::spawn(async move {
                    // Drain ring buffer first
                    let backlog: Vec<u8> = rb.lock()
                        .map(|r| r.iter().copied().collect())
                        .unwrap_or_default();
                    if !backlog.is_empty() {
                        if stx.write_all(&backlog).await.is_err() { return; }
                    }
                    // Then live stream
                    loop {
                        match brx.recv().await {
                            Ok(data) => { if stx.write_all(&data).await.is_err() { break; } }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(_) => break,
                        }
                    }
                });

                // Socket input -> PTY
                tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    loop {
                        match srx.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => { let _ = wtx.send(buf[..n].to_vec()); }
                        }
                    }
                });
            }
        });
    }

    let mut child = cmd.spawn()
        .with_context(|| format!("spawning {VMM_BINARY}"))?;

    let pid = child.id().unwrap_or(0);
    info!("VM {} started: pid={} name={} tap={} net={}", id, pid, req.name, tap_name, net_mode);

    state.status     = VmStatus::Active;
    state.pid        = Some(pid);
    state.power_state = "Running".to_string();
    state.launched_at = Some(Utc::now());
    state.pty        = Some(format!("{STATE_DIR}/{id}.pty"));
    state.started_at = Some(Utc::now());
    // Extract IP from ip_config
    if !ip_config.is_empty() {
        state.ip = ip_config.splitn(2, '=').nth(1)
            .and_then(|s| s.splitn(2, ':').next())
            .map(|s| s.to_string());
    }
    state.save()?;

    // Reap the child to avoid zombies and reconcile state on exit.
    let reap_id = id.to_string();
    tokio::spawn(async move {
        match child.wait().await {
            Ok(s)  => info!("VM {reap_id} process exited: {s}"),
            Err(e) => warn!("VM {reap_id} wait error: {e}"),
        }
        if let Ok(mut st) = VmState::load(&reap_id) {
            st.status      = VmStatus::ShutOff;
            st.power_state = "Stopped".to_string();
            st.pid         = None;
            let _ = st.save();
        }
    });
    Ok(state)
}


/// Restart an existing VM using its saved state (same id, disk, tap, mac)
pub async fn restart_vm(id: &str, node_name: &str) -> Result<VmState> {
    let mut state = VmState::load(id)?;

    // Check not already running
    if let Some(pid) = state.pid {
        let alive = unsafe { libc::kill(pid as i32, 0) == 0 };
        if alive {
            anyhow::bail!("VM {id} is already running (pid={pid})");
        }
    }

    let kernel   = state.kernel.clone();
    let initrd   = state.initrd.clone().unwrap_or_else(|| "/var/lib/caiman/kernels/caiman-initrd.img".into());
    let disk     = state.disk_path.clone();
    let tap      = state.tap.clone().unwrap_or_else(|| format!("caim{}", &id[id.len().saturating_sub(8)..]));
    let uplink   = state.uplink.clone();
    let net_mode = state.net_mode.clone().unwrap_or_else(|| "nat".into());
    let cpus     = state.cpus;
    let mem_mib  = state.mem_mib;

    // Recreate tap if gone
    let tap_exists = std::path::Path::new(&format!("/sys/class/net/{tap}")).exists();
    let mut ip_config = String::new();
    if !tap_exists {
        let (_new_tap, ipc) = cni_add(id, &net_mode, &uplink).await?;
        ip_config = ipc;
        if !ip_config.is_empty() {
            state.ip = ip_config.splitn(2, '=').nth(1)
                .and_then(|s| s.splitn(2, ':').next())
                .map(|s| s.to_string());
        }
    }

    // initrd-based restart: no root= (initrd mounts /dev/vda); now announces
    // virtio-net (:5) and carries ip_config when the tap was recreated.
    let cmdline = build_vm_cmdline(false, disk.is_some(), &ip_config);

    // VMs created by older builds recorded an address the VMM never used
    // (and not always a well-formed one); give those a real one now.
    if !is_valid_mac(&state.mac) {
        state.mac = mac_for(id);
    }

    // The seed written at creation is handed over again: same instance id, so
    // cloud-init does not redo its first-boot work, and the guest keeps
    // finding the datasource it was configured from.
    let seed_dir = Some(seed_dir_for(id)).filter(|d| {
        state.firmware.is_some() && std::path::Path::new(d).join("user-data").is_file()
    });

    let mut cmd = Command::new(VMM_BINARY);
    cmd.arg("--mem-mib").arg(mem_mib.to_string())
        .arg("--cpus").arg(cpus.to_string())
        .arg("--tap").arg(&tap)
        .arg("--uplink").arg(&uplink)
        .arg("--vm-id").arg(id)
        .arg("--vm-name").arg(&state.name)
        .arg("--mac").arg(&state.mac)
        .arg("--uuid").arg(&state.uuid)
        .args(device_args(state.disk_bus.as_deref(), state.net_model.as_deref()))
        .args(boot_args(state.firmware.as_deref(), &kernel, &initrd, &cmdline, disk.as_deref(), seed_dir.as_deref())?);

    let vm_dir   = format!("/var/lib/caiman/vms/{id}");
    let log_path = format!("{vm_dir}/console.log");
    let err_path = format!("{STATE_DIR}/{id}.vmm.log");
    let log_stderr = std::fs::File::create(&err_path)?;

    let pty_master = std::fs::OpenOptions::new()
        .read(true).write(true)
        .open("/dev/ptmx")
        .context("opening /dev/ptmx")?;

    unsafe {
        let fd = std::os::unix::io::AsRawFd::as_raw_fd(&pty_master);
        libc::grantpt(fd);
        libc::unlockpt(fd);
        let slave_name = std::ffi::CStr::from_ptr(libc::ptsname(fd)).to_str().unwrap_or("").to_string();
        std::fs::write(&log_path, format!("PTY:{}
", slave_name))?;
        let pty_link = format!("{STATE_DIR}/{id}.pty");
        let _ = std::fs::remove_file(&pty_link);
        let _ = std::os::unix::fs::symlink(&slave_name, &pty_link);
    }

    let pty_slave = {
        let fd = std::os::unix::io::AsRawFd::as_raw_fd(&pty_master);
        let slave_name = unsafe {
            std::ffi::CStr::from_ptr(libc::ptsname(fd)).to_str().unwrap_or("/dev/null").to_string()
        };
        std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(&slave_name)
            .unwrap_or_else(|_| std::fs::File::create("/dev/null").unwrap())
    };
    let pty_slave2 = pty_slave.try_clone()?;
    cmd.stdout(pty_slave).stderr(log_stderr).stdin(pty_slave2).kill_on_drop(false).process_group(0);
    unsafe {
        cmd.pre_exec(|| {
            // Become session leader, detach from controlling terminal
            libc::setsid();
            // Ignore SIGHUP from parent
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            // Ignore TTY signals so we don't get stopped on background read/write
            libc::signal(libc::SIGTTIN, libc::SIG_IGN);
            libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            Ok(())
        })
    };

    // Console socket bridge
    {
        use std::os::unix::io::IntoRawFd;
        let pty_fd = pty_master.into_raw_fd();
        let sock_path = format!("{vm_dir}/console.sock");
        let _ = std::fs::remove_file(&sock_path);

        let (bcast_tx, _) = tokio::sync::broadcast::channel::<Vec<u8>>(256);
        let bcast_tx_reader = bcast_tx.clone();
        let ringbuf: Arc<Mutex<std::collections::VecDeque<u8>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::with_capacity(65536)));
        let ringbuf_writer = Arc::clone(&ringbuf);
        let (write_tx, write_rx) = std::sync::mpsc::channel::<Vec<u8>>();

        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            loop {
                let n = unsafe { libc::read(pty_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n <= 0 { break; }
                let chunk = &buf[..n as usize];
                if let Ok(mut rb) = ringbuf_writer.lock() {
                    for &b in chunk { if rb.len() >= 65536 { rb.pop_front(); } rb.push_back(b); }
                }
                let _ = bcast_tx_reader.send(chunk.to_vec());
            }
        });
        std::thread::spawn(move || {
            for data in write_rx {
                unsafe { libc::write(pty_fd, data.as_ptr() as *const libc::c_void, data.len()); }
            }
        });
        tokio::spawn(async move {
            use tokio::net::UnixListener;
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let Ok(listener) = UnixListener::bind(&sock_path) else { return };
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let (mut srx, mut stx) = tokio::io::split(stream);
                let mut brx = bcast_tx.subscribe();
                let wtx = write_tx.clone();
                let rb = Arc::clone(&ringbuf);
                tokio::spawn(async move {
                    let backlog: Vec<u8> = rb.lock().map(|r| r.iter().copied().collect()).unwrap_or_default();
                    if !backlog.is_empty() { if stx.write_all(&backlog).await.is_err() { return; } }
                    loop {
                        match brx.recv().await {
                            Ok(data) => { if stx.write_all(&data).await.is_err() { break; } }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(_) => break,
                        }
                    }
                });
                tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    loop {
                        match srx.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => { let _ = wtx.send(buf[..n].to_vec()); }
                        }
                    }
                });
            }
        });
    }

    let mut child = cmd.spawn().with_context(|| format!("spawning {VMM_BINARY}"))?;
    let pid = child.id().unwrap_or(0);
    info!("VM {id} restarted: pid={pid}");

    state.status      = VmStatus::Active;
    state.pid         = Some(pid);
    state.power_state = "Running".to_string();
    state.launched_at = Some(Utc::now());
    state.started_at  = Some(Utc::now());
    state.pty         = Some(format!("{STATE_DIR}/{id}.pty"));
    state.node_name   = node_name.to_string();
    state.save()?;

    // Reap the child to avoid zombies and reconcile state on exit.
    let reap_id = id.to_string();
    tokio::spawn(async move {
        match child.wait().await {
            Ok(s)  => info!("VM {reap_id} process exited: {s}"),
            Err(e) => warn!("VM {reap_id} wait error: {e}"),
        }
        if let Ok(mut st) = VmState::load(&reap_id) {
            st.status      = VmStatus::ShutOff;
            st.power_state = "Stopped".to_string();
            st.pid         = None;
            let _ = st.save();
        }
    });
    Ok(state)
}

/// Detect default network interface
fn detect_uplink() -> String {
    if let Ok(out) = std::process::Command::new("ip")
        .args(["route", "show", "default"]).output()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        if let Some(dev) = s.split_whitespace()
            .skip_while(|w| *w != "dev").nth(1)
        {
            return dev.to_string();
        }
    }
    for iface in &["eth0", "ens3", "enp3s0", "wlan0", "bond0"] {
        if std::path::Path::new(&format!("/sys/class/net/{iface}")).exists() {
            return iface.to_string();
        }
    }
    "eth0".to_string()
}

/// Send SIGTERM to a VM process (graceful stop)
pub fn stop_vm(state: &mut VmState) -> Result<()> {
    if let Some(pid) = state.pid {
        let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                anyhow::bail!("kill({pid}, SIGTERM): {err}");
            }
        }
        info!("VM {} sent SIGTERM to pid={}", state.id, pid);
    }
    state.status = VmStatus::ShutOff;
    state.pid    = None;
    state.save()
}

/// Send SIGKILL to a VM process (force stop)
pub fn kill_vm(state: &mut VmState) -> Result<()> {
    if let Some(pid) = state.pid {
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        info!("VM {} sent SIGKILL to pid={}", state.id, pid);
    }
    state.status = VmStatus::ShutOff;
    state.pid    = None;
    state.save()
}

/// Delete a VM and cleanup network
pub fn delete_vm(id: &str) -> Result<()> {
    VmState::delete(id)?;
    let log = format!("{STATE_DIR}/{id}.log");
    if std::path::Path::new(&log).exists() {
        std::fs::remove_file(&log)?;
    }
    info!("VM {id} deleted");
    Ok(())
}

#[cfg(test)]
mod boot_args_tests {
    use super::*;

    #[test]
    fn kernel_boot_keeps_the_arguments_it_always_had() {
        let a = boot_args(None, "/k", "/i", "console=ttyS0", Some("/d"), Some("/s")).unwrap();
        assert_eq!(a, ["--kernel", "/k", "--cmdline", "console=ttyS0", "--initrd", "/i", "--disk", "/d"]);
    }

    #[test]
    fn firmware_boot_passes_only_firmware_and_disk() {
        let a = boot_args(Some("/fw"), "/k", "/i", "console=ttyS0", Some("/d"), Some("/s")).unwrap();
        assert_eq!(a, ["--firmware", "/fw", "--disk", "/d", "--cloud-init", "/s"]);
    }

    #[test]
    fn firmware_boot_without_a_disk_is_refused() {
        assert!(boot_args(Some("/fw"), "/k", "/i", "", None, None).is_err());
    }

    #[test]
    fn a_vm_id_maps_to_a_well_formed_unique_mac() {
        assert_eq!(mac_for("vm-4c043917"), "02:ca:4c:04:39:17");
        assert_eq!(mac_for("vm-00000a0b"), "02:ca:00:00:0a:0b");
        assert!(is_valid_mac(&mac_for("something-else")));
        assert_ne!(mac_for("vm-4c043917"), mac_for("vm-4c043918"));
    }

    #[test]
    fn the_address_older_builds_recorded_is_recognised_as_broken() {
        assert!(!is_valid_mac("02:aa:bb:00:4c:0"));
        assert!(is_valid_mac("02:aa:bb:00:4c:00"));
    }

    #[test]
    fn virtio_is_the_default_and_is_not_passed_on() {
        assert_eq!(device_choice("disk bus", None, "nvme", false).unwrap(), None);
        assert_eq!(device_choice("disk bus", Some("virtio"), "nvme", false).unwrap(), None);
        assert!(device_args(None, None).is_empty());
    }

    #[test]
    fn emulated_devices_need_firmware_boot_and_a_known_name() {
        assert_eq!(device_choice("disk bus", Some("nvme"), "nvme", true).unwrap().as_deref(), Some("nvme"));
        assert!(device_choice("disk bus", Some("nvme"), "nvme", false).is_err());
        assert!(device_choice("network model", Some("rtl8139"), "e1000", true).is_err());
        // Whatever reaches the command line is one of two fixed words.
        assert!(device_choice("disk bus", Some("nvme --kernel /x"), "nvme", true).is_err());
        assert_eq!(device_args(Some("nvme"), Some("e1000")), ["--disk-bus", "nvme", "--net-model", "e1000"]);
    }

    #[test]
    fn request_paths_are_confined_to_the_data_directory() {
        assert!(checked_path("kernel", "/var/lib/caiman/kernels/vmlinuz-alpine").is_ok());
        for bad in [
            "/etc/shadow",
            "/var/lib/caiman/../../etc/shadow",
            "/var/lib/caimanx/disk.img",
            "var/lib/caiman/disk.img",
            "/dev/sda",
            "",
        ] {
            assert!(checked_path("disk", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn base_images_are_plain_file_names() {
        assert!(checked_image_name("debian-12.img").is_ok());
        assert!(checked_image_name("caiman-base-1.0.img").is_ok());
        for bad in ["../matrix/x.raw", "/etc/passwd", ".hidden", "a/b.img", "", "x y.img"] {
            assert!(checked_image_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn default_firmware_is_resolved() {
        let dir = std::env::temp_dir().join(format!("caiman-fw-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        // Nothing installed: the preferred name, so the failure is explicit.
        assert_eq!(resolve_firmware_in(&dir, "default"), at("CAIMAN-UEFI.fd"));
        std::fs::write(dir.join("CLOUDHV.fd"), b"x").unwrap();
        assert_eq!(resolve_firmware_in(&dir, "default"), at("CLOUDHV.fd"));
        std::fs::write(dir.join("CAIMAN-UEFI.fd"), b"x").unwrap();
        assert_eq!(resolve_firmware_in(&dir, ""), at("CAIMAN-UEFI.fd"));
        assert_eq!(resolve_firmware_in(&dir, "compat"), at("CAIMAN-UEFI-compat.fd"));
        assert_eq!(resolve_firmware_in(&dir, "/x/fw"), "/x/fw");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
