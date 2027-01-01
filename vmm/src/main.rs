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
mod console;
mod control;
mod watch;
mod device;
mod disk;
mod kvm;
mod seed;
mod smbios;
mod changed;
mod snapshot;
mod moving;
mod sealed;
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
    /// A disk: PATH[,cache=host|direct][,ro][,serial=TEXT]. A file or a
    /// block device. Repeat for more disks; the first is the one the
    /// machine starts from.
    #[arg(long)] disk:    Vec<String>,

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

    /// One more network card: TAP,mac=aa:bb:cc:dd:ee:ff[,model=virtio|e1000].
    /// Repeat for more, seven at most beside the first one, which is the
    /// one --tap, --mac and --net-model describe. Each goes on the PCI bus
    /// after the machine's other disks, in the order given, so that adding
    /// one moves nothing the machine already had. Needs --virtio-bus pci.
    #[arg(long, value_parser = parse_nic)]
    nic: Vec<Nic>,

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

    /// Give the machine a screen: a plain graphics card the firmware and
    /// the guest draw on (see `device/display.rs`). What is on it is read
    /// with the `screen` order. Needs --firmware, built with the driver for
    /// it. A machine with a screen cannot be saved or moved yet.
    #[arg(long, requires = "firmware")]
    display: bool,

    /// What the clock on the machine's board shows: "utc", or the wall
    /// clock of a time zone by its tz database name ("Europe/Madrid"),
    /// which is how Windows expects to find it. Summer and winter time
    /// are followed.
    #[arg(long, value_parser = |word: &str| device::platform::parse_clock(word).map(|_| word.to_string()), default_value = "utc")]
    clock: String,

    /// Keep in this file the time the guest sets its board clock to, and
    /// start the clock from it: what the battery does for a real one.
    #[arg(long)]
    clock_file: Option<std::path::PathBuf>,

    /// Serve the serial console on this Unix socket instead of on standard
    /// input and output. Whoever connects gets the recent output and then
    /// talks to the guest, byte for byte. The socket lasts as long as the VM:
    /// through guest resets, and whatever happens to the program that
    /// started it.
    #[arg(long)]
    console_sock: Option<std::path::PathBuf>,

    /// With --console-sock: also append the serial output to this file.
    #[arg(long, requires = "console_sock")]
    console_log: Option<std::path::PathBuf>,

    /// Take orders on this Unix socket: pause, resume, save, quit. See
    /// `control.rs`.
    #[arg(long)]
    control_sock: Option<std::path::PathBuf>,

    /// Go on from a machine saved with the `save` order instead of
    /// starting. Every other option must be what it was when the machine
    /// was saved: same memory, vCPUs, disks and cards.
    #[arg(long)]
    restore: Option<std::path::PathBuf>,

    /// Wait on this Unix socket for a running machine to be moved here
    /// from another monitor (its `migrate` order), and go on as that
    /// machine. Every other option must be what that machine was started
    /// with. See `moving.rs`.
    #[arg(long, conflicts_with = "restore")]
    incoming: Option<std::path::PathBuf>,

    /// With `--incoming`: also wait on a TCP port of this address for the
    /// machine to come straight from the other monitor, sealed with the
    /// key in the environment variable CAIMAN_MOVE_KEY. The port chosen
    /// is written to `<socket>.port`.
    #[arg(long, requires = "incoming")]
    incoming_direct: Option<std::net::IpAddr>,
}

/// Parse `aa:bb:cc:dd:ee:ff`. A network card's own address is never a
/// group address, so those are refused.
/// Where the screen is on the PCI bus: the last slot.
const DISPLAY_PCI_SLOT: u8 = 31;
/// The KVM memory slot of the screen's memory; the machine's own memory
/// has the first three.
const DISPLAY_MEMORY_SLOT: u32 = 16;

/// The network cards a machine may have, the first one counted.
const MOST_NICS: usize = 8;

/// A network card beside the first one, as --nic gives it.
#[derive(Clone, Debug, PartialEq)]
struct Nic {
    tap: String,
    mac: [u8; 6],
    /// What the guest sees; the first card's model when not said.
    model: Option<String>,
}

fn parse_nic(text: &str) -> Result<Nic, String> {
    let mut parts = text.split(',');
    let tap = parts.next().unwrap_or_default().trim().to_string();
    // IFNAMSIZ less the closing zero.
    if tap.is_empty() || tap.len() > 15 || tap.contains(['/', '=']) || tap.contains(char::is_whitespace) {
        return Err(format!("a card begins with the name of its tap, 15 characters at most: {text}"));
    }
    let (mut mac, mut model) = (None, None);
    for part in parts {
        match part.split_once('=') {
            Some(("mac", value)) if mac.is_none() => mac = Some(parse_mac(value)?),
            Some(("model", value)) if model.is_none() && matches!(value, "virtio" | "e1000") => model = Some(value.to_string()),
            Some(("model", value)) if model.is_none() => return Err(format!("a card is virtio or e1000, not {value}")),
            _ => return Err(format!("not understood in a card: {part} (TAP,mac=aa:bb:cc:dd:ee:ff[,model=virtio|e1000])")),
        }
    }
    let mac = mac.ok_or_else(|| format!("the card on {tap} needs its address: {tap},mac=aa:bb:cc:dd:ee:ff"))?;
    Ok(Nic { tap, mac, model })
}

