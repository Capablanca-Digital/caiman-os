//! acpi/mod.rs -- ACPI tables for the guest.
//!
//! PC-style ACPI (not hardware-reduced), matching what the VMM already is: an
//! i440FX-like machine with KVM's in-kernel PIC, PIT, IOAPIC and LAPIC plus
//! the userspace PM block, RTC and reset port in device/platform.rs.
//!
//!   RSDP -> XSDT -> FADT -> FACS, DSDT
//!                -> MADT
//!
//! Everything lives in the BIOS area starting at ACPI_BASE (0xE0000), which
//! e820 reports as reserved. The RSDP is the first thing there, so a guest
//! that never looks at boot_params.acpi_rsdp_addr still finds it with the
//! standard 0xE0000-0xFFFFF scan.
//!
//! The DSDT is static AML compiled from dsdt.asl. The other tables are built
//! here because they depend on the VM (CPU count) or on addresses.

use anyhow::{Context, Result};

use crate::device::pci::PCI_INTX_GSIS;
use crate::device::platform::{
    CMOS_CENTURY_REG, PM1A_CNT_BLK, PM1A_EVT_BLK, PM_TMR_BLK, RESET_PORT, RESET_VALUE, SCI_IRQ,
};
use crate::kvm::memory::GuestMemory;

pub const ACPI_BASE: u64 = 0x000E_0000;
const ACPI_LIMIT: u64 = 0x0010_0000;

const IOAPIC_ADDR: u32 = 0xFEC0_0000;
const LAPIC_ADDR: u32 = 0xFEE0_0000;

const OEM_ID: &[u8; 6] = b"CAIMAN";
const OEM_TABLE_ID: &[u8; 8] = b"CAIMANVM";
const CREATOR_ID: &[u8; 4] = b"CAIM";

const SDT_HEADER_LEN: usize = 36;
const FADT_LEN: usize = 244; // FADT revision 3
const FACS_LEN: usize = 64;
const RSDP_LEN: usize = 36;

