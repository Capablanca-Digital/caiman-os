//! vm/runner.rs -- spawn and manage caiman-vmm processes
//! v1.1.0: integra caiman-cni para red automatica (NAT/bridge)

use std::collections::HashMap;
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
/// Firmware images by preference: the one Caimanos builds, then the upstream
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
/// Caimanos's own data directory. The VMM runs as root: without this a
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

/// The disk bus and the network model a machine may be given, as they
/// are kept: nothing for virtio. Refused when the machine does not start
/// from its own disk and something other than virtio is asked.
pub fn devices_for(disk_bus: Option<&str>, net_model: Option<&str>, firmware: bool) -> Result<(Option<String>, Option<String>)> {
    Ok((device_choice("disk bus", disk_bus, "nvme", firmware)?, device_choice("network model", net_model, "e1000", firmware)?))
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

/// The cloud-init seed lives beside the disk, so it travels with it: on the
/// node for a local machine, on the shared store for a shared one. Of a
/// machine on a LUN, where there are no directories, this is the node's
/// copy of what its seed volume keeps (see `lvm::keep_seed`).
pub fn seed_dir_of(state: &VmState) -> String {
    seed_dir_for(&state.id, state.disk_path.as_deref())
}

fn seed_dir_for(id: &str, disk: Option<&str>) -> String {
    match disk.and_then(|d| std::path::Path::new(d).parent()) {
        Some(home) if home.ends_with(id) => home.join("seed").to_string_lossy().into_owned(),
        _ => format!("/var/lib/caiman/vms/{id}/seed"),
    }
}

/// What a request says the clock on a machine's board shows: nothing for
/// UTC ("utc", or nothing said), or a time zone by its name in the tz
/// database, as that database writes it.
pub fn clock_of(word: Option<&str>) -> Result<Option<String>> {
    match word.map(str::trim) {
        None | Some("") => Ok(None),
        Some(word) if word.eq_ignore_ascii_case("utc") => Ok(None),
        Some(word) => match word.parse::<chrono_tz::Tz>() {
            Ok(zone) => Ok(Some(zone.name().to_string())),
            Err(_) => anyhow::bail!("clock: {word} is not \"utc\" nor a time zone of the tz database (such as Europe/Madrid)"),
        },
    }
}

/// Where the time a guest sets its board clock to is kept between
/// starts: beside its disk, so that it is there for whichever node
/// starts the machine next when the disk is on a shared store.
fn clock_file_for(id: &str, disk: Option<&str>) -> String {
    match disk.and_then(|d| std::path::Path::new(d).parent()) {
        Some(home) if home.ends_with(id) => home.join("clock").to_string_lossy().into_owned(),
        _ => format!("/var/lib/caiman/vms/{id}/clock"),
    }
}

/// What the monitor is told about the machine's clock.
fn clock_args(id: &str, disk: Option<&str>, clock: Option<&str>) -> Vec<String> {
    let file = clock_file_for(id, disk);
    if let Some(home) = std::path::Path::new(&file).parent() {
        let _ = std::fs::create_dir_all(home);
    }
    vec!["--clock".into(), clock.unwrap_or("utc").into(), "--clock-file".into(), file]
}

/// Why a machine cannot have a screen, when it cannot: the screen is made
/// by the firmware, and a machine started straight from a kernel has none.
pub fn display_refused(display: bool, firmware: bool) -> Option<String> {
    (display && !firmware).then(|| "a screen needs firmware boot: the firmware is what makes it".to_string())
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

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateVmRequest {
    /// In a cluster: the member to create the machine on, by its address
    /// or the host in it. Left out, it is the node that was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node:       Option<String>,
    /// In a cluster: "shared" puts the disk on the shared store, so any
    /// member can run the machine; "local" keeps it on the node. Left out,
    /// it is shared when the cluster has a store this node can use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage:    Option<String>,
    /// On a replicated store: how many nodes keep a copy of its disk, 2
    /// or 3. Two when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copies:     Option<u8>,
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
    /// An external network to put it on, by name. Without one it goes
    /// behind its node's NAT.
    pub network:   Option<String>,
    /// A fixed address on that network; without one the guest asks DHCP.
    pub ip:        Option<String>,
    /// Networks of the site to give it a card more on, one each, beside
    /// its first card. Each asks its network's DHCP; a fixed address is
    /// given afterwards (`vm nic`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_networks: Vec<String>,
    /// Let the guest run virtual machines of its own (a Caimanos node inside a
    /// VM, for instance). Off unless asked for.
    pub nested_virt: Option<bool>,
    /// Give the machine a screen. Firmware boot only. Off unless asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<bool>,
    /// What the clock on its board shows: "utc" (the usual, what Linux
    /// expects) or a time zone such as "Europe/Madrid", whose wall clock
    /// it then shows (what Windows expects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<String>,
    /// Grow the VM's disk to this many GiB after cloning it from the base
    /// image. Never shrinks it. 4096 at most.
    pub disk_gib:  Option<u64>,
    /// A clone: the disk to copy instead of a base image. Set by this node
    /// for a machine of its own; never read from a request.
    #[serde(skip)]
    pub clone_of:  Option<String>,
    /// A clone: the disks beyond the first to copy beside it, in the
    /// order the guest is given them. Set by this node, as `clone_of`.
    #[serde(skip)]
    pub clone_disks: Vec<CloneDisk>,
    /// The disks to copy were written out for this machine alone (a
    /// backup restored): they are moved into place, not copied. Set by
    /// this node, as `clone_of`.
    #[serde(skip)]
    pub clone_takes: bool,
    /// A clone: the groups it is born in, for what may reach it: those
    /// of the machine it is made from. Set by this node; never read from
    /// a request, since who makes machines does not decide that.
    #[serde(skip)]
    pub groups: Vec<String>,
    /// Why this node: said by the node that chose it, when nobody named
    /// one, for the machine's history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_because: Option<String>,
    /// Make it even if its node is left past the cluster's limits of
    /// memory and processors. The cluster's administrator's to say.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
    /// The tenant it is made for. Set by the node that was asked, from
    /// who asked and never from what they sent, and carried to the node
    /// that makes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    /// A machine that comes from a linked cluster: what it keeps of what
    /// it was there. Set by this node, as `clone_of`.
    #[serde(skip)]
    pub arriving: Option<Arriving>,
}

/// What a machine that arrives from another cluster keeps: its
/// identifier (and with it its network card's address), its address on
/// the machines' own network, and that it is switched off.
#[derive(Debug, Clone, Default)]
pub struct Arriving {
    pub id: Option<String>,
    pub ip: Option<String>,
    /// What its first card is held to, as it was there.
    pub limit: Option<crate::limits::Limit>,
    /// Its cards beyond the first, each at the place it had: the
    /// network (or the networks of a trunk), the address when it keeps
    /// it, and what it is held to. Never a mirror: that was to a machine
    /// of the cluster it comes from.
    pub cards: Vec<crate::vm::state::ExtraNic>,
}

/// One disk beyond the first that a clone copies: the file to copy, and
/// what the new machine has it as.
#[derive(Debug, Clone)]
pub struct CloneDisk {
    pub source: String,
    /// "disk-1", "disk-2"...: the serial the guest finds it by.
    pub id: String,
    pub bytes: u64,
    pub cache: Option<String>,
}

// ── CNI integration ───────────────────────────────────────────────────────

/// Call caiman-cni ADD to setup network for a VM
/// Returns the TAP interface name and IP config string
///
/// `fixed_ip` is the address the cluster's record gave the machine; without
/// it caiman-cni picks one from this node's own pool.
async fn cni_add(
    vm_id: &str,
    net_mode: &str,
    uplink: &str,
    fixed_ip: Option<&str>,
    external: Option<&crate::networks::Attach>,
) -> Result<(String, String)> {
    let tap_name = format!("caim{}", &vm_id[vm_id.len().saturating_sub(8)..]);

    // A machine that is in a group never gets a tap its rules are not
    // waiting for.
    crate::firewall::before_tap(vm_id).await.map_err(|why| anyhow::anyhow!(why))?;

    let mut cni = Command::new(CNI_BINARY);
    if let Some(attach) = external {
        cni.env("CAIMAN_BRIDGE", &attach.bridge)
            .env("CAIMAN_VLAN", attach.vlan.map(|v| v.to_string()).unwrap_or_default())
            .env("CAIMAN_IP_CONFIG", &attach.ip_config);
    }
    let output = cni
        .env("CNI_COMMAND",     "ADD")
        .env("CNI_CONTAINERID", vm_id)
        .env("CNI_IFNAME",      "eth0")
        .env("CNI_NETNS",       "")
        .env("CNI_PATH",        "/usr/local/bin")
        .env("CAIMAN_NET_MODE", net_mode)
        .env("CAIMAN_UPLINK",   uplink)
        .env("CAIMAN_IP",       fixed_ip.unwrap_or(""))
        .output().await;

    match output {
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            // Extract CAIMAN_IP_CONFIG from stderr
            let ip_config = stderr.lines()
                .find(|l| l.starts_with("CAIMAN_IP_CONFIG="))
                .map(|l| l.trim_start_matches("CAIMAN_IP_CONFIG=").to_string())
                .unwrap_or_default();
            if let Some(attach) = external {
                // On an external network an empty answer is a machine that
                // asks DHCP. What must be there is its tap, on the bridge.
                if !std::path::Path::new(&format!("{}/{tap_name}/master", crate::networks::sys())).exists() {
                    let why = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it said nothing");
                    anyhow::bail!("the machine could not be put on the bridge {}: {}", attach.bridge, why.trim());
                }
            } else if ip_config.is_empty() && net_mode != "none" {
                // caiman-cni answers even when it failed; without this the
                // machine starts with no network and nothing says why.
                let why = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it said nothing");
                warn!("caiman-cni set up no network for {vm_id}: {}", why.trim());
            }
            info!("CNI ADD: tap={tap_name} ip_config={ip_config}");
            Ok((tap_name, ip_config))
        }
        Err(e) => {
            if let Some(attach) = external {
                anyhow::bail!("caiman-cni could not be run, so the machine cannot be put on the bridge {}: {e}", attach.bridge);
            }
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

/// Put a stopped machine on another network, or give it another address
/// on the one it is on. `network` None is the internal network; `ip` None
/// is whatever that network gives (one of the cluster's range inside, the
/// site's DHCP outside).
///
/// The address is claimed first, then the machine's connection is made
/// again as it is when a machine is created, and for a machine that reads
/// a seed the network part of the seed is written again. If the
/// connection cannot be made, the machine is left as it was.
pub async fn connect_anew(state: &mut VmState, network: Option<&str>, ip: Option<&str>) -> Result<Option<super::seed::Taken>> {
    let invalid = |why: String| crate::registry::Refusal::Invalid(why);
    let id = state.id.clone();
    if let Some(nic) = network.and_then(|name| state.nics.iter().find(|nic| nic.network == name)) {
        return Err(invalid(format!("{} has its card {} on the network {} already: a machine has one card on each network", state.name, nic.n, nic.network)).into());
    }
    // On an internal network with a name the machine always has an
    // address of its range: the one asked for, or the first nobody has.
    let mut claimed: Option<String> = None;
    let external = match network {
        None => None,
        Some(name) => {
            let found = crate::networks::find(name).await.ok_or_else(|| invalid(format!("there is no network named {name}")))?;
            if found.internal.is_some() {
                if let Some(ip) = ip {
                    crate::networks::attach(&found, Some(ip), crate::networks::carrier_for(&found).as_ref()).map_err(invalid)?;
                } else {
                    claimed = Some(crate::inner::claim(&id, &found).await.map_err(invalid)?);
                }
                // The network itself, on this node, before the card goes on it.
                if let Err(why) = crate::inner::ensure(&found).await {
                    if claimed != state.ip {
                        crate::registry::abandoned(&id, claimed.as_deref()).await;
                    }
                    return Err(anyhow::anyhow!(why));
                }
            }
            let carrier = crate::networks::carrier_for(&found);
            let attach = crate::networks::attach(&found, claimed.as_deref().or(ip), carrier.as_ref()).map_err(invalid)?;
            Some((found.name, attach))
        }
    };
    let ip = claimed.as_deref().or(ip);
    if let (None, Some(ip)) = (&external, ip) {
        let n = ip.parse::<std::net::Ipv4Addr>().map(u32::from).map_err(|_| invalid(format!("{ip} is not an IPv4 address")))?;
        let (first, last) = crate::vmnet::pool();
        if !(first..=last).contains(&n) {
            return Err(invalid(format!("{ip} is outside the machines' network ({})", crate::vmnet::cidr())).into());
        }
    }
    let old_ip = state.ip.clone();
    let was_external = state.network.is_some();
    let fixed_ip = crate::registry::readdress(&id, old_ip.as_deref(), ip, external.is_none()).await?;

    let net_mode = if external.is_some() { "external".to_string() } else { "nat".to_string() };
    cni_del_one(&id).await;
    let made = cni_add(&id, &net_mode, &state.uplink, fixed_ip.as_deref(), external.as_ref().map(|(_, a)| a)).await;
    let (tap, ip_config) = match made {
        Ok(made) => made,
        Err(e) => {
            // As it was: its address back in the record, its connection
            // made again the way a start makes it.
            let _ = crate::registry::readdress(&id, fixed_ip.as_deref(), old_ip.as_deref(), !was_external).await;
            let before = match &state.network {
                Some(name) => {
                    let was = crate::networks::find(name).await;
                    if let Some(was) = was.as_ref().filter(|n| n.internal.is_some()) {
                        let _ = crate::inner::ensure(was).await;
                    }
                    was.as_ref().map_or_else(crate::networks::carrier_here, crate::networks::carrier_for).map(|c| crate::networks::Attach { bridge: c.bridge, vlan: state.vlan, ip_config: String::new(), mtu: None })
                }
                None => None,
            };
            let _ = cni_add(&id, state.net_mode.as_deref().unwrap_or("nat"), &state.uplink, old_ip.as_deref(), before.as_ref()).await;
            return Err(e.context("the machine was left on the network it was on"));
        }
    };
    state.tap = Some(tap);
    state.net_mode = Some(net_mode);
    state.network = external.as_ref().map(|(name, _)| name.clone());
    state.vlan = external.as_ref().and_then(|(_, a)| a.vlan);
    state.ip = ip_config
        .splitn(2, '=')
        .nth(1)
        .and_then(|s| s.splitn(2, ':').next())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fixed_ip);
    if state.firmware.is_some() {
        let dir = std::path::PathBuf::from(seed_dir_for(&id, state.disk_path.as_deref()));
        let (mac, net) = (state.mac.clone(), super::seed::parse_ip_config(&ip_config));
        let mtu = match &external { None => crate::overlay::guest_mtu(), Some((_, attach)) => attach.mtu };
        // On the shared store for a shared machine: not on a serving thread.
        // Of a machine on a LUN this node may not have read the seed yet.
        crate::lvm::fetch_seed(state).await?;
        crate::replicated::fetch_seed(state).await?;
        let taken = tokio::task::spawn_blocking(move || if dir.join("user-data").is_file() { super::seed::renew(&dir, &id, &mac, net, mtu).map(Some) } else { Ok(None) })
            .await
            .context("writing the machine's seed")??;
        if taken.is_some() {
            crate::lvm::keep_seed(state).await?;
            crate::replicated::keep_seed(state).await?;
        }
        return Ok(taken);
    }
    Ok(None)
}

/// Make the tap of one of a machine's cards beyond the first, on the
/// bridge and in the VLAN of its network. `card` is the name
/// `caiman-cni` knows the card by (see nics.rs).
pub async fn cni_add_card(card: &str, uplink: &str, attach: &crate::networks::Attach) -> Result<()> {
    cni_add(card, "external", uplink, None, Some(attach)).await.map(|_| ())
}

/// Take a machine's taps and address away on this node: its own, and
/// those of its other cards that are here, whatever its definition says
/// of them now.
pub async fn cni_del(vm_id: &str) {
    for n in crate::nics::taps_here(vm_id) {
        cni_del_one(&crate::nics::card_id(vm_id, n)).await;
    }
    cni_del_one(vm_id).await;
}

/// Call caiman-cni DEL to cleanup network
/// Take one tap away on this node: a machine's own, or a card's.
pub async fn cni_del_one(vm_id: &str) {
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

pub async fn spawn_vm_on(mut req: CreateVmRequest, node_name: &str, prepared: Option<PreparedDisk>) -> Result<VmState> {
    check_request(&req).map_err(|e| crate::registry::Refusal::Invalid(format!("{e:#}")))?;
    if let Some(missing) = missing_to_boot(&req, std::path::Path::new(KERNELS_DIR)) {
        return Err(crate::registry::Refusal::Invalid(missing).into());
    }
    let arriving = req.arriving.clone();
    let id = prepared.as_ref().map(|p| p.vm_id.clone()).or_else(|| arriving.as_ref().and_then(|a| a.id.clone())).unwrap_or_else(new_vm_id);
    // In a cluster the machine's address is claimed in the shared record
    // before anything is built, and the machine is entered once it runs.
    let had_prepared_disk = prepared.is_some();
    let home = crate::shared::home_for_new(req.storage.as_deref(), had_prepared_disk).await?;
    // The disk it starts from is promised of the place it goes to: as
    // large as the image or the machine it is copied from, or as asked.
    if !had_prepared_disk && req.disk.is_none() {
        let from = match &req.clone_of {
            Some(source) => std::path::PathBuf::from(source),
            None => crate::images::file_of(req.base_image.as_deref().unwrap_or("caiman-base-1.0.img")),
        };
        let copied = tokio::task::spawn_blocking(move || std::fs::metadata(from).map(|m| m.len()).unwrap_or(0)).await.unwrap_or(0);
        let first = copied.max(req.disk_gib.unwrap_or(0).saturating_mul(1 << 30)) + req.clone_disks.iter().map(|d| d.bytes).sum::<u64>();
        let store = home.as_ref().and_then(|dir| crate::stores::id_of_path(&dir.join("disk.img").to_string_lossy()));
        // Of a replicated store nothing is promised that its disks do not
        // have: that is looked at where the volume is placed.
        if home.as_deref().and_then(crate::replicated::store_of_home).is_none() {
            crate::space::may_promise(store.as_deref(), first).await?;
        }
    }
    // On an external network the address is the site's or the one asked
    // for; behind NAT it comes from the cluster's own range.
    let mut claimed: Option<String> = None;
    let external = match req.network.as_deref().map(str::trim).filter(|n| !n.is_empty() && *n != "default") {
        None => None,
        Some(name) => {
            let invalid = |why: String| crate::registry::Refusal::Invalid(why);
            let network = crate::networks::find(name).await.ok_or_else(|| invalid(format!("there is no network named {name}")))?;
            if network.internal.is_some() {
                // An address of its range: the one asked for, or the first
                // nobody has. And the network itself, on this node.
                if req.ip.as_deref().map(str::trim).filter(|ip| !ip.is_empty()).is_none() {
                    req.ip = Some(crate::inner::claim(&id, &network).await.map_err(invalid)?);
                    claimed = req.ip.clone();
                }
                if let Err(why) = crate::inner::ensure(&network).await {
                    crate::registry::abandoned(&id, claimed.as_deref()).await;
                    return Err(anyhow::anyhow!(why));
                }
            }
            let attach = match crate::networks::attach(&network, req.ip.as_deref(), crate::networks::carrier_for(&network).as_ref()) {
                Ok(attach) => attach,
                Err(why) => {
                    crate::registry::abandoned(&id, claimed.as_deref()).await;
                    return Err(invalid(why).into());
                }
            };
            Some((network.name, attach))
        }
    };
    let fixed_ip = match &external {
        None => match arriving.as_ref().and_then(|a| a.ip.as_deref()) {
            // The address it had where it comes from, if it is free here.
            Some(ip) => crate::registry::reserve_this(&id, ip).await?,
            None => crate::registry::reserve(&id).await?,
        },
        Some(_) => match req.ip.as_deref().map(str::trim).filter(|ip| !ip.is_empty()) {
            Some(ip) => crate::registry::reserve_given(&id, ip).await?,
            None => None,
        },
    };
    let on_a_lun = home.as_deref().and_then(crate::lvm::store_of_home);
    let on_replicas = home.as_deref().and_then(crate::replicated::store_of_home);
    match spawn_reserved(req, node_name, prepared, id.clone(), fixed_ip.as_deref(), home, external).await {
        Ok(state) => {
            crate::registry::created(&state, fixed_ip.as_deref(), arriving.is_some()).await;
            Ok(state)
        }
        Err(e) => {
            // Nothing of a machine that never ran is left behind: no entry
            // in the list stuck at "booting", no tap, no claimed address.
            // A disk that was prepared beforehand (an import) is its
            // caller's to keep or discard.
            if had_prepared_disk {
                let _ = std::fs::remove_file(format!("{STATE_DIR}/{id}/state.json"));
            } else {
                if let Some(store) = on_a_lun {
                    crate::lvm::unmade(&store, &id).await;
                }
                if let Some(store) = on_replicas {
                    crate::replicated::unmade(&store, &id).await;
                }
                let _ = delete_vm(&id);
            }
            cni_del(&id).await;
            crate::registry::abandoned(&id, fixed_ip.as_deref()).await;
            Err(e)
        }
    }
}

/// Where the kernel and the initrd of machines without firmware are kept.
const KERNELS_DIR: &str = "/var/lib/caiman/kernels";

/// How long a monitor must stay up for its machine to count as made.
const FIRST_BREATH: std::time::Duration = std::time::Duration::from_secs(2);

/// What a machine without firmware would start from and this node does not
/// have, said so that the one who asked knows what to do about it.
fn missing_to_boot(req: &CreateVmRequest, kernels: &std::path::Path) -> Option<String> {
    if req.firmware.is_some() {
        return None;
    }
    let file = |asked: &Option<String>, default: &str| asked.clone().unwrap_or_else(|| kernels.join(default).to_string_lossy().into_owned());
    let lacking: Vec<String> = [("kernel", file(&req.kernel, "vmlinuz-alpine")), ("initrd", file(&req.initrd, "caiman-initrd.img"))]
        .into_iter()
        .filter(|(_, path)| !std::path::Path::new(path).is_file())
        .map(|(what, path)| format!("the {what} {path}"))
        .collect();
    if lacking.is_empty() {
        return None;
    }
    Some(format!(
        "this node does not have {}, which a machine without firmware starts from: ask for firmware (--firmware) to start it from its own disk",
        lacking.join(" or ")
    ))
}

/// The end of what a monitor wrote before it went, in one line.
fn last_words(log: &str) -> Option<String> {
    let text = std::fs::read_to_string(log).ok()?;
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let from = lines.len().saturating_sub(3);
    let said = lines[from..].join(" | ");
    (!said.is_empty()).then(|| said.chars().take(400).collect())
}

/// What can be told is wrong with a request from the request alone. Checked
/// before anything is claimed or built, and answered as the caller's mistake.
fn check_request(req: &CreateVmRequest) -> Result<()> {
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
    let firmware = req.firmware.is_some();
    device_choice("disk bus", req.disk_bus.as_deref(), "nvme", firmware)?;
    device_choice("network model", req.net_model.as_deref(), "e1000", firmware)?;
    if let Some(why) = display_refused(req.display.unwrap_or(false), firmware) {
        anyhow::bail!(why);
    }
    clock_of(req.clock.as_deref())?;
    if req.disk_gib.is_some_and(|gib| gib == 0 || gib > 4096) {
        anyhow::bail!("diskGib must be between 1 and 4096");
    }
    if !req.more_networks.is_empty() {
        if !firmware {
            anyhow::bail!("only a machine that starts from its own disk (with firmware) takes more than one network card");
        }
        if req.more_networks.len() + 1 > crate::nics::MOST {
            anyhow::bail!("a machine takes {} network cards at most, and {} were asked for", crate::nics::MOST, req.more_networks.len() + 1);
        }
        let first = req.network.as_deref().map(str::trim).filter(|n| !n.is_empty() && *n != "default");
        for (at, name) in req.more_networks.iter().enumerate() {
            let name = name.trim();
            if name.is_empty() || name == "default" {
                anyhow::bail!("a card beyond the first goes on a network with a name, of the site or internal: the machines' own network (default) is the first card's");
            }
            if first == Some(name) || req.more_networks[..at].iter().any(|other| other.trim() == name) {
                anyhow::bail!("two cards on the network {name}: a machine has one card on each network");
            }
        }
    }
    Ok(())
}

async fn spawn_reserved(
    req: CreateVmRequest,
    node_name: &str,
    prepared: Option<PreparedDisk>,
    id: String,
    fixed_ip: Option<&str>,
    home: Option<std::path::PathBuf>,
    external: Option<(String, crate::networks::Attach)>,
) -> Result<VmState> {
    let cpus    = req.cpus.unwrap_or(1);
    let mem_mib = req.mem_mib.unwrap_or(256);
    let kernel  = req.kernel.clone().unwrap_or_else(|| "/var/lib/caiman/kernels/vmlinuz-alpine".into());
    // Create per-VM disk from base image
    let base = req.base_image.clone()
        .unwrap_or_else(|| "caiman-base-1.0.img".to_string());
    let firmware = req.firmware.as_deref().map(resolve_firmware);
    let disk_bus = device_choice("disk bus", req.disk_bus.as_deref(), "nvme", firmware.is_some())?;
    let net_model = device_choice("network model", req.net_model.as_deref(), "e1000", firmware.is_some())?;
    // On the shared store when there is one to use, on this node otherwise.
    // Copying an image takes seconds on this node and can take a minute
    // across the network: off the threads that serve everyone else, the
    // cluster's own heartbeats among them.
    let cloned = match prepared {
        Some(p) => Ok(p.path),
        // On a replicated store the disk is a volume of it with a copy on
        // this node, as large as what is copied into it or as asked.
        None if home.as_deref().and_then(crate::replicated::store_of_home).is_some() => {
            let store = home.as_deref().and_then(crate::replicated::store_of_home).unwrap_or_default();
            if !req.clone_disks.is_empty() {
                Err(crate::registry::Refusal::Invalid("a machine with more than one disk is not copied to a replicated store yet".into()).into())
            } else {
                let source = match &req.clone_of {
                    Some(source) => std::path::PathBuf::from(source),
                    None => crate::images::file_of(&base),
                };
                let copied = {
                    let source = source.clone();
                    tokio::task::spawn_blocking(move || std::fs::metadata(source).map(|m| m.len())).await.context("asking the image its size")?
                };
                match copied {
                    Ok(copied) => crate::replicated::make_boot(&store, &id, copied.max(req.disk_gib.unwrap_or(0).saturating_mul(1 << 30)), source, req.clone_of.is_some(), req.copies.unwrap_or(2) as usize).await,
                    Err(e) => Err(anyhow::anyhow!("{} cannot be read: {e}", source.display())),
                }
            }
        }
        // On a LUN the disk is a logical volume, as large as what is
        // copied into it or as asked, and every block of it is written.
        None if home.as_deref().and_then(crate::lvm::store_of_home).is_some() => {
            let store = home.as_deref().and_then(crate::lvm::store_of_home).unwrap_or_default();
            let source = match &req.clone_of {
                Some(source) => std::path::PathBuf::from(source),
                None => crate::images::file_of(&base),
            };
            let copied = {
                let source = source.clone();
                tokio::task::spawn_blocking(move || std::fs::metadata(source).map(|m| m.len())).await.context("asking the image its size")?
            };
            match copied {
                Ok(copied) => crate::lvm::make_boot(&store, &id, copied.max(req.disk_gib.unwrap_or(0).saturating_mul(1 << 30)), source, req.clone_of.is_some()).await,
                Err(e) => Err(anyhow::anyhow!("{} cannot be read: {e}", source.display())),
            }
        }
        None => {
            let (home, id, base, clone_of, takes) = (home.clone(), id.clone(), base.clone(), req.clone_of.clone(), req.clone_takes);
            tokio::task::spawn_blocking(move || {
                let dir = match &home {
                    Some(store) => store.join(&id),
                    None => VmState::dir(&id),
                };
                match &clone_of {
                    Some(source) if takes => VmState::take_disk_as(&dir, source, "disk.img"),
                    Some(source) => VmState::copy_disk_in(&dir, source),
                    None => VmState::create_disk_in(&dir, &base),
                }
            })
            .await
            .context("cloning the base image")?
        }
    };
    let disk = match cloned {
        Ok(path) => Some(path),
        // A firmware guest boots from its own disk: there is no shared fallback.
        Err(e) if firmware.is_some() => {
            return Err(e).with_context(|| format!("cloning base image {base} for firmware boot"));
        }
        // A disk the request named is the one it asked to start from. Without
        // one there is nothing of its own to start from: the disk every such
        // machine would then share is not a machine's disk.
        Err(e) => match req.disk.clone() {
            Some(named) => {
                warn!("Failed to clone base image {base}: {e:#} -- using {named}, which the request named");
                Some(named)
            }
            None => return Err(e).with_context(|| format!("copying base image {base} for the machine's disk")),
        },
    };
    // A clone's other disks, beside the first. If one cannot be copied
    // there is no clone: what was copied of it is removed.
    let more_disks = match (&disk, req.clone_disks.is_empty()) {
        (_, true) => vec![],
        (Some(first), false) if crate::lvm::of_path(first).is_none() => {
            let dir = std::path::Path::new(first).parent().map(std::path::Path::to_path_buf).context("the clone's first disk has no directory")?;
            let (wanted, own, takes) = (req.clone_disks.clone(), dir.ends_with(&id), req.clone_takes);
            tokio::task::spawn_blocking(move || {
                let mut made = Vec::new();
                for d in &wanted {
                    let called = format!("{}.img", d.id);
                    let put = if takes { VmState::take_disk_as(&dir, &d.source, &called) } else { VmState::copy_disk_as(&dir, &d.source, &called) };
                    match put {
                        Ok(path) => made.push(crate::vm::state::ExtraDisk { id: d.id.clone(), path, size_gib: Some(d.bytes.div_ceil(1 << 30).max(1)), device: false, cache: d.cache.clone(), volume: None }),
                        Err(e) => {
                            if own {
                                let _ = std::fs::remove_dir_all(&dir);
                            }
                            return Err(e.context(format!("copying the disk {} for the clone; nothing of the clone is left", d.id)));
                        }
                    }
                }
                Ok(made)
            })
            .await
            .context("copying the clone's disks")??
        }
        _ => anyhow::bail!("a clone with more than one disk is made of files, and this one would not be"),
    };
    let initrd  = req.initrd.clone().unwrap_or_else(|| "/var/lib/caiman/kernels/caiman-initrd.img".into());
    let uplink  = req.uplink.clone().unwrap_or_else(detect_uplink);
    let net_mode = req.net_mode.clone().unwrap_or_else(|| "nat".into());

    let nested_virt = req.nested_virt.unwrap_or(false);
    let display = req.display.unwrap_or(false);
    let clock = clock_of(req.clock.as_deref())?;
    if let Some(gib) = req.disk_gib {
        if gib == 0 || gib > 4096 {
            anyhow::bail!("diskGib must be between 1 and 4096");
        }
        // Only a disk of the VM's own: the shared fallback image is not ours to resize.
        match disk.as_deref() {
            // A logical volume was made of that size.
            Some(path) if crate::lvm::of_path(path).is_some() || crate::replicated::of_path(path).is_some() => {}
            Some(path) if path.starts_with(&format!("/var/lib/caiman/vms/{id}/")) || crate::shared::holds(path) => VmState::grow_disk(path, gib)?,
            _ => anyhow::bail!("diskGib needs a disk of the VM's own (a base image)"),
        }
    }

    let mac = mac_for(&id);

    // 1. Setup network via CNI
    let net_mode = if external.is_some() { "external".to_string() } else { net_mode };
    crate::firewall::before_new_tap(&id, &mac, fixed_ip, &req.groups).await.map_err(|why| anyhow::anyhow!(why))?;
    let (tap_name, ip_config) = cni_add(&id, &net_mode, &uplink, fixed_ip, external.as_ref().map(|(_, a)| a)).await?;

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
        disk_size_gib: req.disk_gib,
        fault:         None,
        storage:       disk.as_deref().filter(|d| crate::shared::holds(d)).map(|_| "shared".to_string()),
        volumes:       vec![],
        disks:         more_disks,
        nics:          vec![],
        limit:         None,
        mirror:        None,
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
        nested_virt,
        display,
        clock,
        project_id:    None,
        user_id:       None,
        security_groups: vec![],
        launched_at:   None,
        terminated_at: None,
        uuid:          uuid::Uuid::new_v4().to_string(),
        net_mode:      Some(net_mode.clone()),
        network:       external.as_ref().map(|(name, _)| name.clone()),
        vlan:          external.as_ref().and_then(|(_, a)| a.vlan),
        mac:           mac.clone(),
        uplink:        uplink.clone(),
        labels:        req.labels.unwrap_or_default(),
        tenant:        req.tenant.clone(),
        created_at:    Utc::now(),
        started_at:    None,
        cpu_usage_pct: 0.0,
        mem_used_mib:  0,
        net_rx_mbps:   0.0,
        net_tx_mbps:   0.0,
        uptime_secs:   0,
        unknown: Default::default(),
    };
    state.save()?;

    // Its other cards, when it was asked for on more than one network:
    // noted now, so that the seed speaks of them, and their taps made
    // with the first one's before the machine starts.
    if !req.more_networks.is_empty() {
        let others = crate::registry::ids_with_cards().await;
        for network in &req.more_networks {
            crate::nics::add(&mut state, network, None, &others).await.map_err(|e| crate::registry::Refusal::Invalid(format!("{e:#}")))?;
        }
        state.save()?;
        crate::nics::connect(&state).await?;
    }
    // A machine from a linked cluster: its cards as they were, and what
    // each was held to.
    if let Some(arriving) = req.arriving.as_ref().filter(|a| a.limit.is_some() || !a.cards.is_empty()) {
        state.limit = arriving.limit.filter(|l| !l.is_none());
        let others = crate::registry::ids_with_cards().await;
        for card in &arriving.cards {
            let made = match &card.trunk {
                Some(trunk) => crate::nics::add_trunk_at(&mut state, Some(card.n), &trunk.networks, Some(card.network.as_str()).filter(|n| !n.is_empty()), &others).await,
                None => crate::nics::add_at(&mut state, Some(card.n), &card.network, card.ip.as_deref(), &others).await,
            }
            .map_err(|e| crate::registry::Refusal::Invalid(format!("its card {}: {e:#}", card.n)))?;
            if let Some(nic) = state.nics.iter_mut().find(|nic| nic.n == made.n) {
                nic.limit = card.limit.filter(|l| !l.is_none());
            }
        }
        state.save()?;
        if !arriving.cards.is_empty() {
            crate::nics::connect(&state).await?;
        }
    }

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
            let dir = seed_dir_for(&id, disk.as_deref());
            super::seed::write(std::path::Path::new(&dir), &super::seed::SeedSpec {
                instance_id:   id.clone(),
                hostname:      super::seed::hostname_from(&req.name),
                mac:           mac.clone(),
                net:           super::seed::parse_ip_config(&ip_config),
                // On the internal network of a cluster a frame has to fit
                // in the tunnel between nodes.
                mtu:           match &external { None => crate::overlay::guest_mtu(), Some((_, attach)) => attach.mtu },
                root_password: req.root_password.clone(),
                ssh_keys:      req.ssh_keys.clone().unwrap_or_default(),
                more:          crate::nics::for_seed(&state.nics).await,
            })?;
            // Of a machine on a LUN, kept on its volume too: that is where
            // another node reads it from.
            crate::lvm::keep_seed(&state).await?;
            crate::replicated::keep_seed(&state).await?;
            Some(dir)
        }
        None => None,
    };

    // A machine that arrives from another cluster is made switched off:
    // whoever brought it starts it. It keeps its tap, as a stopped
    // machine does.
    if req.arriving.is_some() {
        if !ip_config.is_empty() {
            state.ip = ip_config.splitn(2, '=').nth(1).and_then(|s| s.splitn(2, ':').next()).map(|s| s.to_string());
        }
        state.status = VmStatus::ShutOff;
        state.power_state = "Stopped".to_string();
        state.save()?;
        info!("VM {} arrived: name={} tap={} net={}, left switched off", id, req.name, tap_name, net_mode);
        return Ok(state);
    }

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
        .args(boot_args(firmware.as_deref(), &kernel, &initrd, &cmdline, disk.as_deref(), seed_dir.as_deref())?)
        .args(crate::disks::monitor_args(&state.disks))
        .args(crate::nics::monitor_args(&state));
    if nested_virt {
        cmd.arg("--nested-virt");
    }
    if display {
        cmd.arg("--display");
    }
    cmd.args(clock_args(&id, state.disk_path.as_deref(), state.clock.as_deref()));

    attach_console(&mut cmd, &id)?;

    let mut child = cmd.spawn()
        .with_context(|| format!("spawning {VMM_BINARY}"))?;

    let pid = child.id().unwrap_or(0);
    // A monitor that is gone at once never ran a machine: it could not take
    // its disk, its firmware or its kernel. Said to whoever asked, with its
    // own words, instead of a machine listed as made and found switched off.
    if let Ok(ended) = tokio::time::timeout(FIRST_BREATH, child.wait()).await {
        let how = ended.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
        let said = last_words(&format!("{STATE_DIR}/{id}.vmm.log"));
        anyhow::bail!("the machine stopped as soon as it was started ({how}){}", match said {
            Some(said) => format!(": {said}"),
            None => ", and its monitor said nothing".to_string(),
        });
    }
    info!("VM {} started: pid={} name={} tap={} net={}", id, pid, req.name, tap_name, net_mode);
    if !state.nics.is_empty() {
        let state = state.clone();
        tokio::spawn(async move { crate::nics::announce(&state).await });
    }
    crate::networks::here_now(&mac, &tap_name, external.as_ref().and_then(|(_, attach)| attach.vlan));
    match &external {
        Some((_, attach)) if attach.bridge.starts_with("cibr") => crate::inner::announce(&attach.bridge, &mac),
        Some((_, attach)) => crate::networks::announce(&mac, attach.vlan),
        None => crate::overlay::announce(&mac),
    }

    state.status     = VmStatus::Active;
    state.pid        = Some(pid);
    state.power_state = "Running".to_string();
    state.launched_at = Some(Utc::now());
    state.pty        = None;
    state.started_at = Some(Utc::now());
    // Extract IP from ip_config
    if !ip_config.is_empty() {
        state.ip = ip_config.splitn(2, '=').nth(1)
            .and_then(|s| s.splitn(2, ':').next())
            .map(|s| s.to_string());
    }
    if let Some(ip) = &state.ip {
        crate::networks::known_here(ip, &mac);
    }
    state.save()?;

    crate::monitor::starting(id.as_ref());
    crate::guard::starting(id.as_ref());
    // Reap the child to avoid zombies and reconcile state on exit.
    let reap_id = id.to_string();
    tokio::spawn(async move {
        // A monitor that ends well is a guest that switched itself off. One
        // that ends badly failed: it could not take its disk, or it crashed.
        let ended_well = match child.wait().await {
            Ok(s)  => { info!("VM {reap_id} process exited: {s}"); s.success() }
            Err(e) => { warn!("VM {reap_id} wait error: {e}"); false }
        };
        if let Ok(mut st) = VmState::load(&reap_id) {
            st.status      = VmStatus::ShutOff;
            // A machine that ended because it was suspended is not one
            // that was switched off.
            st.power_state = power_once_ended(std::path::Path::new(&saved_path(&reap_id)).exists()).to_string();
            st.pid         = None;
            // Not `save`: a machine deleted while this was read must not
            // come back as a directory with only its state in it.
            let _ = st.update();
        }
        crate::monitor::saw_end(&reap_id, ended_well);
        crate::registry::exited(&reap_id, ended_well).await;
    });
    Ok(state)
}


/// Tell the network where a machine is now: the site's switches for one
/// of an external network, the other nodes for one of the internal one.
pub fn announce(state: &VmState) {
    // This node's own bridge first: it may still think the machine lies
    // the way of the node it came from.
    let tap = state.tap.clone().unwrap_or_else(|| crate::firewall::tap_of(&state.id));
    let vlan = if state.network.is_some() { state.vlan } else { None };
    crate::networks::here_now(&state.mac, &tap, vlan);
    if let Some(ip) = &state.ip {
        crate::networks::known_here(ip, &state.mac);
    }
    // And once more in a moment: a frame it sent from where it was, still
    // on its way here, would take the bridge back to that side.
    let mac = state.mac.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        crate::networks::here_now(&mac, &tap, vlan);
    });
    // An internal network with a name is told through its own tunnel.
    let bridge = std::fs::read_link(format!("/sys/class/net/{}/master", state.tap.clone().unwrap_or_else(|| crate::firewall::tap_of(&state.id)))).ok().and_then(|m| m.file_name().map(|n| n.to_string_lossy().into_owned()));
    if let Some(bridge) = bridge.filter(|b| b.starts_with("cibr")) {
        crate::inner::announce(&bridge, &state.mac);
    } else if state.network.is_some() {
        crate::networks::announce(&state.mac, state.vlan);
    } else {
        crate::overlay::announce(&state.mac);
    }
    // And each of its other cards, on its own network.
    if !state.nics.is_empty() {
        let state = state.clone();
        tokio::spawn(async move { crate::nics::announce(&state).await });
    }
}

