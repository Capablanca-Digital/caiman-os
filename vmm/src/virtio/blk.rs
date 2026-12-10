//! virtio/blk.rs -- virtio-blk MMIO device
//!
//! Fix: eventfd kick en lugar de busy polling -- elimina el deadlock
//! con el vCPU que tambien necesita el lock para MMIO writes.

use std::fs::OpenOptions;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};
use std::thread;
use anyhow::{Context, Result};
use vmm_sys_util::eventfd::EventFd;
use kvm_ioctls::VmFd;
use tracing::{info, trace, warn};

use crate::kvm::memory::GuestMemory;
use super::pci::VirtioDeviceState;
use super::queue::{Descriptor, Virtqueue, VIRTQ_DESC_F_WRITE};

pub const VIRTIO_BLK_MMIO_BASE: u64 = 0xD001_0000;
pub const VIRTIO_BLK_MMIO_SIZE: u64 = 0x1000;
pub const VIRTIO_BLK_IRQ:       u32 = 6;

const VIRTIO_MAGIC:        u32 = 0x74726976;
const VIRTIO_VERSION:      u32 = 2;
const VIRTIO_DEV_BLK:      u32 = 2;
const VIRTIO_VENDOR:       u32 = 0x554D4551;
const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
const VIRTIO_BLK_F_RO:    u64 = 1 << 5;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const QUEUE_SIZE:          u16 = 128;
/// Data segments per request: the queue minus the header and status descriptors.
const SEG_MAX:             u32 = QUEUE_SIZE as u32 - 2;
const VIRTIO_F_VERSION_1: u64 = 1 << 32;
const SECTOR_SIZE:         u64 = 512;

const T_IN:     u32 = 0;
const T_OUT:    u32 = 1;
const T_FLUSH:  u32 = 4;
const T_GET_ID: u32 = 8;
const S_OK:     u8  = 0;
const S_IOERR:  u8  = 1;
const S_UNSUPP: u8  = 2;

const REG_MAGIC:          u64 = 0x000;
const REG_VERSION:        u64 = 0x004;
const REG_DEVICE_ID:      u64 = 0x008;
const REG_VENDOR_ID:      u64 = 0x00C;
const REG_DEV_FEATURES:   u64 = 0x010;
const REG_FEATURES_SEL:   u64 = 0x014;
const REG_QUEUE_SEL:      u64 = 0x030;
const REG_QUEUE_NUM_MAX:  u64 = 0x034;
const REG_QUEUE_NUM:      u64 = 0x038;
const REG_QUEUE_READY:    u64 = 0x044;
const REG_QUEUE_NOTIFY:   u64 = 0x050;
const REG_IRQ_STATUS:     u64 = 0x060;
const REG_IRQ_ACK:        u64 = 0x064;
const REG_STATUS:         u64 = 0x070;
const REG_QUEUE_DESC_LO:  u64 = 0x080;
const REG_QUEUE_DESC_HI:  u64 = 0x084;
const REG_QUEUE_AVAIL_LO: u64 = 0x090;
const REG_QUEUE_AVAIL_HI: u64 = 0x094;
const REG_QUEUE_USED_LO:  u64 = 0x0A0;
const REG_QUEUE_USED_HI:  u64 = 0x0A4;

// ── MMIO state ─────────────────────────────────────────────────────────────

pub struct BlkState {
    sector_count: u64,
    read_only:    bool,
    features_sel: u32,
    queue_sel:    u32,
    status:       u32,
    irq_status:   u32,
    pub queue:    Virtqueue,
}

impl BlkState {
    pub fn new(sector_count: u64, read_only: bool) -> Self {
        Self {
            sector_count, read_only,
            features_sel: 0, queue_sel: 0,
            status: 0, irq_status: 0,
            queue: Virtqueue::new(QUEUE_SIZE),
        }
    }

    fn device_features(&self) -> u64 {
        // SEG_MAX: a request may carry many data buffers (without it guests
        // fall back to one buffer per request). FLUSH: the guest can ask for
        // its writes to reach stable storage, and we honour it.
        VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_SEG_MAX | VIRTIO_BLK_F_FLUSH
            | if self.read_only { VIRTIO_BLK_F_RO } else { 0 }
    }