/// Compiled from dsdt.asl with `iasl -tc` (see that file).
#[rustfmt::skip]
const DSDT_AML: &[u8] = &[
    0x44, 0x53, 0x44, 0x54, 0xF0, 0x01, 0x00, 0x00, 0x02, 0x41, 0x43, 0x41,
    0x49, 0x4D, 0x41, 0x4E, 0x43, 0x41, 0x49, 0x4D, 0x41, 0x4E, 0x56, 0x4D,
    0x01, 0x00, 0x00, 0x00, 0x49, 0x4E, 0x54, 0x4C, 0x28, 0x06, 0x23, 0x20,
    0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x08, 0x04, 0x0A, 0x05, 0x0A, 0x05,
    0x00, 0x00, 0x10, 0x4D, 0x1B, 0x5F, 0x53, 0x42, 0x5F, 0x5B, 0x82, 0x45,
    0x1B, 0x50, 0x43, 0x49, 0x30, 0x08, 0x5F, 0x48, 0x49, 0x44, 0x0C, 0x41,
    0xD0, 0x0A, 0x03, 0x08, 0x5F, 0x55, 0x49, 0x44, 0x00, 0x08, 0x5F, 0x42,
    0x42, 0x4E, 0x00, 0x08, 0x5F, 0x50, 0x52, 0x54, 0x12, 0x43, 0x06, 0x08,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x01, 0x00, 0x00, 0x00, 0x0A, 0x0A,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x02, 0x00, 0x00, 0x00, 0x0A, 0x0B,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x03, 0x00, 0x00, 0x00, 0x0A, 0x0A,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x04, 0x00, 0x00, 0x00, 0x0A, 0x0B,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x05, 0x00, 0x00, 0x00, 0x0A, 0x0A,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x06, 0x00, 0x00, 0x00, 0x0A, 0x0B,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x07, 0x00, 0x00, 0x00, 0x0A, 0x0A,
    0x12, 0x0B, 0x04, 0x0C, 0xFF, 0xFF, 0x08, 0x00, 0x00, 0x00, 0x0A, 0x0B,
    0x08, 0x5F, 0x43, 0x52, 0x53, 0x11, 0x48, 0x05, 0x0A, 0x54, 0x88, 0x0D,
    0x00, 0x02, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00,
    0x00, 0x01, 0x47, 0x01, 0xF8, 0x0C, 0xF8, 0x0C, 0x01, 0x08, 0x88, 0x0D,
    0x00, 0x01, 0x0C, 0x03, 0x00, 0x00, 0x00, 0x00, 0xF7, 0x0C, 0x00, 0x00,
    0xF8, 0x0C, 0x88, 0x0D, 0x00, 0x01, 0x0C, 0x03, 0x00, 0x00, 0x00, 0x0D,
    0xFF, 0xFF, 0x00, 0x00, 0x00, 0xF3, 0x87, 0x17, 0x00, 0x00, 0x0C, 0x01,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0xFF, 0xFF, 0xFF, 0xFB,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3C, 0x79, 0x00, 0x5B, 0x82,
    0x2B, 0x43, 0x4F, 0x4D, 0x31, 0x08, 0x5F, 0x48, 0x49, 0x44, 0x0C, 0x41,
    0xD0, 0x05, 0x01, 0x08, 0x5F, 0x55, 0x49, 0x44, 0x00, 0x08, 0x5F, 0x43,
    0x52, 0x53, 0x11, 0x10, 0x0A, 0x0D, 0x47, 0x01, 0xF8, 0x03, 0xF8, 0x03,
    0x01, 0x08, 0x22, 0x10, 0x00, 0x79, 0x00, 0x5B, 0x82, 0x25, 0x52, 0x54,
    0x43, 0x5F, 0x08, 0x5F, 0x48, 0x49, 0x44, 0x0C, 0x41, 0xD0, 0x0B, 0x00,
    0x08, 0x5F, 0x43, 0x52, 0x53, 0x11, 0x10, 0x0A, 0x0D, 0x47, 0x01, 0x70,
    0x00, 0x70, 0x00, 0x01, 0x02, 0x22, 0x00, 0x01, 0x79, 0x00, 0x08, 0x49,
    0x4E, 0x50, 0x54, 0x0A, 0x5A, 0x5B, 0x82, 0x42, 0x04, 0x50, 0x53, 0x32,
    0x4B, 0x08, 0x5F, 0x48, 0x49, 0x44, 0x0C, 0x41, 0xD0, 0x03, 0x03, 0x14,
    0x13, 0x5F, 0x53, 0x54, 0x41, 0x00, 0xA0, 0x0A, 0x93, 0x49, 0x4E, 0x50,
    0x54, 0x01, 0xA4, 0x0A, 0x0F, 0xA4, 0x00, 0x08, 0x5F, 0x43, 0x52, 0x53,
    0x11, 0x18, 0x0A, 0x15, 0x47, 0x01, 0x60, 0x00, 0x60, 0x00, 0x01, 0x01,
    0x47, 0x01, 0x64, 0x00, 0x64, 0x00, 0x01, 0x01, 0x22, 0x02, 0x00, 0x79,
    0x00, 0x5B, 0x82, 0x31, 0x50, 0x53, 0x32, 0x4D, 0x08, 0x5F, 0x48, 0x49,
    0x44, 0x0C, 0x41, 0xD0, 0x0F, 0x13, 0x14, 0x13, 0x5F, 0x53, 0x54, 0x41,
    0x00, 0xA0, 0x0A, 0x93, 0x49, 0x4E, 0x50, 0x54, 0x01, 0xA4, 0x0A, 0x0F,
    0xA4, 0x00, 0x08, 0x5F, 0x43, 0x52, 0x53, 0x11, 0x08, 0x0A, 0x05, 0x22,
    0x00, 0x10, 0x79, 0x00,
];

/// One table and the guest-physical address it must be written to.
pub struct Table {
    pub addr: u64,
    pub data: Vec<u8>,
}

/// The DSDT of a machine that has a keyboard and a mouse, or has not:
/// the two devices are in the table for all, and answer "not here"
/// unless the value named INPT is One. It is compiled as 0x5A, so that
/// it can be found.
fn dsdt(input: bool) -> Vec<u8> {
    const MARK: &[u8] = b"\x08INPT\x0A\x5A";
    let mut table = DSDT_AML.to_vec();
    let at = table.windows(MARK.len()).position(|w| w == MARK).expect("the DSDT has lost its INPT") + MARK.len() - 1;
    table[at] = input as u8;
    table[9] = 0;
    table[9] = table.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)).wrapping_neg();
    table
}

