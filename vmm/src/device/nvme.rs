//! NVMe controller.
//!
//! virtio-blk needs a driver the guest must already have. Linux does;
//! Windows and most VMs exported from other hypervisors do not, and a guest
//! that cannot read its boot disk does not get far enough to install one.
//! NVMe is the disk every current system can boot from out of the box:
//! Windows since 8.1 / Server 2012 R2, Linux, the BSDs and UEFI firmware.
//!
//! This is a deliberately small NVMe 1.3 controller: one namespace of 512-byte
//! blocks backed by a file, an admin queue, up to `MAX_IO_QUEUES` I/O queue
//! pairs, and a pin-based (INTx) interrupt. No MSI-X, no optional commands.
//!
//! Register and doorbell writes come from vCPU threads and only update
//! state; commands are executed by a worker thread woken through `kick`.

use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use kvm_ioctls::VmFd;
use tracing::{debug, info, warn};
use vmm_sys_util::eventfd::EventFd;

use super::pci::{PciConfig, PciDevice};
use crate::disk::{Backing, Spec};
use crate::kvm::memory::GuestMemory;

const PAGE: u64 = 4096;
const BLOCK: u64 = 512;
/// Largest transfer per command: 2^MDTS pages (128 KiB).
const MDTS: u8 = 5;
const MAX_TRANSFER: u64 = (1 << MDTS) * PAGE;
/// Entries per queue, as advertised in CAP.MQES.
const MAX_QUEUE_ENTRIES: u32 = 1024;
pub const MAX_IO_QUEUES: usize = 16;
/// Asynchronous event requests the guest may park with us (AERL is this - 1).
const MAX_AER: usize = 4;

const SQ_ENTRY: u64 = 64;
const CQ_ENTRY: u64 = 16;

// Controller registers.
const REG_CAP: u64 = 0x00;
const REG_VS: u64 = 0x08;
const REG_INTMS: u64 = 0x0C;
const REG_INTMC: u64 = 0x10;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1C;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ACQ: u64 = 0x30;
const REG_DOORBELLS: u64 = 0x1000;
pub const BAR_SIZE: u32 = 0x4000;

/// CAP: queue size, contiguous queues required, 15 s ready timeout, NVM
/// command set, 4 KiB pages only.
const CAP: u64 = (MAX_QUEUE_ENTRIES as u64 - 1) | 1 << 16 | 30 << 24 | 1 << 37;
const VERSION: u32 = 0x0001_0300; // NVMe 1.3

const CC_EN: u32 = 1;
const CSTS_RDY: u32 = 1;
const CSTS_SHUTDOWN_COMPLETE: u32 = 2 << 2;

// Status codes, as (type << 8 | code).
const SC_SUCCESS: u16 = 0x000;
const SC_INVALID_OPCODE: u16 = 0x001;
const SC_INVALID_FIELD: u16 = 0x002;
const SC_DATA_TRANSFER_ERROR: u16 = 0x004;
const SC_INVALID_NAMESPACE: u16 = 0x00B;
const SC_LBA_OUT_OF_RANGE: u16 = 0x080;
const SC_INVALID_QUEUE_ID: u16 = 0x101;
const SC_INVALID_QUEUE_SIZE: u16 = 0x102;
const SC_AER_LIMIT_EXCEEDED: u16 = 0x105;
const SC_INVALID_QUEUE_DELETION: u16 = 0x10C;
const SC_WRITE_FAULT: u16 = 0x280;
const SC_READ_ERROR: u16 = 0x281;
/// "Do not retry": set on every error we return, none of them is transient.
const SC_DNR: u16 = 1 << 14;

struct SubmissionQueue {
    base: u64,
    size: u32,
    head: u32,
    tail: u32,
    cqid: usize,
}

struct CompletionQueue {
    base: u64,
    size: u32,
    /// Next entry the guest will consume (its doorbell).
    head: u32,
    /// Next entry we will fill.
    tail: u32,
    phase: bool,
    interrupts: bool,
}

impl CompletionQueue {
    fn is_full(&self) -> bool {
        (self.tail + 1) % self.size == self.head
    }
}

/// A command as it sits in a submission queue.
struct Command {
    opcode: u8,
    cid: u16,
    nsid: u32,
    prp1: u64,
    prp2: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
}

impl Command {
    fn parse(raw: &[u8]) -> Self {
        let d = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        let q = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap());
        Self {
            opcode: raw[0],
            cid: u16::from_le_bytes([raw[2], raw[3]]),
            nsid: d(4),
            prp1: q(24),
            prp2: q(32),
            cdw10: d(40),
            cdw11: d(44),
            cdw12: d(48),
        }
    }
}

/// What a command produced: `None` means it stays outstanding (an
/// asynchronous event request), otherwise the result dword and status.
type Outcome = Option<(u32, u16)>;

pub struct NvmeState {
    file: Backing,
    blocks: u64,
    read_only: bool,
    serial: String,
    irqfd: EventFd,

    cc: u32,
    csts: u32,
    intms: u32,
    aqa: u32,
    asq: u64,
    acq: u64,
    sq: Vec<Option<SubmissionQueue>>,
    cq: Vec<Option<CompletionQueue>>,
    parked_aers: usize,
}

impl NvmeState {
    pub fn new(file: Backing, read_only: bool, serial: &str, irqfd: EventFd) -> Self {
        Self {
            blocks: file.bytes / BLOCK,
            file,
            read_only,
            serial: serial.to_string(),
            irqfd,
            cc: 0,
            csts: 0,
            intms: 0,
            aqa: 0,
            asq: 0,
            acq: 0,
            sq: (0..=MAX_IO_QUEUES).map(|_| None).collect(),
            cq: (0..=MAX_IO_QUEUES).map(|_| None).collect(),
            parked_aers: 0,
        }
    }

    fn enabled(&self) -> bool {
        self.csts & CSTS_RDY != 0
    }

    // ---- registers --------------------------------------------------------

    fn reg_read32(&self, offset: u64) -> u32 {
        match offset {
            REG_CAP => CAP as u32,
            0x04 => (CAP >> 32) as u32,
            REG_VS => VERSION,
            REG_INTMS | REG_INTMC => self.intms,
            REG_CC => self.cc,
            REG_CSTS => self.csts,
            REG_AQA => self.aqa,
            REG_ASQ => self.asq as u32,
            0x2C => (self.asq >> 32) as u32,
            REG_ACQ => self.acq as u32,
            0x34 => (self.acq >> 32) as u32,
            _ => 0,
        }
    }

    /// Returns true if the worker has something to look at.
    fn reg_write32(&mut self, offset: u64, val: u32) -> bool {
        match offset {
            REG_INTMS => {
                tracing::trace!("nvme: INTMS <- {val:#x}");
                self.intms |= val;
            }
            REG_INTMC => {
                tracing::trace!("nvme: INTMC <- {val:#x}");
                self.intms &= !val;
                self.raise_irq_if_pending();
            }
            REG_CC => self.write_cc(val),
            REG_AQA => self.aqa = val,
            REG_ASQ => self.asq = (self.asq & !0xFFFF_FFFF) | (val & !0xFFF) as u64,
            0x2C => self.asq = (self.asq & 0xFFFF_FFFF) | (val as u64) << 32,
            REG_ACQ => self.acq = (self.acq & !0xFFFF_FFFF) | (val & !0xFFF) as u64,
            0x34 => self.acq = (self.acq & 0xFFFF_FFFF) | (val as u64) << 32,
            o if o >= REG_DOORBELLS => return self.write_doorbell(((o - REG_DOORBELLS) / 4) as usize, val),
            _ => {}
        }
        false
    }

