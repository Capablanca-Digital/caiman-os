//! vmm/src/kvm/vcpu.rs -- vCPU thread with serial console (ttyS0)

use std::io::{Write, stdout};
use std::os::unix::io::AsRawFd;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::Result;
use kvm_bindings::{
    kvm_cpuid_entry2, kvm_regs, kvm_sregs, CpuId, Msrs,
    KVM_EXIT_HLT, KVM_EXIT_IO, KVM_EXIT_MMIO,
    KVM_EXIT_SHUTDOWN, KVM_EXIT_SYSTEM_EVENT,
};
use kvm_ioctls::{VcpuExit, VcpuFd, VmFd};
use vmm_sys_util::eventfd::EventFd;
use tracing::{debug, info, warn};

use crate::device::serial::{Serial, SERIAL_BASE};
use crate::device::pci::PciHostBridge;
use crate::device::platform::{Platform, VmEvent};
use crate::virtio::net::{NetState, VIRTIO_NET_MMIO_BASE, VIRTIO_NET_MMIO_SIZE};
use crate::virtio::blk::{BlkState, VIRTIO_BLK_MMIO_BASE, VIRTIO_BLK_MMIO_SIZE};
use super::{loader::KernelLoadResult, memory::GuestMemory, vm::Vm};

struct KvmRunPtr {
    pub ptr:  *mut kvm_bindings::kvm_run,
    size: usize,
}

impl KvmRunPtr {
    fn new(vcpu_fd: &VcpuFd, mmap_size: usize) -> Result<Self> {
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                mmap_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                vcpu_fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            anyhow::bail!("mmap kvm_run failed: {}", std::io::Error::last_os_error());
        }
        Ok(Self { ptr: ptr as *mut kvm_bindings::kvm_run, size: mmap_size })
    }
    fn io_port(&self) -> u16 { unsafe { (*self.ptr).__bindgen_anon_1.io.port } }
    fn io_direction(&self) -> u8 { unsafe { (*self.ptr).__bindgen_anon_1.io.direction } }
    fn io_size(&self) -> u8 { unsafe { (*self.ptr).__bindgen_anon_1.io.size } }
    fn io_count(&self) -> u32 { unsafe { (*self.ptr).__bindgen_anon_1.io.count } }
    pub fn io_data_offset(&self) -> u64 { unsafe { (*self.ptr).__bindgen_anon_1.io.data_offset } }
    fn io_data_u8(&self) -> u8 {
        let offset = self.io_data_offset() as usize;
        unsafe { *((self.ptr as *const u8).add(offset)) }
    }
}
impl Drop for KvmRunPtr {
    fn drop(&mut self) { unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.size); } }
}
unsafe impl Send for KvmRunPtr {}

/// Stopping every vCPU of a machine, outside the guest and with nothing
/// half done, and letting them go again.
///
/// A vCPU thread looks at this before each entry into the guest. Whoever
/// wants the machine stopped raises `want` and sends each thread a signal,
/// which takes it out of the guest if it is in; the signal is sent again
/// until every thread has parked, which covers the one that was between
/// looking and entering.
pub struct Halt {
    want: std::sync::atomic::AtomicBool,
    inner: Mutex<Parked>,
    changed: std::sync::Condvar,
    /// The vCPU threads, as numbers: a thread's handle is a pointer in
    /// some C libraries, and a pointer cannot be handed between threads.
    threads: Mutex<Vec<usize>>,
    msr_indices: Vec<u32>,
    cpus: usize,
}

struct Parked {
    count: usize,
    /// vCPUs asked to hand in their state and that have not yet.
    to_save: Vec<bool>,
    saved: Vec<Option<std::result::Result<serde_json::Value, String>>>,
}

/// The signal that takes a vCPU thread out of the guest. Its handler does
/// nothing; arriving is the whole point.
const KICK_SIGNAL: libc::c_int = libc::SIGUSR1;
extern "C" fn kicked(_: libc::c_int) {}

