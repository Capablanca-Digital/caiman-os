//! virtio/pci.rs -- virtio over PCI, modern (virtio 1.x) interface.
//
// The same device state that the MMIO transport drives (BlkState, NetState)
// can sit behind this transport instead: a stock distro kernel has no way to
// learn about virtio-mmio devices on x86, but it finds these by enumeration.
//
// One 16 KiB memory BAR, split in four pages that the vendor capabilities
// point at:
//
//   0x0000  common configuration (features, status, queue setup)
//   0x1000  ISR status (read clears)
//   0x2000  device-specific configuration
//   0x3000  queue notification (the value written is the queue index)
//
// Interrupts: INTx, level-triggered, through a KVM irqfd with a resample fd.
// KVM holds the line up until the guest's EOI, then tells us; if the device
// still has something pending the line is raised again. A plain irqfd pulse
// on a level-triggered pin loses an interrupt whenever a completion lands
// while the guest is still inside its handler.
// A device may also offer MSI-X (`msix.rs`; the network card does): a
// driver that turns it on gets a message per queue and the line stays low.

use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use kvm_ioctls::VmFd;
use vmm_sys_util::eventfd::EventFd;

use super::queue::Virtqueue;
use crate::device::pci::{PciConfig, PciDevice};

const VIRTIO_PCI_VENDOR: u16 = 0x1AF4;
const VIRTIO_PCI_DEVICE_BASE: u16 = 0x1040; // modern: 0x1040 + virtio device type
const PCI_CAP_VENDOR: u8 = 0x09;

const CAP_COMMON: u8 = 1;
const CAP_NOTIFY: u8 = 2;
const CAP_ISR: u8 = 3;
const CAP_DEVICE: u8 = 4;

const BAR_SIZE: u32 = 0x4000;
const COMMON_OFFSET: u32 = 0x0000;
const ISR_OFFSET: u32 = 0x1000;
const DEVICE_OFFSET: u32 = 0x2000;
const NOTIFY_OFFSET: u32 = 0x3000;
const COMMON_LEN: usize = 0x38;

const NO_VECTOR: u16 = 0xFFFF;
const PCI_CAP_MSIX: u8 = 0x11;
/// The MSI-X table and its pending bits live in the page of the common
/// configuration, past it: the BAR keeps the size it always had, so a
/// machine saved by a monitor without MSI-X fits back as it was.
const MSIX_TABLE_OFFSET: u32 = 0x0800;
const MSIX_PENDING_OFFSET: u32 = 0x0C00;

/// What a virtio device exposes to a transport.
pub trait VirtioDeviceState: Send {
    /// Virtio device type (1 = network, 2 = block).
    fn device_type(&self) -> u16;
    fn features(&self) -> u64;
    /// What the driver has taken of them, each time it says, when a saved
    /// device is brought back, and nothing (0) at a reset.
    fn agreed(&mut self, _features: u64) {}
    fn queues(&mut self) -> &mut [Virtqueue];
    fn status(&self) -> u8;
    /// Writing 0 resets the device.
    fn set_status(&mut self, status: u8);
    /// Pending interrupt causes (bit 0: used ring updated).
    fn irq_status(&mut self) -> &mut u32;
    /// Device-specific configuration space.
    fn device_config(&self) -> Vec<u8>;
}

pub struct VirtioPciDevice {
    config: PciConfig,
    state: Arc<Mutex<dyn VirtioDeviceState>>,
    /// Woken on queue notification; devices that poll their queues have none.
    kick: Option<EventFd>,
    /// A network card: what it does is counted (`net::counts`).
    network: bool,
    /// Interrupts by message, for the devices that have them, and where
    /// their capability is in the configuration space.
    msix: Option<(Arc<super::msix::Msix>, usize)>,
    device_feature_select: u32,
    driver_feature_select: u32,
    driver_features: u64,
    queue_select: u16,
}

impl VirtioPciDevice {
    /// `class` is the PCI (class, subclass) the device shows up as.
    pub fn new(state: Arc<Mutex<dyn VirtioDeviceState>>, class: (u8, u8), kick: Option<EventFd>) -> Self {
        Self::with_msix(state, class, kick, None)
    }

