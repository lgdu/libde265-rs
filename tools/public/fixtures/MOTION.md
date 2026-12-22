# Synthetic Main profile motion test

[`motion-wpp.h265`](motion-wpp.h265) is the complete Annex B output of a single
libx265 encode. FFmpeg's `testsrc2` generates every input frame. No external
video, audio, photographs or fonts are required. The encoder output is stored
unchanged.

## Coverage

| Property | Expected value |
| --- | --- |
| Input | 117,653 bytes, Main profile, level 2, 24 frames/s |
| Coded picture | 320 × 240, 8-bit 4:2:0, four rightmost luma columns cropped |
| Visible picture | 316 × 240 Y, two 158 × 120 chroma planes |
| Pictures | 75, including 1 I, 16 P and 58 B, one slice per picture |
| Reordering | First six picture order counts in decode order are 0, 4, 2, 1, 3, 10 |
| Parallelism | 5 × 4 CTUs of size 64, WPP enabled, tiles disabled, three entry points per slice |
| Filtering | Deblocking enabled, luma and chroma SAO enabled on all 75 slices |
| Integrity | 75 suffix SEI units, each with decoded picture MD5 for Y, Cb and Cr |

The [SHA-256 manifest](motion-wpp.sha256) covers both the original stream and
the complete visible output in display order. Each frame contributes 113,760
bytes of planar Y, Cb and Cr without stride padding, for 8,532,000 bytes total.
The raw YUV file is generated locally. The suffix SEI hashes cover the decoded
picture before cropping and check a different region.

## Reproduce

Run these commands from this directory. The original encoder environment was
Debian amd64 with FFmpeg `7:7.1.5-0+deb13u1` and `libx265-215` package `4.1-2`
(x265 `4.1+1-1d117be`). [generate.sh](generate.sh) pins the filter, rate,
frame count and encoder options. It disables CPU-specific assembly during
generation, keeps four WPP rows and omits the encoder identification string.
Other builds may produce different bytes. Review any mismatch before using
a new stream as a reference.

```sh
sh generate.sh reproduced
```

To reproduce the independent pixel check, pass a fresh output directory and an
FFmpeg decoder built from [a969c0ca](https://github.com/FFmpeg/FFmpeg/commit/a969c0ca8ab42e99afa652baf1b724a241893a39).
Configure that build with `--extra-version=a969c0ca8ab42e99afa652baf1b724a241893a39`
so the script can verify its version string. The system FFmpeg on `PATH` still
performs the encode. The script checks the compressed bytes before decoding
and verifies both digests afterwards.

```sh
sh generate.sh verified /path/to/reference/ffmpeg
```

We checked the complete YUV against [libde265 v1.1.3](https://github.com/strukturag/libde265/tree/v1.1.3)
on Linux x86-64 with 0 and 4 workers and also with scalar decoding at 0 workers.
All three outputs matched byte for byte with picture hash checking enabled.
To repeat the two worker configurations, set `build` to the upstream CMake
build directory.

```sh
for workers in 0 4; do
    LD_LIBRARY_PATH="$build/libde265" "$build/dec265/dec265" \
        -q -c -t "$workers" -o "verified/upstream-$workers.yuv" verified/motion-wpp.h265
    cmp verified/motion-wpp.yuv "verified/upstream-$workers.yuv"
done
```

For independent WPP evidence, use the system FFmpeg's header trace. Expect
`entropy_coding_sync_enabled_flag` set to 1 and all 75 occurrences of
`num_entry_point_offsets` equal to 3. The hash type is 0 for MD5.

```sh
ffmpeg -nostdin -v info -f hevc -i verified/motion-wpp.h265 \
    -map 0:v:0 -c:v copy -bsf:v trace_headers -f null - 2>verified/headers.log
awk '/entropy_coding_sync_enabled_flag |num_entry_point_offsets |hash_type / {
    print $5, $NF
}' verified/headers.log | sort | uniq -c
```
