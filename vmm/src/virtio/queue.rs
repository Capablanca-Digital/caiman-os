//! virtio/queue.rs -- minimal virtqueue (split-ring, virtio 1.x spec)
//!
//! Implements the virtqueue ring buffer shared between guest and host.
//! No external crate dependencies -- reads directly from GuestMemory.
//!
//! Layout in guest RAM (set by driver via MMIO writes):
//!
//!   desc_table   -> array of 16-byte descriptors
//!   avail_ring   -> flags(2) + idx(2) + ring[N](2)
//!   used_ring    -> flags(2) + idx(2) + elem[N](8)

use anyhow::{bail, Result};
use crate::kvm::memory::GuestMemory;

// Descriptor flags
pub const VIRTQ_DESC_F_NEXT:     u16 = 0x1;
pub const VIRTQ_DESC_F_WRITE:    u16 = 0x2;  // guest-writable (device writes here)

const MAX_QUEUE_SIZE: u16 = 1024;

/// A single descriptor in the descriptor table
#[derive(Debug, Clone, Copy, Default)]
pub struct Descriptor {
    pub addr:  u64,
    pub len:   u32,
    pub flags: u16,
    pub next:  u16,
}

/// Virtqueue state -- configured by the guest via MMIO writes
pub struct Virtqueue {
    max_size:       u16,
    pub size:       u16,
    pub ready:      bool,

    pub desc_table:  u64,    // GPA of descriptor table
    pub avail_ring:  u64,    // GPA of available ring
    used_ring:   u64,    // GPA of used ring

    last_avail_idx: u16, // last index we processed from avail ring
    used_idx:       u16, // current index in used ring

    /// The driver and the device agreed on VIRTIO_F_EVENT_IDX: each says
    /// in the other's ring from which index on it wants to be told,
    /// instead of the two flags. Not saved here: it follows from the
    /// features the transport saves.
    pub event_idx: bool,
    /// Where the used index stood when it was last decided whether to
    /// interrupt (event index only). None: not known, as after a reset or
    /// in a machine that has just arrived, and then the driver is
    /// interrupted once to be safe.
    signalled: Option<u16>,
}

impl Virtqueue {
    pub fn new(size: u16) -> Self {
        Self {
            max_size: size.min(MAX_QUEUE_SIZE),
            size: size.min(MAX_QUEUE_SIZE),
            ready: false,
            desc_table:     0,
            avail_ring:     0,
            used_ring:      0,
            last_avail_idx: 0,
            used_idx:       0,
            event_idx:      false,
            signalled:      None,
        }
    }

    // -- Transport-independent configuration --------------------------------

    pub fn used_ring(&self) -> u64 { self.used_ring }
    pub fn set_used_ring_addr(&mut self, addr: u64) { self.used_ring = addr; }

    /// The driver may shrink the queue, never grow it past what the device
    /// offered; sizes are powers of two. Anything else is ignored.
    pub fn set_size(&mut self, size: u16) {
        if size.is_power_of_two() && size <= self.max_size {
            self.size = size;
        }
    }

    /// Device reset: forget everything the driver configured.
    pub fn reset(&mut self) {
        *self = Self::new(self.max_size);
    }

    // -- MMIO configuration (called by MMIO write handler) -----------------

    pub fn set_desc_table(&mut self, low: u32, high: u32) {
        if low  != 0 { self.desc_table = (self.desc_table & 0xFFFF_FFFF_0000_0000) | low as u64; }
        if high != 0 { self.desc_table = (self.desc_table & 0x0000_0000_FFFF_FFFF) | (high as u64) << 32; }
    }
    pub fn set_avail_ring(&mut self, low: u32, high: u32) {
        if low  != 0 { self.avail_ring = (self.avail_ring & 0xFFFF_FFFF_0000_0000) | low as u64; }
        if high != 0 { self.avail_ring = (self.avail_ring & 0x0000_0000_FFFF_FFFF) | (high as u64) << 32; }
    }
    pub fn set_used_ring(&mut self, low: u32, high: u32) {
        if low  != 0 { self.used_ring = (self.used_ring & 0xFFFF_FFFF_0000_0000) | low as u64; }
        if high != 0 { self.used_ring = (self.used_ring & 0x0000_0000_FFFF_FFFF) | (high as u64) << 32; }
    }

    // -- Descriptor iteration ----------------------------------------------

