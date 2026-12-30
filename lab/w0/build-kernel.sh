#!/bin/bash
# Builds the guest kernel of the W0 trial: Linux with everything a worker
# needs built in and no modules, so that it starts without an initrd of
# drivers. Usage: build-kernel.sh SOURCE_DIR OUT_FILE
# SOURCE_DIR is an unpacked Linux tree (tried with 6.12.60).
set -euo pipefail
src=${1:?unpacked Linux source tree}
out=${2:?where to write the bzImage}
here=$(cd "$(dirname "$0")" && pwd)
cd "$src"
make -s tinyconfig
./scripts/kconfig/merge_config.sh -m .config "$here/kernel.config" >/dev/null
make -s olddefconfig
# Every line asked for must have made it: a dependency that is missing
# drops an option without a word.
missing=0
while read -r line; do
    case "$line" in CONFIG_*=y) grep -qx "$line" .config || { echo "not set: $line"; missing=1; } ;; esac
done < "$here/kernel.config"
[ "$missing" = 0 ] || { echo "the configuration lost options"; exit 1; }
make -s -j"$(nproc)" bzImage
cp arch/x86/boot/bzImage "$out"
ls -l "$out"
