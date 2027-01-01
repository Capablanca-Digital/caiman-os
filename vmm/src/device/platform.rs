//! device/platform.rs -- fixed platform devices emulated in userspace.
//
//   ACPI PM block   0x600-0x60B  PM1 status/enable, PM1 control, PM timer
//   CMOS RTC        0x70/0x71    wall clock (read-only, follows the host)
//   Reset control   0xCF9        plus the i8042 reset pulse (0xFE -> 0x64)
//
// The interrupt controllers (PIC, IOAPIC, LAPIC) and the PIT are KVM's
// in-kernel ones and never reach this file. The port numbers here are the
// ones the ACPI tables advertise (acpi/mod.rs).
//
// Power-off and reset are reported to main() as a VmEvent. There is no
// in-place reset yet: both end the VMM process, as a triple fault always did.

use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Timelike, Utc};
use tracing::{info, warn};

pub const PM1A_EVT_BLK: u16 = 0x600; // status (16 bit) + enable (16 bit)
pub const PM1A_CNT_BLK: u16 = 0x604; // control (16 bit)
pub const PM_TMR_BLK: u16 = 0x608;   // 24-bit timer in a 32-bit register
const PM_BLOCK_LEN: u16 = 12;

/// Interrupt the ACPI events are reported on (ISA IRQ 9, the PC convention).
pub const SCI_IRQ: u16 = 9;
/// SLP_TYP the DSDT's _S5 package asks the guest to write for soft-off.
pub const S5_SLP_TYP: u16 = 5;

pub const RESET_PORT: u16 = 0xCF9;
pub const RESET_VALUE: u8 = 0x06;

const CMOS_INDEX_PORT: u16 = 0x70;
const CMOS_DATA_PORT: u16 = 0x71;
/// CMOS register holding the century (advertised in the FADT).
pub const CMOS_CENTURY_REG: u8 = 0x32;

const I8042_COMMAND_PORT: u16 = 0x64;
const I8042_PULSE_RESET: u8 = 0xFE;

/// Why the VM is going away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmEvent {
    /// Guest entered ACPI S5.
    PowerOff,
    /// Guest asked for a machine reset.
    Reset,
    /// A vCPU left its run loop (triple fault, KVM error...).
    VcpuExit(u64),
}

pub struct Platform {
    pm: Mutex<AcpiPm>,
    cmos: Mutex<Cmos>,
    reset_control: Mutex<u8>,
    events: Mutex<Sender<VmEvent>>,
    /// Raises and lowers the ACPI interrupt line, once the machine has one.
    sci: Mutex<Option<Box<dyn Fn(bool) + Send>>>,
    /// The keyboard controller with its keyboard and mouse, when the
    /// machine has them.
    input: std::sync::OnceLock<std::sync::Arc<super::i8042::I8042>>,
}

impl Platform {
    pub fn new(events: Sender<VmEvent>) -> Self {
        Self {
            pm: Mutex::new(AcpiPm::new()),
            cmos: Mutex::new(Cmos::new()),
            reset_control: Mutex::new(0),
            events: Mutex::new(events),
            sci: Mutex::new(None),
            input: std::sync::OnceLock::new(),
        }
    }

    /// Give the machine a keyboard and a mouse (see `i8042.rs`). Once.
    pub fn set_input(&self, input: std::sync::Arc<super::i8042::I8042>) {
        let _ = self.input.set(input);
    }

    /// The machine's keyboard and mouse, when it has them.
    pub fn input(&self) -> Option<&std::sync::Arc<super::i8042::I8042>> {
        self.input.get()
    }

    /// How the ACPI interrupt line is raised and lowered.
    pub fn set_sci_line(&self, line: Box<dyn Fn(bool) + Send>) {
        *self.sci.lock().unwrap() = Some(line);
    }

    /// The line follows the registers: up while an event the guest asked
    /// to hear of is waiting, down once the guest has acknowledged it.
    fn drive_sci(&self) {
        let wanted = self.pm.lock().unwrap().wants_sci();
        if let Some(line) = &*self.sci.lock().unwrap() {
            line(wanted);
        }
    }

