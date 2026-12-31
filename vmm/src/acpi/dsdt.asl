/*
 * Caiman OS guest DSDT.
 *
 * Static: nothing here depends on the VM's shape (CPUs and interrupt
 * controllers are described by the MADT, built at runtime in mod.rs).
 *
 * The compiled table is embedded as DSDT_AML in mod.rs. After editing this
 * file, regenerate it and paste the bytes:
 *
 *     iasl -tc dsdt.asl      # writes dsdt.hex (C array) and dsdt.aml
 */
DefinitionBlock ("", "DSDT", 2, "CAIMAN", "CAIMANVM", 0x00000001)
{
    /* S5 (soft off). SLP_TYP value must match S5_SLP_TYP in device/platform.rs. */
    Name (_S5, Package (0x04) { 0x05, 0x05, Zero, Zero })

    Scope (_SB)
    {
        /*
         * PCI host bridge (config mechanism #1 at 0xCF8/0xCFC). With ACPI
         * enabled the guest only scans bus 0 if this device exists.
         * The 32-bit MMIO window starts at the device hole
         * (MMIO32_HOLE_START in kvm/memory.rs) and ends below the IOAPIC,
         * the same range edk2 hands out BARs from (MMIO32_WINDOW in
         * device/pci.rs). virtio-mmio at 0xD0000000 is inside it but never
         * coexists with PCI devices that have BARs.
         */
        Device (PCI0)
        {
            Name (_HID, EisaId ("PNP0A03"))
            Name (_UID, Zero)
            Name (_BBN, Zero)

            /*
             * INTA of each slot goes straight to a GSI, alternating between
             * 10 and 11. Must match intx_gsi() in device/pci.rs.
             */
            Name (_PRT, Package ()
            {
                Package () { 0x0001FFFF, Zero, Zero, 10 },
                Package () { 0x0002FFFF, Zero, Zero, 11 },
                Package () { 0x0003FFFF, Zero, Zero, 10 },
                Package () { 0x0004FFFF, Zero, Zero, 11 },
                Package () { 0x0005FFFF, Zero, Zero, 10 },
                Package () { 0x0006FFFF, Zero, Zero, 11 },
                Package () { 0x0007FFFF, Zero, Zero, 10 },
                Package () { 0x0008FFFF, Zero, Zero, 11 }
            })

            Name (_CRS, ResourceTemplate ()
            {
                WordBusNumber (ResourceProducer, MinFixed, MaxFixed, PosDecode,
                    0x0000, 0x0000, 0x00FF, 0x0000, 0x0100)
                IO (Decode16, 0x0CF8, 0x0CF8, 0x01, 0x08)
                WordIO (ResourceProducer, MinFixed, MaxFixed, PosDecode, EntireRange,
                    0x0000, 0x0000, 0x0CF7, 0x0000, 0x0CF8)
                WordIO (ResourceProducer, MinFixed, MaxFixed, PosDecode, EntireRange,
                    0x0000, 0x0D00, 0xFFFF, 0x0000, 0xF300)
                DWordMemory (ResourceProducer, PosDecode, MinFixed, MaxFixed, NonCacheable, ReadWrite,
                    0x00000000, 0xC0000000, 0xFBFFFFFF, 0x00000000, 0x3C000000)
            })

            /*
             * Legacy devices at fixed ports. Linux finds these without help, but
             * FreeBSD and Windows only attach a serial port (and so only offer a
             * console and a login on it) if ACPI declares one.
             *
             * They are children of PCI0 because their ports lie inside the I/O
             * range PCI0 claims in _CRS. As siblings they compete with the host
             * bridge for those ports; Windows then leaves the bridge unstarted
             * and never scans the bus (INACCESSIBLE_BOOT_DEVICE).
             */
            Device (COM1)
            {
                Name (_HID, EisaId ("PNP0501"))
                Name (_UID, Zero)
                Name (_CRS, ResourceTemplate ()
                {
                    IO (Decode16, 0x03F8, 0x03F8, 0x01, 0x08)
                    IRQNoFlags () {4}
                })
            }

            Device (RTC)
            {
                Name (_HID, EisaId ("PNP0B00"))
                Name (_CRS, ResourceTemplate ()
                {
                    IO (Decode16, 0x0070, 0x0070, 0x01, 0x02)
                    IRQNoFlags () {8}
                })
            }

            /*
             * Keyboard and mouse (device/i8042.rs): only a machine with a
             * screen has them. INPT is 0x5A in the compiled table, a value
             * to be found by: mod.rs writes One there for a machine that
             * has them and Zero for one that has not (see `with_input`).
             */
            Name (INPT, 0x5A)

            Device (PS2K)
            {
                Name (_HID, EisaId ("PNP0303"))
                Method (_STA, 0, NotSerialized)
                {
                    If (INPT == One) { Return (0x0F) }
                    Return (Zero)
                }
                Name (_CRS, ResourceTemplate ()
                {
                    IO (Decode16, 0x0060, 0x0060, 0x01, 0x01)
                    IO (Decode16, 0x0064, 0x0064, 0x01, 0x01)
                    IRQNoFlags () {1}
                })
            }

            Device (PS2M)
            {
                Name (_HID, EisaId ("PNP0F13"))
                Method (_STA, 0, NotSerialized)
                {
                    If (INPT == One) { Return (0x0F) }
                    Return (Zero)
                }
                Name (_CRS, ResourceTemplate ()
                {
                    IRQNoFlags () {12}
                })
            }
        }
    }
}