/// Restart an existing VM using its saved state (same id, disk, tap, mac)
pub async fn restart_vm(id: &str, node_name: &str) -> Result<VmState> {
    start_monitor(id, node_name, None, None).await
}

/// The socket on which a monitor started to receive this machine waits.
pub fn incoming_sock_path(id: &str) -> String {
    format!("/var/lib/caiman/vms/{id}/incoming.sock")
}

/// Start a monitor that waits for this machine to arrive, running, from
/// the node that has it (see `registry::live`). Nothing is announced to
/// the network: the machine is not here until it has been handed over.
/// With `direct` (an address of this node and the key of the move) the
/// monitor also waits on a port of that address for the machine to come
/// straight from the other monitor.
pub async fn await_vm(id: &str, node_name: &str, direct: Option<(std::net::IpAddr, String)>) -> Result<VmState> {
    start_monitor(id, node_name, Some(incoming_sock_path(id)), direct).await
}

/// Where a waiting monitor says which port it listens on.
pub fn incoming_port_path(id: &str) -> String {
    format!("{}.port", incoming_sock_path(id))
}

async fn start_monitor(id: &str, node_name: &str, incoming: Option<String>, direct: Option<(std::net::IpAddr, String)>) -> Result<VmState> {
    let mut state = VmState::load(id)?;

    // Check not already running
    if state.is_alive() {
        return Err(crate::registry::Refusal::NotNow(format!("{} is already running", state.name)).into());
    }
    // Its volumes on a LUN are active only where it runs, and from now.
    crate::lvm::activate_for(&state, incoming.is_some()).await?;
    crate::replicated::ready_for(&state, incoming.is_some()).await?;

    let kernel   = state.kernel.clone();
    let initrd   = state.initrd.clone().unwrap_or_else(|| "/var/lib/caiman/kernels/caiman-initrd.img".into());
    let disk     = state.disk_path.clone();
    let tap      = state.tap.clone().unwrap_or_else(|| format!("caim{}", &id[id.len().saturating_sub(8)..]));
    let uplink   = state.uplink.clone();
    let net_mode = state.net_mode.clone().unwrap_or_else(|| "nat".into());
    let cpus     = state.cpus;
    let mem_mib  = state.mem_mib;

    // A machine that is in a group is not started, nor waited for, on a
    // node that cannot load its rules: a stopped machine keeps its tap,
    // so this is asked here and not only where taps are made.
    crate::firewall::before_tap(id).await.map_err(|why| anyhow::anyhow!(why))?;

    // Recreate tap if gone
    let tap_exists = std::path::Path::new(&format!("/sys/class/net/{tap}")).exists();
    let mut ip_config = String::new();
    if !tap_exists {
        // The same address as before: caiman-cni remembers it per machine.
        // A machine of an external network goes back on the bridge, in
        // its VLAN; its address is already in its seed.
        let internal = match &state.network {
            Some(name) => crate::networks::find(name).await.filter(|n| n.internal.is_some()),
            None => None,
        };
        let external = match &state.network {
            Some(_) if internal.is_some() => {
                // The network itself first: this node may have had no
                // machine of it until now.
                let network = internal.as_ref().unwrap();
                crate::inner::ensure(network).await.map_err(|why| anyhow::anyhow!(why))?;
                crate::networks::carrier_for(network).map(|c| crate::networks::Attach { bridge: c.bridge, vlan: None, ip_config: String::new(), mtu: None })
            }
            Some(name) => {
                let Some(carrier) = crate::networks::carrier_here() else {
                    anyhow::bail!("{} is on the network {name}, and this node has no bridge named {} to reach it through", state.name, crate::networks::bridge_name());
                };
                Some(crate::networks::Attach { bridge: carrier.bridge, vlan: state.vlan, ip_config: String::new(), mtu: None })
            }
            None => None,
        };
        let (_new_tap, ipc) = cni_add(id, &net_mode, &uplink, state.ip.as_deref(), external.as_ref()).await?;
        ip_config = ipc;
        if !ip_config.is_empty() {
            state.ip = ip_config.splitn(2, '=').nth(1)
                .and_then(|s| s.splitn(2, ':').next())
                .map(|s| s.to_string());
        }
    }

    // A machine that starts from the Caimanos kernel on a network of the
    // site, with a fixed address: nothing else tells it that address (it
    // reads no seed, and the site's DHCP does not know it), so it goes on
    // its command line at every start.
    if ip_config.is_empty() && state.firmware.is_none() {
        if let (Some(name), Some(ip)) = (&state.network, &state.ip) {
            if let Some(network) = crate::networks::find(name).await {
                if let Ok(attach) = crate::networks::attach(&network, Some(ip), crate::networks::carrier_for(&network).as_ref()) {
                    ip_config = attach.ip_config;
                }
            }
        }
    }

    // Its other cards: the taps of those that are not on this node yet.
    // A machine is not started with a card that leads nowhere.
    crate::nics::connect(&state).await?;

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
    let seed_dir = {
        let dir = seed_dir_for(id, state.disk_path.as_deref());
        let has_seed = state.firmware.is_some() && {
            // On the shared store for a shared machine: not on a serving thread.
            let file = std::path::Path::new(&dir).join("user-data");
            tokio::task::spawn_blocking(move || file.is_file()).await.unwrap_or(false)
        };
        Some(dir).filter(|_| has_seed)
    };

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
        .args(boot_args(state.firmware.as_deref(), &kernel, &initrd, &cmdline, disk.as_deref(), seed_dir.as_deref())?)
        .args(crate::disks::monitor_args(&state.disks))
        .args(crate::nics::monitor_args(&state));
    if state.nested_virt {
        cmd.arg("--nested-virt");
    }
    if state.display {
        cmd.arg("--display");
    }
    cmd.args(clock_args(id, state.disk_path.as_deref(), state.clock.as_deref()));

    attach_console(&mut cmd, id)?;

    // A suspended machine goes on from where it was. The file is set
    // aside under another name first: whatever happens next, a later
    // start does not go back to this moment a second time.
    let resuming = if let Some(socket) = &incoming {
        let _ = std::fs::remove_file(socket);
        let _ = std::fs::remove_file(incoming_port_path(id));
        cmd.arg("--incoming").arg(socket);
        if let Some((ip, key)) = &direct {
            // The key in the environment, not among the arguments, which
            // anybody on the node can read.
            cmd.arg("--incoming-direct").arg(ip.to_string()).env("CAIMAN_MOVE_KEY", key);
        }
        None
    } else {
        let (saved, taken) = (saved_path(id), format!("{}.resuming", saved_path(id)));
        match tokio::fs::rename(&saved, &taken).await {
            Ok(()) => {
                cmd.arg("--restore").arg(&taken);
                Some((saved, taken))
            }
            Err(_) => None,
        }
    };

    let mut child = cmd.spawn().with_context(|| format!("spawning {VMM_BINARY}"))?;
    let pid = child.id().unwrap_or(0);
    info!("VM {id} restarted: pid={pid}{}", if resuming.is_some() { ", going on from where it was suspended" } else { "" });
    let resuming_checked_above = resuming.as_ref().map(|_| ());
    if let Some((saved, taken)) = resuming {
        // A monitor that cannot take the saved machine says so and ends at
        // once. Then the file goes back, and the machine stays suspended.
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        if let Ok(Some(ended)) = child.try_wait() {
            let _ = tokio::fs::rename(&taken, &saved).await;
            let why = std::fs::read_to_string(format!("{STATE_DIR}/{id}.vmm.log")).unwrap_or_default();
            let why = why.lines().rev().find(|l| l.contains("Error") || l.contains("error") || l.contains("restoring")).unwrap_or("its log says nothing").to_string();
            anyhow::bail!("{} could not go on from where it was suspended ({ended}): {why}. It is still suspended; to start it afresh instead, delete {saved}", state.name);
        }
        crate::events::note(crate::events::Level::Info, Some((id, &state.name)), "Going on from where it was suspended.");
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let _ = tokio::fs::remove_file(&taken).await;
        });
    }
    // A monitor that is gone at once never ran the machine: it could not
    // take its disk or its network. Said to whoever asked, with its own
    // words, and not "started" for a machine that is found switched off.
    // One that waits for a machine to arrive is not held for this.
    if resuming_checked_above.is_none() && incoming.is_none() {
        if let Ok(ended) = tokio::time::timeout(FIRST_BREATH, child.wait()).await {
            let how = ended.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
            let said = last_words(&format!("{STATE_DIR}/{id}.vmm.log"));
            anyhow::bail!("{} stopped as soon as it was started ({how}){}", state.name, match said {
                Some(said) => format!(": {said}"),
                None => ", and its monitor said nothing".to_string(),
            });
        }
    }
    if incoming.is_none() {
        announce(&state);
    }

    state.status      = VmStatus::Active;
    state.pid         = Some(pid);
    state.power_state = "Running".to_string();
    state.launched_at = Some(Utc::now());
    state.started_at  = Some(Utc::now());
    state.pty         = None;
    state.node_name   = node_name.to_string();
    state.fault       = None;
    state.save()?;

    crate::monitor::starting(id.as_ref());
    if incoming.is_some() {
        // A monitor that waits and is not given the machine ends: that is
        // not a machine that fell and must be started again.
        crate::monitor::on_purpose(id);
    }
    crate::guard::starting(id.as_ref());
    // Reap the child to avoid zombies and reconcile state on exit.
    let reap_id = id.to_string();
    tokio::spawn(async move {
        // A monitor that ends well is a guest that switched itself off. One
        // that ends badly failed: it could not take its disk, or it crashed.
        let ended_well = match child.wait().await {
            Ok(s)  => { info!("VM {reap_id} process exited: {s}"); s.success() }
            Err(e) => { warn!("VM {reap_id} wait error: {e}"); false }
        };
        if let Ok(mut st) = VmState::load(&reap_id) {
            st.status      = VmStatus::ShutOff;
            // A machine that ended because it was suspended is not one
            // that was switched off.
            st.power_state = power_once_ended(std::path::Path::new(&saved_path(&reap_id)).exists()).to_string();
            st.pid         = None;
            // Not `save`: a machine deleted while this was read must not
            // come back as a directory with only its state in it.
            let _ = st.update();
        }
        crate::monitor::saw_end(&reap_id, ended_well);
        crate::registry::exited(&reap_id, ended_well).await;
    });
    Ok(state)
}

