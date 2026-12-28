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
/// Each side says from which index on it wants to be told, instead of
/// being told every time: fewer notifications and fewer interrupts.
const VIRTIO_F_EVENT_IDX: u64 = 1 << 29;
/// What a monitor of before this did not offer. A machine whose driver
/// took any of it cannot go on under such a monitor: see [`needs_newer`].
const NEWER: u64 = VIRTIO_F_EVENT_IDX;

/// How many cards of this machine have a driver that took something a
/// monitor of before did not offer.
static CARDS_ON_NEWER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether this machine, as its drivers stand now, can only go on under a
/// monitor that knows what this one offers. Saving and sending mark the
/// machine so that an older monitor refuses it instead of running it
/// with a card that would hang.
pub fn needs_newer() -> bool {
    CARDS_ON_NEWER.load(std::sync::atomic::Ordering::Acquire) > 0
}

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

// -- What the cards have done ----------------------------------------------

/// How often each thing that costs happened, for every network card of
/// this machine together, since it started. It is there to tell where the
/// time goes when the network is slow: a notification and a reading of
/// the interrupt status are each a trip of the machine out to the monitor.
pub mod counts {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    /// The driver said it had put something in a queue.
    pub static NOTIFIED: AtomicU64 = AtomicU64::new(0);
    /// The driver read why it was interrupted (PCI only).
    pub static ISR_READS: AtomicU64 = AtomicU64::new(0);
    /// The data plane interrupted the machine.
    pub static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
    /// Passes of the data plane over the queues, and those that found
    /// nothing to do.
    pub static PASSES: AtomicU64 = AtomicU64::new(0);
    pub static IDLE_PASSES: AtomicU64 = AtomicU64::new(0);
    /// Frames out of the machine and into it.
    pub static SENT: AtomicU64 = AtomicU64::new(0);
    pub static RECEIVED: AtomicU64 = AtomicU64::new(0);

    pub fn add(what: &AtomicU64, n: u64) { what.fetch_add(n, Relaxed); }

    /// One line for the control socket: `name=value` pairs.
    pub fn said() -> String {
        format!("notified={} isr_reads={} interrupts={} passes={} idle_passes={} sent={} received={}",
            NOTIFIED.load(Relaxed), ISR_READS.load(Relaxed), INTERRUPTS.load(Relaxed),
            PASSES.load(Relaxed), IDLE_PASSES.load(Relaxed), SENT.load(Relaxed), RECEIVED.load(Relaxed))
    }
}

// -- Shared state ----------------------------------------------------------

pub struct NetState {
    pub mac:           [u8; 6],

    // MMIO config registers
    device_features_sel: u32,
    driver_features:     u64,
    /// Counted in CARDS_ON_NEWER.
    on_newer:            bool,
    queue_sel:           u32,
    status:              u32,
    irq_status:          u32,

    // Virtqueues: 0=RX, 1=TX
    pub queues: [Virtqueue; 2],
    /// Written when the driver says it has put something in a queue; the
    /// data plane sleeps on it.
    kick: EventFd,
}

impl NetState {
    pub fn new(mac: [u8; 6]) -> Self {
        Self {
            mac,
            device_features_sel: 0,
            driver_features:     0,
            on_newer:            false,
            queue_sel:           0,
            status:              0,
            irq_status:          0,
            queues: [Virtqueue::new(256), Virtqueue::new(256)],
            kick: EventFd::new(libc::EFD_NONBLOCK).expect("an eventfd for the network card"),
        }
    }

    /// A handle on the driver's notifications, for whoever passes them on
    /// (the PCI transport) or waits for them (the data plane).
    pub fn kick(&self) -> std::io::Result<EventFd> {
        self.kick.try_clone()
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
            REG_QUEUE_NOTIFY    => { counts::add(&counts::NOTIFIED, 1); let _ = self.kick.write(1); }
            _ => {}
        }
    }
}