/// Build every table for a guest with `cpus` vCPUs, with a keyboard and a
/// mouse (`input`) or without.
/// Returns the RSDP address and the tables, RSDP first.
pub fn build(cpus: u8, input: bool) -> (u64, Vec<Table>) {
    let cpus = cpus.max(1);

    // Lay the tables out one after another from ACPI_BASE.
    let mut next = ACPI_BASE;
    let mut place = |len: usize, align: u64| -> u64 {
        let addr = (next + align - 1) & !(align - 1);
        next = addr + len as u64;
        addr
    };

    let rsdp_addr = place(RSDP_LEN, 16);
    let facs_addr = place(FACS_LEN, 64); // the spec wants the FACS 64-byte aligned
    let dsdt_addr = place(DSDT_AML.len(), 16);
    let fadt_addr = place(FADT_LEN, 16);
    let madt = build_madt(cpus);
    let madt_addr = place(madt.len(), 16);
    let xsdt = build_xsdt(&[fadt_addr, madt_addr]);
    let xsdt_addr = place(xsdt.len(), 16);

    let tables = vec![
        Table { addr: rsdp_addr, data: build_rsdp(xsdt_addr) },
        Table { addr: facs_addr, data: build_facs() },
        Table { addr: dsdt_addr, data: dsdt(input) },
        Table { addr: fadt_addr, data: build_fadt(facs_addr, dsdt_addr, input) },
        Table { addr: madt_addr, data: madt },
        Table { addr: xsdt_addr, data: xsdt },
    ];
    (rsdp_addr, tables)
}

/// Write the tables into guest memory. Returns the RSDP address, to be passed
/// to the kernel in boot_params (and, later, to firmware).
pub fn install(mem: &GuestMemory, cpus: u8, input: bool) -> Result<u64> {
    let (rsdp_addr, tables) = build(cpus, input);
    for t in &tables {
        anyhow::ensure!(
            t.addr + t.data.len() as u64 <= ACPI_LIMIT,
            "ACPI tables do not fit below {ACPI_LIMIT:#x}"
        );
        mem.write_slice(&t.data, t.addr)
            .with_context(|| format!("writing ACPI table at {:#x}", t.addr))?;
    }
    Ok(rsdp_addr)
}

// -- helpers ----------------------------------------------------------------

/// Value that makes the bytes sum to zero (mod 256).
fn checksum(bytes: &[u8]) -> u8 {
    0u8.wrapping_sub(bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b)))
}

fn put_u16(t: &mut [u8], off: usize, v: u16) { t[off..off + 2].copy_from_slice(&v.to_le_bytes()); }
fn put_u32(t: &mut [u8], off: usize, v: u32) { t[off..off + 4].copy_from_slice(&v.to_le_bytes()); }
fn put_u64(t: &mut [u8], off: usize, v: u64) { t[off..off + 8].copy_from_slice(&v.to_le_bytes()); }

/// Standard 36-byte system description table header. Length and checksum are
/// filled in by sdt_finish().
fn sdt_header(signature: &[u8; 4], revision: u8) -> Vec<u8> {
    let mut t = Vec::with_capacity(256);
    t.extend_from_slice(signature);
    t.extend_from_slice(&0u32.to_le_bytes()); // length
    t.push(revision);
    t.push(0); // checksum
    t.extend_from_slice(OEM_ID);
    t.extend_from_slice(OEM_TABLE_ID);
    t.extend_from_slice(&1u32.to_le_bytes()); // OEM revision
    t.extend_from_slice(CREATOR_ID);
    t.extend_from_slice(&1u32.to_le_bytes()); // creator revision
    debug_assert_eq!(t.len(), SDT_HEADER_LEN);
    t
}

fn sdt_finish(mut t: Vec<u8>) -> Vec<u8> {
    let len = t.len() as u32;
    put_u32(&mut t, 4, len);
    t[9] = 0;
    t[9] = checksum(&t);
    t
}

/// Generic Address Structure for a system I/O port register.
fn put_gas_io(t: &mut [u8], off: usize, bit_width: u8, port: u16) {
    t[off] = 1; // address space: system I/O
    t[off + 1] = bit_width;
    t[off + 2] = 0; // bit offset
    t[off + 3] = 0; // access size: undefined (use bit width)
    put_u64(t, off + 4, port as u64);
}

