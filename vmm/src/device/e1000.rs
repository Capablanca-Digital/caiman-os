//! Intel 82540EM gigabit network card ("e1000").
//!
//! virtio-net is the fast path but needs a driver in the guest. A VM
//! exported from VMware, Hyper-V or bare metal usually has none, and
//! Windows never ships one. The 82540EM is the card nearly every operating
//! system released in the last twenty years recognises on its own, which is
//! why hypervisors that import foreign machines emulate it.
//!
//! Implemented: the register set drivers touch, the EEPROM (through EERD and
//! bit-banged Microwire), the PHY behind MDIC, legacy receive descriptors,
//! legacy and extended transmit descriptors with checksum offload and TCP
//! segmentation, VLAN tag insertion, and a pin-based interrupt. Link is
//! always up at 1 Gb/s full duplex. Not implemented: wake-on-LAN, flow
//! control, statistics (they read as zero), multicast hash filtering (all
//! multicast is accepted).
//!
//! Register writes come from vCPU threads and only update state; frames move
//! on a worker thread that owns the tap device.

use std::os::unix::io::AsRawFd;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use kvm_ioctls::VmFd;
use tracing::{debug, info, warn};
use vmm_sys_util::eventfd::EventFd;

use super::pci::{PciConfig, PciDevice};
use crate::kvm::memory::GuestMemory;
use crate::virtio::tap::Tap;

pub const BAR_SIZE: u32 = 0x2_0000;
const IO_BAR_PORTS: u16 = 8;

// Registers (byte offsets into BAR 0).
const CTRL: u32 = 0x0000;
const STATUS: u32 = 0x0008;
const EECD: u32 = 0x0010;
const EERD: u32 = 0x0014;
const MDIC: u32 = 0x0020;
const VET: u32 = 0x0038;
const ICR: u32 = 0x00C0;
const ICS: u32 = 0x00C8;
const IMS: u32 = 0x00D0;
const IMC: u32 = 0x00D8;
const RCTL: u32 = 0x0100;
const TCTL: u32 = 0x0400;
const RDBAL: u32 = 0x2800;
const RDBAH: u32 = 0x2804;
const RDLEN: u32 = 0x2808;
const RDH: u32 = 0x2810;
const RDT: u32 = 0x2818;
const TDBAL: u32 = 0x3800;
const TDBAH: u32 = 0x3804;
const TDLEN: u32 = 0x3808;
const TDH: u32 = 0x3810;
const TDT: u32 = 0x3818;
const STATS: std::ops::Range<u32> = 0x4000..0x4128;
const RA: u32 = 0x5400;
const RA_ENTRIES: u32 = 16;

const CTRL_SLU: u32 = 1 << 6;
const CTRL_RST: u32 = 1 << 26;
const CTRL_VME: u32 = 1 << 30;
/// Full duplex, link up, 1000 Mb/s.
const STATUS_VALUE: u32 = 0x01 | 0x02 | 0x80;

const EECD_SK: u32 = 0x01;
const EECD_CS: u32 = 0x02;
const EECD_DI: u32 = 0x04;
const EECD_DO: u32 = 0x08;
const EECD_REQ: u32 = 0x40;
const EECD_GNT: u32 = 0x80;
const EECD_PRES: u32 = 0x100;

const ICR_TXDW: u32 = 0x01;
const ICR_TXQE: u32 = 0x02;
const ICR_LSC: u32 = 0x04;
const ICR_RXO: u32 = 0x40;
const ICR_RXT0: u32 = 0x80;
const ICR_MDAC: u32 = 0x200;

const RCTL_EN: u32 = 1 << 1;
const RCTL_UPE: u32 = 1 << 3;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_BSEX: u32 = 1 << 25;
const RCTL_SECRC: u32 = 1 << 26;
const TCTL_EN: u32 = 1 << 1;

// Transmit descriptor command bits, as they sit in the second dword.
const TXD_EOP: u32 = 1 << 24;
const TXD_IC: u32 = 1 << 26; // legacy: insert checksum
const TXD_TSE: u32 = 1 << 26; // data/context: TCP segmentation
const TXD_RS: u32 = 1 << 27;
const TXD_DEXT: u32 = 1 << 29;
const TXD_VLE: u32 = 1 << 30;
const TXD_POPTS_IXSM: u8 = 0x01;
const TXD_POPTS_TXSM: u8 = 0x02;

const RXD_DD: u8 = 0x01;
const RXD_EOP: u8 = 0x02;
/// "Ignore checksum indication": we do not verify, the guest must.
const RXD_IXSM: u8 = 0x04;

const DESC: u64 = 16;
/// A segmented send is at most 64 KiB of payload plus headers.
const MAX_TX_PACKET: usize = 0x1_0000 + 256;
const MIN_FRAME: usize = 60;

const PHY_ADDR: u32 = 1;
const PHY_READ_ONLY: [usize; 7] = [1, 2, 3, 5, 6, 10, 17];

#[derive(Default, Clone)]
struct TxContext {
    ipcss: usize,
    ipcso: usize,
    ipcse: usize,
    tucss: usize,
    tucso: usize,
    tucse: usize,
    hdr_len: usize,
    mss: usize,
    ipv4: bool,
    tcp: bool,
    tse: bool,
}

#[derive(Default)]
struct TxPacket {
    data: Vec<u8>,
    /// POPTS of the first data descriptor.
    popts: u8,
    /// The packet asked for segmentation.
    segment: bool,
    /// Legacy checksum request: (start, where to store).
    legacy_sum: Option<(usize, usize)>,
    oversized: bool,
}

pub struct E1000State {
    regs: Vec<u32>,
    mac: [u8; 6],
    eeprom: [u16; 64],
    phy: [u16; 32],
    irqfd: EventFd,
    icr: u32,
    ims: u32,
    io_addr: u32,

    // Microwire shifter behind EECD.
    ee_old: u32,
    ee_in: u32,
    ee_bits_in: u32,
    ee_bit_out: u32,
    ee_reading: bool,

    ctx: TxContext,
    pkt: TxPacket,
}

impl E1000State {
    pub fn new(mac: [u8; 6], irqfd: EventFd) -> Self {
        let mut s = Self {
            regs: vec![0; (BAR_SIZE / 4) as usize],
            mac,
            eeprom: [0xFFFF; 64],
            phy: [0; 32],
            irqfd,
            icr: 0,
            ims: 0,
            io_addr: 0,
            ee_old: 0,
            ee_in: 0,
            ee_bits_in: 0,
            ee_bit_out: 0,
            ee_reading: false,
            ctx: TxContext::default(),
            pkt: TxPacket::default(),
        };
        s.init_eeprom();
        s.reset();
        s
    }

    /// The card as the guest left it, for saving a machine: every
    /// register, the EEPROM and the PHY, the shifter behind EECD, and the
    /// frame being put together for sending. Taken with the worker held.
    pub fn saved(&self) -> serde_json::Value {
        use serde_json::json;
        let hex = |bytes: &mut dyn Iterator<Item = u8>| bytes.map(|b| format!("{b:02x}")).collect::<String>();
        let (c, p) = (&self.ctx, &self.pkt);
        json!({
            "regs": hex(&mut self.regs.iter().flat_map(|r| r.to_le_bytes())),
            "eeprom": self.eeprom.to_vec(), "phy": self.phy.to_vec(),
            "icr": self.icr, "ims": self.ims, "io_addr": self.io_addr,
            "ee": [self.ee_old, self.ee_in, self.ee_bits_in, self.ee_bit_out, self.ee_reading as u32],
            "ctx": { "at": [c.ipcss, c.ipcso, c.ipcse, c.tucss, c.tucso, c.tucse, c.hdr_len, c.mss], "ipv4": c.ipv4, "tcp": c.tcp, "tse": c.tse },
            "pkt": { "data": hex(&mut p.data.iter().copied()), "popts": p.popts, "segment": p.segment, "legacy_sum": p.legacy_sum.map(|(a, b)| [a, b]), "oversized": p.oversized },
        })
    }

