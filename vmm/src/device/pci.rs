//! device/pci.rs -- PCI bus 0: host bridge, config mechanism #1, device slots.
//
// Config access: CONFIG_ADDRESS at 0xCF8 (a 32-bit latch) and CONFIG_DATA at
// 0xCFC. Absent devices read back all ones.
//
// Devices plug into a slot and implement PciDevice. Each device owns a
// PciConfig (its 256-byte configuration space) and, optionally, one 32-bit
// memory BAR whose accesses the bus routes back to it. A device may have a
// second memory BAR, BAR 2: a display has its picture in BAR 0 and its
// registers in BAR 2.
//
// BARs are placed and memory decoding enabled when a device is plugged, the
// way platform firmware leaves them: Rust Hypervisor Firmware uses the BARs
// it finds and never touches the command register. A guest OS is free to
// move them within the window the DSDT gives the host bridge
// (0xC0000000-0xFBFFFFFF, the range edk2 allocates from).
//
// Interrupts are INTx only for now. Slot n raises INTA on the GSI given by
// intx_gsi(n); the DSDT's _PRT says the same thing to the guest.

pub const PCI_CONFIG_ADDRESS: u16 = 0xCF8;
pub const PCI_CONFIG_DATA: u16 = 0xCFC;

const SLOTS: usize = 32;

/// 32-bit MMIO window of the host bridge; must match _CRS in acpi/dsdt.asl.
const MMIO32_WINDOW: std::ops::Range<u64> = 0xC000_0000..0xFC00_0000;

/// Whether `size` bytes at `base` lie in the window devices may be placed in.
pub fn in_mmio_window(base: u64, size: u64) -> bool {
    base >= MMIO32_WINDOW.start && base.checked_add(size).is_some_and(|end| end <= MMIO32_WINDOW.end)
}

/// GSI wired to INTA of a slot. Must match _PRT in acpi/dsdt.asl and the
/// level-triggered overrides in the MADT (acpi/mod.rs).
pub const PCI_INTX_GSIS: [u32; 2] = [10, 11];
pub fn intx_gsi(slot: u8) -> u32 {
    PCI_INTX_GSIS[(slot as usize + 1) % PCI_INTX_GSIS.len()]
}

const REG_COMMAND: usize = 0x04;
const REG_STATUS: usize = 0x06;
const REG_BAR0: usize = 0x10;
const REG_CAP_PTR: usize = 0x34;
const REG_INTERRUPT_LINE: usize = 0x3C;
const REG_INTERRUPT_PIN: usize = 0x3D;
const COMMAND_IO: u8 = 0x01;
const COMMAND_MEMORY: u8 = 0x02;
const REG_BAR1: usize = 0x14;
const REG_BAR2: usize = 0x18;
/// Where the first I/O BAR is placed; inside the window the DSDT gives PCI.
const IO_BAR_BASE: u16 = 0xC000;
const BAR_TYPE_64: u8 = 0x04;
const STATUS_CAP_LIST: u8 = 0x10;

pub trait PciDevice: Send {
    /// What the device holds, for saving a machine. `None`: this device
    /// cannot be saved yet, and neither can a machine that has it.
    fn saved(&self) -> Option<serde_json::Value> { None }
    /// Put back what `saved` gave. The device is as it is at start.
    fn restore(&mut self, _saved: &serde_json::Value) -> anyhow::Result<()> {
        anyhow::bail!("this device cannot be restored")
    }
    fn config(&self) -> &PciConfig;
    fn config_mut(&mut self) -> &mut PciConfig;
    /// The guest has just written to the configuration space.
    fn config_written(&mut self) {}
    /// Access to BAR 0, offset relative to the start of the BAR.
    fn bar_read(&mut self, _offset: u64, data: &mut [u8]) { data.fill(0xFF); }
    fn bar_write(&mut self, _offset: u64, _data: &[u8]) {}
    /// Access to BAR 2, for a device that has one.
    fn bar2_read(&mut self, _offset: u64, data: &mut [u8]) { data.fill(0xFF); }
    fn bar2_write(&mut self, _offset: u64, _data: &[u8]) {}
    /// Access to the device's I/O port BAR, if it has one.
    fn io_read(&mut self, _offset: u16, data: &mut [u8]) { data.fill(0xFF); }
    fn io_write(&mut self, _offset: u16, _data: &[u8]) {}
}

