//! Saving a running virtual machine and bringing it back.
//!
//! A saved machine is one file: what the processors, the interrupt
//! controllers, the clock and every device held at the moment it was
//! stopped, and the memory. Brought back, the guest goes on from that
//! moment and cannot tell, except that the time on the wall has moved.
//!
//! The order of things when saving:
//!
//! 1. every vCPU is stopped outside the guest, with nothing half done
//!    (see `kvm::vcpu::Halt`);
//! 2. the devices' workers finish what they have in hand and take nothing
//!    new ([`freeze`]);
//! 3. state is read: vCPUs, then the machine's own (clock, interrupt
//!    controllers, timer), then the devices, then memory.
//!
//! What cannot be saved yet: the emulated NVMe disk and e1000 card, and a
//! guest running virtual machines of its own. Saving refuses those.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{bail, ensure, Context, Result};
use kvm_bindings::{kvm_irqchip, kvm_msr_entry, Msrs, KVM_IRQCHIP_IOAPIC, KVM_IRQCHIP_PIC_MASTER, KVM_IRQCHIP_PIC_SLAVE};
use kvm_ioctls::{VcpuFd, VmFd};
use serde_json::{json, Value};

use crate::kvm::memory::GuestMemory;

const MAGIC: &[u8; 16] = b"CAIMANOS-SAVED\n\0";
/// Changes whenever a saved machine of one version could not be brought
/// back by another.
pub const FORMAT: u64 = 1;
/// A machine whose drivers took something a monitor of before did not
/// offer is saved as this, so that such a monitor refuses the file. See
/// `moving::FORMAT_NEWER`.
pub const FORMAT_NEWER: u64 = 2;
const PAGE: usize = 4096;
/// Pages written together at most, so that no single read needs more.
const RUN_MAX: usize = 256;
const END: u64 = u64::MAX;
const MSR_IA32_TSC_DEADLINE: u32 = 0x6e0;

// -- Stopping the devices' workers ------------------------------------------

static FROZEN: AtomicBool = AtomicBool::new(false);
/// How long the machine being restored was away, in nanoseconds: set when
/// its file has been read, and added to every clock it has.
static AWAY_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const MSR_IA32_TSC: u32 = 0x10;

fn wall_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// The time between a machine being saved (`saved_at_ns`, by the clock on
/// the wall of whoever saved it) and now. Nothing for a file that does
/// not say, or that claims to come from the future.
fn time_away(saved_at_ns: Option<u64>, now_ns: u64) -> u64 {
    saved_at_ns.map_or(0, |then| now_ns.saturating_sub(then))
}

/// What a counter running at `khz` counts in `ns` nanoseconds.
fn ticks_in(ns: u64, khz: u64) -> u64 {
    (ns as u128 * khz as u128 / 1_000_000) as u64
}
static GATES: Mutex<Vec<Arc<Mutex<()>>>> = Mutex::new(Vec::new());

/// A device worker asks for one of these once, and holds it locked around
/// each piece of work that must not be cut in two (a disk request from
/// taking it to answering it; a batch of frames).
pub fn gate() -> Arc<Mutex<()>> {
    let gate = Arc::new(Mutex::new(()));
    GATES.lock().unwrap().push(Arc::clone(&gate));
    gate
}

/// Asked with the gate held: whether to leave the work alone for now.
pub fn frozen() -> bool {
    FROZEN.load(Ordering::SeqCst)
}

/// From here on no worker starts anything; returns once those that were
/// in the middle of something have finished it.
pub fn freeze() {
    FROZEN.store(true, Ordering::SeqCst);
    for gate in GATES.lock().unwrap().iter() {
        drop(gate.lock().unwrap());
    }
}

pub fn thaw() {
    FROZEN.store(false, Ordering::SeqCst);
}

// -- Plain structures as bytes ----------------------------------------------