/// Detect default network interface
pub fn detect_uplink() -> String {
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
    // Only a monitor is signalled: a noted number that now belongs to
    // another process (the node was rebooted) is left alone.
    if let Some(pid) = state.pid.filter(|_| state.is_alive()) {
        let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                anyhow::bail!("kill({pid}, SIGTERM): {err}");
            }
        }
        crate::monitor::on_purpose(&state.id);
        info!("VM {} sent SIGTERM to pid={}", state.id, pid);
    }
    state.status = VmStatus::ShutOff;
    state.pid    = None;
    state.save()
}

/// Whether a monitor has ended, with everything it started: no process of
/// the group it leads is there, or only what is left of one for its
/// parent to collect, which holds no file and no device. The group and
/// not the monitor alone: it runs a second process that holds the disk
/// as it does, and the lock on the disk is let go when the last of them
/// ends.
fn is_gone(group: u32) -> bool {
    let Ok(all) = std::fs::read_dir("/proc") else { return true };
    for entry in all.flatten() {
        if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        // "pid (name) S ppid pgrp ...": what follows the last parenthesis.
        let mut rest = stat.rsplit(')').next().unwrap_or("").split_whitespace();
        let (state, _parent, its_group) = (rest.next(), rest.next(), rest.next());
        if its_group == Some(group.to_string().as_str()) && state != Some("Z") {
            return false;
        }
    }
    true
}