    fn write_cc(&mut self, val: u32) {
        debug!("nvme: CC <- {val:#x}");
        let was_enabled = self.cc & CC_EN != 0;
        self.cc = val;
        match (was_enabled, val & CC_EN != 0) {
            (false, true) => self.enable(),
            (true, false) => self.reset(),
            _ => {}
        }
        // Shutdown notification: there is nothing to quiesce beyond the file.
        if (val >> 14) & 3 != 0 {
            let _ = self.file.flush();
            self.csts |= CSTS_SHUTDOWN_COMPLETE;
        } else {
            self.csts &= !(3 << 2);
        }
    }

    fn enable(&mut self) {
        let sq_size = (self.aqa & 0xFFF) + 1;
        let cq_size = ((self.aqa >> 16) & 0xFFF) + 1;
        self.sq[0] = Some(SubmissionQueue { base: self.asq, size: sq_size, head: 0, tail: 0, cqid: 0 });
        self.cq[0] = Some(CompletionQueue { base: self.acq, size: cq_size, head: 0, tail: 0, phase: true, interrupts: true });
        self.csts |= CSTS_RDY;
        debug!("nvme: enabled, admin queues {sq_size}/{cq_size} entries");
    }

    fn reset(&mut self) {
        self.sq.iter_mut().for_each(|q| *q = None);
        self.cq.iter_mut().for_each(|q| *q = None);
        self.parked_aers = 0;
        self.intms = 0;
        self.csts = 0;
        debug!("nvme: controller reset");
    }

    /// The controller as the guest left it, for saving a machine: its
    /// registers and where each queue is and how far along. Taken with
    /// the worker held, so no command is half done.
    pub fn saved(&self) -> serde_json::Value {
        use serde_json::json;
        let sq: Vec<_> = self.sq.iter().map(|q| q.as_ref().map(|q| json!([q.base, q.size, q.head, q.tail, q.cqid]))).collect();
        let cq: Vec<_> = self.cq.iter().map(|q| q.as_ref().map(|q| json!([q.base, q.size, q.head, q.tail, q.phase, q.interrupts]))).collect();
        json!({
            "cc": self.cc, "csts": self.csts, "intms": self.intms, "aqa": self.aqa, "asq": self.asq, "acq": self.acq,
            "sq": sq, "cq": cq, "parked_aers": self.parked_aers, "blocks": self.blocks,
        })
    }

    pub fn restore(&mut self, saved: &serde_json::Value) -> Result<()> {
        let n = |v: &serde_json::Value, what: &str| v.as_u64().ok_or_else(|| anyhow::anyhow!("the saved NVMe disk lacks {what}"));
        anyhow::ensure!(n(&saved["blocks"], "its size")? == self.blocks, "the saved NVMe disk had {} blocks and this one has {}", saved["blocks"], self.blocks);
        let queues = |key: &str| saved[key].as_array().filter(|q| q.len() == MAX_IO_QUEUES + 1).ok_or_else(|| anyhow::anyhow!("the saved NVMe disk's queues are missing"));
        let mut sq = Vec::new();
        for q in queues("sq")? {
            sq.push(match q.as_array() {
                None => None,
                Some(q) if q.len() == 5 => {
                    let (base, size, head, tail, cqid) = (n(&q[0], "a queue")?, n(&q[1], "a queue")? as u32, n(&q[2], "a queue")? as u32, n(&q[3], "a queue")? as u32, n(&q[4], "a queue")? as usize);
                    anyhow::ensure!(size >= 2 && head < size && tail < size && cqid <= MAX_IO_QUEUES, "a saved NVMe submission queue is damaged");
                    Some(SubmissionQueue { base, size, head, tail, cqid })
                }
                Some(_) => anyhow::bail!("a saved NVMe submission queue is damaged"),
            });
        }
        let mut cq = Vec::new();
        for q in queues("cq")? {
            cq.push(match q.as_array() {
                None => None,
                Some(q) if q.len() == 6 => {
                    let (base, size, head, tail) = (n(&q[0], "a queue")?, n(&q[1], "a queue")? as u32, n(&q[2], "a queue")? as u32, n(&q[3], "a queue")? as u32);
                    anyhow::ensure!(size >= 2 && head < size && tail < size, "a saved NVMe completion queue is damaged");
                    Some(CompletionQueue { base, size, head, tail, phase: q[4].as_bool().unwrap_or(true), interrupts: q[5].as_bool().unwrap_or(true) })
                }
                Some(_) => anyhow::bail!("a saved NVMe completion queue is damaged"),
            });
        }
        self.cc = n(&saved["cc"], "its registers")? as u32;
        self.csts = n(&saved["csts"], "its registers")? as u32;
        self.intms = n(&saved["intms"], "its registers")? as u32;
        self.aqa = n(&saved["aqa"], "its registers")? as u32;
        self.asq = n(&saved["asq"], "its registers")?;
        self.acq = n(&saved["acq"], "its registers")?;
        self.parked_aers = saved["parked_aers"].as_u64().unwrap_or(0) as usize;
        (self.sq, self.cq) = (sq, cq);
        Ok(())
    }

    /// Doorbell `index` 2y is the tail of submission queue y, 2y+1 the head
    /// of completion queue y.
    fn write_doorbell(&mut self, index: usize, val: u32) -> bool {
        let qid = index / 2;
        if index % 2 == 0 {
            match self.sq.get_mut(qid).and_then(Option::as_mut) {
                Some(q) if val < q.size => q.tail = val,
                _ => warn!("nvme: bad submission doorbell {qid} <- {val}"),
            }
        } else {
            match self.cq.get_mut(qid).and_then(Option::as_mut) {
                Some(q) if val < q.size => q.head = val,
                _ => warn!("nvme: bad completion doorbell {qid} <- {val}"),
            }
        }
        // Either new commands arrived or room opened up for completions.
        true
    }

    // ---- interrupt --------------------------------------------------------

    /// With a pin-based interrupt every completion queue shares the line and
    /// only bit 0 of the mask applies.
    pub fn irq_pending(&self) -> bool {
        self.intms & 1 == 0 && self.cq.iter().flatten().any(|q| q.interrupts && q.head != q.tail)
    }

    fn raise_irq_if_pending(&self) {
        if self.irq_pending() {
            tracing::trace!("nvme: interrupt raised");
            let _ = self.irqfd.write(1);
        }
    }

    // ---- command processing -----------------------------------------------