    pub fn restore(&mut self, saved: &serde_json::Value) -> Result<()> {
        fn unhex(text: Option<&str>, what: &str) -> Result<Vec<u8>> {
            let text = text.filter(|t| t.len() % 2 == 0 && t.is_ascii()).ok_or_else(|| anyhow::anyhow!("the saved e1000 card lacks {what}"))?;
            (0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(Into::into)).collect()
        }
        let n = |v: &serde_json::Value, what: &str| v.as_u64().ok_or_else(|| anyhow::anyhow!("the saved e1000 card lacks {what}"));
        let regs = unhex(saved["regs"].as_str(), "its registers")?;
        anyhow::ensure!(regs.len() == self.regs.len() * 4, "the saved e1000 card's registers are not whole");
        let list = |key: &str, len: usize| saved[key].as_array().filter(|l| l.len() == len).ok_or_else(|| anyhow::anyhow!("the saved e1000 card lacks its {key}"));
        let (eeprom, phy, ee, at) = (list("eeprom", 64)?, list("phy", 32)?, list("ee", 5)?, saved["ctx"]["at"].as_array().filter(|l| l.len() == 8).ok_or_else(|| anyhow::anyhow!("the saved e1000 card lacks its sending context"))?);
        let data = unhex(saved["pkt"]["data"].as_str(), "the frame it was sending")?;

        for (reg, bytes) in self.regs.iter_mut().zip(regs.chunks_exact(4)) {
            *reg = u32::from_le_bytes(bytes.try_into().unwrap());
        }
        for (word, saved) in self.eeprom.iter_mut().zip(eeprom) { *word = saved.as_u64().unwrap_or(0xFFFF) as u16 }
        for (word, saved) in self.phy.iter_mut().zip(phy) { *word = saved.as_u64().unwrap_or(0) as u16 }
        self.icr = n(&saved["icr"], "its interrupt cause")? as u32;
        self.ims = n(&saved["ims"], "its interrupt mask")? as u32;
        self.io_addr = saved["io_addr"].as_u64().unwrap_or(0) as u32;
        let e = |i: usize| ee[i].as_u64().unwrap_or(0) as u32;
        (self.ee_old, self.ee_in, self.ee_bits_in, self.ee_bit_out, self.ee_reading) = (e(0), e(1), e(2), e(3), e(4) != 0);
        let a = |i: usize| at[i].as_u64().unwrap_or(0) as usize;
        let c = &saved["ctx"];
        self.ctx = TxContext {
            ipcss: a(0), ipcso: a(1), ipcse: a(2), tucss: a(3), tucso: a(4), tucse: a(5), hdr_len: a(6), mss: a(7),
            ipv4: c["ipv4"].as_bool().unwrap_or(false), tcp: c["tcp"].as_bool().unwrap_or(false), tse: c["tse"].as_bool().unwrap_or(false),
        };
        let p = &saved["pkt"];
        self.pkt = TxPacket {
            data,
            popts: p["popts"].as_u64().unwrap_or(0) as u8,
            segment: p["segment"].as_bool().unwrap_or(false),
            legacy_sum: p["legacy_sum"].as_array().and_then(|l| Some((l.first()?.as_u64()? as usize, l.get(1)?.as_u64()? as usize))),
            oversized: p["oversized"].as_bool().unwrap_or(false),
        };
        Ok(())
    }

    fn init_eeprom(&mut self) {
        let e = &mut self.eeprom;
        for i in 0..3 {
            e[i] = u16::from_le_bytes([self.mac[2 * i], self.mac[2 * i + 1]]);
        }
        e[0x03] = 0x0000; // compatibility
        e[0x05] = 0x0000;
        e[0x08] = 0x3000; // PBA number
        e[0x09] = 0x1000;
        e[0x0A] = 0x6403; // initialization control 1
        e[0x0B] = PCI_SUBSYSTEM;
        e[0x0C] = PCI_VENDOR;
        e[0x0D] = PCI_DEVICE;
        e[0x0E] = PCI_VENDOR;
        e[0x0F] = 0x3040; // initialization control 2
        // Drivers refuse an EEPROM whose words do not add up to 0xBABA.
        e[0x3F] = 0;
        let sum = e.iter().fold(0u16, |a, w| a.wrapping_add(*w));
        e[0x3F] = 0xBABAu16.wrapping_sub(sum);
    }

    fn reset(&mut self) {
        self.regs.iter_mut().for_each(|r| *r = 0);
        self.icr = 0;
        self.ims = 0;
        self.ctx = TxContext::default();
        self.pkt = TxPacket::default();
        self.set(VET, 0x8100);
        // Receive address 0 holds the card's own MAC, marked valid.
        let m = self.mac;
        self.set(RA, u32::from_le_bytes([m[0], m[1], m[2], m[3]]));
        self.set(RA + 4, u32::from_le_bytes([m[4], m[5], 0, 0x80]));

        self.phy = [0; 32];
        self.phy[0] = 0x1140; // autonegotiation on, full duplex, 1000
        self.phy[1] = 0x796D; // link up, autonegotiation complete
        self.phy[2] = 0x0141; // Marvell 88E1000
        self.phy[3] = 0x0C20;
        self.phy[4] = 0x0DE1;
        self.phy[5] = 0x45E1; // link partner
        self.phy[9] = 0x0E00;
        self.phy[10] = 0x3C00;
        self.phy[16] = 0x0360;
        self.phy[17] = 0xAC00; // 1000 Mb/s, full duplex, resolved, link up
        self.phy[20] = 0x0D60;
    }

    fn get(&self, reg: u32) -> u32 {
        self.regs[(reg / 4) as usize]
    }

    fn set(&mut self, reg: u32, val: u32) {
        self.regs[(reg / 4) as usize] = val;
    }

    // ---- interrupt --------------------------------------------------------

    pub fn irq_pending(&self) -> bool {
        self.icr & self.ims != 0
    }

    fn raise_irq_if_pending(&self) {
        if self.irq_pending() {
            tracing::trace!("e1000: interrupt raised, icr={:#x} ims={:#x}", self.icr, self.ims);
            let _ = self.irqfd.write(1);
        }
    }

    fn cause(&mut self, bits: u32) {
        self.icr |= bits;
        self.raise_irq_if_pending();
    }

    // ---- registers --------------------------------------------------------

    pub fn read(&mut self, reg: u32) -> u32 {
        let reg = reg & !3;
        if reg >= BAR_SIZE {
            return 0;
        }
        match reg {
            STATUS => STATUS_VALUE,
            ICR => {
                tracing::trace!("e1000: ICR read {:#x} (ims={:#x})", self.icr, self.ims);
                std::mem::take(&mut self.icr) // reading acknowledges
            }
            IMS => self.ims,
            EECD => self.read_eecd(),
            r if STATS.contains(&r) => 0,
            r => self.get(r),
        }
    }

    /// Returns true if the worker has something to look at.
    pub fn write(&mut self, reg: u32, val: u32) -> bool {
        let reg = reg & !3;
        if reg >= BAR_SIZE {
            return false;
        }
        match reg {
            CTRL => {
                if val & CTRL_RST != 0 {
                    self.reset();
                } else {
                    // The link comes up when the driver first asks for it. A
                    // driver also rewrites CTRL, with the bit still set, while
                    // it handles a link change: reporting another change each
                    // time keeps it handling link changes for ever, and the
                    // guest's network stack restarting the interface.
                    let was_up = self.get(CTRL) & CTRL_SLU != 0;
                    self.set(CTRL, val);
                    if val & CTRL_SLU != 0 && !was_up {
                        tracing::trace!("e1000: link up reported (CTRL.SLU set)");
                        self.cause(ICR_LSC);
                    }
                }
            }
            STATUS => {}
            EECD => self.write_eecd(val),
            EERD => {
                // Bit 0 starts a read of the word in bits 15:8; bit 4 says done.
                let word = (val >> 8) & 0xFF;
                let data = self.eeprom.get(word as usize).copied().unwrap_or(0xFFFF);
                let done = if val & 1 != 0 { (data as u32) << 16 | 0x10 } else { 0 };
                self.set(EERD, (val & 0xFF00) | done);
            }
            MDIC => self.write_mdic(val),
            ICR => self.icr &= !val,
            ICS => {
                tracing::trace!("e1000: ICS <- {val:#x}");
                self.cause(val)
            }
            IMS => {
                tracing::trace!("e1000: IMS <- {val:#x}");
                self.ims |= val;
                self.raise_irq_if_pending();
            }
            IMC => {
                tracing::trace!("e1000: IMC <- {val:#x}");
                self.ims &= !val;
            }
            RDH | RDT | TDH | TDT => {
                if reg == RDT {
                    tracing::trace!("e1000: RDT <- {} (rdh={})", val & 0xFFFF, self.get(RDH));
                }
                self.set(reg, val & 0xFFFF);
                return reg == RDT || reg == TDT;
            }
            RDLEN | TDLEN => self.set(reg, val & 0xF_FF80),
            RDBAL | TDBAL => self.set(reg, val & !0xF),
            RCTL | TCTL => {
                self.set(reg, val);
                return true;
            }
            r => self.set(r, val),
        }
        false
    }

