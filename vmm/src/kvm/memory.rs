//! vmm/src/kvm/memory.rs -- Guest memory management
//!
//! Gestiona la memoria del guest via KVM_SET_USER_MEMORY_REGION.
//! Usa mmap anonimo para alocar la RAM del guest -- KVM mapea ese
//! rango de memoria del proceso host como RAM visible por el guest.
//!
//! Layout:
//!   0x0000_0000 - 0x0009_FFFF  640 KiB RAM convencional
//!   0x000A_0000 - 0x000F_FFFF  384 KiB area BIOS (respaldada por RAM; las
//!                              tablas ACPI viven en 0xE0000, ver acpi/)
//!   0x0010_0000 - <lowmem_end> RAM extendida (kernel, initrd, heap),
//!                              como maximo hasta MMIO32_HOLE_START
//!   0xC000_0000 - 0xFFFF_FFFF  hueco de dispositivos (PCI, virtio-mmio,
//!                              IOAPIC, LAPIC) -- nunca RAM
//!   0x1_0000_0000 - ...        resto de la RAM cuando no cabe bajo el hueco

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use anyhow::{Context, Result};
use kvm_ioctls::VmFd;
use kvm_bindings::{kvm_userspace_memory_region, KVM_MEM_LOG_DIRTY_PAGES};
use tracing::debug;

/// Inicio del hueco de dispositivos bajo los 4 GiB. La RAM del guest nunca
/// ocupa [MMIO32_HOLE_START, HIGH_RAM_START): ahi viven los dispositivos.
pub const MMIO32_HOLE_START: u64 = 0xC000_0000;
/// Donde continua la RAM que no cabe bajo el hueco.
pub const HIGH_RAM_START: u64 = 0x1_0000_0000;
/// El primer MiB va respaldado entero (RAM convencional + area BIOS).
const LOW_MEM_SIZE: u64 = 0x0010_0000;

/// The size of a page of guest memory.
pub const PAGE: usize = 4096;

/// Region de memoria del guest
pub struct MemoryRegion {
    pub host_ptr: *mut u8,
    pub guest_addr: u64,
    pub size: usize,
    pub slot: u32,
    /// The pages this program wrote while changes are being followed, a
    /// bit each. What the guest writes, KVM notes; what the devices write
    /// for it (a block read from disk, a frame from the network), only
    /// this program knows.
    written: Vec<AtomicU64>,
}

impl MemoryRegion {
    fn new(host_ptr: *mut u8, guest_addr: u64, size: usize, slot: u32) -> Self {
        let words = size.div_ceil(PAGE).div_ceil(64);
        Self { host_ptr, guest_addr, size, slot, written: (0..words).map(|_| AtomicU64::new(0)).collect() }
    }
}

unsafe impl Send for MemoryRegion {}
unsafe impl Sync for MemoryRegion {}

impl Drop for MemoryRegion {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.host_ptr as *mut libc::c_void, self.size);
        }
    }
}

/// Gestion completa de la memoria del guest
pub struct GuestMemory {
    regions: Vec<MemoryRegion>,
    /// Whether changes to memory are being followed (see `follow`).
    following: AtomicBool,
}

impl GuestMemory {
    pub fn size(&self) -> u64 {
        self.regions.iter().map(|r| r.size as u64).sum()
    }

    /// Fin (exclusivo) de la RAM situada bajo los 4 GiB.
    pub fn lowmem_end(&self) -> u64 {
        self.regions.iter()
            .filter(|r| r.guest_addr < HIGH_RAM_START)
            .map(|r| r.guest_addr + r.size as u64)
            .max()
            .unwrap_or(0)
    }

    /// Bytes de RAM situados a partir de HIGH_RAM_START (0 si no hay).
    pub fn highmem_size(&self) -> u64 {
        self.regions.iter()
            .filter(|r| r.guest_addr >= HIGH_RAM_START)
            .map(|r| r.size as u64)
            .sum()
    }

    /// Mapa de memoria que ve el guest, como (direccion, tamano, tipo e820):
    /// 1 = RAM utilizable, 2 = reservado. Lo usan el e820 del arranque Linux
    /// y el mapa PVH que se entrega al firmware.
    pub fn e820_map(&self) -> Vec<(u64, u64, u32)> {
        const RAM: u32 = 1;
        const RESERVED: u32 = 2;
        let mut map = vec![
            // RAM convencional; el ultimo KiB queda fuera (EBDA).
            (0x0000_0000, 0x0009_FC00, RAM),
            // Area BIOS: aqui viven las tablas ACPI (0xE0000).
            (0x000A_0000, 0x0006_0000, RESERVED),
            (LOW_MEM_SIZE, self.lowmem_end() - LOW_MEM_SIZE, RAM),
        ];
        if self.highmem_size() > 0 {
            map.push((HIGH_RAM_START, self.highmem_size(), RAM));
        }
        map
    }

