#!/usr/bin/env bash
# Rebuilds the qcow2 fixtures and prints the checksum of what each one must
# convert to. Needs qemu-img and qemu-io (package qemu-utils). They are used
# here as the reference to check our reader against, nowhere else.
#
#   cd bridge/tests/fixtures && ./make.sh
#
# The images are small on purpose: a 2 MiB disk with text, noise, a run of
# one byte, and data in the very last sector.
set -euo pipefail
cd "$(dirname "$0")"
rm -f ./*.qcow2 ./*.raw

python3 - <<'PY'
import random
random.seed(7)
size = 2 * 1024 * 1024
b = bytearray(size)
b[0:150000] = (b"caiman-os bridge fixture line\n" * 6000)[:150000]
b[512 * 1024:512 * 1024 + 30000] = bytes(random.getrandbits(8) for _ in range(30000))
b[1024 * 1024 + 12345:1024 * 1024 + 12345 + 70000] = b"\xAA\x55" * 35000
b[size - 512:size] = b"END!" * 128
open("disk.raw", "wb").write(b)
PY

q() { qemu-img convert -f raw -O qcow2 "$@"; }
q                                   disk.raw plain.qcow2
q -o compat=0.10                    disk.raw v2.qcow2
q -c                                disk.raw zlib.qcow2
q -c -o compression_type=zstd       disk.raw zstd.qcow2
q -c -o cluster_size=4k             disk.raw zlib-4k.qcow2
q -o cluster_size=512               disk.raw small-512.qcow2
q -o extended_l2=on                 disk.raw extl2.qcow2

# A three-image chain: raw base, a qcow2 over it, another over that.
head -c 1048576 disk.raw > base.raw           # the base is smaller than the disk
qemu-img create -q -f qcow2 -b base.raw -F raw -o size=2M mid.qcow2
qemu-io -c "write -P 0x42 700000 200000" -c "write -z 0 65536" mid.qcow2 >/dev/null
qemu-img create -q -f qcow2 -b mid.qcow2 -F qcow2 top.qcow2
qemu-io -c "write -P 0x17 1500000 99999" -c "write -P 0x99 65000 2000" top.qcow2 >/dev/null

# Subclusters: an overlay with extended L2 written in pieces smaller than a
# cluster, so some subclusters are its own, some zero, some the backing's.
qemu-img create -q -f qcow2 -o extended_l2=on -b plain.qcow2 -F qcow2 sub.qcow2
qemu-io -c "write -P 0x33 3000 5000" -c "write -z 70000 4096" -c "write -P 0x44 1048576 100" sub.qcow2 >/dev/null

# Backing names an import must refuse to follow.
qemu-img create -q -u -f qcow2 -b ../outside.raw -F raw -o size=2M escape-relative.qcow2
qemu-img create -q -u -f qcow2 -b /etc/hostname -F raw -o size=2M escape-absolute.qcow2
qemu-img create -q -u -f qcow2 -b link.raw -F raw -o size=2M escape-link.qcow2

for f in plain v2 zlib zstd zlib-4k small-512 extl2 top sub; do
  qemu-img convert -O raw "$f.qcow2" "$f.out"
  printf '    ("%s.qcow2", "%s"),\n' "$f" "$(sha256sum "$f.out" | cut -d' ' -f1)"
  rm "$f.out"
done
rm disk.raw
ls -la