    /// The EEPROM is a 93C46: with chip select high, each rising clock edge
    /// shifts in one bit. A start bit, the opcode 10 and a 6-bit address
    /// select a word, which is then shifted out high bit first.
    fn write_eecd(&mut self, val: u32) {
        let old = std::mem::replace(&mut self.ee_old, val);
        if val & EECD_CS == 0 {
            return;
        }
        if (val ^ old) & EECD_CS != 0 {
            self.ee_in = 0;
            self.ee_bits_in = 0;
            self.ee_bit_out = 0;
            self.ee_reading = false;
        }
        if (val ^ old) & EECD_SK == 0 {
            return;
        }
        if val & EECD_SK == 0 {
            self.ee_bit_out = self.ee_bit_out.wrapping_add(1);
            return;
        }
        self.ee_in = self.ee_in << 1 | (val & EECD_DI != 0) as u32;
        self.ee_bits_in += 1;
        if self.ee_bits_in == 9 && !self.ee_reading {
            self.ee_bit_out = ((self.ee_in & 0x3F) << 4).wrapping_sub(1);
            self.ee_reading = (self.ee_in >> 6) & 7 == 0b110;
        }
    }

    fn read_eecd(&self) -> u32 {
        let mut v = (self.ee_old & (EECD_SK | EECD_CS | EECD_DI | EECD_REQ)) | EECD_PRES | EECD_GNT;
        let word = self.eeprom[((self.ee_bit_out >> 4) & 0x3F) as usize];
        let bit = (word >> ((self.ee_bit_out & 0xF) ^ 0xF)) & 1;
        if !self.ee_reading || bit != 0 {
            v |= EECD_DO;
        }
        v
    }

    fn write_mdic(&mut self, val: u32) {
        let reg = ((val >> 16) & 0x1F) as usize;
        let phy = (val >> 21) & 0x1F;
        let mut out = val & !(1 << 28 | 1 << 30);
        if phy != PHY_ADDR {
            out |= 1 << 30; // error: nothing at that address
        } else if (val >> 26) & 3 == 2 {
            out = (out & !0xFFFF) | self.phy[reg] as u32;
        } else if (val >> 26) & 3 == 1 {
            let data = val as u16;
            if reg == 0 {
                // Reset and restart-autonegotiation clear themselves; the
                // link then comes (back) up.
                self.phy[0] = data & !(0x8000 | 0x0200);
                if data & (0x8000 | 0x0200) != 0 {
                    tracing::trace!("e1000: link change reported (PHY control <- {data:#06x})");
                    self.icr |= ICR_LSC;
                }
            } else if !PHY_READ_ONLY.contains(&reg) {
                self.phy[reg] = data;
            }
        }
        self.set(MDIC, out | 1 << 28); // ready
        if val & 1 << 29 != 0 {
            self.icr |= ICR_MDAC;
        }
        self.raise_irq_if_pending();
    }

    // ---- receive ----------------------------------------------------------

    fn rx_buffer_size(&self) -> usize {
        let base = 2048usize >> ((self.get(RCTL) >> 16) & 3);
        if self.get(RCTL) & RCTL_BSEX != 0 { base * 16 } else { base }
    }

    fn rx_ring(&self) -> (u64, u32) {
        ((self.get(RDBAH) as u64) << 32 | self.get(RDBAL) as u64, self.get(RDLEN) / DESC as u32)
    }

    /// Whether a frame could be stored right now. The worker leaves frames
    /// queued in the tap while this is false instead of dropping them.
    pub fn can_receive(&self) -> bool {
        let (_, n) = self.rx_ring();
        self.get(RCTL) & RCTL_EN != 0 && n != 0 && self.get(RDH) != self.get(RDT)
    }

    fn accepts(&self, frame: &[u8]) -> bool {
        let rctl = self.get(RCTL);
        if rctl & RCTL_UPE != 0 {
            return true;
        }
        let dst = &frame[..6];
        if dst == [0xFF; 6] {
            return rctl & RCTL_BAM != 0;
        }
        if dst[0] & 1 != 0 {
            return true; // multicast: no hash filtering
        }
        (0..RA_ENTRIES).any(|i| {
            let lo = self.get(RA + 8 * i).to_le_bytes();
            let hi = self.get(RA + 8 * i + 4);
            hi & 0x8000_0000 != 0 && dst[..4] == lo && dst[4..] == hi.to_le_bytes()[..2]
        })
    }

    /// Store one frame from the wire. Returns false if it was not delivered.
    pub fn receive(&mut self, mem: &GuestMemory, frame: &[u8]) -> bool {
        if self.get(RCTL) & RCTL_EN == 0 || frame.len() < 14 || !self.accepts(frame) {
            tracing::trace!("e1000: frame of {} bytes not for the guest (rctl={:#x})", frame.len(), self.get(RCTL));
            return false;
        }
        let mut data = frame.to_vec();
        if data.len() < MIN_FRAME {
            data.resize(MIN_FRAME, 0);
        }
        if self.get(RCTL) & RCTL_SECRC == 0 {
            data.extend_from_slice(&[0; 4]); // the guest expects the FCS to be there
        }

        let (base, n) = self.rx_ring();
        let size = self.rx_buffer_size();
        let need = data.len().div_ceil(size) as u32;
        let free = if n == 0 { 0 } else { (self.get(RDT) + n - self.get(RDH)) % n };
        if free < need {
            tracing::trace!("e1000: no room for a frame of {} bytes (rdh={} rdt={})", frame.len(), self.get(RDH), self.get(RDT));
            self.cause(ICR_RXO);
            return false;
        }
        let chunks = data.chunks(size).count();
        for (i, chunk) in data.chunks(size).enumerate() {
            let head = self.get(RDH);
            let at = base + head as u64 * DESC;
            let Ok(raw) = mem.read_slice(at, 8) else {
                warn!("e1000: receive ring is not in guest memory");
                return false;
            };
            let buffer = u64::from_le_bytes(raw.try_into().unwrap());
            let mut tail = [0u8; 8];
            tail[0..2].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
            tail[4] = RXD_DD | RXD_IXSM | if i + 1 == chunks { RXD_EOP } else { 0 };
            if mem.write_slice(chunk, buffer).is_err() || mem.write_slice(&tail, at + 8).is_err() {
                warn!("e1000: receive buffer is not in guest memory");
                return false;
            }
            self.set(RDH, (head + 1) % n);
        }
        tracing::trace!("e1000: received {} bytes, rdh={} rdt={}", frame.len(), self.get(RDH), self.get(RDT));
        self.cause(ICR_RXT0);
        true
    }

    // ---- transmit ---------------------------------------------------------