    /// Execute everything the submission queues hold that has room for its
    /// completion. Called by the worker; returns whether anything was done.
    pub fn process(&mut self, mem: &GuestMemory) -> bool {
        if !self.enabled() {
            return false;
        }
        let mut progressed = false;
        for qid in 0..self.sq.len() {
            loop {
                let Some(sq) = self.sq[qid].as_ref() else { break };
                if sq.head == sq.tail {
                    break;
                }
                // A full completion queue holds the command back: it is taken
                // once the guest has consumed an entry and rung the doorbell.
                let cqid = sq.cqid;
                if self.cq[cqid].as_ref().map_or(true, CompletionQueue::is_full) {
                    break;
                }
                let at = sq.base + sq.head as u64 * SQ_ENTRY;
                let raw = match mem.read_slice(at, SQ_ENTRY as usize) {
                    Ok(raw) => raw,
                    Err(e) => {
                        warn!("nvme: submission queue {qid} is not in guest memory: {e}");
                        self.csts |= 1 << 1; // controller fatal status
                        return progressed;
                    }
                };
                let cmd = Command::parse(&raw);
                let sq = self.sq[qid].as_mut().unwrap();
                sq.head = (sq.head + 1) % sq.size;
                let sq_head = sq.head;

                let outcome = if qid == 0 { self.admin(&cmd, mem) } else { self.io(&cmd, mem) };
                progressed = true;
                if let Some((result, status)) = outcome {
                    self.complete(mem, cqid, qid, sq_head, cmd.cid, result, status);
                }
            }
        }
        if progressed {
            self.raise_irq_if_pending();
        }
        progressed
    }

    #[allow(clippy::too_many_arguments)]
    fn complete(&mut self, mem: &GuestMemory, cqid: usize, sqid: usize, sq_head: u32, cid: u16, result: u32, status: u16) {
        let Some(cq) = self.cq[cqid].as_mut() else { return };
        let status = if status == SC_SUCCESS { 0 } else { status | SC_DNR };
        let mut entry = [0u8; CQ_ENTRY as usize];
        entry[0..4].copy_from_slice(&result.to_le_bytes());
        entry[8..10].copy_from_slice(&(sq_head as u16).to_le_bytes());
        entry[10..12].copy_from_slice(&(sqid as u16).to_le_bytes());
        entry[12..14].copy_from_slice(&cid.to_le_bytes());
        entry[14..16].copy_from_slice(&(status << 1 | cq.phase as u16).to_le_bytes());
        if let Err(e) = mem.write_slice(&entry, cq.base + cq.tail as u64 * CQ_ENTRY) {
            warn!("nvme: completion queue {cqid} is not in guest memory: {e}");
            return;
        }
        cq.tail += 1;
        if cq.tail == cq.size {
            cq.tail = 0;
            cq.phase = !cq.phase;
        }
    }

    fn admin(&mut self, cmd: &Command, mem: &GuestMemory) -> Outcome {
        debug!("nvme: admin opcode {:#04x} nsid={} cdw10={:#x} cdw11={:#x}", cmd.opcode, cmd.nsid, cmd.cdw10, cmd.cdw11);
        let status = match cmd.opcode {
            0x00 => self.delete_sq(cmd),
            0x01 => self.create_sq(cmd),
            0x02 => self.get_log_page(cmd, mem),
            0x04 => self.delete_cq(cmd),
            0x05 => self.create_cq(cmd),
            0x06 => self.identify(cmd, mem),
            // Abort: bit 0 of the result set means "not aborted", which is
            // always true here because commands complete before the next one
            // is read.
            0x08 => return Some((1, SC_SUCCESS)),
            0x09 | 0x0A => return Some(self.features(cmd)),
            0x0C => {
                if self.parked_aers >= MAX_AER {
                    SC_AER_LIMIT_EXCEEDED
                } else {
                    // Held until there is an event to report; there never is.
                    self.parked_aers += 1;
                    return None;
                }
            }
            op => {
                debug!("nvme: unsupported admin opcode {op:#x}");
                SC_INVALID_OPCODE
            }
        };
        Some((0, status))
    }

    fn create_cq(&mut self, cmd: &Command) -> u16 {
        let qid = (cmd.cdw10 & 0xFFFF) as usize;
        let size = (cmd.cdw10 >> 16) + 1;
        if qid == 0 || qid > MAX_IO_QUEUES || self.cq[qid].is_some() {
            return SC_INVALID_QUEUE_ID;
        }
        if !(2..=MAX_QUEUE_ENTRIES).contains(&size) {
            return SC_INVALID_QUEUE_SIZE;
        }
        // Queues must be physically contiguous (CAP.CQR) and page aligned.
        if cmd.cdw11 & 1 == 0 || cmd.prp1 & (PAGE - 1) != 0 {
            return SC_INVALID_FIELD;
        }
        self.cq[qid] = Some(CompletionQueue {
            base: cmd.prp1,
            size,
            head: 0,
            tail: 0,
            phase: true,
            interrupts: cmd.cdw11 & 2 != 0,
        });
        SC_SUCCESS
    }

    fn create_sq(&mut self, cmd: &Command) -> u16 {
        let qid = (cmd.cdw10 & 0xFFFF) as usize;
        let size = (cmd.cdw10 >> 16) + 1;
        let cqid = (cmd.cdw11 >> 16) as usize;
        if qid == 0 || qid > MAX_IO_QUEUES || self.sq[qid].is_some() {
            return SC_INVALID_QUEUE_ID;
        }
        if cqid == 0 || self.cq.get(cqid).map_or(true, Option::is_none) {
            return SC_INVALID_QUEUE_ID;
        }
        if !(2..=MAX_QUEUE_ENTRIES).contains(&size) {
            return SC_INVALID_QUEUE_SIZE;
        }
        if cmd.cdw11 & 1 == 0 || cmd.prp1 & (PAGE - 1) != 0 {
            return SC_INVALID_FIELD;
        }
        self.sq[qid] = Some(SubmissionQueue { base: cmd.prp1, size, head: 0, tail: 0, cqid });
        SC_SUCCESS
    }

    fn delete_sq(&mut self, cmd: &Command) -> u16 {
        let qid = (cmd.cdw10 & 0xFFFF) as usize;
        if qid == 0 || self.sq.get(qid).map_or(true, Option::is_none) {
            return SC_INVALID_QUEUE_ID;
        }
        self.sq[qid] = None;
        SC_SUCCESS
    }

    fn delete_cq(&mut self, cmd: &Command) -> u16 {
        let qid = (cmd.cdw10 & 0xFFFF) as usize;
        if qid == 0 || self.cq.get(qid).map_or(true, Option::is_none) {
            return SC_INVALID_QUEUE_ID;
        }
        if self.sq.iter().flatten().any(|s| s.cqid == qid) {
            return SC_INVALID_QUEUE_DELETION;
        }
        self.cq[qid] = None;
        SC_SUCCESS
    }

    /// Set Features (0x09) and Get Features (0x0A). Only the number of
    /// queues carries information; the rest are accepted so that guests
    /// which configure them unconditionally carry on.
    fn features(&self, cmd: &Command) -> (u32, u16) {
        let queues = (MAX_IO_QUEUES as u32 - 1) | (MAX_IO_QUEUES as u32 - 1) << 16;
        match cmd.cdw10 & 0xFF {
            0x07 => (queues, SC_SUCCESS),
            0x06 if cmd.opcode == 0x0A => (1, SC_SUCCESS), // volatile write cache: on
            _ => (0, SC_SUCCESS),
        }
    }