/// A type-0 configuration space. Which bits the guest may change is kept in
/// a per-byte mask, so BAR sizing (write all ones, read back the size mask)
/// needs no special case.
pub struct PciConfig {
    bytes: [u8; 256],
    writable: [u8; 256],
    bar0_size: u32,
    bar0_is_64: bool,
    bar2_size: u32,
    io_bar_size: u16,
    next_cap: usize,
    last_cap: Option<usize>,
}

impl PciConfig {
    /// The configuration space as the guest left it: where it put the
    /// BARs, what it enabled.
    pub fn saved(&self) -> serde_json::Value {
        serde_json::Value::String(self.bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    pub fn restore(&mut self, saved: &serde_json::Value) -> anyhow::Result<()> {
        let text = saved.as_str().filter(|t| t.len() == 512).ok_or_else(|| anyhow::anyhow!("a saved PCI configuration is missing or damaged"))?;
        for (i, byte) in self.bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)?;
        }
        Ok(())
    }

    /// `class` is (class, subclass, prog-if).
    pub fn new(vendor: u16, device: u16, revision: u8, class: (u8, u8, u8)) -> Self {
        let mut c = Self { bytes: [0; 256], writable: [0; 256], bar0_size: 0, bar0_is_64: false, bar2_size: 0, io_bar_size: 0, next_cap: 0x40, last_cap: None };
        c.bytes[0x00..0x02].copy_from_slice(&vendor.to_le_bytes());
        c.bytes[0x02..0x04].copy_from_slice(&device.to_le_bytes());
        c.bytes[0x08] = revision;
        c.bytes[0x09] = class.2;
        c.bytes[0x0A] = class.1;
        c.bytes[0x0B] = class.0;
        // Command: I/O, memory, bus master (byte 0) and INTx disable (bit 10).
        c.writable[REG_COMMAND] = 0x07;
        c.writable[REG_COMMAND + 1] = 0x04;
        c.writable[0x0C] = 0xFF; // cache line size
        c.writable[REG_INTERRUPT_LINE] = 0xFF;
        c
    }

    pub fn set_subsystem(&mut self, vendor: u16, id: u16) {
        self.bytes[0x2C..0x2E].copy_from_slice(&vendor.to_le_bytes());
        self.bytes[0x2E..0x30].copy_from_slice(&id.to_le_bytes());
    }

    /// The device raises INTA.
    pub fn set_interrupt_pin_a(&mut self) {
        self.bytes[REG_INTERRUPT_PIN] = 1;
    }

    /// Declare BAR 0 as a 32-bit, non-prefetchable memory BAR. `size` must be
    /// a power of two and at least 4 KiB.
    pub fn set_memory_bar0(&mut self, size: u32) {
        assert!(size.is_power_of_two() && size >= 0x1000);
        self.bar0_size = size;
        self.writable[REG_BAR0..REG_BAR0 + 4].copy_from_slice(&(!(size - 1)).to_le_bytes());
    }

    /// Declare BAR 0 as a 64-bit memory BAR (it then also occupies BAR 1).
    /// Some device classes, NVMe among them, are specified with one.
    pub fn set_memory_bar0_64(&mut self, size: u32) {
        self.set_memory_bar0(size);
        self.bar0_is_64 = true;
        self.bytes[REG_BAR0] |= BAR_TYPE_64;
        self.writable[REG_BAR0 + 4..REG_BAR0 + 8].fill(0xFF);
    }

    /// Declare BAR 2 as a second 32-bit memory BAR, of a power of two of
    /// at least 4 KiB. Only beside a 32-bit BAR 0.
    pub fn set_memory_bar2(&mut self, size: u32) {
        assert!(size.is_power_of_two() && size >= 0x1000 && !self.bar0_is_64);
        self.bar2_size = size;
        self.writable[REG_BAR2..REG_BAR2 + 4].copy_from_slice(&(!(size - 1)).to_le_bytes());
    }

    fn assign_bar2(&mut self, base: u32) {
        self.bytes[REG_BAR2..REG_BAR2 + 4].copy_from_slice(&base.to_le_bytes());
        self.bytes[REG_COMMAND] |= COMMAND_MEMORY;
    }

