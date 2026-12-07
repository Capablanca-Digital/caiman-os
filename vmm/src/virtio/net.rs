//! virtio/net.rs -- virtio-net MMIO device
//!
//! MMIO base: 0xD000_0000  size: 0x1000  IRQ: 5
//! Tell the guest via cmdline:
//!   virtio_mmio.device=0x1000@0xd0000000:5
//!
//! Data path:
//!   Guest TX -> virtqueue -> Tap::send() -> host network
//!   Host RX  -> Tap::recv() -> virtqueue -> inject IRQ -> guest

use std::sync::{Arc, Mutex};
use std::thread;
use anyhow::{Context, Result};
use vmm_sys_util::eventfd::EventFd;
use kvm_ioctls::VmFd;
use tracing::{debug, info, warn};

use crate::kvm::memory::GuestMemory;
use super::pci::VirtioDeviceState;
use super::queue::{Virtqueue, VIRTQ_DESC_F_WRITE};
use super::tap::Tap;

// -- Constants -------------------------------------------------------------

pub const VIRTIO_NET_MMIO_BASE: u64 = 0xD000_0000;
pub const VIRTIO_NET_MMIO_SIZE: u64 = 0x1000;
pub const VIRTIO_NET_IRQ:       u32 = 5;

const VIRTIO_MAGIC:     u32 = 0x74726976; // "virt"
const VIRTIO_VERSION:   u32 = 2;
const VIRTIO_DEV_NET:   u32 = 1;
const VIRTIO_VENDOR:    u32 = 0x554D4551; // "QEMU"

const VIRTIO_NET_F_MAC: u64 = 1 << 5;
const VIRTIO_F_VERSION_1: u64 = 1 << 32;

// MMIO register offsets
const REG_MAGIC:          u64 = 0x000;
const REG_VERSION:        u64 = 0x004;
const REG_DEVICE_ID:      u64 = 0x008;
const REG_VENDOR_ID:      u64 = 0x00C;
const REG_DEVICE_FEATURES:u64 = 0x010;
const REG_FEATURES_SEL:   u64 = 0x014;
const REG_DRIVER_FEATURES:u64 = 0x020;
const REG_DRIVER_FEAT_SEL:u64 = 0x024;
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
const REG_CONFIG:         u64 = 0x100; // MAC address starts here

// -- Shared state ----------------------------------------------------------

pub struct NetState {
    pub mac:           [u8; 6],

    // MMIO config registers
    device_features_sel: u32,
    driver_features:     u64,
    queue_sel:           u32,
    status:              u32,
    irq_status:          u32,

    // Virtqueues: 0=RX, 1=TX
    pub queues: [Virtqueue; 2],
}

impl NetState {
    pub fn new(mac: [u8; 6]) -> Self {
        Self {
            mac,
            device_features_sel: 0,
            driver_features:     0,
            queue_sel:           0,
            status:              0,
            irq_status:          0,
            queues: [Virtqueue::new(256), Virtqueue::new(256)],
        }
    }

    /// Whether the driver has finished setting the device up (DRIVER_OK)
    /// and has not asked for a reset or reported a failure since.
    pub fn driver_is_ready(&self) -> bool {
        const DRIVER_OK: u32 = 0x04;
        const FAILED: u32 = 0x80;
        self.status & DRIVER_OK != 0 && self.status & FAILED == 0
    }

    /// Handle MMIO read from the guest
    pub fn mmio_read(&self, offset: u64) -> u32 {
        match offset {
            REG_MAGIC          => VIRTIO_MAGIC,
            REG_VERSION        => VIRTIO_VERSION,
            REG_DEVICE_ID      => VIRTIO_DEV_NET,
            REG_VENDOR_ID      => VIRTIO_VENDOR,
            REG_DEVICE_FEATURES => {
                let features = VIRTIO_NET_F_MAC | VIRTIO_F_VERSION_1;
                if self.device_features_sel == 0 {
                    features as u32
                } else {
                    (features >> 32) as u32
                }
            }
            REG_QUEUE_NUM_MAX  => 256,
            REG_QUEUE_READY    => self.queues[self.queue_sel as usize].ready as u32,
            REG_IRQ_STATUS     => self.irq_status,
            REG_STATUS         => self.status,

            // MAC address in config space
            REG_CONFIG..=0x105 => {
                let i = (offset - REG_CONFIG) as usize;
                if i < 6 { self.mac[i] as u32 } else { 0 }
            }
            _ => 0,
        }
    }