impl VirtioDeviceState for NetState {
    fn device_type(&self) -> u16 { VIRTIO_DEV_NET as u16 }
    fn features(&self) -> u64 { VIRTIO_NET_F_MAC | VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX }
    fn agreed(&mut self, features: u64) {
        use std::sync::atomic::Ordering::AcqRel;
        let (was, is) = (self.on_newer, features & NEWER != 0);
        self.on_newer = is;
        if is && !was { CARDS_ON_NEWER.fetch_add(1, AcqRel); }
        if was && !is { CARDS_ON_NEWER.fetch_sub(1, AcqRel); }
        self.driver_features = features;
        for queue in &mut self.queues {
            queue.event_idx = features & VIRTIO_F_EVENT_IDX != 0;
        }
    }
    fn queues(&mut self) -> &mut [Virtqueue] { &mut self.queues }
    fn status(&self) -> u8 { self.status as u8 }
    fn set_status(&mut self, status: u8) {
        self.status = status as u32;
        if status == 0 {
            self.queues.iter_mut().for_each(Virtqueue::reset);
            self.irq_status = 0;
            self.agreed(0);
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
    /// How many more times this card is to tell the network it is here.
    presence: Arc<std::sync::atomic::AtomicU32>,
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

        Ok(Self { state, irqfd, presence: Arc::new(std::sync::atomic::AtomicU32::new(0)) })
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
        let kick    = self.state.lock().unwrap().kick().context("clone kick")?;
        let tap_name = tap_name.to_string();
        let presence = Arc::clone(&self.presence);

        thread::Builder::new()
            .name("virtio-net-dp".into())
            .spawn(move || {
                if let Err(e) = dataplane_loop(tap_name, state, irqfd, kick, mem, presence) {
                    warn!("virtio-net dataplane error: {e}");
                }
            })
            .context("spawning dataplane thread")?;
        Ok(())
    }

    /// A machine that has just come from another node says where it is, as
    /// if it had spoken itself: a frame with its address, to everyone, out of
    /// its own card. The bridge it is plugged into learns the port, the
    /// switches and the other nodes learn the way, and what is sent to it
    /// stops going to where it was. Said a few times, a tenth of a second
    /// apart, in case one is lost. A machine that says nothing of its own
    /// would otherwise not be found until it did.
    /// Each card says it for itself, on the network it is plugged into.
    pub fn tell_presence(&self) {
        self.presence.store(4, std::sync::atomic::Ordering::Release);
        if let Ok(kick) = self.state.lock().unwrap().kick() {
            let _ = kick.write(1);
        }
    }

    /// Inject an interrupt into the guest (called after adding to used ring).
    pub fn inject_irq(&self) {
        if let Err(e) = self.irqfd.write(1) {
            warn!("inject_irq: {e}");
        }
    }
}

/// A reverse-ARP request from `mac` to everyone: it asks for nothing
/// anyone will answer, and every bridge that sees it notes where it came from.
fn presence_frame(mac: [u8; 6]) -> Vec<u8> {
    let mut f = Vec::with_capacity(60);
    f.extend_from_slice(&[0xff; 6]);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0x80, 0x35]);
    f.extend_from_slice(&[0x00, 0x01, 0x08, 0x00, 6, 4, 0x00, 0x03]);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0; 4]);
    f.resize(60, 0);
    f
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

/// The largest frame handled, with its header: what a guest can send with
/// any MTU it may set.
const FRAME_MAX: usize = 65550;
/// Frames moved one way before looking the other way, so that neither
/// direction starves the other.
const BATCH: usize = 64;
/// The longest the data plane sleeps with nothing to do. Nothing should
/// need it: the driver's notification and the TAP wake it. It is there so
/// that a wake-up missed for a reason not thought of costs a tenth of a
/// second and not a hung network.
const SAFETY_NET_MS: i32 = 100;

/// Send what the guest has queued, at most `limit` frames, each handed to
/// `out` without its virtio header. Returns how many buffers went back to
/// the guest.
fn send_queued(st: &mut NetState, mem: &GuestMemory, buf: &mut [u8], limit: usize, mut out: impl FnMut(&[u8])) -> usize {
    let mut done = 0;
    while done < limit {
        let Some(head) = st.queues[1].next_avail(mem) else { break };
        let chain = st.queues[1].read_chain(mem, head);
        let mut total = 0usize;
        let mut whole = true;
        for desc in chain.iter().filter(|d| d.flags & VIRTQ_DESC_F_WRITE == 0) {
            let n = desc.len as usize;
            match mem.read_slice(desc.addr, n) {
                Ok(bytes) if total + n <= buf.len() => {
                    buf[total..total + n].copy_from_slice(&bytes);
                    total += n;
                }
                // Too long, or not in the guest's memory: half a frame is
                // worse on the wire than none.
                _ => whole = false,
            }
        }
        if whole && total > NET_HDR_LEN {
            out(&buf[NET_HDR_LEN..total]);
        }
        st.queues[1].add_used(mem, head, 0);
        done += 1;
    }
    done
}