    /// Where BAR 2 currently decodes, if the guest has placed and enabled it.
    pub fn bar2_range(&self) -> Option<(u64, u64)> {
        if self.bar2_size == 0 || self.bytes[REG_COMMAND] & COMMAND_MEMORY == 0 {
            return None;
        }
        let base = u32::from_le_bytes(self.bytes[REG_BAR2..REG_BAR2 + 4].try_into().unwrap()) & !0xF;
        (base != 0).then_some((base as u64, self.bar2_size as u64))
    }

    /// Declare BAR 1 as an I/O port BAR of `size` ports (a power of two, at
    /// least 4). Only for devices whose BAR 0 is a 32-bit memory BAR.
    pub fn set_io_bar1(&mut self, size: u16) {
        assert!(size.is_power_of_two() && size >= 4 && !self.bar0_is_64);
        self.io_bar_size = size;
        self.bytes[REG_BAR1] = 0x01; // I/O space indicator
        self.writable[REG_BAR1..REG_BAR1 + 4].copy_from_slice(&(!(size as u32 - 1) & 0xFFFF).to_le_bytes());
    }

    fn assign_io_bar1(&mut self, base: u16) {
        self.bytes[REG_BAR1..REG_BAR1 + 4].copy_from_slice(&(base as u32 | 1).to_le_bytes());
        self.bytes[REG_COMMAND] |= COMMAND_IO;
    }

    /// Ports BAR 1 currently decodes, if it is an enabled I/O BAR.
    pub fn io_bar_range(&self) -> Option<(u16, u16)> {
        if self.io_bar_size == 0 || self.bytes[REG_COMMAND] & COMMAND_IO == 0 {
            return None;
        }
        let base = u32::from_le_bytes(self.bytes[REG_BAR1..REG_BAR1 + 4].try_into().unwrap()) & 0xFFFC;
        (base != 0).then_some((base as u16, self.io_bar_size))
    }

    /// Append a capability; `body` excludes the 2-byte id/next header.
    /// Returns the offset it was placed at.
    pub fn add_capability(&mut self, id: u8, body: &[u8]) -> usize {
        let at = self.next_cap;
        assert!(at + 2 + body.len() <= 256, "PCI capability list overflow");
        self.bytes[at] = id;
        self.bytes[at + 1] = 0;
        self.bytes[at + 2..at + 2 + body.len()].copy_from_slice(body);
        match self.last_cap {
            Some(prev) => self.bytes[prev + 1] = at as u8,
            None => {
                self.bytes[REG_CAP_PTR] = at as u8;
                self.bytes[REG_STATUS] |= STATUS_CAP_LIST;
            }
        }
        self.last_cap = Some(at);
        self.next_cap = (at + 2 + body.len() + 3) & !3; // capabilities are dword aligned
        at
    }

    /// Let the guest change the bits of `mask` in the byte at `offset`
    /// (a capability's control bits).
    pub fn make_writable(&mut self, offset: usize, mask: u8) {
        self.writable[offset] |= mask;
    }

    /// One byte as it stands now.
    pub fn byte(&self, offset: usize) -> u8 {
        self.bytes[offset]
    }

    pub fn read(&self, offset: usize, data: &mut [u8]) {
        for (i, b) in data.iter_mut().enumerate() {
            *b = self.bytes.get(offset + i).copied().unwrap_or(0xFF);
        }
    }

    pub fn write(&mut self, offset: usize, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            let o = offset + i;
            if o < 256 {
                let w = self.writable[o];
                self.bytes[o] = (self.bytes[o] & !w) | (b & w);
            }
        }
    }

    /// Place BAR 0 at `base` and turn memory decoding on.
    fn assign_bar0(&mut self, base: u32) {
        let kind = self.bytes[REG_BAR0] & 0xF;
        self.bytes[REG_BAR0..REG_BAR0 + 4].copy_from_slice(&(base | kind as u32).to_le_bytes());
        self.bytes[REG_COMMAND] |= COMMAND_MEMORY;
    }

    /// Where BAR 0 currently decodes, if the guest has placed and enabled it.
    pub fn bar0_range(&self) -> Option<(u64, u64)> {
        if self.bar0_size == 0 || self.bytes[REG_COMMAND] & COMMAND_MEMORY == 0 {
            return None;
        }
        let low = u32::from_le_bytes(self.bytes[REG_BAR0..REG_BAR0 + 4].try_into().unwrap()) & !0xF;
        let high = if self.bar0_is_64 {
            u32::from_le_bytes(self.bytes[REG_BAR0 + 4..REG_BAR0 + 8].try_into().unwrap())
        } else {
            0
        };
        let base = (high as u64) << 32 | low as u64;
        (base != 0).then_some((base, self.bar0_size as u64))
    }
}

