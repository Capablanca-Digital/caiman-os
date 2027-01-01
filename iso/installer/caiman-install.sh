#!/bin/bash
# Caimanos installer.
#
# Runs on the live system booted from the install media, which is a complete
# Caimanos node held in memory. Installing copies that running system to a
# disk and makes the disk bootable; no network and no mounted media needed.
set -uo pipefail

VERSION=$(cat /etc/caiman/version 2>/dev/null || echo dev)
TARGET=/mnt/target
MIN_DISK_BYTES=$((8 * 1024 * 1024 * 1024))
MIN_PASSWORD=12

B=$'\033[1m'; G=$'\033[32m'; Y=$'\033[33m'; R=$'\033[31m'; N=$'\033[0m'
say()  { printf '%s\n' "$*"; }
step() { printf '\n%s== %s%s\n' "$B" "$*" "$N"; }
ok()   { printf '   %sok%s  %s\n' "$G" "$N" "$*"; }
warn() { printf '   %s!!%s  %s\n' "$Y" "$N" "$*"; }
ask()  { printf '%s ' "$*" >&2; }

fail() {
    printf '\n%sInstallation failed:%s %s\n' "$R" "$N" "$*" >&2
    say "Nothing boots from the target disk in this state. Fix the cause and run 'caiman-install' again."
    cleanup
    exit 1
}

cleanup() {
    for m in dev/pts dev proc sys boot/efi ""; do
        mountpoint -q "$TARGET/$m" 2>/dev/null && umount "$TARGET/$m" 2>/dev/null
    done
    return 0
}

# Run a command; on failure show its output and stop.
run() {
    local out
    if ! out=$("$@" 2>&1); then
        printf '%s\n' "$out" | tail -n 15 >&2
        fail "'$*'"
    fi
}

in_target() { chroot "$TARGET" "$@"; }

[[ $EUID -eq 0 ]] || { say "The installer must run as root."; exit 1; }

clear 2>/dev/null || true
say "${B}Caimanos $VERSION installer${N}"
say "This erases one disk and installs a Caimanos node on it."

# ---------------------------------------------------------------------------
step "This machine"

CPU=$(awk -F: '/model name/ {print $2; exit}' /proc/cpuinfo | sed 's/^ *//')
RAM_GIB=$(awk '/MemTotal/ {printf "%.0f", $2 / 1048576}' /proc/meminfo)
say "   CPU: ${CPU:-unknown}, $(nproc) threads, ${RAM_GIB} GiB of memory"
if grep -qE 'vmx|svm' /proc/cpuinfo; then
    if [[ -c /dev/kvm ]]; then
        ok "hardware virtualization available"
    else
        warn "the CPU supports virtualization but it is switched off; enable VT-x / AMD-V in the firmware setup"
    fi
else
    warn "this CPU has no hardware virtualization: the node will install but cannot run VMs"
fi
if [[ -d /sys/firmware/efi ]]; then BOOT_MODE=uefi; else BOOT_MODE=bios; fi
say "   Booted in ${BOOT_MODE^^} mode"

# ---------------------------------------------------------------------------
step "Disk to install on"