    /// As a finger on the power button: the guest is told and decides
    /// what to do, which for a system that is up is to shut down. Returns
    /// whether the guest is listening for the button at all (a machine
    /// still in its firmware, or a system without ACPI, is not).
    pub fn press_power_button(&self) -> bool {
        let listening = self.pm.lock().unwrap().press_power_button();
        self.drive_sci();
        listening
    }

    /// Power management registers, the CMOS and how long the ACPI timer
    /// has been counting.
    pub fn saved(&self) -> serde_json::Value {
        let pm = self.pm.lock().unwrap();
        let cmos = self.cmos.lock().unwrap();
        serde_json::json!({
            "pm_status": pm.status, "pm_enable": pm.enable, "pm_control": pm.control,
            "pm_running_nanos": pm.started.elapsed().as_nanos() as u64,
            "cmos_index": cmos.index, "cmos_ram": cmos.ram.to_vec(),
            "reset_control": *self.reset_control.lock().unwrap(),
            "input": self.input.get().map(|input| input.saved()),
        })
    }

    pub fn restore(&self, saved: &serde_json::Value) {
        let n = |key: &str| saved[key].as_u64().unwrap_or(0);
        let mut pm = self.pm.lock().unwrap();
        (pm.status, pm.enable, pm.control) = (n("pm_status") as u16, n("pm_enable") as u16, n("pm_control") as u16);
        // The timer goes on from the count it had, not from zero: a guest
        // that measures time with it must not see it run backwards.
        pm.started = Instant::now().checked_sub(std::time::Duration::from_nanos(n("pm_running_nanos"))).unwrap_or_else(Instant::now);
        let mut cmos = self.cmos.lock().unwrap();
        cmos.index = n("cmos_index") as u8;
        for (byte, saved) in cmos.ram.iter_mut().zip(saved["cmos_ram"].as_array().into_iter().flatten()) {
            *byte = saved.as_u64().unwrap_or(0) as u8;
        }
        *self.reset_control.lock().unwrap() = n("reset_control") as u8;
        drop((pm, cmos));
        self.drive_sci();
    }

    pub fn notify(&self, event: VmEvent) {
        let _ = self.events.lock().unwrap().send(event);
    }

    /// Report the event and keep this vCPU out of the guest until main()
    /// tears the process down.
    fn stop_vm(&self, event: VmEvent) -> ! {
        self.notify(event);
        loop {
            std::thread::park();
        }
    }

    /// Returns false if the port does not belong to a platform device.
    pub fn io_read(&self, port: u16, data: &mut [u8]) -> bool {
        match port {
            CMOS_INDEX_PORT => data.fill(0xFF), // write-only
            CMOS_DATA_PORT => {
                data.fill(0xFF);
                if let Some(b) = data.first_mut() {
                    *b = self.cmos.lock().unwrap().read(Utc::now());
                }
            }
            p if (PM1A_EVT_BLK..PM1A_EVT_BLK + PM_BLOCK_LEN).contains(&p) => {
                self.pm.lock().unwrap().read((p - PM1A_EVT_BLK) as usize, data);
            }
            RESET_PORT if data.len() == 1 => data[0] = *self.reset_control.lock().unwrap(),
            _ => return self.input.get().is_some_and(|input| input.io_read(port, data)),
        }
        true
    }

