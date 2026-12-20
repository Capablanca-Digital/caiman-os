#!/usr/bin/env bash
# Build the Caimanos installer ISO.
#
#   sudo iso/scripts/build-iso.sh [version]
#
# The ISO boots a complete Caimanos node from RAM: an Alpine Linux system
# with a bare-metal kernel, the Caimanos binaries (static, so they run on
# Alpine's musl), the dashboard, and the UEFI firmware VMs boot with. The
# installer copies that same running system to a disk, so what is tested live
# is what gets installed, and installing needs neither the ISO mounted nor a
# network.
#
# Needs, on the build host (x86_64, as root):
#   - Rust with the x86_64-unknown-linux-musl target, and musl-gcc
#   - xorriso, mtools, cpio, curl, and GRUB's BIOS and EFI modules
#   - to build the firmware (unless FIRMWARE_DIR already has it):
#     gcc g++ make nasm iasl python3 git and the libuuid headers
#
#   Debian/Ubuntu:
#     apt-get install -y musl-tools xorriso mtools cpio curl grub-pc-bin \
#         grub-efi-amd64-bin grub-common build-essential nasm acpica-tools \
#         uuid-dev python3 git
#     rustup target add x86_64-unknown-linux-musl
#
# Environment:
#   FIRMWARE_DIR   directory holding CAIMAN-UEFI.fd and CAIMAN-UEFI-compat.fd;
#                  whichever is missing is built with firmware/build-cloudhv.sh
#   WORK           scratch directory (default /var/tmp/caiman-iso-build)
#   OUT            where the ISO is written (default: current directory)
#   ALPINE_BRANCH  Alpine release branch (default v3.21)
set -euo pipefail

VERSION=${1:-dev}
ARCH=x86_64
ALPINE_BRANCH=${ALPINE_BRANCH:-v3.21}
ALPINE_MIRROR=${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}
WORK=${WORK:-/var/tmp/caiman-iso-build}
OUT=${OUT:-$PWD}
TARGET=x86_64-unknown-linux-musl

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
ISO_DIR=$REPO/iso
ROOTFS=$WORK/rootfs
ISO_ROOT=$WORK/iso
ISO_NAME=caiman-os-$VERSION-$ARCH.iso

step() { printf '\n== %s\n' "$1"; }
ok()   { printf '   ok: %s\n' "$1"; }
die()  { printf '   error: %s\n' "$1" >&2; exit 1; }

[[ $EUID -eq 0 ]] || die "run as root (it creates device nodes and a chroot)"
[[ $(uname -m) == x86_64 ]] || die "the build host must be x86_64"

# ---------------------------------------------------------------------------
step "Checking tools"

