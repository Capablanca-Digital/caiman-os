#!/bin/bash
# Builds the initrd of the W0 trial: caiman-init as /init and the empty
# directories it mounts on. Usage: build-initrd.sh OUT_FILE
# Needs the Rust target x86_64-unknown-linux-musl and cpio.
set -euo pipefail
out=$(realpath "${1:?where to write the initrd}")
here=$(cd "$(dirname "$0")" && pwd)
(cd "$here/init" && cargo build --release --locked --target x86_64-unknown-linux-musl)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{dev,proc,sys,root}
cp "$here/init/target/x86_64-unknown-linux-musl/release/caiman-init" "$work/init"
(cd "$work" && find . | cpio -o -H newc --quiet | gzip -9 > "$out")
ls -l "$out"