    /// The queue as the driver set it up and as far as it has been served,
    /// for saving a machine. The rings themselves are in guest memory.
    pub fn saved(&self) -> serde_json::Value {
        serde_json::json!({
            "size": self.size, "ready": self.ready,
            "desc": self.desc_table, "avail": self.avail_ring, "used": self.used_ring,
            "last_avail": self.last_avail_idx, "used_idx": self.used_idx,
        })
    }

    pub fn restore(&mut self, saved: &serde_json::Value) -> anyhow::Result<()> {
        let n = |key: &str| saved[key].as_u64().ok_or_else(|| anyhow::anyhow!("a saved queue has no {key}"));
        let size = n("size")? as u16;
        anyhow::ensure!(size <= self.max_size, "a saved queue of {size} entries does not fit one of {}", self.max_size);
        self.size = size;
        self.ready = saved["ready"].as_bool().unwrap_or(false);
        self.desc_table = n("desc")?;
        self.avail_ring = n("avail")?;
        self.used_ring = n("used")?;
        self.last_avail_idx = n("last_avail")? as u16;
        self.used_idx = n("used_idx")? as u16;
        self.signalled = None;
        Ok(())
    }

    /// Whether the driver has put a buffer in the queue that has not been
    /// taken yet. Looking does not take it.
    pub fn has_avail(&self, mem: &GuestMemory) -> bool {
        self.ready && self.read_avail_idx(mem).is_some_and(|idx| idx != self.last_avail_idx)
    }

