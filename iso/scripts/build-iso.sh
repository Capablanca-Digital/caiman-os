#!/usr/bin/env bash
# Build the Caimanos installer ISO.
#
#   sudo iso/scripts/build-iso.sh [version]
#
# The ISO boots a complete Caimanos node from RAM: a minimal Debian 12
# system (the same base the clusters of the laboratory run on) with Debian's
# standard kernel, systemd, the tools Caimanos calls for stores (NFS, iSCSI,
# multipath, LVM, SCSI reservations) and for rules between machines
# (nftables, conntrack), the Caimanos binaries (static), and the UEFI
# firmware VMs boot with. The console is inside caiman-api. The installer
# copies that same running system to a disk, so what is tested live is what
# gets installed, and installing needs neither the ISO mounted nor a network.
#
# The system is kept small on purpose, and the build measures it: it fails
# if the ISO or the installed system pass the limits below.
#
# Needs, on the build host (x86_64, as root):
#   - Rust with the x86_64-unknown-linux-musl target, and musl-gcc
#   - debootstrap and the Debian archive keyring
#   - xorriso, mtools, cpio, zstd, curl, a C compiler and libpam, and GRUB's
#     BIOS and EFI modules
#   - to build the firmware (unless FIRMWARE_DIR already has it):
#     gcc g++ make nasm iasl python3 git and the libuuid headers
#
#   Debian/Ubuntu:
#     apt-get install -y musl-tools debootstrap debian-archive-keyring \
#         xorriso mtools cpio zstd curl grub-pc-bin grub-efi-amd64-bin \
#         grub-common build-essential libpam0g nasm acpica-tools uuid-dev \
#         python3 git
#     rustup target add x86_64-unknown-linux-musl
#
# Environment:
#   FIRMWARE_DIR    directory holding CAIMAN-UEFI.fd and CAIMAN-UEFI-compat.fd;
#                   whichever is missing is built with firmware/build-cloudhv.sh
#   WORK            scratch directory (default /var/tmp/caiman-iso-build)
#   OUT             where the ISO is written (default: current directory)
#   DEBIAN_SUITE    Debian release (default bookworm)
#   DEBIAN_MIRROR   Debian mirror (default http://deb.debian.org/debian)
#   MAX_ISO_MB      the build fails over this ISO size (default 600)
#   MAX_SYSTEM_MB   the build fails over this installed size (default 1500)
#   DRBD_VERSION    DRBD kernel module built into the system (default 9.3.5)
#   DRBD_SHA256     checksum its source must have
#   DRBD_URL        where its source is fetched from
set -euo pipefail