/// The KVM structures are plain data, the same on the machine that saves
/// and the one that restores (same architecture, same bindings); they are
/// kept as their bytes, in hexadecimal.
fn hex_of<T>(value: &T) -> Value {
    // SAFETY: `T` is a plain C structure from the KVM bindings; any of its
    // bytes may be read.
    let bytes = unsafe { std::slice::from_raw_parts(value as *const T as *const u8, std::mem::size_of::<T>()) };
    Value::String(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn from_hex<T: Default>(value: &Value, what: &str) -> Result<T> {
    let text = value.as_str().with_context(|| format!("the saved machine has no {what}"))?;
    ensure!(text.len() == std::mem::size_of::<T>() * 2, "{what} was saved by a different version: {} bytes, expected {}", text.len() / 2, std::mem::size_of::<T>());
    let mut out = T::default();
    // SAFETY: as above; every byte of `T` is overwritten with bytes that
    // came from a `T`.
    let bytes = unsafe { std::slice::from_raw_parts_mut(&mut out as *mut T as *mut u8, std::mem::size_of::<T>()) };
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).with_context(|| format!("{what} is damaged"))?;
    }
    Ok(out)
}

// -- A vCPU -----------------------------------------------------------------

/// Model-specific registers, read or written as many at a time as KVM
/// takes. One it refuses is left out and the rest go on.
fn read_msrs(fd: &VcpuFd, indices: &[u32]) -> Vec<(u32, u64)> {
    let mut got = Vec::new();
    let mut rest = indices;
    while !rest.is_empty() {
        let entries: Vec<kvm_msr_entry> = rest.iter().map(|index| kvm_msr_entry { index: *index, ..Default::default() }).collect();
        let Ok(mut msrs) = Msrs::from_entries(&entries) else { break };
        let read = fd.get_msrs(&mut msrs).unwrap_or(0);
        got.extend(msrs.as_slice()[..read].iter().map(|e| (e.index, e.data)));
        // The one after the last read is the one KVM would not give.
        rest = &rest[(read + 1).min(rest.len())..];
    }
    got
}

fn write_msrs(fd: &VcpuFd, values: &[(u32, u64)]) -> usize {
    let mut refused = 0;
    let mut rest = values;
    while !rest.is_empty() {
        let entries: Vec<kvm_msr_entry> = rest.iter().map(|(index, data)| kvm_msr_entry { index: *index, data: *data, ..Default::default() }).collect();
        let Ok(msrs) = Msrs::from_entries(&entries) else { break };
        let written = fd.set_msrs(&msrs).unwrap_or(0);
        if written < rest.len() {
            refused += 1;
        }
        rest = &rest[(written + 1).min(rest.len())..];
    }
    refused
}

/// Everything KVM holds for one vCPU. Called with the vCPU outside the
/// guest and nothing of an exit left to finish.
pub fn save_vcpu(fd: &VcpuFd, msr_indices: &[u32]) -> Result<Value> {
    let ctx = |what: &'static str| move |e: kvm_ioctls::Error| anyhow::anyhow!("reading the vCPU's {what}: {e}");
    let msrs: Vec<Value> = read_msrs(fd, msr_indices).into_iter().map(|(index, data)| json!([index, format!("{data:x}")])).collect();
    Ok(json!({
        "regs": hex_of(&fd.get_regs().map_err(ctx("registers"))?),
        "sregs": hex_of(&fd.get_sregs().map_err(ctx("system registers"))?),
        "xsave": hex_of(&fd.get_xsave().map_err(ctx("extended state"))?),
        "xcrs": hex_of(&fd.get_xcrs().map_err(ctx("extended control registers"))?),
        "lapic": hex_of(&fd.get_lapic().map_err(ctx("interrupt controller"))?),
        "mp_state": hex_of(&fd.get_mp_state().map_err(ctx("run state"))?),
        "events": hex_of(&fd.get_vcpu_events().map_err(ctx("pending events"))?),
        "debugregs": hex_of(&fd.get_debug_regs().map_err(ctx("debug registers"))?),
        "tsc_khz": fd.get_tsc_khz().unwrap_or(0),
        "msrs": msrs,
    }))
}

