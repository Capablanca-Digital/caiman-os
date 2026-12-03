# Installing from the ISO

The ISO installs a Caimán OS node on a blank disk. It is alpha software:
use it on a test machine.

**What has been tested:** the ISO inside a caiman-vmm virtual machine with
UEFI firmware, from boot to an installed node that reboots and powers off.

**What has not:** physical hardware, BIOS boot of the installed system, and
network cards that need a firmware file (the ISO carries none).

## Download and verify

Get `caiman-os-<version>-x86_64.iso` and its `.sha256` file from the
[latest release](https://github.com/Capablanca-Digital/caiman-os/releases/latest),
then:

```bash
sha256sum -c caiman-os-<version>-x86_64.iso.sha256
```

Do not use v1.4.0: its ISO did not install and was removed.

## Requirements

- x86_64 with VT-x or AMD-V enabled
- 4 GiB of memory or more
- A disk the installer may erase completely
- UEFI boot (BIOS boot loaders are installed too, but untested)

## Write it to a USB drive

```bash
dd if=caiman-os-<version>-x86_64.iso of=/dev/sdX bs=4M conv=fsync status=progress
```

`/dev/sdX` is the USB drive, not a partition of it. Everything on it is lost.

## Boot

The boot menu has two entries:

- **Install Caiman OS**
- **Caiman OS live**: runs from memory and changes nothing on the machine

Both start the same system. It runs entirely from memory and is already a
working node, so the USB drive can be removed once it is up. Output goes to
the screen and to the first serial port (115200 baud).

Every console shows *Press Enter to install from this console*. Press Enter
on the one you are sitting at.

## The installer

It asks, in this order:

1. **Disk.** Lists the disks it found. The one you choose is erased.
2. **Host name.** Default `caiman-node-01`.
3. **Administrator password.** At least 12 characters. It becomes the
   password of `root` on the console and of `admin` in the dashboard.
4. **SSH public key for root.** Optional. Root can log in over SSH with a
   key only, never with the password.
5. **Network.** The card to manage the node through, and either automatic
   addressing (DHCP) or a static address, gateway and DNS server.

It then shows a summary. Nothing is written until you type the name of the
disk to confirm; `no` cancels.

Installation copies the running system to the disk: a GPT partition table
with a BIOS boot partition, an EFI system partition and an ext4 root, and
GRUB for both UEFI and BIOS. It takes about a minute.

If a step fails the installer says which one and stops. The disk does not
boot in that state; fix the cause and run `caiman-install` again.

## After installation

Remove the install media and restart.

- **Dashboard:** `http://<node address>`. Sign in as `admin` with the
  administrator password. It is served without TLS.
- **Console:** log in as `root` with the same password.
- **API:** on the same address, under `/api`, `/auth` and `/health`.

With DHCP, the address is shown at the console login prompt.

The node runs Alpine Linux with OpenRC. Its services:

```bash
rc-status | grep -E "caiman|nginx|sshd"
```

### A first virtual machine

Fetch an unmodified cloud image:

```bash
caiman-fetch-image debian-12     # or debian-13, ubuntu-22.04, ubuntu-24.04
```

Then in the dashboard, **Create VM**, *Boot from: its own disk*, and pick
the image. Creating a virtual machine on a node installed from the ISO has
not been tested end to end yet.

## Trying the ISO without hardware

caiman-vmm takes one disk and has no CD-ROM drive, so the ISO is copied to
the start of the disk it will install to. The live system runs from memory,
which lets the installer overwrite the disk it booted from.

```bash
cp caiman-os-<version>-x86_64.iso /var/lib/caiman/iso-test.raw
truncate -s 20G /var/lib/caiman/iso-test.raw

stty raw -echo
caiman-vmm --firmware /var/lib/caiman/firmware/CLOUDHV.fd \
    --disk /var/lib/caiman/iso-test.raw \
    --mem-mib 4096 --cpus 2 --nested-virt --vm-id iso-test
stty sane
```

After the installer's restart the same virtual machine boots the installed
system.

## Building the ISO

On Ubuntu 24.04 or Debian, as root:

```bash
apt-get install -y musl-tools xorriso mtools cpio curl grub-pc-bin \
    grub-efi-amd64-bin grub-common build-essential nasm acpica-tools \
    uuid-dev python3 git
rustup target add x86_64-unknown-linux-musl

iso/scripts/build-iso.sh 1.4.1
```

The script builds the static binaries, the dashboard and the UEFI firmware,
and stops if any binary fails to start. `OUT` sets where the ISO is written
and `FIRMWARE_DIR` reuses firmware that is already built; both are described
at the top of the script.

Released ISOs are built by the `Build ISO` workflow. Before tagging a
version, run that workflow by hand, download the ISO it produces and install
it. v1.4.0 skipped that step and shipped binaries that crashed at start.