/// Why these cards cannot be one machine's, when they cannot: `first` is
/// the tap and the address of the first card.
fn nics_refused(first: (&str, [u8; 6]), more: &[Nic], on_pci: bool) -> Option<String> {
    if more.is_empty() {
        return None;
    }
    if !on_pci {
        return Some("more than one network card needs --virtio-bus pci".into());
    }
    if more.len() + 1 > MOST_NICS {
        return Some(format!("a machine takes {MOST_NICS} network cards at most, and {} were given", more.len() + 1));
    }
    let mut seen = vec![(first.0.to_string(), first.1)];
    for nic in more {
        if seen.iter().any(|(tap, _)| *tap == nic.tap) {
            return Some(format!("two network cards on the same tap, {}", nic.tap));
        }
        if seen.iter().any(|(_, mac)| *mac == nic.mac) {
            return Some(format!("two network cards with the same address, {}", fmt_mac(&nic.mac)));
        }
        seen.push((nic.tap.clone(), nic.mac));
    }
    None
}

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

/// A guest that resets this soon after starting did not get anywhere.
const RESET_QUICK: std::time::Duration = std::time::Duration::from_secs(10);
/// Quick resets in a row after which the VM is stopped instead of restarted.
const RESET_STREAK_MAX: u32 = 5;
/// Set in the environment of the process that actually runs the VM.
const WORKER_ENV: &str = "CAIMAN_VMM_WORKER";
/// Exit status with which the worker reports "the guest asked for a reset".
const RESET_EXIT_CODE: i32 = 82;

/// What to do when the guest resets: `Some(streak)` to restart (with the new
/// streak count), `None` to give up because the guest is boot-looping.
fn next_reset_streak(previous: u32, uptime: std::time::Duration) -> Option<u32> {
    let streak = if uptime < RESET_QUICK { previous + 1 } else { 0 };
    (streak < RESET_STREAK_MAX).then_some(streak)
}

/// How a VM run ended.
#[derive(Debug, PartialEq, Eq)]
enum VmEnd {
    Stopped,
    Reset,
}

/// What the supervisor does once the worker process is gone.
#[derive(Debug, PartialEq, Eq)]
enum AfterWorker {
    /// The guest reset: start a new worker, carrying this streak.
    Restart(u32),
    /// The guest keeps resetting right after start: give up.
    BootLoop,
    /// The VM is over; leave with this status.
    Exit(i32),
    /// The worker was killed by this signal; die the same way.
    Signal(i32),
}

fn after_worker(code: Option<i32>, signal: Option<i32>, streak: u32, uptime: std::time::Duration) -> AfterWorker {
    match (code, signal) {
        (Some(RESET_EXIT_CODE), _) => match next_reset_streak(streak, uptime) {
            Some(streak) => AfterWorker::Restart(streak),
            None => AfterWorker::BootLoop,
        },
        (Some(code), _) => AfterWorker::Exit(code),
        (None, Some(signal)) => AfterWorker::Signal(signal),
        (None, None) => AfterWorker::Exit(1),
    }
}

/// PID of the running worker, for the signal handler. 0 while there is none.
static WORKER_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// A signal that arrived while no worker was running yet.
static PENDING_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn forward_signal(signal: libc::c_int) {
    use std::sync::atomic::Ordering::SeqCst;
    let pid = WORKER_PID.load(SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, signal) };
    } else {
        PENDING_SIGNAL.store(signal, SeqCst);
    }
}

/// Run the VM in a child process and start it again whenever the guest
/// resets. This process keeps the PID and the console for the VM's whole
/// life and has a single thread; the worker holds the vCPUs and devices.
///
/// A machine reset means every device, vCPU and in-kernel interrupt
/// controller back in its power-on state and the boot image loaded again.
/// A new process gives exactly that with no per-device reset code to get
/// subtly wrong. Guest RAM does not survive, which no supported boot flow
/// relies on.
///
/// The worker used to replace itself with exec() instead. On the test host
/// that died with SIGKILL partway through the exec, depending on timing,
/// with vCPU and device threads still alive. Here the worker ends like any
/// other process and nothing of it is carried over.
/// The command line without `--restore <file>` or `--incoming <socket>`
/// (or their `=` forms): a guest that resets starts afresh, it does not
/// go back to the moment it was saved or wait to arrive again.
fn without_restore(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let mut kept = Vec::new();
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
        } else if arg == "--restore" || arg == "--incoming" || arg == "--incoming-direct" {
            skip_next = true;
        } else if !["--restore=", "--incoming=", "--incoming-direct="].iter().any(|form| arg.to_string_lossy().starts_with(form)) {
            kept.push(arg);
        }
    }
    kept
}