/// Device ID of the host bridge at 00:00.0 (vendor 8086).
/// Guests only look at it to recognise the platform.
pub const HOST_BRIDGE_I440FX: u16 = 0x1237;
/// What edk2's CloudHv build keys on. With any other ID it takes the QEMU
/// paths, which expect a PIIX4 at 00:01.3 and fw_cfg.
pub const HOST_BRIDGE_CLOUDHV: u16 = 0x0D57;

/// Host bridge at 00:00.0. Nothing to configure.
struct HostBridge {
    config: PciConfig,
}

impl PciDevice for HostBridge {
    fn config(&self) -> &PciConfig { &self.config }
    fn config_mut(&mut self) -> &mut PciConfig { &mut self.config }
    fn saved(&self) -> Option<serde_json::Value> { Some(self.config.saved()) }
    fn restore(&mut self, saved: &serde_json::Value) -> anyhow::Result<()> { self.config.restore(saved) }
}

pub struct PciHostBridge {
    config_address: u32,
    next_bar: u64,
    next_io: u16,
    slots: [Option<Box<dyn PciDevice>>; SLOTS],
}

impl PciHostBridge {
    pub fn new(host_bridge_id: u16) -> Self {
        let mut slots: [Option<Box<dyn PciDevice>>; SLOTS] = std::array::from_fn(|_| None);
        slots[0] = Some(Box::new(HostBridge { config: PciConfig::new(0x8086, host_bridge_id, 0x02, (0x06, 0x00, 0x00)) }));
        Self { config_address: 0, next_bar: MMIO32_WINDOW.start, next_io: IO_BAR_BASE, slots }
    }

    /// Every device on the bus, for saving a machine. Fails naming the
    /// slot of a device that cannot be saved.
    pub fn saved(&self) -> anyhow::Result<serde_json::Value> {
        let mut slots = Vec::new();
        for (n, slot) in self.slots.iter().enumerate() {
            slots.push(match slot {
                None => serde_json::Value::Null,
                Some(device) => device.saved().ok_or_else(|| {
                    let c = device.config().saved();
                    let id = c.as_str().map_or(String::new(), |t| format!("{}{}:{}{}", &t[2..4], &t[0..2], &t[6..8], &t[4..6]));
                    anyhow::anyhow!("the device in PCI slot {n} ({id}) cannot be saved yet")
                })?,
            });
        }
        Ok(serde_json::json!({ "config_address": self.config_address, "slots": slots }))
    }

    /// Put back what `saved` gave, into a bus built with the same devices
    /// in the same slots.
    pub fn restore(&mut self, saved: &serde_json::Value) -> anyhow::Result<()> {
        self.config_address = saved["config_address"].as_u64().unwrap_or(0) as u32;
        let slots = saved["slots"].as_array().ok_or_else(|| anyhow::anyhow!("the saved machine has no PCI bus"))?;
        for (n, slot) in self.slots.iter_mut().enumerate() {
            match (slot, slots.get(n).filter(|s| !s.is_null())) {
                (Some(device), Some(saved)) => device.restore(saved).map_err(|e| anyhow::anyhow!("PCI slot {n}: {e}"))?,
                (None, None) => {}
                (Some(_), None) => anyhow::bail!("this machine has a device in PCI slot {n} and the saved one had none"),
                (None, Some(_)) => anyhow::bail!("the saved machine had a device in PCI slot {n} and this one has none"),
            }
        }
        Ok(())
    }

    /// Plug a device into the first free slot. Returns the slot number.
    pub fn add_device(&mut self, device: Box<dyn PciDevice>) -> u8 {
        let slot = self.slots.iter().position(|s| s.is_none()).expect("PCI bus 0 is full");
        self.add_device_at(slot as u8, device)
    }

