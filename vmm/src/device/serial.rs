//! device/serial.rs -- 16550A UART emulation (modelo QEMU serial_update_irq)

use std::collections::VecDeque;
use std::io::Write;
use std::sync::Arc;
use vmm_sys_util::eventfd::EventFd;

pub const SERIAL_BASE: u16 = 0x3f8;

/// Input beyond this is dropped (a paste far larger than any console line).
const RX_QUEUE_MAX: usize = 64 * 1024;

// LSR bits
const LSR_DR:   u8 = 0x01;  // Data Ready
const LSR_THRE: u8 = 0x20;  // Transmitter Holding Register Empty
const LSR_TEMT: u8 = 0x40;  // Transmitter Empty

// IER bits
const IER_RDI:  u8 = 0x01;  // Receiver Data Interrupt
const IER_THRI: u8 = 0x02;  // Transmitter Holding Register Empty Interrupt

// IIR values
const IIR_NO_INT: u8 = 0x01;  // No interrupt pending
const IIR_THRI:   u8 = 0x02;  // TX holding register empty
const IIR_RDI:    u8 = 0x04;  // Receiver data available

pub struct Serial {
    pub rbr:    u8,   // Receiver Buffer Register
    pub ier:    u8,   // Interrupt Enable Register
    pub iir:        u8,   // Interrupt Identification Register
    lcr:        u8,   // Line Control Register
    mcr:        u8,   // Modem Control Register
    pub lsr:    u8,   // Line Status Register
    msr:        u8,   // Modem Status Register
    scr:        u8,   // Scratch Register
    dll:        u8,   // Divisor Latch LSB
    dlm:        u8,   // Divisor Latch MSB
    dlab:       bool, // Divisor Latch Access Bit
    output:     Vec<u8>,
    /// Bytes received from the host that the guest has not read yet. Only
    /// the head is visible to the guest (in RBR); the rest wait here so
    /// input is never overwritten, however fast it arrives.
    rx_queue:   VecDeque<u8>,
    pub irqfd:  Option<Arc<EventFd>>,
    /// Register accesses since the last report: [register][0 = read, 1 = write].
    accesses:   [[u32; 2]; 8],
}

/// A guest that hammers the UART shows up in the log every this many accesses.
const REPORT_EVERY: u32 = 500_000;

impl Serial {
    pub fn new() -> Self {
        Self {
            rbr: 0,
            ier: 0,
            iir: IIR_NO_INT,
            lcr: 0,
            mcr: 0,
            lsr: LSR_THRE | LSR_TEMT,
            msr: 0,
            scr: 0,
            dll: 0,
            dlm: 0,
            dlab: false,
            output: Vec::new(),
            rx_queue: VecDeque::new(),
            irqfd: None,
            accesses: [[0; 2]; 8],
        }
    }

    // QEMU-style: recalculate IIR and inject/clear IRQ
    pub fn update_irq(&mut self) {
        // Received data outranks transmitter-empty, as on a real 16550.
        if (self.ier & IER_RDI) != 0 && (self.lsr & LSR_DR) != 0 {
            self.iir = IIR_RDI;
        } else if (self.ier & IER_THRI) != 0 && (self.lsr & LSR_THRE) != 0 {
            self.iir = IIR_THRI;
        } else {
            self.iir = IIR_NO_INT;
        }
        // Inject IRQ if pending
        if self.iir != IIR_NO_INT {
            if let Some(ref fd) = self.irqfd {
                let _ = fd.write(1);
            }
        }
    }

    /// Input from the host side (stdin / PTY). Bytes are handed to the guest
    /// one at a time, each only after the previous one has been read.
    /// The UART's registers and what the guest has not read yet.
    pub fn saved(&self) -> serde_json::Value {
        serde_json::json!({
            "rbr": self.rbr, "ier": self.ier, "iir": self.iir, "lcr": self.lcr, "mcr": self.mcr, "lsr": self.lsr,
            "msr": self.msr, "scr": self.scr, "dll": self.dll, "dlm": self.dlm, "dlab": self.dlab,
            "rx": self.rx_queue.iter().copied().collect::<Vec<u8>>(),
        })
    }

    pub fn restore(&mut self, saved: &serde_json::Value) {
        let b = |key: &str| saved[key].as_u64().unwrap_or(0) as u8;
        (self.rbr, self.ier, self.iir, self.lcr, self.mcr) = (b("rbr"), b("ier"), b("iir"), b("lcr"), b("mcr"));
        (self.lsr, self.msr, self.scr, self.dll, self.dlm) = (b("lsr"), b("msr"), b("scr"), b("dll"), b("dlm"));
        self.dlab = saved["dlab"].as_bool().unwrap_or(false);
        self.rx_queue = saved["rx"].as_array().into_iter().flatten().filter_map(|v| v.as_u64()).map(|v| v as u8).collect();
    }

    pub fn enqueue_rx(&mut self, bytes: &[u8]) {
        tracing::debug!("serial: {} byte(s) from the host: {:02x?}", bytes.len(), &bytes[..bytes.len().min(32)]);
        let room = RX_QUEUE_MAX.saturating_sub(self.rx_queue.len());
        self.rx_queue.extend(bytes.iter().take(room));
        self.load_rx();
        self.update_irq();
    }