/// Give the guest one received frame. The caller has checked that the
/// guest has a buffer waiting; without one the frame stays where it is.
fn receive_one(st: &mut NetState, mem: &GuestMemory, frame: &[u8]) -> bool {
    let Some(head) = st.queues[0].next_avail(mem) else { return false };
    let chain = st.queues[0].read_chain(mem, head);
    let written = write_rx_frame(mem, &chain, frame);
    // Hand the buffer back even when the frame did not fit (length 0, the
    // driver discards it); keeping it would leak one receive buffer per
    // oversized frame.
    st.queues[0].add_used(mem, head, written);
    true
}

/// Whether the driver is told not to notify, on both queues: yes while a
/// pass of the data plane is under way, no at every other moment.
fn hush(st: &NetState, mem: &GuestMemory, quiet: bool) {
    for queue in &st.queues {
        queue.quiet(mem, quiet);
    }
}

/// Sleep until the driver notifies, a frame arrives (looked for only when
/// `frames_wanted`), or the safety net.
fn wait_for_work(kick: &EventFd, tap_fd: std::os::unix::io::RawFd, frames_wanted: bool) {
    use std::os::unix::io::AsRawFd;
    let mut fds = [
        libc::pollfd { fd: kick.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: tap_fd, events: libc::POLLIN, revents: 0 },
    ];
    let watched = if frames_wanted { 2 } else { 1 };
    // SAFETY: `fds` is a valid array of `watched` entries for the call.
    unsafe { libc::poll(fds.as_mut_ptr(), watched, SAFETY_NET_MS) };
}

