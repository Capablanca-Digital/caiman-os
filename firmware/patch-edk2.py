#!/usr/bin/env python3
"""Make edk2's CloudHv firmware stop offering EFI_MEMORY_ATTRIBUTE_PROTOCOL.

Old shim builds (RHEL 8 family) misuse the protocol and jump into memory they
have just marked non-executable; the guest dies with a page fault before GRUB.
Upstream OVMF can drop the protocol at run time through QEMU's fw_cfg, which
CloudHv does not have, so the compat build drops it unconditionally.

The change is inserted by anchor instead of shipped as a diff so that it
applies across edk2 versions. Usage: patch-edk2.py <edk2 checkout>
"""
import pathlib
import sys

root = pathlib.Path(sys.argv[1]) / "OvmfPkg/Library/PlatformBootManagerLib"
MARK = "CaimanUninstallMemAttrProtocol"

FUNC = r'''
#include <Protocol/MemoryAttribute.h>

/**
  Caiman compat build: remove EFI_MEMORY_ATTRIBUTE_PROTOCOL before any OS
  loader runs, as a workaround for shim builds that misuse it.
**/
STATIC
VOID
CaimanUninstallMemAttrProtocol (
  VOID
  )
{
  EFI_STATUS  Status;
  EFI_HANDLE  Handle;
  UINTN       Size;
  VOID        *Interface;

  Size   = sizeof (Handle);
  Status = gBS->LocateHandle (
                  ByProtocol,
                  &gEfiMemoryAttributeProtocolGuid,
                  NULL,
                  &Size,
                  &Handle
                  );
  if (EFI_ERROR (Status)) {
    return;
  }

  Status = gBS->HandleProtocol (
                  Handle,
                  &gEfiMemoryAttributeProtocolGuid,
                  &Interface
                  );
  if (EFI_ERROR (Status)) {
    return;
  }

  Status = gBS->UninstallProtocolInterface (
                  Handle,
                  &gEfiMemoryAttributeProtocolGuid,
                  Interface
                  );
  DEBUG ((DEBUG_INFO, "Caiman: memory attribute protocol removed: %r\n", Status));
}
'''


def read(path):
    # edk2 sources use CRLF line endings; work on LF and restore them on write.
    raw = path.read_bytes().decode()
    return raw.replace("\r\n", "\n"), "\r\n" in raw


def write(path, text, crlf):
    path.write_bytes((text.replace("\n", "\r\n") if crlf else text).encode())


def edit(path, anchor, replacement):
    text, crlf = read(path)
    if MARK in text or "gEfiMemoryAttributeProtocolGuid" in text:
        print(f"{path.name}: already patched")
        return
    if text.count(anchor) != 1:
        sys.exit(f"{path}: expected exactly one {anchor!r}, found {text.count(anchor)}")
    write(path, text.replace(anchor, replacement), crlf)
    print(f"{path.name}: patched")


c = root / "BdsPlatform.c"
src, _ = read(c)
if MARK not in src:
    # The function goes right after the last #include, the call right before
    # the boot logo, i.e. once the console is up and before boot options run.
    last_include = [l for l in src.splitlines() if l.startswith("#include")][-1]
    edit(c, last_include + "\n", last_include + "\n" + FUNC)
    edit_text, crlf = read(c)
    call = "  BootLogoEnableLogo ();"
    if edit_text.count(call) != 1:
        sys.exit(f"{c}: expected exactly one BootLogoEnableLogo call")
    write(c, edit_text.replace(call, "  CaimanUninstallMemAttrProtocol ();\n\n" + call), crlf)
    print("BdsPlatform.c: call inserted")
else:
    print("BdsPlatform.c: already patched")

inf = root / "PlatformBootManagerLib.inf"
edit(inf, "[Protocols]\n", "[Protocols]\n  gEfiMemoryAttributeProtocolGuid\n")