VERSION=${1:-dev}
ARCH=x86_64
DEBIAN_SUITE=${DEBIAN_SUITE:-bookworm}
DEBIAN_MIRROR=${DEBIAN_MIRROR:-http://deb.debian.org/debian}
DEBIAN_SECURITY=${DEBIAN_SECURITY:-http://security.debian.org/debian-security}
MAX_ISO_MB=${MAX_ISO_MB:-600}
MAX_SYSTEM_MB=${MAX_SYSTEM_MB:-1500}
WORK=${WORK:-/var/tmp/caiman-iso-build}
# Replicated volumes rest on DRBD 9; Debian's kernel carries 8.4. The module
# is built here against the kernel of the ISO.
DRBD_VERSION=${DRBD_VERSION:-9.3.5}
DRBD_SHA256=${DRBD_SHA256:-9153b96feb3c9e47ad3de31c2eb0f8b5f6ae0486ff6fcad55a3738cb75831ea1}
DRBD_URL=${DRBD_URL:-https://pkg.linbit.com/downloads/drbd/9/drbd-$DRBD_VERSION.tar.gz}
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
for tool in curl cpio zstd tar xorriso mformat sha256sum cargo musl-gcc cc debootstrap; do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
[[ -n $GRUB_MKRESCUE ]] || missing+=("grub-mkrescue")
(( ${#missing[@]} == 0 )) || die "missing tools: ${missing[*]} (see the header of this script)"

KEYRING=/usr/share/keyrings/debian-archive-keyring.gpg
[[ -s $KEYRING ]] || die "$KEYRING not found (package debian-archive-keyring): Debian's packages could not be verified"

# grub-mkrescue silently builds an ISO for only the platforms whose modules
# it finds; insist on both so the ISO boots on BIOS and on UEFI machines.
GRUB_LIB=""
for d in /usr/lib/grub /usr/lib64/grub /usr/share/grub2 /usr/lib/grub2; do
    [[ -d $d/x86_64-efi && -d $d/i386-pc ]] && GRUB_LIB=$d && break
done
[[ -n $GRUB_LIB ]] || die "GRUB modules for i386-pc and x86_64-efi not found (grub-pc-bin and grub-efi-amd64-bin)"

rustup target list --installed 2>/dev/null | grep -qx "$TARGET" \
    || die "Rust target $TARGET is not installed: rustup target add $TARGET"

# caiman-api carries the console inside it, so the bundle has to be there
# before the binaries are built.
[[ -f $REPO/caiman-ui/dist/index.html ]] || die "dashboard bundle not found in caiman-ui/dist"
ok "tools present, GRUB modules in $GRUB_LIB"

# ---------------------------------------------------------------------------
step "Building Caimanos binaries (static, $TARGET)"

# What a node runs: the monitor, the API with the console, the network
# plug-in and the command line. caiman-vault goes along, not enabled: it is
# for a machine of its own that keeps backups away from the cluster.
BINARIES=(caiman-vmm caiman-api caiman-cni caimanos caiman-vault)
PACKAGES=(-p caiman-vmm -p caiman-api -p caiman-cni -p caiman -p caiman-vault)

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
    # A static binary does not depend on the C library of the node, so the
    # same file runs whatever Debian release the node is on.
    if grep -aq '/lib64/ld-linux' "$BIN_DIR/$b"; then
        die "$b is dynamically linked; it has to be static"
    fi
    # Static binaries run on the build host too. One that dies from a
    # signal here (v1.4.0: all three, segmentation fault) would die the same
    # way on the node, and the installer would fail halfway.
    rc=0
    # The time limit is a guard: a binary that ignored the option and
    # started serving would otherwise hang the build.
    timeout 20 "$BIN_DIR/$b" --version </dev/null >/dev/null 2>&1 \
        || timeout 20 "$BIN_DIR/$b" --help </dev/null >/dev/null 2>&1 || rc=$?
    (( rc == 0 )) || die "$b does not start (status $rc; 124 = did not exit, 139 = crash); refusing to build an ISO around it"
    ok "$b ($(du -h "$BIN_DIR/$b" | cut -f1))"
done

# caiman-pam asks PAM for caiman-api, so it is linked against the system's
# libpam and is the one program here that is not static. It is tried inside
# the Debian system further down.
mkdir -p "$WORK"
cc -O2 -Wall -Wextra -o "$WORK/caiman-pam" "$REPO/pam/caiman-pam.c" -l:libpam.so.0 \
    || die "caiman-pam was not built"
ok "caiman-pam"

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
step "Debian root filesystem ($DEBIAN_SUITE, minimal)"

cleanup() {
    for m in dev/pts dev proc sys; do
        mountpoint -q "$ROOTFS/$m" 2>/dev/null && umount -l "$ROOTFS/$m" || true
    done
}
trap cleanup EXIT
cleanup
rm -rf "$ROOTFS" "$ISO_ROOT"
mkdir -p "$ROOTFS" "$ISO_ROOT/boot/grub"

# Only what Caimanos uses, one line a purpose. Nothing a package merely
# recommends is installed.
DEB_PACKAGES=(
    # the system itself
    systemd-sysv udev kmod dbus libpam-modules libpam-systemd
    # kernel and what boots it from a disk
    linux-image-amd64 initramfs-tools zstd
    grub-efi-amd64-bin grub-pc-bin grub2-common
    # firmware and microcode for the cards and processors of servers
    firmware-linux-free firmware-bnx2 firmware-bnx2x firmware-realtek
    firmware-misc-nonfree intel-microcode amd64-microcode
    # network of the node: addresses, the bridge of the site, time, SSH
    ifupdown isc-dhcp-client bridge-utils iproute2 wireguard-tools iputils-ping
    systemd-timesyncd openssh-server ca-certificates curl
    # networks and rules of the machines
    iptables nftables conntrack
    # stores: NFS, iSCSI with multipath, LVM on a LUN, SCSI reservations
    nfs-common open-iscsi multipath-tools sg3-utils lvm2
    # replicated volumes: the tools of DRBD (its module is built below)
    drbd-utils
    # disks, for the installer and for volumes
    parted fdisk dosfstools e2fsprogs util-linux
    # small tools the API or a person on the console needs
    bash tar xz-utils procps less pciutils
)
INCLUDE=$(IFS=,; echo "${DEB_PACKAGES[*]}")

debootstrap --variant=minbase --arch=amd64 --keyring="$KEYRING" \
    --components=main,non-free-firmware --include="$INCLUDE" \
    "$DEBIAN_SUITE" "$ROOTFS" "$DEBIAN_MIRROR" >"$WORK/debootstrap.log" 2>&1 \
    || { tail -n 30 "$WORK/debootstrap.log"; die "debootstrap failed"; }
ok "base system and packages installed"

# Nothing may be started inside the chroot while packages are set up.
printf '#!/bin/sh\nexit 101\n' > "$ROOTFS/usr/sbin/policy-rc.d"
chmod 755 "$ROOTFS/usr/sbin/policy-rc.d"

cat > "$ROOTFS/etc/apt/sources.list" <<EOF
deb $DEBIAN_MIRROR $DEBIAN_SUITE main non-free-firmware
deb $DEBIAN_MIRROR $DEBIAN_SUITE-updates main non-free-firmware
deb $DEBIAN_SECURITY $DEBIAN_SUITE-security main non-free-firmware
EOF
# The settings that keep the system small apply from here on.
install -D -m 644 "$ISO_DIR/rootfs/etc/dpkg/dpkg.cfg.d/caiman-small" "$ROOTFS/etc/dpkg/dpkg.cfg.d/caiman-small"
install -D -m 644 "$ISO_DIR/rootfs/etc/apt/apt.conf.d/90caiman-small" "$ROOTFS/etc/apt/apt.conf.d/90caiman-small"

cp /etc/resolv.conf "$ROOTFS/etc/resolv.conf"
mount -t proc proc "$ROOTFS/proc"
mount -t sysfs sys "$ROOTFS/sys"
mount --bind /dev "$ROOTFS/dev"
mount --bind /dev/pts "$ROOTFS/dev/pts"

# Security fixes published since the release, the kernel's among them.
in_root() { chroot "$ROOTFS" env DEBIAN_FRONTEND=noninteractive LC_ALL=C PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin "$@"; }
in_root apt-get -q update >"$WORK/apt.log" 2>&1 || { tail -n 20 "$WORK/apt.log"; die "apt-get update failed"; }
in_root apt-get -q -y dist-upgrade >>"$WORK/apt.log" 2>&1 || { tail -n 20 "$WORK/apt.log"; die "apt-get dist-upgrade failed"; }
in_root apt-get -q -y autoremove --purge >>"$WORK/apt.log" 2>&1 || true
ok "security updates applied"

# An older kernel left behind by the upgrade would double the size.
mapfile -t KERNELS < <(ls "$ROOTFS/lib/modules" | sort -V)
(( ${#KERNELS[@]} > 0 )) || die "the kernel was not installed"
KVER=${KERNELS[-1]}
for old in "${KERNELS[@]}"; do
    [[ $old == "$KVER" ]] && continue
    in_root apt-get -q -y purge "linux-image-$old" >>"$WORK/apt.log" 2>&1 || true
done
[[ -f $ROOTFS/boot/vmlinuz-$KVER ]] || die "the kernel image of $KVER is missing"
ok "kernel $KVER"

# ---------------------------------------------------------------------------
step "DRBD $DRBD_VERSION for kernel $KVER"

# DRBD adapts its source to a kernel with patches that its makefile either
# finds beside the source, makes with a recent coccinelle, or asks a service
# of LINBIT for, sending it what the kernel looks like. Caimanos asks nobody:
# the patch for Debian's kernel is kept in iso/drbd, named by the identifier
# DRBD computes for that kernel, and the module is compiled with the network
# taken away. A kernel that needs another patch fails here, by name.
mkdir -p "$WORK/cache"
DRBD_TARBALL=$WORK/cache/drbd-$DRBD_VERSION.tar.gz
echo "$DRBD_SHA256  $DRBD_TARBALL" | sha256sum -c --status 2>/dev/null \
    || curl -fsSL --retry 3 -o "$DRBD_TARBALL" "$DRBD_URL" || die "the source of DRBD could not be fetched from $DRBD_URL"
echo "$DRBD_SHA256  $DRBD_TARBALL" | sha256sum -c --status || die "the source of DRBD does not have the checksum $DRBD_SHA256"

# What building needs is installed for the build alone and taken out after.
in_root dpkg-query -W -f='${Package}\n' | sort > "$WORK/packages-before-drbd.txt"
in_root apt-get -q -y install "linux-headers-$KVER" gcc gcc-12 libc6-dev make patch libelf-dev binutils >>"$WORK/apt.log" 2>&1 \
    || { tail -n 20 "$WORK/apt.log"; die "the kernel headers and the compiler could not be installed"; }
DRBD_SRC=/usr/src/drbd-$DRBD_VERSION
rm -rf "$ROOTFS$DRBD_SRC"
tar -xzf "$DRBD_TARBALL" -C "$ROOTFS/usr/src"
[[ -d $ROOTFS$DRBD_SRC/drbd/drbd-kernel-compat ]] || die "the source of DRBD is not laid out as expected"
for patch in "$ISO_DIR"/drbd/compat-*.patch; do
    id=$(basename "$patch" .patch); id=${id#compat-}
    install -D -m 644 "$patch" "$ROOTFS$DRBD_SRC/drbd/drbd-kernel-compat/cocci_cache/$id/compat.patch"
done
# SPAAS=false: never the service. unshare -n: and no network to reach it by.
drbd_make() {
    unshare -n chroot "$ROOTFS" env LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin \
        make -C "$DRBD_SRC/drbd" KDIR="/lib/modules/$KVER/build" CC=gcc-12 SPAAS=false -j"$(nproc)" >"$WORK/drbd.log" 2>&1
}
# The first pass computes the identifier of this kernel and leaves the
# header it comes from in the cache. DRBD's makefile holds a patch older
# than that header to be stale and sets out to make it again, so a patch
# kept here is touched once its header is there, and the build goes again.
DRBD_COMPAT=
if ! drbd_make; then
    cache=$ROOTFS$DRBD_SRC/drbd/drbd-kernel-compat/cocci_cache
    for header in "$cache"/*/compat.h; do
        [[ -f $header ]] || continue
        id=$(basename "$(dirname "$header")")
        [[ $header -nt $cache/$id/compat.patch || ! -f $cache/$id/compat.patch ]] || continue
        DRBD_COMPAT=$id
    done
    [[ -n $DRBD_COMPAT ]] || { tail -n 40 "$WORK/drbd.log"; die "DRBD $DRBD_VERSION does not build for kernel $KVER"; }
    [[ -f $ISO_DIR/drbd/compat-$DRBD_COMPAT.patch ]] \
        || die "kernel $KVER needs DRBD's compat patch $DRBD_COMPAT, and iso/drbd does not have it: it has to be made once and added there (see docs/operations/iso.md)"
    touch "$cache/$DRBD_COMPAT/compat.patch"
    drbd_make || { tail -n 40 "$WORK/drbd.log"; die "DRBD $DRBD_VERSION does not build for kernel $KVER with the compat patch $DRBD_COMPAT, without asking outside"; }
fi
install -d "$ROOTFS/lib/modules/$KVER/updates"
for module in drbd drbd_transport_tcp; do
    built=$(find "$ROOTFS$DRBD_SRC/drbd" -name "$module.ko" | head -n 1)
    [[ -n $built ]] || { tail -n 20 "$WORK/drbd.log"; die "the build of DRBD left no $module.ko"; }
    install -m 644 "$built" "$ROOTFS/lib/modules/$KVER/updates/$module.ko"
    in_root strip --strip-debug "/lib/modules/$KVER/updates/$module.ko"
done
rm -rf "$ROOTFS$DRBD_SRC"
in_root depmod -a "$KVER"
comm -13 "$WORK/packages-before-drbd.txt" <(in_root dpkg-query -W -f='${Package}\n' | sort) > "$WORK/packages-for-drbd.txt"
mapfile -t BUILD_ONLY < "$WORK/packages-for-drbd.txt"
(( ${#BUILD_ONLY[@]} == 0 )) || in_root apt-get -q -y purge "${BUILD_ONLY[@]}" >>"$WORK/apt.log" 2>&1 \
    || { tail -n 20 "$WORK/apt.log"; die "what was installed to build DRBD could not be taken out again"; }
in_root depmod -a "$KVER"
# The module modprobe will load is the one built here, for this kernel.
[[ $(in_root modinfo -k "$KVER" -F version drbd) == "$DRBD_VERSION" ]] \
    || die "the drbd module of the system is not $DRBD_VERSION but '$(in_root modinfo -k "$KVER" -F version drbd 2>&1)'"
for module in drbd drbd_transport_tcp; do
    [[ $(in_root modinfo -k "$KVER" -F vermagic "$module") == "$KVER "* ]] || die "the module $module was not built for kernel $KVER"
    [[ $(in_root modinfo -k "$KVER" -F filename "$module") == */updates/* ]] || die "the module $module modprobe would load is not the one built here"
done
# DRBD's tools would tell LINBIT of each node they run on unless told not to.
conf=$ROOTFS/etc/drbd.d/global_common.conf
[[ -f $conf ]] || die "the DRBD tools left no $conf"
sed -i -E 's/^([[:space:]]*)usage-count[[:space:]]+[a-z]+;/\1usage-count no;/' "$conf"
grep -qE '^[[:space:]]*usage-count[[:space:]]+no;' "$conf" || die "usage-count could not be set to no in $conf"
ok "drbd and drbd_transport_tcp $DRBD_VERSION, compat patch ${DRBD_COMPAT:-unknown}, built with no network"

# ---------------------------------------------------------------------------
step "Caimanos system files"

install -d "$ROOTFS/usr/local/bin" "$ROOTFS/usr/local/sbin" "$ROOTFS/etc/caiman" \
    "$ROOTFS/var/lib/caiman"/{firmware,base-images,vms,kernels,ipam,disks,imports,audit} \
    "$ROOTFS/var/log/caiman"
chmod 700 "$ROOTFS/etc/caiman" "$ROOTFS/var/lib/caiman/audit"
for b in "${BINARIES[@]}"; do
    install -m 755 "$BIN_DIR/$b" "$ROOTFS/usr/local/bin/$b"
done
ln -sf caimanos "$ROOTFS/usr/local/bin/caiman"
install -m 755 "$WORK/caiman-pam" "$ROOTFS/usr/local/bin/caiman-pam"
install -m 644 "$FIRMWARE_DIR/CAIMAN-UEFI.fd" "$FIRMWARE_DIR/CAIMAN-UEFI-compat.fd" \
    "$ROOTFS/var/lib/caiman/firmware/"
# The vault's unit is there for whoever makes this machine a vault; it is
# not enabled on a node.
install -m 644 "$REPO/vault/caiman-vault.service" "$ROOTFS/etc/systemd/system/caiman-vault.service"

# Everything under iso/rootfs is copied over the root filesystem as is.
cp -a "$ISO_DIR/rootfs/." "$ROOTFS/"
install -m 755 "$ISO_DIR/installer/caiman-install.sh" "$ROOTFS/usr/local/sbin/caiman-install"
chmod 755 "$ROOTFS"/usr/local/sbin/*

echo "$VERSION" > "$ROOTFS/etc/caiman/version"
cat > "$ROOTFS/etc/os-release" <<EOF
NAME="Caimanos"
ID=caimanos
ID_LIKE=debian
VERSION_ID=$VERSION
VERSION_CODENAME=$DEBIAN_SUITE
PRETTY_NAME="Caimanos $VERSION"
HOME_URL="https://caimanos.com"
EOF
echo "caiman-live" > "$ROOTFS/etc/hostname"
printf '127.0.0.1  localhost\n127.0.1.1  caiman-live\n::1        localhost ip6-localhost ip6-loopback\n' > "$ROOTFS/etc/hosts"
printf 'Caimanos %s \\n \\l\n\n' "$VERSION" > "$ROOTFS/etc/issue"

# caiman-pam is the one program linked against this system's libraries:
# see it load here. It refuses root by design and says so with status 2;
# a library it could not find would be 127.
rc=0
in_root /usr/local/bin/caiman-pam groups root >/dev/null 2>&1 || rc=$?
[[ $rc == 2 || $rc == 0 ]] || die "caiman-pam does not run on this system (status $rc)"
# And the static ones, inside the system they will run on.
for b in "${BINARIES[@]}"; do
    in_root sh -c "timeout 20 /usr/local/bin/$b --version >/dev/null 2>&1 || timeout 20 /usr/local/bin/$b --help >/dev/null 2>&1" \
        || die "$b does not start inside the Debian system"
done
# Every tool the API runs has to be there: a node that lacks one fails
# later and far from here.
for tool in ip bridge tc wg systemd-run iptables iptables-restore nft conntrack mount.nfs iscsiadm multipath multipathd \
            sg_persist drbdadm drbdsetup drbdmeta lvcreate vgs pvcreate wipefs blkid systemctl modprobe ssh-keygen sfdisk journalctl \
            mkfs.ext4 mkfs.vfat update-initramfs grub-install agetty chpasswd; do
    in_root sh -c "command -v $tool >/dev/null || [ -x /lib/udev/$tool ]" || die "the system lacks '$tool'"
done
# The kernel modules Caimanos loads on demand must be in the image.
for module in kvm_intel kvm_amd vxlan wireguard nf_conntrack_bridge softdog tun bridge 8021q drbd drbd_transport_tcp; do
    # A module's file may be spelled with hyphens where its name has underscores.
    file=${module//_/[_-]}
    find "$ROOTFS/lib/modules" -name "$file.ko*" | grep -q . \
        || grep -qsE "/$file\.ko" "$ROOTFS"/lib/modules/*/modules.builtin \
        || die "the kernel of the system lacks the module '$module'"
done
ok "binaries and tools start inside the system"

# Services. The live system and the installed one share these.
in_root systemctl -q enable caiman-host.service caiman-api.service ssh.service systemd-timesyncd.service \
    multipathd.service iscsid.socket open-iscsi.service >>"$WORK/apt.log" 2>&1 || { tail -n 20 "$WORK/apt.log"; die "enabling services failed"; }
# The rules between machines are loaded by Caimanos, not by the system's
# own nftables service.
in_root systemctl -q disable nftables.service >/dev/null 2>&1 || true
in_root systemctl -q mask apt-daily.timer apt-daily-upgrade.timer >/dev/null 2>&1 || true

# No password for root on the image: the installer sets it. On the live
# system the consoles give a root shell without asking.
in_root passwd -l root >/dev/null

# What must not be the same on every node, or has no use on a node.
rm -f "$ROOTFS"/etc/ssh/ssh_host_*
: > "$ROOTFS/etc/machine-id"
rm -f "$ROOTFS/var/lib/dbus/machine-id"
rm -f "$ROOTFS/usr/sbin/policy-rc.d"
# The installer builds the boot image for the disk it installs on.
rm -f "$ROOTFS"/boot/initrd.img-* "$ROOTFS"/initrd.img* "$ROOTFS"/vmlinuz*
in_root apt-get -q clean
rm -rf "$ROOTFS"/var/lib/apt/lists/* "$ROOTFS"/var/cache/apt/*.bin "$ROOTFS"/var/log/*.log \
       "$ROOTFS"/var/log/apt/* "$ROOTFS"/tmp/* "$ROOTFS"/var/cache/debconf/*-old
# Installed before the settings that leave these out were in place.
find "$ROOTFS/usr/share/doc" -mindepth 2 ! -name copyright \( -type f -o -type l \) -delete 2>/dev/null || true
find "$ROOTFS/usr/share/doc" -mindepth 1 -type d -empty -delete 2>/dev/null || true
rm -rf "$ROOTFS"/usr/share/man/* "$ROOTFS"/usr/share/info/*
find "$ROOTFS/usr/share/locale" -mindepth 1 -maxdepth 1 ! -name locale.alias -exec rm -rf {} + 2>/dev/null || true

# The ten largest packages, so that a size that grows has a name.
in_root dpkg-query -W -f='${Installed-Size}\t${Package}\n' | sort -rn | head -n 10 > "$WORK/largest.txt"
PACKAGE_COUNT=$(in_root dpkg-query -W -f='${Package}\n' | wc -l)

cleanup
rm -f "$ROOTFS/etc/resolv.conf"
: > "$ROOTFS/etc/fstab"
# The kernel runs /init from an initramfs; this one is the whole system.
ln -sf /lib/systemd/systemd "$ROOTFS/init"
[[ -e $ROOTFS/dev/console ]] || mknod -m 600 "$ROOTFS/dev/console" c 5 1
[[ -e $ROOTFS/dev/null ]]    || mknod -m 666 "$ROOTFS/dev/null" c 1 3

SYSTEM_MB=$(du -sm --one-file-system "$ROOTFS" | cut -f1)
ok "system in place: $PACKAGE_COUNT packages, $SYSTEM_MB MB"

# ---------------------------------------------------------------------------
step "Packing the live system"

cp "$ROOTFS/boot/vmlinuz-$KVER" "$ISO_ROOT/boot/vmlinuz"
(cd "$ROOTFS" && find . -print0 | cpio --null -o -H newc --quiet | zstd -19 -T0 -q) > "$ISO_ROOT/boot/initramfs.zst"
ok "kernel $(du -h "$ISO_ROOT/boot/vmlinuz" | cut -f1), system image $(du -h "$ISO_ROOT/boot/initramfs.zst" | cut -f1)"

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
ISO_MB=$(( ($(stat -c %s "$OUT/$ISO_NAME") + 1048575) / 1048576 ))

# ---------------------------------------------------------------------------
step "Size"

{
    echo "Caimanos $VERSION on Debian $DEBIAN_SUITE, kernel $KVER"
    echo "ISO:              $ISO_MB MB (limit $MAX_ISO_MB)"
    echo "Installed system: $SYSTEM_MB MB (limit $MAX_SYSTEM_MB), $PACKAGE_COUNT packages"
    echo "DRBD module:      $DRBD_VERSION, $(( $(du -sk "$ROOTFS/lib/modules/$KVER/updates" | cut -f1) / 1024 )) MB, compat patch ${DRBD_COMPAT:-unknown}"
    echo "Largest packages (MB):"
    awk -F'\t' '{ printf "  %6.1f  %s\n", $1 / 1024, $2 }' "$WORK/largest.txt"
} | tee "$OUT/$ISO_NAME.size.txt"
(( ISO_MB <= MAX_ISO_MB ))       || die "the ISO is $ISO_MB MB, over the limit of $MAX_ISO_MB MB"
(( SYSTEM_MB <= MAX_SYSTEM_MB )) || die "the installed system is $SYSTEM_MB MB, over the limit of $MAX_SYSTEM_MB MB"

ok "$OUT/$ISO_NAME"
echo
echo "Write it to a USB drive:  dd if=$ISO_NAME of=/dev/sdX bs=4M conv=fsync status=progress"