    /// Allocate guest memory WITHOUT registering with any VM.
    pub fn alloc(mem_mib: u64, _track_dirty: bool) -> Result<Self> {
        let mem_bytes = mem_mib * 1024 * 1024;
        anyhow::ensure!(mem_bytes > LOW_MEM_SIZE, "guest needs more than 1 MiB of RAM");

        let mut regions = Vec::new();

        let low_size = LOW_MEM_SIZE as usize;
        let low_ptr = mmap_anon(low_size).context("mmap low RAM")?;
        regions.push(MemoryRegion::new(low_ptr, 0x0000_0000, low_size, 0));

        // RAM bajo el hueco de dispositivos.
        let below_hole = std::cmp::min(mem_bytes, MMIO32_HOLE_START);
        let mid_size = (below_hole - LOW_MEM_SIZE) as usize;
        let mid_ptr = mmap_anon(mid_size).context("mmap RAM below 4G")?;
        regions.push(MemoryRegion::new(mid_ptr, LOW_MEM_SIZE, mid_size, 1));

        // Lo que no cabe bajo el hueco continua a partir de los 4 GiB.
        if mem_bytes > MMIO32_HOLE_START {
            let high_size = (mem_bytes - MMIO32_HOLE_START) as usize;
            let high_ptr = mmap_anon(high_size).context("mmap RAM above 4G")?;
            regions.push(MemoryRegion::new(high_ptr, HIGH_RAM_START, high_size, 2));
        }

        debug!("Guest memory: {} MiB ({} regions, not yet registered)", mem_mib, regions.len());
        Ok(Self { regions, following: AtomicBool::new(false) })
    }

    /// Legacy constructor -- allocates AND registers in one call.
    pub fn new(vm: &VmFd, mem_mib: u64, track_dirty: bool) -> Result<Self> {
        let mem = Self::alloc(mem_mib, track_dirty)?;
        mem.register_with_vm(vm)?;
        Ok(mem)
    }