fn supervise(vm_id: &str, console_sock: Option<&std::path::Path>, console_log: Option<&std::path::Path>) -> Result<()> {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::sync::atomic::Ordering::SeqCst;

    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT] {
        unsafe { libc::signal(signal, forward_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }

    let mut console = match console_sock {
        Some(sock) => Some(console::Console::open(sock, console_log)?),
        None => None,
    };

    let mut streak = 0;
    let mut started_before = false;
    loop {
        let started = std::time::Instant::now();
        let mut command = std::process::Command::new("/proc/self/exe");
        // A saved machine is gone on from once. When the guest resets
        // after that, it starts like any other: going back to the saved
        // moment would undo everything it has done since.
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        command.args(if started_before { without_restore(args) } else { args }).env(WORKER_ENV, "1");
        started_before = true;
        // Keep our own name on the command line instead of "/proc/self/exe".
        if let Some(name) = std::env::args_os().next() {
            command.arg0(name);
        }
        // The worker must not outlive this process, however it dies.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if let Some(console) = &console {
            let (stdin, stdout) = console.worker_stdio()?;
            command.stdin(stdin).stdout(stdout);
        }
        let mut worker = command.spawn().context("starting the VM worker process")?;
        WORKER_PID.store(worker.id() as i32, SeqCst);
        match PENDING_SIGNAL.swap(0, SeqCst) {
            0 => {}
            signal => unsafe { libc::kill(worker.id() as i32, signal); },
        }
        let status = match console.as_mut() {
            None => worker.wait(),
            // Serve the console while the worker runs, looking in on it
            // between rounds.
            Some(console) => loop {
                match worker.try_wait() {
                    Ok(None) => console.pump(100),
                    Ok(Some(status)) => {
                        console.pump(0); // whatever it printed last
                        break Ok(status);
                    }
                    Err(e) => break Err(e),
                }
            },
        };
        WORKER_PID.store(0, SeqCst);
        let status = status.context("waiting for the VM worker process")?;

        match after_worker(status.code(), status.signal(), streak, started.elapsed()) {
            AfterWorker::Restart(next) => {
                if PENDING_SIGNAL.load(SeqCst) != 0 {
                    return Ok(()); // asked to stop while between workers
                }
                info!("VM {vm_id} reset by guest: restarting");
                streak = next;
            }
            AfterWorker::BootLoop => {
                warn!(
                    "VM {vm_id}: {RESET_STREAK_MAX} resets in a row within {}s of starting; stopping",
                    RESET_QUICK.as_secs()
                );
                remove_vm_state(vm_id);
                return Ok(());
            }
            AfterWorker::Exit(0) => return Ok(()),
            AfterWorker::Exit(code) => {
                drop(console); // exit() runs no destructors; this removes the socket
                std::process::exit(code)
            }
            AfterWorker::Signal(signal) => {
                remove_vm_state(vm_id);
                drop(console);
                unsafe {
                    libc::signal(signal, libc::SIG_DFL);
                    libc::raise(signal);
                }
                std::process::exit(128 + signal);
            }
        }
    }
}

fn remove_vm_state(vm_id: &str) {
    let _ = std::fs::remove_file(format!("/var/run/caiman/{vm_id}.json"));
    let _ = std::fs::remove_file(format!("/var/run/caiman/{vm_id}-seed.img"));
}

/// The PID the rest of the node knows this VM by: the supervisor's when
/// there is one, since it is the one that stays for the VM's whole life.
fn vm_pid() -> u32 {
    if std::env::var_os(WORKER_ENV).is_some() {
        unsafe { libc::getppid() as u32 }
    } else {
        std::process::id()
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    // With --no-reboot nothing is ever restarted, so there is nothing to
    // supervise, unless the console is served from here.
    if (!args.no_reboot || args.console_sock.is_some()) && std::env::var_os(WORKER_ENV).is_none() {
        return supervise(&args.vm_id, args.console_sock.as_deref(), args.console_log.as_deref());
    }
    // Started through /proc/self/exe the kernel names the process "exe";
    // tools that look processes up by name expect "caiman-vmm".
    unsafe { libc::prctl(libc::PR_SET_NAME, b"caiman-vmm\0".as_ptr()) };
    info!("caiman-vmm v{} -- vm_id={} mem={}MiB cpus={}", env!("CARGO_PKG_VERSION"), args.vm_id, args.mem_mib, args.cpus);
    let end = tokio::runtime::Runtime::new().context("starting the async runtime")?.block_on(run(args))?;
    if end == VmEnd::Reset {
        // vCPU and device threads are still running; they end with the process.
        std::process::exit(RESET_EXIT_CODE);
    }
    Ok(())
}

/// Take the disk image for this VM alone, for as long as the process lives.
///
/// Two VMs writing one image destroy its file system, and nothing else
/// stops that: the image is an ordinary file. The lock is advisory (other
/// programs can still read or copy the file) and the kernel drops it when
/// the process ends, however it ends.
///
/// The image is opened for writing although nothing is written through this
/// handle: on NFS an exclusive lock is only granted on a file open for
/// writing, and a shared store is where two nodes could reach one image.
pub(crate) fn lock_disk(path: &str) -> Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path)
        .with_context(|| format!("opening disk {path}"))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            anyhow::bail!("disk {path} is in use by another virtual machine");
        }
        return Err(error).with_context(|| format!("locking disk {path}"));
    }
    Ok(file)
}