    /// The same, with interrupts by message on offer besides INTx.
    pub fn with_msix(state: Arc<Mutex<dyn VirtioDeviceState>>, class: (u8, u8), kick: Option<EventFd>, msix: Option<Arc<super::msix::Msix>>) -> Self {
        let device_type = state.lock().unwrap().device_type();
        let mut config = PciConfig::new(VIRTIO_PCI_VENDOR, VIRTIO_PCI_DEVICE_BASE + device_type, 1, (class.0, class.1, 0));
        // Non-transitional devices carry a subsystem ID of 0x40 or above;
        // edk2's virtio 1.0 driver refuses to bind otherwise.
        config.set_subsystem(VIRTIO_PCI_VENDOR, 0x40 + device_type);
        config.set_interrupt_pin_a();
        config.set_memory_bar0(BAR_SIZE);

        let device_cfg_len = state.lock().unwrap().device_config().len() as u32;
        config.add_capability(PCI_CAP_VENDOR, &virtio_cap(CAP_COMMON, COMMON_OFFSET, COMMON_LEN as u32, None));
        config.add_capability(PCI_CAP_VENDOR, &virtio_cap(CAP_ISR, ISR_OFFSET, 1, None));
        config.add_capability(PCI_CAP_VENDOR, &virtio_cap(CAP_DEVICE, DEVICE_OFFSET, device_cfg_len, None));
        // notify_off_multiplier = 0: every queue notifies at the same address.
        config.add_capability(PCI_CAP_VENDOR, &virtio_cap(CAP_NOTIFY, NOTIFY_OFFSET, 4, Some(0)));
        // Last in the list: a machine saved without it has the same
        // configuration space up to here.
        let msix = msix.map(|m| {
            let mut body = Vec::new();
            body.extend_from_slice(&(m.vectors() as u16 - 1).to_le_bytes()); // control: table size less one
            body.extend_from_slice(&MSIX_TABLE_OFFSET.to_le_bytes()); // in BAR 0
            body.extend_from_slice(&MSIX_PENDING_OFFSET.to_le_bytes());
            let at = config.add_capability(PCI_CAP_MSIX, &body);
            config.make_writable(at + 3, 0xC0); // enable, mask all
            (m, at)
        });

        Self {
            config,
            state,
            kick,
            network: class.0 == 0x02,
            msix,
            device_feature_select: 0,
            driver_feature_select: 0,
            driver_features: 0,
            queue_select: 0,
        }
    }

    /// Pass on to the MSI-X table what the capability's control word
    /// says now: on or off, all masked or not.
    fn tell_msix(&self) {
        if let Some((m, at)) = &self.msix {
            let control = self.config.byte(at + 3);
            m.set_control(control & 0x80 != 0, control & 0x40 != 0);
        }
    }

    fn common_read(&self, offset: usize, data: &mut [u8]) {
        let mut st = self.state.lock().unwrap();
        let features = st.features();
        let status = st.status();
        let num_queues = st.queues().len() as u16;
        let mut r = [0u8; COMMON_LEN];
        let half = |v: u64, sel: u32| -> u32 {
            match sel { 0 => v as u32, 1 => (v >> 32) as u32, _ => 0 }
        };
        r[0x00..0x04].copy_from_slice(&self.device_feature_select.to_le_bytes());
        r[0x04..0x08].copy_from_slice(&half(features, self.device_feature_select).to_le_bytes());
        r[0x08..0x0C].copy_from_slice(&self.driver_feature_select.to_le_bytes());
        r[0x0C..0x10].copy_from_slice(&half(self.driver_features, self.driver_feature_select).to_le_bytes());
        let msix = self.msix.as_ref().map(|(m, _)| m);
        r[0x10..0x12].copy_from_slice(&msix.map_or(NO_VECTOR, |m| m.config_vector()).to_le_bytes());
        r[0x12..0x14].copy_from_slice(&num_queues.to_le_bytes());
        r[0x14] = status;
        r[0x15] = 0; // config_generation: the device config never changes
        r[0x16..0x18].copy_from_slice(&self.queue_select.to_le_bytes());
        if let Some(q) = st.queues().get(self.queue_select as usize) {
            r[0x18..0x1A].copy_from_slice(&q.size.to_le_bytes());
            r[0x1A..0x1C].copy_from_slice(&msix.map_or(NO_VECTOR, |m| m.queue_vector(self.queue_select as usize)).to_le_bytes());
            r[0x1C..0x1E].copy_from_slice(&(q.ready as u16).to_le_bytes());
            // queue_notify_off stays 0
            r[0x20..0x28].copy_from_slice(&q.desc_table.to_le_bytes());
            r[0x28..0x30].copy_from_slice(&q.avail_ring.to_le_bytes());
            r[0x30..0x38].copy_from_slice(&q.used_ring().to_le_bytes());
        } // a queue that does not exist reads as size 0
        copy_from(&r, offset, data);
    }