// -- tables -----------------------------------------------------------------

fn build_rsdp(xsdt_addr: u64) -> Vec<u8> {
    let mut t = vec![0u8; RSDP_LEN];
    t[0..8].copy_from_slice(b"RSD PTR ");
    t[9..15].copy_from_slice(OEM_ID);
    t[15] = 2; // revision: ACPI 2.0+, XSDT is valid
    // [16..20] RSDT address: none, only the XSDT is provided
    put_u32(&mut t, 20, RSDP_LEN as u32);
    put_u64(&mut t, 24, xsdt_addr);
    t[8] = checksum(&t[..20]); // ACPI 1.0 checksum covers the first 20 bytes
    t[32] = checksum(&t); // extended checksum covers the whole structure
    t
}

fn build_xsdt(entries: &[u64]) -> Vec<u8> {
    let mut t = sdt_header(b"XSDT", 1);
    for e in entries {
        t.extend_from_slice(&e.to_le_bytes());
    }
    sdt_finish(t)
}

/// Firmware ACPI Control Structure. No checksum; all fields zero is valid
/// (no waking vector, global lock free).
fn build_facs() -> Vec<u8> {
    let mut t = vec![0u8; FACS_LEN];
    t[0..4].copy_from_slice(b"FACS");
    put_u32(&mut t, 4, FACS_LEN as u32);
    t[32] = 2; // version
    t
}

fn build_fadt(facs_addr: u64, dsdt_addr: u64, input: bool) -> Vec<u8> {
    let mut t = sdt_header(b"FACP", 3);
    t.resize(FADT_LEN, 0);

    put_u32(&mut t, 36, facs_addr as u32); // FIRMWARE_CTRL
    put_u32(&mut t, 40, dsdt_addr as u32); // DSDT
    put_u16(&mut t, 46, SCI_IRQ);          // SCI_INT
    // SMI_CMD / ACPI_ENABLE / ACPI_DISABLE stay 0: there is no SMM, the
    // machine is always in ACPI mode (PM1 control reads back SCI_EN = 1).
    put_u32(&mut t, 56, PM1A_EVT_BLK as u32);
    put_u32(&mut t, 64, PM1A_CNT_BLK as u32);
    put_u32(&mut t, 76, PM_TMR_BLK as u32);
    t[88] = 4; // PM1_EVT_LEN
    t[89] = 2; // PM1_CNT_LEN
    t[91] = 4; // PM_TMR_LEN
    put_u16(&mut t, 96, 0x0FFF); // P_LVL2_LAT > 100: no C2
    put_u16(&mut t, 98, 0x0FFF); // P_LVL3_LAT > 1000: no C3
    t[108] = CMOS_CENTURY_REG;   // CENTURY: index of the century byte in CMOS

    // IAPC_BOOT_ARCH: legacy (ISA) devices present, no VGA. Bit 1 (8042) is
    // set only for a machine that has the keyboard controller: with it
    // clear Linux skips the i8042 probe.
    put_u16(&mut t, 109, 0x0001 | 0x0004 | if input { 0x0002 } else { 0 });

    // Flags: WBINVD works, C1 supported, no sleep button, RTC wake is not a
    // fixed event, reset register supported. PWR_BUTTON is left clear, i.e.
    // the power button is the fixed-hardware one in PM1 status.
    put_u32(&mut t, 112, (1 << 0) | (1 << 2) | (1 << 5) | (1 << 6) | (1 << 10));

    put_gas_io(&mut t, 116, 8, RESET_PORT); // RESET_REG
    t[128] = RESET_VALUE;

    put_u64(&mut t, 140, dsdt_addr);               // X_DSDT (same as DSDT)
    put_gas_io(&mut t, 148, 32, PM1A_EVT_BLK);     // X_PM1a_EVT_BLK
    put_gas_io(&mut t, 172, 16, PM1A_CNT_BLK);     // X_PM1a_CNT_BLK
    put_gas_io(&mut t, 208, 32, PM_TMR_BLK);       // X_PM_TMR_BLK

    sdt_finish(t)
}