    pub fn mmio_read(&self, offset: u64) -> u32 {
        let features = self.device_features();
        match offset {
            REG_MAGIC         => VIRTIO_MAGIC,
            REG_VERSION       => VIRTIO_VERSION,
            REG_DEVICE_ID     => VIRTIO_DEV_BLK,
            REG_VENDOR_ID     => VIRTIO_VENDOR,
            REG_DEV_FEATURES  => {
                if self.features_sel == 0 { features as u32 }
                else { (features >> 32) as u32 }
            }
            REG_QUEUE_NUM_MAX => 128,
            REG_QUEUE_READY   => self.queue.ready as u32,
            REG_IRQ_STATUS    => self.irq_status,
            REG_STATUS        => self.status,
            // Device configuration space starts at 0x100.
            o if o >= 0x100   => {
                let cfg = self.device_config();
                let at = (o - 0x100) as usize;
                let mut b = [0u8; 4];
                for (i, byte) in b.iter_mut().enumerate() {
                    *byte = cfg.get(at + i).copied().unwrap_or(0);
                }
                u32::from_le_bytes(b)
            }
            _                 => 0,
        }
    }

    pub fn mmio_write(&mut self, offset: u64, val: u32, kick: &EventFd) {
        match offset {
            REG_FEATURES_SEL   => self.features_sel  = val,
            REG_QUEUE_SEL      => self.queue_sel      = val,
            REG_QUEUE_NUM      => self.queue.size     = val as u16,
            REG_QUEUE_READY    => self.queue.ready    = val != 0,
            REG_IRQ_ACK        => self.irq_status    &= !val,
            REG_STATUS         => self.status         = val,
            REG_QUEUE_DESC_LO  => self.queue.set_desc_table(val, 0),
            REG_QUEUE_DESC_HI  => self.queue.set_desc_table(0, val),
            REG_QUEUE_AVAIL_LO => self.queue.set_avail_ring(val, 0),
            REG_QUEUE_AVAIL_HI => self.queue.set_avail_ring(0, val),
            REG_QUEUE_USED_LO  => self.queue.set_used_ring(val, 0),
            REG_QUEUE_USED_HI  => self.queue.set_used_ring(0, val),
            // Guest kicked the device -- wake up dataplane
            REG_QUEUE_NOTIFY   => { tracing::trace!("BLK QUEUE_NOTIFY kick"); let _ = kick.write(1); }
            _                  => {}
        }
    }
}

impl VirtioDeviceState for BlkState {
    fn device_type(&self) -> u16 { VIRTIO_DEV_BLK as u16 }
    fn features(&self) -> u64 { self.device_features() }
    fn queues(&mut self) -> &mut [Virtqueue] { std::slice::from_mut(&mut self.queue) }
    fn status(&self) -> u8 { self.status as u8 }
    fn set_status(&mut self, status: u8) {
        self.status = status as u32;
        if status == 0 {
            self.queue.reset();
            self.irq_status = 0;
        }
    }
    fn irq_status(&mut self) -> &mut u32 { &mut self.irq_status }
    fn device_config(&self) -> Vec<u8> {
        // struct virtio_blk_config: capacity in 512-byte sectors, size_max
        // (unused), seg_max, then fields no offered feature makes valid.
        let mut c = vec![0u8; 64];
        c[0..8].copy_from_slice(&self.sector_count.to_le_bytes());
        c[12..16].copy_from_slice(&SEG_MAX.to_le_bytes()); // seg_max
        c
    }
}

// ── VirtioBlk device ───────────────────────────────────────────────────────

pub struct VirtioBlk {
    pub state:  Arc<Mutex<BlkState>>,
    pub irqfd:  EventFd,
    pub kickfd: EventFd,
    image_path: String,
    read_only:  bool,
}