    /// Escribir un slice de bytes en una direccion guest.
    pub fn write_slice(&self, data: &[u8], guest_addr: u64) -> Result<()> {
        let region = self.region_for(guest_addr, data.len())?;
        let offset  = (guest_addr - region.guest_addr) as usize;
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr(),
                region.host_ptr.add(offset),
                data.len(),
            );
        }
        // Noted after the bytes are in place, never before: whoever takes
        // the note and then reads the page must find the new bytes there.
        if self.following.load(Ordering::Acquire) && !data.is_empty() {
            let (first, last) = (offset / PAGE, (offset + data.len() - 1) / PAGE);
            for page in first..=last {
                region.written[page / 64].fetch_or(1 << (page % 64), Ordering::AcqRel);
            }
        }
        Ok(())
    }

    /// Set a stretch of whole pages to zeros.
    pub fn zero_range(&self, guest_addr: u64, len: usize) -> Result<()> {
        let region = self.region_for(guest_addr, len)?;
        let offset = (guest_addr - region.guest_addr) as usize;
        // SAFETY: `region_for` found the whole stretch inside the mapping.
        unsafe { std::ptr::write_bytes(region.host_ptr.add(offset), 0, len) };
        Ok(())
    }

    /// Start or stop following which pages change. While it is on, KVM
    /// notes what the guest writes and `write_slice` what this program
    /// writes; `changed` hands both over.
    pub fn follow(&self, vm: &VmFd, on: bool) -> Result<()> {
        if on {
            self.forget_changes();
            self.following.store(true, Ordering::Release);
        }
        for r in &self.regions {
            let region = kvm_userspace_memory_region {
                slot: r.slot,
                flags: if on { KVM_MEM_LOG_DIRTY_PAGES } else { 0 },
                guest_phys_addr: r.guest_addr,
                memory_size: r.size as u64,
                userspace_addr: r.host_ptr as u64,
            };
            // SAFETY: the same mapping the slot already has; only its flags change.
            unsafe { vm.set_user_memory_region(region) }.context("asking KVM to follow changes to memory")?;
        }
        if !on {
            self.following.store(false, Ordering::Release);
        }
        Ok(())
    }

    fn forget_changes(&self) {
        for r in &self.regions {
            r.written.iter().for_each(|word| word.store(0, Ordering::Release));
        }
    }

    /// The pages this program wrote since the last time it was asked, a
    /// bit each, by region. Asking forgets them.
    pub fn written(&self) -> Vec<Vec<u64>> {
        self.regions.iter().map(|r| r.written.iter().map(|word| word.swap(0, Ordering::AcqRel)).collect()).collect()
    }

    /// The pages that changed since the last time it was asked, whoever
    /// wrote them: a bit each, by region, in the order of `regions`.
    pub fn changed(&self, vm: &VmFd) -> Result<Vec<Vec<u64>>> {
        let mut all = self.written();
        for (r, mine) in self.regions.iter().zip(all.iter_mut()) {
            let theirs = vm.get_dirty_log(r.slot, r.size).context("asking KVM which pages changed")?;
            for (word, more) in mine.iter_mut().zip(theirs) {
                *word |= more;
            }
        }
        Ok(all)
    }

    /// Leer un slice de bytes desde una direccion guest.
    pub fn read_slice(&self, guest_addr: u64, len: usize) -> Result<Vec<u8>> {
        let region = self.region_for(guest_addr, len)?;
        let offset  = (guest_addr - region.guest_addr) as usize;
        let mut buf = vec![0u8; len];
        unsafe {
            std::ptr::copy_nonoverlapping(
                region.host_ptr.add(offset),
                buf.as_mut_ptr(),
                len,
            );
        }
        Ok(buf)
    }

    /// Read guest memory into a buffer that is already there.
    pub fn read_into(&self, guest_addr: u64, into: &mut [u8]) -> Result<()> {
        let region = self.region_for(guest_addr, into.len())?;
        let offset = (guest_addr - region.guest_addr) as usize;
        unsafe {
            std::ptr::copy_nonoverlapping(region.host_ptr.add(offset), into.as_mut_ptr(), into.len());
        }
        Ok(())
    }

    /// Obtener el puntero host para una direccion guest.
    pub fn host_ptr(&self, guest_addr: u64) -> Result<*const u8> {
        let region = self.region_for(guest_addr, 1)?;
        let offset  = (guest_addr - region.guest_addr) as usize;
        Ok(unsafe { region.host_ptr.add(offset) as *const u8 })
    }

    fn region_for(&self, guest_addr: u64, len: usize) -> Result<&MemoryRegion> {
        self.regions.iter().find(|r| {
            guest_addr >= r.guest_addr
                && guest_addr + len as u64 <= r.guest_addr + r.size as u64
        })
        .ok_or_else(|| anyhow::anyhow!(
            "guest address {:#x} (len {}) not in any memory region",
            guest_addr, len
        ))
    }

    /// Each region as the guest's address and its bytes, for saving.
    pub fn regions(&self) -> impl Iterator<Item = (u64, &[u8])> {
        // SAFETY: each region is a mapping of `size` bytes that lives as
        // long as `self`. The guest may write to it at any time; whoever
        // wants a still picture stops the guest first.
        self.regions.iter().map(|r| (r.guest_addr, unsafe { std::slice::from_raw_parts(r.host_ptr, r.size) }))
    }

    /// All of memory back to zeros.
    pub fn zero(&self) {
        for r in &self.regions {
            // SAFETY: as above.
            unsafe { std::ptr::write_bytes(r.host_ptr, 0, r.size) };
        }
    }

    /// Register all regions with the KVM VM.
    pub fn register_with_vm(&self, vm: &VmFd) -> anyhow::Result<()> {
        for r in &self.regions {
            let flags = 0u32;
            let region = kvm_userspace_memory_region {
                slot:            r.slot,
                flags,
                guest_phys_addr: r.guest_addr,
                memory_size:     r.size as u64,
                userspace_addr:  r.host_ptr as u64,
            };
            unsafe {
                vm.set_user_memory_region(region)
                    .context("KVM_SET_USER_MEMORY_REGION")?;
            }
            debug!("Memory region slot={} guest={:#x} size={}MiB",
                   r.slot, r.guest_addr, r.size/(1024*1024));
        }
        Ok(())
    }

        fn region_for_mut(&mut self, guest_addr: u64, len: usize) -> Result<&mut MemoryRegion> {
        self.regions.iter_mut().find(|r| {
            guest_addr >= r.guest_addr
                && guest_addr + len as u64 <= r.guest_addr + r.size as u64
        })
        .ok_or_else(|| anyhow::anyhow!(
            "guest address {:#x} (len {}) not in any memory region",
            guest_addr, len
        ))
    }
}

unsafe impl Send for GuestMemory {}
unsafe impl Sync for GuestMemory {}

