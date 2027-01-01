//! device/display.rs -- a screen: a plain framebuffer the guest draws on.
//
// What the guest sees is the "bochs display" of QEMU (PCI 1234:1111, class
// "other display"), the simplest card there is a driver for everywhere:
// edk2's QemuVideoDxe makes a UEFI screen of it, Windows then draws on that
// screen with the basic display driver it ships, and Linux has `bochs`.
//
//   BAR 0   the picture: 16 MiB of memory the guest writes straight into
//   BAR 2   4 KiB of registers:
//             0x000  the monitor's description (EDID), 128 bytes
//             0x500  the "dispi" registers, 16 bits each: resolution, depth,
//                    enable, where in the memory the picture starts
//             0x600  two words about the registers themselves
//
// There is no VGA here: no text mode, no legacy ports, no BIOS ROM.
//
// The picture must be memory of the guest, not accesses the monitor is
// asked about one by one: a screen is millions of writes. So BAR 0 is given
// to KVM as a memory slot wherever the guest places it, and taken away when
// the guest moves it or stops decoding. The slot is mapped through `map`,
// which the machine gives; a test gives one that only remembers.

use std::sync::{Arc, Mutex};

use super::pci::{PciConfig, PciDevice};

/// Memory of the card. A picture of 1920x1200 at 32 bits fits twice.
pub const VRAM_SIZE: usize = 16 << 20;
const REGISTERS_SIZE: u32 = 0x1000;
/// What the screen is when the guest has not chosen: what the EDID prefers.
pub const PREFERRED: (u16, u16) = (1280, 800);

const INDEX_ID: usize = 0;
const INDEX_XRES: usize = 1;
const INDEX_YRES: usize = 2;
const INDEX_BPP: usize = 3;
const INDEX_ENABLE: usize = 4;
const INDEX_VIRT_WIDTH: usize = 6;
const INDEX_X_OFFSET: usize = 8;
const INDEX_Y_OFFSET: usize = 9;
const INDEX_VIDEO_MEMORY_64K: usize = 10;
const REGISTERS: usize = 11;
/// The newest version of the interface, which is the one implemented.
const DISPI_ID5: u16 = 0xB0C5;
const ENABLED: u16 = 0x01;

/// The card's memory, shared with the guest once KVM has it as a slot.
struct Vram(*mut u8);
// SAFETY: plain bytes that the guest writes at any moment anyway; nothing
// here relies on what they hold.
unsafe impl Send for Vram {}
unsafe impl Sync for Vram {}

impl Vram {
    fn new() -> anyhow::Result<Self> {
        // SAFETY: a fresh anonymous mapping, checked below.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), VRAM_SIZE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_ANONYMOUS, -1, 0) };
        anyhow::ensure!(ptr != libc::MAP_FAILED, "no memory for the screen: {}", std::io::Error::last_os_error());
        Ok(Self(ptr as *mut u8))
    }

    fn read(&self, at: usize, into: &mut [u8]) {
        if at.checked_add(into.len()).is_some_and(|end| end <= VRAM_SIZE) {
            // SAFETY: within the mapping, which lives as long as the process.
            unsafe { std::ptr::copy_nonoverlapping(self.0.add(at), into.as_mut_ptr(), into.len()) }
        } else {
            into.fill(0xFF);
        }
    }

    fn write(&self, at: usize, from: &[u8]) {
        if at.checked_add(from.len()).is_some_and(|end| end <= VRAM_SIZE) {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), self.0.add(at), from.len()) }
        }
    }
}

/// A picture taken off the screen: three bytes a point, red, green, blue.
#[derive(Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// The screen, as whoever looks at it holds it. The PCI device holds the
/// same one.
pub struct Screen {
    vram: Vram,
    registers: Mutex<[u16; REGISTERS]>,
}

impl Screen {
    pub fn new() -> anyhow::Result<Arc<Self>> {
        let mut registers = [0u16; REGISTERS];
        registers[INDEX_ID] = DISPI_ID5;
        registers[INDEX_VIDEO_MEMORY_64K] = (VRAM_SIZE >> 16) as u16;
        Ok(Arc::new(Self { vram: Vram::new()?, registers: Mutex::new(registers) }))
    }

