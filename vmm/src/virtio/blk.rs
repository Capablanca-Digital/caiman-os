//! virtio/blk.rs -- virtio-blk MMIO device
//!
//! Fix: eventfd kick en lugar de busy polling -- elimina el deadlock
//! con el vCPU que tambien necesita el lock para MMIO writes.

use std::sync::{Arc, Mutex};
use std::thread;
use anyhow::{Context, Result};
use vmm_sys_util::eventfd::EventFd;
use kvm_ioctls::VmFd;
use tracing::{info, trace, warn};

use crate::disk::{Aligned, Backing, Spec, MOST_AT_ONCE};
use crate::kvm::memory::GuestMemory;
use super::blk_at_once::AtOnce;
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
const VIRTIO_BLK_F_BLK_SIZE: u64 = 1 << 6;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const QUEUE_SIZE:          u16 = 128;
/// Data segments per request: the queue minus the header and status descriptors.
const SEG_MAX:             u32 = QUEUE_SIZE as u32 - 2;
const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub(super) const SECTOR_SIZE:         u64 = 512;

pub(super) const T_IN:     u32 = 0;
pub(super) const T_OUT:    u32 = 1;
pub(super) const T_FLUSH:  u32 = 4;
const T_GET_ID: u32 = 8;
pub(super) const S_OK:     u8  = 0;
pub(super) const S_IOERR:  u8  = 1;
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
    /// The disk's own block, told to the guest when it is not 512 bytes.
    block:        u32,
    features_sel: u32,
    queue_sel:    u32,
    status:       u32,
    irq_status:   u32,
    pub queue:    Virtqueue,
}