    /// Move the next queued byte into RBR if the guest has consumed the last one.
    fn load_rx(&mut self) {
        if self.lsr & LSR_DR == 0 {
            if let Some(b) = self.rx_queue.pop_front() {
                self.rbr = b;
                self.lsr |= LSR_DR;
            }
        }
    }

    /// Count a register access; every so often say where they go. Ordinary
    /// console use is far below the threshold, a guest stuck polling is not.
    fn count(&mut self, reg: u16, write: bool) {
        let Some(slot) = self.accesses.get_mut(reg as usize) else { return };
        slot[write as usize] += 1;
        let total: u32 = self.accesses.iter().flatten().sum();
        if total >= REPORT_EVERY {
            tracing::debug!(
                "serial: {total} accesses, [read, write] by register 0..7: {:?}; ier={:#04x} iir={:#04x} lsr={:#04x} lcr={:#04x} mcr={:#04x} queued={}",
                self.accesses, self.ier, self.iir, self.lsr, self.lcr, self.mcr, self.rx_queue.len()
            );
            self.accesses = [[0; 2]; 8];
        }
    }

    pub fn write_port(&mut self, port: u16, data: u8) {
        let reg = port - SERIAL_BASE;
        self.count(reg, true);
        match reg {
            0 => {
                if self.dlab {
                    self.dll = data;
                } else {
                    // THR write -- transmit byte
                    self.transmit_byte(data);
                    // LSR: THRE clear while transmitting, then set again
                    self.lsr &= !LSR_THRE;
                    self.lsr &= !LSR_TEMT;
                    // Immediately ready again (we flush instantly)
                    self.lsr |= LSR_THRE | LSR_TEMT;
                    self.update_irq();
                }
            }
            1 => {
                if self.dlab {
                    self.dlm = data;
                } else {
                    self.ier = data;
                    self.update_irq();
                }
            }
            2 => { /* FCR -- ignore FIFO control */ }
            3 => { self.lcr = data; self.dlab = data & 0x80 != 0; }
            4 => { self.mcr = data; }
            7 => { self.scr = data; }
            _ => {}
        }
    }

    pub fn read_port(&mut self, port: u16) -> u8 {
        let reg = port - SERIAL_BASE;
        self.count(reg, false);
        match reg {
            0 => {
                if self.dlab { self.dll }
                else {
                    let v = self.rbr;
                    self.lsr &= !LSR_DR;
                    self.load_rx();
                    self.update_irq();
                    v
                }
            }
            1 => if self.dlab { self.dlm } else { self.ier },
            2 => {
                // Reading IIR clears THRI interrupt
                let v = self.iir;
                if v == IIR_THRI { self.iir = IIR_NO_INT; }
                v
            }
            3 => self.lcr,
            4 => self.mcr,
            5 => self.lsr,
            6 => self.msr,
            7 => self.scr,
            _ => 0xFF,
        }
    }

    fn transmit_byte(&mut self, b: u8) {
        self.output.push(b);
        if b == b'\n' || self.output.len() >= 64 {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        if !self.output.is_empty() {
            let _ = std::io::stdout().write_all(&self.output);
            let _ = std::io::stdout().flush();
            self.output.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RBR: u16 = SERIAL_BASE;
    const IER: u16 = SERIAL_BASE + 1;
    const IIR: u16 = SERIAL_BASE + 2;
    const LSR: u16 = SERIAL_BASE + 5;

    #[test]
    fn a_whole_line_arriving_at_once_is_delivered_intact() {
        let mut s = Serial::new();
        s.write_port(IER, IER_RDI);
        s.enqueue_rx(b"root\n");
        let mut got = Vec::new();
        while s.read_port(LSR) & LSR_DR != 0 {
            assert_eq!(s.read_port(IIR), IIR_RDI);
            got.push(s.read_port(RBR));
        }
        assert_eq!(got, b"root\n");
        assert_eq!(s.read_port(IIR), IIR_NO_INT);
    }

    #[test]
    fn input_is_not_hidden_behind_transmitter_empty() {
        let mut s = Serial::new();
        s.write_port(IER, IER_RDI | IER_THRI); // guest is echoing: TX interrupt enabled
        s.enqueue_rx(b"x");
        assert_eq!(s.read_port(IIR), IIR_RDI);
        assert_eq!(s.read_port(RBR), b'x');
        assert_eq!(s.read_port(IIR), IIR_THRI);
    }

    #[test]
    fn input_before_the_guest_enables_interrupts_is_kept() {
        let mut s = Serial::new();
        s.enqueue_rx(b"ab");
        assert_eq!(s.read_port(IIR), IIR_NO_INT);
        s.write_port(IER, IER_RDI);
        assert_eq!(s.read_port(IIR), IIR_RDI);
        assert_eq!((s.read_port(RBR), s.read_port(RBR)), (b'a', b'b'));
    }
}
