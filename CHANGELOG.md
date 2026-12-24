# Changelog

## 0.1.2 (2026-12-24)

- Restore inline AVX2 arithmetic in both passes of the 8×8 inverse
  transform on Rust 1.85.0. Keep the byte shuffle in the x86 motion
  filter inside the function with the required CPU features.
- Inspect the packaged shared library on x86-64 and ARM64 for out-of-line
  SIMD intrinsics. Check instructions in the transform and motion kernels.
- Retain Rust 1.85, runtime CPU selection and the libde265 v1.1.3 C ABI.
- See the [v0.1.2 candidate photo measurements](docs/BENCHMARKS.md#comparison-with-v011)
  for same-host comparisons with the published v0.1.1 SDKs.

## 0.1.1 (2026-12-24)

- Fix slow x86-64 decoding in the 16×16 and 32×32 AVX2 inverse
  transforms built with Rust 1.85.0. Both directions now use a private
  function with an explicit AVX2 target feature. The packager checks
  the resulting instructions. CPU detection and scalar fallback are unchanged.
- Keep Rust 1.85 as the minimum supported version, the `libde265.so.0`
  SONAME and the upstream C version `1.1.3`.
- See the [v0.1.1 candidate photo measurements](docs/BENCHMARKS.md#comparison-with-v010) for the direct
  HEVC and libheif 1.23.7 comparisons, including the v0.1.0 regression.

## 0.1.0

The first release pairs a [source archive and two dynamic SDKs](docs/RELEASE.md#release-assets)
for glibc Linux on x86-64 and little-endian ARM64. The workspace and the
optional GStreamer example use `0.1.0`. The C API, pkg-config and CMake
retain `1.1.3` for compatibility with libde265 v1.1.3. Use the package
digest or source revision to identify the build.

### Decoder and integration

- Decode HEVC elementary streams in Rust, with picture reordering,
  conformance cropping and optional decoded-picture hash checks. See
  [command-line and Rust usage](docs/USAGE.md).
- Build a relocatable Linux SDK providing `libde265.so.0`, the C headers,
  pkg-config and CMake metadata. See the [C API](docs/C-API.md) and the
  [trial and rollback instructions](docs/RELEASE.md#trial-and-rollback).
- Select scalar, x86-64 SIMD or AArch64 NEON kernels at runtime. Parallel
  work depends on the stream and the worker count requested by the caller.

### Correctness and compatibility

- Account for the selected temporal layer when buffering and delivering
  pictures. Correct display counts at random access boundaries.
- Skip all slices of a suppressed random access skipped leading (RASL)
  picture, including dependent slice segments. This fixes a spurious
  missing-slice error when decoding from a clean random access point.
- Count suffix SEI NAL units attached to suppressed RASL pictures towards
  the per-picture [C limit](docs/C-API.md#security-limits).
- Apply changes to deblocking and SAO settings through picture finalization.
  Preserve already queued pictures.
- Respect the caller's C security limits for image size, individual NAL
  units and suffix SEI counts. The native Rust API has separate budgets.
- Retain documented differences from the reference implementation when
  independent evidence supports the Rust output. Check [known differences
  and coverage](docs/COMPATIBILITY.md) before deploying.

### Verification and historical results

- Run the offline SDK and decoder checks with the two [bundled synthetic
  streams](docs/PROVENANCE.md#bundled-streams). The hosted Linux workflow also
  checks structure layouts, display order and worker reuse.
- [Historical benchmark data](docs/BENCHMARKS.md#historical-study) cover direct HEVC and libheif
  whole-image decoding separately. They predate the latest fixes.
- [Random access checks](docs/COMPATIBILITY.md#random-access-and-suffix-sei)
  covered 15 complete streams on native Linux ARM64 and cloud Linux
  x86-64, including multi-slice leading pictures. Both systems also
  passed 97 C ABI comparisons with the decoder from `9c280ef`. Queue
  pressure and external buffer release were rechecked on both systems.
- [Control timing and picture delivery](docs/COMPATIBILITY.md#checks-on-the-fixed-revision)
  were verified on native ARM64 and cloud x86-64 with `5d0fc6a`, including
  97 complete-stream C ABI comparisons on each system.
- Two ARM64 processes using `9c280ef` completed 38 full passes in the
  [4K Main 10 endurance test](docs/COMPATIBILITY.md#endurance). They ran
  together for about 25 h 13 min and exited cleanly. Both averaged
  below the 29.97 fps source rate. There were 59 within-pass gaps over
  200 ms. The earlier x86-64 run on `c371e94` has 14 verified hours.
- [SIMD and reset checks](docs/COMPATIBILITY.md#simd-and-reset) covered
  seven complete streams on ARM64 and x86-64. Across both libraries,
  196 decodes (2,828 frames) matched in frame counts, visible pixels
  and C API traces for the same input and pass.