    /// Handle MMIO write from the guest
    pub fn mmio_write(&mut self, offset: u64, val: u32) {
        let q = self.queue_sel as usize;
        match offset {
            REG_FEATURES_SEL    => self.device_features_sel = val,
            REG_DRIVER_FEATURES => {
                if self.driver_features == 0 { // sel 0
                    self.driver_features = val as u64;
                } else {
                    self.driver_features |= (val as u64) << 32;
                }
            }
            REG_DRIVER_FEAT_SEL => {} // track if needed
            REG_QUEUE_SEL       => self.queue_sel = val & 1,
            REG_QUEUE_NUM       => self.queues[q].size = val as u16,
            REG_QUEUE_READY     => self.queues[q].ready = val != 0,
            REG_IRQ_ACK         => self.irq_status &= !val,
            REG_STATUS          => self.status = val,
            REG_QUEUE_DESC_LO   => {
                let hi = 0u32;
                self.queues[q].set_desc_table(val, hi);
            }
            REG_QUEUE_DESC_HI   => {
                let lo = 0u32; // caller must set lo first then hi in real impl
                self.queues[q].set_desc_table(lo, val);
            }
            REG_QUEUE_AVAIL_LO  => self.queues[q].set_avail_ring(val, 0),
            REG_QUEUE_AVAIL_HI  => self.queues[q].set_avail_ring(0, val),
            REG_QUEUE_USED_LO   => self.queues[q].set_used_ring(val, 0),
            REG_QUEUE_USED_HI   => self.queues[q].set_used_ring(0, val),
            REG_QUEUE_NOTIFY    => {} // handled by kick eventfd
            _ => {}
        }
    }
}

impl VirtioDeviceState for NetState {
    fn device_type(&self) -> u16 { VIRTIO_DEV_NET as u16 }
    fn features(&self) -> u64 { VIRTIO_NET_F_MAC | VIRTIO_F_VERSION_1 }
    fn queues(&mut self) -> &mut [Virtqueue] { &mut self.queues }
    fn status(&self) -> u8 { self.status as u8 }
    fn set_status(&mut self, status: u8) {
        self.status = status as u32;
        if status == 0 {
            self.queues.iter_mut().for_each(Virtqueue::reset);
            self.irq_status = 0;
            self.driver_features = 0;
        }
    }
    fn irq_status(&mut self) -> &mut u32 { &mut self.irq_status }
    fn device_config(&self) -> Vec<u8> {
        // struct virtio_net_config: mac[6], then status and
        // max_virtqueue_pairs, which no offered feature makes valid.
        let mut c = vec![0u8; 12];
        c[0..6].copy_from_slice(&self.mac);
        c
    }
}

// -- VirtioNet device ------------------------------------------------------

pub struct VirtioNet {
    pub state:  Arc<Mutex<NetState>>,
    pub irqfd:  EventFd,
}