fn dataplane_loop(
    tap_name: String,
    state:    Arc<Mutex<NetState>>,
    irqfd:    EventFd,
    kick:     EventFd,
    mem:      Arc<GuestMemory>,
    presence: Arc<std::sync::atomic::AtomicU32>,
) -> Result<()> {
    let mut tap = Tap::new(&tap_name)?;
    tap.up()?;

    let mut rx_buf = vec![0u8; FRAME_MAX];
    let mut tx_buf = vec![0u8; FRAME_MAX];
    let gate = crate::snapshot::gate();
    let mut told_at = std::time::Instant::now();

    info!("virtio-net dataplane running on TAP '{}'", tap.name());

    loop {
        // Nothing is done for a driver that has not finished: until it
        // says DRIVER_OK its queues are not ours to look at. Frames that
        // arrive meanwhile wait in the TAP.
        if !state.lock().unwrap().driver_is_ready() {
            std::thread::sleep(std::time::Duration::from_micros(500));
            continue;
        }
        // While the machine is being saved nothing is moved: what is in
        // the queues and in the TAP stays there.
        let working = gate.lock().unwrap();
        if crate::snapshot::frozen() {
            drop(working);
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        // Whatever notifications came are taken now, before looking: one
        // that comes after this is seen by the next sleep.
        let _ = kick.read();

        {
            use std::sync::atomic::Ordering::AcqRel;
            let left = presence.load(std::sync::atomic::Ordering::Acquire);
            // The first at once; the rest no closer than 80 ms apart.
            if left > 0 && (left == 4 || told_at.elapsed() >= std::time::Duration::from_millis(80)) {
                let mac = state.lock().unwrap().mac;
                let _ = tap.send(&presence_frame(mac));
                told_at = std::time::Instant::now();
                let _ = presence.compare_exchange(left, left - 1, AcqRel, std::sync::atomic::Ordering::Acquire);
            }
        }

        let (interrupt, more, frames_wanted) = {
            let mut st = state.lock().unwrap();

            // For the length of this pass the driver need not say what it
            // queues: it is seen here. See `hush`.
            hush(&st, &mem, true);

            // The guest's frames out to the TAP.
            let sent = send_queued(&mut st, &mem, &mut tx_buf, BATCH, |frame| {
                let _ = tap.send(frame);
            });

            // The TAP's frames in to the guest, for as long as the guest
            // has somewhere to put them. A frame is not taken from the TAP
            // without a buffer waiting for it: it would be lost.
            let mut received = 0;
            while received < BATCH && st.queues[0].has_avail(&mem) {
                let Some(n) = tap.recv(&mut rx_buf) else { break };
                receive_one(&mut st, &mem, &rx_buf[..n]);
                received += 1;
            }

            // One interrupt for all of it, and only if the driver is not
            // already at work on the queue that changed.
            // Both are asked, each for its own buffers: asking is also
            // what moves on the mark the event index is judged from.
            let for_sent = sent > 0 && st.queues[1].should_interrupt(&mem);
            let for_received = received > 0 && st.queues[0].should_interrupt(&mem);
            let interrupt = for_sent || for_received;
            if interrupt {
                st.irq_status |= 0x1;
            }
            debug!("virtio-net: {sent} sent, {received} received");
            counts::add(&counts::PASSES, 1);
            if sent == 0 && received == 0 { counts::add(&counts::IDLE_PASSES, 1); }
            counts::add(&counts::SENT, sent as u64);
            counts::add(&counts::RECEIVED, received as u64);
            if interrupt { counts::add(&counts::INTERRUPTS, 1); }
            // Notifications are wanted again before the queues are looked
            // at for the last time, so that nothing queued in between is
            // left waiting; and before the machine can be saved or sent
            // (that waits for `working`), so that what is saved never says
            // "do not notify" to a monitor that would not take it back.
            hush(&st, &mem, false);
            let more = sent == BATCH || received == BATCH || st.queues[1].has_avail(&mem);
            (interrupt, more, st.queues[0].has_avail(&mem))
        };
        if interrupt {
            let _ = irqfd.write(1);
        }
        drop(working);
        // A full batch either way: there is probably more, so no sleep.
        if !more {
            wait_for_work(&kick, tap.as_raw_fd(), frames_wanted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtio::queue::Descriptor;
    use crate::kvm::memory::GuestMemory;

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

    /// A guest's memory with the card's two queues set up in it, the way a
    /// driver leaves them at DRIVER_OK.
    struct Guest {
        mem: GuestMemory,
        st: NetState,
    }
    const DESC: [u64; 2] = [0x10000, 0x20000];
    const AVAIL: [u64; 2] = [0x11000, 0x21000];
    const USED: [u64; 2] = [0x12000, 0x22000];

    impl Guest {
        fn new() -> Self {
            let mem = GuestMemory::alloc(16, false).unwrap();
            let mut st = NetState::new([2, 0, 0, 0, 0, 1]);
            for q in 0..2 {
                st.queues[q].desc_table = DESC[q];
                st.queues[q].avail_ring = AVAIL[q];
                st.queues[q].set_used_ring_addr(USED[q]);
                st.queues[q].ready = true;
            }
            st.set_status(0x0F);
            Guest { mem, st }
        }

        /// The driver puts buffer `n` of queue `q` in the available ring.
        fn offer(&self, q: usize, n: u16, addr: u64, len: u32, writable: bool) {
            let mut desc = Vec::new();
            desc.extend_from_slice(&addr.to_le_bytes());
            desc.extend_from_slice(&len.to_le_bytes());
            desc.extend_from_slice(&(if writable { VIRTQ_DESC_F_WRITE } else { 0 }).to_le_bytes());
            desc.extend_from_slice(&0u16.to_le_bytes());
            self.mem.write_slice(&desc, DESC[q] + n as u64 * 16).unwrap();
            self.mem.write_slice(&n.to_le_bytes(), AVAIL[q] + 4 + n as u64 * 2).unwrap();
            self.mem.write_slice(&(n + 1).to_le_bytes(), AVAIL[q] + 2).unwrap();
        }

        /// A frame the guest wants sent: its header, then `payload`.
        fn queue_frame(&self, n: u16, payload: &[u8]) {
            let at = 0x100000 + n as u64 * 0x10000;
            self.mem.write_slice(&[0u8; NET_HDR_LEN], at).unwrap();
            self.mem.write_slice(payload, at + NET_HDR_LEN as u64).unwrap();
            self.offer(1, n, at, (NET_HDR_LEN + payload.len()) as u32, false);
        }

        fn used(&self, q: usize) -> u16 {
            u16::from_le_bytes(self.mem.read_slice(USED[q] + 2, 2).unwrap().try_into().unwrap())
        }
    }

    #[test]
    fn everything_the_guest_queued_goes_out_in_one_pass() {
        let mut g = Guest::new();
        for n in 0..5u16 {
            g.queue_frame(n, &[n as u8 + 1; 100]);
        }
        let mut buf = vec![0u8; FRAME_MAX];
        let mut out = Vec::new();
        assert_eq!(send_queued(&mut g.st, &g.mem, &mut buf, BATCH, |f| out.push(f.to_vec())), 5);
        assert_eq!(out.len(), 5);
        assert_eq!(out[3], vec![4u8; 100]);
        assert_eq!(g.used(1), 5, "every buffer went back to the guest");
        // And no more than the batch at a time, so receiving gets its turn.
        for n in 5..9u16 {
            g.queue_frame(n, &[9; 64]);
        }
        assert_eq!(send_queued(&mut g.st, &g.mem, &mut buf, 3, |_| {}), 3);
        assert!(g.st.queues[1].has_avail(&g.mem));
    }

    #[test]
    fn the_presence_frame_comes_from_the_machine_and_goes_to_everyone() {
        let mac = [0x02, 0xca, 0xbc, 0xcb, 0xe6, 0x35];
        let f = presence_frame(mac);
        assert_eq!(f.len(), 60);
        assert_eq!(&f[..6], &[0xff; 6]);
        assert_eq!(&f[6..12], &mac);
        assert_eq!(&f[12..14], &[0x80, 0x35]);
    }

    #[test]
    fn a_frame_bigger_than_the_old_2048_bytes_goes_out_whole() {
        let mut g = Guest::new();
        let jumbo: Vec<u8> = (0..9000u32).map(|i| i as u8).collect();
        g.queue_frame(0, &jumbo);
        let mut buf = vec![0u8; FRAME_MAX];
        let mut out = Vec::new();
        send_queued(&mut g.st, &g.mem, &mut buf, BATCH, |f| out.push(f.to_vec()));
        assert_eq!(out, [jumbo]);
    }

    #[test]
    fn a_frame_that_cannot_be_read_whole_is_not_sent_in_part() {
        let mut g = Guest::new();
        g.queue_frame(0, &[7; 100]);
        let mut small = vec![0u8; 64]; // stands for a frame longer than the buffer
        let mut out = Vec::new();
        assert_eq!(send_queued(&mut g.st, &g.mem, &mut small, BATCH, |f| out.push(f.to_vec())), 1);
        assert!(out.is_empty());
        assert_eq!(g.used(1), 1, "its buffer still goes back, or the guest runs out of them");
    }

    #[test]
    fn frames_are_received_while_the_guest_has_buffers_and_not_one_more() {
        let mut g = Guest::new();
        for n in 0..3u16 {
            g.offer(0, n, 0x200000 + n as u64 * 0x1000, 1526, true);
        }
        let mut given = 0;
        while g.st.queues[0].has_avail(&g.mem) {
            assert!(receive_one(&mut g.st, &g.mem, &[given as u8 + 1; 60]));
            given += 1;
        }
        assert_eq!(given, 3);
        assert_eq!(g.used(0), 3);
        assert_eq!(g.mem.read_slice(0x202000 + NET_HDR_LEN as u64, 60).unwrap(), [3u8; 60]);
        // With no buffer left the frame is not taken: it stays in the TAP.
        assert!(!g.st.queues[0].has_avail(&g.mem));
        assert!(!receive_one(&mut g.st, &g.mem, &[9; 60]));
        assert_eq!(g.used(0), 3);
    }

    #[test]
    fn the_driver_is_told_not_to_notify_only_while_a_pass_is_under_way() {
        let g = Guest::new();
        let flags = |q: usize| u16::from_le_bytes(g.mem.read_slice(USED[q], 2).unwrap()[..2].try_into().unwrap());
        assert_eq!((flags(0), flags(1)), (0, 0));
        hush(&g.st, &g.mem, true);
        assert_eq!((flags(0), flags(1)), (1, 1), "VRING_USED_F_NO_NOTIFY on both queues");
        // What the driver queues meanwhile is still found afterwards.
        g.queue_frame(0, b"queued while hushed");
        hush(&g.st, &g.mem, false);
        assert_eq!((flags(0), flags(1)), (0, 0), "and never left set: a saved machine must not carry it");
        assert!(g.st.queues[1].has_avail(&g.mem));
    }

    #[test]
    fn a_queue_the_driver_has_not_set_up_is_not_written_to() {
        let mut g = Guest::new();
        g.st.queues[1].ready = false;
        g.mem.write_slice(&0xABCDu16.to_le_bytes(), USED[1]).unwrap();
        hush(&g.st, &g.mem, true);
        assert_eq!(g.mem.read_slice(USED[1], 2).unwrap()[..2], 0xABCDu16.to_le_bytes());
    }

    /// What the driver waits for: the used index written after its
    /// available ring (queue of 256 entries).
    fn waits_for(g: &Guest, q: usize, index: u16) {
        g.mem.write_slice(&index.to_le_bytes(), AVAIL[q] + 4 + 256 * 2).unwrap();
    }

    #[test]
    fn with_the_event_index_the_driver_is_interrupted_when_its_mark_is_passed() {
        let mut g = Guest::new();
        g.st.agreed(VIRTIO_F_EVENT_IDX | VIRTIO_F_VERSION_1);
        assert!(g.st.queues[1].event_idx && g.st.queues[0].event_idx);
        for n in 0..6 { g.queue_frame(n, b"frame"); }
        let mut buf = vec![0u8; 4096];
        // The first time nothing is known of where the driver stands: it is told.
        assert_eq!(send_queued(&mut g.st, &g.mem, &mut buf, 2, |_| {}), 2);
        assert!(g.st.queues[1].should_interrupt(&g.mem));
        // It waits for the buffer that makes the used index 5: two more (to 4) are not it.
        waits_for(&g, 1, 4);
        send_queued(&mut g.st, &g.mem, &mut buf, 2, |_| {});
        assert!(!g.st.queues[1].should_interrupt(&g.mem), "used index 4 has not passed the mark");
        send_queued(&mut g.st, &g.mem, &mut buf, 1, |_| {});
        assert!(g.st.queues[1].should_interrupt(&g.mem), "used index 5 has");
        // Passed already and nothing new asked for: silence.
        send_queued(&mut g.st, &g.mem, &mut buf, 1, |_| {});
        assert!(!g.st.queues[1].should_interrupt(&g.mem));
    }

    #[test]
    fn with_the_event_index_notifications_are_asked_for_by_index_and_the_flag_is_left_alone() {
        let mut g = Guest::new();
        g.st.agreed(VIRTIO_F_EVENT_IDX);
        g.queue_frame(0, b"one"); g.queue_frame(1, b"two");
        let mut buf = vec![0u8; 4096];
        hush(&g.st, &g.mem, true);
        send_queued(&mut g.st, &g.mem, &mut buf, 2, |_| {});
        hush(&g.st, &g.mem, false);
        let at = |q: usize| u16::from_le_bytes(g.mem.read_slice(USED[q] + 4 + 256 * 8, 2).unwrap()[..2].try_into().unwrap());
        assert_eq!(at(1), 2, "tell me when you queue the buffer after the two I took");
        assert_eq!(g.mem.read_slice(USED[1], 2).unwrap()[..2], [0, 0], "the flag is not used");
    }

    #[test]
    fn a_machine_whose_driver_took_the_event_index_is_marked_as_needing_this_monitor() {
        // Other tests agree on features too, so only the difference is looked at.
        let before = CARDS_ON_NEWER.load(std::sync::atomic::Ordering::Acquire);
        let mut g = Guest::new();
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC);
        assert_eq!(CARDS_ON_NEWER.load(std::sync::atomic::Ordering::Acquire), before, "what a monitor of before offered marks nothing");
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX);
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX);
        assert!(CARDS_ON_NEWER.load(std::sync::atomic::Ordering::Acquire) > before);
        g.st.set_status(0); // the driver resets the card
        assert!(!g.st.queues[0].event_idx);
        g.st.agreed(0);
        // (not compared exactly: tests run side by side)
    }

    #[test]
    fn the_guest_is_interrupted_only_when_it_asks_to_be() {
        let g = Guest::new();
        assert!(g.st.queues[0].wants_interrupt(&g.mem));
        g.mem.write_slice(&1u16.to_le_bytes(), AVAIL[0]).unwrap(); // VRING_AVAIL_F_NO_INTERRUPT
        assert!(!g.st.queues[0].wants_interrupt(&g.mem));
        assert!(g.st.queues[1].wants_interrupt(&g.mem), "one queue's flag is not the other's");
    }

    #[test]
    fn a_notification_from_the_guest_wakes_the_data_plane() {
        use std::os::unix::io::AsRawFd;
        let mut st = NetState::new([2, 0, 0, 0, 0, 1]);
        let kick = st.kick().unwrap();
        let waiting = |fd: i32| {
            let mut p = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }];
            unsafe { libc::poll(p.as_mut_ptr(), 1, 0) }
        };
        assert_eq!(waiting(kick.as_raw_fd()), 0);
        st.mmio_write(REG_QUEUE_NOTIFY, 1);
        assert_eq!(waiting(kick.as_raw_fd()), 1);
        // Taken once, it does not wake again.
        kick.read().unwrap();
        assert_eq!(waiting(kick.as_raw_fd()), 0);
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
