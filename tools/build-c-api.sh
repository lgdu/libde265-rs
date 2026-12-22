#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-or-later
# Produce a relocatable Linux SDK in the Cargo target directory.
set -eu

# The first block comment in md5.rs holds the upstream terms for both SDKs.
copy_md5_notice() {
    terms=$(sed -n '/^\/\*$/,$p; /^ \*\/$/q' "$1/crates/de265-core/src/recon/md5.rs")
    case "$terms" in
        *"Alexander Peslyak"*"Redistribution"*"*/") printf '%s\n' "$terms" > "$2/MD5-NOTICE" ;;
        *) echo "Missing MD5 terms" >&2; exit 1 ;;
    esac
}

# candidate.py also packages older checkouts whose SDK lacked this notice.
if [ "$#" -eq 3 ] && [ "$1" = --md5-notice ]; then
    copy_md5_notice "$2" "$3"
    exit 0
fi

cd "$(dirname "$0")/.."
root=${CARGO_TARGET_DIR:-target}
target=$root
if [ "$#" -ne 0 ]; then
    if [ "$#" -ne 2 ] || [ "$1" != --target ] || [ "$2" != aarch64-unknown-linux-gnu ]; then
        echo "Usage: sh tools/build-c-api.sh [--target aarch64-unknown-linux-gnu]" >&2
        exit 2
    fi
    target=$root/$2
fi
cargo build -p de265-ffi --release --offline --locked --target-dir "$root" "$@"
sdk="$target/de265"
mkdir -p "$sdk/lib/pkgconfig" "$sdk/lib/cmake/libde265" "$sdk/include/libde265"
# A concurrent test may still have the previous library mapped.
tmp=$(mktemp "$sdk/lib/.libde265.XXXXXX")
trap 'rm -f "$tmp"' EXIT
cp -p "$target/release/libde265.so" "$tmp"
mv -f "$tmp" "$sdk/lib/libde265.so.0"
trap - EXIT
ln -sfn libde265.so.0 "$sdk/lib/libde265.so"
cp crates/de265-ffi/include/libde265/*.h "$sdk/include/libde265/"
cp crates/de265-ffi/cmake/*.cmake "$sdk/lib/cmake/libde265/"
cp COPYING COPYING.LESSER NOTICE "$sdk/"
copy_md5_notice . "$sdk"
cp docs/C-API.md "$sdk/"
cp crates/de265-ffi/examples/decode.c crates/de265-ffi/examples/gstde265sdk.c "$sdk/"
cat > "$sdk/lib/pkgconfig/libde265.pc" <<'PC'
prefix=${pcfiledir}/../..
exec_prefix=${prefix}
libdir=${exec_prefix}/lib
includedir=${prefix}/include

Name: libde265
Description: Rust HEVC decoder, libde265 ABI with WPP and tile workers
Version: 1.1.3
Libs: -L${libdir} -lde265
Cflags: -I${includedir}
PC
echo "C SDK: $sdk"
