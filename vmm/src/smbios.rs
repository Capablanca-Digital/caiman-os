//! SMBIOS tables: what the machine says about itself.
//!
//! Linux boots without them ("DMI not present or invalid"), but they are how
//! a guest learns its manufacturer, model, serial number and UUID. Windows,
//! inventory and licensing tools, and cloud-init's platform detection all
//! read them.
//!
//! The 64-bit entry point goes at 0xF0000, the one address that works for
//! both boot paths: a directly booted kernel scans 0xF0000-0xFFFFF for the
//! `_SM3_` anchor, and edk2's CloudHv platform reads its entry point from
//! exactly that address and republishes the tables to the OS.

use anyhow::{Context, Result};

use crate::kvm::memory::GuestMemory;

pub const SMBIOS_BASE: u64 = 0xF_0000;
const ENTRY_POINT_LEN: usize = 24;
/// Everything must stay inside the BIOS area, which the memory map reserves.
const SMBIOS_LIMIT: u64 = 0x10_0000;

pub const MANUFACTURER: &str = "Capablanca Digital";
pub const PRODUCT: &str = "Caiman VM";

/// What identifies one VM.
pub struct Identity<'a> {
    pub uuid: [u8; 16],
    pub serial: &'a str,
}

/// One SMBIOS structure: the formatted area followed by its strings.
struct Structure {
    kind: u8,
    handle: u16,
    fields: Vec<u8>,
    strings: Vec<String>,
}

impl Structure {
    fn new(kind: u8, handle: u16) -> Self {
        Self { kind, handle, fields: Vec::new(), strings: Vec::new() }
    }

    fn byte(mut self, v: u8) -> Self {
        self.fields.push(v);
        self
    }

    fn word(mut self, v: u16) -> Self {
        self.fields.extend_from_slice(&v.to_le_bytes());
        self
    }

    fn dword(mut self, v: u32) -> Self {
        self.fields.extend_from_slice(&v.to_le_bytes());
        self
    }

    fn qword(mut self, v: u64) -> Self {
        self.fields.extend_from_slice(&v.to_le_bytes());
        self
    }

    fn bytes(mut self, v: &[u8]) -> Self {
        self.fields.extend_from_slice(v);
        self
    }

    /// A string field holds the 1-based index of its text; 0 means "none".
    fn string(mut self, text: &str) -> Self {
        // NUL ends a string and the set is ASCII; anything else is dropped.
        let clean: String = text.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').collect();
        if clean.is_empty() {
            self.fields.push(0);
        } else {
            self.strings.push(clean);
            self.fields.push(self.strings.len() as u8);
        }
        self
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.kind);
        out.push((4 + self.fields.len()) as u8);
        out.extend_from_slice(&self.handle.to_le_bytes());
        out.extend_from_slice(&self.fields);
        for s in &self.strings {
            out.extend_from_slice(s.as_bytes());
            out.push(0);
        }
        // The string set ends with an extra NUL; an empty set is two NULs.
        out.push(0);
        if self.strings.is_empty() {
            out.push(0);
        }
    }
}

/// SMBIOS stores the first three UUID fields little-endian.
fn uuid_wire(uuid: &[u8; 16]) -> [u8; 16] {
    let mut w = *uuid;
    w[0..4].reverse();
    w[4..6].reverse();
    w[6..8].reverse();
    w
}

fn structures(id: &Identity) -> Vec<Structure> {
    let version = env!("CARGO_PKG_VERSION");
    vec![
        // Type 0: firmware.
        Structure::new(0, 0x0000)
            .string(MANUFACTURER)
            .string(version)
            .word(0) // BIOS starting segment: not applicable
            .string("01/01/2026")
            .byte(0) // ROM size: not applicable
            .qword(1 << 3) // characteristics: "not supported"
            .byte(0x01) // extension 1: ACPI
            .byte(0x18) // extension 2: UEFI, and this is a virtual machine
            .byte(0)
            .byte(0) // firmware release
            .byte(0xFF)
            .byte(0xFF), // no embedded controller
        // Type 1: the system.
        Structure::new(1, 0x0100)
            .string(MANUFACTURER)
            .string(PRODUCT)
            .string(version)
            .string(id.serial)
            .bytes(&uuid_wire(&id.uuid))
            .byte(6) // wake-up type: power switch
            .string("")
            .string("Virtual Machine"),
        // Type 3: the enclosure, which firmware and Windows expect to exist.
        Structure::new(3, 0x0300)
            .string(MANUFACTURER)
            .byte(1) // type: other
            .string("")
            .string("")
            .string("")
            .byte(3)
            .byte(3)
            .byte(3) // boot-up, power supply, thermal state: safe
            .byte(3) // security: none
            .dword(0)
            .byte(0)
            .byte(0) // height, power cords: unspecified
            .byte(0)
            .byte(0) // no contained elements
            .string(""),
        // Type 127: end of table.
        Structure::new(127, 0x7F00),
    ]
}