impl VirtioNet {
    /// `pci_gsi`: None for the MMIO transport (edge IRQ VIRTIO_NET_IRQ),
    /// Some(gsi) for PCI (level-triggered INTx on that GSI).
    pub fn new(vm_fd: &VmFd, mac: [u8; 6], pci_gsi: Option<u32>) -> Result<Self> {
        let irqfd = EventFd::new(0).context("irqfd")?;
        let state = Arc::new(Mutex::new(NetState::new(mac)));
        let mac_str = mac.map(|b| format!("{b:02x}")).join(":");

        match pci_gsi {
            Some(gsi) => {
                super::pci::register_intx(vm_fd, &irqfd, gsi, state.clone())?;
                info!("virtio-net: mac={mac_str} pci intx gsi={gsi}");
            }
            None => {
                // Writing the eventfd injects interrupt VIRTIO_NET_IRQ
                vm_fd.register_irqfd(&irqfd, VIRTIO_NET_IRQ)
                    .map_err(|e| anyhow::anyhow!("KVM_IRQFD: {e}"))?;
                info!("virtio-net: mac={mac_str} mmio={:#x} irq={}", VIRTIO_NET_MMIO_BASE, VIRTIO_NET_IRQ);
            }
        }

        Ok(Self { state, irqfd })
    }

    /// Start the TX/RX data plane threads.
    /// Call after the VM is running.
    pub fn start_dataplane(
        &self,
        tap_name: &str,
        mem: Arc<GuestMemory>,
    ) -> Result<()> {
        let state   = Arc::clone(&self.state);
        let irqfd   = self.irqfd.try_clone().context("clone irqfd")?;
        let tap_name = tap_name.to_string();

        thread::Builder::new()
            .name("virtio-net-dp".into())
            .spawn(move || {
                if let Err(e) = dataplane_loop(tap_name, state, irqfd, mem) {
                    warn!("virtio-net dataplane error: {e}");
                }
            })
            .context("spawning dataplane thread")?;
        Ok(())
    }

    /// Inject an interrupt into the guest (called after adding to used ring).
    pub fn inject_irq(&self) {
        if let Err(e) = self.irqfd.write(1) {
            warn!("inject_irq: {e}");
        }
    }
}

/// virtio-net header for VIRTIO_F_VERSION_1 without offloads: all zeros.
const NET_HDR_LEN: usize = 12;

/// Copy the header and one received frame into the guest's receive buffers.
/// Drivers lay those out differently: Linux posts one buffer for header and
/// data, FreeBSD a 12-byte buffer for the header and a second one for the
/// data. Returns the bytes written, or 0 if the frame does not fit.
fn write_rx_frame(mem: &GuestMemory, chain: &[super::queue::Descriptor], frame: &[u8]) -> u32 {
    let mut packet = vec![0u8; NET_HDR_LEN];
    packet.extend_from_slice(frame);
    let room: usize = chain.iter().filter(|d| d.flags & VIRTQ_DESC_F_WRITE != 0).map(|d| d.len as usize).sum();
    if room < packet.len() {
        return 0;
    }
    let mut done = 0;
    for d in chain.iter().filter(|d| d.flags & VIRTQ_DESC_F_WRITE != 0) {
        if done == packet.len() {
            break;
        }
        let n = (packet.len() - done).min(d.len as usize);
        if mem.write_slice(&packet[done..done + n], d.addr).is_err() {
            return 0;
        }
        done += n;
    }
    done as u32
}

// -- Data plane ------------------------------------------------------------

