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

# The size of the screen. The driver reads the size the card's monitor
# prefers and writes it where the text console looks for the size to use;
# in the CloudHv build those values are compiled into each driver apart, so
# what the video driver wrote, the console never saw, and the screen stayed
# at edk2's 800 x 600 (seen in the lab with Windows Server 2025). Declared
# here as values the drivers share, as OvmfPkgX64.dsc has them, and with the
# size the card prefers (display.rs, PREFERRED) for a start.
SIZES = "".join(
    f"  gEfiMdeModulePkgTokenSpaceGuid.{name}|{value}\n"
    for name, value in (
        ("PcdVideoHorizontalResolution", 1280),
        ("PcdVideoVerticalResolution", 800),
        ("PcdSetupVideoHorizontalResolution", 1280),
        ("PcdSetupVideoVerticalResolution", 800),
    )
)
SECTION = "[PcdsDynamicDefault]\n"
path = root / "CloudHvX64.dsc"
raw = path.read_bytes().decode()
crlf = "\r\n" in raw
text = raw.replace("\r\n", "\n")
if "PcdVideoHorizontalResolution" in text:
    print("CloudHvX64.dsc: screen size already set")
else:
    if text.count(SECTION) != 1:
        sys.exit(f"{path}: expected exactly one {SECTION.strip()}, found {text.count(SECTION)}")
    text = text.replace(SECTION, SECTION + SIZES)
    path.write_bytes((text.replace("\n", "\r\n") if crlf else text).encode())
    print("CloudHvX64.dsc: screen size set to 1280 x 800")
