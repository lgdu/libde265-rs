#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-or-later
# Decode a complete synthetic Main stream with an already built Linux C SDK.
set -eu
umask 077
unset CDPATH LD_PRELOAD LD_AUDIT LD_LIBRARY_PATH
export LC_ALL=C LD_BIND_NOW=1
if [ "$#" -ne 1 ]; then
    echo "Usage: sh tools/public/check-motion.sh SDK" >&2
    exit 2
fi
src=$(cd "$(dirname "$0")" && pwd -P)
sdk=$(cd "$1" && pwd -P)
test -f "$sdk/include/libde265/de265.h"
test -f "$sdk/lib/libde265.so.0"
tmpdir=$(cd "${TMPDIR:-/tmp}" && pwd -P)
work=$(mktemp -d "$tmpdir/de265-motion.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
export TMPDIR="$work"

input=3c823d42e9e7f172fde93d5d65b4e1e2ac55e84b6d1dbdf8b689de47a0892443
visible=6bf723a7a5304ce3a5a11941dbe2788202f1e4ddafc92ae0aa18b56d693fc401
cd "$work"
printf '%s  motion-wpp.h265\n%s  motion-wpp.yuv\n' "$input" "$visible" |
    cmp - "$src/fixtures/motion-wpp.sha256"
cp "$src/fixtures/motion-wpp.h265" .
printf '%s  motion-wpp.h265\n' "$input" | sha256sum --check --strict -
cc -std=c11 -Wall -Wextra -Werror -O2 -I"$sdk/include" "$src/motion.c" \
    -L"$sdk/lib" -lde265 -o motion
export LD_LIBRARY_PATH="$sdk/lib"
ldd ./motion > linked.txt
grep -F "libde265.so.0 => $sdk/lib/libde265.so.0 (" linked.txt || {
    cat linked.txt >&2
    exit 1
}
for workers in 0 4; do
    ./motion "$workers" motion-wpp.h265
    for path in whole.yuv split.yuv pressure.yuv; do
        printf '%s  %s\n' "$visible" "$path" | sha256sum --check --strict -
    done
done
printf 'PASS  75 frames, 316x240 Main WPP, SEI, 0/4 workers, YUV SHA-256 %s\n' "$visible"