async fn run(args: Args) -> Result<VmEnd> {
    // Before anything is built: a second VM on the same image must not get
    // as far as touching it.
    // A machine that is to arrive from another monitor finds its disk
    // held by that one, which lets go when it hands the machine over.
    let disks = args.disk.iter().map(|text| text.parse::<disk::Spec>()).collect::<Result<Vec<_>>>()?;
    if disks.len() > disk::MOST {
        anyhow::bail!("a machine takes {} disks at most, and {} were given", disk::MOST, disks.len());
    }
    // A disk the machine only reads is not held: several may read it.
    let written: Vec<String> = disks.iter().filter(|d| !d.read_only).map(|d| d.path.clone()).collect();
    let disk_hold = if written.is_empty() {
        None
    } else {
        Some(Arc::new(control::DiskHold::new(&written, args.incoming.is_none())?))
    };
    let first_disk = disks.first();

    // -- 1. Guest memory (pre-allocate, register in Vm::new) ---------------
    let mem = kvm::memory::GuestMemory::alloc(args.mem_mib, false)?;
    let mem = Arc::new(mem);

    // Going on from a saved machine: the devices' workers start below and
    // must leave the queues alone until everything is back in place.
    if args.restore.is_some() || args.incoming.is_some() {
        snapshot::freeze();
    }

    // -- 2. VM (creates KVM fd + VM fd + registers memory) -----------------
    let vm = Arc::new(kvm::vm::Vm::new(&*mem)?);

    let virtio_pci = match (args.virtio_bus.as_deref(), &args.firmware) {
        (Some("mmio"), Some(_)) => anyhow::bail!("--firmware needs --virtio-bus pci: firmware finds devices by PCI enumeration"),
        (Some(bus), _) => bus == "pci",
        (None, firmware) => firmware.is_some(),
    };

    // Build cmdline: explicit --cmdline wins; otherwise derive from devices.
    let effective_cmdline = match args.cmdline.clone() {
        Some(c) => c,
        None => cmdline::build_cmdline(&cmdline::CmdlineOpts {
            root_device: if first_disk.is_some() { Some("/dev/vda") } else { None },
            rootfstype:  if first_disk.is_some() { Some("ext4") } else { None },
            // virtio-mmio devices are announced on the cmdline; PCI ones are not.
            has_net:     !virtio_pci,
            has_disk:    !virtio_pci && first_disk.is_some(),
            ip_config:   None,
            extra:       None,
        }),
    };
    if args.firmware.is_none() {
        // With firmware the bootloader on the disk supplies its own command line.
        info!("cmdline: {effective_cmdline}");
    }

    // -- 3. ACPI tables + kernel -------------------------------------------
    let acpi_rsdp = acpi::install(&mem, args.cpus, args.display)?;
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
    if disks.len() > 1 && !virtio_pci {
        anyhow::bail!("more than one disk needs --virtio-bus pci");
    }
    let _nvme = match (first_disk, args.disk_bus.as_str()) {
        (Some(disk), "nvme") => {
            let nvme = device::nvme::Nvme::new(disk, &args.vm_id)?;
            let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
            let slot = pci_bus.add_device(Box::new(nvme.pci_device()?));
            nvme.start(vm.vm_fd(), gsi, Arc::clone(&mem))?;
            info!("nvme: {} at pci 00:{slot:02x}.0 intx gsi={gsi}", disk.path);
            Some(nvme)
        }
        _ => None,
    };
    let vblk = if let Some(disk) = first_disk.filter(|_| args.disk_bus == "virtio") {
        let blk = VirtioBlk::new(disk, "caiman-blk-0")?;
        let disk = &disk.path;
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
        let kick = net.state.lock().unwrap().kick().context("clone net kick")?;
        let slot = pci_bus.add_device(Box::new(VirtioPciDevice::with_msix(net.state.clone(), (0x02, 0x00), Some(kick), net.msix.clone())));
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
            // Under another name and moved into place: a monitor this
            // machine is arriving from still reads the image it made.
            let draft = format!("{path}.{}", std::process::id());
            std::fs::write(&draft, image).with_context(|| format!("writing {draft}"))?;
            std::fs::rename(&draft, &path).with_context(|| format!("writing {path}"))?;
            let blk = VirtioBlk::new(&disk::Spec::file(&path, true), "caiman-blk-0")?;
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

    // The machine's other disks, after everything a machine of one disk
    // has: none of those changes its place on the bus when a disk is
    // added. Each on the bus the first one is on, and each with a serial
    // the guest can find it by, whatever order it sees them in.
    let (mut more_blk, mut _more_nvme) = (Vec::new(), Vec::new());
    for (n, disk) in disks.iter().enumerate().skip(1) {
        let serial = format!("caiman-disk-{n}");
        let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
        if args.disk_bus == "nvme" {
            let nvme = device::nvme::Nvme::new(disk, &serial)?;
            let slot = pci_bus.add_device(Box::new(nvme.pci_device()?));
            nvme.start(vm.vm_fd(), gsi, Arc::clone(&mem))?;
            info!("nvme: {} at pci 00:{slot:02x}.0 intx gsi={gsi}", disk.path);
            _more_nvme.push(nvme);
        } else {
            let blk = VirtioBlk::new(disk, &serial)?;
            blk.register_irq_pci(vm.vm_fd(), gsi)?;
            let slot = pci_bus.add_device(Box::new(VirtioPciDevice::new(
                blk.state.clone(), (0x01, 0x00), Some(blk.kickfd.try_clone().context("clone blk kickfd")?))));
            blk.start_dataplane(Arc::clone(&mem))?;
            info!("virtio-blk: {} at pci 00:{slot:02x}.0 intx gsi={gsi}", disk.path);
            more_blk.push(blk);
        }
    }

    // The machine's other network cards, after its other disks for the
    // same reason: a machine that gains a card finds everything it had
    // where it was. Each is a device of its own, with its own tap.
    if let Some(why) = nics_refused((&args.tap, mac), &args.nic, virtio_pci) {
        anyhow::bail!(why);
    }
    let (mut more_net, mut more_e1000) = (Vec::new(), Vec::new());
    for nic in &args.nic {
        let gsi = device::pci::intx_gsi(pci_bus.next_free_slot());
        if nic.model.as_deref().unwrap_or(&args.net_model) == "e1000" {
            let card = device::e1000::E1000::new(nic.mac)?;
            let slot = pci_bus.add_device(Box::new(card.pci_device()?));
            info!("e1000: {} on {} at pci 00:{slot:02x}.0 intx gsi={gsi}", fmt_mac(&nic.mac), nic.tap);
            more_e1000.push((card, gsi, nic.tap.clone()));
        } else {
            let net = VirtioNet::new(vm.vm_fd(), nic.mac, Some(gsi))?;
            let kick = net.state.lock().unwrap().kick().context("clone net kick")?;
            let slot = pci_bus.add_device(Box::new(VirtioPciDevice::with_msix(net.state.clone(), (0x02, 0x00), Some(kick), net.msix.clone())));
            info!("virtio-net: {} on {} at pci 00:{slot:02x}.0", fmt_mac(&nic.mac), nic.tap);
            more_net.push((net, nic.tap.clone()));
        }
    }

    // The screen, in the last slot of the bus whatever else the machine
    // has: a disk or a card more or less never moves it.
    let screen = if args.display {
        anyhow::ensure!(virtio_pci, "--display needs --virtio-bus pci");
        let screen = device::display::Screen::new()?;
        let (vm, host) = (Arc::clone(&vm), screen.host_address());
        let mut at_now = None;
        let slot = pci_bus.add_device_at(DISPLAY_PCI_SLOT, Box::new(screen.pci_device(Box::new(move |at| {
            let region = |guest_phys_addr, memory_size| kvm_bindings::kvm_userspace_memory_region { slot: DISPLAY_MEMORY_SLOT, flags: 0, guest_phys_addr, memory_size, userspace_addr: host };
            // A slot is moved by taking it away and giving it again.
            if let Some(was) = at_now.take() {
                // SAFETY: a size of zero only removes the slot.
                unsafe { vm.vm_fd().set_user_memory_region(region(was, 0)) }.context("taking the screen's memory from where it was")?;
            }
            if let Some(at) = at {
                // SAFETY: `host` is the screen's own mapping, of this size, for the life of the process.
                unsafe { vm.vm_fd().set_user_memory_region(region(at, device::display::VRAM_SIZE as u64)) }.context("KVM_SET_USER_MEMORY_REGION for the screen")?;
                at_now = Some(at);
            }
            Ok(())
        }))));
        info!("display: at pci 00:{slot:02x}.0, {} MiB", device::display::VRAM_SIZE >> 20);
        Some(screen)
    } else {
        None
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
    platform.set_clock(device::platform::parse_clock(&args.clock).map_err(anyhow::Error::msg)?, args.clock_file.clone());
    {
        let vm = Arc::clone(&vm);
        platform.set_sci_line(Box::new(move |level| {
            let _ = vm.vm_fd().set_irq_line(device::platform::SCI_IRQ as u32, level);
        }));
    }
    // A machine with a screen has a keyboard and a mouse to go with it.
    if args.display {
        let vm = Arc::clone(&vm);
        platform.set_input(Arc::new(device::i8042::I8042::new(Box::new(move |irq, level| {
            let _ = vm.vm_fd().set_irq_line(irq, level);
        }))));
        info!("keyboard and mouse: i8042 at ports 0x60 and 0x64");
    }

    let halt = kvm::vcpu::Halt::new(&vm, args.cpus as usize);
    let machine = Arc::new(control::Machine {
        vm: Arc::clone(&vm),
        mem: Arc::clone(&mem),
        halt: Arc::clone(&halt),
        pci: Arc::clone(&pci),
        serial: Arc::clone(&serial),
        platform: Arc::clone(&platform),
        cpus: args.cpus,
        mem_mib: args.mem_mib,
        cannot_save: if args.nested_virt {
            Some("a machine that may run virtual machines of its own cannot be saved yet".into())
        } else if !virtio_pci {
            Some("a machine whose devices are not on the PCI bus cannot be saved yet".into())
        } else {
            None
        },
        disk: disk_hold.clone(),
        moving: Mutex::new(None),
        screen,
    });
    // A saved machine: its memory replaces what the start loaded, and its
    // state goes into the machine just built. The vCPUs take theirs below.
    let saved = match &args.restore {
        Some(path) => {
            let state = snapshot::read(path, &mem)?;
            machine.restore(&state).with_context(|| format!("restoring {}", path.display()))?;
            info!("going on from {} (saved {} by version {})", path.display(), state["saved_at"].as_str().unwrap_or("?"), state["saved_by"].as_str().unwrap_or("?"));
            Some(state)
        }
        None => None,
    };
    // Or a machine that arrives from another monitor: the same, with its
    // memory and state coming over a socket while it still runs there.
    let mut arrival = None;
    // What the sender noted as written to each disk since its backups.
    let mut carried_maps = serde_json::Value::Null;
    let saved = match &args.incoming {
        Some(path) => {
            let direct = match args.incoming_direct {
                Some(ip) => {
                    let key = std::env::var("CAIMAN_MOVE_KEY").ok().and_then(|hex| sealed::key_from(&hex)).context("--incoming-direct needs the key of the move in CAIMAN_MOVE_KEY (64 hexadecimal digits)")?;
                    Some(moving::Direct { ip, key })
                }
                None => None,
            };
            let mut arrived = moving::receive(path, direct.as_ref(), &mem, args.cpus, args.mem_mib)?;
            let taken = (|| {
                if let Some(disk) = &disk_hold {
                    disk.take().context("the sender has not let go of the disk")?;
                }
                snapshot::note_time_away(&arrived.state);
                machine.restore(&arrived.state).context("taking the state of the machine that arrived")
            })();
            arrived.mark("disk and devices");
            if let Err(e) = taken {
                arrived.refuse(&format!("{e:#}"));
                return Err(e);
            }
            let state = arrived.state.take();
            carried_maps = state["changed"].clone();
            arrival = Some(arrived);
            // Its vCPUs wait where they would begin until the sender says go.
            halt.hold();
            Some(state)
        }
        None => saved,
    };
    if let Some(path) = &args.control_sock {
        control::serve(path.clone(), Arc::clone(&machine))?;
    }

    // Every vCPU is made before any runs: a saved machine's interrupt
    // controllers go back only once there are processors to hand its
    // waiting interrupts to.
    let vcpus: Vec<kvm::vcpu::Vcpu> = (0..args.cpus)
        .map(|id| kvm::vcpu::Vcpu::new(&vm, id as u64, args.cpus, args.nested_virt, &*mem, &load, saved.as_ref().map(|s| &s["vcpus"][id as usize])))
        .collect::<Result<_>>()?;
    if let Some(arrival) = &mut arrival {
        arrival.mark("vcpus");
    }
    if let Some(state) = &saved {
        machine.restore_interrupts(state).context("restoring the interrupt controllers")?;
    }
    if let Some(arrival) = &mut arrival {
        arrival.mark("interrupt controllers");
    }
    if arrival.is_none() {
        // The disks are this monitor's: take up what the one before
        // left about them, before anything can be written.
        changed::begin().context("taking up the note of what changed on the disks")?;
    }
    let _vcpu_threads: Vec<_> = vcpus
        .into_iter()
        .map(|vcpu| {
            let s  = Arc::clone(&serial);
            let vn = Arc::clone(&vnet_state);
            let vb = vblk_state.clone();
            let kick = vblk_kick.as_ref().and_then(|k| k.try_clone().ok());
            let pc = Arc::clone(&pci);
            let pl = Arc::clone(&platform);
            let hl = Arc::clone(&halt);
            vcpu.run(s, vn, vb, kick, pc, pl, hl)
        })
        .collect();


    let started = std::time::Instant::now();
    info!("VM running:");
    println!("-----------------------------------------------------");
    write_vm_state(&args, vm_pid(), &mac);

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
    for (net, tap) in &more_net {
        net.start_dataplane(tap, Arc::clone(&mem))?;
    }
    for (card, gsi, tap) in &more_e1000 {
        card.start(vm.vm_fd(), *gsi, tap, Arc::clone(&mem))?;
    }

    // A machine that arrived is ready now, and stays as it is until the
    // sender says to run: until then the sender may still take it back,
    // and nothing here must have touched the disk or the network.
    if let Some(arrival) = &mut arrival {
        arrival.mark("threads and network card");
        arrival.ready()?;
        changed::arrive(&carried_maps).context("taking up the note of what changed on the disks")?;
        info!("the machine that arrived is this monitor's now");
    }
    if saved.is_some() {
        // Everything is back: the workers may look at the queues again.
        // The driver's notifications and the interrupts that were on
        // their way when the machine was saved did not travel with it, so
        // each device is told to look, and each one with something for
        // the guest raises its line again.
        snapshot::thaw();
        for blk in vblk.iter().chain(_seed_disk.iter()).chain(more_blk.iter()) {
            let _ = blk.kickfd.write(1);
            if *virtio::pci::VirtioDeviceState::irq_status(&mut *blk.state.lock().unwrap()) != 0 {
                let _ = blk.irqfd.write(1);
            }
        }
        for nvme in _nvme.iter().chain(_more_nvme.iter()) {
            nvme.go_on();
        }
        for card in e1000.iter().map(|(card, _)| card).chain(more_e1000.iter().map(|(card, _, _)| card)) {
            card.go_on();
        }
        for net in e1000.is_none().then_some(&vnet).into_iter().chain(more_net.iter().map(|(net, _)| net)) {
            let mut state = net.state.lock().unwrap();
            if let Ok(kick) = state.kick() {
                let _ = kick.write(1);
            }
            if *virtio::pci::VirtioDeviceState::irq_status(&mut *state) != 0 {
                let _ = net.irqfd.write(1);
            }
            // By message there is no ISR to say something was pending:
            // both queues are told, and a queue with nothing new costs
            // the guest one look.
            if let Some(m) = &net.msix {
                m.interrupt_queue(0);
                m.interrupt_queue(1);
            }
        }
    }

    if arrival.is_some() {
        // Each card says where the machine is now, on its own network.
        for net in e1000.is_none().then_some(&vnet).into_iter().chain(more_net.iter().map(|(net, _)| net)) {
            net.tell_presence();
        }
        for card in e1000.iter().map(|(card, _)| card).chain(more_e1000.iter().map(|(card, _, _)| card)) {
            card.tell_presence();
        }
        halt.go();
    }

    // The VM ends at the first of: guest power-off, guest reset, or a vCPU
    // leaving its run loop. The other vCPUs may be parked inside KVM_RUN and
    // would never be joined; they go away with the process.
    let event = vm_events.recv().ok();
    match &event {
        Some(event) => info!("VM {} stopping: {event:?}", args.vm_id),
        None        => info!("VM {} stopping: all vCPUs gone", args.vm_id),
    }
    serial.lock().unwrap().flush();
    // Nothing more goes to the disks, and what changed on them since
    // each backup is left beside them: unless they are another monitor's
    // by now, which then keeps that note itself.
    changed::end(machine.disk.as_ref().is_some_and(|hold| hold.holds()));

    println!("-----------------------------------------------------");
    if matches!(event, Some(device::platform::VmEvent::Reset)) && !args.no_reboot {
        // The supervisor starts the VM again; its state file stays.
        return Ok(VmEnd::Reset);
    }
    info!("VM {} shutdown", args.vm_id);
    remove_vm_state(&args.vm_id);
    Ok(VmEnd::Stopped)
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
        "disk":        args.disk.first(),
        "disks":       args.disk,
        "mac":         fmt_mac(mac),
        "nics":        std::iter::once((args.tap.clone(), *mac)).chain(args.nic.iter().map(|n| (n.tap.clone(), n.mac)))
            .map(|(tap, mac)| serde_json::json!({ "tap": tap, "mac": fmt_mac(&mac) })).collect::<Vec<_>>(),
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
mod disk_lock_tests {
    use super::lock_disk;

    #[test]
    fn a_machine_holds_all_of_its_disks_or_none() {
        let dir = std::env::temp_dir();
        let paths: Vec<String> = ["a", "b"].iter().map(|n| dir.join(format!("caiman-hold-{}-{n}", std::process::id())).to_str().unwrap().to_string()).collect();
        for path in &paths {
            std::fs::write(path, b"disk").unwrap();
        }
        // Another machine has the second disk.
        let other = lock_disk(&paths[1]).unwrap();
        let hold = crate::control::DiskHold::new(&paths, false).unwrap();
        assert!(hold.take().unwrap_err().to_string().contains("in use by another virtual machine"));
        // The first was let go of again: nothing is half held.
        drop(lock_disk(&paths[0]).unwrap());
        drop(other);
        hold.take().unwrap();
        assert!(lock_disk(&paths[0]).is_err() && lock_disk(&paths[1]).is_err());
        hold.let_go().unwrap();
        drop(lock_disk(&paths[0]).unwrap());
        drop(lock_disk(&paths[1]).unwrap());
        for path in &paths {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn a_disk_image_goes_to_one_vm_at_a_time() {
        let path = std::env::temp_dir().join(format!("caiman-disk-lock-{}", std::process::id()));
        std::fs::write(&path, b"image").unwrap();
        let path = path.to_str().unwrap();

        let first = lock_disk(path).unwrap();
        let refused = lock_disk(path).unwrap_err().to_string();
        assert!(refused.contains("in use by another virtual machine"), "{refused}");

        drop(first); // the first VM is gone
        lock_disk(path).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod reset_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_guest_that_resets_does_not_go_back_to_the_saved_moment() {
        let args = |list: &[&str]| list.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        assert_eq!(without_restore(args(&["--disk", "d.img", "--restore", "/x/saved", "--cpus", "2"])), args(&["--disk", "d.img", "--cpus", "2"]));
        assert_eq!(without_restore(args(&["--restore=/x/saved", "--cpus", "2"])), args(&["--cpus", "2"]));
        assert_eq!(without_restore(args(&["--cpus", "2"])), args(&["--cpus", "2"]));
        assert_eq!(without_restore(args(&["--incoming", "/x/in.sock", "--incoming-direct", "10.0.0.1", "--cpus", "2", "--incoming=/y", "--incoming-direct=::1"])), args(&["--cpus", "2"]));
    }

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
    fn a_card_is_its_tap_its_address_and_perhaps_its_model() {
        let mac = [0x02, 0xca, 0x15, 0, 0, 0x07];
        assert_eq!(parse_nic("caimb30c69-1,mac=02:ca:15:00:00:07").unwrap(), Nic { tap: "caimb30c69-1".into(), mac, model: None });
        assert_eq!(parse_nic("t1,model=e1000,mac=02:ca:15:00:00:07").unwrap(), Nic { tap: "t1".into(), mac, model: Some("e1000".into()) });
        // Its address is not made up: two cards would get the same one.
        assert!(parse_nic("t1").unwrap_err().contains("needs its address"));
        assert!(parse_nic("t1,mac=02:ca:15:00:00:07,model=rtl8139").unwrap_err().contains("virtio or e1000"));
        assert!(parse_nic("t1,mac=02:ca:15:00:00:07,vlan=20").unwrap_err().contains("not understood"));
        assert!(parse_nic("t1,mac=02:ca:15:00:00:07,mac=02:ca:15:00:00:08").is_err());
        assert!(parse_nic(",mac=02:ca:15:00:00:07").is_err());
        assert!(parse_nic("a-name-too-long-for-a-tap,mac=02:ca:15:00:00:07").is_err());
        // A multicast address is no card's.
        assert!(parse_nic("t1,mac=01:ca:15:00:00:07").is_err());
    }

    #[test]
    fn the_cards_of_a_machine_are_eight_at_most_and_all_different() {
        let first = ("tap0", [0x02, 0, 0, 0, 0, 1]);
        let nic = |n: u8| Nic { tap: format!("t{n}"), mac: [0x02, 0, 0, 0, 1, n], model: None };
        assert_eq!(nics_refused(first, &[], false), None);
        assert!(nics_refused(first, &[nic(1)], false).unwrap().contains("--virtio-bus pci"));
        let seven: Vec<Nic> = (1..=7).map(nic).collect();
        assert_eq!(nics_refused(first, &seven, true), None);
        let eight: Vec<Nic> = (1..=8).map(nic).collect();
        assert!(nics_refused(first, &eight, true).unwrap().contains("8 network cards at most, and 9 were given"));
        assert!(nics_refused(first, &[nic(1), nic(1)], true).unwrap().contains("same tap"));
        let twin = Nic { tap: "other".into(), ..nic(1) };
        assert!(nics_refused(first, &[nic(1), twin], true).unwrap().contains("same address"));
        // Nor the first card's tap or address.
        assert!(nics_refused(first, &[Nic { tap: "tap0".into(), ..nic(1) }], true).unwrap().contains("same tap"));
        assert!(nics_refused(first, &[Nic { mac: first.1, ..nic(1) }], true).unwrap().contains("same address"));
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
    fn the_supervisor_restarts_only_on_the_reset_status() {
        let long = Duration::from_secs(600);
        assert_eq!(after_worker(Some(RESET_EXIT_CODE), None, 3, long), AfterWorker::Restart(0));
        assert_eq!(after_worker(Some(RESET_EXIT_CODE), None, 0, Duration::from_secs(1)), AfterWorker::Restart(1));
        assert_eq!(
            after_worker(Some(RESET_EXIT_CODE), None, RESET_STREAK_MAX - 1, Duration::from_secs(1)),
            AfterWorker::BootLoop
        );
        assert_eq!(after_worker(Some(0), None, 0, long), AfterWorker::Exit(0));
        assert_eq!(after_worker(Some(1), None, 0, long), AfterWorker::Exit(1));
        assert_eq!(after_worker(None, Some(libc::SIGTERM), 0, long), AfterWorker::Signal(libc::SIGTERM));
    }

    #[test]
    fn a_boot_loop_is_stopped() {
        assert_eq!(next_reset_streak(RESET_STREAK_MAX - 1, Duration::from_secs(1)), None);
    }
}