    /// Returns false if the port does not belong to a platform device.
    pub fn io_write(&self, port: u16, data: &[u8]) -> bool {
        let Some(&first) = data.first() else { return false };
        match port {
            CMOS_INDEX_PORT => self.cmos.lock().unwrap().select(first),
            CMOS_DATA_PORT => self.cmos.lock().unwrap().write(first),
            p if (PM1A_EVT_BLK..PM1A_EVT_BLK + PM_BLOCK_LEN).contains(&p) => {
                let sleep = self.pm.lock().unwrap().write((p - PM1A_EVT_BLK) as usize, data);
                self.drive_sci();
                match sleep {
                    Some(S5_SLP_TYP) => {
                        info!("guest powered off (ACPI S5)");
                        self.stop_vm(VmEvent::PowerOff);
                    }
                    Some(other) => warn!("guest asked for unsupported ACPI sleep type {other}"),
                    None => {}
                }
            }
            // 0xCF9 is the reset control register only for byte access; wider
            // accesses at 0xCF8 are the PCI config address latch.
            RESET_PORT if data.len() == 1 => {
                *self.reset_control.lock().unwrap() = first;
                if first & 0x04 != 0 {
                    info!("guest reset (port 0xCF9); stopping this run of the VM");
                    self.stop_vm(VmEvent::Reset);
                }
            }
            I8042_COMMAND_PORT if first == I8042_PULSE_RESET => {
                info!("guest reset (keyboard controller pulse); stopping this run of the VM");
                self.stop_vm(VmEvent::Reset);
            }
            _ => return self.input.get().is_some_and(|input| input.io_write(port, data)),
        }
        true
    }
}

// -- ACPI PM block ----------------------------------------------------------

const PM1_CNT_SCI_EN: u16 = 1 << 0;
const PM1_CNT_SLP_TYP_SHIFT: u16 = 10;
const PM1_CNT_SLP_TYP_MASK: u16 = 0x7 << PM1_CNT_SLP_TYP_SHIFT;
const PM1_CNT_SLP_EN: u16 = 1 << 13;
const PM_TIMER_HZ: u128 = 3_579_545;
/// The power button, in PM1 status and in PM1 enable.
const PM1_PWRBTN: u16 = 1 << 8;

struct AcpiPm {
    status: u16,
    enable: u16,
    control: u16,
    started: Instant,
}

impl AcpiPm {
    fn new() -> Self {
        Self { status: 0, enable: 0, control: 0, started: Instant::now() }
    }

    fn read(&self, offset: usize, data: &mut [u8]) {
        self.read_at(offset, data, self.started.elapsed());
    }

    fn wants_sci(&self) -> bool {
        self.status & self.enable & PM1_PWRBTN != 0
    }

    fn press_power_button(&mut self) -> bool {
        self.status |= PM1_PWRBTN;
        self.enable & PM1_PWRBTN != 0
    }

    fn read_at(&self, offset: usize, data: &mut [u8], uptime: Duration) {
        // The PM timer counts at 3.579545 MHz and wraps at 24 bits.
        let timer = ((uptime.as_nanos() * PM_TIMER_HZ / 1_000_000_000) as u32) & 0x00FF_FFFF;
        let mut regs = [0u8; PM_BLOCK_LEN as usize];
        regs[0..2].copy_from_slice(&self.status.to_le_bytes());
        regs[2..4].copy_from_slice(&self.enable.to_le_bytes());
        // SCI_EN always reads as set: the machine is in ACPI mode from reset.
        regs[4..6].copy_from_slice(&(self.control | PM1_CNT_SCI_EN).to_le_bytes());
        regs[8..12].copy_from_slice(&timer.to_le_bytes());
        for (i, b) in data.iter_mut().enumerate() {
            *b = regs.get(offset + i).copied().unwrap_or(0xFF);
        }
    }

    /// Returns the SLP_TYP the guest committed with SLP_EN, if it did.
    fn write(&mut self, offset: usize, data: &[u8]) -> Option<u16> {
        let mut control = self.control;
        let mut control_written = false;
        for (i, &b) in data.iter().enumerate() {
            let b = b as u16;
            match offset + i {
                0 => self.status &= !b, // status bits are write-1-to-clear
                1 => self.status &= !(b << 8),
                2 => self.enable = (self.enable & 0xFF00) | b,
                3 => self.enable = (self.enable & 0x00FF) | (b << 8),
                4 => { control = (control & 0xFF00) | b; control_written = true; }
                5 => { control = (control & 0x00FF) | (b << 8); control_written = true; }
                _ => {} // reserved bytes and the PM timer are read-only
            }
        }
        if !control_written {
            return None;
        }
        self.control = control & !PM1_CNT_SLP_EN; // SLP_EN is write-only
        if control & PM1_CNT_SLP_EN != 0 {
            Some((control & PM1_CNT_SLP_TYP_MASK) >> PM1_CNT_SLP_TYP_SHIFT)
        } else {
            None
        }
    }
}

