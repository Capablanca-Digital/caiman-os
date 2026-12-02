//! kvm/pvh.rs -- boot a firmware image through the PVH entry point.
//
// Instead of a Linux kernel the VMM loads a small firmware (Rust Hypervisor
// Firmware, or edk2 built for CloudHv) and lets it boot the disk: it finds
// the EFI system partition, runs the bootloader that is already there, and
// the bootloader picks its own kernel. Nothing about the guest OS has to be
// known up front, which is what makes an imported disk bootable as-is.
//
// PVH (Xen's "x86/HVM direct boot ABI") is the contract:
//   * the image is an ELF with a XEN_ELFNOTE_PHYS32_ENTRY note;
//   * entry is 32-bit protected mode, paging off, flat segments;
//   * EBX points to a struct hvm_start_info, which carries the memory map
//     and the ACPI RSDP.
// The vCPU state Vcpu::new() sets up for the Linux 32-bit entry already
// satisfies this; only the register carrying the pointer differs.

use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use tracing::info;

use super::loader::{KernelLoadOffset, KernelLoadResult};
use super::memory::GuestMemory;

/// All three live in conventional memory, which firmware leaves alone.
const START_INFO_ADDR: u64 = 0x6000;
const CMDLINE_ADDR: u64 = 0x6080;
const MEMMAP_ADDR: u64 = 0x7000;

const START_INFO_MAGIC: u32 = 0x336E_C578;
const XEN_ELFNOTE_PHYS32_ENTRY: u32 = 18;

const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;

struct Segment {
    kind: u32,
    offset: usize,
    paddr: u64,
    filesz: usize,
    memsz: u64,
}

fn u16_at(b: &[u8], o: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(b.get(o..o + 2).context("truncated ELF")?.try_into().unwrap()))
}
fn u32_at(b: &[u8], o: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(b.get(o..o + 4).context("truncated ELF")?.try_into().unwrap()))
}
fn u64_at(b: &[u8], o: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(b.get(o..o + 8).context("truncated ELF")?.try_into().unwrap()))
}

fn segments(image: &[u8]) -> Result<Vec<Segment>> {
    ensure!(image.get(0..4) == Some(b"\x7FELF"), "not an ELF file");
    ensure!(image.get(4) == Some(&2) && image.get(5) == Some(&1), "not a 64-bit little-endian ELF");
    // EM_X86_64, or EM_386: edk2 wraps its image in a 64-bit ELF header
    // marked i386, since PVH entry is 32-bit code.
    let machine = u16_at(image, 18)?;
    ensure!(machine == 62 || machine == 3, "not an x86 ELF (e_machine {machine})");
    let phoff = u64_at(image, 32)? as usize;
    let phentsize = u16_at(image, 54)? as usize;
    let phnum = u16_at(image, 56)? as usize;
    ensure!(phentsize >= 56, "unexpected ELF program header size");
    (0..phnum)
        .map(|i| {
            let ph = phoff + i * phentsize;
            Ok(Segment {
                kind: u32_at(image, ph)?,
                offset: u64_at(image, ph + 8)? as usize,
                paddr: u64_at(image, ph + 24)?,
                filesz: u64_at(image, ph + 32)? as usize,
                memsz: u64_at(image, ph + 40)?,
            })
        })
        .collect()
}

/// The 32-bit entry point from the PVH note, if the image has one.
fn pvh_entry(image: &[u8], segs: &[Segment]) -> Result<Option<u64>> {
    for seg in segs.iter().filter(|s| s.kind == PT_NOTE) {
        let notes = image.get(seg.offset..seg.offset + seg.filesz).context("ELF note segment out of bounds")?;
        let mut off = 0;
        while off + 12 <= notes.len() {
            let namesz = u32_at(notes, off)? as usize;
            let descsz = u32_at(notes, off + 4)? as usize;
            let kind = u32_at(notes, off + 8)?;
            let name = off + 12;
            let desc = name + ((namesz + 3) & !3); // name and desc are 4-byte aligned
            if kind == XEN_ELFNOTE_PHYS32_ENTRY && notes.get(name..name + namesz) == Some(b"Xen\0") {
                return Ok(Some(match descsz {
                    4 => u32_at(notes, desc)? as u64,
                    8 => u64_at(notes, desc)?,
                    n => bail!("PVH note with a {n}-byte entry point"),
                }));
            }
            off = desc + ((descsz + 3) & !3);
        }
    }
    Ok(None)
}

