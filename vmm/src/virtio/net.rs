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
/// The guest may hand over frames whose sum is still to be worked out.
const VIRTIO_NET_F_CSUM: u64 = 1 << 0;
/// The guest takes frames whose sum is still to be worked out.
const VIRTIO_NET_F_GUEST_CSUM: u64 = 1 << 1;
/// The guest takes TCP segments longer than a frame, over IPv4 and IPv6.
const VIRTIO_NET_F_GUEST_TSO4: u64 = 1 << 7;
const VIRTIO_NET_F_GUEST_TSO6: u64 = 1 << 8;
/// The guest may hand over TCP segments longer than a frame.
const VIRTIO_NET_F_HOST_TSO4: u64 = 1 << 11;
const VIRTIO_NET_F_HOST_TSO6: u64 = 1 << 12;
/// A received frame may be spread over several of the guest's buffers.
const VIRTIO_NET_F_MRG_RXBUF: u64 = 1 << 15;
/// Work the card and the guest leave to each other: all of it rests on the
/// header that goes in front of every frame, to and from the TAP.
const OFFLOADS: u64 = VIRTIO_NET_F_CSUM | VIRTIO_NET_F_GUEST_CSUM
    | VIRTIO_NET_F_GUEST_TSO4 | VIRTIO_NET_F_GUEST_TSO6
    | VIRTIO_NET_F_HOST_TSO4 | VIRTIO_NET_F_HOST_TSO6
    | VIRTIO_NET_F_MRG_RXBUF;

/// Which monitor a card needs, by what its driver took: 1, any; 2, one
/// that knows the event index; 3, one that knows the offloads. (4, one
/// that knows interrupts by message, is not the driver's doing but the
/// card's shape: see [`level_needed`].) It is the
/// format a machine is saved and sent in, so that a monitor that does not
/// know what the driver counts on refuses the machine at the first word
/// instead of running it with a card that would hang or corrupt.
fn level_of(features: u64) -> u8 {
    if features & OFFLOADS != 0 { 3 } else if features & VIRTIO_F_EVENT_IDX != 0 { 2 } else { 1 }
}

/// How many cards of this machine stand at level 2 and at level 3.
static CARDS_AT: [std::sync::atomic::AtomicU32; 2] =
    [std::sync::atomic::AtomicU32::new(0), std::sync::atomic::AtomicU32::new(0)];