    /// For tests elsewhere: a screen the guest has turned on at this
    /// size, 32 bits a point, all black.
    #[cfg(test)]
    pub fn turned_on(width: u16, height: u16) -> Arc<Self> {
        let screen = Self::new().unwrap();
        let mut r = screen.registers.lock().unwrap();
        (r[INDEX_XRES], r[INDEX_YRES], r[INDEX_BPP], r[INDEX_ENABLE]) = (width, height, 32, ENABLED);
        drop(r);
        screen
    }

    /// For tests elsewhere: what the guest does when it paints a point,
    /// and when it turns the screen off.
    #[cfg(test)]
    pub fn paint(&self, x: usize, y: usize, rgb: [u8; 3]) {
        let width = self.registers.lock().unwrap()[INDEX_XRES] as usize;
        self.vram.write((y * width + x) * 4, &[rgb[2], rgb[1], rgb[0], 0]);
    }

    #[cfg(test)]
    pub fn turn_off(&self) {
        self.registers.lock().unwrap()[INDEX_ENABLE] = 0;
    }

    /// The registers and the card's memory, for saving a machine. The
    /// memory goes as runs of equal points (how many, then the four bytes
    /// they all hold), in hexadecimal: a desktop is mostly runs, and the
    /// part of the memory nobody drew on is one.
    pub fn saved(&self) -> serde_json::Value {
        let registers = self.registers.lock().unwrap().to_vec();
        // SAFETY: the whole mapping, which lives as long as the process;
        // the machine is stopped while it is saved.
        let memory = unsafe { std::slice::from_raw_parts(self.vram.0, VRAM_SIZE) };
        let mut runs = String::new();
        let mut points = memory.chunks_exact(4);
        let mut held = points.next().map(|p| (1u32, p));
        let mut put = |count: u32, point: &[u8]| {
            use std::fmt::Write;
            let _ = write!(runs, "{count:08x}{:02x}{:02x}{:02x}{:02x}", point[0], point[1], point[2], point[3]);
        };
        for point in points {
            match &mut held {
                Some((count, same)) if *same == point => *count += 1,
                _ => {
                    if let Some((count, same)) = held { put(count, same) }
                    held = Some((1, point));
                }
            }
        }
        if let Some((count, same)) = held { put(count, same) }
        serde_json::json!({ "registers": registers, "memory": runs })
    }

    pub fn restore(&self, saved: &serde_json::Value) -> anyhow::Result<()> {
        let registers = saved["registers"].as_array().filter(|r| r.len() == REGISTERS).ok_or_else(|| anyhow::anyhow!("the saved screen's registers are missing"))?;
        let runs = saved["memory"].as_str().filter(|m| m.len() % 16 == 0 && m.is_ascii()).ok_or_else(|| anyhow::anyhow!("the saved screen's memory is missing or damaged"))?;
        let mut at = 0usize;
        for run in runs.as_bytes().chunks_exact(16) {
            let run = std::str::from_utf8(run)?;
            let count = u32::from_str_radix(&run[..8], 16)? as usize;
            let point = u32::from_str_radix(&run[8..], 16)?.to_be_bytes();
            anyhow::ensure!(count.checked_mul(4).and_then(|n| n.checked_add(at)).is_some_and(|end| end <= VRAM_SIZE), "the saved screen's memory is larger than the card's");
            if point == [0; 4] {
                // SAFETY: within the mapping, checked just above.
                unsafe { std::ptr::write_bytes(self.vram.0.add(at), 0, count * 4) }
            } else {
                for i in 0..count { self.vram.write(at + i * 4, &point) }
            }
            at += count * 4;
        }
        anyhow::ensure!(at == VRAM_SIZE, "the saved screen's memory is not whole");
        let mut mine = self.registers.lock().unwrap();
        for (register, saved) in mine.iter_mut().zip(registers) {
            *register = saved.as_u64().unwrap_or(0) as u16;
        }
        mine[INDEX_ID] = DISPI_ID5;
        mine[INDEX_VIDEO_MEMORY_64K] = (VRAM_SIZE >> 16) as u16;
        Ok(())
    }