    fn identify(&mut self, cmd: &Command, mem: &GuestMemory) -> u16 {
        let mut page = vec![0u8; PAGE as usize];
        match cmd.cdw10 & 0xFF {
            0x00 => {
                if cmd.nsid == 1 {
                    self.identify_namespace(&mut page);
                } // any other namespace is inactive: all zeroes
            }
            0x01 => self.identify_controller(&mut page),
            0x02 => {
                // Active namespaces with an id greater than the one given.
                if cmd.nsid < 1 {
                    page[0..4].copy_from_slice(&1u32.to_le_bytes());
                }
            }
            0x03 => {
                if cmd.nsid != 1 {
                    return SC_INVALID_NAMESPACE;
                }
                // One descriptor: type 3 (UUID), 16 bytes.
                page[0] = 3;
                page[1] = 16;
                page[4..20].copy_from_slice(&self.namespace_uuid());
            }
            _ => return SC_INVALID_FIELD,
        }
        match write_prp(mem, cmd.prp1, cmd.prp2, &page) {
            Ok(()) => SC_SUCCESS,
            Err(_) => SC_DATA_TRANSFER_ERROR,
        }
    }

    fn namespace_uuid(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for (i, half) in out.chunks_mut(8).enumerate() {
            for b in self.serial.bytes().chain([i as u8]) {
                h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
            }
            half.copy_from_slice(&h.to_be_bytes());
        }
        out[6] = (out[6] & 0x0F) | 0x50;
        out[8] = (out[8] & 0x3F) | 0x80;
        out
    }

    fn identify_controller(&self, p: &mut [u8]) {
        fn text(dst: &mut [u8], s: &str) {
            dst.fill(b' ');
            let n = s.len().min(dst.len());
            dst[..n].copy_from_slice(&s.as_bytes()[..n]);
        }
        p[0..2].copy_from_slice(&PCI_VENDOR.to_le_bytes());
        p[2..4].copy_from_slice(&PCI_VENDOR.to_le_bytes());
        text(&mut p[4..24], &self.serial);
        text(&mut p[24..64], "Caiman NVMe Disk");
        text(&mut p[64..72], env!("CARGO_PKG_VERSION"));
        p[77] = MDTS;
        p[80..84].copy_from_slice(&VERSION.to_le_bytes());
        p[258] = 3; // abort command limit, 0-based
        p[259] = MAX_AER as u8 - 1;
        p[260] = 0x03; // one firmware slot, read-only
        p[512] = 0x66; // submission queue entry: 64 bytes, min and max
        p[513] = 0x44; // completion queue entry: 16 bytes
        p[516..520].copy_from_slice(&1u32.to_le_bytes()); // one namespace
        p[525] = 1; // volatile write cache present: guests send Flush
        let nqn = format!("nqn.2026-12.digital.capablanca:caiman:{}", self.serial);
        let n = nqn.len().min(255);
        p[768..768 + n].copy_from_slice(&nqn.as_bytes()[..n]);
    }

    fn identify_namespace(&self, p: &mut [u8]) {
        for at in [0, 8, 16] {
            // size, capacity, utilization: all the whole disk
            p[at..at + 8].copy_from_slice(&self.blocks.to_le_bytes());
        }
        // One LBA format, in use: no metadata, 2^9-byte blocks.
        p[128..132].copy_from_slice(&(9u32 << 16).to_le_bytes());
        if self.read_only {
            p[99] = 1; // namespace attributes: write protected
        }
    }

    fn get_log_page(&mut self, cmd: &Command, mem: &GuestMemory) -> u16 {
        // Length in dwords, 0-based: low half in CDW10, high half in CDW11.
        let dwords = ((cmd.cdw10 >> 16) as u64 | ((cmd.cdw11 & 0xFFFF) as u64) << 16) + 1;
        let len = dwords * 4;
        if len > MAX_TRANSFER {
            return SC_INVALID_FIELD;
        }
        let mut log = vec![0u8; len as usize];
        // SMART / health: report a healthy device rather than absolute zero.
        if cmd.cdw10 & 0xFF == 0x02 && log.len() >= 5 {
            log[1..3].copy_from_slice(&300u16.to_le_bytes()); // temperature, kelvin
            log[3] = 100; // available spare, percent
            log[4] = 10; // spare threshold
        }
        match write_prp(mem, cmd.prp1, cmd.prp2, &log) {
            Ok(()) => SC_SUCCESS,
            Err(_) => SC_DATA_TRANSFER_ERROR,
        }
    }

    fn io(&mut self, cmd: &Command, mem: &GuestMemory) -> Outcome {
        tracing::trace!("nvme: io opcode {:#04x} lba={:#x} blocks={}", cmd.opcode, cmd.cdw10 as u64 | (cmd.cdw11 as u64) << 32, (cmd.cdw12 & 0xFFFF) + 1);
        if cmd.nsid != 1 {
            return Some((0, SC_INVALID_NAMESPACE));
        }
        let status = match cmd.opcode {
            0x00 => match self.file.flush() {
                Ok(()) => SC_SUCCESS,
                Err(_) => SC_WRITE_FAULT,
            },
            0x01 | 0x02 => self.read_write(cmd, mem),
            op => {
                debug!("nvme: unsupported I/O opcode {op:#x}");
                SC_INVALID_OPCODE
            }
        };
        Some((0, status))
    }

    fn read_write(&mut self, cmd: &Command, mem: &GuestMemory) -> u16 {
        let is_write = cmd.opcode == 0x01;
        let lba = cmd.cdw10 as u64 | (cmd.cdw11 as u64) << 32;
        let count = (cmd.cdw12 & 0xFFFF) as u64 + 1;
        if lba.checked_add(count).map_or(true, |end| end > self.blocks) {
            return SC_LBA_OUT_OF_RANGE;
        }
        let len = count * BLOCK;
        if len > MAX_TRANSFER {
            return SC_INVALID_FIELD;
        }
        if is_write && self.read_only {
            return SC_WRITE_FAULT;
        }
        let offset = lba * BLOCK;
        if is_write {
            let data = match read_prp(mem, cmd.prp1, cmd.prp2, len) {
                Ok(d) => d,
                Err(_) => return SC_DATA_TRANSFER_ERROR,
            };
            match self.file.write_at(&data, offset) {
                Ok(()) => SC_SUCCESS,
                Err(_) => SC_WRITE_FAULT,
            }
        } else {
            let mut data = vec![0u8; len as usize];
            if self.file.read_at(&mut data, offset).is_err() {
                return SC_READ_ERROR;
            }
            match write_prp(mem, cmd.prp1, cmd.prp2, &data) {
                Ok(()) => SC_SUCCESS,
                Err(_) => SC_DATA_TRANSFER_ERROR,
            }
        }
    }
}