/// The entry point followed by the structure table, as laid out from
/// `SMBIOS_BASE`.
pub fn build(id: &Identity) -> Vec<u8> {
    let mut table = Vec::new();
    for s in structures(id) {
        s.encode(&mut table);
    }

    let mut out = vec![0u8; ENTRY_POINT_LEN];
    out[0..5].copy_from_slice(b"_SM3_");
    out[6] = ENTRY_POINT_LEN as u8;
    out[7] = 3; // SMBIOS 3.2
    out[8] = 2;
    out[9] = 0; // docrev
    out[10] = 1; // entry point revision
    out[12..16].copy_from_slice(&(table.len() as u32).to_le_bytes());
    out[16..24].copy_from_slice(&(SMBIOS_BASE + ENTRY_POINT_LEN as u64).to_le_bytes());
    out[5] = 0u8.wrapping_sub(out.iter().fold(0u8, |a, b| a.wrapping_add(*b)));
    out.extend_from_slice(&table);
    out
}

pub fn install(mem: &GuestMemory, id: &Identity) -> Result<()> {
    let data = build(id);
    anyhow::ensure!(SMBIOS_BASE + data.len() as u64 <= SMBIOS_LIMIT, "SMBIOS tables do not fit");
    mem.write_slice(&data, SMBIOS_BASE).context("writing SMBIOS tables")
}

/// Parse `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`.
pub fn parse_uuid(text: &str) -> Result<[u8; 16], String> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    let groups: Vec<usize> = text.split('-').map(str::len).collect();
    if groups != [8, 4, 4, 4, 12] || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("{text:?} is not a UUID"));
    }
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    Ok(out)
}