    /// Where the card's memory is in this process, for KVM.
    pub fn host_address(&self) -> u64 {
        self.vram.0 as u64
    }

    /// What is on the screen now. An error says why there is nothing to
    /// show: the guest has not turned the screen on, or draws in a way
    /// that is not understood.
    pub fn picture(&self) -> anyhow::Result<Picture> {
        let r = *self.registers.lock().unwrap();
        anyhow::ensure!(r[INDEX_ENABLE] & ENABLED != 0, "the machine has not turned its screen on (yet)");
        let (width, height, bpp) = (r[INDEX_XRES] as usize, r[INDEX_YRES] as usize, r[INDEX_BPP] as usize);
        anyhow::ensure!(width != 0 && height != 0, "the machine has turned its screen on with no size");
        anyhow::ensure!(matches!(bpp, 32 | 24 | 16), "the machine draws at {bpp} bits a point, which is not understood");
        let bytes = bpp / 8;
        let stride = (r[INDEX_VIRT_WIDTH] as usize).max(width) * bytes;
        let start = r[INDEX_Y_OFFSET] as usize * stride + r[INDEX_X_OFFSET] as usize * bytes;
        anyhow::ensure!(start + (height - 1) * stride + width * bytes <= VRAM_SIZE, "the machine's screen ({width}x{height}) does not fit in the card's memory");
        let mut rgb = Vec::with_capacity(width * height * 3);
        let mut line = vec![0u8; width * bytes];
        for y in 0..height {
            self.vram.read(start + y * stride, &mut line);
            for point in line.chunks_exact(bytes) {
                match bytes {
                    // Blue first in memory, in both.
                    4 | 3 => rgb.extend_from_slice(&[point[2], point[1], point[0]]),
                    // Five bits of red, six of green, five of blue.
                    _ => {
                        let v = u16::from_le_bytes([point[0], point[1]]);
                        let (red, green, blue) = ((v >> 11) as u8, ((v >> 5) & 0x3F) as u8, (v & 0x1F) as u8);
                        rgb.extend_from_slice(&[red << 3 | red >> 2, green << 2 | green >> 4, blue << 3 | blue >> 2]);
                    }
                }
            }
        }
        Ok(Picture { width: width as u32, height: height as u32, rgb })
    }

    pub fn pci_device(self: &Arc<Self>, map: Box<dyn FnMut(Option<u64>) -> anyhow::Result<()> + Send>) -> Display {
        // Revision 2: the two words at 0x600 are there.
        let mut config = PciConfig::new(0x1234, 0x1111, 0x02, (0x03, 0x80, 0x00));
        config.set_subsystem(0x1AF4, 0x1100);
        config.set_memory_bar0(VRAM_SIZE as u32);
        config.set_memory_bar2(REGISTERS_SIZE);
        Display { config, screen: Arc::clone(self), edid: edid(PREFERRED.0, PREFERRED.1), map, mapped_at: None }
    }
}

/// The screen as a device on the PCI bus.
pub struct Display {
    config: PciConfig,
    screen: Arc<Screen>,
    edid: [u8; 128],
    /// Give the card's memory to the guest at this address, or take it away.
    map: Box<dyn FnMut(Option<u64>) -> anyhow::Result<()> + Send>,
    mapped_at: Option<u64>,
}

impl PciDevice for Display {
    fn config(&self) -> &PciConfig { &self.config }
    fn config_mut(&mut self) -> &mut PciConfig { &mut self.config }