/// Resolve a PRP pair into the guest memory ranges that hold `len` bytes.
///
/// PRP1 may start mid-page. If the rest fits in one more page PRP2 is that
/// page; otherwise PRP2 points at a list of page addresses, whose last slot
/// chains to another list when the list itself fills its page.
fn prp_ranges(mem: &GuestMemory, prp1: u64, prp2: u64, len: u64) -> Result<Vec<(u64, u64)>> {
    let first = len.min(PAGE - (prp1 & (PAGE - 1)));
    let mut ranges = vec![(prp1, first)];
    let mut left = len - first;
    if left == 0 {
        return Ok(ranges);
    }
    if left <= PAGE {
        ranges.push((prp2, left));
        return Ok(ranges);
    }
    let mut list = prp2;
    loop {
        let slots = ((PAGE - (list & (PAGE - 1))) / 8) as usize;
        let raw = mem.read_slice(list, slots * 8).context("PRP list")?;
        let entry = |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().unwrap());
        for i in 0..slots {
            // The last slot is data only if it finishes the transfer.
            if i == slots - 1 && left > PAGE {
                list = entry(i);
                break;
            }
            let take = left.min(PAGE);
            ranges.push((entry(i), take));
            left -= take;
            if left == 0 {
                return Ok(ranges);
            }
        }
    }
}

fn write_prp(mem: &GuestMemory, prp1: u64, prp2: u64, data: &[u8]) -> Result<()> {
    let mut at = 0usize;
    for (addr, len) in prp_ranges(mem, prp1, prp2, data.len() as u64)? {
        mem.write_slice(&data[at..at + len as usize], addr)?;
        at += len as usize;
    }
    Ok(())
}

fn read_prp(mem: &GuestMemory, prp1: u64, prp2: u64, len: u64) -> Result<Vec<u8>> {
    let mut data = Vec::with_capacity(len as usize);
    for (addr, len) in prp_ranges(mem, prp1, prp2, len)? {
        data.extend_from_slice(&mem.read_slice(addr, len as usize)?);
    }
    Ok(data)
}

// ---- PCI device -------------------------------------------------------------

/// No PCI vendor id is ours to use. Drivers bind to NVMe by class code, so
/// the pair only shows up in listings; this is the one emulators commonly
/// present for a generic NVMe controller.
const PCI_VENDOR: u16 = 0x1B36;
const PCI_DEVICE: u16 = 0x0010;

pub struct NvmePciDevice {
    config: PciConfig,
    state: Arc<Mutex<NvmeState>>,
    kick: EventFd,
}

impl PciDevice for NvmePciDevice {
    fn config(&self) -> &PciConfig {
        &self.config
    }

    fn config_mut(&mut self) -> &mut PciConfig {
        &mut self.config
    }

    fn saved(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "config": self.config.saved(), "nvme": self.state.lock().unwrap().saved() }))
    }

    fn restore(&mut self, saved: &serde_json::Value) -> Result<()> {
        self.config.restore(&saved["config"])?;
        self.state.lock().unwrap().restore(&saved["nvme"])
    }

    fn bar_read(&mut self, offset: u64, data: &mut [u8]) {
        let st = self.state.lock().unwrap();
        // Registers are 32 or 64 bits wide; serve any access from the dwords
        // it touches.
        for (i, b) in data.iter_mut().enumerate() {
            let at = offset + i as u64;
            *b = st.reg_read32(at & !3).to_le_bytes()[(at & 3) as usize];
        }
    }

    fn bar_write(&mut self, offset: u64, data: &[u8]) {
        if offset & 3 != 0 || (data.len() != 4 && data.len() != 8) {
            return; // the specification only allows dword and qword writes
        }
        let mut st = self.state.lock().unwrap();
        let mut wake = false;
        for (i, dword) in data.chunks_exact(4).enumerate() {
            wake |= st.reg_write32(offset + 4 * i as u64, u32::from_le_bytes(dword.try_into().unwrap()));
        }
        drop(st);
        if wake {
            let _ = self.kick.write(1);
        }
    }
}

/// An NVMe disk and the threads that serve it.
pub struct Nvme {
    pub state: Arc<Mutex<NvmeState>>,
    irqfd: EventFd,
    kick: EventFd,
}

impl Nvme {
    /// `serial` is what the guest reads as the disk's identity, unless
    /// the disk was asked for with one of its own.
    pub fn new(spec: &Spec, serial: &str) -> Result<Self> {
        let file = Backing::open(spec)?;
        // This controller shows blocks of 512 bytes. A disk of larger
        // blocks cannot be read past the cache in pieces that small.
        if file.direct && file.block as u64 != BLOCK {
            anyhow::bail!("disk {} has blocks of {} bytes and the NVMe controller shows blocks of {BLOCK}: give it cache=host, or use the virtio bus", spec.path, file.block);
        }
        let irqfd = EventFd::new(0).context("nvme irqfd")?;
        let kick = EventFd::new(0).context("nvme kick")?;
        info!("nvme: {} ({} MiB, {}, read_only={})", spec.path, file.bytes / (1024 * 1024), if file.direct { "past the node's cache" } else { "through the node's cache" }, file.read_only);
        let read_only = file.read_only;
        let state = NvmeState::new(file, read_only, spec.serial.as_deref().unwrap_or(serial), irqfd.try_clone()?);
        Ok(Self { state: Arc::new(Mutex::new(state)), irqfd, kick })
    }

    pub fn pci_device(&self) -> Result<NvmePciDevice> {
        let mut config = PciConfig::new(PCI_VENDOR, PCI_DEVICE, 0x02, (0x01, 0x08, 0x02));
        config.set_subsystem(PCI_VENDOR, PCI_DEVICE);
        config.set_interrupt_pin_a();
        // A 32-bit BAR on purpose. NVMe suggests a 64-bit one, but firmware
        // then places it above the guest's RAM, outside the only memory
        // window the DSDT declares for the host bridge (_CRS in dsdt.asl).
        config.set_memory_bar0(BAR_SIZE);
        Ok(NvmePciDevice { config, state: self.state.clone(), kick: self.kick.try_clone()? })
    }

    /// A restored machine goes on: the doorbells rung and the interrupts
    /// on their way when it was saved did not travel with it.
    pub fn go_on(&self) {
        let _ = self.kick.write(1);
        self.state.lock().unwrap().raise_irq_if_pending();
    }