/// Load a PVH firmware image and write the start info it will be handed.
pub fn load_firmware(mem: &GuestMemory, path: &Path, acpi_rsdp: u64) -> Result<KernelLoadResult> {
    let image = std::fs::read(path).with_context(|| format!("reading firmware {}", path.display()))?;
    let segs = segments(&image).with_context(|| format!("parsing firmware {}", path.display()))?;
    let entry = pvh_entry(&image, &segs)?
        .with_context(|| format!("{} has no PVH entry note; it is not a PVH firmware", path.display()))?;
    ensure!(entry < 1 << 32, "PVH entry point above 4 GiB");

    let mut loaded = 0;
    for seg in segs.iter().filter(|s| s.kind == PT_LOAD) {
        let data = image.get(seg.offset..seg.offset + seg.filesz).context("ELF segment out of bounds")?;
        ensure!(seg.paddr + seg.memsz <= mem.lowmem_end(), "firmware segment does not fit in guest RAM");
        mem.write_slice(data, seg.paddr)
            .with_context(|| format!("loading firmware segment at {:#x}", seg.paddr))?;
        // The rest of memsz is .bss; guest RAM starts out zeroed.
        loaded += 1;
    }
    ensure!(loaded > 0, "firmware has no loadable segment");

    write_start_info(mem, acpi_rsdp)?;
    info!("Firmware {} loaded: PVH entry={entry:#x}, start info at {START_INFO_ADDR:#x}", path.display());

    Ok(KernelLoadResult {
        kernel_load: KernelLoadOffset { offset: entry },
        boot_params_addr: START_INFO_ADDR,
        pvh: true,
    })
}