    /// Walk the transmit ring and return the frames to put on the wire.
    pub fn transmit(&mut self, mem: &GuestMemory) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        if self.get(TCTL) & TCTL_EN == 0 {
            return frames;
        }
        let base = (self.get(TDBAH) as u64) << 32 | self.get(TDBAL) as u64;
        let n = self.get(TDLEN) / DESC as u32;
        let mut causes = 0;
        let mut took_any = false;
        // At most one lap: a guest cannot keep us here by chasing its tail.
        for _ in 0..n {
            let head = self.get(TDH);
            if head == self.get(TDT) {
                break;
            }
            let at = base + head as u64 * DESC;
            let Ok(raw) = mem.read_slice(at, DESC as usize) else {
                warn!("e1000: transmit ring is not in guest memory");
                break;
            };
            took_any = true;
            self.tx_descriptor(mem, &raw, &mut frames);
            let lower = u32::from_le_bytes(raw[8..12].try_into().unwrap());
            if lower & TXD_RS != 0 {
                let _ = mem.write_slice(&[raw[12] | 1], at + 12); // descriptor done
                causes |= ICR_TXDW;
            }
            self.set(TDH, (head + 1) % n);
        }
        // "Queue empty" is news only when this pass emptied it: the worker
        // also comes through here for every received frame, and telling the
        // guest each time would interrupt it for nothing.
        if took_any && self.get(TDH) == self.get(TDT) {
            causes |= ICR_TXQE;
        }
        if causes != 0 {
            tracing::trace!("e1000: sent {} frame(s), tdh={} tdt={}", frames.len(), self.get(TDH), self.get(TDT));
            self.cause(causes);
        }
        frames
    }

    fn tx_descriptor(&mut self, mem: &GuestMemory, raw: &[u8], frames: &mut Vec<Vec<u8>>) {
        let addr = u64::from_le_bytes(raw[0..8].try_into().unwrap());
        let lower = u32::from_le_bytes(raw[8..12].try_into().unwrap());
        let upper = u32::from_le_bytes(raw[12..16].try_into().unwrap());
        let extended = lower & TXD_DEXT != 0;

        if extended && (lower >> 20) & 0xF == 0 {
            // Context descriptor: offsets for the packets that follow.
            let w = |i: usize| u16::from_le_bytes([raw[i], raw[i + 1]]) as usize;
            let tcp = lower & 1 << 24 != 0;
            self.ctx = TxContext {
                ipcss: raw[0] as usize,
                ipcso: raw[1] as usize,
                ipcse: w(2),
                tucss: raw[4] as usize,
                tucso: raw[5] as usize,
                tucse: w(6),
                hdr_len: raw[13] as usize,
                mss: w(14),
                ipv4: lower & 1 << 25 != 0,
                tcp,
                tse: lower & TXD_TSE != 0,
            };
            if self.ctx.tucso == 0 {
                // Some drivers leave it out; it is where the protocol puts it.
                self.ctx.tucso = self.ctx.tucss + if tcp { 16 } else { 6 };
            }
            return;
        }

        let len = if extended { lower & 0xF_FFFF } else { lower & 0xFFFF } as usize;
        if self.pkt.data.is_empty() && !self.pkt.oversized {
            if extended {
                self.pkt.popts = (upper >> 8) as u8;
                self.pkt.segment = lower & TXD_TSE != 0;
                self.pkt.legacy_sum = None;
            } else {
                self.pkt.popts = 0;
                self.pkt.segment = false;
                self.pkt.legacy_sum = (lower & TXD_IC != 0)
                    .then_some((((upper >> 8) & 0xFF) as usize, ((lower >> 16) & 0xFF) as usize));
            }
        }
        if self.pkt.data.len() + len > MAX_TX_PACKET {
            self.pkt.oversized = true;
        } else if len != 0 {
            match mem.read_slice(addr, len) {
                Ok(bytes) => self.pkt.data.extend_from_slice(&bytes),
                Err(_) => self.pkt.oversized = true, // unusable: drop the packet
            }
        }
        if lower & TXD_EOP == 0 {
            return;
        }

        let pkt = std::mem::take(&mut self.pkt);
        if pkt.oversized || pkt.data.len() < 14 {
            debug!("e1000: dropped a malformed transmit packet");
            return;
        }
        let vlan = (lower & TXD_VLE != 0 && self.get(CTRL) & CTRL_VME != 0).then_some((upper >> 16) as u16);
        let mut out = if pkt.segment && self.ctx.tse {
            segment(&pkt.data, &self.ctx, pkt.popts)
        } else {
            let mut data = pkt.data;
            if let Some((css, cso)) = pkt.legacy_sum {
                put_checksum(&mut data, cso, css, 0);
            }
            if pkt.popts & TXD_POPTS_TXSM != 0 {
                put_checksum(&mut data, self.ctx.tucso, self.ctx.tucss, self.ctx.tucse);
            }
            if pkt.popts & TXD_POPTS_IXSM != 0 {
                put_checksum(&mut data, self.ctx.ipcso, self.ctx.ipcss, self.ctx.ipcse);
            }
            vec![data]
        };
        if let Some(tci) = vlan {
            let vet = self.get(VET) as u16;
            for f in out.iter_mut() {
                let mut tag = vet.to_be_bytes().to_vec();
                tag.extend_from_slice(&tci.to_be_bytes());
                f.splice(12..12, tag);
            }
        }
        frames.append(&mut out);
    }
}

/// One's-complement sum of `data` as big-endian 16-bit words.
fn ones_sum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    for pair in data.chunks(2) {
        sum += (pair[0] as u32) << 8 | pair.get(1).copied().unwrap_or(0) as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    sum
}