/// Put a saved vCPU back. The vCPU exists, with its CPUID set, and has
/// not run.
pub fn restore_vcpu(fd: &VcpuFd, saved: &Value) -> Result<()> {
    let ctx = |what: &'static str| move |e: kvm_ioctls::Error| anyhow::anyhow!("restoring the vCPU's {what}: {e}");
    // The clock's rate first: the counter restored below is counted in it.
    if let Some(khz) = saved["tsc_khz"].as_u64().filter(|k| *k != 0) {
        if fd.get_tsc_khz().ok() != Some(khz as u32) {
            fd.set_tsc_khz(khz as u32).map_err(ctx("clock rate (this host's processor runs at a different one and cannot imitate it)"))?;
        }
    }
    fd.set_xsave(&from_hex(&saved["xsave"], "extended state")?).map_err(ctx("extended state"))?;
    fd.set_xcrs(&from_hex(&saved["xcrs"], "extended control registers")?).map_err(ctx("extended control registers"))?;
    fd.set_sregs(&from_hex(&saved["sregs"], "system registers")?).map_err(ctx("system registers"))?;
    let msrs: Vec<(u32, u64)> = saved["msrs"]
        .as_array()
        .context("the saved machine has no model-specific registers")?
        .iter()
        .filter_map(|pair| Some((pair[0].as_u64()? as u32, u64::from_str_radix(pair[1].as_str()?, 16).ok()?)))
        .collect();
    // The processor's counter moves on by the time the machine was away,
    // like its clock (see `restore_machine`): a guest that tells the time
    // by one or by the other comes back to the right time.
    let away = AWAY_NS.load(Ordering::SeqCst);
    let khz = saved["tsc_khz"].as_u64().unwrap_or(0);
    let msrs: Vec<(u32, u64)> = msrs.into_iter().map(|(index, data)| if index == MSR_IA32_TSC { (index, data.wrapping_add(ticks_in(away, khz))) } else { (index, data) }).collect();
    let refused = write_msrs(fd, &msrs);
    tracing::debug!("vCPU: {} model-specific registers restored, {refused} refused by KVM", msrs.len() - refused);
    fd.set_vcpu_events(&from_hex(&saved["events"], "pending events")?).map_err(ctx("pending events"))?;
    fd.set_mp_state(from_hex(&saved["mp_state"], "run state")?).map_err(ctx("run state"))?;
    fd.set_lapic(&from_hex(&saved["lapic"], "interrupt controller")?).map_err(ctx("interrupt controller"))?;
    // The timer's deadline once more, now that the interrupt controller
    // is back: written before, while the controller was not yet in
    // deadline mode, KVM ignored it, and a guest left with no timer
    // interrupt to come never wakes from idle.
    if let Some(deadline) = msrs.iter().find(|(index, _)| *index == MSR_IA32_TSC_DEADLINE) {
        write_msrs(fd, &[*deadline]);
    }
    fd.set_debug_regs(&from_hex(&saved["debugregs"], "debug registers")?).map_err(ctx("debug registers"))?;
    fd.set_regs(&from_hex(&saved["regs"], "registers")?).map_err(ctx("registers"))?;
    Ok(())
}

// -- The machine ------------------------------------------------------------

const CHIPS: [(&str, u32); 3] = [("pic_master", KVM_IRQCHIP_PIC_MASTER), ("pic_slave", KVM_IRQCHIP_PIC_SLAVE), ("ioapic", KVM_IRQCHIP_IOAPIC)];

