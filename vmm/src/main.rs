//! caiman-vmm v0.6.0 -- KVM hypervisor without QEMU
//!
//! v0.6.0: virtio-blk + dynamic cmdline -- boots Debian/Alpine guests

use std::sync::{Arc, Mutex};
use anyhow::{Context, Result};
use std::io::Write;
use clap::Parser;
use kvm_ioctls::Kvm;
use tracing::{info, warn};

mod acpi;
mod cmdline;
mod device;
mod ebpf;
mod kvm;
mod netlink_ctrl;
mod seed;
mod smbios;
mod virtio;

use device::serial::Serial;
use device::pci::PciHostBridge;
use device::platform::Platform;
use virtio::net::{VirtioNet, VIRTIO_NET_MMIO_BASE};
use virtio::blk::{VirtioBlk, VIRTIO_BLK_MMIO_BASE};
use virtio::pci::VirtioPciDevice;

#[derive(Parser)]
#[command(name = "caiman-vmm", version = env!("CARGO_PKG_VERSION"), about = "KVM VMM -- no QEMU")]
struct Args {
    /// Linux kernel (bzImage) to boot directly.
    #[arg(long, required_unless_present = "firmware", conflicts_with = "firmware")]
    kernel:  Option<String>,
    /// PVH firmware image to boot instead of a kernel: it starts whatever
    /// bootloader is on the disk. Implies --virtio-bus pci.
    #[arg(long, conflicts_with_all = ["initrd", "cmdline"])]
    firmware: Option<String>,
    #[arg(long)] initrd:  Option<String>,
    #[arg(long)] disk:    Option<String>,

    #[arg(long)]
    cmdline: Option<String>,

    #[arg(long, default_value_t = 256)] mem_mib: u64,
    #[arg(long, default_value_t = 1)]   cpus:    u8,
    #[arg(long, default_value = "eth0")] uplink:  String,
    #[arg(long, default_value = "tap0")] tap:     String,
    #[arg(long, default_value = "1")]    vm_id:   String,
    #[arg(long, default_value = "")]       vm_name: String,

    /// How the guest finds its virtio devices. "mmio": announced on the
    /// kernel command line (needs a kernel built for it). "pci": plain PCI
    /// enumeration, which any distribution kernel understands.
    /// Defaults to mmio with --kernel and to pci with --firmware.
    #[arg(long, value_parser = ["mmio", "pci"])]
    virtio_bus: Option<String>,

    /// How the guest sees --disk. "virtio": virtio-blk, fastest, needs the
    /// guest to have the driver (Linux and the BSDs do). "nvme": an NVMe
    /// controller, which Windows and most imported VMs can boot from with
    /// the drivers they already carry.
    #[arg(long, value_parser = ["virtio", "nvme"], default_value = "virtio")]
    disk_bus: String,

    /// The network card the guest sees. "virtio": virtio-net, fastest, needs
    /// the driver in the guest. "e1000": an Intel 82540EM, which Windows and
    /// most imported VMs drive without installing anything.
    #[arg(long, value_parser = ["virtio", "e1000"], default_value = "virtio")]
    net_model: String,

    /// MAC address of the network card, as aa:bb:cc:dd:ee:ff. Without it one
    /// is derived from --vm-id, which only gives 256 distinct addresses:
    /// anything that runs more than a few VMs should pass its own.
    #[arg(long, value_parser = parse_mac)]
    mac: Option<[u8; 6]>,

    /// UUID the guest sees as its system UUID (SMBIOS). Derived from --vm-id
    /// when absent.
    #[arg(long, value_parser = smbios::parse_uuid)]
    uuid: Option<[u8; 16]>,

    /// Let the guest run its own virtual machines (expose SVM/VMX). Off by
    /// default: it is a large attack surface few guests need.
    #[arg(long)]
    nested_virt: bool,

    /// Directory with cloud-init files (meta-data, user-data and optionally
    /// network-config). They are handed to the guest on a small read-only
    /// disk labelled CIDATA, which cloud-init reads at first boot. Needs
    /// --virtio-bus pci (the default with --firmware).
    #[arg(long)]
    cloud_init: Option<String>,

    /// End the VM when the guest asks for a reset instead of restarting it.
    #[arg(long)]
    no_reboot: bool,
}