/// Wait until a monitor has ended, for at most `within`. Whether it has.
fn wait_gone(group: u32, within: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + within;
    while !is_gone(group) {
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    true
}

/// Send SIGKILL to a VM process (force stop)
pub fn kill_vm(state: &mut VmState) -> Result<()> {
    if let Some(pid) = state.pid.filter(|_| state.is_alive()) {
        // The monitor leads a process group of its own: the whole group,
        // so that nothing it started outlives it, and then the monitor
        // itself in case it is not the leader.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
            libc::kill(pid as i32, libc::SIGKILL);
        }
        crate::monitor::on_purpose(&state.id);
        info!("VM {} sent SIGKILL to pid={}", state.id, pid);
        // Killed is not yet gone: until the monitor has ended it holds
        // its disk and its network, and a start that came right behind
        // the kill found them taken and failed. It takes milliseconds.
        if !wait_gone(pid, std::time::Duration::from_secs(5)) {
            warn!("VM {}: its monitor (pid={pid}) was killed and is still there after 5 s", state.id);
        }
    }
    state.status = VmStatus::ShutOff;
    // Said here and not left to whoever waits for the monitor to end:
    // a machine this API adopted when it started has nobody waiting, and
    // it went on saying "Running" once stopped.
    state.power_state = power_once_ended(std::path::Path::new(&saved_path(&state.id)).exists()).to_string();
    state.pid    = None;
    state.save()
}

