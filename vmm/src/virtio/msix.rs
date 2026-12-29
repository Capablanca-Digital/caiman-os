//! virtio/msix.rs -- interrupts by message (MSI-X) for a virtio PCI device
//!
//! With INTx the device raises a line, the guest takes the interrupt, reads
//! the ISR register to learn why (one more trip out to the monitor, and
//! the read is what lowers the line) and only then looks at its queues. By
//! message each queue has its own vector: the interrupt itself says which
//! queue, nothing is read, nothing is lowered.
//!
//! The table is the guest's: for each vector, where to send the message
//! (address) and what it says (data), and whether it is masked. The
//! transport (`pci.rs`) keeps it up to date from what the guest writes;
//! the device's data plane asks for "the interrupt of queue N" and the
//! message goes straight to KVM (KVM_SIGNAL_MSI). A masked vector's
//! interrupt is remembered and sent when it is unmasked.

use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

pub const NO_VECTOR: u16 = 0xFFFF;
/// Bytes of one table entry: address low, address high, data, control.
const ENTRY: usize = 16;
/// _IOW(KVMIO, 0xa5, struct kvm_msi)
const KVM_SIGNAL_MSI: libc::c_ulong = 0x4020_AEA5;

#[repr(C)]
#[derive(Default)]
struct KvmMsi {
    address_lo: u32,
    address_hi: u32,
    data: u32,
    flags: u32,
    devid: u32,
    pad: [u8; 12],
}

/// How many devices of this machine show the guest an MSI-X table. A
/// monitor that does not know of it cannot take such a machine: the guest
/// may be counting on its vectors, or start to at any moment.
static SHOWN: AtomicU32 = AtomicU32::new(0);

/// Whether any device of this machine has an MSI-X table.
pub fn any_shown() -> bool {
    SHOWN.load(Ordering::Acquire) > 0
}

pub struct Msix {
    vm: RawFd,
    inner: Mutex<Inner>,
}

struct Inner {
    /// The guest can see the table (false once a machine saved by a
    /// monitor without it has been put back here).
    shown: bool,
    /// The guest turned MSI-X on (bit 15 of the capability's control).
    enabled: bool,
    /// Every vector masked at once (bit 14).
    all_masked: bool,
    table: Vec<u8>,
    pending: Vec<bool>,
    /// The vector the driver gave each queue.
    queue_vector: Vec<u16>,
    /// The vector for changes of the device's configuration (none happen).
    config_vector: u16,
    /// Messages sent, for the tests and the counters.
    sent: u64,
}

impl Msix {
    /// For a device with `queues` queues: one vector each and one for the
    /// configuration. `vm` is the KVM machine the messages go to.
    pub fn new(vm: RawFd, queues: usize) -> Self {
        SHOWN.fetch_add(1, Ordering::AcqRel);
        let vectors = queues + 1;
        let mut table = vec![0u8; vectors * ENTRY];
        // Every vector starts masked, as the specification has it.
        for v in 0..vectors {
            table[v * ENTRY + 12] = 1;
        }
        Self {
            vm,
            inner: Mutex::new(Inner {
                shown: true,
                enabled: false,
                all_masked: false,
                table,
                pending: vec![false; vectors],
                queue_vector: vec![NO_VECTOR; queues],
                config_vector: NO_VECTOR,
                sent: 0,
            }),
        }
    }

    pub fn vectors(&self) -> usize {
        self.inner.lock().unwrap().pending.len()
    }

    pub fn shown(&self) -> bool {
        self.inner.lock().unwrap().shown
    }