/// Parse `aa:bb:cc:dd:ee:ff`. A network card's own address is never a
/// group address, so those are refused.
fn parse_mac(text: &str) -> Result<[u8; 6], String> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 6 || parts.iter().any(|p| p.len() != 2) {
        return Err(format!("{text:?} is not a MAC address (want aa:bb:cc:dd:ee:ff)"));
    }
    let mut mac = [0u8; 6];
    for (byte, part) in mac.iter_mut().zip(&parts) {
        *byte = u8::from_str_radix(part, 16).map_err(|_| format!("{text:?} is not a MAC address"))?;
    }
    if mac[0] & 1 != 0 {
        return Err(format!("{text:?} is a group address, not a card's own"));
    }
    Ok(mac)
}

/// Counts consecutive guest resets that came right after start; carried
/// across restarts in the environment.
const RESET_STREAK_ENV: &str = "CAIMAN_RESET_STREAK";
/// A guest that resets this soon after starting did not get anywhere.
const RESET_QUICK: std::time::Duration = std::time::Duration::from_secs(10);
/// Quick resets in a row after which the VM is stopped instead of restarted.
const RESET_STREAK_MAX: u32 = 5;

/// What to do when the guest resets: `Some(streak)` to restart (with the new
/// streak count), `None` to give up because the guest is boot-looping.
fn next_reset_streak(previous: u32, uptime: std::time::Duration) -> Option<u32> {
    let streak = if uptime < RESET_QUICK { previous + 1 } else { 0 };
    (streak < RESET_STREAK_MAX).then_some(streak)
}

/// Restart the VM after a guest reset by replacing this process with a fresh
/// copy of itself: same PID, same console, same arguments.
///
/// A machine reset means every device, vCPU and in-kernel interrupt
/// controller back in its power-on state and the boot image loaded again.
/// Rebuilding the VM from nothing gives exactly that with no per-device
/// reset code to get subtly wrong. Guest RAM does not survive, which no
/// supported boot flow relies on. Only returns if the exec itself fails.
fn restart_in_place(streak: u32) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    // Nothing of the old VM may leak into the new one: mark every descriptor
    // above stdio close-on-exec (eventfds are not created that way).
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, CLOSE_RANGE_CLOEXEC) };
    // /proc/self/exe keeps pointing at the running binary even if the file
    // on disk has been replaced by an upgrade.
    std::process::Command::new("/proc/self/exe")
        .args(std::env::args_os().skip(1))
        .env(RESET_STREAK_ENV, streak.to_string())
        .exec()
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    info!("caiman-vmm v{} -- vm_id={} mem={}MiB cpus={}", env!("CARGO_PKG_VERSION"), args.vm_id, args.mem_mib, args.cpus);
    run(args).await
}