    /// Wire the level-triggered interrupt and start the worker.
    pub fn start(&self, vm_fd: &VmFd, gsi: u32, mem: Arc<GuestMemory>) -> Result<()> {
        let resample = EventFd::new(0).context("nvme resample eventfd")?;
        vm_fd
            .register_irqfd_with_resample(&self.irqfd, &resample, gsi)
            .map_err(|e| anyhow::anyhow!("KVM_IRQFD (resample) gsi {gsi}: {e}"))?;

        let state = self.state.clone();
        thread::Builder::new()
            .name("nvme-intx".into())
            .spawn(move || {
                // One read per guest EOI: KVM has lowered the line; raise it
                // again while completions are still waiting to be consumed.
                while resample.read().is_ok() {
                    state.lock().unwrap().raise_irq_if_pending();
                }
            })
            .context("spawning NVMe interrupt thread")?;

        let state = self.state.clone();
        let kick = self.kick.try_clone()?;
        thread::Builder::new()
            .name("nvme".into())
            .spawn(move || {
                // Commands are run with the gate held, each to its end: a
                // save never finds one taken and not answered, and while
                // the machine is being saved none is taken.
                let gate = crate::snapshot::gate();
                while kick.read().is_ok() {
                    loop {
                        let working = gate.lock().unwrap();
                        if crate::snapshot::frozen() {
                            drop(working);
                            thread::sleep(std::time::Duration::from_millis(1));
                            continue;
                        }
                        state.lock().unwrap().process(&mem);
                        break;
                    }
                }
            })
            .context("spawning NVMe worker")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const ASQ: u64 = 0x1_0000;
    const ACQ: u64 = 0x1_1000;
    const IOSQ: u64 = 0x1_2000;
    const IOCQ: u64 = 0x1_3000;
    const BUF: u64 = 0x2_0000;
    const DISK_BLOCKS: u64 = 2048;

    struct Rig {
        mem: GuestMemory,
        st: NvmeState,
        irq: EventFd,
        path: std::path::PathBuf,
        tails: [u32; 2],
        heads: [u32; 2],
        phases: [bool; 2],
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    struct Done {
        result: u32,
        status: u16,
        cid: u16,
        sqid: u16,
    }

    impl Rig {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!("caiman-nvme-{}-{tag}.img", std::process::id()));
            let mut f = std::fs::File::create(&path).unwrap();
            // Block n starts with n, so reads are recognisable.
            for n in 0..DISK_BLOCKS {
                let mut block = [0u8; BLOCK as usize];
                block[..8].copy_from_slice(&n.to_le_bytes());
                f.write_all(&block).unwrap();
            }
            let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
            let irq = EventFd::new(libc::EFD_NONBLOCK).unwrap();
            let st = NvmeState::new(Backing::of_file(file, DISK_BLOCKS * BLOCK), false, "vm-test", irq.try_clone().unwrap());
            Self { mem: GuestMemory::alloc(16, false).unwrap(), st, irq, path, tails: [0; 2], heads: [0; 2], phases: [true; 2] }
        }

        /// Program the admin queues (8 entries each) and enable.
        fn enable(&mut self) {
            self.st.reg_write32(REG_AQA, 7 | 7 << 16);
            self.st.reg_write32(REG_ASQ, ASQ as u32);
            self.st.reg_write32(REG_ACQ, ACQ as u32);
            self.st.reg_write32(REG_CC, 6 << 16 | 4 << 20 | CC_EN);
            assert_eq!(self.st.reg_read32(REG_CSTS) & CSTS_RDY, CSTS_RDY);
        }

        fn command(opcode: u8, cid: u16, nsid: u32, prp: (u64, u64), cdw: [u32; 3]) -> [u8; 64] {
            let mut c = [0u8; 64];
            c[0] = opcode;
            c[2..4].copy_from_slice(&cid.to_le_bytes());
            c[4..8].copy_from_slice(&nsid.to_le_bytes());
            c[24..32].copy_from_slice(&prp.0.to_le_bytes());
            c[32..40].copy_from_slice(&prp.1.to_le_bytes());
            c[40..44].copy_from_slice(&cdw[0].to_le_bytes());
            c[44..48].copy_from_slice(&cdw[1].to_le_bytes());
            c[48..52].copy_from_slice(&cdw[2].to_le_bytes());
            c
        }

        /// Queue a command on queue `q` (0 admin, 1 I/O) and ring its doorbell.
        fn submit(&mut self, q: usize, cmd: [u8; 64]) {
            let (base, size) = if q == 0 { (ASQ, 8) } else { (IOSQ, 8) };
            self.mem.write_slice(&cmd, base + self.tails[q] as u64 * SQ_ENTRY).unwrap();
            self.tails[q] = (self.tails[q] + 1) % size;
            self.st.reg_write32(REG_DOORBELLS + 8 * q as u64, self.tails[q]);
        }

        /// Take the next completion off queue `q` and acknowledge it.
        fn reap(&mut self, q: usize) -> Option<Done> {
            let (base, size) = if q == 0 { (ACQ, 8) } else { (IOCQ, 8) };
            let raw = self.mem.read_slice(base + self.heads[q] as u64 * CQ_ENTRY, 16).unwrap();
            let flags = u16::from_le_bytes([raw[14], raw[15]]);
            // As a driver does: the entry at the head is new when its phase
            // bit matches the pass this consumer is on.
            if (flags & 1 != 0) != self.phases[q] {
                return None;
            }
            self.heads[q] = (self.heads[q] + 1) % size;
            if self.heads[q] == 0 {
                self.phases[q] = !self.phases[q];
            }
            self.st.reg_write32(REG_DOORBELLS + 8 * q as u64 + 4, self.heads[q]);
            Some(Done {
                result: u32::from_le_bytes(raw[0..4].try_into().unwrap()),
                status: flags >> 1,
                cid: u16::from_le_bytes([raw[12], raw[13]]),
                sqid: u16::from_le_bytes([raw[10], raw[11]]),
            })
        }

        fn run(&mut self, q: usize, cmd: [u8; 64]) -> Done {
            self.submit(q, cmd);
            self.st.process(&self.mem);
            self.reap(q).expect("a completion")
        }

        fn irq_fired(&self) -> bool {
            self.irq.read().is_ok()
        }

        fn with_io_queues(tag: &str) -> Self {
            let mut r = Self::new(tag);
            r.enable();
            // Completion queue 1: 8 entries, contiguous, interrupts on.
            let d = r.run(0, Self::command(0x05, 1, 0, (IOCQ, 0), [1 | 7 << 16, 3, 0]));
            assert_eq!(d.status, 0);
            // Submission queue 1: 8 entries, contiguous, completes to queue 1.
            let d = r.run(0, Self::command(0x01, 2, 0, (IOSQ, 0), [1 | 7 << 16, 1 | 1 << 16, 0]));
            assert_eq!(d.status, 0);
            r.irq_fired();
            r
        }
    }

    #[test]
    fn capabilities_describe_what_is_implemented() {
        let r = Rig::new("cap");
        let cap = r.st.reg_read32(REG_CAP) as u64 | (r.st.reg_read32(0x04) as u64) << 32;
        assert_eq!(cap & 0xFFFF, 1023, "MQES");
        assert_eq!((cap >> 16) & 1, 1, "contiguous queues required");
        assert_eq!((cap >> 37) & 1, 1, "NVM command set");
        assert_eq!((cap >> 48) & 0xFF, 0, "4 KiB pages only");
        assert_eq!(r.st.reg_read32(REG_VS), 0x0001_0300);
    }

    #[test]
    fn identify_controller_reports_queue_entry_sizes_and_one_namespace() {
        let mut r = Rig::new("idctrl");
        r.enable();
        let d = r.run(0, Rig::command(0x06, 7, 0, (BUF, 0), [1, 0, 0]));
        assert_eq!((d.status, d.cid, d.sqid), (0, 7, 0));
        assert!(r.irq_fired());
        let id = r.mem.read_slice(BUF, 4096).unwrap();
        assert_eq!((id[512], id[513]), (0x66, 0x44));
        assert_eq!(u32::from_le_bytes(id[516..520].try_into().unwrap()), 1);
        assert_eq!(id[77], MDTS);
        assert_eq!(&id[24..40], b"Caiman NVMe Disk");
        assert_eq!(&id[4..11], b"vm-test");
    }