    fn saved(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "config": self.config.saved(), "screen": self.screen.saved() }))
    }

    /// The memory goes back where the guest had put it, with what was on it.
    fn restore(&mut self, saved: &serde_json::Value) -> anyhow::Result<()> {
        self.config.restore(&saved["config"])?;
        self.screen.restore(&saved["screen"])?;
        self.config_written();
        anyhow::ensure!(self.mapped_at == self.config.bar0_range().map(|(base, _)| base).filter(|base| super::pci::in_mmio_window(*base, VRAM_SIZE as u64)), "the screen's memory could not be put back where the machine had it");
        Ok(())
    }

    /// The guest may have moved BAR 0, or turned decoding on or off: the
    /// memory follows. While a guest sizes the BAR it reads as a place
    /// outside the window, and the memory is nowhere for that moment.
    fn config_written(&mut self) {
        let wanted = self.config.bar0_range().map(|(base, _)| base).filter(|base| super::pci::in_mmio_window(*base, VRAM_SIZE as u64));
        if wanted == self.mapped_at {
            return;
        }
        match (self.map)(wanted) {
            Ok(()) => self.mapped_at = wanted,
            Err(e) => {
                // The guest still reaches the memory, one access at a time.
                tracing::warn!("display: the screen's memory could not be put at {wanted:x?}: {e:#}");
                self.mapped_at = None;
            }
        }
    }

    // Only reached while the memory is not mapped: slow, and right.
    fn bar_read(&mut self, offset: u64, data: &mut [u8]) {
        self.screen.vram.read(offset as usize, data);
    }

    fn bar_write(&mut self, offset: u64, data: &[u8]) {
        self.screen.vram.write(offset as usize, data);
    }

    fn bar2_read(&mut self, offset: u64, data: &mut [u8]) {
        let offset = offset as usize;
        let mut whole = [0u8; 8];
        let wide = data.len().min(8);
        match offset {
            0..=0x3FF => {
                for (i, byte) in whole[..wide].iter_mut().enumerate() {
                    *byte = self.edid.get(offset + i).copied().unwrap_or(0);
                }
            }
            0x500..=0x515 => {
                let value = self.screen.registers.lock().unwrap()[(offset - 0x500) / 2];
                let bytes = value.to_le_bytes();
                // A register is read whole, or one of its halves.
                whole[..2].copy_from_slice(&bytes);
                if offset & 1 != 0 {
                    whole[0] = bytes[1];
                    whole[1] = 0;
                }
            }
            // How many bytes of these words there are, and that the
            // picture is little-endian (which cannot be changed here).
            0x600 => whole[..4].copy_from_slice(&8u32.to_le_bytes()),
            0x604 => whole[..4].copy_from_slice(&0x1E1E_1E1Eu32.to_le_bytes()),
            _ => {}
        }
        data[..wide].copy_from_slice(&whole[..wide]);
    }

    fn bar2_write(&mut self, offset: u64, data: &[u8]) {
        let offset = offset as usize;
        if !(0x500..=0x515).contains(&offset) || offset & 1 != 0 || data.len() < 2 {
            return; // the EDID, the VGA ports nobody is behind, the rest
        }
        let index = (offset - 0x500) / 2;
        let value = u16::from_le_bytes([data[0], data[1]]);
        let mut registers = self.screen.registers.lock().unwrap();
        match index {
            INDEX_ID | INDEX_VIDEO_MEMORY_64K => {} // not the guest's to change
            INDEX_ENABLE => {
                let was = registers[INDEX_ENABLE];
                registers[INDEX_ENABLE] = value;
                if value & ENABLED != 0 && was & ENABLED == 0 {
                    tracing::info!("display: the guest turned the screen on, {}x{} at {} bits", registers[INDEX_XRES], registers[INDEX_YRES], registers[INDEX_BPP]);
                }
            }
            _ => registers[index] = value,
        }
    }
}