// -- CMOS real-time clock (MC146818) ----------------------------------------

const RTC_REG_A: u8 = 0x0A;
const RTC_REG_B: u8 = 0x0B;
const RTC_REG_C: u8 = 0x0C;
const RTC_REG_D: u8 = 0x0D;
const RTC_B_24H: u8 = 0x02;
const RTC_B_BINARY: u8 = 0x04;

/// The clock always shows the host's UTC time: writes to the time registers
/// are accepted and ignored. Everything else is plain battery-backed RAM.
struct Cmos {
    index: u8,
    ram: [u8; 128],
}

impl Cmos {
    fn new() -> Self {
        let mut ram = [0u8; 128];
        ram[RTC_REG_A as usize] = 0x26; // 32.768 kHz time base, default rate
        ram[RTC_REG_B as usize] = RTC_B_24H; // 24-hour, BCD
        Self { index: 0, ram }
    }

    fn select(&mut self, value: u8) {
        self.index = value & 0x7F; // bit 7 is the NMI mask
    }

    fn read(&self, now: DateTime<Utc>) -> u8 {
        let reg_b = self.ram[RTC_REG_B as usize];
        let enc = |v: u32| -> u8 {
            if reg_b & RTC_B_BINARY != 0 { v as u8 } else { (((v / 10) << 4) | (v % 10)) as u8 }
        };
        match self.index {
            0x00 => enc(now.second().min(59)),
            0x02 => enc(now.minute()),
            0x04 if reg_b & RTC_B_24H != 0 => enc(now.hour()),
            0x04 => {
                let (pm, hour) = now.hour12();
                enc(hour) | if pm { 0x80 } else { 0 }
            }
            0x06 => enc(now.weekday().number_from_sunday()),
            0x07 => enc(now.day()),
            0x08 => enc(now.month()),
            0x09 => enc(now.year().rem_euclid(100) as u32),
            CMOS_CENTURY_REG => enc(now.year().div_euclid(100) as u32),
            RTC_REG_A => self.ram[RTC_REG_A as usize] & 0x7F, // never "update in progress"
            RTC_REG_C => 0,    // no interrupt pending
            RTC_REG_D => 0x80, // RAM and time valid
            i => self.ram[i as usize],
        }
    }