    /// Plug a device into a slot of its own choosing, which must be free:
    /// for a device whose place must not depend on how many others the
    /// machine has.
    pub fn add_device_at(&mut self, slot: u8, mut device: Box<dyn PciDevice>) -> u8 {
        let slot = slot as usize;
        assert!(self.slots[slot].is_none(), "PCI slot {slot} is taken");
        let size = device.config().bar0_size as u64;
        if size != 0 {
            let base = (self.next_bar + size - 1) & !(size - 1); // BARs are naturally aligned
            assert!(base + size <= MMIO32_WINDOW.end, "PCI MMIO window exhausted");
            device.config_mut().assign_bar0(base as u32);
            self.next_bar = base + size;
        }
        let size = device.config().bar2_size as u64;
        if size != 0 {
            let base = (self.next_bar + size - 1) & !(size - 1);
            assert!(base + size <= MMIO32_WINDOW.end, "PCI MMIO window exhausted");
            device.config_mut().assign_bar2(base as u32);
            self.next_bar = base + size;
        }
        let ports = device.config().io_bar_size;
        if ports != 0 {
            let base = (self.next_io + ports - 1) & !(ports - 1);
            device.config_mut().assign_io_bar1(base);
            self.next_io = base + ports;
        }
        // Placed: a device that follows where its BARs are sees it now.
        device.config_written();
        self.slots[slot] = Some(device);
        slot as u8
    }

    /// Slot the next add_device() call will use.
    pub fn next_free_slot(&self) -> u8 {
        self.slots.iter().position(|s| s.is_none()).expect("PCI bus 0 is full") as u8
    }

    fn decode(&self) -> (bool, u8, u8, u8, usize) {
        let a = self.config_address;
        let enabled = (a & 0x8000_0000) != 0;
        let bus = ((a >> 16) & 0xFF) as u8;
        let dev = ((a >> 11) & 0x1F) as u8;
        let func = ((a >> 8) & 0x07) as u8;
        let reg = (a & 0xFC) as usize; // dword-aligned register offset
        (enabled, bus, dev, func, reg)
    }

    fn slot_of(bus: u8, dev: u8, func: u8) -> Option<usize> {
        (bus == 0 && func == 0).then_some(dev as usize)
    }

    pub fn write_port(&mut self, port: u16, data: &[u8]) {
        if (PCI_CONFIG_ADDRESS..PCI_CONFIG_ADDRESS + 4).contains(&port) {
            let mut bytes = self.config_address.to_le_bytes();
            for (i, b) in data.iter().enumerate() {
                let idx = (port - PCI_CONFIG_ADDRESS) as usize + i;
                if idx < 4 {
                    bytes[idx] = *b;
                }
            }
            self.config_address = u32::from_le_bytes(bytes);
            return;
        }
        if (PCI_CONFIG_DATA..PCI_CONFIG_DATA + 4).contains(&port) {
            let (enabled, bus, dev, func, reg) = self.decode();
            if !enabled {
                return;
            }
            let byte_off = reg + (port - PCI_CONFIG_DATA) as usize;
            if let Some(d) = Self::slot_of(bus, dev, func).and_then(|s| self.slots[s].as_mut()) {
                // What a guest does to a device's configuration (BARs, the
                // command register) is the first thing to look at when it
                // enumerates the bus but never starts a driver.
                tracing::debug!("pci: 00:{dev:02x}.0 config {byte_off:#04x} <- {data:02x?}");
                d.config_mut().write(byte_off, data);
                d.config_written();
            }
        }
    }

    pub fn read_port(&self, port: u16, data: &mut [u8]) {
        if (PCI_CONFIG_ADDRESS..PCI_CONFIG_ADDRESS + 4).contains(&port) {
            let bytes = self.config_address.to_le_bytes();
            for (i, b) in data.iter_mut().enumerate() {
                let idx = (port - PCI_CONFIG_ADDRESS) as usize + i;
                *b = if idx < 4 { bytes[idx] } else { 0 };
            }
            return;
        }
        if (PCI_CONFIG_DATA..PCI_CONFIG_DATA + 4).contains(&port) {
            let (enabled, bus, dev, func, reg) = self.decode();
            if !enabled {
                data.fill(0xFF);
                return;
            }
            let byte_off = reg + (port - PCI_CONFIG_DATA) as usize;
            // A read of the vendor ID is a guest looking for a device.
            if byte_off == 0 && bus == 0 && func == 0 && dev < 4 {
                tracing::debug!("pci: probe 00:{dev:02x}.0");
            }
            match Self::slot_of(bus, dev, func).and_then(|s| self.slots[s].as_ref()) {
                Some(d) => d.config().read(byte_off, data),
                None => data.fill(0xFF), // absent device -> all ones
            }
        }
    }