/// A stable UUID for VMs started without one: derived from the id, marked as
/// a name-based (version 5 layout) UUID so it reads as valid.
pub fn uuid_from_id(vm_id: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (i, slot) in out.chunks_mut(8).enumerate() {
        for b in vm_id.bytes().chain([i as u8]) {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
        slot.copy_from_slice(&h.to_be_bytes());
    }
    out[6] = (out[6] & 0x0F) | 0x50;
    out[8] = (out[8] & 0x3F) | 0x80;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let uuid = parse_uuid("8da16933-5cb9-4653-93d3-de88bb526054").unwrap();
        build(&Identity { uuid, serial: "vm-4c043917" })
    }

    /// Walk the table the way an OS does: by declared length, then to the
    /// double NUL that ends each string set.
    fn walk(data: &[u8]) -> Vec<(u8, Vec<u8>, Vec<String>)> {
        let table = &data[ENTRY_POINT_LEN..];
        let mut out = Vec::new();
        let mut at = 0;
        while at < table.len() {
            let kind = table[at];
            let len = table[at + 1] as usize;
            let fields = table[at..at + len].to_vec();
            let mut s = at + len;
            let mut strings = Vec::new();
            while table[s] != 0 {
                let end = s + table[s..].iter().position(|b| *b == 0).unwrap();
                strings.push(String::from_utf8(table[s..end].to_vec()).unwrap());
                s = end + 1;
            }
            // Past the terminator: one NUL after the last string, two if none.
            at = s + if strings.is_empty() { 2 } else { 1 };
            out.push((kind, fields, strings));
        }
        assert_eq!(at, table.len(), "table ends exactly after the last structure");
        out
    }

    #[test]
    fn entry_point_is_consistent() {
        let d = sample();
        assert_eq!(&d[0..5], b"_SM3_");
        assert_eq!(d[..ENTRY_POINT_LEN].iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
        assert_eq!(u32::from_le_bytes(d[12..16].try_into().unwrap()) as usize, d.len() - ENTRY_POINT_LEN);
        assert_eq!(u64::from_le_bytes(d[16..24].try_into().unwrap()), SMBIOS_BASE + 24);
    }

    #[test]
    fn the_table_holds_firmware_system_chassis_and_end() {
        let s = walk(&sample());
        assert_eq!(s.iter().map(|x| x.0).collect::<Vec<_>>(), [0, 1, 3, 127]);
        // Declared lengths match the SMBIOS layouts these readers expect.
        assert_eq!(s[0].1.len(), 0x18);
        assert_eq!(s[1].1.len(), 0x1B);
        assert_eq!(s[2].1.len(), 0x16);
        assert_eq!(s[3].1.len(), 4);
    }

    #[test]
    fn system_information_identifies_the_vm() {
        let s = walk(&sample());
        let (_, fields, strings) = &s[1];
        assert_eq!(strings[fields[4] as usize - 1], MANUFACTURER);
        assert_eq!(strings[fields[5] as usize - 1], PRODUCT);
        assert_eq!(strings[fields[7] as usize - 1], "vm-4c043917");
        // 8da16933-5cb9-4653-...: first three fields byte-swapped on the wire.
        assert_eq!(&fields[8..16], &[0x33, 0x69, 0xa1, 0x8d, 0xb9, 0x5c, 0x53, 0x46]);
        assert_eq!(&fields[16..24], &[0x93, 0xd3, 0xde, 0x88, 0xbb, 0x52, 0x60, 0x54]);
        assert_eq!(fields[25], 0, "no SKU string");
    }

    #[test]
    fn firmware_information_says_virtual_machine() {
        let s = walk(&sample());
        assert_eq!(s[0].1[0x13] & 0x10, 0x10);
    }

    #[test]
    fn strings_cannot_break_the_table() {
        let d = build(&Identity { uuid: [0; 16], serial: "a\0b\nc\u{e9}" });
        let s = walk(&d);
        assert_eq!(s[1].2[s[1].1[7] as usize - 1], "abc");
    }

    #[test]
    fn uuids_are_parsed_strictly_and_derived_stably() {
        assert!(parse_uuid("8da16933-5cb9-4653-93d3-de88bb526054").is_ok());
        assert!(parse_uuid("8da169335cb9465393d3de88bb526054").is_err());
        assert!(parse_uuid("8da16933-5cb9-4653-93d3-de88bb52605z").is_err());
        assert_eq!(uuid_from_id("vm-1"), uuid_from_id("vm-1"));
        assert_ne!(uuid_from_id("vm-1"), uuid_from_id("vm-2"));
        assert_eq!(uuid_from_id("vm-1")[6] >> 4, 5);
    }
}

#[cfg(test)]
mod dump {
    use super::*;

    /// Writes the tables in dmidecode's dump layout (entry point at 0, table
    /// at 32) for checking with an independent decoder:
    /// CAIMAN_SMBIOS_OUT=/tmp/smbios.bin cargo test -p caiman-vmm dump_smbios -- --ignored
    /// dmidecode --from-dump /tmp/smbios.bin
    #[test]
    #[ignore]
    fn dump_smbios() {
        let out = std::env::var("CAIMAN_SMBIOS_OUT").expect("CAIMAN_SMBIOS_OUT");
        let uuid = parse_uuid("8da16933-5cb9-4653-93d3-de88bb526054").unwrap();
        let data = build(&Identity { uuid, serial: "vm-4c043917" });
        let mut file = vec![0u8; 32];
        file[..ENTRY_POINT_LEN].copy_from_slice(&data[..ENTRY_POINT_LEN]);
        file[16..24].copy_from_slice(&32u64.to_le_bytes());
        file[5] = 0;
        file[5] = 0u8.wrapping_sub(file[..ENTRY_POINT_LEN].iter().fold(0u8, |a, b| a.wrapping_add(*b)));
        file.extend_from_slice(&data[ENTRY_POINT_LEN..]);
        std::fs::write(out, file).unwrap();
    }
}