    fn common_write(&mut self, offset: usize, data: &[u8]) {
        let val = le_value(data);
        let mut st = self.state.lock().unwrap();
        match offset {
            0x00 => self.device_feature_select = val,
            0x08 => self.driver_feature_select = val,
            0x0C => {
                match self.driver_feature_select {
                    0 => self.driver_features = (self.driver_features & !0xFFFF_FFFF) | val as u64,
                    1 => self.driver_features = (self.driver_features & 0xFFFF_FFFF) | (val as u64) << 32,
                    _ => {}
                }
                // Only what was offered can be agreed on.
                let offered = st.features();
                st.agreed(self.driver_features & offered);
            }
            0x14 if val as u8 == 0 => {
                st.set_status(0);
                self.driver_features = 0;
                self.queue_select = 0;
                st.agreed(0);
                if let Some((m, _)) = &self.msix { m.forget_vectors(); }
            }
            0x10 => { if let Some((m, _)) = &self.msix { m.set_config_vector(val as u16); } }
            0x1A => { if let Some((m, _)) = &self.msix { m.set_queue_vector(self.queue_select as usize, val as u16); } }
            0x14 => st.set_status(val as u8),
            0x16 => self.queue_select = val as u16,
            _ => {
                let Some(q) = st.queues().get_mut(self.queue_select as usize) else { return };
                match offset {
                    0x18 => q.set_size(val as u16),
                    0x1C => q.ready = val != 0,
                    0x20 => q.desc_table = with_half(q.desc_table, val, false),
                    0x24 => q.desc_table = with_half(q.desc_table, val, true),
                    0x28 => q.avail_ring = with_half(q.avail_ring, val, false),
                    0x2C => q.avail_ring = with_half(q.avail_ring, val, true),
                    0x30 => q.set_used_ring_addr(with_half(q.used_ring(), val, false)),
                    0x34 => q.set_used_ring_addr(with_half(q.used_ring(), val, true)),
                    _ => {} // read-only fields
                }
            }
        }
    }
}

impl PciDevice for VirtioPciDevice {
    fn config(&self) -> &PciConfig { &self.config }
    fn config_mut(&mut self) -> &mut PciConfig { &mut self.config }

    fn config_written(&mut self) {
        self.tell_msix();
    }

    fn saved(&self) -> Option<serde_json::Value> {
        let mut state = self.state.lock().unwrap();
        let msix = self.msix.as_ref().filter(|(m, _)| m.shown()).map(|(m, _)| m.saved());
        Some(serde_json::json!({
            "msix": msix,
            "config": self.config.saved(),
            "type": state.device_type(),
            "device_feature_select": self.device_feature_select,
            "driver_feature_select": self.driver_feature_select,
            "driver_features": self.driver_features,
            "queue_select": self.queue_select,
            "status": state.status(),
            "irq_status": *state.irq_status(),
            "queues": state.queues().iter().map(Virtqueue::saved).collect::<Vec<_>>(),
        }))
    }