    /// The device a memory address belongs to, which of its BARs (0 or
    /// 2) and how far into it.
    fn device_for(&mut self, addr: u64) -> Option<(&mut Box<dyn PciDevice>, u8, u64)> {
        self.slots.iter_mut().flatten().find_map(|d| {
            let within = |range: Option<(u64, u64)>| range.filter(|(base, size)| addr >= *base && addr < base + size).map(|(base, _)| addr - base);
            let found = within(d.config().bar0_range()).map(|at| (0, at)).or_else(|| within(d.config().bar2_range()).map(|at| (2, at)));
            found.map(|(bar, at)| (d, bar, at))
        })
    }

    fn io_device_for(&mut self, port: u16) -> Option<(&mut Box<dyn PciDevice>, u16)> {
        self.slots.iter_mut().flatten().find_map(|d| {
            let (base, size) = d.config().io_bar_range()?;
            (port >= base && port - base < size).then(|| (d, port - base))
        })
    }

    /// Port access from the guest outside the configuration ports. Returns
    /// false if no I/O BAR decodes `port`.
    pub fn io_read(&mut self, port: u16, data: &mut [u8]) -> bool {
        match self.io_device_for(port) {
            Some((d, offset)) => { d.io_read(offset, data); true }
            None => false,
        }
    }

    pub fn io_write(&mut self, port: u16, data: &[u8]) -> bool {
        match self.io_device_for(port) {
            Some((d, offset)) => { d.io_write(offset, data); true }
            None => false,
        }
    }