/// struct hvm_start_info (version 1) plus its memory map.
fn write_start_info(mem: &GuestMemory, acpi_rsdp: u64) -> Result<()> {
    let map = mem.e820_map();

    let mut entries = Vec::with_capacity(map.len() * 24);
    for (addr, size, kind) in &map {
        entries.extend_from_slice(&addr.to_le_bytes());
        entries.extend_from_slice(&size.to_le_bytes());
        entries.extend_from_slice(&kind.to_le_bytes()); // same numbering as e820
        entries.extend_from_slice(&0u32.to_le_bytes());
    }

    let mut info = Vec::with_capacity(56);
    info.extend_from_slice(&START_INFO_MAGIC.to_le_bytes());
    info.extend_from_slice(&1u32.to_le_bytes()); // version: memory map present
    info.extend_from_slice(&0u32.to_le_bytes()); // flags
    info.extend_from_slice(&0u32.to_le_bytes()); // nr_modules
    info.extend_from_slice(&0u64.to_le_bytes()); // modlist_paddr
    info.extend_from_slice(&CMDLINE_ADDR.to_le_bytes());
    info.extend_from_slice(&acpi_rsdp.to_le_bytes());
    info.extend_from_slice(&MEMMAP_ADDR.to_le_bytes());
    info.extend_from_slice(&(map.len() as u32).to_le_bytes());
    info.extend_from_slice(&0u32.to_le_bytes()); // reserved

    mem.write_slice(&info, START_INFO_ADDR).context("writing hvm_start_info")?;
    mem.write_slice(&[0], CMDLINE_ADDR).context("writing empty command line")?;
    mem.write_slice(&entries, MEMMAP_ADDR).context("writing PVH memory map")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smallest ELF that looks like a PVH firmware: one PT_LOAD at 1 MiB
    /// holding the headers, the note and `payload`, plus a PT_NOTE.
    fn fake_firmware(entry: u64, payload: &[u8], with_note: bool) -> Vec<u8> {
        let note_off = 64 + 2 * 56;
        let mut note = Vec::new();
        if with_note {
            note.extend_from_slice(&4u32.to_le_bytes());
            note.extend_from_slice(&8u32.to_le_bytes());
            note.extend_from_slice(&XEN_ELFNOTE_PHYS32_ENTRY.to_le_bytes());
            note.extend_from_slice(b"Xen\0");
            note.extend_from_slice(&entry.to_le_bytes());
        }
        let total = note_off + note.len() + payload.len();

        let mut f = vec![0u8; 64];
        f[0..4].copy_from_slice(b"\x7FELF");
        f[4] = 2; // 64-bit
        f[5] = 1; // little endian
        f[18..20].copy_from_slice(&62u16.to_le_bytes());
        f[32..40].copy_from_slice(&64u64.to_le_bytes()); // phoff
        f[54..56].copy_from_slice(&56u16.to_le_bytes()); // phentsize
        f[56..58].copy_from_slice(&2u16.to_le_bytes()); // phnum
        let mut ph = |kind: u32, offset: u64, paddr: u64, filesz: u64, memsz: u64| {
            let mut p = vec![0u8; 56];
            p[0..4].copy_from_slice(&kind.to_le_bytes());
            p[8..16].copy_from_slice(&offset.to_le_bytes());
            p[24..32].copy_from_slice(&paddr.to_le_bytes());
            p[32..40].copy_from_slice(&filesz.to_le_bytes());
            p[40..48].copy_from_slice(&memsz.to_le_bytes());
            f.extend_from_slice(&p);
        };
        ph(PT_LOAD, 0, 0x10_0000, total as u64, total as u64 + 0x1000);
        ph(PT_NOTE, note_off as u64, 0x10_0000 + note_off as u64, note.len() as u64, note.len() as u64);
        f.extend_from_slice(&note);
        f.extend_from_slice(payload);
        f
    }

    fn write_tmp(name: &str, data: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("caiman-pvh-{}-{name}", std::process::id()));
        std::fs::write(&p, data).unwrap();
        p
    }

    #[test]
    fn loads_the_image_and_describes_the_machine() {
        let mem = GuestMemory::alloc(8192, false).unwrap();
        let path = write_tmp("ok", &fake_firmware(0x10_1234, b"firmware code", true));
        let r = load_firmware(&mem, &path, 0xE0000).unwrap();
        std::fs::remove_file(&path).ok();

        assert!(r.pvh);
        assert_eq!(r.kernel_load.offset, 0x10_1234);
        assert_eq!(r.boot_params_addr, START_INFO_ADDR);
        // The image is in guest RAM at its physical address.
        assert_eq!(mem.read_slice(0x10_0000, 4).unwrap(), b"\x7FELF");
        let payload_at = 0x10_0000 + 64 + 2 * 56 + 24;
        assert_eq!(mem.read_slice(payload_at, 13).unwrap(), b"firmware code");

        let si = mem.read_slice(START_INFO_ADDR, 56).unwrap();
        assert_eq!(u32_at(&si, 0).unwrap(), START_INFO_MAGIC);
        assert_eq!(u32_at(&si, 4).unwrap(), 1);
        assert_eq!(u64_at(&si, 32).unwrap(), 0xE0000); // rsdp_paddr
        let (map_addr, n) = (u64_at(&si, 40).unwrap(), u32_at(&si, 48).unwrap() as usize);
        // The command line pointer must be dereferenceable (empty string).
        assert_eq!(mem.read_slice(u64_at(&si, 24).unwrap(), 1).unwrap(), [0]);

        // Memory map: RAM below the hole and above 4 GiB, BIOS area reserved.
        let map = mem.read_slice(map_addr, n * 24).unwrap();
        let entry = |i: usize| (u64_at(&map, i * 24).unwrap(), u64_at(&map, i * 24 + 8).unwrap(), u32_at(&map, i * 24 + 16).unwrap());
        let all: Vec<_> = (0..n).map(entry).collect();
        assert!(all.contains(&(0x10_0000, 0xC000_0000 - 0x10_0000, 1)));
        assert!(all.contains(&(0x1_0000_0000, (8192u64 << 20) - 0xC000_0000, 1)));
        assert!(all.contains(&(0xA_0000, 0x6_0000, 2)));
    }

    #[test]
    fn accepts_the_header_edk2_generates() {
        // 64-bit ELF marked EM_386, with a 4-byte entry in the note.
        let mut image = fake_firmware(0, b"edk2", false);
        image[18..20].copy_from_slice(&3u16.to_le_bytes());
        let note_off = image.len();
        for v in [4u32, 4, XEN_ELFNOTE_PHYS32_ENTRY] {
            image.extend_from_slice(&v.to_le_bytes());
        }
        image.extend_from_slice(b"Xen\0");
        image.extend_from_slice(&0x004F_FFD0u32.to_le_bytes());
        // Point the PT_NOTE program header (the second one) at it.
        let ph = 64 + 56;
        image[ph + 8..ph + 16].copy_from_slice(&(note_off as u64).to_le_bytes());
        image[ph + 32..ph + 40].copy_from_slice(&20u64.to_le_bytes());

        let mem = GuestMemory::alloc(64, false).unwrap();
        let path = write_tmp("edk2", &image);
        let r = load_firmware(&mem, &path, 0xE0000).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(r.kernel_load.offset, 0x004F_FFD0);
    }

    #[test]
    fn rejects_images_that_are_not_pvh_firmware() {
        let mem = GuestMemory::alloc(64, false).unwrap();
        let no_note = write_tmp("nonote", &fake_firmware(0, b"x", false));
        let err = load_firmware(&mem, &no_note, 0).err().unwrap().to_string();
        assert!(err.contains("no PVH entry note"), "{err}");
        std::fs::remove_file(&no_note).ok();

        let bzimage = write_tmp("bz", b"MZ this is a kernel, not an ELF");
        assert!(load_firmware(&mem, &bzimage, 0).is_err());
        std::fs::remove_file(&bzimage).ok();
    }

    /// Against the real thing, when available:
    ///   CAIMAN_FW=/path/to/hypervisor-fw cargo test -p caiman-vmm real_firmware -- --ignored
    #[test]
    #[ignore]
    fn real_firmware() {
        let path = std::env::var("CAIMAN_FW").expect("set CAIMAN_FW");
        let mem = GuestMemory::alloc(512, false).unwrap();
        let r = load_firmware(&mem, Path::new(&path), 0xE0000).unwrap();
        println!("entry {:#x}", r.kernel_load.offset);
        assert!(r.kernel_load.offset >= 0x10_0000);
    }
}