mapfile -t DISKS < <(lsblk -dnb -o NAME,SIZE,TYPE,MODEL -e 1,7,11 2>/dev/null | awk '$3 == "disk"')
(( ${#DISKS[@]} > 0 )) || { say "No disks found. The storage controller may need a driver this image lacks."; exit 1; }

i=0
for line in "${DISKS[@]}"; do
    i=$((i + 1))
    read -r name size _type model <<<"$line"
    printf '   %d) /dev/%-10s %6d GiB  %s\n' "$i" "$name" $((size / 1073741824)) "${model:-}"
done
while :; do
    ask "Disk number [1]:"; read -r choice; choice=${choice:-1}
    [[ $choice =~ ^[0-9]+$ ]] && (( choice >= 1 && choice <= ${#DISKS[@]} )) && break
    say "   Enter a number from the list."
done
read -r DISK_NAME DISK_SIZE _ <<<"${DISKS[$((choice - 1))]}"
DISK=/dev/$DISK_NAME
(( DISK_SIZE >= MIN_DISK_BYTES )) || { say "$DISK is smaller than 8 GiB."; exit 1; }

# Partition device names: /dev/sda1 but /dev/nvme0n1p1.
part() { case $DISK in *[0-9]) echo "${DISK}p$1" ;; *) echo "$DISK$1" ;; esac; }

# ---------------------------------------------------------------------------
step "Node settings"

while :; do
    ask "Host name [caiman-node-01]:"; read -r NODE_NAME; NODE_NAME=${NODE_NAME:-caiman-node-01}
    [[ $NODE_NAME =~ ^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$ ]] && break
    say "   Use lower-case letters, digits and hyphens."
done

say "   The administrator password is for 'root' on the console and 'admin' in the dashboard."
while :; do
    ask "Administrator password (at least $MIN_PASSWORD characters):"; read -rs PASSWORD; echo
    (( ${#PASSWORD} >= MIN_PASSWORD )) || { say "   Too short."; continue; }
    ask "Again:"; read -rs PASSWORD2; echo
    [[ $PASSWORD == "$PASSWORD2" ]] && break
    say "   The two do not match."
done
unset PASSWORD2

say "   Remote root login over SSH works with a key only."
say "   Paste the public key, or give an address to fetch it from"
say "   (http://… or https://…, a file with the key in it)."
# A paste comes through terminals and serial lines that wrap it in marks of
# their own (a bracketed paste starts with ESC [ 200 ~) or end it with a
# carriage return: the key is what stands from its type on, cleaned of those.
key_in() {
    local text=$1
    text=$(printf '%s' "$text" | sed -e 's/\x1b\[[0-9;?]*[~A-Za-z]//g' | tr -d '\000-\037\177')
    [[ $text =~ ((ssh-(ed25519|rsa|dss)|ecdsa-sha2-[a-z0-9-]+|sk-[a-z0-9@.-]+)[[:space:]]+[A-Za-z0-9+/=]+([[:space:]]+[^[:space:]]+)?) ]] || return 1
    printf '%s' "${BASH_REMATCH[1]}"
}
SSH_KEY=""
while :; do
    ask "SSH public key for root (Enter for none):"; read -r answer
    answer=$(printf '%s' "$answer" | sed -e 's/\x1b\[[0-9;?]*[~A-Za-z]//g' | tr -d '\000-\037\177')
    answer=${answer#"${answer%%[![:space:]]*}"}
    if [[ -z $answer ]]; then
        warn "no key: nobody will be able to come in over SSH until one is put in /root/.ssh/authorized_keys"
        ask "Go on without a key? [y/N]:"; read -r sure
        [[ $sure =~ ^[Yy] ]] && break
        continue
    fi
    if [[ $answer =~ ^https?:// ]]; then
        fetched=$(curl -fsSL --max-time 15 "$answer" 2>/dev/null | head -n 5) || fetched=""
        [[ -n $fetched ]] || { warn "nothing came from $answer (the network of the installer is the one a DHCP server gives it, if any)"; continue; }
        answer=$(printf '%s' "$fetched" | grep -m1 -E '(ssh-|ecdsa-|sk-)' || true)
    fi
    if SSH_KEY=$(key_in "$answer"); then
        if printf '%s\n' "$SSH_KEY" | ssh-keygen -l -f /dev/stdin >/dev/null 2>&1; then
            ok "key taken: $(printf '%s\n' "$SSH_KEY" | ssh-keygen -l -f /dev/stdin)"
            break
        fi
        warn "what arrived is not a whole public key (${#SSH_KEY} characters): a long line can be cut on a serial console"
    else
        warn "that does not look like a public key (${#answer} characters arrived, beginning \"${answer:0:16}\")"
    fi
    SSH_KEY=""
done

# ---------------------------------------------------------------------------
step "Network"

mapfile -t NICS < <(ls /sys/class/net | grep -vE '^(lo|caiman|caim|vmbr|docker|br-|veth|tap|sit|bond)' || true)
if (( ${#NICS[@]} == 0 )); then
    warn "no network card found; the node will be configured without one"
    NIC=""; NET=none
else
    i=0
    for n in "${NICS[@]}"; do
        i=$((i + 1))
        state=$(cat "/sys/class/net/$n/operstate" 2>/dev/null || echo unknown)
        printf '   %d) %-10s %s  link %s\n' "$i" "$n" "$(cat "/sys/class/net/$n/address" 2>/dev/null)" "$state"
    done
    while :; do
        ask "Network card for management [1]:"; read -r choice; choice=${choice:-1}
        [[ $choice =~ ^[0-9]+$ ]] && (( choice >= 1 && choice <= ${#NICS[@]} )) && break
        say "   Enter a number from the list."
    done
    NIC=${NICS[$((choice - 1))]}
    ask "Address: 1) automatic (DHCP)  2) static  [1]:"; read -r choice
    if [[ ${choice:-1} == 2 ]]; then
        NET=static
        while :; do
            ask "Address with prefix (e.g. 192.168.1.50/24):"; read -r ADDRESS
            [[ $ADDRESS =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}/[0-9]{1,2}$ ]] && break
            say "   Use the form a.b.c.d/prefix."
        done
        ask "Gateway:"; read -r GATEWAY
        ask "DNS server [1.1.1.1]:"; read -r DNS; DNS=${DNS:-1.1.1.1}
    else
        NET=dhcp
    fi
    say "   Machines can be put on this site's own network through a bridge (vmbr0) over that card."
    say "   The node keeps the same address, on the bridge."
    ask "Create the bridge vmbr0? [Y/n]:"; read -r answer
    if [[ ${answer:-y} =~ ^[Nn] ]]; then BRIDGE=no; else BRIDGE=yes; fi
fi

# ---------------------------------------------------------------------------
step "Summary"

say "   Disk:      $DISK ($((DISK_SIZE / 1073741824)) GiB) ${R}will be erased${N}"
say "   Host name: $NODE_NAME"
case $NET in
    static) say "   Network:   $NIC, $ADDRESS via ${GATEWAY:-no gateway}" ;;
    dhcp)   say "   Network:   $NIC, automatic" ;;
    none)   say "   Network:   none" ;;
esac
[[ ${BRIDGE:-no} == yes ]] && say "   Bridge:    vmbr0 over $NIC"
# Whether a key was taken is said before anything is erased: without one
# nobody comes in over SSH, and a paste can be lost on a serial line.
if [[ -n $SSH_KEY ]]; then
    read -r key_type key_body key_note <<<"$SSH_KEY"
    say "   SSH key:   $key_type ...${key_body: -12} ${key_note:-}"
else
    say "   SSH key:   ${R}none${N}: root will not be able to come in over SSH"
fi
# Erasing a disk takes more than a stray Enter, but a slip should not send
# the person back to the first question either.
while :; do
    ask "Type the disk name ($DISK_NAME) to erase it and install, or 'no' to cancel:"; read -r confirm
    [[ $confirm == "$DISK_NAME" ]] && break
    case $confirm in
        no|n|q|quit|cancel) say "Cancelled. Nothing was changed."; exit 0 ;;
    esac
    say "   Type exactly: $DISK_NAME"
done

# ---------------------------------------------------------------------------
step "Installing"

cleanup
# Anything still using the disk (a previous attempt, swap) would block it.
for p in $(lsblk -lno NAME "$DISK" | tail -n +2); do umount "/dev/$p" 2>/dev/null; done

run wipefs -a "$DISK"
# A BIOS boot partition and an EFI system partition: the disk then boots
# whichever way this or a later machine starts it.
run sfdisk --quiet --wipe always --wipe-partitions always "$DISK" <<EOF
label: gpt
size=1MiB,   type=21686148-6449-6E6F-744E-656564454649, name="bios-boot"
size=512MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name="efi"
             type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name="caiman-root"
EOF
partprobe "$DISK" 2>/dev/null || blockdev --rereadpt "$DISK" 2>/dev/null
udevadm settle 2>/dev/null
for _ in $(seq 1 20); do [[ -b $(part 3) ]] && break; sleep 0.5; udevadm settle 2>/dev/null; done
[[ -b $(part 3) ]] || fail "the new partitions on $DISK did not appear"
ok "partitioned $DISK"

run mkfs.vfat -F 32 -n CAIMAN-EFI "$(part 2)"
run mkfs.ext4 -q -F -L caiman-root "$(part 3)"
ROOT_UUID=$(blkid -s UUID -o value "$(part 3)")
EFI_UUID=$(blkid -s UUID -o value "$(part 2)")
[[ -n $ROOT_UUID && -n $EFI_UUID ]] || fail "could not read the new filesystems' identifiers"

mkdir -p "$TARGET"
run mount "$(part 3)" "$TARGET"
mkdir -p "$TARGET/boot/efi"
run mount "$(part 2)" "$TARGET/boot/efi"
ok "filesystems created"

# The running system is the system to install. It lives in memory as one
# filesystem, so staying on it leaves out /proc, /sys, /dev, /run and the
# target itself.
if ! tar -C / --one-file-system --exclude='./tmp/*' -cf - . | tar -C "$TARGET" -xpf -; then
    fail "copying the system to $DISK"
fi
ok "system copied"

cat > "$TARGET/etc/fstab" <<EOF
UUID=$ROOT_UUID  /          ext4  defaults,noatime  0 1
UUID=$EFI_UUID   /boot/efi  vfat  defaults          0 2
EOF

echo "$NODE_NAME" > "$TARGET/etc/hostname"
cat > "$TARGET/etc/hosts" <<EOF
127.0.0.1  localhost
127.0.1.1  $NODE_NAME
::1        localhost ip6-localhost ip6-loopback
EOF

# With the bridge, the card carries no address of its own: the bridge has
# it, and takes the card's hardware address, so a DHCP server sees the
# same machine as before.
if [[ ${BRIDGE:-no} == yes ]]; then IFACE=vmbr0; else IFACE=$NIC; fi
{
    printf 'auto lo\niface lo inet loopback\n'
    if [[ ${BRIDGE:-no} == yes ]]; then
        printf '\nauto %s\niface %s inet manual\n' "$NIC" "$NIC"
    fi
    case $NET in
        dhcp)   printf '\nauto %s\niface %s inet dhcp\n' "$IFACE" "$IFACE" ;;
        static) printf '\nauto %s\niface %s inet static\n    address %s\n' "$IFACE" "$IFACE" "$ADDRESS"
                [[ -n ${GATEWAY:-} ]] && printf '    gateway %s\n' "$GATEWAY" ;;
    esac
    if [[ ${BRIDGE:-no} == yes ]]; then
        printf '    bridge_ports %s\n    bridge_stp off\n    bridge_fd 0\n' "$NIC"
        # The bridge keeps the card's own hardware address, whatever is hung
        # from it later, and tells VLANs apart: the card lets 2 to 4094
        # through. The same lines Caimanos writes when it makes the bridge.
        NIC_MAC=$(cat "/sys/class/net/$NIC/address" 2>/dev/null || true)
        [[ $NIC_MAC =~ ^([0-9a-f]{2}:){5}[0-9a-f]{2}$ ]] && printf '    bridge_hw %s\n' "$NIC_MAC"
        printf '    bridge_vlan_aware yes\n    up bridge vlan add dev %s vid 2-4094\n' "$NIC"
    fi
} > "$TARGET/etc/network/interfaces"
[[ $NET == static ]] && echo "nameserver $DNS" > "$TARGET/etc/resolv.conf"
ok "host name and network configured"

mount --bind /dev "$TARGET/dev" && mount --bind /dev/pts "$TARGET/dev/pts" \
    && mount -t proc proc "$TARGET/proc" && mount -t sysfs sys "$TARGET/sys" \
    || fail "preparing the target system"

# On a disk the journal is kept across restarts: Logs in the console and
# "caimanos logs" read it. The live system keeps it in memory only.
install -d -m 2755 "$TARGET/var/log/journal"
rm -rf "$TARGET"/var/log/journal/*

# The live system's own name for itself must not follow it to the disk:
# the node makes its own the first time it starts.
: > "$TARGET/etc/machine-id"
rm -f "$TARGET"/etc/ssh/ssh_host_* "$TARGET/init"

# One password, two places: the system account and the API's administrator.
printf 'root:%s\n' "$PASSWORD" | in_target chpasswd >/dev/null 2>&1 || fail "setting the root password"
printf '%s\n' "$PASSWORD" | in_target /usr/local/bin/caiman-api set-admin-password >/dev/null \
    || fail "setting the dashboard administrator password"
unset PASSWORD
if [[ -n $SSH_KEY ]]; then
    install -d -m 700 "$TARGET/root/.ssh"
    printf '%s\n' "$SSH_KEY" > "$TARGET/root/.ssh/authorized_keys"
    chmod 600 "$TARGET/root/.ssh/authorized_keys"
    chown -R 0:0 "$TARGET/root/.ssh"
    chmod go-w "$TARGET/root"
    ssh-keygen -l -f "$TARGET/root/.ssh/authorized_keys" >/dev/null 2>&1 \
        || fail "the SSH key was not written whole to /root/.ssh/authorized_keys"
fi
ok "administrator credentials set"

# A real initramfs: just the drivers needed to find and mount the root disk.
KVER=$(ls "$TARGET/lib/modules" | sort -V | tail -n 1)
run in_target update-initramfs -c -k "$KVER"
[[ -s $TARGET/boot/initrd.img-$KVER ]] || fail "the boot image for kernel $KVER was not written"
ok "boot image built for kernel $KVER"

# Keep whatever consoles this boot used, so a machine installed over a
# serial line stays reachable over it.
CONSOLES=$(grep -o 'console=[^ ]*' /proc/cmdline | tr '\n' ' ')
mkdir -p "$TARGET/boot/grub"
cat > "$TARGET/boot/grub/grub.cfg" <<EOF
set timeout=3
set default=0
serial --unit=0 --speed=115200
terminal_input  console serial
terminal_output console serial

insmod part_gpt
insmod ext2
search --no-floppy --fs-uuid --set=root $ROOT_UUID

menuentry "Caimanos $VERSION" {
    linux  /boot/vmlinuz-$KVER root=UUID=$ROOT_UUID rootfstype=ext4 rw quiet ${CONSOLES:-console=tty0}
    initrd /boot/initrd.img-$KVER
}
EOF

EFI_OK=no; BIOS_OK=no
# --removable puts the loader at the path firmware tries by default, so the
# disk boots without an entry in this machine's firmware settings.
in_target grub-install --target=x86_64-efi --efi-directory=/boot/efi --boot-directory=/boot \
    --removable --no-nvram >/tmp/grub-efi.log 2>&1 && EFI_OK=yes
in_target grub-install --target=i386-pc --boot-directory=/boot "$DISK" >/tmp/grub-bios.log 2>&1 && BIOS_OK=yes
if [[ $BOOT_MODE == uefi && $EFI_OK != yes ]]; then tail -n 10 /tmp/grub-efi.log >&2; fail "installing the UEFI boot loader"; fi
if [[ $BOOT_MODE == bios && $BIOS_OK != yes ]]; then tail -n 10 /tmp/grub-bios.log >&2; fail "installing the BIOS boot loader"; fi
ok "boot loader installed (UEFI: $EFI_OK, BIOS: $BIOS_OK)"

sync
cleanup
ok "disk unmounted"

# ---------------------------------------------------------------------------
say
say "${G}${B}Caimanos $VERSION is installed on $DISK.${N}"
say
say "   Remove the install media and restart."
case $NET in
    static) say "   Dashboard:  http://${ADDRESS%%/*}:8765" ;;
    dhcp)   say "   Dashboard:  http://<the address DHCP gives this machine; it is shown at console login>:8765" ;;
esac
say "   Sign in as 'admin' with the administrator password."
say "   On the console, log in as 'root' with the same password."
say
say "   To add a guest image:  caiman-fetch-image debian-12"
say
ask "Restart now? [Y/n]:"; read -r answer
[[ ${answer:-y} =~ ^[Nn] ]] || reboot