/// What a machine whose monitor has ended is: suspended if it left its
/// memory saved, and stopped otherwise.
fn power_once_ended(saved: bool) -> &'static str {
    if saved { "Suspended" } else { "Stopped" }
}

/// Delete a VM and cleanup network
pub fn delete_vm(id: &str) -> Result<()> {
    VmState::delete(id)?;
    for log in [format!("{STATE_DIR}/{id}.log"), format!("{STATE_DIR}/{id}.vmm.log")] {
        if std::path::Path::new(&log).exists() {
            std::fs::remove_file(&log)?;
        }
    }
    info!("VM {id} deleted");
    Ok(())
}

/// Where the VMM takes orders for a VM (`--control-sock`): pause, save.
pub fn control_sock_path(id: &str) -> String {
    format!("/var/lib/caiman/vms/{id}/control.sock")
}

/// Where a suspended VM is kept until it is started again.
pub fn saved_path(id: &str) -> String {
    format!("/var/lib/caiman/vms/{id}/saved")
}

/// Give the VMM one order and take its answer, which is `ok …` or
/// `error: …`.
pub async fn order(id: &str, line: &str, within: std::time::Duration) -> Result<String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let path = control_sock_path(id);
    let stream = tokio::net::UnixStream::connect(&path).await.map_err(|_| {
        anyhow::anyhow!("this machine was started by a version that takes no orders; stop it and start it once, and it will")
    })?;
    let (reading, mut writing) = stream.into_split();
    writing.write_all(format!("{line}\n").as_bytes()).await.context("giving the order")?;
    let mut answer = String::new();
    tokio::time::timeout(within, BufReader::new(reading).read_line(&mut answer))
        .await
        .map_err(|_| anyhow::anyhow!("the monitor did not answer \"{}\" within {} s", line.split(' ').next().unwrap_or(line), within.as_secs()))?
        .context("reading the monitor's answer")?;
    let answer = answer.trim();
    match answer.strip_prefix("ok") {
        Some(rest) => Ok(rest.trim().to_string()),
        None => anyhow::bail!("{}", answer.strip_prefix("error: ").unwrap_or(answer)),
    }
}