fn mmap_anon(size: usize) -> Result<*mut u8> {
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(), size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1, 0,
        )
    };
    if ptr == libc::MAP_FAILED {
        anyhow::bail!("mmap failed for {} MiB", size / (1024*1024));
    }
    Ok(ptr as *mut u8)
}

fn alloc_region(
    vm:          &VmFd,
    slot:        u32,
    guest_addr:  u64,
    size:        usize,
    numa_node:   u32,
    track_dirty: bool,
) -> Result<MemoryRegion> {
    // Alocar memoria anonima con mmap
    let host_ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1, 0,
        )
    };
    if host_ptr == libc::MAP_FAILED {
        anyhow::bail!("mmap failed for {} MiB region", size / (1024 * 1024));
    }

    // Registrar con KVM via KVM_SET_USER_MEMORY_REGION
    let flags = if track_dirty { KVM_MEM_LOG_DIRTY_PAGES } else { 0 };
    let region = kvm_userspace_memory_region {
        slot,
        flags,
        guest_phys_addr: guest_addr,
        memory_size:     size as u64,
        userspace_addr:  host_ptr as u64,
    };

    unsafe {
        vm.set_user_memory_region(region)
            .context("KVM_SET_USER_MEMORY_REGION")?;
    }

    debug!("Memory region slot={} guest={:#x} size={}MiB dirty_tracking={}",
           slot, guest_addr, size/(1024*1024), track_dirty);

    Ok(MemoryRegion::new(host_ptr as *mut u8, guest_addr, size, slot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_this_program_writes_is_noted_only_while_following_and_handed_over_once() {
        let m = GuestMemory::alloc(8, false).unwrap();
        m.write_slice(&[1; 10], 0x5000).unwrap();
        assert!(m.written().iter().flatten().all(|w| *w == 0), "nothing is noted before following starts");

        m.forget_changes();
        m.following.store(true, Ordering::Release);
        // One byte in a page of the first megabyte; a write across the
        // boundary of two pages of the second region.
        m.write_slice(&[1], 0x3000).unwrap();
        m.write_slice(&[2; 8], LOW_MEM_SIZE + 5 * PAGE as u64 - 4).unwrap();
        let noted = m.written();
        assert_eq!(noted[0][0], 1 << 3);
        assert_eq!(noted[1][0], 1 << 4 | 1 << 5);
        assert!(m.written().iter().flatten().all(|w| *w == 0), "asking forgets");

        m.zero_range(LOW_MEM_SIZE + 4 * PAGE as u64, 2 * PAGE).unwrap();
        assert_eq!(m.read_slice(LOW_MEM_SIZE + 5 * PAGE as u64 - 4, 8).unwrap(), vec![0; 8]);
    }

    #[test]
    fn small_guest_stays_below_the_hole() {
        let m = GuestMemory::alloc(256, false).unwrap();
        assert_eq!(m.size(), 256 << 20);
        assert_eq!(m.lowmem_end(), 256 << 20);
        assert_eq!(m.highmem_size(), 0);
        // El area BIOS (0xA0000-0xFFFFF) ahora esta respaldada.
        m.write_slice(b"RSD PTR ", 0x000E_0000).unwrap();
        assert_eq!(m.read_slice(0x000E_0000, 8).unwrap(), b"RSD PTR ");
    }

    #[test]
    fn large_guest_is_split_around_the_hole() {
        let m = GuestMemory::alloc(8192, false).unwrap();
        assert_eq!(m.size(), 8192u64 << 20);
        assert_eq!(m.lowmem_end(), MMIO32_HOLE_START);
        assert_eq!(m.highmem_size(), (8192u64 << 20) - MMIO32_HOLE_START);
        // Nada de RAM dentro del hueco: ni virtio-mmio ni IOAPIC/LAPIC.
        assert!(m.host_ptr(0xD000_0000).is_err());
        assert!(m.host_ptr(0xFEC0_0000).is_err());
        assert!(m.host_ptr(MMIO32_HOLE_START - 1).is_ok());
        assert!(m.host_ptr(HIGH_RAM_START).is_ok());
        let last = HIGH_RAM_START + m.highmem_size() - 1;
        assert!(m.host_ptr(last).is_ok());
        assert!(m.host_ptr(last + 1).is_err());
    }

    #[test]
    fn exactly_3gib_has_no_high_region() {
        let m = GuestMemory::alloc(3072, false).unwrap();
        assert_eq!(m.lowmem_end(), MMIO32_HOLE_START);
        assert_eq!(m.highmem_size(), 0);
    }
}
