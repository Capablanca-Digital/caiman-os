#!/usr/bin/env python3
"""Make edk2's CloudHv firmware pass the hypervisor's FACS on to the guest.

CloudHvAcpi.c reinstalls the tables listed in the XSDT and then the DSDT, but
never the FACS that the FADT points at. edk2 rewrites the FADT it hands to the
OS with the tables it knows about, so the guest sees FIRMWARE_CTRL = 0. Linux
only warns about that; Windows refuses to start ACPI and stops with
ACPI_BIOS_ERROR (0xA5, parameters 0x11, 0x3).

Cloud Hypervisor itself describes a hardware-reduced platform, where the FACS
is optional, which is why upstream does not need this. Caiman's platform is
not hardware-reduced.

Inserted by anchor so that it applies across edk2 versions.
Usage: patch-edk2-facs.py <edk2 checkout>
"""
import pathlib
import sys

path = pathlib.Path(sys.argv[1]) / "OvmfPkg/AcpiPlatformDxe/CloudHvAcpi.c"
MARK = "CaimanFacs"

# End of the XSDT walk in InstallCloudHvTables: Fadt2Table still points at the
# hypervisor's own FADT, not at edk2's copy.
ANCHOR = """  } else {
    return EFI_NOT_FOUND;
  }
"""

CODE = r"""
  //
  // Caiman: install the FACS the hypervisor's FADT points at. Without it the
  // FADT published to the OS has no FIRMWARE_CTRL and Windows will not boot.
  //
  if (Fadt2Table != NULL) {
    EFI_ACPI_2_0_FIRMWARE_ACPI_CONTROL_STRUCTURE  *CaimanFacs;

    CaimanFacs = (VOID *)(UINTN)Fadt2Table->XFirmwareCtrl;
    if (CaimanFacs == NULL) {
      CaimanFacs = (VOID *)(UINTN)Fadt2Table->FirmwareCtrl;
    }

    if ((CaimanFacs != NULL) &&
        (CaimanFacs->Signature == EFI_ACPI_2_0_FIRMWARE_ACPI_CONTROL_STRUCTURE_SIGNATURE))
    {
      Status = AcpiProtocol->InstallAcpiTable (
                               AcpiProtocol,
                               CaimanFacs,
                               CaimanFacs->Length,
                               &TableHandle
                               );
      if (EFI_ERROR (Status)) {
        ASSERT_EFI_ERROR (Status);
        return Status;
      }
    }
  }
"""

raw = path.read_bytes().decode()
crlf = "\r\n" in raw  # edk2 sources use CRLF; work on LF and restore on write
text = raw.replace("\r\n", "\n")
if MARK in text:
    print(f"{path.name}: already patched")
    sys.exit(0)
if text.count(ANCHOR) != 1:
    sys.exit(f"{path}: expected exactly one anchor, found {text.count(ANCHOR)}")
text = text.replace(ANCHOR, ANCHOR + CODE)
path.write_bytes((text.replace("\n", "\r\n") if crlf else text).encode())
print(f"{path.name}: patched")