/// Whether a suspended machine is waiting to go on from where it was.
pub fn is_suspended(id: &str) -> bool {
    std::path::Path::new(&saved_path(id)).exists()
}

fn not_now(why: String) -> anyhow::Error {
    crate::registry::Refusal::NotNow(why).into()
}

fn must_be_running(state: &VmState) -> Result<()> {
    if !state.is_alive() {
        return Err(not_now(format!("{} is not running", state.name)));
    }
    Ok(())
}

/// Ask the guest to shut down, as a finger on the power button does. The
/// guest decides; when it has switched itself off the monitor ends and
/// the machine shows as stopped. Nothing is ended here.
pub async fn ask_to_shut_down(state: &VmState) -> Result<()> {
    must_be_running(state)?;
    if state.power_state == "Paused" {
        return Err(not_now(format!("{} is paused and cannot hear the power button: continue it first", state.name)));
    }
    if !std::path::Path::new(&control_sock_path(&state.id)).exists() {
        return Err(not_now(format!("{} was started by a version that cannot ask the guest to shut down: force stop it, and from its next start it can be asked", state.name)));
    }
    match order(&state.id, "powerdown", std::time::Duration::from_secs(5)).await?.as_str() {
        "asked" => Ok(()),
        _ => Err(not_now(format!("the system in {} is not listening for the power button (it is still starting, or it has no ACPI): wait, or force stop it", state.name))),
    }
}