/// What KVM holds for the machine as a whole: its clock, its interrupt
/// controllers and its timer.
pub fn save_machine(vm: &VmFd) -> Result<Value> {
    let mut saved = serde_json::Map::new();
    let mut clock = vm.get_clock().map_err(|e| anyhow::anyhow!("reading the machine's clock: {e}"))?;
    // What KVM says about how it read the clock is of no use to whoever
    // restores. The time on the wall is: with it the guest's clocks can
    // make up the time the machine was away. KVM offers to do that itself
    // on some hosts and not on others (not on the lab's), so it is done
    // here, the same way everywhere.
    clock.flags = 0;
    saved.insert("clock".into(), hex_of(&clock));
    saved.insert("wall_ns".into(), json!(wall_ns()));
    saved.insert("pit".into(), hex_of(&vm.get_pit2().map_err(|e| anyhow::anyhow!("reading the timer: {e}"))?));
    for (name, id) in CHIPS {
        let mut chip = kvm_irqchip { chip_id: id, ..Default::default() };
        vm.get_irqchip(&mut chip).map_err(|e| anyhow::anyhow!("reading the interrupt controller {name}: {e}"))?;
        saved.insert(name.into(), hex_of(&chip));
    }
    Ok(Value::Object(saved))
}

/// The machine's clock and timer. Its interrupt controllers come after
/// the vCPUs: see `restore_interrupt_controllers`.
pub fn restore_machine(vm: &VmFd, saved: &Value) -> Result<()> {
    vm.set_pit2(&from_hex(&saved["pit"], "timer")?).map_err(|e| anyhow::anyhow!("restoring the timer: {e}"))?;
    // The guest's clock goes on from where it was plus the time away. It
    // takes the two hosts' clocks to agree, as it does for anything else
    // between nodes.
    let mut clock: kvm_bindings::kvm_clock_data = from_hex(&saved["clock"], "clock")?;
    clock.flags = 0;
    clock.clock += AWAY_NS.load(Ordering::SeqCst);
    vm.set_clock(&clock).map_err(|e| anyhow::anyhow!("restoring the machine's clock: {e}"))?;
    Ok(())
}

/// The vectors each saved vCPU holds: asked for, being served, or on
/// their way in when it was stopped.
fn vectors_held(vcpus: &[Value]) -> Result<[bool; 256]> {
    let mut held = [false; 256];
    for vcpu in vcpus {
        let lapic: kvm_bindings::kvm_lapic_state = from_hex(&vcpu["lapic"], "interrupt controller")?;
        // In service at 0x100, asked for at 0x200: 256 bits each, 32 to
        // every 16 bytes.
        for base in [0x100usize, 0x200] {
            for vector in 0..256usize {
                if lapic.regs[base + (vector / 32) * 16 + (vector % 32) / 8] as u8 & (1 << (vector % 8)) != 0 {
                    held[vector] = true;
                }
            }
        }
        let events: kvm_bindings::kvm_vcpu_events = from_hex(&vcpu["events"], "pending events")?;
        if events.interrupt.injected != 0 {
            held[events.interrupt.nr as usize] = true;
        }
    }
    Ok(held)
}

/// A line the controller holds as handed to a processor and not yet
/// finished, when no processor has it, would wait for ever: nothing more
/// comes down that line until a finish that nobody is going to give.
/// Such a line is let go; the device behind it, which still has something
/// to say, raises it again once the machine runs. Returns the lines let go.
fn let_go_of_lines_nobody_holds(ioapic: &mut kvm_bindings::kvm_ioapic_state, held: &[bool; 256]) -> Vec<usize> {
    const LEVEL: u64 = 1 << 15;
    const HANDED_OVER: u64 = 1 << 14;
    let mut let_go = Vec::new();
    for pin in 0..ioapic.redirtbl.len() {
        // SAFETY: every member of the union is the same 64 bits.
        let entry = unsafe { ioapic.redirtbl[pin].bits };
        if entry & LEVEL != 0 && entry & HANDED_OVER != 0 && !held[(entry & 0xff) as usize] {
            ioapic.redirtbl[pin].bits = entry & !HANDED_OVER;
            ioapic.irr &= !(1 << pin);
            let_go.push(pin);
        }
    }
    let_go
}