/// The highest level any card of this machine stands at, as its drivers
/// are now: the format to save and send it in.
pub fn level_needed() -> u64 {
    use std::sync::atomic::Ordering::Acquire;
    // A card that shows the guest an MSI-X table: the guest may be
    // counting on its vectors, or start to at any moment.
    if super::msix::any_shown() { 4 } else if CARDS_AT[1].load(Acquire) > 0 { 3 } else if CARDS_AT[0].load(Acquire) > 0 { 2 } else { 1 }
}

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
    /// Where this card is counted in CARDS_AT (see `level_of`).
    level:               u8,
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
            level:               1,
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
    fn features(&self) -> u64 { VIRTIO_NET_F_MAC | VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX | OFFLOADS }
    fn agreed(&mut self, features: u64) {
        use std::sync::atomic::Ordering::AcqRel;
        let (was, is) = (self.level, level_of(features));
        self.level = is;
        if was != is {
            if is > 1 { CARDS_AT[is as usize - 2].fetch_add(1, AcqRel); }
            if was > 1 { CARDS_AT[was as usize - 2].fetch_sub(1, AcqRel); }
        }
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
    /// Interrupts by message, which a card on PCI offers besides its line.
    pub msix: Option<Arc<super::msix::Msix>>,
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

        use std::os::unix::io::AsRawFd;
        let msix = pci_gsi.map(|_| Arc::new(super::msix::Msix::new(vm_fd.as_raw_fd(), 2)));
        Ok(Self { state, irqfd, msix, presence: Arc::new(std::sync::atomic::AtomicU32::new(0)) })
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
        let msix = self.msix.clone();

        thread::Builder::new()
            .name("virtio-net-dp".into())
            .spawn(move || {
                if let Err(e) = dataplane_loop(tap_name, state, irqfd, msix, kick, mem, presence) {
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
pub(crate) fn presence_frame(mac: [u8; 6]) -> Vec<u8> {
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

/// The virtio-net header in front of every frame, in the guest's buffers
/// and in the TAP alike (the TAP is opened to carry it): flags, kind and
/// size of segment, where the sum goes, and how many buffers the frame
/// takes. All zeros for a frame with nothing left to do.
const NET_HDR_LEN: usize = 12;
/// Where the header says how many buffers the frame was spread over.
const NUM_BUFFERS_AT: usize = 10;

/// The room for writing in a chain of the guest's buffers.
fn room(chain: &[super::queue::Descriptor]) -> usize {
    chain.iter().filter(|d| d.flags & VIRTQ_DESC_F_WRITE != 0).map(|d| d.len as usize).sum()
}

/// Copy as much of `bytes` as fits into the writable buffers of a chain.
/// Drivers lay those out differently: Linux posts one buffer for header and
/// data, FreeBSD a 12-byte buffer for the header and a second one for the
/// data. Returns the bytes written.
fn fill(mem: &GuestMemory, chain: &[super::queue::Descriptor], bytes: &[u8]) -> u32 {
    let mut done = 0;
    for d in chain.iter().filter(|d| d.flags & VIRTQ_DESC_F_WRITE != 0) {
        if done == bytes.len() {
            break;
        }
        let n = (bytes.len() - done).min(d.len as usize);
        if mem.write_slice(&bytes[done..done + n], d.addr).is_err() {
            break;
        }
        done += n;
    }
    done as u32
}

/// What the TAP may hand over undone, for what the driver took.
fn undone_for(features: u64) -> u32 {
    use super::tap::{TUN_F_CSUM, TUN_F_TSO4, TUN_F_TSO6};
    // A long segment always comes with its sum to be worked out.
    if features & VIRTIO_NET_F_GUEST_CSUM == 0 {
        return 0;
    }
    let mut undone = TUN_F_CSUM;
    if features & VIRTIO_NET_F_GUEST_TSO4 != 0 { undone |= TUN_F_TSO4; }
    if features & VIRTIO_NET_F_GUEST_TSO6 != 0 { undone |= TUN_F_TSO6; }
    undone
}

// -- Data plane ------------------------------------------------------------

/// The largest frame handled, with its header: what a guest can send with
/// any MTU it may set.
const FRAME_MAX: usize = 65536 + 64;
/// Frames moved one way before looking the other way, so that neither
/// direction starves the other.
const BATCH: usize = 64;
/// The longest the data plane sleeps with nothing to do. Nothing should
/// need it: the driver's notification and the TAP wake it. It is there so
/// that a wake-up missed for a reason not thought of costs a tenth of a
/// second and not a hung network.
const SAFETY_NET_MS: i32 = 100;

/// Send what the guest has queued, at most `limit` frames, each handed to
/// `out` with its virtio header in front, as the TAP takes it. Returns how many buffers went back to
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
            out(&buf[..total]);
        }
        st.queues[1].add_used(mem, head, 0);
        done += 1;
    }
    done
}

/// What became of a frame offered to the guest.
#[derive(Debug, PartialEq)]
enum Given {
    /// It is the guest's now (or it could never fit and is gone).
    Yes,
    /// The guest has not enough buffers waiting; nothing was touched and
    /// the frame is to be offered again when it has.
    NoRoom,
}

/// Give the guest one received frame, `packet`: its header as it came from
/// the TAP, then the frame. With mergeable buffers it is spread over as
/// many of the guest's buffers as it takes, handed back all at once;
/// without, it goes whole into one.
fn give(st: &mut NetState, mem: &GuestMemory, packet: &mut [u8]) -> Given {
    let merge = st.driver_features & VIRTIO_NET_F_MRG_RXBUF != 0;
    let mut taken = Vec::new();
    let mut space = 0;
    while space < packet.len() {
        let Some(head) = st.queues[0].next_avail(mem) else {
            st.queues[0].give_back(taken.len() as u16);
            return Given::NoRoom;
        };
        let chain = st.queues[0].read_chain(mem, head);
        space += room(&chain);
        taken.push((head, chain));
        if space >= packet.len() {
            break;
        }
        if !merge {
            // Hand the buffer back even though the frame did not fit
            // (length 0, the driver discards it); keeping it would leak
            // one receive buffer per oversized frame.
            st.queues[0].add_used(mem, head, 0);
            return Given::Yes;
        }
        if taken.len() >= st.queues[0].size as usize {
            // Every buffer there can be and still no room: no waiting
            // will make it fit.
            st.queues[0].give_back(taken.len() as u16);
            return Given::Yes;
        }
    }
    packet[NUM_BUFFERS_AT..NUM_BUFFERS_AT + 2].copy_from_slice(&(taken.len() as u16).to_le_bytes());
    let mut done = 0;
    let mut used = Vec::with_capacity(taken.len());
    for (head, chain) in &taken {
        let n = fill(mem, chain, &packet[done..]);
        done += n as usize;
        used.push((*head, n));
    }
    st.queues[0].add_used_many(mem, &used);
    Given::Yes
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
    msix:     Option<Arc<super::msix::Msix>>,
    kick:     EventFd,
    mem:      Arc<GuestMemory>,
    presence: Arc<std::sync::atomic::AtomicU32>,
) -> Result<()> {
    let mut tap = Tap::with_header(&tap_name, NET_HDR_LEN as i32)?;
    tap.up()?;
    // What the TAP was last told it may hand over undone.
    let mut undone = 0u32;
    // A frame taken from the TAP that the guest had no room for yet: its
    // length in `rx_buf`.
    let mut waiting: Option<usize> = None;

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
                let mut said = vec![0u8; NET_HDR_LEN];
                said.extend_from_slice(&presence_frame(mac));
                let _ = tap.send(&said);
                told_at = std::time::Instant::now();
                let _ = presence.compare_exchange(left, left - 1, AcqRel, std::sync::atomic::Ordering::Acquire);
            }
        }

        let (interrupt, more, frames_wanted) = {
            let mut st = state.lock().unwrap();

            // The TAP hands over undone only what this driver takes. When
            // that changes (another driver after a restart, a machine just
            // arrived) what waits in the TAP was made for the other one:
            // it is thrown away, as a wire loses frames when a card resets.
            let wanted = undone_for(st.driver_features);
            if wanted != undone {
                match tap.takes(wanted) {
                    Ok(()) => undone = wanted,
                    Err(e) => warn!("virtio-net: {e}"),
                }
                waiting = None;
                while tap.recv(&mut rx_buf).is_some() {}
            }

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
            while received < BATCH {
                let n = match waiting {
                    Some(n) => n,
                    None => {
                        if !st.queues[0].has_avail(&mem) { break }
                        let Some(n) = tap.recv(&mut rx_buf) else { break };
                        if n <= NET_HDR_LEN { continue }
                        n
                    }
                };
                // A frame the guest has not all the buffers for yet is
                // kept and offered again when it adds some.
                if give(&mut st, &mem, &mut rx_buf[..n]) == Given::NoRoom {
                    waiting = Some(n);
                    break;
                }
                waiting = None;
                received += 1;
            }

            // One interrupt for all of it, and only if the driver is not
            // already at work on the queue that changed.
            // Both are asked, each for its own buffers: asking is also
            // what moves on the mark the event index is judged from.
            let for_sent = sent > 0 && st.queues[1].should_interrupt(&mem);
            let for_received = received > 0 && st.queues[0].should_interrupt(&mem);
            let interrupt = for_sent || for_received;
            // By message, each queue with its own vector and nothing for
            // the guest to read; or by the line, with the reason in the ISR.
            let by_message = msix.as_ref().is_some_and(|m| m.enabled());
            if interrupt && !by_message {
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
            let how = match (interrupt, by_message) {
                (false, _) => (false, false, false),
                (true, false) => (true, false, false),
                (true, true) => (false, for_received, for_sent),
            };
            (how, more, waiting.is_none() && st.queues[0].has_avail(&mem))
        };
        let (by_line, for_received, for_sent) = interrupt;
        if by_line {
            let _ = irqfd.write(1);
        }
        if let Some(m) = &msix {
            if for_received { m.interrupt_queue(0); }
            if for_sent { m.interrupt_queue(1); }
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

    /// A frame as it would come without anything undone: a header of
    /// zeros in front. True if the guest had a buffer for it.
    fn receive_one(st: &mut NetState, mem: &GuestMemory, frame: &[u8]) -> bool {
        let mut packet = vec![0u8; NET_HDR_LEN];
        packet.extend_from_slice(frame);
        give(st, mem, &mut packet) == Given::Yes
    }

    fn write_rx_frame(mem: &GuestMemory, chain: &[Descriptor], frame: &[u8]) -> u32 {
        let mut packet = vec![0u8; NET_HDR_LEN];
        packet.extend_from_slice(frame);
        if room(chain) < packet.len() { 0 } else { fill(mem, chain, &packet) }
    }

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
        assert_eq!(out[3][NET_HDR_LEN..], vec![4u8; 100]);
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
        assert_eq!(out.len(), 1);
        assert!(out[0][NET_HDR_LEN..] == jumbo[..], "the frame is not what the guest queued");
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
    fn what_the_driver_took_says_which_monitor_the_machine_needs() {
        assert_eq!(level_of(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC), 1, "what every monitor offered");
        assert_eq!(level_of(VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX), 2);
        assert_eq!(level_of(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MRG_RXBUF), 3);
        assert_eq!(level_of(VIRTIO_F_EVENT_IDX | VIRTIO_NET_F_CSUM), 3);
        // Other tests agree on features too, so only the difference is looked at.
        use std::sync::atomic::Ordering::Acquire;
        let mut g = Guest::new();
        let before = (CARDS_AT[0].load(Acquire), CARDS_AT[1].load(Acquire));
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX);
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX);
        assert!(CARDS_AT[0].load(Acquire) > before.0 || level_needed() >= 2);
        assert!(level_needed() >= 2);
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_F_EVENT_IDX | VIRTIO_NET_F_HOST_TSO4 | VIRTIO_NET_F_CSUM);
        assert!(level_needed() >= 3);
        assert_eq!(g.st.level, 3);
        g.st.set_status(0); // the driver resets the card
        assert_eq!(g.st.level, 1);
        assert!(!g.st.queues[0].event_idx);
    }

    #[test]
    fn a_frame_goes_to_the_tap_with_the_header_the_guest_put_on_it() {
        let mut g = Guest::new();
        let at = 0x100000u64;
        // "work out the sum, it starts at 34 and goes 16 further on; a TCP segment over IPv4 of 1448"
        let header = [1u8, 1, 54, 0, 0xa8, 0x05, 34, 0, 16, 0, 0, 0];
        g.mem.write_slice(&header, at).unwrap();
        g.mem.write_slice(&[7u8; 3000], at + 12).unwrap();
        g.offer(1, 0, at, 3012, false);
        let mut buf = vec![0u8; FRAME_MAX];
        let mut out = Vec::new();
        send_queued(&mut g.st, &g.mem, &mut buf, BATCH, |f| out.push(f.to_vec()));
        assert_eq!(out[0][..12], header);
        assert_eq!(out[0].len(), 3012);
    }

    fn used_entry(g: &Guest, n: u64) -> (u32, u32) {
        let e = g.mem.read_slice(USED[0] + 4 + n * 8, 8).unwrap();
        (u32::from_le_bytes(e[..4].try_into().unwrap()), u32::from_le_bytes(e[4..8].try_into().unwrap()))
    }

    #[test]
    fn a_long_frame_is_spread_over_the_guests_buffers_and_handed_back_at_once() {
        let mut g = Guest::new();
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MRG_RXBUF);
        for n in 0..4u16 {
            g.offer(0, n, 0x200000 + n as u64 * 0x1000, 1536, true);
        }
        let mut packet = vec![0u8; NET_HDR_LEN];
        packet.extend((0..4000u32).map(|i| i as u8));
        assert_eq!(give(&mut g.st, &g.mem, &mut packet), Given::Yes);
        assert_eq!(g.used(0), 3, "4012 bytes over buffers of 1536: three of them");
        assert_eq!(used_entry(&g, 0), (0, 1536));
        assert_eq!(used_entry(&g, 1), (1, 1536));
        assert_eq!(used_entry(&g, 2), (2, 4012 - 2 * 1536));
        let first = g.mem.read_slice(0x200000, 1536).unwrap();
        assert_eq!(first[NUM_BUFFERS_AT..NUM_BUFFERS_AT + 2], [3, 0], "the header says how many");
        assert_eq!(first[12..], packet[12..1536]);
        assert_eq!(g.mem.read_slice(0x201000, 1536).unwrap(), packet[1536..3072]);
        assert_eq!(g.mem.read_slice(0x202000, 940).unwrap(), packet[3072..]);
        // A short one takes one buffer and says so.
        let mut short = vec![0u8; NET_HDR_LEN + 60];
        assert_eq!(give(&mut g.st, &g.mem, &mut short), Given::Yes);
        assert_eq!(g.used(0), 4);
        assert_eq!(g.mem.read_slice(0x203000 + NUM_BUFFERS_AT as u64, 2).unwrap(), [1, 0]);
    }

    #[test]
    fn a_frame_the_guest_has_not_all_the_buffers_for_waits_and_touches_nothing() {
        let mut g = Guest::new();
        g.st.agreed(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MRG_RXBUF);
        g.offer(0, 0, 0x200000, 1536, true);
        g.offer(0, 1, 0x201000, 1536, true);
        let mut packet = vec![5u8; NET_HDR_LEN + 4000];
        assert_eq!(give(&mut g.st, &g.mem, &mut packet), Given::NoRoom);
        assert_eq!(g.used(0), 0, "nothing handed back");
        assert_eq!(g.mem.read_slice(0x200000, 16).unwrap(), [0u8; 16], "nothing written");
        // The guest adds a buffer: the same frame now goes, from the first buffer on.
        g.offer(0, 2, 0x202000, 1536, true);
        assert_eq!(give(&mut g.st, &g.mem, &mut packet), Given::Yes);
        assert_eq!(g.used(0), 3);
        assert_eq!(used_entry(&g, 0), (0, 1536));
    }

    #[test]
    fn without_mergeable_buffers_a_frame_goes_whole_into_one_or_not_at_all() {
        let mut g = Guest::new();
        g.offer(0, 0, 0x200000, 1536, true);
        g.offer(0, 1, 0x201000, 1536, true);
        let mut packet = vec![5u8; NET_HDR_LEN + 4000];
        assert_eq!(give(&mut g.st, &g.mem, &mut packet), Given::Yes);
        assert_eq!(g.used(0), 1, "its buffer goes back");
        assert_eq!(used_entry(&g, 0), (0, 0), "empty");
        let mut fits = vec![6u8; NET_HDR_LEN + 100];
        assert_eq!(give(&mut g.st, &g.mem, &mut fits), Given::Yes);
        assert_eq!(used_entry(&g, 1), (1, 112));
        assert_eq!(g.mem.read_slice(0x201000 + NUM_BUFFERS_AT as u64, 2).unwrap(), [1, 0]);
    }

    #[test]
    fn the_tap_hands_over_undone_only_what_the_driver_takes() {
        use crate::virtio::tap::{TUN_F_CSUM, TUN_F_TSO4, TUN_F_TSO6};
        assert_eq!(undone_for(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_CSUM | VIRTIO_NET_F_HOST_TSO4), 0, "what the guest may send says nothing of what it takes");
        assert_eq!(undone_for(VIRTIO_NET_F_GUEST_CSUM), TUN_F_CSUM);
        assert_eq!(undone_for(VIRTIO_NET_F_GUEST_CSUM | VIRTIO_NET_F_GUEST_TSO4 | VIRTIO_NET_F_GUEST_TSO6), TUN_F_CSUM | TUN_F_TSO4 | TUN_F_TSO6);
        assert_eq!(undone_for(VIRTIO_NET_F_GUEST_TSO4), 0, "long segments without sums are not a thing");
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
