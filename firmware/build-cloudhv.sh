#!/usr/bin/env bash
# Build Caiman's UEFI firmware from the Cloud Hypervisor edk2 tree.
#
#   firmware/build-cloudhv.sh [compat]
#
# Without arguments it builds the stock firmware (CAIMAN-UEFI.fd). With
# "compat" it builds the variant for old boot loaders (CAIMAN-UEFI-compat.fd),
# see patch-edk2.py. Both carry patch-edk2-facs.py and patch-edk2-video.py.
#
# Needs: git gcc g++ make nasm iasl python3 and the libuuid headers.
#   CentOS/Alma: dnf install -y gcc gcc-c++ make nasm acpica-tools python3 libuuid-devel
#   Debian/Ubuntu: apt-get install -y build-essential nasm acpica-tools python3 uuid-dev
set -euo pipefail

EDK2_REPO=${EDK2_REPO:-https://github.com/cloud-hypervisor/edk2}
EDK2_REF=${EDK2_REF:-ch-97eeb7b09}
WORK=${WORK:-$HOME/caiman-fw-build}
OUT=${OUT:-$PWD}
VARIANT=${1:-stock}
HERE=$(cd "$(dirname "$0")" && pwd)

for tool in git gcc g++ make nasm iasl python3; do
    command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done

SRC=$WORK/edk2-$EDK2_REF-$VARIANT
if [ ! -d "$SRC/.git" ]; then
    mkdir -p "$WORK"
    git clone --depth 1 --branch "$EDK2_REF" "$EDK2_REPO" "$SRC"
    git -C "$SRC" submodule update --init --depth 1
fi

case "$VARIANT" in
    stock)  NAME=CAIMAN-UEFI.fd ;;
    compat) NAME=CAIMAN-UEFI-compat.fd
            python3 "$HERE/patch-edk2.py" "$SRC" ;;
    *) echo "unknown variant: $VARIANT (use: stock | compat)" >&2; exit 1 ;;
esac
# Both variants: hand the FACS on to the guest (Windows needs it).
python3 "$HERE/patch-edk2-facs.py" "$SRC"
# Both variants: the driver for the screen of a machine that has one.
python3 "$HERE/patch-edk2-video.py" "$SRC"

cd "$SRC"
make -C BaseTools -j"$(nproc)" >"$WORK/basetools-$VARIANT.log" 2>&1 \
    || { tail -n 30 "$WORK/basetools-$VARIANT.log"; exit 1; }
# edksetup.sh is written for interactive shells: it trips over "set -eu" and
# reads this script's arguments as its own.
set --
set +eu
# shellcheck disable=SC1091
. ./edksetup.sh >"$WORK/edksetup-$VARIANT.log" 2>&1
set -eu
command -v build >/dev/null || { cat "$WORK/edksetup-$VARIANT.log"; echo "edksetup.sh failed" >&2; exit 1; }
# Recent edk2 names the toolchain GCC; older trees only know GCC5.
if grep -q '_GCC_' Conf/tools_def.txt; then TOOLCHAIN=GCC; else TOOLCHAIN=GCC5; fi
build -a X64 -t "$TOOLCHAIN" -b RELEASE -n "$(nproc)" -p OvmfPkg/CloudHv/CloudHvX64.dsc \
    >"$WORK/build-$VARIANT.log" 2>&1 \
    || { tail -n 40 "$WORK/build-$VARIANT.log"; exit 1; }

install -m 644 "Build/CloudHvX64/RELEASE_$TOOLCHAIN/FV/CLOUDHV.fd" "$OUT/$NAME"
echo "built $OUT/$NAME from $EDK2_REF ($VARIANT)"
sha256sum "$OUT/$NAME"
