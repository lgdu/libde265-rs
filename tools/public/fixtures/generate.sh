#!/bin/sh
# SPDX-License-Identifier: LGPL-3.0-or-later
# Reproduce the synthetic Annex B fixture in a fresh directory.
set -eu
unset CDPATH
export LC_ALL=C
if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    echo "Usage: $0 NEW_DIRECTORY [REFERENCE_FFMPEG]" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd -P)
mkdir -- "$1"
out=$(cd "$1" && pwd -P)
manifest=$here/motion-wpp.sha256

# Keep wavefront processing enabled and omit the encoder build string.
params=asm=0:pools=2:frame-threads=1:info=0:keyint=96:scenecut=0
params=$params:wpp=1:hash=1:sao=1:deblock=1:crf=24:bframes=5:b-adapt=2:bframe-bias=15
ffmpeg -nostdin -n -loglevel error -cpuflags 0 -filter_threads 1 \
    -f lavfi -i 'testsrc2=size=316x240:rate=24,format=yuv420p' \
    -frames:v 75 -c:v libx265 -preset medium -x265-params "$params" \
    -f hevc "$out/motion-wpp.h265"

# Only decode after matching both the pinned digest and the complete original.
(cd "$out" && grep '  motion-wpp\.h265$' "$manifest" | sha256sum -c -)
cmp "$here/motion-wpp.h265" "$out/motion-wpp.h265"
if [ "$#" -eq 2 ]; then
    revision=a969c0ca8ab42e99afa652baf1b724a241893a39
    "$2" -version > "$out/reference-version.txt"
    grep -F "$revision" "$out/reference-version.txt" >/dev/null || {
        echo "Expected reference FFmpeg built from $revision" >&2
        exit 1
    }
    "$2" -nostdin -n -v error -xerror -threads 1 -f hevc -i "$out/motion-wpp.h265" \
        -map 0:v:0 -pix_fmt yuv420p -fps_mode passthrough -f rawvideo "$out/motion-wpp.yuv"
    test "$(wc -c < "$out/motion-wpp.yuv")" -eq 8532000
    (cd "$out" && sha256sum -c "$manifest")
fi