/// Checksum `data[start..=end]` (to the end of the packet if `end` is 0) and
/// store it at `at`. The field's current content is part of the sum: drivers
/// leave the pseudo-header sum there.
fn put_checksum(data: &mut [u8], at: usize, start: usize, end: usize) {
    let stop = if end == 0 || end >= data.len() { data.len() } else { end + 1 };
    if start >= stop || at + 2 > data.len() {
        return;
    }
    let sum = !(ones_sum(&data[start..stop]) as u16);
    data[at..at + 2].copy_from_slice(&sum.to_be_bytes());
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn set_be16(data: &mut [u8], at: usize, v: u16) {
    if let Some(slot) = data.get_mut(at..at + 2) {
        slot.copy_from_slice(&v.to_be_bytes());
    }
}

/// TCP segmentation offload: cut one large send into frames of at most
/// `mss` payload bytes, each with the original headers adjusted the way the
/// card does it (lengths, IP identification, TCP sequence and flags, sums).
fn segment(data: &[u8], ctx: &TxContext, popts: u8) -> Vec<Vec<u8>> {
    if ctx.mss == 0 || ctx.hdr_len == 0 || ctx.hdr_len > data.len() {
        return Vec::new();
    }
    let (header, payload) = data.split_at(ctx.hdr_len);
    let pieces: Vec<&[u8]> = if payload.is_empty() { vec![payload] } else { payload.chunks(ctx.mss).collect() };
    let mut out = Vec::with_capacity(pieces.len());
    for (i, piece) in pieces.iter().enumerate() {
        let mut f = header.to_vec();
        f.extend_from_slice(piece);
        let last = i + 1 == pieces.len();

        if ctx.ipv4 {
            let total = f.len().saturating_sub(ctx.ipcss) as u16;
            set_be16(&mut f, ctx.ipcss + 2, total);
            if let Some(id) = be16(&f, ctx.ipcss + 4) {
                set_be16(&mut f, ctx.ipcss + 4, id.wrapping_add(i as u16));
            }
        } else {
            // IPv6: the payload length excludes the 40-byte fixed header.
            let payload_len = f.len().saturating_sub(ctx.ipcss + 40) as u16;
            set_be16(&mut f, ctx.ipcss + 4, payload_len);
        }

        let l4_len = f.len().saturating_sub(ctx.tucss);
        if ctx.tcp {
            if let Some(seq) = f.get(ctx.tucss + 4..ctx.tucss + 8) {
                let seq = u32::from_be_bytes(seq.try_into().unwrap()).wrapping_add((i * ctx.mss) as u32);
                f[ctx.tucss + 4..ctx.tucss + 8].copy_from_slice(&seq.to_be_bytes());
            }
            if !last {
                if let Some(flags) = f.get_mut(ctx.tucss + 13) {
                    *flags &= !0x09; // FIN and PSH belong to the last segment
                }
            }
        } else {
            set_be16(&mut f, ctx.tucss + 4, l4_len as u16);
        }

        if popts & TXD_POPTS_TXSM != 0 {
            // The driver's pseudo-header sum leaves the length out, because
            // only the card knows each segment's.
            if let Some(partial) = be16(&f, ctx.tucso) {
                let mut sum = partial as u32 + l4_len as u32;
                sum = (sum & 0xFFFF) + (sum >> 16);
                set_be16(&mut f, ctx.tucso, sum as u16);
            }
            put_checksum(&mut f, ctx.tucso, ctx.tucss, ctx.tucse);
        }
        if popts & TXD_POPTS_IXSM != 0 {
            put_checksum(&mut f, ctx.ipcso, ctx.ipcss, ctx.ipcse);
        }
        out.push(f);
    }
    out
}

// ---- PCI device -------------------------------------------------------------

const PCI_VENDOR: u16 = 0x8086;
const PCI_DEVICE: u16 = 0x100E; // 82540EM
const PCI_SUBSYSTEM: u16 = 0x001E; // PRO/1000 MT Desktop

pub struct E1000PciDevice {
    config: PciConfig,
    state: Arc<Mutex<E1000State>>,
    kick: EventFd,
}

impl E1000PciDevice {
    fn reg_read(&self, reg: u32, data: &mut [u8]) {
        let val = self.state.lock().unwrap().read(reg).to_le_bytes();
        for (i, b) in data.iter_mut().enumerate() {
            *b = val.get((reg as usize & 3) + i).copied().unwrap_or(0);
        }
    }

    fn reg_write(&self, reg: u32, data: &[u8]) {
        // Registers are 32 bits wide and drivers write them whole.
        let Ok(bytes) = <[u8; 4]>::try_from(data) else { return };
        if self.state.lock().unwrap().write(reg, u32::from_le_bytes(bytes)) {
            let _ = self.kick.write(1);
        }
    }
}

impl PciDevice for E1000PciDevice {
    fn config(&self) -> &PciConfig {
        &self.config
    }

    fn config_mut(&mut self) -> &mut PciConfig {
        &mut self.config
    }

    fn saved(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "config": self.config.saved(), "e1000": self.state.lock().unwrap().saved() }))
    }

    fn restore(&mut self, saved: &serde_json::Value) -> Result<()> {
        self.config.restore(&saved["config"])?;
        self.state.lock().unwrap().restore(&saved["e1000"])
    }

    fn bar_read(&mut self, offset: u64, data: &mut [u8]) {
        self.reg_read(offset as u32, data);
    }

    fn bar_write(&mut self, offset: u64, data: &[u8]) {
        self.reg_write(offset as u32, data);
    }

    /// The I/O BAR is a two-register window onto the same registers: an
    /// address at offset 0 and the data at offset 4. Drivers use it to reset
    /// this family of cards.
    fn io_read(&mut self, offset: u16, data: &mut [u8]) {
        match offset & !3 {
            0 => {
                let addr = self.state.lock().unwrap().io_addr.to_le_bytes();
                for (i, b) in data.iter_mut().enumerate() {
                    *b = addr.get((offset as usize & 3) + i).copied().unwrap_or(0);
                }
            }
            _ => {
                let reg = self.state.lock().unwrap().io_addr;
                self.reg_read(reg, data);
            }
        }
    }

    fn io_write(&mut self, offset: u16, data: &[u8]) {
        let Ok(bytes) = <[u8; 4]>::try_from(data) else { return };
        match offset {
            0 => self.state.lock().unwrap().io_addr = u32::from_le_bytes(bytes),
            4 => {
                let reg = self.state.lock().unwrap().io_addr;
                self.reg_write(reg, data);
            }
            _ => {}
        }
    }
}

/// An e1000 card and the threads that serve it.
pub struct E1000 {
    pub state: Arc<Mutex<E1000State>>,
    irqfd: EventFd,
    kick: EventFd,
    /// How many more times to say on the network where the machine is.
    presence: Arc<std::sync::atomic::AtomicU32>,
}

impl E1000 {
    pub fn new(mac: [u8; 6]) -> Result<Self> {
        let irqfd = EventFd::new(0).context("e1000 irqfd")?;
        let kick = EventFd::new(libc::EFD_NONBLOCK).context("e1000 kick")?;
        let state = E1000State::new(mac, irqfd.try_clone()?);
        Ok(Self { state: Arc::new(Mutex::new(state)), irqfd, kick, presence: Default::default() })
    }

    pub fn pci_device(&self) -> Result<E1000PciDevice> {
        let mut config = PciConfig::new(PCI_VENDOR, PCI_DEVICE, 0x03, (0x02, 0x00, 0x00));
        config.set_subsystem(PCI_VENDOR, PCI_SUBSYSTEM);
        config.set_interrupt_pin_a();
        config.set_memory_bar0(BAR_SIZE);
        config.set_io_bar1(IO_BAR_PORTS);
        Ok(E1000PciDevice { config, state: self.state.clone(), kick: self.kick.try_clone()? })
    }

    /// A restored machine goes on: what the guest rang for and the
    /// interrupt on its way when it was saved did not travel with it.
    pub fn go_on(&self) {
        let _ = self.kick.write(1);
        self.state.lock().unwrap().raise_irq_if_pending();
    }

    /// The machine has arrived on this node: say so on the card's
    /// network, as a virtio card does, so the bridges learn the way.
    pub fn tell_presence(&self) {
        self.presence.store(4, std::sync::atomic::Ordering::Release);
        let _ = self.kick.write(1);
    }

    /// Wire the level-triggered interrupt and start moving frames between
    /// the guest and `tap_name`.
    pub fn start(&self, vm_fd: &VmFd, gsi: u32, tap_name: &str, mem: Arc<GuestMemory>) -> Result<()> {
        let resample = EventFd::new(0).context("e1000 resample eventfd")?;
        vm_fd
            .register_irqfd_with_resample(&self.irqfd, &resample, gsi)
            .map_err(|e| anyhow::anyhow!("KVM_IRQFD (resample) gsi {gsi}: {e}"))?;
        let state = self.state.clone();
        thread::Builder::new()
            .name("e1000-intx".into())
            .spawn(move || {
                // One read per guest EOI: raise the line again while causes
                // the guest has not acknowledged remain.
                while resample.read().is_ok() {
                    state.lock().unwrap().raise_irq_if_pending();
                }
            })
            .context("spawning e1000 interrupt thread")?;

        let tap = Tap::new(tap_name)?;
        tap.up()?;
        info!("e1000: running on TAP '{}'", tap.name());
        let state = self.state.clone();
        let kick = self.kick.try_clone()?;
        let presence = Arc::clone(&self.presence);
        thread::Builder::new()
            .name("e1000".into())
            .spawn(move || worker(state, kick, tap, mem, presence))
            .context("spawning e1000 worker")?;
        Ok(())
    }
}