/// Hold a running machine where it is, in memory. Nothing is saved: a
/// paused machine is lost if its node is.
pub async fn pause_vm(state: &mut VmState) -> Result<()> {
    must_be_running(state)?;
    if state.power_state == "Paused" {
        return Ok(());
    }
    order(&state.id, "pause", std::time::Duration::from_secs(30)).await?;
    state.power_state = "Paused".to_string();
    state.save()
}

/// Let a paused machine go on.
pub async fn continue_vm(state: &mut VmState) -> Result<()> {
    must_be_running(state)?;
    order(&state.id, "resume", std::time::Duration::from_secs(30)).await?;
    state.power_state = "Running".to_string();
    state.save()
}

/// Wait for a machine's monitor to be gone, and a moment more for what
/// follows its end here (the note of it, the record) to settle.
pub async fn gone_within(id: &str, within: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + within;
    loop {
        match VmState::load(id) {
            Ok(state) if state.is_alive() => {}
            _ => break,
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    true
}

/// Suspend a VM to disk: its monitor writes everything it holds to a file
/// and ends. Starting the VM again goes on from that file. If saving
/// fails the VM goes on running, and the error says why.
pub async fn suspend_vm(state: &mut VmState) -> Result<String> {
    must_be_running(state)?;
    if state.power_state == "Paused" {
        return Err(not_now(format!("{} is paused: continue it first", state.name)));
    }
    let saved = saved_path(&state.id);
    let said = order(&state.id, &format!("save {saved}"), std::time::Duration::from_secs(300)).await?;
    // Saved and stopped. Ending it is ours to do, and on purpose.
    crate::monitor::on_purpose(&state.id);
    let _ = order(&state.id, "quit", std::time::Duration::from_secs(10)).await;
    for _ in 0..50 {
        if !state.is_alive() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if state.is_alive() {
        kill_vm(state)?;
    }
    state.status = VmStatus::ShutOff;
    state.power_state = "Suspended".to_string();
    state.pid = None;
    state.save()?;
    info!("VM {} suspended: {said}", state.id);
    Ok(said)
}

/// Where the VMM serves a VM's serial console (`--console-sock`).
pub fn console_sock_path(id: &str) -> String {
    format!("/var/lib/caiman/vms/{id}/console.sock")
}

/// Options that make the VMM itself serve and log the serial console, and
/// the process settings every VMM is started with.
///
/// The console belongs to the VMM, not to this program: it outlives a
/// restart of the API, and the bytes are not passed through a terminal that
/// would echo them and turn carriage returns into line feeds.
fn attach_console(cmd: &mut Command, id: &str) -> Result<()> {
    let vm_dir = format!("/var/lib/caiman/vms/{id}");
    std::fs::create_dir_all(&vm_dir).with_context(|| format!("creating {vm_dir}"))?;
    let err_path = format!("{STATE_DIR}/{id}.vmm.log");
    let log_stderr = std::fs::File::create(&err_path).with_context(|| format!("creating vmm log {err_path}"))?;

    // What an earlier version left here was a note, not a log.
    let log_path = format!("{vm_dir}/console.log");
    if std::fs::read(&log_path).is_ok_and(|old| old.starts_with(b"PTY:")) {
        let _ = std::fs::remove_file(&log_path);
    }

    cmd.arg("--console-sock").arg(console_sock_path(id))
        .arg("--console-log").arg(&log_path)
        .arg("--control-sock").arg(control_sock_path(id))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log_stderr)
        .kill_on_drop(false)
        .process_group(0);
    unsafe {
        cmd.pre_exec(|| {
            // Its own session, so that nothing sent to ours reaches it.
            libc::setsid();
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        })
    };
    Ok(())
}

#[cfg(test)]
mod gone_tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[test]
    fn a_machine_whose_monitor_ended_is_stopped_or_suspended() {
        // What `kill_vm` says too: it used to leave "Running" there.
        assert_eq!(power_once_ended(false), "Stopped");
        assert_eq!(power_once_ended(true), "Suspended");
    }

    #[test]
    fn a_killed_monitor_is_waited_for_with_what_it_started() {
        // A leader of its own group with a child that outlives it for a
        // moment, as the monitor's second process does.
        let mut leader = std::process::Command::new("sh").arg("-c").arg("sleep 60 & wait").process_group(0).spawn().unwrap();
        let group = leader.id();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!is_gone(group));
        assert!(!wait_gone(group, std::time::Duration::from_millis(30)), "one that runs is not waited for longer than said");
        // The leader alone killed: its child is still there, and so is the group.
        unsafe { libc::kill(group as i32, libc::SIGKILL) };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!is_gone(group), "what the leader started still holds what it held");
        unsafe { libc::kill(-(group as i32), libc::SIGKILL) };
        // The leader is not collected by its parent yet: what is left holds nothing.
        assert!(wait_gone(group, std::time::Duration::from_secs(5)));
        leader.wait().unwrap();
        assert!(is_gone(group));
    }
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
        // A screen is the firmware's to make.
        assert_eq!(clock_of(None).unwrap(), None);
        assert_eq!(clock_of(Some("UTC")).unwrap(), None);
        assert_eq!(clock_of(Some(" Europe/Madrid ")).unwrap().as_deref(), Some("Europe/Madrid"));
        assert!(format!("{:#}", clock_of(Some("Madrid")).unwrap_err()).contains("tz database"));
        assert_eq!(clock_file_for("vm-1", Some("/mnt/store/vm-1/disk.img")), "/mnt/store/vm-1/clock");
        assert_eq!(clock_file_for("vm-1", Some("/dev/mapper/lun-3")), "/var/lib/caiman/vms/vm-1/clock");
        assert!(display_refused(true, false).unwrap().contains("firmware"));
        assert_eq!(display_refused(true, true), None);
        assert_eq!(display_refused(false, false), None);
        let mut req: CreateVmRequest = serde_json::from_str(r#"{"name":"k","display":true}"#).unwrap();
        assert!(check_request(&req).unwrap_err().to_string().contains("a screen needs firmware boot"));
        req.firmware = Some("default".into());
        assert!(check_request(&req).is_ok());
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
    fn a_machine_without_firmware_needs_the_kernel_and_initrd_on_the_node() {
        let dir = std::env::temp_dir().join(format!("caiman-kernels-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut req: CreateVmRequest = serde_json::from_str(r#"{"name":"k"}"#).unwrap();
        let said = missing_to_boot(&req, &dir).unwrap();
        assert!(said.contains("vmlinuz-alpine") && said.contains("caiman-initrd.img") && said.contains("--firmware"), "{said}");
        std::fs::write(dir.join("vmlinuz-alpine"), b"k").unwrap();
        let said = missing_to_boot(&req, &dir).unwrap();
        assert!(!said.contains("vmlinuz-alpine") && said.contains("caiman-initrd.img"), "{said}");
        std::fs::write(dir.join("caiman-initrd.img"), b"i").unwrap();
        assert!(missing_to_boot(&req, &dir).is_none());
        std::fs::remove_file(dir.join("vmlinuz-alpine")).unwrap();
        req.firmware = Some("default".into());
        assert!(missing_to_boot(&req, &dir).is_none(), "firmware machines bring their own");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_monitor_s_last_words_are_its_last_lines() {
        let log = std::env::temp_dir().join(format!("caiman-words-{}.log", std::process::id()));
        std::fs::write(&log, "one\n\ntwo\nthree\nError: cannot open the disk\n").unwrap();
        assert_eq!(last_words(log.to_str().unwrap()).unwrap(), "two | three | Error: cannot open the disk");
        std::fs::write(&log, "\n").unwrap();
        assert!(last_words(log.to_str().unwrap()).is_none());
        let _ = std::fs::remove_file(&log);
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