    /// The machine was saved by a monitor that showed no table: neither
    /// does this device from now on.
    pub fn retire(&self) {
        let mut i = self.inner.lock().unwrap();
        if i.shown {
            i.shown = false;
            i.enabled = false;
            SHOWN.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Whether interrupts go by message now. While they do, the device
    /// must not raise its INTx line.
    pub fn enabled(&self) -> bool {
        let i = self.inner.lock().unwrap();
        i.shown && i.enabled
    }

    /// What the guest wrote in the capability's control word.
    pub fn set_control(&self, enabled: bool, all_masked: bool) {
        let mut i = self.inner.lock().unwrap();
        if !i.shown {
            return;
        }
        i.enabled = enabled;
        i.all_masked = all_masked;
        self.send_what_waited(&mut i);
    }

    pub fn queue_vector(&self, queue: usize) -> u16 {
        self.inner.lock().unwrap().queue_vector.get(queue).copied().unwrap_or(NO_VECTOR)
    }

    /// The driver gives a queue its vector. One that does not exist is
    /// not taken, and the driver reads NO_VECTOR back.
    pub fn set_queue_vector(&self, queue: usize, vector: u16) {
        let mut i = self.inner.lock().unwrap();
        let vector = if (vector as usize) < i.pending.len() { vector } else { NO_VECTOR };
        if let Some(v) = i.queue_vector.get_mut(queue) {
            *v = vector;
        }
    }

    pub fn config_vector(&self) -> u16 {
        self.inner.lock().unwrap().config_vector
    }

    pub fn set_config_vector(&self, vector: u16) {
        let mut i = self.inner.lock().unwrap();
        i.config_vector = if (vector as usize) < i.pending.len() { vector } else { NO_VECTOR };
    }

    /// The driver reset the device: no queue has a vector any more. The
    /// table is the bus's, not the device's, and stays.
    pub fn forget_vectors(&self) {
        let mut i = self.inner.lock().unwrap();
        i.queue_vector.iter_mut().for_each(|v| *v = NO_VECTOR);
        i.config_vector = NO_VECTOR;
        i.pending.iter_mut().for_each(|p| *p = false);
    }

    /// Interrupt the guest for `queue`. False if interrupts do not go by
    /// message (the caller raises INTx instead); true if they do, whether
    /// the message went, waits for its vector to be unmasked, or the
    /// driver gave the queue no vector (then it wants none).
    pub fn interrupt_queue(&self, queue: usize) -> bool {
        let mut i = self.inner.lock().unwrap();
        if !(i.shown && i.enabled) {
            return false;
        }
        let vector = i.queue_vector.get(queue).copied().unwrap_or(NO_VECTOR);
        self.fire(&mut i, vector);
        true
    }

    fn masked(i: &Inner, vector: usize) -> bool {
        i.all_masked || i.table[vector * ENTRY + 12] & 1 != 0
    }

    fn fire(&self, i: &mut Inner, vector: u16) {
        let v = vector as usize;
        if v >= i.pending.len() {
            return;
        }
        if Self::masked(i, v) {
            i.pending[v] = true;
            return;
        }
        let word = |at: usize| u32::from_le_bytes(i.table[v * ENTRY + at..v * ENTRY + at + 4].try_into().unwrap());
        let msi = KvmMsi { address_lo: word(0), address_hi: word(4), data: word(8), ..Default::default() };
        // SAFETY: the ioctl reads one kvm_msi from a valid pointer.
        let rc = unsafe { libc::ioctl(self.vm, KVM_SIGNAL_MSI as _, &msi as *const KvmMsi) };
        i.sent += 1;
        // A message KVM does not take is an interrupt the guest never
        // gets: said once, not once per frame.
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if rc < 0 && self.vm >= 0 && !SAID.swap(true, Ordering::AcqRel) {
            tracing::warn!("msix: KVM did not take the message of vector {v} (address {:#x}, data {:#x}): {}", msi.address_lo, msi.data, std::io::Error::last_os_error());
        }
    }

    fn send_what_waited(&self, i: &mut Inner) {
        if !i.enabled {
            return;
        }
        for v in 0..i.pending.len() {
            if i.pending[v] && !Self::masked(i, v) {
                i.pending[v] = false;
                self.fire(i, v as u16);
            }
        }
    }

    /// The guest reads the table, `offset` from its start.
    pub fn table_read(&self, offset: usize, data: &mut [u8]) {
        let i = self.inner.lock().unwrap();
        for (n, b) in data.iter_mut().enumerate() {
            *b = if i.shown { i.table.get(offset + n).copied().unwrap_or(0) } else { 0 };
        }
    }

    /// The guest writes the table. Unmasking a vector sends what waited.
    pub fn table_write(&self, offset: usize, data: &[u8]) {
        let mut i = self.inner.lock().unwrap();
        if !i.shown {
            return;
        }
        for (n, b) in data.iter().enumerate() {
            let at = offset + n;
            if at < i.table.len() {
                // Of the control word only the mask bit exists.
                i.table[at] = match at % ENTRY { 12 => b & 1, 13..=15 => 0, _ => *b };
            }
        }
        self.send_what_waited(&mut i);
    }

    /// The guest reads which vectors have an interrupt waiting.
    pub fn pending_read(&self, offset: usize, data: &mut [u8]) {
        let i = self.inner.lock().unwrap();
        let mut bits = [0u8; 8];
        if i.shown {
            for (v, p) in i.pending.iter().enumerate() {
                if *p {
                    bits[v / 8] |= 1 << (v % 8);
                }
            }
        }
        for (n, b) in data.iter_mut().enumerate() {
            *b = bits.get(offset + n).copied().unwrap_or(0);
        }
    }

    pub fn sent(&self) -> u64 {
        self.inner.lock().unwrap().sent
    }

    pub fn saved(&self) -> serde_json::Value {
        let i = self.inner.lock().unwrap();
        serde_json::json!({
            "table": i.table.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pending": i.pending,
            "queue_vector": i.queue_vector,
            "config_vector": i.config_vector,
        })
    }

    /// Put back what `saved` gave. Whether it is on comes from the
    /// device's configuration (`set_control`), which the caller restores.
    pub fn restore(&self, saved: &serde_json::Value) -> anyhow::Result<()> {
        let mut i = self.inner.lock().unwrap();
        let text = saved["table"].as_str().filter(|t| t.len() == i.table.len() * 2)
            .ok_or_else(|| anyhow::anyhow!("a saved MSI-X table is missing or of another size"))?;
        for n in 0..i.table.len() {
            i.table[n] = u8::from_str_radix(&text[n * 2..n * 2 + 2], 16)?;
        }
        let vectors = i.pending.len();
        let vector = |v: &serde_json::Value| -> u16 {
            v.as_u64().filter(|v| (*v as usize) < vectors).map_or(NO_VECTOR, |v| v as u16)
        };
        if let Some(given) = saved["queue_vector"].as_array() {
            anyhow::ensure!(given.len() == i.queue_vector.len(), "a saved MSI-X device has vectors for {} queues and this one has {}", given.len(), i.queue_vector.len());
            for (mine, theirs) in i.queue_vector.iter_mut().zip(given) {
                *mine = vector(theirs);
            }
        }
        i.config_vector = vector(&saved["config_vector"]);
        if let Some(given) = saved["pending"].as_array() {
            for (mine, theirs) in i.pending.iter_mut().zip(given) {
                *mine = theirs.as_bool().unwrap_or(false);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table as a driver leaves it: every vector with an address and
    /// its number as data, unmasked.
    fn set_up(m: &Msix) {
        for v in 0..m.vectors() {
            let mut e = Vec::new();
            e.extend(0xFEE0_0000u32.to_le_bytes());
            e.extend(0u32.to_le_bytes());
            e.extend((0x40 + v as u32).to_le_bytes());
            e.extend(0u32.to_le_bytes());
            m.table_write(v * ENTRY, &e);
        }
    }

    #[test]
    fn nothing_goes_by_message_until_the_guest_turns_it_on() {
        let m = Msix::new(-1, 2);
        assert_eq!(m.vectors(), 3, "one for each queue and one for the configuration");
        set_up(&m);
        m.set_queue_vector(0, 1);
        assert!(!m.interrupt_queue(0), "off: the caller raises the line");
        m.set_control(true, false);
        assert!(m.interrupt_queue(0));
        assert_eq!(m.sent(), 1);
    }

    #[test]
    fn a_queue_without_a_vector_wants_no_interrupt() {
        let m = Msix::new(-1, 2);
        set_up(&m);
        m.set_control(true, false);
        assert!(m.interrupt_queue(1), "by message, so not by the line either");
        assert_eq!(m.sent(), 0);
        m.set_queue_vector(1, 7);
        assert_eq!(m.queue_vector(1), NO_VECTOR, "a vector that does not exist is not taken");
        m.set_queue_vector(1, 2);
        assert_eq!(m.queue_vector(1), 2);
    }

    #[test]
    fn what_a_masked_vector_missed_is_sent_when_it_is_unmasked() {
        let m = Msix::new(-1, 2);
        m.set_control(true, false);
        m.set_queue_vector(0, 1);
        // Never set up: every vector starts masked.
        assert!(m.interrupt_queue(0));
        assert!(m.interrupt_queue(0));
        assert_eq!(m.sent(), 0);
        let mut bits = [0u8; 1];
        m.pending_read(0, &mut bits);
        assert_eq!(bits[0], 0b010, "it waits, and the guest can see that it does");
        set_up(&m);
        assert_eq!(m.sent(), 1, "once, however many times it was missed");
        m.pending_read(0, &mut bits);
        assert_eq!(bits[0], 0);
        // All at once.
        m.set_control(true, true);
        m.interrupt_queue(0);
        assert_eq!(m.sent(), 1);
        m.set_control(true, false);
        assert_eq!(m.sent(), 2);
    }

    #[test]
    fn it_comes_back_as_it_was_saved() {
        let a = Msix::new(-1, 2);
        set_up(&a);
        a.set_queue_vector(0, 1);
        a.set_queue_vector(1, 2);
        a.set_config_vector(0);
        let b = Msix::new(-1, 2);
        b.restore(&a.saved()).unwrap();
        b.set_control(true, false);
        assert_eq!((b.queue_vector(0), b.queue_vector(1), b.config_vector()), (1, 2, 0));
        let mut entry = [0u8; 16];
        b.table_read(2 * ENTRY, &mut entry);
        assert_eq!(entry[8], 0x42);
        assert!(b.interrupt_queue(1));
        assert_eq!(b.sent(), 1);
        // The driver resets the device: the vectors go, the table stays.
        b.forget_vectors();
        assert_eq!(b.queue_vector(0), NO_VECTOR);
        b.table_read(2 * ENTRY, &mut entry);
        assert_eq!(entry[8], 0x42);
    }

    #[test]
    fn a_device_put_back_from_a_monitor_without_it_shows_no_table() {
        let m = Msix::new(-1, 2);
        set_up(&m);
        m.set_control(true, false);
        m.retire();
        assert!(!m.enabled());
        assert!(!m.interrupt_queue(0), "by the line, as that machine knows it");
        let mut entry = [0xAAu8; 16];
        m.table_read(0, &mut entry);
        assert_eq!(entry, [0u8; 16]);
    }
}