    fn restore(&mut self, saved: &serde_json::Value) -> anyhow::Result<()> {
        let mut state = self.state.lock().unwrap();
        anyhow::ensure!(saved["type"].as_u64() == Some(state.device_type() as u64), "the saved machine had a virtio device of type {} here and this one has type {}", saved["type"], state.device_type());
        self.config.restore(&saved["config"])?;
        self.device_feature_select = saved["device_feature_select"].as_u64().unwrap_or(0) as u32;
        self.driver_feature_select = saved["driver_feature_select"].as_u64().unwrap_or(0) as u32;
        self.driver_features = saved["driver_features"].as_u64().unwrap_or(0);
        // What the driver is said to count on and this monitor does not
        // offer cannot be served. The format of a saved machine is what
        // keeps such a one out (`virtio::net::level_needed`); this only
        // leaves word if one gets this far.
        let unknown = self.driver_features & !state.features();
        if unknown != 0 {
            tracing::warn!("a saved virtio device (type {}) agreed with its driver on features this caiman-vmm does not offer ({unknown:#x})", state.device_type());
        }
        self.queue_select = saved["queue_select"].as_u64().unwrap_or(0) as u16;
        let queues = saved["queues"].as_array().ok_or_else(|| anyhow::anyhow!("a saved virtio device has no queues"))?;
        anyhow::ensure!(queues.len() == state.queues().len(), "a saved virtio device has {} queues and this one {}", queues.len(), state.queues().len());
        // The status last: setting it to zero would reset the queues.
        for (queue, saved) in state.queues().iter_mut().zip(queues) {
            queue.restore(saved)?;
        }
        let status = saved["status"].as_u64().unwrap_or(0) as u8;
        if status != 0 {
            state.set_status(status);
        }
        *state.irq_status() = saved["irq_status"].as_u64().unwrap_or(0) as u32;
        let known = self.driver_features & state.features();
        state.agreed(known);
        drop(state);
        if let Some((m, _)) = &self.msix {
            match saved.get("msix").filter(|s| !s.is_null()) {
                Some(theirs) => m.restore(theirs)?,
                // Saved by a monitor that showed no table: the guest knows
                // nothing of one (the configuration space just put back
                // does not list it) and gets its interrupts by the line.
                None => m.retire(),
            }
        }
        self.tell_msix();
        Ok(())
    }

    fn bar_read(&mut self, offset: u64, data: &mut [u8]) {
        let (region, off) = ((offset as u32) & !0xFFF, (offset & 0xFFF) as usize);
        match region {
            COMMON_OFFSET if off as u32 >= MSIX_PENDING_OFFSET => match &self.msix {
                Some((m, _)) => m.pending_read(off - MSIX_PENDING_OFFSET as usize, data),
                None => data.fill(0),
            },
            COMMON_OFFSET if off as u32 >= MSIX_TABLE_OFFSET => match &self.msix {
                Some((m, _)) => m.table_read(off - MSIX_TABLE_OFFSET as usize, data),
                None => data.fill(0),
            },
            COMMON_OFFSET => self.common_read(off, data),
            ISR_OFFSET => {
                data.fill(0);
                if off == 0 {
                    if self.network { super::net::counts::add(&super::net::counts::ISR_READS, 1); }
                    let mut st = self.state.lock().unwrap();
                    data[0] = *st.irq_status() as u8;
                    *st.irq_status() = 0; // reading the ISR acknowledges it
                }
            }
            DEVICE_OFFSET => {
                let cfg = self.state.lock().unwrap().device_config();
                copy_from(&cfg, off, data);
            }
            _ => data.fill(0),
        }
    }

    fn bar_write(&mut self, offset: u64, data: &[u8]) {
        let (region, off) = ((offset as u32) & !0xFFF, (offset & 0xFFF) as usize);
        match region {
            COMMON_OFFSET if off as u32 >= MSIX_PENDING_OFFSET => {}
            COMMON_OFFSET if off as u32 >= MSIX_TABLE_OFFSET => {
                if let Some((m, _)) = &self.msix { m.table_write(off - MSIX_TABLE_OFFSET as usize, data); }
            }
            COMMON_OFFSET => self.common_write(off, data),
            NOTIFY_OFFSET => {
                if self.network { super::net::counts::add(&super::net::counts::NOTIFIED, 1); }
                if let Some(kick) = &self.kick {
                    let _ = kick.write(1);
                }
            }
            _ => {} // ISR and device config are read-only
        }
    }
}

/// Register `irqfd` as a level-triggered interrupt on `gsi` and keep the
/// line asserted for as long as the device reports something pending.
pub fn register_intx(vm_fd: &VmFd, irqfd: &EventFd, gsi: u32, state: Arc<Mutex<dyn VirtioDeviceState>>) -> Result<()> {
    let resample = EventFd::new(0).context("resample eventfd")?;
    vm_fd.register_irqfd_with_resample(irqfd, &resample, gsi)
        .map_err(|e| anyhow::anyhow!("KVM_IRQFD (resample) gsi {gsi}: {e}"))?;
    let irqfd = irqfd.try_clone().context("clone irqfd")?;
    thread::Builder::new()
        .name(format!("intx-{gsi}"))
        .spawn(move || {
            // Each read is one guest EOI on this line, after which KVM has
            // lowered it. Raise it again if work arrived in the meantime.
            while resample.read().is_ok() {
                if *state.lock().unwrap().irq_status() != 0 {
                    let _ = irqfd.write(1);
                }
            }
        })
        .context("spawning INTx resample thread")?;
    Ok(())
}