impl VirtioBlk {
    pub fn new(image_path: &str, read_only: bool) -> Result<Self> {
        let meta = std::fs::metadata(image_path)
            .with_context(|| format!("opening disk: {image_path}"))?;
        let sector_count = meta.len() / SECTOR_SIZE;

        let irqfd  = EventFd::new(0).context("blk irqfd")?;
        let kickfd = EventFd::new(0).context("blk kickfd")?;

        info!("virtio-blk: {} ({} MiB, {} sectors, ro={})",
            image_path, meta.len()/(1024*1024), sector_count, read_only);

        Ok(Self {
            state:      Arc::new(Mutex::new(BlkState::new(sector_count, read_only))),
            irqfd, kickfd,
            image_path: image_path.to_string(),
            read_only,
        })
    }

    pub fn register_irq(&self, vm_fd: &VmFd) -> Result<()> {
        vm_fd.register_irqfd(&self.irqfd, VIRTIO_BLK_IRQ)
            .map_err(|e| anyhow::anyhow!("KVM_IRQFD blk: {e}"))
    }

    /// PCI transport: level-triggered INTx on `gsi` instead of the MMIO IRQ.
    pub fn register_irq_pci(&self, vm_fd: &VmFd, gsi: u32) -> Result<()> {
        super::pci::register_intx(vm_fd, &self.irqfd, gsi, self.state.clone())
    }

    pub fn start_dataplane(&self, mem: Arc<GuestMemory>) -> Result<()> {
        let state      = Arc::clone(&self.state);
        let irqfd      = self.irqfd.try_clone().context("clone blk irqfd")?;
        let kickfd     = self.kickfd.try_clone().context("clone blk kickfd")?;
        let image_path = self.image_path.clone();
        let read_only  = self.read_only;

        thread::Builder::new()
            .name("virtio-blk-dp".into())
            .spawn(move || {
                if let Err(e) = blk_dataplane(image_path, read_only, state, irqfd, kickfd, mem) {
                    warn!("virtio-blk dataplane exited: {e}");
                }
            })
            .context("spawn blk thread")?;
        Ok(())
    }
}

/// Carry out one request. `chain` is: header (16 bytes), any number of data
/// buffers, status (1 byte). Returns the status and how many bytes were
/// written into the guest's data buffers.
fn process_request(mem: &GuestMemory, file: &std::fs::File, chain: &[Descriptor], read_only: bool, capacity: u64) -> (u8, u32) {
    if chain.len() < 2 {
        return (S_IOERR, 0);
    }
    let Ok(hdr) = mem.read_slice(chain[0].addr, 16) else { return (S_IOERR, 0) };
    let req_type = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
    let data = &chain[1..chain.len() - 1];
    let total: u64 = data.iter().map(|d| d.len as u64).sum();
    // Reject anything outside the disk before touching the file: a write
    // past the end would silently grow the image.
    let in_range = sector.checked_mul(SECTOR_SIZE).and_then(|o| o.checked_add(total)).is_some_and(|end| end <= capacity);
    let mut offset = sector.wrapping_mul(SECTOR_SIZE);
    let mut written = 0u32;

    match req_type {
        T_IN => {
            if !in_range || data.iter().any(|d| d.flags & VIRTQ_DESC_F_WRITE == 0) {
                return (S_IOERR, 0);
            }
            for d in data {
                let mut buf = vec![0u8; d.len as usize];
                if let Err(e) = file.read_exact_at(&mut buf, offset) {
                    warn!("blk read err at {offset:#x}: {e}");
                    return (S_IOERR, written);
                }
                if mem.write_slice(&buf, d.addr).is_err() {
                    return (S_IOERR, written);
                }
                offset += d.len as u64;
                written += d.len;
            }
            trace!("blk READ  sector={sector} len={total}");
            (S_OK, written)
        }
        T_OUT => {
            if read_only || !in_range || data.iter().any(|d| d.flags & VIRTQ_DESC_F_WRITE != 0) {
                return (S_IOERR, 0);
            }
            for d in data {
                let Ok(buf) = mem.read_slice(d.addr, d.len as usize) else { return (S_IOERR, 0) };
                if let Err(e) = file.write_all_at(&buf, offset) {
                    warn!("blk write err at {offset:#x}: {e}");
                    return (S_IOERR, 0);
                }
                offset += d.len as u64;
            }
            trace!("blk WRITE sector={sector} len={total}");
            (S_OK, 0)
        }
        T_FLUSH => match file.sync_data() {
            Ok(()) => (S_OK, 0),
            Err(e) => { warn!("blk flush err: {e}"); (S_IOERR, 0) }
        },
        T_GET_ID => match data.first() {
            Some(d) if d.flags & VIRTQ_DESC_F_WRITE != 0 && d.len >= 20 => {
                let _ = mem.write_slice(b"caiman-blk-0        ", d.addr);
                (S_OK, 20)
            }
            _ => (S_IOERR, 0),
        },
        _ => (S_UNSUPP, 0),
    }
}