/// The description of a monitor that prefers `width` x `height`: the
/// firmware takes the size of its screen from it, and so does Windows,
/// which keeps the screen the firmware made.
fn edid(width: u16, height: u16) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    // Maker "CAI" in three letters of five bits, product 1, no serial.
    let maker = (3u16 << 10) | (1 << 5) | 9;
    e[8..10].copy_from_slice(&maker.to_be_bytes());
    e[10] = 0x01;
    e[16] = 1; // week
    e[17] = 36; // year 2026
    e[18] = 1; // EDID 1.4
    e[19] = 4;
    e[20] = 0xA5; // digital, 8 bits a colour, DisplayPort
    // About 100 points an inch.
    let (wide_mm, tall_mm) = (width as u32 * 254 / 1000, height as u32 * 254 / 1000);
    e[21] = (wide_mm / 10) as u8;
    e[22] = (tall_mm / 10) as u8;
    e[23] = 120; // gamma 2.2
    e[24] = 0x06; // RGB, the preferred timing is the first one, sRGB
    // The sRGB primaries and white point.
    e[25..35].copy_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);
    // No established timings; the eight standard ones unused.
    e[38..54].fill(0x01);

    // The preferred timing, at 75 pictures a second, blanking as QEMU
    // reckons it.
    let (w, h) = (width as u32, height as u32);
    let (x_front, x_sync, x_blank) = (w * 25 / 100, w * 3 / 100, w * 35 / 100);
    let (y_front, y_sync, y_blank) = (h * 5 / 1000, h * 5 / 1000, h * 35 / 1000);
    let clock = 75 * (w + x_blank) * (h + y_blank);
    let d = &mut e[54..72];
    d[0..2].copy_from_slice(&((clock / 10_000) as u16).to_le_bytes());
    d[2] = w as u8;
    d[3] = x_blank as u8;
    d[4] = ((w >> 8) << 4 | x_blank >> 8) as u8;
    d[5] = h as u8;
    d[6] = y_blank as u8;
    d[7] = ((h >> 8) << 4 | y_blank >> 8) as u8;
    d[8] = x_front as u8;
    d[9] = x_sync as u8;
    d[10] = ((y_front & 0xF) << 4 | (y_sync & 0xF)) as u8;
    d[11] = ((x_front >> 8) << 6 | (x_sync >> 8) << 4 | (y_front >> 4) << 2 | y_sync >> 4) as u8;
    d[12] = wide_mm as u8;
    d[13] = tall_mm as u8;
    d[14] = ((wide_mm >> 8) << 4 | tall_mm >> 8) as u8;
    d[17] = 0x18; // digital separate sync

    // Its name, the range it takes, and one descriptor left empty.
    let name = &mut e[72..90];
    name[3] = 0xFC;
    name[5..18].copy_from_slice(b"Caimanos\n    ");
    let range = &mut e[90..108];
    range[3] = 0xFD;
    range[5..10].copy_from_slice(&[50, 125, 30, 160, ((clock / 10_000_000) + 1) as u8]);
    range[10] = 0x01; // no more timing information
    range[11] = 0x0A;
    range[12..18].fill(0x20);
    e[108 + 3] = 0x10;

    e[127] = 0u8.wrapping_sub(e[..127].iter().fold(0u8, |sum, b| sum.wrapping_add(*b)));
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::pci::testutil::{cfg_read32, cfg_write32};
    use crate::device::pci::{PciHostBridge, HOST_BRIDGE_CLOUDHV};

    type Maps = Arc<Mutex<Vec<Option<u64>>>>;

    fn plugged() -> (PciHostBridge, Arc<Screen>, u8, Maps) {
        let maps: Maps = Default::default();
        let seen = Arc::clone(&maps);
        let screen = Screen::new().unwrap();
        let mut bus = PciHostBridge::new(HOST_BRIDGE_CLOUDHV);
        let slot = bus.add_device_at(31, Box::new(screen.pci_device(Box::new(move |at| {
            seen.lock().unwrap().push(at);
            Ok(())
        }))));
        (bus, screen, slot, maps)
    }

    fn register(bus: &mut PciHostBridge, bar2: u64, index: usize) -> u16 {
        let mut b = [0u8; 2];
        assert!(bus.mmio_read(bar2 + 0x500 + index as u64 * 2, &mut b));
        u16::from_le_bytes(b)
    }

    fn set(bus: &mut PciHostBridge, bar2: u64, index: usize, value: u16) {
        assert!(bus.mmio_write(bar2 + 0x500 + index as u64 * 2, &value.to_le_bytes()));
    }

    fn bars(bus: &PciHostBridge, slot: u8) -> (u64, u64) {
        ((cfg_read32(bus, slot, 0x10) & !0xF) as u64, (cfg_read32(bus, slot, 0x18) & !0xF) as u64)
    }

    #[test]
    fn it_is_the_card_the_firmware_and_linux_look_for() {
        let (mut bus, _screen, slot, _) = plugged();
        assert_eq!(slot, 31);
        assert_eq!(cfg_read32(&bus, slot, 0x00), 0x1111_1234);
        // Class "display, other": not a VGA card.
        assert_eq!(cfg_read32(&bus, slot, 0x08) >> 8, 0x03_80_00);
        // BAR sizing: 16 MiB of picture, 4 KiB of registers, both memory.
        let (bar0, bar2) = bars(&bus, slot);
        cfg_write32(&mut bus, slot, 0x10, 0xFFFF_FFFF);
        assert_eq!(cfg_read32(&bus, slot, 0x10), 0xFF00_0000);
        cfg_write32(&mut bus, slot, 0x10, bar0 as u32);
        cfg_write32(&mut bus, slot, 0x18, 0xFFFF_FFFF);
        assert_eq!(cfg_read32(&bus, slot, 0x18), 0xFFFF_F000);
        cfg_write32(&mut bus, slot, 0x18, bar2 as u32);
        assert_eq!(register(&mut bus, bar2, INDEX_ID), 0xB0C5);
        assert_eq!(register(&mut bus, bar2, INDEX_VIDEO_MEMORY_64K), 256);
        // The guest cannot change what the card is.
        set(&mut bus, bar2, INDEX_ID, 0);
        assert_eq!(register(&mut bus, bar2, INDEX_ID), 0xB0C5);
        let mut word = [0u8; 4];
        bus.mmio_read(bar2 + 0x600, &mut word);
        assert_eq!(u32::from_le_bytes(word), 8);
        bus.mmio_read(bar2 + 0x604, &mut word);
        assert_eq!(u32::from_le_bytes(word), 0x1E1E_1E1E);
    }

    #[test]
    fn the_edid_is_whole_and_prefers_the_size_the_firmware_will_read() {
        let (mut bus, _screen, slot, _) = plugged();
        let (_, bar2) = bars(&bus, slot);
        let mut e = [0u8; 128];
        for (i, byte) in e.iter_mut().enumerate() {
            bus.mmio_read(bar2 + i as u64, std::slice::from_mut(byte));
        }
        assert_eq!(&e[..8], &[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
        assert_eq!(e.iter().fold(0u8, |s, b| s.wrapping_add(*b)), 0);
        assert_eq!(e[126], 0, "no extension blocks");
        // As edk2's QemuVideoBochsEdid reads it.
        assert!(e[54] != 0 || e[55] != 0);
        let x = e[56] as u32 | ((e[58] as u32 & 0xF0) << 4);
        let y = e[59] as u32 | ((e[61] as u32 & 0xF0) << 4);
        assert_eq!((x, y), (1280, 800));
        // Read four bytes at a time, as a driver may.
        let mut four = [0u8; 4];
        bus.mmio_read(bar2 + 4, &mut four);
        assert_eq!(four, [0xFF, 0xFF, 0xFF, 0x00]);
    }

    #[test]
    fn the_memory_follows_the_bar_and_is_nowhere_while_it_is_sized() {
        let (mut bus, _screen, slot, maps) = plugged();
        let (bar0, _) = bars(&bus, slot);
        assert_eq!(*maps.lock().unwrap(), vec![Some(bar0)], "placed when plugged, as firmware leaves it");
        // Sizing: all ones is no place for it.
        cfg_write32(&mut bus, slot, 0x10, 0xFFFF_FFFF);
        cfg_write32(&mut bus, slot, 0x10, 0xE000_0000);
        assert_eq!(*maps.lock().unwrap(), vec![Some(bar0), None, Some(0xE000_0000)]);
        // Decoding off and on again.
        let command = cfg_read32(&bus, slot, 0x04);
        cfg_write32(&mut bus, slot, 0x04, command & !0x2);
        cfg_write32(&mut bus, slot, 0x04, command);
        assert_eq!(maps.lock().unwrap()[3..], [None, Some(0xE000_0000)]);
        // A write that changes nothing asks for nothing.
        cfg_write32(&mut bus, slot, 0x3C, 0x0B);
        assert_eq!(maps.lock().unwrap().len(), 5);
    }

    #[test]
    fn a_picture_is_what_the_guest_drew() {
        let (mut bus, screen, slot, _) = plugged();
        let (bar0, bar2) = bars(&bus, slot);
        assert!(screen.picture().unwrap_err().to_string().contains("not turned its screen on"));
        set(&mut bus, bar2, INDEX_XRES, 4);
        set(&mut bus, bar2, INDEX_YRES, 2);
        set(&mut bus, bar2, INDEX_BPP, 32);
        set(&mut bus, bar2, INDEX_VIRT_WIDTH, 8); // lines wider than the picture
        set(&mut bus, bar2, INDEX_ENABLE, 0x41);
        // Through the BAR, as before KVM has the memory: blue, green, red.
        assert!(bus.mmio_write(bar0, &[0x10, 0x20, 0x30, 0x00]));
        assert!(bus.mmio_write(bar0 + 8 * 4 + 3 * 4, &[0xAA, 0xBB, 0xCC, 0x00]));
        let p = screen.picture().unwrap();
        assert_eq!((p.width, p.height, p.rgb.len()), (4, 2, 24));
        assert_eq!(&p.rgb[..3], &[0x30, 0x20, 0x10]);
        assert_eq!(&p.rgb[21..], &[0xCC, 0xBB, 0xAA]);
        let mut back = [0u8; 4];
        assert!(bus.mmio_read(bar0, &mut back));
        assert_eq!(back, [0x10, 0x20, 0x30, 0x00]);

        // Sixteen bits: pure red.
        set(&mut bus, bar2, INDEX_BPP, 16);
        set(&mut bus, bar2, INDEX_VIRT_WIDTH, 4);
        assert!(bus.mmio_write(bar0, &0xF800u16.to_le_bytes()));
        assert_eq!(&screen.picture().unwrap().rgb[..3], &[0xFF, 0x00, 0x00]);

        // A size that cannot be in the memory is said, not read.
        set(&mut bus, bar2, INDEX_BPP, 32);
        set(&mut bus, bar2, INDEX_XRES, 8000);
        set(&mut bus, bar2, INDEX_YRES, 8000);
        assert!(screen.picture().unwrap_err().to_string().contains("does not fit"));
        set(&mut bus, bar2, INDEX_BPP, 8);
        assert!(screen.picture().unwrap_err().to_string().contains("8 bits"));
    }

    #[test]
    fn a_saved_screen_comes_back_as_it_was() {
        let (mut bus, screen, slot, _) = plugged();
        cfg_write32(&mut bus, slot, 0x10, 0xE000_0000);
        let command = cfg_read32(&bus, slot, 0x04);
        cfg_write32(&mut bus, slot, 0x04, command | 0x2);
        {
            let mut r = screen.registers.lock().unwrap();
            (r[INDEX_XRES], r[INDEX_YRES], r[INDEX_BPP], r[INDEX_ENABLE]) = (1280, 800, 32, ENABLED);
        }
        screen.paint(0, 0, [1, 2, 3]);
        screen.paint(7, 5, [200, 100, 50]);
        screen.paint(1279, 799, [9, 8, 7]);
        screen.vram.write(VRAM_SIZE - 4, &[0xAA, 0xBB, 0xCC, 0xDD]);
        let saved = bus.saved().unwrap();
        // Mostly runs: far smaller than the card's memory.
        assert!(saved.to_string().len() < 4096, "{}", saved.to_string().len());

        let (mut other, came, slot, maps) = plugged();
        other.restore(&saved).unwrap();
        assert_eq!(maps.lock().unwrap().last(), Some(&Some(0xE000_0000)));
        assert_eq!(bars(&other, slot).0, 0xE000_0000);
        let (was, is) = (screen.picture().unwrap(), came.picture().unwrap());
        assert_eq!((is.width, is.height), (1280, 800));
        assert!(was.rgb == is.rgb);
        let mut last = [0u8; 4];
        came.vram.read(VRAM_SIZE - 4, &mut last);
        assert_eq!(last, [0xAA, 0xBB, 0xCC, 0xDD]);
    }

    #[test]
    fn a_damaged_saved_screen_is_refused() {
        let screen = Screen::new().unwrap();
        let mut saved = screen.saved();
        saved["memory"] = serde_json::json!("0000000100000000");
        assert!(screen.restore(&saved).unwrap_err().to_string().contains("not whole"));
        saved["memory"] = serde_json::json!("ffffffff00000000");
        assert!(screen.restore(&saved).is_err());
    }
}
