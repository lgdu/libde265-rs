# Compatibility and known differences

The replacement target is the public C ABI of libde265 v1.1.3 on
glibc Linux x86-64 and little-endian AArch64. Test the exact
[Linux SDK](RELEASE.md#release-assets) with your application before deployment.
Results tied to earlier revisions describe those builds only.
The [offline check](../tools/check-public.sh) exercises one complete Main
10 stream by default. Its `--full` mode adds the synthetic Main WPP stream,
SDK symbol checks and downstream clients. The wider observations below
come from integration testing and describe the limits of that evidence.

## 0.1.2 candidate checks

The release packager built a native SDK on each of the two Linux hosts
using Rust 1.85.0. Both passed 97 complete-stream ABI comparisons against
libde265 v1.1.3. We checked all 56 C exports, C layouts, queue pressure,
external buffers, worker teardown and reset. A separate comparison ran
seven complete streams through upstream, the v0.1.1 SDK and the candidate.
Each mode decoded once and then replayed after a reset. Visible YUV plane
hashes, frame counts and API traces matched for each input and stage across
294 decodes (4,242 frames). The x86-64 modes were scalar, SSE4.1, AVX2
and automatic. The ARM64 modes were scalar, NEON and automatic.
On both hosts, eight additional kernel tests covered inverse transforms,
motion phases, signed samples and unaligned spans. Static instruction
checks inspect the SDK. They do not count kernel executions.
The [photo study](BENCHMARKS.md) describes same-host pixel checks and
cross-host differences. Earlier endurance measurements apply only to
the builds identified below.

## What an application can use

| Area | Coverage and boundaries |
| --- | --- |
| C and C++ | The [public header](../crates/de265-ffi/include/libde265/de265.h), 56 public C functions, structure layouts and `libde265.so.0`. Two additional quality helpers support the upstream `dec265` client. Private C++ classes and static linking are outside this ABI. |
| Rust | The [local crates](USAGE.md#streaming-video) are unpublished. Pin the source revision. The Rust API may change independently of the C ABI. |
| Input | Annex B elementary streams and complete NAL units. Container parsing, Grid assembly, rotation, color conversion and HDR presentation belong to the caller or its media framework. |
| Video | Base-layer I, P and B pictures, multiple slices, tiles, wavefront parallel processing, reference reordering, long-term references, conformance cropping and parameter changes at random access points. Separate color planes, enhancement layers and cross-resolution reference scaling are unsupported. |
| Pixel formats | Monochrome, 4:2:0, 4:2:2 and 4:4:4. Main and Main 10 have the broadest coverage. Tests of 13–16-bit and mixed-depth content rely on synthetic samples. Coverage of high-depth range extension combinations is limited. |
| Execution | Serial decoding by default, up to 32 workers per context, scalar fallback and CPU dispatch for AVX2, SSE4.1 or NEON. Parallel reconstruction depends on the stream's entry points. Small images may complete faster on the caller. |

The C version functions, headers, pkg-config file and CMake package
advertise `1.1.3`. Software that selects a decoding path by this version
will see the compatibility target. Check which library the application
actually loads using the [deployment guide](RELEASE.md#trial-and-rollback).

## Output and control timing

Count displayed pictures after flushing and draining. Some decoded
pictures are used only as references. Others may still be waiting for a
random access point to determine whether they should be output. Rust
follows the HEVC picture suppression and reordering rules where the
upstream decoder displays extra pictures.

| Complete stream | Selection | Rust and reference | libde265 v1.1.3 |
| --- | --- | ---: | ---: |
| RAP_B | All layers | 80 | 83 |
| BUMPING_A | Highest temporal ID 0 | 24 | 24 |
| BUMPING_A | Highest temporal ID 1 | 29 | 35 |
| BUMPING_A | Highest temporal ID 2 | 35 | 46 |
| BUMPING_A | Highest temporal ID 3, all layers | 49 | 66 |

RAP_B includes a new sequence starting with a CRA picture after EOS.
Its display count follows the ITU reference. HM 16.20 supplied the
per-layer references for BUMPING_A. The selected layer determines the
decoded picture buffer and reorder constraints when the first slice
activates the sequence parameters.

When changing deblocking or sample adaptive offset (SAO) during decoding,
the new setting can affect the current picture until the decoder finalizes
it. Returning from the last slice can precede that step. A picture already
in the display queue keeps its pixels.

### Random access and suffix SEI

When decoding starts at a clean random access (CRA) picture, some leading
pictures may refer to earlier pictures that are unavailable. The decoder
skips all segments of each suppressed RASL picture, including dependent
segments. Its suffix SEI NAL units still count towards the per-picture
[C limit](C-API.md#security-limits). No output hash is required for a
suppressed picture.

On native Linux ARM64 and cloud Linux x86-64, the Rust and upstream C
decoders matched the frame counts and visible YUV on 15 complete streams
(465 frames per pass) with zero and four workers. Both systems decoded
the streams locally and compared the outputs with recorded HM 16.20 and
FFmpeg results from x86-64. The multi-slice CRA case now delivers all
32 frames. The earlier Rust build stopped at error 16 before delivering
any frames. With different VPS and SPS reorder limits, Rust delivered
the first picture earlier than v1.1.3. Both delivered the same 32 frames
after draining.

The decoder from `9c280ef` passed 97 C ABI comparisons on complete
streams on each system. Separate builds of that decoder on both systems
also exercised full output queues with six streams and both default and
external allocation. On each system, the two libraries agreed on all
16,876 decode steps, including 5,544 buffer-full responses. The Rust
decoder returned all 3,124 external buffers it acquired. These integration
streams are separate from the two bundled samples.

### Checks on the fixed revision

Revision `5d0fc6a` passed 97 C ABI comparisons on complete streams, 96
picture delivery boundaries and 186 temporal selection and reset cases
on each of two Linux systems, native ARM64 and a cloud x86-64 host.
The ARM64 comparison used the recorded HM 16.20 outputs. Under temporal
selection, upstream displayed extra pictures in 44 of the 186 cases.
The filter checks matched upstream on all 136 common cases. The x86-64
host also ran 40 additional wavefront cases.

Two interleaved batches on ARM64 compared single-thread video decoding
with `b3c9e80`. Main throughput fell by 2.19% in the first batch and
0.18% in the second. Using all 12 samples per library, the median FPS
changed by −0.52% for Main and +0.13% for 4K Main 10. In a separate
four-batch cloud x86-64 comparison, the changes were −0.73% and −0.49%.
These video measurements are independent of the [photo benchmarks](BENCHMARKS.md).

## SIMD and reset

On Linux, the Rust decoder from `9c280ef` and upstream libde265 v1.1.3
decoded the same seven complete streams with zero worker threads. Both
systems used standard Release builds with SIMD enabled and no PGO. For
each library, input and mode, the client decoded and drained the stream,
called `de265_reset` and replayed it on the same context without setting
the mode again. The counts include both libraries and both passes.

| Host | Modes requested through the C API | Decodes | Frames |
| --- | --- | ---: | ---: |
| ARM64 | Scalar, NEON, automatic | 84 | 1,212 |
| x86-64 | Scalar, SSE4.1, AVX2, automatic | 112 | 1,616 |
| Total | | 196 | 2,828 |

On each host, all visible samples matched the upstream scalar output
byte for byte. For each input and pass, both hosts produced the same
frame counts, SHA-256 digests of the visible YUV output and individual
planes, and C API traces. Both libraries reported the same change after
reset. On the first three decode calls, the maximum and current temporal
IDs were both 6 on the initial pass and both 0 on replay. Both libraries
drained and released every context successfully.

A separate Rust probe reported NEON on ARM64 and AVX2 on x86-64 in
automatic mode. Individual operations can still use scalar code. The
probe did not count kernel invocations. The seven-stream integration
suite requires inputs beyond the two bundled samples.

## Endurance

### ARM64 with `9c280ef`

A separate full pass of a 119,610-frame 4K Main 10 stream matched
FFmpeg in frame count and SHA-256 of the visible YUV. The endurance
run used the same complete stream without hashing pixels. Two processes
ran concurrently for about 25 h 13 min, each with two workers. After
24 hours each finished its current pass. Including the longer process's
final two minutes, they decoded 4,545,180 frames in 38 complete passes.
Each process drained after every pass, reset its context 18 times,
released both workers and exited successfully.

| Measurement | Process 0 | Process 1 |
| --- | ---: | ---: |
| Complete passes | 19 | 19 |
| Mean throughput (fps) | 24.991 | 25.024 |
| Peak RSS (MiB) | 131.98 | 132.25 |
| Change in median RSS (KiB) | +96 | +12 |
| P99 delivery gap (ms) | 90.966 | 91.269 |
| Longest gap (ms) | 2,023.023 | 2,450.522 |
| Gaps over 200 ms | 30 | 29 |

Median RSS changed little between the early (20–40%) and late
(75–95%) portions of each run. RSS after decoder release was still
above startup in both processes. A single sample before exit cannot
establish the cause of retained memory or rule out a small leak.

Both processes averaged over 24 fps but fell short of the 29.97 fps
source rate. The gap statistics exclude startup and transitions between
passes. Of the 59 gaps over 200 ms, none recurred at the same output
position on another pass in the same process. The longest gaps in both
processes occurred at picture 449 of the first pass. These measurements
do not establish the cause or guarantee real-time delivery.

### Earlier runs

On `c371e94`, two ARM64 processes ran together for 24 h 16 min and
completed 19 and 18 passes including the time the longer process ran
alone. Both drained, released their workers and exited successfully.
Peak RSS was 132.49 and 131.95 MiB. Average rates were 25.04 and
24.63 fps with 64 within-pass gaps over 200 ms.

The x86-64 run on `c371e94` yielded 14 hours of verified concurrent
records. Final resource release and process exits could not be verified.
There is no verified 24-hour result for `5d0fc6a` on either system or
for `9c280ef` on x86-64.

## HEIC, HIF and color

Integration tests with unmodified libheif 1.18.0 and 1.23.7 covered
21 primary images, 13 thumbnails and 5 HDR gain maps. The comparison
kept the host and libheif version fixed, replaced the HEVC library,
then restored the original. Visible output matched within each comparison.
The checks covered gain map decoding only. HDR composition remains unverified.

One primary image signaled limited range in the container and full range
in the HEVC stream. With libheif 1.23.7, a client that rejected warnings
refused that image before, during and after the swap. A client that
accepted this specific warning received identical visible pixels in
all three stages. libheif 1.18.0 did not issue the warning.

Applications comparing image digests should distinguish three stages.

1. **Decoder output.** Compare visible rows of each native Y, Cb and Cr
   plane with the same sampling and bit depth. Skip padding, and handle
   monochrome as Y only. High-depth crop offsets in Rust account for
   the bytes per sample. This corrects a difference from upstream.
2. **Container output.** libheif can assemble, transform or convert
   pixels. In a libheif 1.23.7 comparison, five primary images and two
   thumbnails differed across architectures with both decoders. A
   same-host library swap isolates decoder differences more reliably.
3. **Exported file.** Check the writer's diagnostics, size and actual
   pixels. In one setup with libpng 1.6.43, three PNG exports were empty
   despite successful exit codes. The same profile error occurred with
   both libraries. The corresponding Y4M outputs matched.

The [C image accessors](../crates/de265-ffi/src/image.rs) preserve the
v1.1.3 VUI mapping. They report some signaled values as 2 (unspecified),
including P3 primaries 12, HLG transfer 18 and ICtCp matrix 14. With no
color description the three identifiers default to 2. The full-range
flag is independent and defaults to zero. The native Rust `Frame.colour`
retains the original signaled values when present. If color metadata
matters, check both container metadata and the stream's signaling.

## Lifecycle and resource use

- A C reset keeps parsed parameter sets, unread warnings, configuration
  and workers. It clears buffered input, end markers and pictures. A Rust
  `Decoder::reset()` also clears parameter sets. Use `reset_for_seek()` to
  keep them and reset your NAL parser separately.
- A single C worker request still creates a worker. The caller may carry
  out eligible tasks directly. Pool reuse and callback timing can differ
  from v1.1.3. A [custom allocator](C-API.md#custom-allocators) receives
  independent output buffers. Size its pool for delayed picture retrieval
  and release every successful allocation through its original callbacks.
- C checks supplied picture hashes for output pictures when enabled.
  Rust's `Decoder::verified()` requires a hash for each accepted picture.
  Warning order, diagnostics and concealment behavior may differ.
- The [C limits](C-API.md#security-limits) and [native Rust budgets](USAGE.md#resource-limits-in-rust)
  differ. Bound queued data and whole-process resources separately. An
  application may also impose limits in its container or plugin layer.

For performance methodology, see [the photo benchmarks](BENCHMARKS.md).
For reproducible integration differences, see [contributing](../CONTRIBUTING.md).
Use [private reporting](../SECURITY.md) for security concerns.