fn worker(state: Arc<Mutex<E1000State>>, kick: EventFd, mut tap: Tap, mem: Arc<GuestMemory>, presence: Arc<std::sync::atomic::AtomicU32>) {
    use std::sync::atomic::Ordering;
    let mut buf = vec![0u8; 0x1_0000];
    // Frames are moved with the gate held: a save never finds the rings
    // half written, and while the machine is being saved none is moved.
    let gate = crate::snapshot::gate();
    loop {
        let working = gate.lock().unwrap();
        if crate::snapshot::frozen() {
            drop(working);
            thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        let telling = presence.load(Ordering::Acquire);
        if telling > 0 {
            presence.store(telling - 1, Ordering::Release);
            let mac = state.lock().unwrap().mac;
            if let Err(e) = tap.send(&crate::virtio::net::presence_frame(mac)) {
                debug!("e1000: tap send: {e}");
            }
        }
        let frames = state.lock().unwrap().transmit(&mem);
        for f in &frames {
            if let Err(e) = tap.send(f) {
                debug!("e1000: tap send: {e}");
            }
        }
        // Take frames off the tap only while the guest has buffers for them.
        let mut can_receive = state.lock().unwrap().can_receive();
        while can_receive {
            match tap.recv(&mut buf) {
                Some(n) => {
                    let mut st = state.lock().unwrap();
                    st.receive(&mem, &buf[..n]);
                    can_receive = st.can_receive();
                }
                None => break,
            }
        }
        // Sleep until the guest rings (new transmit work or receive buffers)
        // or, if it has buffers, until the tap has a frame.
        let mut fds = [
            libc::pollfd { fd: kick.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: tap.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        drop(working);
        let watched = if can_receive { 2 } else { 1 };
        // Said a few times, a tenth of a second apart, in case one is lost.
        let wait = if presence.load(Ordering::Acquire) > 0 { 100 } else { -1 };
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), watched, wait) };
        if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            warn!("e1000: poll failed, stopping");
            return;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            let _ = kick.read();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0x02, 0xca, 0x11, 0x22, 0x33, 0x44];
    const RX_RING: u64 = 0x1_0000;
    const TX_RING: u64 = 0x1_1000;
    const RX_BUFS: u64 = 0x2_0000;
    const TX_BUFS: u64 = 0x4_0000;
    const RING: u32 = 8;

    struct Rig {
        mem: GuestMemory,
        st: E1000State,
        irq: EventFd,
    }

    impl Rig {
        fn new() -> Self {
            let irq = EventFd::new(libc::EFD_NONBLOCK).unwrap();
            let st = E1000State::new(MAC, irq.try_clone().unwrap());
            Self { mem: GuestMemory::alloc(16, false).unwrap(), st, irq }
        }

        fn irq_fired(&self) -> bool {
            self.irq.read().is_ok()
        }

        /// Receive ring of 8 descriptors with 2 KiB buffers, 7 handed to the card.
        fn with_rx(mut self) -> Self {
            for i in 0..RING as u64 {
                self.mem.write_slice(&(RX_BUFS + i * 0x800).to_le_bytes(), RX_RING + i * DESC).unwrap();
            }
            self.st.write(RDBAL, RX_RING as u32);
            self.st.write(RDLEN, RING * DESC as u32);
            self.st.write(RDH, 0);
            self.st.write(RDT, RING - 1);
            self.st.write(RCTL, RCTL_EN | RCTL_BAM | RCTL_SECRC);
            self
        }

        fn with_tx(mut self) -> Self {
            self.st.write(TDBAL, TX_RING as u32);
            self.st.write(TDLEN, RING * DESC as u32);
            self.st.write(TCTL, TCTL_EN);
            self
        }

        /// Append a raw descriptor at the transmit tail.
        fn push_tx(&mut self, raw: [u8; 16]) {
            let tail = self.st.read(TDT);
            self.mem.write_slice(&raw, TX_RING + tail as u64 * DESC).unwrap();
            self.st.write(TDT, (tail + 1) % RING);
        }

        fn legacy(addr: u64, len: usize, cmd: u32) -> [u8; 16] {
            let mut d = [0u8; 16];
            d[0..8].copy_from_slice(&addr.to_le_bytes());
            d[8..12].copy_from_slice(&(len as u32 | cmd).to_le_bytes());
            d
        }

        fn data(addr: u64, len: usize, cmd: u32, popts: u8) -> [u8; 16] {
            let mut d = Self::legacy(addr, len, cmd | TXD_DEXT | 1 << 20);
            d[13] = popts;
            d
        }

        fn rx_desc(&self, i: u64) -> (usize, u8) {
            let raw = self.mem.read_slice(RX_RING + i * DESC, 16).unwrap();
            (u16::from_le_bytes([raw[8], raw[9]]) as usize, raw[12])
        }
    }

    fn frame(dst: [u8; 6], len: usize) -> Vec<u8> {
        let mut f = dst.to_vec();
        f.extend_from_slice(&[0x02, 0, 0, 0, 0, 9]);
        f.extend_from_slice(&[0x08, 0x00]);
        f.extend((0..len - 14).map(|i| i as u8));
        f
    }

    /// Ethernet + IPv4 + TCP headers (54 bytes) with the pseudo-header sum
    /// in the TCP checksum field, as a driver prepares them for the card.
    fn tcp_packet(payload: &[u8], include_length: bool) -> Vec<u8> {
        let mut p = frame([0x02, 0, 0, 0, 0, 1], 14);
        let tcp_len = 20 + payload.len();
        let mut ip = vec![0x45, 0, 0, 0, 0x12, 0x34, 0x40, 0, 64, 6, 0, 0, 10, 0, 0, 1, 10, 0, 0, 2];
        if include_length {
            ip[2..4].copy_from_slice(&((20 + tcp_len) as u16).to_be_bytes());
        }
        let mut tcp = vec![0x30, 0x39, 0, 80, 0, 0, 0x10, 0, 0, 0, 0, 0, 0x50, 0x18, 0xFF, 0xFF, 0, 0, 0, 0];
        let mut pseudo = ip[12..20].to_vec();
        pseudo.extend_from_slice(&[0, 6]);
        if include_length {
            pseudo.extend_from_slice(&(tcp_len as u16).to_be_bytes());
        }
        tcp[16..18].copy_from_slice(&(ones_sum(&pseudo) as u16).to_be_bytes());
        p.extend(ip);
        p.extend(tcp);
        p.extend_from_slice(payload);
        p
    }

    fn ip_checksum_ok(f: &[u8]) -> bool {
        ones_sum(&f[14..34]) == 0xFFFF
    }

    fn tcp_checksum_ok(f: &[u8]) -> bool {
        let mut pseudo = f[26..34].to_vec();
        pseudo.extend_from_slice(&[0, 6]);
        pseudo.extend_from_slice(&((f.len() - 34) as u16).to_be_bytes());
        // An odd-length segment is padded for the sum, so add it separately.
        let mut sum = ones_sum(&pseudo) + ones_sum(&f[34..]);
        sum = (sum & 0xFFFF) + (sum >> 16);
        sum == 0xFFFF
    }

    #[test]
    fn link_is_reported_up_at_a_gigabit() {
        let mut r = Rig::new();
        assert_eq!(r.st.read(STATUS) & 0x83, 0x83);
    }

    #[test]
    fn eeprom_words_can_be_read_through_eerd() {
        let mut r = Rig::new();
        let mut words = [0u16; 64];
        for (i, w) in words.iter_mut().enumerate() {
            r.st.write(EERD, (i as u32) << 8 | 1);
            let v = r.st.read(EERD);
            assert_ne!(v & 0x10, 0, "done");
            *w = (v >> 16) as u16;
        }
        assert_eq!(words[0].to_le_bytes(), [MAC[0], MAC[1]]);
        assert_eq!(words[2].to_le_bytes(), [MAC[4], MAC[5]]);
        assert_eq!(words.iter().fold(0u16, |a, w| a.wrapping_add(*w)), 0xBABA);
    }

    #[test]
    fn eeprom_words_can_be_read_by_bit_banging() {
        // The sequence the Linux e1000 driver uses for this chip.
        fn read_word(st: &mut E1000State, addr: u32) -> u16 {
            let mut eecd = EECD_CS;
            st.write(EECD, eecd);
            let command = 0b110 << 6 | addr; // start, opcode "read", 6-bit address
            for bit in (0..9).rev() {
                eecd = EECD_CS | if command >> bit & 1 != 0 { EECD_DI } else { 0 };
                st.write(EECD, eecd);
                st.write(EECD, eecd | EECD_SK);
                st.write(EECD, eecd);
            }
            let mut word = 0u16;
            for _ in 0..16 {
                st.write(EECD, EECD_CS | EECD_SK);
                word = word << 1 | (st.read(EECD) & EECD_DO != 0) as u16;
                st.write(EECD, EECD_CS);
            }
            st.write(EECD, 0);
            word
        }
        let mut r = Rig::new();
        let words: Vec<u16> = (0..64).map(|a| read_word(&mut r.st, a)).collect();
        assert_eq!(words, r.st.eeprom);
        assert_ne!(r.st.read(EECD) & EECD_PRES, 0);
    }

    #[test]
    fn the_phy_answers_at_address_one_only() {
        let mut r = Rig::new();
        r.st.write(MDIC, 2 << 26 | PHY_ADDR << 21 | 2 << 16); // read PHY id 1
        let v = r.st.read(MDIC);
        assert_eq!((v & 1 << 28 != 0, v & 0xFFFF), (true, 0x0141));
        r.st.write(MDIC, 2 << 26 | PHY_ADDR << 21 | 1 << 16); // status
        assert_eq!(r.st.read(MDIC) & 0x24, 0x24, "link up, autonegotiation complete");
        r.st.write(MDIC, 2 << 26 | 5 << 21 | 2 << 16);
        assert_ne!(r.st.read(MDIC) & 1 << 30, 0, "error for an absent PHY");
    }

    #[test]
    fn the_link_comes_up_once_however_often_ctrl_is_rewritten() {
        let mut r = Rig::new();
        r.st.write(IMS, ICR_LSC);
        r.st.write(CTRL, CTRL_SLU);
        assert_eq!(r.st.read(ICR) & ICR_LSC, ICR_LSC, "the driver asked for the link");
        // What a driver does while handling that change.
        r.st.write(CTRL, CTRL_SLU | 1); // full duplex, link still asked for
        r.st.write(CTRL, CTRL_SLU | 1);
        assert_eq!(r.st.read(ICR) & ICR_LSC, 0, "no further change to report");
        // Dropping the link and asking again is a change.
        r.st.write(CTRL, 0);
        r.st.write(CTRL, CTRL_SLU);
        assert_eq!(r.st.read(ICR) & ICR_LSC, ICR_LSC);
    }

    #[test]
    fn restarting_autonegotiation_reports_a_link_change() {
        let mut r = Rig::new();
        r.st.write(IMS, ICR_LSC);
        r.st.write(MDIC, 1 << 26 | PHY_ADDR << 21 | 0x1340); // PHY control: restart
        assert!(r.irq_fired());
        assert_eq!(r.st.read(ICR) & ICR_LSC, ICR_LSC);
        r.st.write(MDIC, 2 << 26 | PHY_ADDR << 21);
        assert_eq!(r.st.read(MDIC) & 0x0200, 0, "restart bit cleared itself");
    }

    #[test]
    fn interrupt_follows_cause_and_mask_and_reading_icr_acknowledges() {
        let mut r = Rig::new();
        r.st.write(ICS, ICR_RXT0);
        assert!(!r.st.irq_pending() && !r.irq_fired(), "masked");
        r.st.write(IMS, ICR_RXT0);
        assert!(r.st.irq_pending() && r.irq_fired());
        assert_eq!(r.st.read(ICR), ICR_RXT0);
        assert!(!r.st.irq_pending());
        r.st.write(ICS, ICR_RXT0);
        r.st.write(IMC, ICR_RXT0);
        assert!(!r.st.irq_pending());
    }

    #[test]
    fn a_frame_for_us_lands_in_the_ring() {
        let mut r = Rig::new().with_rx();
        r.st.write(IMS, ICR_RXT0);
        let f = frame(MAC, 100);
        assert!(r.st.can_receive());
        assert!(r.st.receive(&r.mem, &f));
        assert_eq!(r.rx_desc(0), (100, RXD_DD | RXD_EOP | RXD_IXSM));
        assert_eq!(r.mem.read_slice(RX_BUFS, 100).unwrap(), f);
        assert_eq!(r.st.read(RDH), 1);
        assert!(r.irq_fired());
    }

    #[test]
    fn frames_are_filtered_by_destination() {
        let mut r = Rig::new().with_rx();
        assert!(!r.st.receive(&r.mem, &frame([0x02, 9, 9, 9, 9, 9], 100)), "someone else's");
        assert!(r.st.receive(&r.mem, &frame([0xFF; 6], 100)), "broadcast");
        assert!(r.st.receive(&r.mem, &frame([0x33, 0x33, 0, 0, 0, 1], 100)), "multicast");
        r.st.write(RCTL, RCTL_EN | RCTL_SECRC); // broadcast accept off
        assert!(!r.st.receive(&r.mem, &frame([0xFF; 6], 100)));
        r.st.write(RCTL, RCTL_EN | RCTL_SECRC | RCTL_UPE); // promiscuous
        assert!(r.st.receive(&r.mem, &frame([0x02, 9, 9, 9, 9, 9], 100)));
        assert_eq!(r.st.read(RDH), 3);
    }

    #[test]
    fn short_frames_are_padded_and_the_fcs_kept_unless_stripped() {
        let mut r = Rig::new().with_rx();
        assert!(r.st.receive(&r.mem, &frame(MAC, 42)));
        assert_eq!(r.rx_desc(0).0, 60);
        r.st.write(RCTL, RCTL_EN | RCTL_BAM); // do not strip the FCS
        assert!(r.st.receive(&r.mem, &frame(MAC, 42)));
        assert_eq!(r.rx_desc(1).0, 64);
    }

    #[test]
    fn a_frame_larger_than_a_buffer_spans_descriptors() {
        let mut r = Rig::new().with_rx();
        r.st.write(RCTL, RCTL_EN | RCTL_SECRC | 3 << 16); // 256-byte buffers
        let f = frame(MAC, 600);
        assert!(r.st.receive(&r.mem, &f));
        assert_eq!(r.rx_desc(0), (256, RXD_DD | RXD_IXSM));
        assert_eq!(r.rx_desc(1), (256, RXD_DD | RXD_IXSM));
        assert_eq!(r.rx_desc(2), (88, RXD_DD | RXD_IXSM | RXD_EOP));
        let mut got = r.mem.read_slice(RX_BUFS, 256).unwrap();
        got.extend(r.mem.read_slice(RX_BUFS + 0x800, 256).unwrap());
        got.extend(r.mem.read_slice(RX_BUFS + 0x1000, 88).unwrap());
        assert_eq!(got, f);
    }

    #[test]
    fn with_no_buffers_the_frame_is_refused_and_overrun_reported() {
        let mut r = Rig::new().with_rx();
        r.st.write(RDT, 0); // head == tail: nothing handed to the card
        assert!(!r.st.can_receive());
        assert!(!r.st.receive(&r.mem, &frame(MAC, 100)));
        assert_eq!(r.st.read(ICR) & ICR_RXO, ICR_RXO);
        assert_eq!(r.st.read(RDH), 0);
    }

    #[test]
    fn a_legacy_frame_goes_out_and_the_descriptor_is_marked_done() {
        let mut r = Rig::new().with_tx();
        r.st.write(IMS, ICR_TXDW);
        let f = frame([0xFF; 6], 80);
        r.mem.write_slice(&f, TX_BUFS).unwrap();
        r.push_tx(Rig::legacy(TX_BUFS, f.len(), TXD_EOP | TXD_RS));
        assert_eq!(r.st.transmit(&r.mem), vec![f]);
        assert_eq!(r.mem.read_slice(TX_RING + 12, 1).unwrap()[0] & 1, 1);
        assert_eq!(r.st.read(TDH), 1);
        assert!(r.irq_fired());
        assert_eq!(r.st.read(ICR), ICR_TXDW | ICR_TXQE);
    }

    #[test]
    fn a_frame_split_over_descriptors_is_reassembled() {
        let mut r = Rig::new().with_tx();
        let f = frame([0xFF; 6], 300);
        r.mem.write_slice(&f[..100], TX_BUFS).unwrap();
        r.mem.write_slice(&f[100..], TX_BUFS + 0x1000).unwrap();
        r.push_tx(Rig::legacy(TX_BUFS, 100, 0));
        r.push_tx(Rig::legacy(TX_BUFS + 0x1000, 200, TXD_EOP));
        assert_eq!(r.st.transmit(&r.mem), vec![f]);
    }

    #[test]
    fn nothing_is_sent_while_the_transmitter_is_off() {
        let mut r = Rig::new().with_tx();
        r.st.write(TCTL, 0);
        r.mem.write_slice(&frame([0xFF; 6], 80), TX_BUFS).unwrap();
        r.push_tx(Rig::legacy(TX_BUFS, 80, TXD_EOP));
        assert!(r.st.transmit(&r.mem).is_empty());
        assert_eq!(r.st.read(TDH), 0);
    }

    #[test]
    fn checksum_offload_completes_the_tcp_and_ip_sums() {
        let mut r = Rig::new().with_tx();
        let p = tcp_packet(&[7u8; 333], true);
        assert!(!tcp_checksum_ok(&p) && !ip_checksum_ok(&p));
        r.mem.write_slice(&p, TX_BUFS).unwrap();
        // Context: IP header at 14 (sum at 24, to 33), TCP at 34 (sum at 50).
        let mut ctx = [0u8; 16];
        ctx[0] = 14;
        ctx[1] = 24;
        ctx[2..4].copy_from_slice(&33u16.to_le_bytes());
        ctx[4] = 34;
        ctx[5] = 50;
        ctx[8..12].copy_from_slice(&(TXD_DEXT | 1 << 24 | 1 << 25).to_le_bytes());
        r.push_tx(ctx);
        r.push_tx(Rig::data(TX_BUFS, p.len(), TXD_EOP, TXD_POPTS_IXSM | TXD_POPTS_TXSM));
        let out = r.st.transmit(&r.mem);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), p.len());
        assert!(ip_checksum_ok(&out[0]) && tcp_checksum_ok(&out[0]));
    }

    #[test]
    fn a_large_send_is_cut_into_valid_segments() {
        let mut r = Rig::new().with_tx();
        let payload: Vec<u8> = (0..3001u32).map(|i| (i % 253) as u8).collect();
        let p = tcp_packet(&payload, false);
        r.mem.write_slice(&p, TX_BUFS).unwrap();
        let mut ctx = [0u8; 16];
        ctx[0] = 14;
        ctx[1] = 24;
        ctx[2..4].copy_from_slice(&33u16.to_le_bytes());
        ctx[4] = 34;
        ctx[5] = 50;
        ctx[8..12].copy_from_slice(&(payload.len() as u32 | TXD_DEXT | TXD_TSE | 1 << 24 | 1 << 25).to_le_bytes());
        ctx[13] = 54; // header length
        ctx[14..16].copy_from_slice(&1460u16.to_le_bytes());
        r.push_tx(ctx);
        // The send arrives in two buffers, as drivers hand over header and data.
        r.push_tx(Rig::data(TX_BUFS, 54, TXD_TSE, TXD_POPTS_IXSM | TXD_POPTS_TXSM));
        r.push_tx(Rig::data(TX_BUFS + 54, payload.len(), TXD_TSE | TXD_EOP, 0));
        let out = r.st.transmit(&r.mem);

        assert_eq!(out.iter().map(|f| f.len() - 54).collect::<Vec<_>>(), [1460, 1460, 81]);
        let mut joined = Vec::new();
        for (i, f) in out.iter().enumerate() {
            assert!(ip_checksum_ok(f), "IP checksum of segment {i}");
            assert!(tcp_checksum_ok(f), "TCP checksum of segment {i}");
            assert_eq!(be16(f, 16).unwrap() as usize, f.len() - 14, "IP total length");
            assert_eq!(be16(f, 18).unwrap(), 0x1234 + i as u16, "IP identification");
            let seq = u32::from_be_bytes(f[38..42].try_into().unwrap());
            assert_eq!(seq, 0x1000 + (i * 1460) as u32, "TCP sequence");
            // PSH only on the last segment; ACK on all.
            assert_eq!(f[47], if i == 2 { 0x18 } else { 0x10 });
            joined.extend_from_slice(&f[54..]);
        }
        assert_eq!(joined, payload);
    }

    #[test]
    fn a_vlan_tag_is_inserted_when_asked_for_and_enabled() {
        let mut r = Rig::new().with_tx();
        r.st.write(CTRL, CTRL_VME);
        let f = frame([0xFF; 6], 80);
        r.mem.write_slice(&f, TX_BUFS).unwrap();
        let mut d = Rig::legacy(TX_BUFS, f.len(), TXD_EOP | TXD_VLE);
        d[14..16].copy_from_slice(&42u16.to_le_bytes());
        r.push_tx(d);
        let out = r.st.transmit(&r.mem);
        assert_eq!(out[0].len(), 84);
        assert_eq!(&out[0][12..16], &[0x81, 0x00, 0x00, 42]);
        assert_eq!(&out[0][16..], &f[12..]);
    }

    #[test]
    fn hostile_descriptors_do_not_take_the_card_down() {
        let mut r = Rig::new().with_tx();
        // A buffer outside guest memory, then an absurd segmentation request.
        r.push_tx(Rig::legacy(0xFFFF_FFFF_0000, 100, TXD_EOP));
        let mut ctx = [0xFFu8; 16];
        ctx[8..12].copy_from_slice(&(TXD_DEXT | TXD_TSE | 1 << 24 | 1 << 25 | 0xF_FFFF).to_le_bytes());
        r.push_tx(ctx);
        r.mem.write_slice(&frame([0xFF; 6], 300), TX_BUFS).unwrap();
        r.push_tx(Rig::data(TX_BUFS, 300, TXD_TSE | TXD_EOP, 3));
        let out = r.st.transmit(&r.mem);
        assert!(out.iter().all(|f| f.len() <= 400));
        // A normal frame still goes through afterwards.
        let f = frame([0xFF; 6], 80);
        r.mem.write_slice(&f, TX_BUFS).unwrap();
        r.push_tx(Rig::legacy(TX_BUFS, 80, TXD_EOP));
        assert_eq!(r.st.transmit(&r.mem), vec![f]);
    }

    #[test]
    fn reset_restores_the_mac_and_clears_the_rings() {
        let mut r = Rig::new().with_rx().with_tx();
        r.st.write(RA, 0);
        r.st.write(CTRL, CTRL_RST);
        assert_eq!(r.st.read(RCTL), 0);
        assert_eq!(r.st.read(RA).to_le_bytes(), [MAC[0], MAC[1], MAC[2], MAC[3]]);
        assert_ne!(r.st.read(RA + 4) & 0x8000_0000, 0);
        assert_eq!(r.st.read(CTRL) & CTRL_RST, 0, "the reset bit clears itself");
    }

    #[test]
    fn the_io_window_reaches_the_same_registers() {
        let e = E1000::new(MAC).unwrap();
        let mut dev = e.pci_device().unwrap();
        dev.io_write(0, &STATUS.to_le_bytes());
        let mut v = [0u8; 4];
        dev.io_read(4, &mut v);
        assert_eq!(u32::from_le_bytes(v) & 0x83, 0x83);
        dev.io_write(0, &IMS.to_le_bytes());
        dev.io_write(4, &0x80u32.to_le_bytes());
        assert_eq!(e.state.lock().unwrap().read(IMS), 0x80);
    }

    #[test]
    fn the_pci_function_is_an_82540em_with_a_memory_and_an_io_bar() {
        let dev = E1000::new(MAC).unwrap().pci_device().unwrap();
        let mut id = [0u8; 4];
        dev.config().read(0, &mut id);
        assert_eq!(id, [0x86, 0x80, 0x0E, 0x10]);
        let mut bars = [0u8; 8];
        dev.config().read(0x10, &mut bars);
        assert_eq!(bars[0] & 0x7, 0, "32-bit memory BAR");
        assert_eq!(bars[4] & 0x1, 1, "I/O BAR");
    }

    #[test]
    fn a_saved_card_comes_back_as_it_was() {
        let mut r = Rig::new().with_rx();
        r.st.write(IMS, 0xFFFF);
        assert!(r.st.receive(&r.mem, &frame(MAC, 100)));
        r.st.pkt.data = vec![1, 2, 3];
        r.st.pkt.legacy_sum = Some((14, 30));
        r.st.ctx.mss = 1460;
        r.st.ctx.tse = true;
        let saved: serde_json::Value = serde_json::from_str(&r.st.saved().to_string()).unwrap();

        let irq = EventFd::new(libc::EFD_NONBLOCK).unwrap();
        let mut other = E1000State::new(MAC, irq.try_clone().unwrap());
        other.restore(&saved).unwrap();
        assert_eq!(other.saved(), saved);
        assert!(other.irq_pending());
        assert_eq!(other.rx_ring(), r.st.rx_ring());
        assert_eq!((other.pkt.data.clone(), other.pkt.legacy_sum, other.ctx.mss, other.ctx.tse), (vec![1, 2, 3], Some((14, 30)), 1460, true));
        // It goes on receiving into the same ring.
        assert!(other.receive(&r.mem, &frame(MAC, 100)));

        let mut damaged = saved.clone();
        damaged["regs"] = serde_json::json!("00");
        assert!(other.restore(&damaged).is_err());
    }
}