GRUB_MKRESCUE=$(command -v grub-mkrescue || command -v grub2-mkrescue || true)
missing=()
for tool in curl cpio gzip tar xorriso mformat sha256sum cargo musl-gcc; do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
[[ -n $GRUB_MKRESCUE ]] || missing+=("grub-mkrescue")
(( ${#missing[@]} == 0 )) || die "missing tools: ${missing[*]} (see the header of this script)"

# grub-mkrescue silently builds an ISO for only the platforms whose modules
# it finds; insist on both so the ISO boots on BIOS and on UEFI machines.
GRUB_LIB=""
for d in /usr/lib/grub /usr/lib64/grub /usr/share/grub2 /usr/lib/grub2; do
    [[ -d $d/x86_64-efi && -d $d/i386-pc ]] && GRUB_LIB=$d && break
done
[[ -n $GRUB_LIB ]] || die "GRUB modules for i386-pc and x86_64-efi not found (grub-pc-bin and grub-efi-amd64-bin)"

rustup target list --installed 2>/dev/null | grep -qx "$TARGET" \
    || die "Rust target $TARGET is not installed: rustup target add $TARGET"
ok "tools present, GRUB modules in $GRUB_LIB"

# ---------------------------------------------------------------------------
step "Building Caimanos binaries (static, $TARGET)"

# What a node needs to run VMs. The other workspace members are not part of
# the installed system yet.
BINARIES=(caiman-vmm caiman-api caiman-cni)
PACKAGES=()
for b in "${BINARIES[@]}"; do PACKAGES+=(-p "$b"); done

(
    cd "$REPO"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=musl-gcc
    export CC_x86_64_unknown_linux_musl=musl-gcc
    # Without crt-static a "musl" binary can still be dynamically linked.
    # relocation-model=static asks for a plain static executable instead of
    # a static PIE: the v1.4.0 ISO built on Ubuntu 22.04 carried binaries
    # that crashed at start, and the musl-gcc wrapper of older musl-tools
    # is known not to link static PIEs correctly.
    export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C relocation-model=static"
    cargo build --release --target "$TARGET" "${PACKAGES[@]}"
)
BIN_DIR=$REPO/target/$TARGET/release
for b in "${BINARIES[@]}"; do
    [[ -x $BIN_DIR/$b ]] || die "$b was not built"
    # A dynamically linked binary names its interpreter; Alpine has no glibc
    # loader, so such a binary would not start on the node.
    if grep -aq '/lib64/ld-linux' "$BIN_DIR/$b"; then
        die "$b is linked against glibc and would not run on Alpine"
    fi
    # Static binaries run on the build host too. One that dies from a
    # signal here (v1.4.0: all three, segmentation fault) would die the same
    # way on the node, and the installer would fail halfway.
    rc=0
    # The time limit is a guard: a binary that ignored --version and started
    # serving would otherwise hang the build.
    timeout 20 "$BIN_DIR/$b" --version </dev/null >/dev/null 2>&1 || rc=$?
    (( rc == 0 )) || die "$b --version failed (status $rc; 124 = did not exit, 139 = crash); refusing to build an ISO around it"
    ok "$b ($(du -h "$BIN_DIR/$b" | cut -f1))"
done

# ---------------------------------------------------------------------------
step "UEFI firmware for guests"

FIRMWARE_DIR=${FIRMWARE_DIR:-$WORK/firmware}
mkdir -p "$FIRMWARE_DIR"
for variant in stock compat; do
    case $variant in stock) fw=CAIMAN-UEFI.fd ;; compat) fw=CAIMAN-UEFI-compat.fd ;; esac
    if [[ ! -s $FIRMWARE_DIR/$fw ]]; then
        echo "   building $fw (this takes several minutes)"
        (cd "$FIRMWARE_DIR" && WORK="$WORK/edk2" OUT="$FIRMWARE_DIR" "$REPO/firmware/build-cloudhv.sh" "$variant")
    fi
    [[ -s $FIRMWARE_DIR/$fw ]] || die "$fw is missing"
    ok "$fw"
done

# ---------------------------------------------------------------------------
step "Alpine root filesystem ($ALPINE_BRANCH)"

DASHBOARD=$REPO/caiman-ui/dist
[[ -f $DASHBOARD/index.html ]] || die "dashboard bundle not found in caiman-ui/dist"

cleanup() {
    for m in dev/pts dev proc sys; do
        mountpoint -q "$ROOTFS/$m" 2>/dev/null && umount -l "$ROOTFS/$m" || true
    done
}
trap cleanup EXIT
cleanup
rm -rf "$ROOTFS" "$ISO_ROOT"
mkdir -p "$ROOTFS" "$ISO_ROOT/boot/grub" "$WORK/dl"

# The release index names the current point release and its checksum.
RELEASES=$ALPINE_MIRROR/$ALPINE_BRANCH/releases/$ARCH
curl -fsSL -o "$WORK/dl/latest-releases.yaml" "$RELEASES/latest-releases.yaml"
read -r MINIROOTFS MINIROOTFS_SHA < <(awk '
    /^-/                      { file = ""; sha = "" }
    /^[ ]+file:/              { file = $2 }
    /^[ ]+sha256:/            { sha = $2 }
    file ~ /^alpine-minirootfs-/ && sha != "" { print file, sha; exit }
' "$WORK/dl/latest-releases.yaml")
[[ -n ${MINIROOTFS:-} && -n ${MINIROOTFS_SHA:-} ]] || die "could not find the minirootfs in latest-releases.yaml"
if ! echo "$MINIROOTFS_SHA  $WORK/dl/$MINIROOTFS" | sha256sum -c --status 2>/dev/null; then
    curl -fsSL -o "$WORK/dl/$MINIROOTFS" "$RELEASES/$MINIROOTFS"
    echo "$MINIROOTFS_SHA  $WORK/dl/$MINIROOTFS" | sha256sum -c --status || die "checksum mismatch for $MINIROOTFS"
fi
tar -xzf "$WORK/dl/$MINIROOTFS" -C "$ROOTFS"
ok "$MINIROOTFS (checksum verified)"

cp /etc/resolv.conf "$ROOTFS/etc/resolv.conf"
printf '%s\n' "$ALPINE_MIRROR/$ALPINE_BRANCH/main" "$ALPINE_MIRROR/$ALPINE_BRANCH/community" \
    > "$ROOTFS/etc/apk/repositories"

mount -t proc proc "$ROOTFS/proc"
mount -t sysfs sys "$ROOTFS/sys"
mount --bind /dev "$ROOTFS/dev"
mount --bind /dev/pts "$ROOTFS/dev/pts"

# linux-firmware-none first: it satisfies the kernel's firmware dependency
# without pulling in several hundred megabytes of blobs. Cards that need
# firmware to work are a known gap of this image.
chroot "$ROOTFS" /sbin/apk add --no-cache --quiet linux-firmware-none
chroot "$ROOTFS" /sbin/apk add --no-cache --quiet \
    alpine-base openrc busybox-openrc busybox-mdev-openrc \
    linux-lts mkinitfs kmod \
    bash tar xz util-linux parted e2fsprogs dosfstools \
    grub grub-efi grub-bios \
    iproute2 iptables nftables conntrack-tools openssh chrony curl ca-certificates nginx
ok "packages installed"

KVER=$(ls "$ROOTFS/lib/modules" | head -n1)
[[ -n $KVER && -f $ROOTFS/boot/vmlinuz-lts ]] || die "the kernel was not installed"
ok "kernel $KVER"

# ---------------------------------------------------------------------------
step "Caimanos system files"

install -d "$ROOTFS/usr/local/bin" "$ROOTFS/usr/local/sbin" "$ROOTFS/etc/caiman" \
    "$ROOTFS/var/lib/caiman"/{firmware,base-images,vms,kernels,ipam,disks} \
    "$ROOTFS/var/www/caiman-ui" "$ROOTFS/var/log/caiman"
for b in "${BINARIES[@]}"; do
    install -m 755 "$BIN_DIR/$b" "$ROOTFS/usr/local/bin/$b"
done
install -m 644 "$FIRMWARE_DIR/CAIMAN-UEFI.fd" "$FIRMWARE_DIR/CAIMAN-UEFI-compat.fd" \
    "$ROOTFS/var/lib/caiman/firmware/"
cp -r "$DASHBOARD"/. "$ROOTFS/var/www/caiman-ui/"

# Everything under iso/rootfs is copied over the root filesystem as is.
cp -a "$ISO_DIR/rootfs/." "$ROOTFS/"
install -m 755 "$ISO_DIR/installer/caiman-install.sh" "$ROOTFS/usr/local/sbin/caiman-install"
chmod 755 "$ROOTFS"/usr/local/sbin/* "$ROOTFS"/etc/init.d/caiman-*

echo "$VERSION" > "$ROOTFS/etc/caiman/version"
cat > "$ROOTFS/etc/os-release" <<EOF
NAME="Caimanos"
ID=caiman
ID_LIKE=alpine
VERSION_ID=$VERSION
PRETTY_NAME="Caimanos $VERSION"
HOME_URL="https://caimanos.com"
EOF
echo "caiman-live" > "$ROOTFS/etc/hostname"
printf 'Caimanos %s (\\n) (\\l)\n\n' "$VERSION" > "$ROOTFS/etc/issue"

# The kernel runs /init from an initramfs; this one is the whole system.
ln -sf /sbin/init "$ROOTFS/init"
: > "$ROOTFS/etc/fstab"

# Services. The live system and the installed one share these; the few that
# only make sense on a disk are enabled by the installer.
enable() { chroot "$ROOTFS" /sbin/rc-update add "$1" "$2" >/dev/null; }
for s in devfs dmesg mdev hwdrivers;          do enable "$s" sysinit; done
for s in modules sysctl hostname bootmisc syslog networking; do enable "$s" boot; done
enable caiman-host boot
for s in sshd chronyd nginx caiman-api;       do enable "$s" default; done
for s in killprocs savecache;                 do enable "$s" shutdown; done
rm -f "$ROOTFS/etc/nginx/http.d/default.conf"
ok "binaries, firmware, dashboard and services in place"

# ---------------------------------------------------------------------------
step "Packing the live system"

cleanup
rm -f "$ROOTFS/etc/resolv.conf"
rm -rf "$ROOTFS"/var/cache/apk/* "$ROOTFS"/tmp/*
# init needs a console before anything has mounted devtmpfs.
[[ -e $ROOTFS/dev/console ]] || mknod -m 600 "$ROOTFS/dev/console" c 5 1
[[ -e $ROOTFS/dev/null ]]    || mknod -m 666 "$ROOTFS/dev/null" c 1 3

cp "$ROOTFS/boot/vmlinuz-lts" "$ISO_ROOT/boot/vmlinuz"
(cd "$ROOTFS" && find . -print0 | cpio --null -o -H newc --quiet | gzip -6) > "$ISO_ROOT/boot/initramfs.gz"
ok "kernel $(du -h "$ISO_ROOT/boot/vmlinuz" | cut -f1), system image $(du -h "$ISO_ROOT/boot/initramfs.gz" | cut -f1)"

sed "s/@VERSION@/$VERSION/g" "$ISO_DIR/grub/grub.cfg" > "$ISO_ROOT/boot/grub/grub.cfg"

# ---------------------------------------------------------------------------
step "Creating the ISO"

mkdir -p "$OUT"
# One image for both: BIOS (El Torito and MBR) and UEFI (an EFI partition).
"$GRUB_MKRESCUE" --output="$OUT/$ISO_NAME" "$ISO_ROOT" -- -volid CAIMAN >"$WORK/mkrescue.log" 2>&1 \
    || { tail -n 20 "$WORK/mkrescue.log"; die "grub-mkrescue failed"; }
BOOT_REPORT=$(xorriso -indev "$OUT/$ISO_NAME" -report_el_torito plain 2>/dev/null || true)
grep -q 'UEFI' <<<"$BOOT_REPORT" || die "the ISO has no UEFI boot entry"
grep -q 'BIOS' <<<"$BOOT_REPORT" || die "the ISO has no BIOS boot entry"

(cd "$OUT" && sha256sum "$ISO_NAME" > "$ISO_NAME.sha256")
ok "$OUT/$ISO_NAME ($(du -h "$OUT/$ISO_NAME" | cut -f1))"
echo
echo "Write it to a USB drive:  dd if=$ISO_NAME of=/dev/sdX bs=4M conv=fsync status=progress"