    /// Memory access from the guest. Returns false if no BAR decodes `addr`.
    pub fn mmio_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        match self.device_for(addr) {
            Some((d, 0, offset)) => { d.bar_read(offset, data); true }
            Some((d, _, offset)) => { d.bar2_read(offset, data); true }
            None => false,
        }
    }

    pub fn mmio_write(&mut self, addr: u64, data: &[u8]) -> bool {
        match self.device_for(addr) {
            Some((d, 0, offset)) => { d.bar_write(offset, data); true }
            Some((d, _, offset)) => { d.bar2_write(offset, data); true }
            None => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    /// Drive config mechanism #1 the way a guest does.
    pub fn cfg_read32(pci: &PciHostBridge, slot: u8, reg: u8) -> u32 {
        // read_port takes &self, so the address latch is set on a scratch copy
        // of the address only: emulate with a direct config read.
        let mut d = [0u8; 4];
        match pci.slots[slot as usize].as_ref() {
            Some(dev) => dev.config().read(reg as usize, &mut d),
            None => d.fill(0xFF),
        }
        u32::from_le_bytes(d)
    }

    pub fn cfg_write32(pci: &mut PciHostBridge, slot: u8, reg: u8, val: u32) {
        pci.write_port(PCI_CONFIG_ADDRESS, &(0x8000_0000u32 | (slot as u32) << 11 | reg as u32).to_le_bytes());
        pci.write_port(PCI_CONFIG_DATA, &val.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    struct Dummy {
        config: PciConfig,
        last_write: Option<(u64, Vec<u8>)>,
    }
    impl PciDevice for Dummy {
        fn config(&self) -> &PciConfig { &self.config }
        fn config_mut(&mut self) -> &mut PciConfig { &mut self.config }
        fn bar_read(&mut self, offset: u64, data: &mut [u8]) { data.fill(offset as u8); }
        fn bar_write(&mut self, offset: u64, data: &[u8]) { self.last_write = Some((offset, data.to_vec())); }
    }

    fn bus_with_dummy() -> (PciHostBridge, u8) {
        let mut config = PciConfig::new(0x1AF4, 0x1042, 1, (0x01, 0x00, 0x00));
        config.set_memory_bar0(0x4000);
        config.add_capability(0x09, &[0xAA; 14]);
        config.add_capability(0x09, &[0xBB; 18]);
        let mut pci = PciHostBridge::new(HOST_BRIDGE_I440FX);
        let slot = pci.add_device(Box::new(Dummy { config, last_write: None }));
        (pci, slot)
    }

    #[test]
    fn enumeration_through_the_config_ports() {
        let (mut pci, slot) = bus_with_dummy();
        assert_eq!(slot, 1);
        let mut d = [0u8; 4];
        pci.write_port(PCI_CONFIG_ADDRESS, &0x8000_0000u32.to_le_bytes());
        pci.read_port(PCI_CONFIG_DATA, &mut d);
        assert_eq!(u32::from_le_bytes(d), 0x1237_8086); // 440FX
        pci.write_port(PCI_CONFIG_ADDRESS, &(0x8000_0000u32 | 1 << 11).to_le_bytes());
        pci.read_port(PCI_CONFIG_DATA, &mut d);
        assert_eq!(u32::from_le_bytes(d), 0x1042_1AF4);
        pci.write_port(PCI_CONFIG_ADDRESS, &(0x8000_0000u32 | 2 << 11).to_le_bytes());
        pci.read_port(PCI_CONFIG_DATA, &mut d);
        assert_eq!(d, [0xFF; 4]); // empty slot
    }

    #[test]
    fn bar_sizing_and_placement() {
        let (mut pci, slot) = bus_with_dummy();
        // Size probe: all ones in, size mask out.
        cfg_write32(&mut pci, slot, 0x10, 0xFFFF_FFFF);
        assert_eq!(cfg_read32(&pci, slot, 0x10), 0xFFFF_C000);
        // The guest may move the BAR; it decodes at the new place only.
        cfg_write32(&mut pci, slot, 0x10, 0xC800_0000);
        let mut d = [0u8; 1];
        assert!(!pci.mmio_read(0xC000_0010, &mut d));
        assert!(pci.mmio_read(0xC800_0010, &mut d));
        assert_eq!(d[0], 0x10);
        assert!(pci.mmio_write(0xC800_3FFC, &[1, 2]));
        assert!(!pci.mmio_read(0xC800_4000, &mut d)); // one past the end
        assert!(!pci.mmio_read(0xD000_0000, &mut d)); // virtio-mmio is not ours
        // And decoding stops when the guest clears the memory enable bit.
        cfg_write32(&mut pci, slot, 0x04, 0x0000);
        assert!(!pci.mmio_read(0xC800_0010, &mut d));
    }

    #[test]
    fn devices_come_up_placed_and_decoding_like_after_firmware() {
        let (mut pci, slot) = bus_with_dummy();
        assert_eq!(cfg_read32(&pci, slot, 0x10), 0xC000_0000);
        assert_eq!(cfg_read32(&pci, slot, 0x04) & 0x2, 0x2);
        let mut d = [0u8; 1];
        assert!(pci.mmio_read(0xC000_0010, &mut d));
        // A second device gets the next naturally aligned slot in the window.
        let mut config = PciConfig::new(0x1AF4, 0x1041, 1, (0x02, 0x00, 0x00));
        config.set_memory_bar0(0x4000);
        let second = pci.add_device(Box::new(Dummy { config, last_write: None }));
        assert_eq!(cfg_read32(&pci, second, 0x10), 0xC000_4000);
    }

    #[test]
    fn capability_list_is_chained() {
        let (pci, slot) = bus_with_dummy();
        assert_ne!(cfg_read32(&pci, slot, 0x04) >> 16 & 0x10, 0); // status: cap list
        let first = cfg_read32(&pci, slot, 0x34) as u8;
        assert_eq!(first, 0x40);
        let hdr = cfg_read32(&pci, slot, first);
        assert_eq!(hdr as u8, 0x09);
        let second = (hdr >> 8) as u8;
        assert_eq!(second, 0x50);
        assert_eq!(cfg_read32(&pci, slot, second) >> 8 & 0xFF, 0); // end of list
    }

    #[test]
    fn read_only_fields_stay_put() {
        let (mut pci, slot) = bus_with_dummy();
        cfg_write32(&mut pci, slot, 0x00, 0);
        assert_eq!(cfg_read32(&pci, slot, 0x00), 0x1042_1AF4);
        cfg_write32(&mut pci, slot, 0x3C, 0x0000_FF0B);
        assert_eq!(cfg_read32(&pci, slot, 0x3C) & 0xFF, 0x0B); // interrupt line is scratch
    }

    #[test]
    fn slots_alternate_between_the_two_intx_lines() {
        assert_eq!((intx_gsi(1), intx_gsi(2), intx_gsi(3), intx_gsi(4)), (10, 11, 10, 11));
    }
}