impl BlkState {
    pub fn new(sector_count: u64, read_only: bool, block: u32) -> Self {
        Self {
            sector_count, read_only, block,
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
            // Only a disk whose blocks are not 512 bytes says so: every
            // other machine sees the device it always saw.
            | if self.block != SECTOR_SIZE as u32 { VIRTIO_BLK_F_BLK_SIZE } else { 0 }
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
        c[20..24].copy_from_slice(&self.block.to_le_bytes()); // blk_size
        c
    }
}

// ── VirtioBlk device ───────────────────────────────────────────────────────

pub struct VirtioBlk {
    pub state:  Arc<Mutex<BlkState>>,
    pub irqfd:  EventFd,
    pub kickfd: EventFd,
    disk:       Arc<Backing>,
    serial:     String,
}

impl VirtioBlk {
    /// `serial` is what the guest reads as the disk's identity, unless
    /// the disk was asked for with one of its own.
    pub fn new(spec: &Spec, serial: &str) -> Result<Self> {
        let disk = Backing::open(spec)?;
        let sector_count = disk.bytes / SECTOR_SIZE;

        let irqfd  = EventFd::new(0).context("blk irqfd")?;
        let kickfd = EventFd::new(0).context("blk kickfd")?;

        info!("virtio-blk: {} ({} MiB, {}, blocks of {} bytes, {}, ro={})",
            spec.path, disk.bytes/(1024*1024), if disk.is_device { "a block device" } else { "a file" },
            disk.block, if disk.direct { "past the node's cache" } else { "through the node's cache" }, disk.read_only);

        Ok(Self {
            state:      Arc::new(Mutex::new(BlkState::new(sector_count, disk.read_only, disk.block))),
            irqfd, kickfd,
            serial:     spec.serial.clone().unwrap_or_else(|| serial.to_string()),
            disk:       Arc::new(disk),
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
        let disk       = Arc::clone(&self.disk);
        let serial     = self.serial.clone();

        thread::Builder::new()
            .name("virtio-blk-dp".into())
            .spawn(move || {
                if let Err(e) = blk_dataplane(disk, serial, state, irqfd, kickfd, mem) {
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
///
/// The data of a request goes to the disk in one read or one write,
/// through memory of ours: a disk opened past the node's cache takes
/// whole blocks from aligned memory, and the guest's buffers are neither.
pub(super) fn process_request(mem: &GuestMemory, disk: &Backing, chain: &[Descriptor], serial: &str) -> (u8, u32) {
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
    let in_range = total <= MOST_AT_ONCE
        && sector.checked_mul(SECTOR_SIZE).and_then(|o| o.checked_add(total)).is_some_and(|end| end <= disk.bytes);
    let offset = sector.wrapping_mul(SECTOR_SIZE);

    match req_type {
        T_IN => {
            if !in_range || data.iter().any(|d| d.flags & VIRTQ_DESC_F_WRITE == 0) {
                return (S_IOERR, 0);
            }
            let mut buf = Aligned::new(total as usize);
            if let Err(e) = disk.read_at(&mut buf, offset) {
                warn!("blk read err at {offset:#x}: {e}");
                return (S_IOERR, 0);
            }
            let (mut at, mut written) = (0usize, 0u32);
            for d in data {
                if mem.write_slice(&buf[at..at + d.len as usize], d.addr).is_err() {
                    return (S_IOERR, written);
                }
                at += d.len as usize;
                written += d.len;
            }
            trace!("blk READ  sector={sector} len={total}");
            (S_OK, written)
        }
        T_OUT => {
            if disk.read_only || !in_range || data.iter().any(|d| d.flags & VIRTQ_DESC_F_WRITE != 0) {
                return (S_IOERR, 0);
            }
            let mut buf = Aligned::new(total as usize);
            let mut at = 0usize;
            for d in data {
                if mem.read_into(d.addr, &mut buf[at..at + d.len as usize]).is_err() {
                    return (S_IOERR, 0);
                }
                at += d.len as usize;
            }
            if let Err(e) = disk.write_at(&buf, offset) {
                warn!("blk write err at {offset:#x}: {e}");
                return (S_IOERR, 0);
            }
            trace!("blk WRITE sector={sector} len={total}");
            (S_OK, 0)
        }
        T_FLUSH => match disk.flush() {
            Ok(()) => (S_OK, 0),
            Err(e) => { warn!("blk flush err: {e}"); (S_IOERR, 0) }
        },
        T_GET_ID => match data.first() {
            Some(d) if d.flags & VIRTQ_DESC_F_WRITE != 0 && d.len >= 20 => {
                // Shorter than the 20 bytes of the answer: ended with zeros,
                // as the specification has it, so the guest reads the name alone.
                let mut id = [0u8; 20];
                let text = serial.as_bytes();
                id[..text.len().min(20)].copy_from_slice(&text[..text.len().min(20)]);
                let _ = mem.write_slice(&id, d.addr);
                (S_OK, 20)
            }
            _ => (S_IOERR, 0),
        },
        _ => (S_UNSUPP, 0),
    }
}

// ── Block request processing ────────────────────────────────────────────────

/// A request answered: its place in the queue and how much of the
/// guest's memory was written, the status byte with it.
pub(super) struct Answer {
    pub head: u16,
    pub used_len: u32,
}

/// Write a request's status where the guest reads it. The status byte
/// lives in the last descriptor; a chain without room for it is
/// malformed and gets no status at all.
pub(super) fn answer(mem: &GuestMemory, head: u16, chain: &[Descriptor], status: u8, written: u32) -> Answer {
    let used_len = match chain.last() {
        Some(d) if chain.len() >= 2 && d.flags & VIRTQ_DESC_F_WRITE != 0 && d.len >= 1 => {
            let _ = mem.write_slice(&[status], d.addr);
            written + 1
        }
        _ => 0,
    };
    Answer { head, used_len }
}

/// The next request the guest has waiting, if any.
fn next_request(state: &Mutex<BlkState>, mem: &GuestMemory) -> Option<(u16, Vec<Descriptor>)> {
    let mut st = state.lock().unwrap();
    if !st.queue.ready || st.queue.avail_ring == 0 {
        return None;
    }
    let head = st.queue.next_avail(mem)?;
    let chain = st.queue.read_chain(mem, head);
    Some((head, chain))
}

/// Give the guest its answers, with one interrupt for all of them.
fn tell(state: &Mutex<BlkState>, mem: &GuestMemory, irqfd: &EventFd, answers: &[Answer]) {
    if answers.is_empty() {
        return;
    }
    {
        let mut st = state.lock().unwrap();
        for a in answers {
            st.queue.add_used(mem, a.head, a.used_len);
        }
        st.irq_status |= 0x1;
    }
    let _ = irqfd.write(1);
}

fn blk_dataplane(
    disk:       Arc<Backing>,
    serial:     String,
    state:      Arc<Mutex<BlkState>>,
    irqfd:      EventFd,
    kickfd:     EventFd,
    mem:        Arc<GuestMemory>,
) -> Result<()> {
    // CAIMAN_DISK_IO=one: the way out if handing requests to the kernel
    // all at once ever misbehaves on some node.
    if std::env::var("CAIMAN_DISK_IO").as_deref() == Ok("one") {
        info!("virtio-blk dataplane running: {}, one request at a time, as asked", disk.path());
        return one_at_a_time(disk, serial, state, irqfd, kickfd, mem);
    }
    match AtOnce::new(Arc::clone(&disk), serial.clone()) {
        Ok(engine) => {
            info!("virtio-blk dataplane running: {}, up to {} requests at once", disk.path(), super::blk_at_once::MOST_FLYING);
            all_at_once(engine, state, irqfd, kickfd, mem)
        }
        Err(e) => {
            warn!("virtio-blk: this node gives no io_uring ({e}); {} is served one request at a time", disk.path());
            one_at_a_time(disk, serial, state, irqfd, kickfd, mem)
        }
    }
}

/// Every waiting request is with the kernel at once; each is answered
/// when it finishes.
fn all_at_once(
    mut engine: AtOnce,
    state:      Arc<Mutex<BlkState>>,
    irqfd:      EventFd,
    kickfd:     EventFd,
    mem:        Arc<GuestMemory>,
) -> Result<()> {
    let gate = crate::snapshot::gate();
    // Held from the moment a request is taken until every one taken is
    // answered, so a save never finds one taken and not answered. While
    // the machine is being saved none is taken, and those in flight are
    // waited for: only then does the save get the gate.
    let mut working = None;
    loop {
        if working.is_none() {
            let held = gate.lock().unwrap();
            if crate::snapshot::frozen() {
                drop(held);
                thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            working = Some(held);
        }
        let mut answers = Vec::new();
        while !crate::snapshot::frozen() && engine.room() {
            let Some((head, chain)) = next_request(&state, &mem) else { break };
            answers.extend(engine.take(&mem, head, chain));
        }
        tell(&state, &mem, &irqfd, &answers);

        if !engine.busy() {
            working = None;
            if crate::snapshot::frozen() {
                // Requests may be waiting that nobody will kick for again.
                thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
        }
        let answers = engine.wait(&mem, &kickfd).context("waiting on the disk's ring")?;
        tell(&state, &mem, &irqfd, &answers);
    }
}

/// One request, then the next: how a disk is served where the node gives
/// no io_uring.
fn one_at_a_time(
    disk:       Arc<Backing>,
    serial:     String,
    state:      Arc<Mutex<BlkState>>,
    irqfd:      EventFd,
    kickfd:     EventFd,
    mem:        Arc<GuestMemory>,
) -> Result<()> {
    let gate = crate::snapshot::gate();
    loop {
        // Block until guest kicks us via QUEUE_NOTIFY -- no busy polling
        kickfd.read().ok();
        loop {
            // A request is taken and answered with this held, so a save
            // never finds one taken and not answered. While the machine
            // is being saved none is taken.
            let _working = gate.lock().unwrap();
            if crate::snapshot::frozen() {
                drop(_working);
                thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            let Some((head, chain)) = next_request(&state, &mem) else { break };
            let (status, written) = process_request(&mem, &disk, &chain, &serial);
            tell(&state, &mem, &irqfd, &[answer(&mem, head, &chain, status, written)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::unix::fs::FileExt;

    const HDR: u64 = 0x1000;
    const STATUS: u64 = 0x1100;

    /// A disk of `sectors`, and the same file to look at behind its back.
    fn disk(name: &str, sectors: u64) -> (Backing, std::fs::File, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("caiman-blk-{}-{name}", std::process::id()));
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        f.set_len(sectors * SECTOR_SIZE).unwrap();
        (Backing::of_file(f.try_clone().unwrap(), sectors * SECTOR_SIZE), f, path)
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
        let (mut disk, file, path) = disk("multi", 64);

        // Write 3 sectors from three scattered guest buffers of different sizes.
        let payload: Vec<u8> = (0..1536u32).map(|i| (i % 251) as u8).collect();
        mem.write_slice(&payload[..512], 0x4000).unwrap();
        mem.write_slice(&payload[512..640], 0x9000).unwrap();
        mem.write_slice(&payload[640..], 0x6000).unwrap();
        let w = request(&mem, T_OUT, 5, &[(0x4000, 512, false), (0x9000, 128, false), (0x6000, 896, false)]);
        assert_eq!(process_request(&mem, &disk, &w, "vol-1"), (S_OK, 0));

        let mut on_disk = vec![0u8; 1536];
        file.read_exact_at(&mut on_disk, 5 * SECTOR_SIZE).unwrap();
        assert_eq!(on_disk, payload);

        // Read them back into two other buffers.
        let r = request(&mem, T_IN, 5, &[(0x2_0000, 1024, true), (0x3_0000, 512, true)]);
        assert_eq!(process_request(&mem, &disk, &r, "vol-1"), (S_OK, 1536));
        let mut got = mem.read_slice(0x2_0000, 1024).unwrap();
        got.extend(mem.read_slice(0x3_0000, 512).unwrap());
        assert_eq!(got, payload);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn requests_outside_the_disk_are_refused_and_never_grow_it() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, file, path) = disk("range", 8);
        let w = request(&mem, T_OUT, 7, &[(0x4000, 1024, false)]); // last sector + 1
        assert_eq!(process_request(&mem, &disk, &w, "vol-1").0, S_IOERR);
        let w = request(&mem, T_OUT, u64::MAX / 2, &[(0x4000, 512, false)]);
        assert_eq!(process_request(&mem, &disk, &w, "vol-1").0, S_IOERR);
        let r = request(&mem, T_IN, 8, &[(0x4000, 512, true)]);
        assert_eq!(process_request(&mem, &disk, &r, "vol-1").0, S_IOERR);
        assert_eq!(file.metadata().unwrap().len(), 8 * SECTOR_SIZE);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn direction_and_read_only_are_enforced() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (mut disk, _file, path) = disk("dir", 8);
        // A read into a buffer the device may not write.
        let r = request(&mem, T_IN, 0, &[(0x4000, 512, false)]);
        assert_eq!(process_request(&mem, &disk, &r, "vol-1").0, S_IOERR);
        // A write to a read-only disk.
        let w = request(&mem, T_OUT, 0, &[(0x4000, 512, false)]);
        assert_eq!({ disk.read_only = true; let said = process_request(&mem, &disk, &w, "s"); disk.read_only = false; said }.0, S_IOERR);
        // Flush and identify work, unknown requests are reported as unsupported.
        assert_eq!(process_request(&mem, &disk, &request(&mem, T_FLUSH, 0, &[]), "vol-1"), (S_OK, 0));
        assert_eq!(process_request(&mem, &disk, &request(&mem, T_GET_ID, 0, &[(0x4000, 20, true)]), "vol-1"), (S_OK, 20));
        // The disk says who it is, and nothing after its name.
        assert_eq!(mem.read_slice(0x4000, 20).unwrap(), b"vol-1\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
        assert_eq!(process_request(&mem, &disk, &request(&mem, 11, 0, &[]), "vol-1").0, S_UNSUPP);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn advertises_what_it_implements() {
        let st = BlkState::new(1000, false, 512);
        let f = st.device_features();
        assert_ne!(f & VIRTIO_BLK_F_SEG_MAX, 0);
        assert_ne!(f & VIRTIO_BLK_F_FLUSH, 0);
        assert_eq!(f & VIRTIO_BLK_F_RO, 0);
        // seg_max is readable through both transports.
        assert_eq!(st.mmio_read(0x100), 1000);
        assert_eq!(st.mmio_read(0x10C), SEG_MAX);
        assert_eq!(st.device_config()[12..16], SEG_MAX.to_le_bytes());
    }

    #[test]
    fn a_disk_of_larger_blocks_says_so_and_no_other_does() {
        assert_eq!(BlkState::new(1000, false, 512).device_features() & VIRTIO_BLK_F_BLK_SIZE, 0);
        let st = BlkState::new(1000, false, 4096);
        assert_ne!(st.device_features() & VIRTIO_BLK_F_BLK_SIZE, 0);
        assert_eq!(st.mmio_read(0x114), 4096);
    }

    #[test]
    fn a_request_larger_than_the_monitor_takes_is_refused() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let (disk, _file, path) = disk("big", 8);
        let w = request(&mem, T_OUT, 0, &[(0x4000, u32::MAX, false)]);
        assert_eq!(process_request(&mem, &disk, &w, "s").0, S_IOERR);
        std::fs::remove_file(path).ok();
    }
}