fn dataplane_loop(
    tap_name: String,
    state:    Arc<Mutex<NetState>>,
    irqfd:    EventFd,
    mem:      Arc<GuestMemory>,
) -> Result<()> {
    let mut tap = Tap::new(&tap_name)?;
    tap.up()?;

    let mut rx_buf = vec![0u8; 2048];
    let mut tx_buf = vec![0u8; 2048];

    info!("virtio-net dataplane running on TAP '{}'", tap.name());
    let spin = std::path::Path::new("/etc/caiman/net-spin").exists();
    let mut seen = std::collections::HashSet::new();
    let mut said_ready = false;
    let who = tap_name.clone();
    let diag = move |line: &str| {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open("/root/virtio-diag.log") {
            let _ = writeln!(f, "{} {who} pid {}: {line}", chrono_like_now(), std::process::id());
        }
    };
    diag(&format!("data plane started, spin={spin}"));
    if spin {
        info!("virtio-net: DIAGNOSTIC: looking at the queues without pause");
    }

    loop {
        // Nothing is done for a driver that has not finished: until it
        // says DRIVER_OK its queues are not ours to look at. Frames that
        // arrive meanwhile wait in the TAP.
        {
            let st = state.lock().unwrap();
            let ready = st.driver_is_ready();
            // DIAGNOSTIC: what would have been read from a queue still being set up.
            for (i, queue) in st.queues.iter().enumerate() {
                if let Some((at, idx)) = queue.would_have_seen(&mem) {
                    if seen.insert((i, at, idx)) {
                        diag(&format!("queue {i} ({}) not enabled, address so far {at:#x}: index there is {idx}; the old code would have taken {idx} buffers that do not exist", if i == 1 { "transmit" } else { "receive" }));
                    }
                }
            }
            if ready && !said_ready {
                said_ready = true;
                diag(&format!(
                    "driver ready. receive: desc {:#x} avail {:#x} used {:#x}; transmit: desc {:#x} avail {:#x} used {:#x}",
                    st.queues[0].desc_table, st.queues[0].avail_ring, st.queues[0].used_ring(),
                    st.queues[1].desc_table, st.queues[1].avail_ring, st.queues[1].used_ring()
                ));
            }
            if !ready {
                said_ready = false;
                drop(st);
                if spin { std::thread::yield_now() } else { std::thread::sleep(std::time::Duration::from_micros(500)) }
                continue;
            }
        }

        // -- TX: drain guest TX queue -> TAP -------------------------------
        {
            let mut st = state.lock().unwrap();
            while let Some(head) = st.queues[1].next_avail(&mem) {
                let chain = st.queues[1].read_chain(&mem, head);
                let mut total = 0usize;
                for desc in &chain {
                    if desc.flags & VIRTQ_DESC_F_WRITE == 0 {
                        // guest-readable: copy data out
                        let n = desc.len as usize;
                        if total + n <= tx_buf.len() {
                            if let Ok(bytes) = mem.read_slice(desc.addr, n) {
                                tx_buf[total..total+n].copy_from_slice(&bytes);
                                total += n;
                            }
                        }
                    }
                }
                if total > 12 { // skip 12-byte virtio-net header
                    let _ = tap.send(&tx_buf[12..total]);
                    debug!("virtio-net TX: {} bytes", total - 12);
                }
                st.queues[1].add_used(&mem, head, total as u32);
            }
        }

        // -- RX: TAP -> guest RX queue --------------------------------------
        if let Some(n) = tap.recv(&mut rx_buf) {
            let mut st = state.lock().unwrap();
            if let Some(head) = st.queues[0].next_avail(&mem) {
                let chain = st.queues[0].read_chain(&mem, head);
                let written = write_rx_frame(&mem, &chain, &rx_buf[..n]);
                // Hand the buffer back even when the frame did not fit
                // (length 0, the driver discards it); keeping it would leak
                // one receive buffer per oversized frame.
                st.queues[0].add_used(&mem, head, written);
                st.irq_status |= 0x1;
                drop(st);
                let _ = irqfd.write(1); // inject RX interrupt
                debug!("virtio-net RX: {} bytes -> guest ({} written)", n, written);
            }
        }

        // DIAGNOSTIC BUILD, NOT FOR MERGING: with /etc/caiman/net-spin present the
        // data plane does not sleep between looks at the queues, so that it
        // looks between any two writes the driver makes.
        if spin {
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtio::queue::Descriptor;

    fn wbuf(addr: u64, len: u32) -> Descriptor {
        Descriptor { addr, len, flags: VIRTQ_DESC_F_WRITE, next: 0 }
    }

    /// What hung a node of the lab at boot. With more than 4 GiB a guest
    /// may put a ring above 4 GiB and gives its address in two writes. The
    /// data plane, which looks at the queues all the time, could look
    /// between the two: at the low half alone, an address with anything in
    /// it. It took what it read there for buffers to send, and from then on
    /// was out of step with the real ring, handing the guest back buffers
    /// the guest had never given ("id 0 is not a head").
    #[test]
    fn a_queue_half_configured_is_not_looked_at() {
        use crate::kvm::memory::GuestMemory;
        let mem = GuestMemory::alloc(8192, false).unwrap();
        let (desc, avail, used) = (0x1_0000_1000u64, 0x1_0000_3000u64, 0x1_0000_5000u64);
        // Where the low half of the available ring's address points, there
        // is something else: here, a 7 where the ring's index would be.
        mem.write_slice(&7u16.to_le_bytes(), (avail & 0xFFFF_FFFF) + 2).unwrap();

        let mut q = Virtqueue::new(256);
        q.desc_table = desc;
        q.avail_ring = avail & 0xFFFF_FFFF; // the low half has arrived, the high half has not
        assert_eq!(q.next_avail(&mem), None, "looked at a queue the driver was still setting up");

        // The driver finishes. Its real ring is empty.
        q.avail_ring = avail;
        q.set_used_ring_addr(used);
        q.ready = true;
        assert_eq!(q.next_avail(&mem), None, "out of step with the real ring");
        // And a buffer the driver then gives is the one handed back.
        mem.write_slice(&5u16.to_le_bytes(), avail + 4).unwrap(); // ring[0] = descriptor 5
        mem.write_slice(&1u16.to_le_bytes(), avail + 2).unwrap(); // idx = 1
        assert_eq!(q.next_avail(&mem), Some(5));
        assert!(q.add_used(&mem, 5, 0));
        assert_eq!(mem.read_slice(used + 2, 2).unwrap(), 1u16.to_le_bytes());
        assert_eq!(mem.read_slice(used + 4, 4).unwrap(), 5u32.to_le_bytes());
        assert_eq!(q.next_avail(&mem), None);
    }

    #[test]
    fn nothing_is_done_until_the_driver_says_it_is_ready() {
        let mut st = NetState::new([2, 0, 0, 0, 0, 1]);
        assert!(!st.driver_is_ready());
        st.set_status(0x03); // ACKNOWLEDGE | DRIVER
        assert!(!st.driver_is_ready());
        st.set_status(0x0F); // ... FEATURES_OK | DRIVER_OK
        assert!(st.driver_is_ready());
        st.set_status(0x8F); // FAILED
        assert!(!st.driver_is_ready());
        st.set_status(0); // reset
        assert!(!st.driver_is_ready());
        assert!(!st.queues[1].ready);
    }

    #[test]
    fn rx_frame_in_a_single_buffer() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        let frame: Vec<u8> = (1..=60).collect();
        assert_eq!(write_rx_frame(&mem, &[wbuf(0x4000, 1526)], &frame), 72);
        assert_eq!(mem.read_slice(0x4000, 12).unwrap(), [0u8; 12]);
        assert_eq!(mem.read_slice(0x400C, 60).unwrap(), frame);
    }

    #[test]
    fn rx_frame_with_separate_header_and_data_buffers() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        mem.write_slice(&[0xEE; 12], 0x4000).unwrap();
        let frame: Vec<u8> = (1..=60).collect();
        // Header buffer of exactly 12 bytes, data elsewhere.
        assert_eq!(write_rx_frame(&mem, &[wbuf(0x4000, 12), wbuf(0x8000, 2048)], &frame), 72);
        assert_eq!(mem.read_slice(0x4000, 12).unwrap(), [0u8; 12]);
        assert_eq!(mem.read_slice(0x8000, 60).unwrap(), frame);
    }

    #[test]
    fn rx_frame_that_does_not_fit_is_dropped_whole() {
        let mem = GuestMemory::alloc(16, false).unwrap();
        mem.write_slice(&[0xEE; 4], 0x8000).unwrap();
        assert_eq!(write_rx_frame(&mem, &[wbuf(0x4000, 12), wbuf(0x8000, 32)], &[7u8; 60]), 0);
        assert_eq!(mem.read_slice(0x8000, 4).unwrap(), [0xEE; 4]); // untouched
    }
}

/// DIAGNOSTIC: seconds since the epoch, enough to order lines.
fn chrono_like_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