async fn run(args: Args) -> Result<()> {
    // -- 1. Guest memory (pre-allocate, register in Vm::new) ---------------
    let mem = kvm::memory::GuestMemory::alloc(args.mem_mib, false)?;
    let mem = Arc::new(mem);

    // -- 2. VM (creates KVM fd + VM fd + registers memory) -----------------
    let vm = kvm::vm::Vm::new(&*mem)?;

    let virtio_pci = match (args.virtio_bus.as_deref(), &args.firmware) {
        (Some("mmio"), Some(_)) => anyhow::bail!("--firmware needs --virtio-bus pci: firmware finds devices by PCI enumeration"),
        (Some(bus), _) => bus == "pci",
        (None, firmware) => firmware.is_some(),
    };

    // Build cmdline: explicit --cmdline wins; otherwise derive from devices.
    let effective_cmdline = match args.cmdline.clone() {
        Some(c) => c,
        None => cmdline::build_cmdline(&cmdline::CmdlineOpts {
            root_device: if args.disk.is_some() { Some("/dev/vda") } else { None },
            rootfstype:  if args.disk.is_some() { Some("ext4") } else { None },
            // virtio-mmio devices are announced on the cmdline; PCI ones are not.
            has_net:     !virtio_pci,
            has_disk:    !virtio_pci && args.disk.is_some(),
            ip_config:   None,
            extra:       None,
        }),
    };
    if args.firmware.is_none() {
        // With firmware the bootloader on the disk supplies its own command line.
        info!("cmdline: {effective_cmdline}");
    }

    // -- 3. ACPI tables + kernel -------------------------------------------
    let acpi_rsdp = acpi::install(&mem, args.cpus)?;
    info!("ACPI tables at {acpi_rsdp:#x} ({} vCPU)", args.cpus);
    smbios::install(&mem, &smbios::Identity {
        uuid:   args.uuid.unwrap_or_else(|| smbios::uuid_from_id(&args.vm_id)),
        serial: &args.vm_id,
    })?;

    let load = match (&args.firmware, &args.kernel) {
        (Some(firmware), _) => kvm::pvh::load_firmware(&mem, std::path::Path::new(firmware), acpi_rsdp)?,
        (None, Some(kernel)) => {
            let lr = kvm::loader::load_bzimage(
                &*mem,
                std::path::Path::new(kernel),
                &effective_cmdline,
                args.initrd.as_deref().map(std::path::Path::new),
                acpi_rsdp,
            )?;
            info!("Kernel entry={:#x}", lr.entry_point);
            kvm::loader::KernelLoadResult::from(lr)
        }
        (None, None) => unreachable!("clap requires --kernel or --firmware"),
    };

    // -- 4. virtio-net -----------------------------------------------------
    // Parse vm_id to u32 for MAC/netlink -- strip "vm-" prefix, take decimal or hash
    let vm_num: u32 = args.vm_id.trim_start_matches("vm-")
        .parse::<u32>()
        .unwrap_or_else(|_| {
            // Hash the string to a u32
            args.vm_id.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) & 0xFF
        });
    let mac  = args.mac.unwrap_or([0x02, 0xaa, 0xbb, 0x00, (vm_num >> 8) as u8, (vm_num & 0xFF) as u8]);
    // edk2 recognises its platform by the host bridge; a directly booted
    // kernel keeps seeing the i440FX it always has.
    let mut pci_bus = PciHostBridge::new(if args.firmware.is_some() {
        device::pci::HOST_BRIDGE_CLOUDHV
    } else {
        device::pci::HOST_BRIDGE_I440FX
    });

    // -- 5. virtio-blk (optional) ------------------------------------------
    // On PCI the disk is plugged first so it gets the lower slot.
    let _nvme = match (&args.disk, args.disk_bus.as_str()) {
        (Some(disk), "nvme") => {
            let nvme = device::nvme::Nvme::new(disk, false, &args.vm_id)?;
            let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
            let slot = pci_bus.add_device(Box::new(nvme.pci_device()?));
            nvme.start(vm.vm_fd(), gsi, Arc::clone(&mem))?;
            info!("nvme: {disk} at pci 00:{slot:02x}.0 intx gsi={gsi}");
            Some(nvme)
        }
        _ => None,
    };
    let vblk = if let Some(ref disk) = args.disk.as_ref().filter(|_| args.disk_bus == "virtio") {
        let blk = VirtioBlk::new(disk, false)?;
        if virtio_pci {
            let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
            blk.register_irq_pci(vm.vm_fd(), gsi)?;
            let slot = pci_bus.add_device(Box::new(VirtioPciDevice::new(
                blk.state.clone(), (0x01, 0x00), Some(blk.kickfd.try_clone().context("clone blk kickfd")?))));
            info!("virtio-blk: {disk} at pci 00:{slot:02x}.0 intx gsi={gsi}");
        } else {
            blk.register_irq(vm.vm_fd())?;
            info!("virtio-blk: {disk} at {:#x} irq={}", VIRTIO_BLK_MMIO_BASE, 6);
        }
        blk.start_dataplane(Arc::clone(&mem))?;
        Some(blk)
    } else {
        info!("virtio-blk: no disk provided (use --disk path.img)");
        None
    };

    let e1000 = if args.net_model == "e1000" {
        let nic = device::e1000::E1000::new(mac)?;
        let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
        let slot = pci_bus.add_device(Box::new(nic.pci_device()?));
        info!("e1000: at pci 00:{slot:02x}.0 intx gsi={gsi}");
        Some((nic, gsi))
    } else {
        None
    };
    // With an e1000 the virtio-net state still exists (the vCPU loop routes
    // its MMIO window) but it is not plugged in and moves no frames.
    let vnet = if virtio_pci && e1000.is_none() {
        let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
        let net = VirtioNet::new(vm.vm_fd(), mac, Some(gsi))?;
        let slot = pci_bus.add_device(Box::new(VirtioPciDevice::new(net.state.clone(), (0x02, 0x00), None)));
        info!("virtio-net: at pci 00:{slot:02x}.0");
        net
    } else {
        VirtioNet::new(vm.vm_fd(), mac, None)?
    };

    // Cloud-init seed: plugged after the network card so the boot disk keeps
    // the lowest slot and the firmware tries it first.
    let _seed_disk = match args.cloud_init {
        Some(ref dir) => {
            if !virtio_pci {
                anyhow::bail!("--cloud-init needs --virtio-bus pci");
            }
            let image = seed::build_from_dir(std::path::Path::new(dir))?;
            let _ = std::fs::create_dir_all("/var/run/caiman");
            let path = format!("/var/run/caiman/{}-seed.img", args.vm_id);
            std::fs::write(&path, image).with_context(|| format!("writing {path}"))?;
            let blk = VirtioBlk::new(&path, true)?;
            let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
            blk.register_irq_pci(vm.vm_fd(), gsi)?;
            let slot = pci_bus.add_device(Box::new(VirtioPciDevice::new(
                blk.state.clone(), (0x01, 0x00), Some(blk.kickfd.try_clone().context("clone seed kickfd")?))));
            blk.start_dataplane(Arc::clone(&mem))?;
            info!("cloud-init seed: {dir} at pci 00:{slot:02x}.0 intx gsi={gsi}");
            Some(blk)
        }
        None => None,
    };

    // -- 6. Serial + vCPUs ------------------------------------------------
    let serial_irqfd = Arc::new(vmm_sys_util::eventfd::EventFd::new(0).context("serial irqfd")?);
    vm.vm_fd().register_irqfd(&serial_irqfd, 4).map_err(|e| anyhow::anyhow!("serial irqfd: {e}"))?;
    let serial = Arc::new(Mutex::new(Serial::new()));
    serial.lock().unwrap().irqfd = Some(Arc::clone(&serial_irqfd));

    let vnet_state = Arc::clone(&vnet.state);
    let vblk_kick  = vblk.as_ref().and_then(|b| b.kickfd.try_clone().ok());
    let vblk_state = vblk.as_ref().map(|b| Arc::clone(&b.state));
    let pci = Arc::new(Mutex::new(pci_bus));
    // Power-off, reset and vCPU exits are reported here by the vCPU threads.
    let (vm_events_tx, vm_events) = std::sync::mpsc::channel();
    let platform = Arc::new(Platform::new(vm_events_tx));

    let _vcpu_threads: Vec<_> = (0..args.cpus)
        .map(|id| {
            let s  = Arc::clone(&serial);
            let vn = Arc::clone(&vnet_state);
            let vb = vblk_state.clone();
            let kick = vblk_kick.as_ref().and_then(|k| k.try_clone().ok());
            let pc = Arc::clone(&pci);
            let pl = Arc::clone(&platform);
            kvm::vcpu::Vcpu::new(&vm, id as u64, args.cpus, args.nested_virt, &*mem, &load)
                .map(|vcpu| vcpu.run(s, vn, vb, kick, pc, pl))
        })
        .collect::<Result<_>>()?;


    let started = std::time::Instant::now();
    info!("VM running:");
    println!("-----------------------------------------------------");
    write_vm_state(&args, std::process::id(), &mac);

    // -- v1.4: stdin -> serial RX bridge (no termios manipulation)
    // The host wrapper (API) provides the PTY in raw mode already.
    // We just read raw bytes from stdin and feed them to the UART.
    {
        let serial_stdin = Arc::clone(&serial);
        std::thread::Builder::new().name("serial-stdin".into()).spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 64];
            loop {
                match std::io::stdin().read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    // The UART queues the bytes and raises its own interrupt.
                    Ok(n) => serial_stdin.lock().unwrap().enqueue_rx(&buf[..n]),
                }
            }
        }).ok();
    }

    // The UART batches output up to a newline. A prompt such as "login: " has
    // none, so flush whatever is pending a few times per frame.
    {
        let serial_out = Arc::clone(&serial);
        std::thread::Builder::new().name("serial-flush".into()).spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(5));
            serial_out.lock().unwrap().flush();
        }).ok();
    }

    // -- 7. virtio-net dataplane -------------------------------------------
    match &e1000 {
        Some((nic, gsi)) => nic.start(vm.vm_fd(), *gsi, &args.tap, Arc::clone(&mem))?,
        None => vnet.start_dataplane(&args.tap, Arc::clone(&mem))?,
    }

    // -- 8. XDP -----------------------------------------------------------
    netlink_ctrl::vm_add(vm_num, &mac, &args.uplink).await.ok();

    // The VM ends at the first of: guest power-off, guest reset, or a vCPU
    // leaving its run loop. The other vCPUs may be parked inside KVM_RUN and
    // would never be joined; they go away with the process.
    let event = vm_events.recv().ok();
    match &event {
        Some(event) => info!("VM {} stopping: {event:?}", args.vm_id),
        None        => info!("VM {} stopping: all vCPUs gone", args.vm_id),
    }
    serial.lock().unwrap().flush();

    if matches!(event, Some(device::platform::VmEvent::Reset)) && !args.no_reboot {
        let previous = std::env::var(RESET_STREAK_ENV).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        match next_reset_streak(previous, started.elapsed()) {
            Some(streak) => {
                info!("VM {} reset by guest: restarting", args.vm_id);
                netlink_ctrl::vm_del(vm_num).await.ok();
                let err = restart_in_place(streak);
                warn!("VM {}: restart failed ({err}); stopping instead", args.vm_id);
            }
            None => warn!(
                "VM {}: {RESET_STREAK_MAX} resets in a row within {}s of starting; stopping",
                args.vm_id, RESET_QUICK.as_secs()
            ),
        }
    }
    println!("-----------------------------------------------------");
    netlink_ctrl::vm_del(vm_num).await.ok();
    info!("VM {} shutdown", args.vm_id);
    let state_path = format!("/var/run/caiman/{}.json", args.vm_id);
    let _ = std::fs::remove_file(&state_path);
    let _ = std::fs::remove_file(format!("/var/run/caiman/{}-seed.img", args.vm_id));
    Ok(())
}

