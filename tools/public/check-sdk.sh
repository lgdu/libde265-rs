#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-or-later
# Called by check-public.sh with the verified Main 10 input and CLI output.
set -eu
umask 077
unset CDPATH LD_PRELOAD LD_AUDIT LD_LIBRARY_PATH CMAKE_PREFIX_PATH libde265_DIR
export LC_ALL=C LD_BIND_NOW=1
if [ "$#" -ne 3 ]; then
    echo "Usage: sh tools/public/check-sdk.sh SDK main10.h265 verified.yuv" >&2
    exit 2
fi
tools=$(cd "$(dirname "$0")/.." && pwd -P)
sdk=$(cd "$1" && pwd -P)
lib=$sdk/lib/libde265.so.0
TMPDIR=$(cd "${TMPDIR:-/tmp}" && pwd -P)
export TMPDIR
work=$(mktemp -d "$TMPDIR/de265-sdk.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM

# Include both non-C symbols used by upstream dec265 in the exact export set.
api=$tools/reference/de265-symbols.txt
test "$(grep -c '^de265_' "$api")" -eq 56
sort --check --unique "$api"
printf '%s\n' _Z3MSEPKhiS0_iii _Z4PSNRd > "$work/expected"
cat "$api" >> "$work/expected"
nm -D --defined-only "$lib" > "$work/symbols"
awk '{ print $NF }' "$work/symbols" | sort > "$work/actual"
diff -u "$work/expected" "$work/actual"
readelf -d "$lib" > "$work/dynamic"
grep -E '\(SONAME\).*\[libde265\.so\.0\]$' "$work/dynamic"
printf 'PASS  56 public C symbols and 2 dec265 helpers\n'

# Compile the same SDK example as C++ and as a downstream CMake C project.
# Check actual loader resolution without an LD_LIBRARY_PATH override.
c++ -std=c++11 -Wall -Wextra -Werror -x c++ "$sdk/decode.c" -I"$sdk/include" \
    -L"$sdk/lib" -Wl,-rpath,"$sdk/lib" -lde265 -o "$work/client"
mkdir "$work/src"
cp "$tools/release/cmake-client/CMakeLists.txt" "$sdk/decode.c" "$work/src/"
cmake -S "$work/src" -B "$work/build" -DCMAKE_BUILD_TYPE=Release -DCMAKE_PREFIX_PATH="$sdk"
cmake --build "$work/build" --config Release
for exe in "$work/client" "$work/build/decode"; do
    ldd "$exe" > "$work/linked"
    grep -F "libde265.so.0 => $lib (" "$work/linked" || {
        cat "$work/linked" >&2
        exit 1
    }
    "$exe" < "$2" > "$work/output.yuv"
    cmp "$3" "$work/output.yuv"
done
printf 'PASS  C++ and downstream CMake clients match verified Main 10 YUV\n'