/// Multiple APIC Description Table: one LAPIC per vCPU (APIC ID = vCPU id,
/// which is what KVM assigns), the in-kernel IOAPIC, and the SCI polarity.
fn build_madt(cpus: u8) -> Vec<u8> {
    let mut t = sdt_header(b"APIC", 3);
    t.extend_from_slice(&LAPIC_ADDR.to_le_bytes());
    t.extend_from_slice(&1u32.to_le_bytes()); // flags: PCAT_COMPAT (dual 8259 present)

    for id in 0..cpus {
        t.extend_from_slice(&[0, 8, id, id]);     // type 0: processor local APIC; UID, APIC ID
        t.extend_from_slice(&1u32.to_le_bytes()); // flags: enabled
    }

    t.extend_from_slice(&[1, 12, 0, 0]); // type 1: I/O APIC, id 0
    t.extend_from_slice(&IOAPIC_ADDR.to_le_bytes());
    t.extend_from_slice(&0u32.to_le_bytes()); // GSI base

    // No override for IRQ 0: this VMM uses KVM's default GSI routing, where
    // the PIT (GSI 0) is wired to IOAPIC pin 0, so ISA IRQs map 1:1.
    //
    // Type 2: interrupt source override for the SCI -> level, active high
    // (KVM's IOAPIC ignores polarity, so say what it really does).
    // Same for the lines PCI INTx is routed to (_PRT in dsdt.asl).
    for gsi in std::iter::once(SCI_IRQ as u32).chain(PCI_INTX_GSIS) {
        t.extend_from_slice(&[2, 10, 0, gsi as u8]);
        t.extend_from_slice(&gsi.to_le_bytes());
        t.extend_from_slice(&0x000Du16.to_le_bytes());
    }

    // Type 4: NMI is on LINT1 of every local APIC.
    t.extend_from_slice(&[4, 6, 0xFF, 0, 0, 1]);

    sdt_finish(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(b: &[u8]) -> u8 { b.iter().fold(0u8, |a, x| a.wrapping_add(*x)) }
    fn u16_at(b: &[u8], o: usize) -> u16 { u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) }
    fn u32_at(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
    fn u64_at(b: &[u8], o: usize) -> u64 { u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) }

    fn find<'a>(tables: &'a [Table], addr: u64) -> &'a [u8] {
        &tables.iter().find(|t| t.addr == addr).expect("pointer to a table that was not built").data
    }

    #[test]
    fn embedded_dsdt_is_intact() {
        assert_eq!(&DSDT_AML[0..4], b"DSDT");
        assert_eq!(u32_at(DSDT_AML, 4) as usize, DSDT_AML.len());
        assert_eq!(sum(DSDT_AML), 0);
        assert_eq!(&DSDT_AML[10..16], OEM_ID);
    }

    #[test]
    fn the_dsdt_says_whether_there_is_a_keyboard() {
        let (with, without) = (dsdt(true), dsdt(false));
        assert_eq!((sum(&with), sum(&without)), (0, 0));
        assert_eq!(with.len(), DSDT_AML.len());
        // One byte apart, besides the checksum: the value of INPT.
        let apart: Vec<usize> = (0..with.len()).filter(|&n| with[n] != without[n]).collect();
        assert_eq!(apart.len(), 2);
        assert_eq!(apart[0], 9);
        assert_eq!((with[apart[1]], without[apart[1]]), (1, 0));
        assert_eq!(&with[apart[1] - 5..apart[1] - 1], b"INPT");
    }

    #[test]
    fn pointers_and_checksums_are_consistent() {
        for cpus in [1u8, 2, 4, 64, 255] {
            let (rsdp_addr, tables) = build(cpus, cpus % 2 == 0);
            assert_eq!(rsdp_addr, ACPI_BASE);

            let rsdp = find(&tables, rsdp_addr);
            assert_eq!(&rsdp[0..8], b"RSD PTR ");
            assert_eq!(sum(&rsdp[..20]), 0);
            assert_eq!(sum(rsdp), 0);

            let xsdt = find(&tables, u64_at(rsdp, 24));
            assert_eq!(&xsdt[0..4], b"XSDT");
            assert_eq!(xsdt.len(), SDT_HEADER_LEN + 2 * 8);

            let fadt = find(&tables, u64_at(xsdt, 36));
            let madt = find(&tables, u64_at(xsdt, 44));
            assert_eq!(&fadt[0..4], b"FACP");
            assert_eq!(&madt[0..4], b"APIC");

            for sdt in [xsdt, fadt, madt] {
                assert_eq!(u32_at(sdt, 4) as usize, sdt.len());
                assert_eq!(sum(sdt), 0);
            }

            let facs_addr = u32_at(fadt, 36) as u64;
            assert_eq!(facs_addr % 64, 0);
            assert_eq!(&find(&tables, facs_addr)[0..4], b"FACS");
            assert_eq!(&find(&tables, u32_at(fadt, 40) as u64)[0..4], b"DSDT");
            assert_eq!(u64_at(fadt, 140), u32_at(fadt, 40) as u64);

            // Tables stay inside the reserved BIOS area and never overlap.
            let mut spans: Vec<(u64, u64)> =
                tables.iter().map(|t| (t.addr, t.addr + t.data.len() as u64)).collect();
            spans.sort();
            assert!(spans[0].0 >= ACPI_BASE && spans.last().unwrap().1 <= ACPI_LIMIT);
            assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0));
        }
    }

    #[test]
    fn fadt_describes_the_platform_devices() {
        let fadt = build_fadt(0xE0040, 0xE0080, false);
        assert_eq!(fadt.len(), FADT_LEN);
        assert_eq!(u16_at(&fadt, 46), 9);
        assert_eq!(u32_at(&fadt, 56), 0x600);
        assert_eq!(u32_at(&fadt, 64), 0x604);
        assert_eq!(u32_at(&fadt, 76), 0x608);
        // SCI_EN must already read as set: no SMI command port to enable ACPI.
        assert_eq!(u32_at(&fadt, 48), 0);
        // 8042 bit clear, reset register supported and pointing at 0xCF9.
        assert_eq!(u16_at(&fadt, 109) & 0x0002, 0);
        // Set for a machine with a keyboard and a mouse, and nothing else changes.
        let with = build_fadt(0xE0040, 0xE0080, true);
        assert_eq!(u16_at(&with, 109), u16_at(&fadt, 109) | 0x0002);
        assert_eq!(sum(&with), 0);
        assert_ne!(u32_at(&fadt, 112) & (1 << 10), 0);
        assert_eq!((fadt[116], u64_at(&fadt, 120), fadt[128]), (1, 0xCF9, 0x06));
    }

    #[test]
    fn madt_lists_every_vcpu_once() {
        for cpus in [1u8, 3, 16] {
            let madt = build_madt(cpus);
            assert_eq!(u32_at(&madt, 36), LAPIC_ADDR);
            let (mut lapics, mut ioapics, mut off) = (Vec::new(), 0, 44);
            while off < madt.len() {
                let (ty, len) = (madt[off], madt[off + 1] as usize);
                assert!(len >= 2 && off + len <= madt.len());
                match ty {
                    0 => {
                        assert_eq!(madt[off + 2], madt[off + 3]); // UID == APIC ID
                        assert_eq!(u32_at(&madt, off + 4), 1);
                        lapics.push(madt[off + 3]);
                    }
                    1 => {
                        ioapics += 1;
                        assert_eq!(u32_at(&madt, off + 4), IOAPIC_ADDR);
                    }
                    2 => assert_ne!(madt[off + 3], 0, "IRQ 0 must stay identity-mapped"),
                    _ => {}
                }
                off += len;
            }
            assert_eq!(off, madt.len());
            assert_eq!(lapics, (0..cpus).collect::<Vec<_>>());
            assert_eq!(ioapics, 1);
        }
    }

    /// Not a check: dumps the tables so they can be decoded with iasl.
    ///   CAIMAN_ACPI_DUMP=/tmp/acpi cargo test -p caiman-vmm dump_tables -- --ignored
    ///   iasl -d /tmp/acpi/*.dat
    #[test]
    #[ignore]
    fn dump_tables() {
        let dir = std::env::var("CAIMAN_ACPI_DUMP").expect("set CAIMAN_ACPI_DUMP to a directory");
        let (_, tables) = build(4, true);
        for t in &tables {
            let name = String::from_utf8_lossy(&t.data[0..4]).trim().to_lowercase().replace(' ', "_");
            std::fs::write(format!("{dir}/{name}.dat"), &t.data).unwrap();
        }
    }
}