/// The interrupt controllers, once every vCPU has been made and given its
/// state. Before that KVM has no processor to hand a waiting interrupt
/// to: it marks the line as handed over all the same, and the line is
/// lost for good.
pub fn restore_interrupt_controllers(vm: &VmFd, saved: &Value, vcpus: &[Value]) -> Result<()> {
    let held = vectors_held(vcpus)?;
    for (name, id) in CHIPS {
        let mut chip: kvm_irqchip = from_hex(&saved[name], name)?;
        if id == KVM_IRQCHIP_IOAPIC {
            // SAFETY: this is the I/O APIC's state, as its `chip_id` says.
            let let_go = let_go_of_lines_nobody_holds(unsafe { &mut chip.chip.ioapic }, &held);
            if !let_go.is_empty() {
                tracing::info!("interrupt lines {let_go:?} were saved as handed to a processor that does not have them: let go, for their devices to raise again");
            }
        }
        vm.set_irqchip(&chip).map_err(|e| anyhow::anyhow!("restoring the interrupt controller {name}: {e}"))?;
    }
    Ok(())
}

// -- The file ---------------------------------------------------------------

/// Write a saved machine: `state` (everything but memory) and then the
/// memory, leaving out pages that are all zeros. Written under another
/// name and moved into place, so a file of this name is always whole.
pub fn write(path: &std::path::Path, state: &Value, mem: &GuestMemory) -> Result<u64> {
    let draft = path.with_extension("saving");
    let file = std::fs::File::create(&draft).with_context(|| format!("creating {}", draft.display()))?;
    let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
    let header = serde_json::to_vec(state)?;
    out.write_all(MAGIC)?;
    let format = crate::virtio::net::level_needed();
    out.write_all(&format.to_le_bytes())?;
    out.write_all(&(header.len() as u64).to_le_bytes())?;
    out.write_all(&header)?;

    let mut pages = 0u64;
    for (guest_addr, bytes) in mem.regions() {
        let mut at = 0;
        while at < bytes.len() {
            // A run of pages with something in them, starting here.
            let mut end = at;
            while end < bytes.len() && (end - at) / PAGE < RUN_MAX && bytes[end..end + PAGE].iter().any(|b| *b != 0) {
                end += PAGE;
            }
            if end > at {
                out.write_all(&(guest_addr + at as u64).to_le_bytes())?;
                out.write_all(&((end - at) as u64).to_le_bytes())?;
                out.write_all(&bytes[at..end])?;
                pages += ((end - at) / PAGE) as u64;
                at = end;
            } else {
                at += PAGE;
            }
        }
    }
    out.write_all(&END.to_le_bytes())?;
    let file = out.into_inner().map_err(|e| anyhow::anyhow!("writing {}: {}", draft.display(), e.error()))?;
    file.sync_all().context("writing the saved machine to disk")?;
    std::fs::rename(&draft, path).with_context(|| format!("moving the saved machine to {}", path.display()))?;
    Ok(pages)
}