impl Halt {
    pub fn new(vm: &Vm, cpus: usize) -> Arc<Self> {
        // Without SA_RESTART, so that KVM_RUN comes back instead of going on.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = kicked as extern "C" fn(libc::c_int) as usize;
            libc::sigaction(KICK_SIGNAL, &action, std::ptr::null_mut());
        }
        let msr_indices = vm.kvm().get_msr_index_list().map(|list| list.as_slice().to_vec()).unwrap_or_default();
        Arc::new(Self {
            want: std::sync::atomic::AtomicBool::new(false),
            inner: Mutex::new(Parked { count: 0, to_save: vec![false; cpus], saved: vec![None; cpus] }),
            changed: std::sync::Condvar::new(),
            threads: Mutex::new(Vec::new()),
            msr_indices,
            cpus,
        })
    }

    pub fn is_stopped(&self) -> bool {
        self.want.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stop every vCPU. With `save`, each hands in its state, in order of
    /// vCPU. Stopping a machine already stopped is fine, and is how its
    /// state is asked for afterwards.
    pub fn stop(&self, save: bool) -> Result<Vec<serde_json::Value>> {
        use std::sync::atomic::Ordering::SeqCst;
        {
            let mut inner = self.inner.lock().unwrap();
            if save {
                inner.to_save.iter_mut().for_each(|wanted| *wanted = true);
                inner.saved.iter_mut().for_each(|slot| *slot = None);
            }
            self.want.store(true, SeqCst);
            self.changed.notify_all();
        }
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut inner = self.inner.lock().unwrap();
        while inner.count < self.cpus || inner.to_save.iter().any(|wanted| *wanted) {
            if std::time::Instant::now() > give_up {
                let parked = inner.count;
                drop(inner);
                self.go();
                anyhow::bail!("only {parked} of {} vCPUs stopped within 10 s; the machine was left running", self.cpus);
            }
            for thread in self.threads.lock().unwrap().iter() {
                unsafe { libc::pthread_kill(*thread as libc::pthread_t, KICK_SIGNAL) };
            }
            inner = self.changed.wait_timeout(inner, std::time::Duration::from_millis(2)).unwrap().0;
        }
        if !save {
            return Ok(Vec::new());
        }
        let handed_in: Vec<_> = inner.saved.iter_mut().map(Option::take).collect();
        drop(inner);
        handed_in
            .into_iter()
            .enumerate()
            .map(|(id, state)| state.ok_or_else(|| anyhow::anyhow!("vCPU {id} handed in nothing"))?.map_err(|e| anyhow::anyhow!("vCPU {id}: {e}")))
            .collect()
    }

    /// Before any vCPU has started: have them all wait, each where it
    /// would begin, until `go`.
    pub fn hold(&self) {
        self.want.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Let the vCPUs run again.
    pub fn go(&self) {
        let _inner = self.inner.lock().unwrap();
        self.want.store(false, std::sync::atomic::Ordering::SeqCst);
        self.changed.notify_all();
    }

    fn enlist(&self) {
        self.threads.lock().unwrap().push(unsafe { libc::pthread_self() } as usize);
    }

    /// Called by a vCPU thread that found `want` raised: wait here until
    /// let go, handing in the vCPU's state when asked.
    fn park(&self, id: u64, fd: &mut VcpuFd) {
        // An exit for a read from a device is only finished, the value put
        // in the guest's register, on the next entry. Enter and come
        // straight back, so that the registers saved are complete.
        fd.set_kvm_immediate_exit(1);
        let _ = fd.run();
        fd.set_kvm_immediate_exit(0);

        let mut inner = self.inner.lock().unwrap();
        inner.count += 1;
        self.changed.notify_all();
        while self.is_stopped() {
            if inner.to_save.get(id as usize).copied().unwrap_or(false) {
                let state = crate::snapshot::save_vcpu(fd, &self.msr_indices).map_err(|e| format!("{e:#}"));
                inner.saved[id as usize] = Some(state);
                inner.to_save[id as usize] = false;
                self.changed.notify_all();
            }
            inner = self.changed.wait(inner).unwrap();
        }
        inner.count -= 1;
        drop(inner);
        // Tell the guest it was stopped, so its watchdogs do not take the
        // gap for a processor that hung. Guests without a KVM clock have
        // nothing to tell, and that is the error ignored here.
        let _ = fd.kvmclock_ctrl();
    }
}

pub struct Vcpu { id: u64, fd: VcpuFd, run: KvmRunPtr, resumed: bool }

impl Vcpu {
    /// `saved`: the state of this vCPU in a saved machine, to go on from
    /// instead of starting at the kernel's or the firmware's entry.
    pub fn new(vm: &Vm, id: u64, ncpus: u8, nested_virt: bool, mem: &GuestMemory, kernel: &KernelLoadResult, saved: Option<&serde_json::Value>) -> Result<Self> {
        let fd = vm.vm_fd().create_vcpu(id)?;
        let mmap_size = vm.kvm().get_vcpu_mmap_size().context("KVM_GET_VCPU_MMAP_SIZE")?;
        let run = KvmRunPtr::new(&fd, mmap_size)?;
        configure_cpuid(vm, &fd, id, ncpus, nested_virt)?;
        configure_msrs(&fd)?;
        // Only the boot CPU starts at the kernel entry point. With the
        // in-kernel irqchip KVM keeps the others parked until the guest
        // sends them INIT/SIPI, which also resets their registers.
        match saved {
            Some(saved) => crate::snapshot::restore_vcpu(&fd, saved).map_err(|e| anyhow::anyhow!("vCPU {id}: {e:#}"))?,
            None if id == 0 => {
                configure_regs(&fd, kernel)?;
                configure_sregs(&fd, mem)?;
            }
            None => {}
        }
        Ok(Self { id, fd, run, resumed: saved.is_some() })
    }
    pub fn run(mut self, serial: Arc<Mutex<Serial>>, vnet: Arc<Mutex<NetState>>, vblk: Option<Arc<Mutex<BlkState>>>, blk_kick: Option<EventFd>, pci: Arc<Mutex<PciHostBridge>>, plat: Arc<Platform>, halt: Arc<Halt>) -> JoinHandle<()> {
        thread::Builder::new()
            .name(format!("vcpu-{}", self.id))
            .spawn(move || {
                halt.enlist();
                if self.resumed {
                    // The guest was away and its clock has moved on: tell it,
                    // so its watchdogs do not take the gap for a hang.
                    let _ = self.fd.kvmclock_ctrl();
                }
                run_loop(self.id, &mut self.fd, &self.run, serial, vnet, vblk, blk_kick, pci, Arc::clone(&plat), &halt);
                plat.notify(VmEvent::VcpuExit(self.id));
            })
            .expect("spawning vCPU thread")
    }

}
fn run_loop(id: u64, fd: &mut VcpuFd, run: &KvmRunPtr, serial: Arc<Mutex<Serial>>, vnet: Arc<Mutex<NetState>>, vblk: Option<Arc<Mutex<BlkState>>>, blk_kick: Option<EventFd>, pci: Arc<Mutex<PciHostBridge>>, plat: Arc<Platform>, halt: &Halt) {
    info!("vCPU {id} entering run loop");
    loop {
        if halt.is_stopped() {
            halt.park(id, fd);
        }
        match fd.run() {
            Ok(exit) => {
                match exit {
                    VcpuExit::IoIn(port, data)  => handle_io_in(id, port, data, &serial, &pci, &plat),
                    VcpuExit::IoOut(port, data) => handle_io_out(id, port, data, &serial, &pci, &plat),
                    VcpuExit::MmioRead(addr, data) => handle_mmio_read(id, addr, data, &vnet, &vblk, &pci),
                    VcpuExit::MmioWrite(addr, data) => handle_mmio_write(id, addr, data, &serial, &vnet, &vblk, &blk_kick, &pci),
                    VcpuExit::Hlt => { debug!("vCPU {id}: HLT"); std::thread::sleep(std::time::Duration::from_micros(100)); }
                    VcpuExit::Shutdown => { info!("vCPU {id}: SHUTDOWN"); break; }
                    VcpuExit::SystemEvent(ev, _) => { info!("vCPU {id}: system event {ev:#x}"); break; }
                    _ => { debug!("vCPU {id}: unhandled exit {:?}", exit); }
                }
            }
            // EAGAIN: a parked secondary vCPU was just woken by INIT/SIPI.
            // KVM returns it once and expects KVM_RUN to be called again.
            Err(e) if e.errno() == libc::EINTR || e.errno() == libc::EAGAIN => continue,
            Err(e) => { warn!("vCPU {id}: KVM_RUN error: {e}"); break; }
        }
    }
    serial.lock().unwrap().flush();
    info!("vCPU {id} exited run loop");
}

const KVM_IO_OUT: u8 = 1;

fn handle_io_out(id: u64, port: u16, data: &[u8], serial: &Arc<Mutex<Serial>>, pci: &Arc<Mutex<PciHostBridge>>, plat: &Platform) {
    // Platform first: it owns byte access to 0xCF9, inside the PCI range below.
    if plat.io_write(port, data) {
        return;
    }
    if (0xCF8..=0xCFF).contains(&port) {
        pci.lock().unwrap().write_port(port, data);
        return;
    }
    if port >= SERIAL_BASE && port < SERIAL_BASE + 8 {
        serial.lock().unwrap().write_port(port, data[0]);
        return;
    }
    if pci.lock().unwrap().io_write(port, data) {
        return;
    }
    debug!("vCPU {id}: unhandled IO OUT port={port:#x}");
}

fn handle_io_in(id: u64, port: u16, data: &mut [u8], serial: &Arc<Mutex<Serial>>, pci: &Arc<Mutex<PciHostBridge>>, plat: &Platform) {
    if plat.io_read(port, data) {
        return;
    }
    if (0xCF8..=0xCFF).contains(&port) {
        pci.lock().unwrap().read_port(port, data);
        return;
    }
    if port >= SERIAL_BASE && port < SERIAL_BASE + 8 {
        let val = serial.lock().unwrap().read_port(port);
        for b in data.iter_mut() { *b = val; }
        return;
    }
    if pci.lock().unwrap().io_read(port, data) {
        return;
    }
    debug!("vCPU {id}: unhandled IO IN port={port:#x}");
    // Nothing decodes this port: the bus floats high, as on real hardware.
    // (Leaving the buffer untouched would hand the guest stale bytes.)
    data.fill(0xFF);
}

#[allow(dead_code)]
fn handle_io(id: u64, run: &KvmRunPtr, serial: &Arc<Mutex<Serial>>) {
    let port = run.io_port();
    let direction = run.io_direction();
    let size = run.io_size();
    debug!("vCPU {id}: unhandled IO port={port:#x} dir={direction} size={size}");
}

fn handle_mmio_read(id: u64, addr: u64, data: &mut [u8], vnet: &Arc<Mutex<NetState>>, vblk: &Option<Arc<Mutex<BlkState>>>, pci: &Arc<Mutex<PciHostBridge>>) {
    // PCI BARs first: they live wherever the guest placed them.
    if pci.lock().unwrap().mmio_read(addr, data) {
        return;
    }
    if addr >= VIRTIO_BLK_MMIO_BASE && addr < VIRTIO_BLK_MMIO_BASE + VIRTIO_BLK_MMIO_SIZE {
        tracing::trace!("BLK MMIO READ addr={:#x} offset={:#x}", addr, addr - VIRTIO_BLK_MMIO_BASE);
        if let Some(blk) = vblk.as_ref() {
            let val = blk.lock().unwrap().mmio_read(addr - VIRTIO_BLK_MMIO_BASE);
            let bytes = val.to_le_bytes();
            let n = data.len().min(4);
            data[..n].copy_from_slice(&bytes[..n]);
            return;
        }
    }
    if addr >= VIRTIO_NET_MMIO_BASE && addr < VIRTIO_NET_MMIO_BASE + VIRTIO_NET_MMIO_SIZE {
        let val = vnet.lock().unwrap().mmio_read(addr - VIRTIO_NET_MMIO_BASE);
        let bytes = val.to_le_bytes();
        let n = data.len().min(4);
        data[..n].copy_from_slice(&bytes[..n]);
        return;
    }
    debug!("vCPU {id}: MMIO read {addr:#x} len={}", data.len());
    data.fill(0);
}

fn handle_mmio_write(id: u64, addr: u64, data: &[u8], serial: &Arc<Mutex<Serial>>, vnet: &Arc<Mutex<NetState>>, vblk: &Option<Arc<Mutex<BlkState>>>, blk_kick: &Option<EventFd>, pci: &Arc<Mutex<PciHostBridge>>) {
    if pci.lock().unwrap().mmio_write(addr, data) {
        return;
    }
    let val32 = if data.len() >= 4 { u32::from_le_bytes([data[0], data[1], data[2], data[3]]) }
                else if !data.is_empty() { data[0] as u32 } else { 0 };
    if addr >= 0x09000000 && addr < 0x09001000 && !data.is_empty() {
        serial.lock().unwrap().write_port(SERIAL_BASE, data[0]);
        return;
    }
    if addr >= VIRTIO_BLK_MMIO_BASE && addr < VIRTIO_BLK_MMIO_BASE + VIRTIO_BLK_MMIO_SIZE {
        if let Some(blk) = vblk.as_ref() { if let Some(kick) = blk_kick.as_ref() { blk.lock().unwrap().mmio_write(addr - VIRTIO_BLK_MMIO_BASE, val32, kick); } else { blk.lock().unwrap().mmio_write(addr - VIRTIO_BLK_MMIO_BASE, val32, &EventFd::new(0).unwrap()); } return; }
    }
    if addr >= VIRTIO_NET_MMIO_BASE && addr < VIRTIO_NET_MMIO_BASE + VIRTIO_NET_MMIO_SIZE {
        vnet.lock().unwrap().mmio_write(addr - VIRTIO_NET_MMIO_BASE, val32);
        return;
    }
    debug!("vCPU {id}: MMIO write {addr:#x} val={val32:#x}");
}

/// What KVM offers a guest for being told that a page of its memory is
/// not there yet (the host has it in swap, or has not given it yet), so
/// that it runs something else meanwhile: KVM_FEATURE_ASYNC_PF (bit 4),
/// its delivery as an exit to a hypervisor in the guest (bit 10) and as
/// an interrupt (bit 14).
///
/// Not offered. A Linux guest that takes it stops with "Host injected
/// async #PF in kernel mode" if the notice reaches it while it runs its
/// kernel, and a node did just that under a host that was swapping, with
/// virtual machines of its own inside. Without it the processor that
/// touched the page waits for it, which is all a guest loses.
const ASYNC_PAGE_FAULTS: u32 = 1 << 4 | 1 << 10 | 1 << 14;

/// The features of KVM a guest is told of, out of those KVM has.
fn offered_to_the_guest(kvm_has: u32) -> u32 {
    kvm_has & !ASYNC_PAGE_FAULTS
}

fn configure_cpuid(vm: &Vm, fd: &VcpuFd, id: u64, ncpus: u8, nested_virt: bool) -> Result<()> {
    let mut cpuid = vm.kvm().get_supported_cpuid(kvm_bindings::KVM_MAX_CPUID_ENTRIES)?;
    set_topology(&mut cpuid, id as u32, ncpus as u32)?;
    if !nested_virt {
        hide_nested_virt(&mut cpuid);
    }
    for entry in cpuid.as_mut_slice() {
        match entry.function {
            1 => { entry.ecx |= 1 << 31; }
            0x4000_0000 => {
                entry.eax = 0x4000_0001;
                entry.ebx = 0x4b4d_564b;
                entry.ecx = 0x564b_4d56;
                entry.edx = 0x0000_004d; // "KVMKVMKVM\0\0\0": the last 4 bytes are "M\0\0\0"
            }
            0x4000_0001 => entry.eax = offered_to_the_guest(entry.eax),
            _ => {}
        }
    }
    fd.set_cpuid2(&cpuid)?;
    Ok(())
}

/// Stop advertising hardware virtualization to the guest. KVM offers it
/// whenever the host module has nesting enabled; a guest that sees the bit
/// may load its own hypervisor on top of ours.
fn hide_nested_virt(cpuid: &mut CpuId) {
    for entry in cpuid.as_mut_slice() {
        match entry.function {
            0x1 => entry.ecx &= !(1 << 5),          // VMX (Intel)
            0x8000_0001 => entry.ecx &= !(1 << 2),  // SVM (AMD)
            0x8000_000A => {                         // SVM revision and features
                entry.eax = 0;
                entry.ebx = 0;
                entry.ecx = 0;
                entry.edx = 0;
            }
            _ => {}
        }
    }
}

/// Give this vCPU its own identity in CPUID and describe a flat topology: one
/// package, `ncpus` cores, one thread per core.
///
/// KVM_GET_SUPPORTED_CPUID hands back the host's values for these leaves
/// (or zeroes, depending on the host kernel), i.e. the APIC ID and SMT layout
/// of whatever host thread ran the ioctl. That contradicts the MADT, where
/// vCPU n has APIC ID n.
fn set_topology(cpuid: &mut CpuId, apic_id: u32, ncpus: u32) -> Result<()> {
    let ncpus = ncpus.max(1);
    let core_bits = 32 - (ncpus - 1).leading_zeros(); // ceil(log2(ncpus))
    let max_ids = 1u32 << core_bits;                  // APIC IDs in the package
    // Caches up to L2 belong to one vCPU, L3 and above to the whole package.
    let cache_sharing = |eax: u32| if (eax >> 5) & 0x7 >= 3 { max_ids - 1 } else { 0 };

    let max_basic_leaf = cpuid.as_slice().iter().find(|e| e.function == 0).map_or(0, |e| e.eax);

    // Leaves 0xB / 0x1F are rebuilt below; 0x1F is dropped (guests fall back to 0xB).
    cpuid.retain(|e| e.function != 0xB && e.function != 0x1F);

    for e in cpuid.as_mut_slice() {
        match e.function {
            0x1 => {
                // EBX[31:24] initial APIC ID, EBX[23:16] logical CPUs per package.
                e.ebx = (e.ebx & 0x0000_FFFF) | (apic_id << 24) | (max_ids.min(255) << 16);
                if ncpus > 1 {
                    e.edx |= 1 << 28; // HTT: EBX[23:16] is meaningful
                }
            }
            // Intel cache parameters: EAX[25:14] CPUs sharing the cache - 1,
            // EAX[31:26] cores per package - 1.
            0x4 if e.eax & 0x1F != 0 => {
                e.eax = (e.eax & 0x0000_3FFF) | (cache_sharing(e.eax) << 14) | ((max_ids - 1).min(63) << 26);
            }
            // AMD: ECX[7:0] cores - 1, ECX[15:12] APIC ID bits used for the core number.
            0x8000_0008 => {
                e.ecx = (e.ecx & !0x0000_F0FF) | (core_bits << 12) | ((ncpus - 1) & 0xFF);
            }
            // AMD cache topology: same sharing field as leaf 4.
            0x8000_001D if e.eax & 0x1F != 0 => {
                e.eax = (e.eax & !(0xFFF << 14)) | (cache_sharing(e.eax) << 14);
            }
            // AMD: EAX extended APIC ID, EBX[7:0] core ID, EBX[15:8] threads per
            // core - 1, ECX[7:0] node ID, ECX[10:8] nodes per package - 1.
            0x8000_001E => {
                e.eax = apic_id;
                e.ebx = (e.ebx & !0x0000_FFFF) | (apic_id & 0xFF);
                e.ecx &= !0x0000_07FF;
            }
            _ => {}
        }
    }

    // Extended topology: level 0 is the thread (1 per core), level 1 the
    // core (`ncpus` per package), level 2 terminates the list.
    let levels = [(0u32, 1u32, 0x0100u32), (core_bits, ncpus, 0x0201), (0, 0, 0x0002)];
    if max_basic_leaf >= 0xB && cpuid.as_slice().len() + levels.len() > kvm_bindings::KVM_MAX_CPUID_ENTRIES {
        // All three subleaves or none: a partial leaf would be worse than no leaf.
        warn!("CPUID table full, leaving out the extended topology leaf (0xB)");
    } else if max_basic_leaf >= 0xB {
        for (index, (shift, count, ecx)) in levels.into_iter().enumerate() {
            cpuid.push(kvm_cpuid_entry2 {
                function: 0xB,
                index: index as u32,
                flags: kvm_bindings::KVM_CPUID_FLAG_SIGNIFCANT_INDEX,
                eax: shift,
                ebx: count,
                ecx,
                edx: apic_id,
                ..Default::default()
            }).map_err(|e| anyhow::anyhow!("adding CPUID leaf 0xB: {e:?}"))?;
        }
    }
    Ok(())
}

fn configure_msrs(fd: &VcpuFd) -> Result<()> {
    let msrs = Msrs::from_entries(&[
        kvm_bindings::kvm_msr_entry { index: 0x174, data: 0, ..Default::default() },
        kvm_bindings::kvm_msr_entry { index: 0x175, data: 0, ..Default::default() },
        kvm_bindings::kvm_msr_entry { index: 0x176, data: 0, ..Default::default() },
    ])?;
    fd.set_msrs(&msrs)?;
    Ok(())
}

fn configure_regs(fd: &VcpuFd, kernel: &KernelLoadResult) -> Result<()> {
    let mut regs = kvm_regs::default();
    regs.rflags = 0x0000_0000_0000_0002;
    regs.rip    = kernel.kernel_load.offset;
    // Linux wants its boot_params in ESI with EBX zero; PVH wants its start
    // info in EBX. The rest of the entry state is the same for both.
    if kernel.pvh {
        regs.rbx = kernel.boot_params_addr;
    } else {
        regs.rsi = kernel.boot_params_addr;
    }
    regs.rsp    = 0x0008_0000;
    fd.set_regs(&regs)?;
    Ok(())
}

fn configure_sregs(fd: &VcpuFd, _mem: &GuestMemory) -> Result<()> {
    let mut sregs = fd.get_sregs()?;
    let code_seg = kvm_bindings::kvm_segment {
        base: 0, limit: 0xffff_ffff, selector: 0x08,
        type_: 0xb, present: 1, dpl: 0, db: 1, s: 1, l: 0, g: 1, avl: 0,
        ..Default::default()
    };
    let data_seg = kvm_bindings::kvm_segment {
        base: 0, limit: 0xffff_ffff, selector: 0x10,
        type_: 0x3, present: 1, dpl: 0, db: 1, s: 1, l: 0, g: 1, avl: 0,
        ..Default::default()
    };
    sregs.cs = code_seg;
    sregs.ds = data_seg;
    sregs.es = data_seg;
    sregs.fs = data_seg;
    sregs.gs = data_seg;
    sregs.ss = data_seg;
    sregs.gdt.base  = 0x5000;
    sregs.gdt.limit = 4 * 8 - 1;
    sregs.cr0  = 0x0000_0011;
    sregs.cr4  = 0;
    sregs.efer = 0;
    fd.set_sregs(&sregs)?;
    Ok(())
}

trait Context<T> { fn context(self, msg: &str) -> Result<T>; }
impl<T> Context<T> for std::result::Result<T, kvm_ioctls::Error> {
    fn context(self, msg: &str) -> Result<T> { self.map_err(|e| anyhow::anyhow!("{msg}: {e}")) }
}
impl<T> Context<T> for std::result::Result<T, std::io::Error> {
    fn context(self, msg: &str) -> Result<T> { self.map_err(|e| anyhow::anyhow!("{msg}: {e}")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(function: u32, index: u32, eax: u32, ebx: u32, ecx: u32, edx: u32) -> kvm_cpuid_entry2 {
        kvm_cpuid_entry2 { function, index, eax, ebx, ecx, edx, ..Default::default() }
    }

    #[test]
    fn a_guest_is_not_offered_notices_of_pages_that_are_not_there() {
        // What KVM of a 6.8 host offers, more or less: clock, async PF and
        // its two deliveries, steal time, PV EOI, PV unhalt, PV TLB flush.
        let kvm_has = 1 << 0 | 1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 9 | 1 << 10 | 1 << 14;
        let offered = offered_to_the_guest(kvm_has);
        assert_eq!(offered & (1 << 4 | 1 << 10 | 1 << 14), 0);
        assert_eq!(offered, kvm_has & !(1 << 4 | 1 << 10 | 1 << 14), "and nothing else is taken away");
    }

    // Roughly what an AMD Zen 2 host reports through KVM (host kernel 6.1).
    fn host_like() -> CpuId {
        CpuId::from_entries(&[
            entry(0x0, 0, 0x10, 0, 0, 0),
            entry(0x1, 0, 0x0087_0F10, 0x050C_0800, 0, 1 << 28),
            entry(0xB, 0, 1, 2, 0x0100, 5),
            entry(0xB, 1, 4, 12, 0x0201, 5),
            entry(0xB, 2, 0, 0, 0x0002, 5),
            entry(0x8000_0008, 0, 0x3030, 0, 0x0000_400B, 0),
            entry(0x8000_001D, 0, 0x0000_4121, 0, 0, 0), // L1d shared by 2 threads
            entry(0x8000_001D, 3, 0x0002_C163, 0, 0, 0), // L3 shared by 12 threads
            entry(0x8000_001E, 0, 5, 0x0102, 0, 0),
        ]).unwrap()
    }

    fn leaf(c: &CpuId, function: u32, index: u32) -> kvm_cpuid_entry2 {
        *c.as_slice().iter().find(|e| e.function == function && e.index == index).unwrap()
    }

    #[test]
    fn each_vcpu_gets_its_own_apic_id() {
        for id in 0..4u32 {
            let mut c = host_like();
            set_topology(&mut c, id, 4).unwrap();
            assert_eq!(leaf(&c, 0x1, 0).ebx >> 24, id);
            assert_eq!((leaf(&c, 0x1, 0).ebx >> 16) & 0xFF, 4);
            assert_eq!(leaf(&c, 0x1, 0).ebx & 0xFFFF, 0x0800); // CLFLUSH/brand untouched
            assert_eq!(leaf(&c, 0xB, 0).edx, id);
            assert_eq!(leaf(&c, 0xB, 1).edx, id);
            assert_eq!(leaf(&c, 0x8000_001E, 0).eax, id);
            assert_eq!(leaf(&c, 0x8000_001E, 0).ebx & 0xFFFF, id); // core id, 1 thread per core
        }
    }

    #[test]
    fn nested_virtualization_is_hidden_and_nothing_else() {
        let mut c = CpuId::from_entries(&[
            entry(0x1, 0, 0, 0, 0xFFFF_FFFF, 0xFFFF_FFFF),
            entry(0x8000_0001, 0, 0, 0, 0xFFFF_FFFF, 0xFFFF_FFFF),
            entry(0x8000_000A, 0, 1, 8, 0, 0x1234),
        ]).unwrap();
        hide_nested_virt(&mut c);
        assert_eq!(leaf(&c, 0x1, 0).ecx, !(1 << 5));
        assert_eq!(leaf(&c, 0x1, 0).edx, 0xFFFF_FFFF);
        assert_eq!(leaf(&c, 0x8000_0001, 0).ecx, !(1 << 2));
        let svm = leaf(&c, 0x8000_000A, 0);
        assert_eq!((svm.eax, svm.ebx, svm.ecx, svm.edx), (0, 0, 0, 0));
    }

    #[test]
    fn topology_is_flat_one_thread_per_core() {
        let mut c = host_like();
        set_topology(&mut c, 0, 6).unwrap();
        // 6 cores need 3 APIC ID bits.
        assert_eq!((leaf(&c, 0xB, 0).eax, leaf(&c, 0xB, 0).ebx), (0, 1));
        assert_eq!((leaf(&c, 0xB, 1).eax, leaf(&c, 0xB, 1).ebx), (3, 6));
        assert_eq!(leaf(&c, 0xB, 2).ecx & 0xFF00, 0); // terminator
        assert_eq!(c.as_slice().iter().filter(|e| e.function == 0xB).count(), 3);
        assert_eq!(leaf(&c, 0x8000_0008, 0).ecx, (3 << 12) | 5);
        assert_eq!((leaf(&c, 0x8000_001D, 0).eax >> 14) & 0xFFF, 0); // L1 private
        assert_eq!((leaf(&c, 0x8000_001D, 3).eax >> 14) & 0xFFF, 7); // L3 package-wide
        assert_eq!(leaf(&c, 0x8000_001D, 3).eax & 0x3FFF, 0x0163);   // type/level untouched
    }

    #[test]
    fn single_vcpu_and_hosts_that_hide_topology() {
        // Host kernels >= 6.8 return leaf 0xB zeroed, with only subleaf 0.
        let mut c = CpuId::from_entries(&[
            entry(0x0, 0, 0x10, 0, 0, 0),
            entry(0x1, 0, 0, 0x0700_0800, 0, 0),
            entry(0xB, 0, 0, 0, 0, 0),
        ]).unwrap();
        set_topology(&mut c, 0, 1).unwrap();
        assert_eq!(leaf(&c, 0x1, 0).ebx, 0x0001_0800);
        assert_eq!(leaf(&c, 0x1, 0).edx & (1 << 28), 0);
        assert_eq!((leaf(&c, 0xB, 1).eax, leaf(&c, 0xB, 1).ebx, leaf(&c, 0xB, 1).ecx), (0, 1, 0x0201));

        // CPUs without leaf 0xB do not get one invented.
        let mut c = CpuId::from_entries(&[entry(0x0, 0, 0x7, 0, 0, 0), entry(0x1, 0, 0, 0, 0, 0)]).unwrap();
        set_topology(&mut c, 1, 2).unwrap();
        assert!(c.as_slice().iter().all(|e| e.function != 0xB));
    }
}
