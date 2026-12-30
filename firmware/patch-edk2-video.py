#!/usr/bin/env python3
"""Give edk2's CloudHv firmware the driver for a graphics card.

Cloud Hypervisor has no screen, so its firmware is built without a video
driver. A Caimanos machine started with `--display` has one: the "bochs
display" (vmm/src/device/display.rs). QemuVideoDxe is edk2's driver for it:
it reads the size the card's monitor prefers, makes a UEFI screen of it
(GOP), and the boot manager adds that screen to the firmware's consoles
beside the serial port. Windows has no driver of its own for the card and
needs none: it goes on drawing on the screen the firmware made.

A machine without the card is not touched: the driver finds nothing to
attach to.

Inserted by anchor so that it applies across edk2 versions.
Usage: patch-edk2-video.py <edk2 checkout>
"""
import pathlib
import sys

root = pathlib.Path(sys.argv[1]) / "OvmfPkg/CloudHv"
DRIVER = "OvmfPkg/QemuVideoDxe/QemuVideoDxe.inf"
# The text console that draws on a screen: already in the firmware, the
# video driver goes right before it in both files.
ANCHORS = {
    "CloudHvX64.dsc": "  MdeModulePkg/Universal/Console/GraphicsConsoleDxe/GraphicsConsoleDxe.inf {\n",
    "CloudHvX64.fdf": "INF  MdeModulePkg/Universal/Console/GraphicsConsoleDxe/GraphicsConsoleDxe.inf\n",
}
LINES = {
    "CloudHvX64.dsc": f"  {DRIVER}\n",
    "CloudHvX64.fdf": f"INF  {DRIVER}\n",
}

for name, anchor in ANCHORS.items():
    path = root / name
    raw = path.read_bytes().decode()
    crlf = "\r\n" in raw  # edk2 sources use CRLF; work on LF and restore on write
    text = raw.replace("\r\n", "\n")
    if DRIVER in text:
        print(f"{name}: already patched")
        continue
    if text.count(anchor) != 1:
        sys.exit(f"{path}: expected exactly one anchor, found {text.count(anchor)}")
    text = text.replace(anchor, LINES[name] + anchor)
    path.write_bytes((text.replace("\n", "\r\n") if crlf else text).encode())
    print(f"{name}: patched")