/// Read a saved machine: its state is returned, its memory goes into `mem`
/// (which must be as it is at start: all zeros where nothing was loaded
/// is not assumed, every saved page is written; pages not saved are set
/// to zero).
pub fn read(path: &std::path::Path, mem: &GuestMemory) -> Result<Value> {
    let file = std::fs::File::open(path).with_context(|| format!("opening the saved machine {}", path.display()))?;
    let mut input = std::io::BufReader::with_capacity(1 << 20, file);
    let mut magic = [0u8; 16];
    input.read_exact(&mut magic).context("reading the saved machine")?;
    ensure!(&magic == MAGIC, "{} is not a saved machine", path.display());
    let mut word = [0u8; 8];
    input.read_exact(&mut word)?;
    let format = u64::from_le_bytes(word);
    ensure!((FORMAT..=crate::moving::FORMAT_LATEST).contains(&format), "{} was saved in format {format}; this version reads formats {FORMAT} to {}: it was saved under a newer caiman-vmm", path.display(), crate::moving::FORMAT_LATEST);
    input.read_exact(&mut word)?;
    let mut header = vec![0u8; u64::from_le_bytes(word) as usize];
    input.read_exact(&mut header).context("the saved machine is cut short")?;
    let state: Value = serde_json::from_slice(&header).context("the saved machine's state is damaged")?;

    // Whatever the start put in memory (firmware, tables) gives way to
    // what the machine had.
    mem.zero();
    let mut buf = vec![0u8; RUN_MAX * PAGE];
    loop {
        input.read_exact(&mut word).context("the saved machine's memory is cut short")?;
        let guest_addr = u64::from_le_bytes(word);
        if guest_addr == END {
            break;
        }
        input.read_exact(&mut word)?;
        let len = u64::from_le_bytes(word) as usize;
        if len == 0 || len > buf.len() || len % PAGE != 0 {
            bail!("the saved machine's memory is damaged (a run of {len} bytes)");
        }
        input.read_exact(&mut buf[..len]).context("the saved machine's memory is cut short")?;
        mem.write_slice(&buf[..len], guest_addr).with_context(|| format!("the saved machine has memory at {guest_addr:#x}, which this one has not"))?;
    }
    // Counted here, with the memory read: reading it is most of the time
    // a restore takes.
    note_time_away(&state);
    Ok(state)
}