    #[test]
    fn identify_namespace_reports_the_disk_in_512_byte_blocks() {
        let mut r = Rig::new("idns");
        r.enable();
        assert_eq!(r.run(0, Rig::command(0x06, 1, 1, (BUF, 0), [0, 0, 0])).status, 0);
        let id = r.mem.read_slice(BUF, 4096).unwrap();
        assert_eq!(u64::from_le_bytes(id[0..8].try_into().unwrap()), DISK_BLOCKS);
        assert_eq!(id[130], 9, "LBA data size 2^9");
        // The active namespace list holds exactly namespace 1.
        assert_eq!(r.run(0, Rig::command(0x06, 2, 0, (BUF, 0), [2, 0, 0])).status, 0);
        let list = r.mem.read_slice(BUF, 8).unwrap();
        assert_eq!(list, [1, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn number_of_queues_feature_is_reported() {
        let mut r = Rig::new("feat");
        r.enable();
        let d = r.run(0, Rig::command(0x09, 1, 0, (0, 0), [0x07, 0xFFFF_FFFF, 0]));
        assert_eq!((d.status, d.result), (0, 15 | 15 << 16));
    }

    #[test]
    fn read_returns_the_blocks_asked_for() {
        let mut r = Rig::with_io_queues("read");
        // Two blocks starting at LBA 5.
        let d = r.run(1, Rig::command(0x02, 9, 1, (BUF, 0), [5, 0, 1]));
        assert_eq!((d.status, d.cid, d.sqid), (0, 9, 1));
        assert!(r.irq_fired());
        let data = r.mem.read_slice(BUF, 1024).unwrap();
        assert_eq!(u64::from_le_bytes(data[0..8].try_into().unwrap()), 5);
        assert_eq!(u64::from_le_bytes(data[512..520].try_into().unwrap()), 6);
    }

    #[test]
    fn write_then_read_through_a_prp_list_with_an_unaligned_first_page() {
        let mut r = Rig::with_io_queues("prplist");
        // 24 blocks = 12 KiB, starting 512 bytes before a page boundary: the
        // transfer covers 512 bytes of the first page and three more pages
        // plus a tail, so PRP2 must be a list.
        let first = BUF + PAGE - 512;
        let pages = [BUF + 0x4000, BUF + 0x6000, BUF + 0x5000]; // deliberately out of order
        let list = BUF + 0x8000;
        let mut raw = Vec::new();
        for p in pages {
            raw.extend_from_slice(&p.to_le_bytes());
        }
        r.mem.write_slice(&raw, list).unwrap();

        let payload: Vec<u8> = (0..24 * 512u32).map(|i| (i % 251) as u8).collect();
        r.mem.write_slice(&payload[..512], first).unwrap();
        r.mem.write_slice(&payload[512..512 + 4096], pages[0]).unwrap();
        r.mem.write_slice(&payload[512 + 4096..512 + 8192], pages[1]).unwrap();
        r.mem.write_slice(&payload[512 + 8192..], pages[2]).unwrap();

        assert_eq!(r.run(1, Rig::command(0x01, 1, 1, (first, list), [100, 0, 23])).status, 0);
        // The file holds the payload in order, whatever the page order was.
        let mut on_disk = vec![0u8; payload.len()];
        r.st.file.read_at(&mut on_disk, 100 * BLOCK).unwrap();
        assert_eq!(on_disk, payload);

        // Read it back into a plain two-page-aligned buffer and compare.
        let back = BUF + 0x10000;
        let list2 = BUF + 0x9000;
        let mut raw = Vec::new();
        for i in 1..3u64 {
            raw.extend_from_slice(&(back + i * PAGE).to_le_bytes());
        }
        r.mem.write_slice(&raw, list2).unwrap();
        assert_eq!(r.run(1, Rig::command(0x02, 2, 1, (back, list2), [100, 0, 23])).status, 0);
        assert_eq!(r.mem.read_slice(back, payload.len()).unwrap(), payload);
    }

    #[test]
    fn prp_lists_chain_when_they_fill_their_page() {
        let r = Rig::new("chain");
        // A list that starts 16 bytes before the end of its page has two
        // slots: one data pointer and the link to the next list.
        let list_a = BUF + PAGE - 16;
        let list_b = BUF + 0x3000;
        r.mem.write_slice(&[(BUF + 0x10000).to_le_bytes(), list_b.to_le_bytes()].concat(), list_a).unwrap();
        r.mem.write_slice(&[(BUF + 0x11000).to_le_bytes(), (BUF + 0x12000).to_le_bytes()].concat(), list_b).unwrap();
        let ranges = prp_ranges(&r.mem, BUF + 0x20000, list_a, 4 * PAGE).unwrap();
        assert_eq!(ranges, vec![
            (BUF + 0x20000, PAGE),
            (BUF + 0x10000, PAGE),
            (BUF + 0x11000, PAGE),
            (BUF + 0x12000, PAGE),
        ]);
    }

    #[test]
    fn transfers_outside_the_disk_or_too_large_are_refused() {
        let mut r = Rig::with_io_queues("bounds");
        let past_end = Rig::command(0x02, 1, 1, (BUF, 0), [DISK_BLOCKS as u32 - 1, 0, 1]);
        assert_eq!(r.run(1, past_end).status, SC_LBA_OUT_OF_RANGE | SC_DNR);
        let huge_lba = Rig::command(0x02, 2, 1, (BUF, 0), [0xFFFF_FFFF, 0xFFFF_FFFF, 0]);
        assert_eq!(r.run(1, huge_lba).status, SC_LBA_OUT_OF_RANGE | SC_DNR);
        let too_long = Rig::command(0x02, 3, 1, (BUF, 0), [0, 0, 256]); // 257 blocks > 128 KiB
        assert_eq!(r.run(1, too_long).status, SC_INVALID_FIELD | SC_DNR);
        let wrong_ns = Rig::command(0x02, 4, 2, (BUF, 0), [0, 0, 0]);
        assert_eq!(r.run(1, wrong_ns).status, SC_INVALID_NAMESPACE | SC_DNR);
    }

    #[test]
    fn a_prp_outside_guest_memory_fails_the_command_only() {
        let mut r = Rig::with_io_queues("badprp");
        let d = r.run(1, Rig::command(0x02, 1, 1, (0xFFFF_0000_0000, 0), [0, 0, 0]));
        assert_eq!(d.status, SC_DATA_TRANSFER_ERROR | SC_DNR);
        // The controller keeps working.
        assert_eq!(r.run(1, Rig::command(0x02, 2, 1, (BUF, 0), [0, 0, 0])).status, 0);
    }

    #[test]
    fn a_read_only_disk_refuses_writes() {
        let mut r = Rig::with_io_queues("ro");
        r.st.read_only = true;
        assert_eq!(r.run(1, Rig::command(0x01, 1, 1, (BUF, 0), [0, 0, 0])).status, SC_WRITE_FAULT | SC_DNR);
    }

    #[test]
    fn commands_wait_while_the_completion_queue_is_full() {
        let mut r = Rig::with_io_queues("full");
        // An 8-entry queue holds 7 completions. Submit 7 without reaping.
        for cid in 0..7 {
            r.submit(1, Rig::command(0x02, cid, 1, (BUF, 0), [0, 0, 0]));
        }
        r.st.process(&r.mem);
        assert!(r.st.cq[1].as_ref().unwrap().is_full());
        // An eighth command is not consumed...
        r.submit(1, Rig::command(0x02, 7, 1, (BUF, 0), [0, 0, 0]));
        assert!(!r.st.process(&r.mem));
        let sq = r.st.sq[1].as_ref().unwrap();
        assert_ne!(sq.head, sq.tail);
        // ...until the guest takes one completion.
        assert_eq!(r.reap(1).unwrap().cid, 0);
        assert!(r.st.process(&r.mem));
        let sq = r.st.sq[1].as_ref().unwrap();
        assert_eq!(sq.head, sq.tail);
    }

    #[test]
    fn the_interrupt_follows_unconsumed_completions_and_the_mask() {
        let mut r = Rig::with_io_queues("irq");
        assert!(!r.st.irq_pending());
        r.submit(1, Rig::command(0x02, 1, 1, (BUF, 0), [0, 0, 0]));
        r.st.process(&r.mem);
        assert!(r.st.irq_pending());
        assert!(r.irq_fired());
        // Masked: still unconsumed, but the line must not be raised.
        r.st.reg_write32(REG_INTMS, 1);
        assert!(!r.st.irq_pending());
        // Unmasking with work outstanding raises it again.
        r.st.reg_write32(REG_INTMC, 1);
        assert!(r.irq_fired());
        r.reap(1).unwrap();
        assert!(!r.st.irq_pending());
    }

    #[test]
    fn queue_management_is_validated() {
        let mut r = Rig::with_io_queues("queues");
        let dup_cq = Rig::command(0x05, 1, 0, (IOCQ, 0), [1 | 7 << 16, 3, 0]);
        assert_eq!(r.run(0, dup_cq).status, SC_INVALID_QUEUE_ID | SC_DNR);
        let sq_without_cq = Rig::command(0x01, 2, 0, (IOSQ, 0), [2 | 7 << 16, 1 | 5 << 16, 0]);
        assert_eq!(r.run(0, sq_without_cq).status, SC_INVALID_QUEUE_ID | SC_DNR);
        let not_contiguous = Rig::command(0x05, 3, 0, (IOCQ, 0), [2 | 7 << 16, 2, 0]);
        assert_eq!(r.run(0, not_contiguous).status, SC_INVALID_FIELD | SC_DNR);
        // A completion queue cannot go while a submission queue feeds it.
        let del_cq = Rig::command(0x04, 4, 0, (0, 0), [1, 0, 0]);
        assert_eq!(r.run(0, del_cq).status, SC_INVALID_QUEUE_DELETION | SC_DNR);
        assert_eq!(r.run(0, Rig::command(0x00, 5, 0, (0, 0), [1, 0, 0])).status, 0);
        assert_eq!(r.run(0, del_cq).status, 0);
    }

    #[test]
    fn asynchronous_event_requests_are_parked_up_to_the_limit() {
        let mut r = Rig::new("aer");
        r.enable();
        for cid in 0..MAX_AER as u16 {
            r.submit(0, Rig::command(0x0C, cid, 0, (0, 0), [0, 0, 0]));
        }
        r.st.process(&r.mem);
        assert!(r.reap(0).is_none(), "parked requests do not complete");
        let d = r.run(0, Rig::command(0x0C, 99, 0, (0, 0), [0, 0, 0]));
        assert_eq!((d.status, d.cid), (SC_AER_LIMIT_EXCEEDED | SC_DNR, 99));
    }

    #[test]
    fn unknown_opcodes_are_rejected_not_ignored() {
        let mut r = Rig::with_io_queues("opcode");
        assert_eq!(r.run(0, Rig::command(0x80, 1, 0, (0, 0), [0; 3])).status, SC_INVALID_OPCODE | SC_DNR);
        assert_eq!(r.run(1, Rig::command(0x09, 2, 1, (0, 0), [0; 3])).status, SC_INVALID_OPCODE | SC_DNR);
    }

    #[test]
    fn disabling_the_controller_forgets_its_queues() {
        let mut r = Rig::with_io_queues("reset");
        r.st.reg_write32(REG_CC, 0);
        assert_eq!(r.st.reg_read32(REG_CSTS) & CSTS_RDY, 0);
        assert!(r.st.sq.iter().all(Option::is_none) && r.st.cq.iter().all(Option::is_none));
        // Doorbells of queues that no longer exist are ignored.
        r.st.reg_write32(REG_DOORBELLS + 8, 3);
        assert!(!r.st.process(&r.mem));
    }

    #[test]
    fn shutdown_notification_is_acknowledged() {
        let mut r = Rig::new("shn");
        r.enable();
        r.st.reg_write32(REG_CC, CC_EN | 1 << 14);
        assert_eq!(r.st.reg_read32(REG_CSTS) & (3 << 2), CSTS_SHUTDOWN_COMPLETE);
    }

    #[test]
    fn the_pci_function_is_an_nvme_controller_with_a_32_bit_bar() {
        let nvme = {
            let r = Rig::new("pci");
            Nvme::new(&Spec::file(r.path.to_str().unwrap(), true), "vm-test").unwrap().pci_device().unwrap()
        };
        let mut id = [0u8; 4];
        nvme.config().read(0x08, &mut id);
        assert_eq!(&id[1..], &[0x02, 0x08, 0x01], "prog-if, subclass, class");
        let mut bar = [0u8; 4];
        nvme.config().read(0x10, &mut bar);
        assert_eq!(bar[0] & 0x7, 0x0, "32-bit memory BAR, see pci_device()");
    }

    #[test]
    fn a_saved_controller_goes_on_with_the_commands_it_had() {
        let mut r = Rig::with_io_queues("saved");
        // Two reads asked for and not yet run when the machine is saved,
        // and one completion the guest has not taken.
        r.submit(1, Rig::command(0x02, 1, 1, (BUF, 0), [0, 0, 0]));
        r.st.process(&r.mem);
        r.submit(1, Rig::command(0x02, 2, 1, (BUF, 0), [0, 0, 0]));
        r.submit(1, Rig::command(0x02, 3, 1, (BUF, 0), [1, 0, 0]));
        let saved: serde_json::Value = serde_json::from_str(&r.st.saved().to_string()).unwrap();

        // The same disk and memory under a controller just made.
        r.st.cc = 0;
        r.st.reset();
        assert!(!r.st.process(&r.mem));
        r.st.restore(&saved).unwrap();
        assert_eq!(r.st.saved(), saved);
        assert!(r.st.irq_pending());
        assert!(r.st.process(&r.mem));
        assert_eq!(r.reap(1).unwrap().cid, 1);
        assert_eq!(r.reap(1).unwrap().cid, 2);
        assert_eq!(r.reap(1).unwrap().cid, 3);

        let mut damaged = saved.clone();
        damaged["blocks"] = serde_json::json!(1);
        assert!(r.st.restore(&damaged).unwrap_err().to_string().contains("blocks"));
        let mut damaged = saved.clone();
        damaged["sq"][1][2] = serde_json::json!(1_000_000);
        assert!(r.st.restore(&damaged).is_err());
    }
}