    fn write(&mut self, value: u8) {
        match self.index {
            RTC_REG_C | RTC_REG_D => {} // read-only
            i => self.ram[i as usize] = value,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn pm_control_reports_acpi_mode_and_s5() {
        let mut pm = AcpiPm::new();
        let mut cnt = [0u8; 2];
        pm.read_at(4, &mut cnt, Duration::ZERO);
        assert_eq!(u16::from_le_bytes(cnt) & PM1_CNT_SCI_EN, 1);

        // ACPICA writes SLP_TYP first, then SLP_TYP | SLP_EN.
        let typ = S5_SLP_TYP << PM1_CNT_SLP_TYP_SHIFT;
        assert_eq!(pm.write(4, &typ.to_le_bytes()), None);
        assert_eq!(pm.write(4, &(typ | PM1_CNT_SLP_EN).to_le_bytes()), Some(S5_SLP_TYP));
        // Same thing one byte at a time.
        let mut pm = AcpiPm::new();
        assert_eq!(pm.write(4, &[0x00]), None);
        assert_eq!(pm.write(5, &[((typ | PM1_CNT_SLP_EN) >> 8) as u8]), Some(S5_SLP_TYP));
        // SLP_EN never reads back.
        pm.read_at(4, &mut cnt, Duration::ZERO);
        assert_eq!(u16::from_le_bytes(cnt) & PM1_CNT_SLP_EN, 0);
    }

    #[test]
    fn pm_event_registers_do_not_trigger_sleep() {
        let mut pm = AcpiPm::new();
        assert_eq!(pm.write(0, &[0xFF, 0xFF]), None); // clear status
        assert_eq!(pm.write(2, &[0x00, 0x01]), None); // enable power button
        let mut evt = [0u8; 4];
        pm.read_at(0, &mut evt, Duration::ZERO);
        assert_eq!(evt, [0x00, 0x00, 0x00, 0x01]);
    }

    #[test]
    fn the_power_button_raises_the_line_for_a_guest_that_listens_until_it_acknowledges() {
        let (events, _kept) = std::sync::mpsc::channel();
        let platform = Platform::new(events);
        let line = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&line);
        platform.set_sci_line(Box::new(move |level| seen.lock().unwrap().push(level)));

        // Nobody listening (firmware, or a system without ACPI): noted, no interrupt.
        assert!(!platform.press_power_button());
        assert_eq!(line.lock().unwrap().last(), Some(&false));
        // The guest clears what was waiting and asks to hear of the button.
        platform.io_write(PM1A_EVT_BLK, &[0x00, 0x01]);
        platform.io_write(PM1A_EVT_BLK + 2, &[0x00, 0x01]);
        assert_eq!(line.lock().unwrap().last(), Some(&false));

        assert!(platform.press_power_button());
        assert_eq!(line.lock().unwrap().last(), Some(&true));
        // It reads the status, sees the button, and acknowledges it.
        let mut status = [0u8; 2];
        platform.io_read(PM1A_EVT_BLK, &mut status);
        assert_eq!(u16::from_le_bytes(status) & PM1_PWRBTN, PM1_PWRBTN);
        platform.io_write(PM1A_EVT_BLK, &[0x00, 0x01]);
        assert_eq!(line.lock().unwrap().last(), Some(&false));
    }

    #[test]
    fn pm_timer_counts_at_3_58_mhz_and_wraps_at_24_bits() {
        let pm = AcpiPm::new();
        let read = |uptime| {
            let mut t = [0u8; 4];
            pm.read_at(8, &mut t, uptime);
            u32::from_le_bytes(t)
        };
        assert_eq!(read(Duration::ZERO), 0);
        assert_eq!(read(Duration::from_secs(1)), 3_579_545);
        assert_eq!(read(Duration::from_secs(10)), 35_795_450 & 0x00FF_FFFF);
    }

    #[test]
    fn rtc_reports_host_time_in_the_selected_format() {
        // Friday 27 November 2026, 15:04:05 UTC
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 15, 4, 5).unwrap();
        let mut cmos = Cmos::new();
        let get = |cmos: &mut Cmos, reg: u8| { cmos.select(reg); cmos.read(now) };

        let bcd: Vec<u8> = [0x00, 0x02, 0x04, 0x06, 0x07, 0x08, 0x09, CMOS_CENTURY_REG]
            .iter().map(|r| get(&mut cmos, *r)).collect();
        assert_eq!(bcd, [0x05, 0x04, 0x15, 0x06, 0x27, 0x11, 0x26, 0x20]);
        assert_eq!(get(&mut cmos, RTC_REG_A) & 0x80, 0);
        assert_eq!(get(&mut cmos, RTC_REG_D), 0x80);

        // Binary, 12-hour: 3 PM.
        cmos.select(RTC_REG_B);
        cmos.write(RTC_B_BINARY);
        assert_eq!(get(&mut cmos, 0x04), 0x80 | 3);
        assert_eq!(get(&mut cmos, 0x09), 26);

        // Bit 7 of the index port is the NMI mask, not part of the index.
        assert_eq!(get(&mut cmos, 0x80 | 0x08), 11);
    }

    #[test]
    fn unrelated_ports_are_left_to_other_devices() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let plat = Platform::new(tx);
        let mut b = [0u8; 4];
        assert!(!plat.io_read(0x3F8, &mut b[..1]));
        assert!(!plat.io_read(0xCF8, &mut b)); // PCI address latch, dword access
        assert!(!plat.io_write(0xCF8, &[0, 0, 0, 0x80]));
        assert!(!plat.io_write(0x64, &[0xAD])); // any other keyboard controller command
        assert!(plat.io_read(0x608, &mut b));
        assert!(plat.io_write(0xCF9, &[0x02])); // reset type latched, no reset yet
        assert!(plat.io_read(0xCF9, &mut b[..1]));
        assert_eq!(b[0], 0x02);
    }
}