/// Count how long the machine in `state` has been away, for its clocks
/// to be moved on by as much when they are restored.
pub fn note_time_away(state: &Value) {
    let away = time_away(state["machine"]["wall_ns"].as_u64(), wall_ns());
    AWAY_NS.store(away, Ordering::SeqCst);
    tracing::info!("the machine was away {} ms; its clocks are moved on by as much", away / 1_000_000);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_structure_survives_being_kept_as_text() {
        let regs = kvm_bindings::kvm_regs { rax: 0x1122_3344_5566_7788, rip: 0xffff_ffff_8100_0000, rflags: 2, ..Default::default() };
        let back: kvm_bindings::kvm_regs = from_hex(&hex_of(&regs), "registers").unwrap();
        assert_eq!((back.rax, back.rip, back.rflags), (regs.rax, regs.rip, regs.rflags));
        // A structure of another size is another version's: refused, not guessed at.
        let wrong = from_hex::<kvm_bindings::kvm_sregs>(&hex_of(&regs), "system registers").unwrap_err();
        assert!(wrong.to_string().contains("different version"), "{wrong}");
        assert!(from_hex::<kvm_bindings::kvm_regs>(&Value::Null, "registers").is_err());
    }

    #[test]
    fn memory_comes_back_as_it_was_and_empty_pages_take_no_room() {
        let dir = std::env::temp_dir().join(format!("caimanos-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("machine.saved");

        let mem = GuestMemory::alloc(64, false).unwrap();
        mem.write_slice(b"firmware would be here", 0x10_0000).unwrap();
        mem.write_slice(&[0xAB; 3 * PAGE], 0x20_0000).unwrap();
        mem.write_slice(b"last byte of a page", 0x30_0000 + PAGE as u64 - 19).unwrap();
        let state = json!({ "cpus": 2, "note": "anything" });
        let pages = write(&path, &state, &mem).unwrap();
        assert_eq!(pages, 5, "only the pages with something in them are written");
        assert!(std::fs::metadata(&path).unwrap().len() < 64 * 1024, "64 MiB of mostly nothing takes a few pages");
        assert!(!path.with_extension("saving").exists());

        // Brought back into a machine that already has other things in memory.
        let fresh = GuestMemory::alloc(64, false).unwrap();
        fresh.write_slice(b"left over from the start", 0x40_0000).unwrap();
        assert_eq!(read(&path, &fresh).unwrap(), state);
        assert_eq!(fresh.read_slice(0x10_0000, 22).unwrap(), b"firmware would be here");
        assert_eq!(fresh.read_slice(0x20_0000 + PAGE as u64, 8).unwrap(), [0xAB; 8]);
        assert_eq!(fresh.read_slice(0x30_0000 + PAGE as u64 - 19, 19).unwrap(), b"last byte of a page");
        assert_eq!(fresh.read_slice(0x40_0000, 24).unwrap(), [0u8; 24], "what the start left is gone");

        // A smaller machine cannot take it, and a file that is something else is refused.
        let small = GuestMemory::alloc(2, false).unwrap();
        assert!(read(&path, &small).unwrap_err().to_string().contains("which this one has not"));
        std::fs::write(&path, b"not a saved machine at all, just some text").unwrap();
        assert!(read(&path, &fresh).unwrap_err().to_string().contains("is not a saved machine"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_worker_in_the_middle_of_something_is_waited_for() {
        let gate = gate();
        let held = gate.lock().unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&done);
        let freezer = std::thread::spawn(move || {
            freeze();
            seen.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(frozen(), "nothing new is started from the moment of asking");
        assert!(!done.load(Ordering::SeqCst), "freezing returned with work still in hand");
        drop(held);
        freezer.join().unwrap();
        assert!(done.load(Ordering::SeqCst));
        thaw();
        assert!(!frozen());
    }

    #[test]
    fn a_line_handed_to_nobody_is_let_go_and_one_somebody_holds_is_kept() {
        let mut ioapic = kvm_bindings::kvm_ioapic_state::default();
        // Pin 10: level, handed over, vector 0x23. Pin 11: the same with 0x22.
        ioapic.redirtbl[10].bits = 0x23 | 1 << 15 | 1 << 14;
        ioapic.redirtbl[11].bits = 0x22 | 1 << 15 | 1 << 14;
        // Pin 4: edge, never "handed over" in this sense.
        ioapic.redirtbl[4].bits = 0x24;
        ioapic.irr = 1 << 10 | 1 << 11;

        let mut lapic = kvm_bindings::kvm_lapic_state::default();
        lapic.regs[0x100 + 16 + 0] = 1 << 2; // vector 0x22 in service
        let vcpu = json!({ "lapic": hex_of(&lapic), "events": hex_of(&kvm_bindings::kvm_vcpu_events::default()) });
        let held = vectors_held(&[vcpu]).unwrap();
        assert!(held[0x22] && !held[0x23]);

        assert_eq!(let_go_of_lines_nobody_holds(&mut ioapic, &held), vec![10]);
        assert_eq!(unsafe { ioapic.redirtbl[10].bits }, 0x23 | 1 << 15);
        assert_eq!(unsafe { ioapic.redirtbl[11].bits }, 0x22 | 1 << 15 | 1 << 14);
        assert_eq!(ioapic.irr, 1 << 11);

        // One on its way in when the vCPU was stopped counts as held.
        let mut events = kvm_bindings::kvm_vcpu_events::default();
        events.interrupt.injected = 1;
        events.interrupt.nr = 0x23;
        let held = vectors_held(&[json!({ "lapic": hex_of(&kvm_bindings::kvm_lapic_state::default()), "events": hex_of(&events) })]).unwrap();
        assert!(held[0x23]);
    }

    #[test]
    fn the_time_away_is_counted_and_never_backwards() {
        assert_eq!(time_away(Some(1_000), 61_000), 60_000);
        // A file with no time in it, or from a host whose clock is ahead.
        assert_eq!(time_away(None, 61_000), 0);
        assert_eq!(time_away(Some(99_000), 61_000), 0);
        // A minute at 2.4 GHz, and a year without overflowing.
        assert_eq!(ticks_in(60_000_000_000, 2_400_000), 144_000_000_000);
        assert_eq!(ticks_in(365 * 86_400 * 1_000_000_000, 3_000_000), 365 * 86_400 * 3_000_000_000);
    }
}
