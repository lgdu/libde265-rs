#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-or-later
# Offline Linux smoke check. --full adds C++, CMake, ELF and WPP checks.
set -eu
umask 077
unset CDPATH LD_PRELOAD LD_AUDIT LD_LIBRARY_PATH PKG_CONFIG_PATH PKG_CONFIG_SYSROOT_DIR
export LC_ALL=C
if [ "$#" -gt 1 ] || { [ "$#" -eq 1 ] && [ "$1" != --full ]; }; then
    echo "Usage: sh tools/check-public.sh [--full]" >&2
    exit 2
fi
case "$(uname -sm)" in
    "Linux x86_64"|"Linux aarch64") ;;
    *) echo "Expected native Linux x86-64 or little-endian ARM64" >&2; exit 1 ;;
esac

tmpdir=$(cd "${TMPDIR:-/tmp}" && pwd -P)
cd "$(dirname "$0")/.."
root=$(pwd -P)
input=f8f2396668f2a8c1f33117d3cfe559ed9900b31162b793b4150f0b49876c1173
visible=fe72f82499d563653fb5a4cd1c3ed1fba9f0b9c043f50751c1f4bfbb2eb73226
work=$(mktemp -d "$tmpdir/de265-public.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
stream=$work/main10.h265
cp crates/de265-core/tests/data/main10.h265 "$stream"
(cd "$work" && printf '%s  main10.h265\n' "$input" | sha256sum --check --strict -)

# Keep the installed toolchain, but use an empty Cargo home and target.
# Do not inherit profiling flags, wrappers or release profile overrides.
build_public_release() {
    env -i PATH="$PATH" HOME="$HOME" LC_ALL=C TMPDIR="$work" \
        RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" RUSTUP_AUTO_INSTALL=0 \
        ${RUSTUP_TOOLCHAIN:+RUSTUP_TOOLCHAIN="$RUSTUP_TOOLCHAIN"} \
        CARGO_HOME="$work/cargo" CARGO_TARGET_DIR="$work/target" "$@"
}
if [ "$#" -eq 1 ]; then
    build_public_release cargo build --release --locked --offline --workspace
else
    build_public_release cargo build --release --locked --offline -p de265-cli --bin de265-decode
fi
build_public_release sh tools/build-c-api.sh

# A relative prefix keeps pkg-config flags free of shell escapes even when
# the source tree or TMPDIR contains spaces. Never fall back to a system .pc.
cd "$work/target"
export PKG_CONFIG_LIBDIR=de265/lib/pkgconfig
pkg-config --print-errors --exact-version=1.1.3 libde265
flags=$(pkg-config --define-variable=prefix=de265 --cflags --libs libde265)
set -f
# shellcheck disable=SC2086
cc -std=c11 -Wall -Wextra -Werror de265/decode.c $flags -o client
release/de265-decode --check-hash "$stream" > cli.yuv
printf '%s  cli.yuv\n' "$visible" | sha256sum --check --strict -
test "$(wc -c < cli.yuv)" -eq "$((6 * 94 * 66 * 3))"

export LD_LIBRARY_PATH=./de265/lib
ldd ./client > linked.txt
grep -F "libde265.so.0 => $LD_LIBRARY_PATH/libde265.so.0 (" linked.txt || {
    cat linked.txt >&2
    exit 1
}
./client < "$stream" > client.yuv
cmp cli.yuv client.yuv
printf 'PASS  6 frames, 94x66 Main 10, CLI and C SDK YUV SHA-256 %s\n' "$visible"

if [ "$#" -eq 1 ]; then
    unset LD_LIBRARY_PATH PKG_CONFIG_LIBDIR
    export TMPDIR="$work"
    sdk=$work/target/de265
    sh "$root/tools/public/check-sdk.sh" "$sdk" "$stream" "$work/target/cli.yuv"
    sh "$root/tools/public/check-motion.sh" "$sdk"
    cp "$root/tools/public/fixtures/motion-wpp.h265" .
    manifest="$root/tools/public/fixtures/motion-wpp.sha256"
    grep '  motion-wpp\.h265$' "$manifest" | sha256sum --check --strict -
    release/de265-decode --accel scalar --check-hash motion-wpp.h265 > scalar.yuv
    release/de265-decode -t 4 --check-hash - < motion-wpp.h265 > motion-wpp.yuv
    sha256sum --check --strict "$manifest"
    cmp scalar.yuv motion-wpp.yuv
    echo 'PASS  CLI scalar and 4 workers match all visible motion samples'
fi