/// Body of a virtio vendor capability (struct virtio_pci_cap after the
/// generic id/next bytes): cap_len, cfg_type, bar, id, padding, offset, length.
fn virtio_cap(cfg_type: u8, offset: u32, length: u32, notify_multiplier: Option<u32>) -> Vec<u8> {
    let len = if notify_multiplier.is_some() { 20u8 } else { 16u8 };
    let mut c = vec![len, cfg_type, 0 /* BAR 0 */, 0, 0, 0];
    c.extend_from_slice(&offset.to_le_bytes());
    c.extend_from_slice(&length.to_le_bytes());
    if let Some(m) = notify_multiplier {
        c.extend_from_slice(&m.to_le_bytes());
    }
    c
}

fn copy_from(src: &[u8], offset: usize, data: &mut [u8]) {
    for (i, b) in data.iter_mut().enumerate() {
        *b = src.get(offset + i).copied().unwrap_or(0);
    }
}

fn le_value(data: &[u8]) -> u32 {
    let mut b = [0u8; 4];
    let n = data.len().min(4);
    b[..n].copy_from_slice(&data[..n]);
    u32::from_le_bytes(b)
}

fn with_half(current: u64, val: u32, high: bool) -> u64 {
    if high {
        (current & 0xFFFF_FFFF) | (val as u64) << 32
    } else {
        (current & !0xFFFF_FFFF) | val as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::pci::testutil::{cfg_read32, cfg_write32};
    use crate::device::pci::PciHostBridge;
    use crate::virtio::blk::BlkState;
    use crate::virtio::net::NetState;

    const BAR: u64 = 0xC000_0000;
    const STATUS_FEATURES_OK: u8 = 8;

    fn bus_with_blk() -> (PciHostBridge, Arc<Mutex<BlkState>>, EventFd, u8) {
        let state = Arc::new(Mutex::new(BlkState::new(8_388_608, false, 512)));
        let kick = EventFd::new(0).unwrap();
        let dev = VirtioPciDevice::new(state.clone(), (0x01, 0x00), Some(kick.try_clone().unwrap()));
        let mut pci = PciHostBridge::new(crate::device::pci::HOST_BRIDGE_I440FX);
        let slot = pci.add_device(Box::new(dev));
        cfg_write32(&mut pci, slot, 0x10, BAR as u32);
        cfg_write32(&mut pci, slot, 0x04, 0x0006);
        (pci, state, kick, slot)
    }

    fn rd(pci: &mut PciHostBridge, off: u64, len: usize) -> u32 {
        let mut d = [0u8; 4];
        assert!(pci.mmio_read(BAR + off, &mut d[..len]));
        u32::from_le_bytes(d)
    }
    fn wr(pci: &mut PciHostBridge, off: u64, len: usize, val: u32) {
        assert!(pci.mmio_write(BAR + off, &val.to_le_bytes()[..len]));
    }

    /// Walk the capability list like the Linux driver does and return
    /// (cfg_type, bar, offset, length) for each virtio capability.
    fn virtio_caps(pci: &PciHostBridge, slot: u8) -> Vec<(u8, u8, u32, u32)> {
        let mut caps = Vec::new();
        let mut ptr = cfg_read32(pci, slot, 0x34) as u8;
        while ptr != 0 {
            let hdr = cfg_read32(pci, slot, ptr);
            if hdr as u8 == PCI_CAP_VENDOR {
                let w1 = cfg_read32(pci, slot, ptr + 4);
                caps.push(((hdr >> 24) as u8, w1 as u8, cfg_read32(pci, slot, ptr + 8), cfg_read32(pci, slot, ptr + 12)));
            }
            ptr = (hdr >> 8) as u8;
        }
        caps
    }

    #[test]
    fn identifies_as_modern_virtio_block() {
        let (pci, _, _, slot) = bus_with_blk();
        assert_eq!(cfg_read32(&pci, slot, 0x00), 0x1042_1AF4);
        assert_eq!(cfg_read32(&pci, slot, 0x08), 0x0100_0001); // class storage, revision 1
        assert_eq!(cfg_read32(&pci, slot, 0x3C) >> 8 & 0xFF, 1); // INTA
        assert_eq!(cfg_read32(&pci, slot, 0x2C), 0x0042_1AF4); // subsystem: modern, block
        let caps = virtio_caps(&pci, slot);
        let find = |t: u8| *caps.iter().find(|c| c.0 == t).expect("missing virtio capability");
        assert_eq!(find(CAP_COMMON), (CAP_COMMON, 0, 0x0000, 0x38));
        assert_eq!(find(CAP_ISR).2, 0x1000);
        assert_eq!(find(CAP_DEVICE).2, 0x2000);
        assert_eq!(find(CAP_NOTIFY).2, 0x3000);
        assert!(caps.iter().all(|c| c.2 + c.3 <= BAR_SIZE));
    }

    #[test]
    fn driver_initialisation_sequence() {
        let (mut pci, state, kick, _) = bus_with_blk();

        // Reset, then feature negotiation: VERSION_1 lives in the high word.
        wr(&mut pci, 0x14, 1, 0);
        assert_eq!(rd(&mut pci, 0x14, 1), 0);
        wr(&mut pci, 0x00, 4, 1);
        assert_eq!(rd(&mut pci, 0x04, 4), 1); // bit 32
        wr(&mut pci, 0x08, 4, 1);
        wr(&mut pci, 0x0C, 4, 1);
        wr(&mut pci, 0x14, 1, 0x0B); // ACKNOWLEDGE | DRIVER | FEATURES_OK
        assert_ne!(rd(&mut pci, 0x14, 1) as u8 & STATUS_FEATURES_OK, 0);

        // No MSI-X: both vector registers read NO_VECTOR.
        assert_eq!(rd(&mut pci, 0x10, 2), 0xFFFF);

        // Queue 0 exists and is disabled; queue 1 does not exist.
        assert_eq!(rd(&mut pci, 0x12, 2), 1);
        wr(&mut pci, 0x16, 2, 0);
        assert_eq!(rd(&mut pci, 0x18, 2), 128);
        assert_eq!(rd(&mut pci, 0x1C, 2), 0);
        wr(&mut pci, 0x16, 2, 1);
        assert_eq!(rd(&mut pci, 0x18, 2), 0);

        // Program queue 0 with addresses above 4 GiB, low half then high half.
        wr(&mut pci, 0x16, 2, 0);
        wr(&mut pci, 0x18, 2, 64);
        for (reg, addr) in [(0x20u64, 0x1_2345_6000u64), (0x28, 0x1_2345_7000), (0x30, 0x1_2345_8000)] {
            wr(&mut pci, reg, 4, addr as u32);
            wr(&mut pci, reg + 4, 4, (addr >> 32) as u32);
        }
        wr(&mut pci, 0x1C, 2, 1);
        {
            let st = state.lock().unwrap();
            assert!(st.queue.ready);
            assert_eq!(st.queue.size, 64);
            assert_eq!((st.queue.desc_table, st.queue.avail_ring, st.queue.used_ring()),
                       (0x1_2345_6000, 0x1_2345_7000, 0x1_2345_8000));
        }
        assert_eq!(rd(&mut pci, 0x1E, 2), 0); // queue_notify_off

        // Notification wakes the dataplane.
        wr(&mut pci, 0x3000, 2, 0);
        assert_eq!(kick.read().unwrap(), 1);
    }

    #[test]
    fn isr_is_read_to_clear() {
        let (mut pci, state, _, _) = bus_with_blk();
        *state.lock().unwrap().irq_status() = 1;
        assert_eq!(rd(&mut pci, 0x1000, 1), 1);
        assert_eq!(rd(&mut pci, 0x1000, 1), 0);
    }

    #[test]
    fn reset_returns_the_device_to_its_initial_state() {
        let (mut pci, state, _, _) = bus_with_blk();
        wr(&mut pci, 0x18, 2, 32);
        wr(&mut pci, 0x20, 4, 0x5000);
        wr(&mut pci, 0x1C, 2, 1);
        *state.lock().unwrap().irq_status() = 1;
        wr(&mut pci, 0x14, 1, 0x0F);
        wr(&mut pci, 0x14, 1, 0); // reset
        let mut st = state.lock().unwrap();
        assert!(!st.queue.ready);
        assert_eq!((st.queue.size, st.queue.desc_table), (128, 0));
        assert_eq!(*st.irq_status(), 0);
        assert_eq!(st.status(), 0);
    }

    /// A network card with MSI-X on a bus, its BAR placed; the bus, the
    /// table and the slot.
    fn bus_with_net(msix: bool) -> (PciHostBridge, Option<Arc<crate::virtio::msix::Msix>>, u8) {
        let net: Arc<Mutex<NetState>> = Arc::new(Mutex::new(NetState::new([2, 0, 0, 0, 0, 7])));
        let table = msix.then(|| Arc::new(crate::virtio::msix::Msix::new(-1, 2)));
        let mut pci = PciHostBridge::new(crate::device::pci::HOST_BRIDGE_I440FX);
        let slot = pci.add_device(Box::new(VirtioPciDevice::with_msix(net, (0x02, 0x00), None, table.clone())));
        cfg_write32(&mut pci, slot, 0x10, BAR as u32);
        cfg_write32(&mut pci, slot, 0x04, 0x0006);
        (pci, table, slot)
    }

    /// Where a capability is in the configuration space.
    fn cap_at(pci: &PciHostBridge, slot: u8, id: u8) -> Option<u8> {
        let mut ptr = cfg_read32(pci, slot, 0x34) as u8;
        while ptr != 0 {
            let hdr = cfg_read32(pci, slot, ptr);
            if hdr as u8 == id { return Some(ptr); }
            ptr = (hdr >> 8) as u8;
        }
        None
    }

    #[test]
    fn a_driver_sets_up_interrupts_by_message_the_way_linux_does() {
        let (mut pci, table, slot) = bus_with_net(true);
        let table = table.unwrap();
        let cap = cap_at(&pci, slot, PCI_CAP_MSIX).expect("the card lists MSI-X");
        let hdr = cfg_read32(&pci, slot, cap);
        assert_eq!((hdr >> 16) & 0x7FF, 2, "three vectors: two queues and the configuration");
        assert_eq!(cfg_read32(&pci, slot, cap + 4), 0x0800, "the table, in BAR 0");
        assert_eq!(cfg_read32(&pci, slot, cap + 8), 0x0C00, "its pending bits");
        // Nothing by message yet, and no vectors.
        assert_eq!(rd(&mut pci, 0x10, 2), 0xFFFF);
        assert!(!table.enabled());
        // On, with everything masked while the table is written.
        cfg_write32(&mut pci, slot, cap, hdr | 0xC000_0000);
        assert!(table.enabled());
        for v in 0..3u64 {
            wr(&mut pci, 0x800 + v * 16, 4, 0xFEE0_0000);
            wr(&mut pci, 0x800 + v * 16 + 4, 4, 0);
            wr(&mut pci, 0x800 + v * 16 + 8, 4, 0x30 + v as u32);
            wr(&mut pci, 0x800 + v * 16 + 12, 4, 0);
        }
        assert_eq!(rd(&mut pci, 0x800 + 2 * 16 + 8, 4), 0x32, "the table reads back");
        // The vectors: configuration 0, receive 1, send 2. Each is read back.
        wr(&mut pci, 0x10, 2, 0);
        assert_eq!(rd(&mut pci, 0x10, 2), 0);
        for q in 0..2u32 {
            wr(&mut pci, 0x16, 2, q);
            wr(&mut pci, 0x1A, 2, q + 1);
            assert_eq!(rd(&mut pci, 0x1A, 2), q + 1);
        }
        wr(&mut pci, 0x16, 2, 1);
        wr(&mut pci, 0x1A, 2, 9);
        assert_eq!(rd(&mut pci, 0x1A, 2), 0xFFFF, "a vector there is not: refused, as the driver checks");
        wr(&mut pci, 0x1A, 2, 2);
        // Still all masked: an interrupt waits.
        assert!(table.interrupt_queue(0));
        assert_eq!(table.sent(), 0);
        assert_eq!(rd(&mut pci, 0xC00, 1), 0b010);
        cfg_write32(&mut pci, slot, cap, hdr | 0x8000_0000);
        assert_eq!(table.sent(), 1, "unmasked: it goes");
        assert!(table.interrupt_queue(1));
        assert_eq!(table.sent(), 2);
        // The common configuration is still where it was.
        assert_eq!(rd(&mut pci, 0x12, 2), 2);
        // The driver resets the device: the vectors go.
        wr(&mut pci, 0x14, 1, 0);
        assert_eq!(rd(&mut pci, 0x1A, 2), 0xFFFF);
    }

    #[test]
    fn a_machine_saved_with_its_vectors_comes_back_with_them() {
        let (mut pci, _, slot) = bus_with_net(true);
        let cap = cap_at(&pci, slot, PCI_CAP_MSIX).unwrap();
        let hdr = cfg_read32(&pci, slot, cap);
        cfg_write32(&mut pci, slot, cap, hdr | 0x8000_0000);
        wr(&mut pci, 0x800 + 16 + 8, 4, 0x41);
        wr(&mut pci, 0x800 + 16 + 12, 4, 0);
        wr(&mut pci, 0x16, 2, 0);
        wr(&mut pci, 0x1A, 2, 1);
        let saved = pci.saved().unwrap();

        let (mut there, table, _) = bus_with_net(true);
        there.restore(&saved).unwrap();
        let table = table.unwrap();
        assert!(table.enabled(), "on, as the configuration space says");
        assert_eq!(table.queue_vector(0), 1);
        assert_eq!(rd(&mut there, 0x800 + 16 + 8, 4), 0x41);
        assert!(table.interrupt_queue(0));
        assert_eq!(table.sent(), 1);
    }

    #[test]
    fn a_machine_saved_by_a_monitor_without_msix_gets_the_card_it_knew() {
        // What such a monitor saved: the same card, no table.
        let (mut old, _, slot) = bus_with_net(false);
        assert_eq!(cap_at(&old, slot, PCI_CAP_MSIX), None);
        wr(&mut old, 0x16, 2, 1);
        let saved = old.saved().unwrap();

        let (mut here, table, slot) = bus_with_net(true);
        assert!(cap_at(&here, slot, PCI_CAP_MSIX).is_some());
        here.restore(&saved).unwrap();
        let table = table.unwrap();
        assert_eq!(cap_at(&here, slot, PCI_CAP_MSIX), None, "the guest's list of capabilities is the one it had");
        assert!(!table.shown());
        assert!(!table.interrupt_queue(0), "interrupts go by the line");
        assert_eq!(rd(&mut here, 0x1A, 2), 0xFFFF);
        assert_eq!(rd(&mut here, 0x16, 2), 1, "and the rest is as it was saved");
        // Saved again from here, it is still a machine any monitor of that time takes.
        let again = here.saved().unwrap();
        assert!(again["slots"][slot as usize]["msix"].is_null());
    }

    #[test]
    fn device_config_is_exposed() {
        let (mut pci, _, _, _) = bus_with_blk();
        // Block capacity in 512-byte sectors, 64-bit little endian.
        assert_eq!(rd(&mut pci, 0x2000, 4), 8_388_608);
        assert_eq!(rd(&mut pci, 0x2004, 4), 0);

        let mac = [0x02, 0xAA, 0xBB, 0x00, 0x00, 0x8D];
        let net: Arc<Mutex<NetState>> = Arc::new(Mutex::new(NetState::new(mac)));
        let mut pci = PciHostBridge::new(crate::device::pci::HOST_BRIDGE_I440FX);
        let slot = pci.add_device(Box::new(VirtioPciDevice::new(net, (0x02, 0x00), None)));
        assert_eq!(cfg_read32(&pci, slot, 0x00), 0x1041_1AF4);
        cfg_write32(&mut pci, slot, 0x10, BAR as u32);
        cfg_write32(&mut pci, slot, 0x04, 0x0002);
        assert_eq!(rd(&mut pci, 0x12, 2), 2); // RX and TX queues
        let got: Vec<u8> = (0..6).map(|i| rd(&mut pci, 0x2000 + i, 1) as u8).collect();
        assert_eq!(got, mac);
    }
}