pub fn fmt_mac(mac: &[u8; 6]) -> String {
    mac.map(|b| format!("{b:02x}")).join(":")
}

fn write_vm_state(args: &Args, pid: u32, mac: &[u8; 6]) {
    let state_dir = "/var/run/caiman";
    let _ = std::fs::create_dir_all(state_dir);
    let now = chrono::Utc::now().to_rfc3339();
    let state = serde_json::json!({
        "id":          args.vm_id,
        "name":        if args.vm_name.is_empty() { args.vm_id.clone() } else { args.vm_name.clone() },
        "status":      "RUNNING",
        "pid":         pid,
        "cpus":        args.cpus,
        "memMib":      args.mem_mib,
        "nodeName":    hostname::get().unwrap_or_default().to_string_lossy().to_string(),
        "kernel":      args.kernel,
        "disk":        args.disk,
        "mac":         fmt_mac(mac),
        "uplink":      "eth0",
        "labels":      {},
        "createdAt":   now,
        "startedAt":   now,
        "cpuUsagePct": 0.0,
        "memUsedMib":  0,
        "netRxMbps":   0.0,
        "netTxMbps":   0.0,
        "uptimeSecs":  0,
    });
    let path = format!("{}/{}.json", state_dir, args.vm_id);
    eprintln!("[DEBUG] writing to {}", path);
    match std::fs::write(&path, serde_json::to_string_pretty(&state).unwrap()) {
        Ok(_) => eprintln!("[DEBUG] write OK"),
        Err(e) => eprintln!("[DEBUG] write ERROR: {}", e),
    }
}

#[cfg(test)]
mod reset_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_reset_after_a_normal_run_restarts_and_clears_the_streak() {
        assert_eq!(next_reset_streak(4, Duration::from_secs(600)), Some(0));
    }

    #[test]
    fn quick_resets_are_counted() {
        assert_eq!(next_reset_streak(0, Duration::from_secs(1)), Some(1));
        assert_eq!(next_reset_streak(3, Duration::from_secs(1)), Some(4));
    }

    #[test]
    fn mac_addresses_are_parsed_strictly() {
        assert_eq!(parse_mac("02:ca:4c:04:39:17"), Ok([0x02, 0xca, 0x4c, 0x04, 0x39, 0x17]));
        assert!(parse_mac("02:aa:bb:00:4c:0").is_err(), "short octet");
        assert!(parse_mac("02:aa:bb:00:4c").is_err(), "five octets");
        assert!(parse_mac("02:aa:bb:00:4c:zz").is_err());
        assert!(parse_mac("01:00:5e:00:00:01").is_err(), "multicast");
    }

    #[test]
    fn a_boot_loop_is_stopped() {
        assert_eq!(next_reset_streak(RESET_STREAK_MAX - 1, Duration::from_secs(1)), None);
    }
}