// ── Block request processing ────────────────────────────────────────────────

fn blk_dataplane(
    image_path: String,
    read_only:  bool,
    state:      Arc<Mutex<BlkState>>,
    irqfd:      EventFd,
    kickfd:     EventFd,
    mem:        Arc<GuestMemory>,
) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(!read_only)
        .open(&image_path)
        .with_context(|| format!("blk open {image_path}"))?;

    let capacity = file.metadata().context("blk stat")?.len() / SECTOR_SIZE * SECTOR_SIZE;
    info!("virtio-blk dataplane running: {image_path}");
    let gate = crate::snapshot::gate();

    loop {
        // Block until guest kicks us via QUEUE_NOTIFY -- no busy polling
        kickfd.read().ok();
        tracing::trace!("BLK dataplane woke up -- processing queue");

        // Process all available requests in the queue
        loop {
            // A request is taken and answered with this held, so a save
            // never finds one taken and not answered. While the machine
            // is being saved none is taken.
            let _working = gate.lock().unwrap();
            if crate::snapshot::frozen() {
                drop(_working);
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            let (head, chain) = {
                let mut st = state.lock().unwrap();
                tracing::trace!("BLK queue ready={} desc={:#x} avail={:#x}", st.queue.ready, st.queue.desc_table, st.queue.avail_ring);
                if !st.queue.ready || st.queue.avail_ring == 0 { break; }
                let Some(head) = st.queue.next_avail(&mem) else {
                    tracing::trace!("BLK no requests available");
                    break;
                };
                tracing::trace!("BLK processing head={head}");
                let chain = st.queue.read_chain(&mem, head);
                tracing::trace!("BLK chain len={}", chain.len());
                (head, chain)
            };

            let (status, written) = process_request(&mem, &file, &chain, read_only, capacity);
            // The status byte lives in the last descriptor; a chain without
            // room for it is malformed and gets no status at all.
            let used_len = match chain.last() {
                Some(d) if chain.len() >= 2 && d.flags & VIRTQ_DESC_F_WRITE != 0 && d.len >= 1 => {
                    let _ = mem.write_slice(&[status], d.addr);
                    written + 1
                }
                _ => 0,
            };
            {
                let mut st = state.lock().unwrap();
                st.queue.add_used(&mem, head, used_len);
                st.irq_status |= 0x1;
            }
            tracing::trace!("BLK IRQ injected status={status}");
            let _ = irqfd.write(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR: u64 = 0x1000;
    const STATUS: u64 = 0x1100;

    fn disk(name: &str, sectors: u64) -> (std::fs::File, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("caiman-blk-{}-{name}", std::process::id()));
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        f.set_len(sectors * SECTOR_SIZE).unwrap();
        (f, path)
    }

    /// Build a request chain in guest memory: header, the given data buffers, status.
    fn request(mem: &GuestMemory, ty: u32, sector: u64, bufs: &[(u64, u32, bool)]) -> Vec<Descriptor> {
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&ty.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&sector.to_le_bytes());
        mem.write_slice(&hdr, HDR).unwrap();
        let mut chain = vec![Descriptor { addr: HDR, len: 16, flags: 0, next: 0 }];
        for &(addr, len, device_writes) in bufs {
            chain.push(Descriptor { addr, len, flags: if device_writes { VIRTQ_DESC_F_WRITE } else { 0 }, next: 0 });
        }
        chain.push(Descriptor { addr: STATUS, len: 1, flags: VIRTQ_DESC_F_WRITE, next: 0 });
        chain
    }

    #[test]
    fn a_request_may_span_several_buffers() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (file, path) = disk("multi", 64);
        let cap = 64 * SECTOR_SIZE;

        // Write 3 sectors from three scattered guest buffers of different sizes.
        let payload: Vec<u8> = (0..1536u32).map(|i| (i % 251) as u8).collect();
        mem.write_slice(&payload[..512], 0x4000).unwrap();
        mem.write_slice(&payload[512..640], 0x9000).unwrap();
        mem.write_slice(&payload[640..], 0x6000).unwrap();
        let w = request(&mem, T_OUT, 5, &[(0x4000, 512, false), (0x9000, 128, false), (0x6000, 896, false)]);
        assert_eq!(process_request(&mem, &file, &w, false, cap), (S_OK, 0));

        let mut on_disk = vec![0u8; 1536];
        file.read_exact_at(&mut on_disk, 5 * SECTOR_SIZE).unwrap();
        assert_eq!(on_disk, payload);

        // Read them back into two other buffers.
        let r = request(&mem, T_IN, 5, &[(0x2_0000, 1024, true), (0x3_0000, 512, true)]);
        assert_eq!(process_request(&mem, &file, &r, false, cap), (S_OK, 1536));
        let mut got = mem.read_slice(0x2_0000, 1024).unwrap();
        got.extend(mem.read_slice(0x3_0000, 512).unwrap());
        assert_eq!(got, payload);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn requests_outside_the_disk_are_refused_and_never_grow_it() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (file, path) = disk("range", 8);
        let cap = 8 * SECTOR_SIZE;
        let w = request(&mem, T_OUT, 7, &[(0x4000, 1024, false)]); // last sector + 1
        assert_eq!(process_request(&mem, &file, &w, false, cap).0, S_IOERR);
        let w = request(&mem, T_OUT, u64::MAX / 2, &[(0x4000, 512, false)]);
        assert_eq!(process_request(&mem, &file, &w, false, cap).0, S_IOERR);
        let r = request(&mem, T_IN, 8, &[(0x4000, 512, true)]);
        assert_eq!(process_request(&mem, &file, &r, false, cap).0, S_IOERR);
        assert_eq!(file.metadata().unwrap().len(), cap);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn direction_and_read_only_are_enforced() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (file, path) = disk("dir", 8);
        let cap = 8 * SECTOR_SIZE;
        // A read into a buffer the device may not write.
        let r = request(&mem, T_IN, 0, &[(0x4000, 512, false)]);
        assert_eq!(process_request(&mem, &file, &r, false, cap).0, S_IOERR);
        // A write to a read-only disk.
        let w = request(&mem, T_OUT, 0, &[(0x4000, 512, false)]);
        assert_eq!(process_request(&mem, &file, &w, true, cap).0, S_IOERR);
        // Flush and identify work, unknown requests are reported as unsupported.
        assert_eq!(process_request(&mem, &file, &request(&mem, T_FLUSH, 0, &[]), false, cap), (S_OK, 0));
        assert_eq!(process_request(&mem, &file, &request(&mem, T_GET_ID, 0, &[(0x4000, 20, true)]), false, cap), (S_OK, 20));
        assert_eq!(mem.read_slice(0x4000, 10).unwrap(), b"caiman-blk");
        assert_eq!(process_request(&mem, &file, &request(&mem, 11, 0, &[]), false, cap).0, S_UNSUPP);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn advertises_what_it_implements() {
        let st = BlkState::new(1000, false);
        let f = st.device_features();
        assert_ne!(f & VIRTIO_BLK_F_SEG_MAX, 0);
        assert_ne!(f & VIRTIO_BLK_F_FLUSH, 0);
        assert_eq!(f & VIRTIO_BLK_F_RO, 0);
        // seg_max is readable through both transports.
        assert_eq!(st.mmio_read(0x100), 1000);
        assert_eq!(st.mmio_read(0x10C), SEG_MAX);
        assert_eq!(st.device_config()[12..16], SEG_MAX.to_le_bytes());
    }
}