    /// Tell the driver whether it has to say so when it puts a buffer in
    /// this queue (VRING_USED_F_NO_NOTIFY). While the device is at work on
    /// the queue it will see the buffer by itself, and each notification
    /// costs the machine a trip out to the monitor. Whoever turns it back
    /// on must look at the queue once more afterwards: a buffer put in
    /// between was not announced. Nothing is written for a queue the
    /// driver has not set up.
    ///
    /// With the event index there is no flag: the driver notifies when it
    /// goes past the index written after the used ring. Left where it
    /// was, that index is behind and the driver stays silent; to be told
    /// again it is set to the next buffer not yet taken.
    pub fn quiet(&self, mem: &GuestMemory, quiet: bool) {
        if self.used_ring == 0 || !self.ready { return; }
        if self.event_idx {
            if quiet { return; }
            let _ = mem.write_slice(&self.last_avail_idx.to_le_bytes(), self.used_ring + 4 + self.size as u64 * 8);
        } else {
            let _ = mem.write_slice(&(quiet as u16).to_le_bytes(), self.used_ring);
        }
        // The driver writes its index and then reads this flag; this side
        // writes the flag and then reads the index. Neither may be
        // reordered past the other, or both could miss.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether to interrupt the driver for the buffers given back since
    /// this was last asked. Without the event index that is
    /// [`Self::wants_interrupt`]. With it, the driver has written after
    /// its available ring the used index it waits for, and it is
    /// interrupted only if the buffers given back since the last time
    /// went past that one.
    pub fn should_interrupt(&mut self, mem: &GuestMemory) -> bool {
        if !self.event_idx {
            return self.wants_interrupt(mem);
        }
        let new = self.used_idx;
        let old = self.signalled.replace(new);
        let Some(old) = old else { return true };
        let Ok(bytes) = mem.read_slice(self.avail_ring + 4 + self.size as u64 * 2, 2) else { return true };
        let waited_for = u16::from_le_bytes([bytes[0], bytes[1]]);
        // vring_need_event of the specification, in arithmetic that wraps.
        new.wrapping_sub(waited_for).wrapping_sub(1) < new.wrapping_sub(old)
    }

    /// Whether the driver wants to be interrupted when buffers come back.
    /// It says no (VRING_AVAIL_F_NO_INTERRUPT) while it is already at work
    /// on the queue; it looks again by itself before it stops.
    pub fn wants_interrupt(&self, mem: &GuestMemory) -> bool {
        if self.avail_ring == 0 {
            return true;
        }
        mem.read_slice(self.avail_ring, 2).map_or(true, |flags| flags[0] & 1 == 0)
    }

    /// Returns the next available descriptor chain head, if any.
    pub fn next_avail(&mut self, mem: &GuestMemory) -> Option<u16> {
        // Not before the driver says the queue is set up. Its three
        // addresses arrive one half at a time; a queue looked at between
        // two of those writes is at an address that is not a ring at all,
        // and what is read there as "available" is whatever lies there.
        if !self.ready {
            return None;
        }
        let avail_idx = self.read_avail_idx(mem)?;
        if self.last_avail_idx == avail_idx {
            return None; // no new descriptors
        }
        let ring_idx = self.last_avail_idx % self.size;
        let desc_idx = self.read_avail_ring_entry(mem, ring_idx)?;
        self.last_avail_idx = self.last_avail_idx.wrapping_add(1);
        Some(desc_idx)
    }

    /// Read a full descriptor chain starting at `head`.
    pub fn read_chain(&self, mem: &GuestMemory, head: u16) -> Vec<Descriptor> {
        let mut chain = Vec::new();
        let mut idx = head;
        loop {
            let desc = match self.read_desc(mem, idx) {
                Some(d) => d,
                None    => break,
            };
            chain.push(desc);
            // A chain can never be longer than the queue; anything more is a loop.
            if desc.flags & VIRTQ_DESC_F_NEXT == 0 || chain.len() >= self.size as usize {
                break;
            }
            idx = desc.next;
        }
        chain
    }

    /// Put back the last `n` chains taken with [`next_avail`] and not
    /// used: they will be taken again, in the same order.
    pub fn give_back(&mut self, n: u16) {
        self.last_avail_idx = self.last_avail_idx.wrapping_sub(n);
    }

    /// Hand several chains back at once: the driver sees all of them or
    /// none. A frame spread over several buffers needs that, since its
    /// first buffer says how many follow.
    pub fn add_used_many(&mut self, mem: &GuestMemory, chains: &[(u16, u32)]) -> bool {
        if self.used_ring == 0 || !self.ready { return false; }
        for (i, (head, len)) in chains.iter().enumerate() {
            let ring_idx = self.used_idx.wrapping_add(i as u16) % self.size;
            let at = self.used_ring + 4 + ring_idx as u64 * 8;
            let _ = mem.write_slice(&(*head as u32).to_le_bytes(), at);
            let _ = mem.write_slice(&len.to_le_bytes(), at + 4);
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        self.used_idx = self.used_idx.wrapping_add(chains.len() as u16);
        let _ = mem.write_slice(&self.used_idx.to_le_bytes(), self.used_ring + 2);
        true
    }

    /// Mark descriptor chain as used, notify guest.
    pub fn add_used(&mut self, mem: &GuestMemory, head: u16, len: u32) -> bool {
        if self.used_ring == 0 || !self.ready { return false; }
        let ring_idx = self.used_idx % self.size;
        let elem_offset = self.used_ring
            + 4 // flags(2) + idx(2)
            + ring_idx as u64 * 8;

        // Write used element: id(4) + len(4)
        let _ = mem.write_slice(&(head as u32).to_le_bytes(), elem_offset);
        let _ = mem.write_slice(&len.to_le_bytes(), elem_offset + 4);

        self.used_idx = self.used_idx.wrapping_add(1);
        // Update used ring idx
        let _ = mem.write_slice(&self.used_idx.to_le_bytes(), self.used_ring + 2);
        true
    }

    // -- Private helpers ---------------------------------------------------

    fn read_avail_idx(&self, mem: &GuestMemory) -> Option<u16> {
        if self.avail_ring == 0 { return None; }
        let bytes = mem.read_slice(self.avail_ring + 2, 2).ok()?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_avail_ring_entry(&self, mem: &GuestMemory, ring_idx: u16) -> Option<u16> {
        let offset = self.avail_ring + 4 + ring_idx as u64 * 2;
        let bytes = mem.read_slice(offset, 2).ok()?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_desc(&self, mem: &GuestMemory, idx: u16) -> Option<Descriptor> {
        if self.desc_table == 0 || idx >= self.size { return None; }
        let offset = self.desc_table + idx as u64 * 16;
        let bytes = mem.read_slice(offset, 16).ok()?;
        Some(Descriptor {
            addr:  u64::from_le_bytes(bytes[0..8].try_into().ok()?),
            len:   u32::from_le_bytes(bytes[8..12].try_into().ok()?),
            flags: u16::from_le_bytes(bytes[12..14].try_into().ok()?),
            next:  u16::from_le_bytes(bytes[14..16].try_into().ok()?),
        })
    }
}
