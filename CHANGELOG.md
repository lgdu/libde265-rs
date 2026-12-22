# Changelog

## Unreleased source preview

This preview targets the libde265 v1.1.3 C ABI. The Rust workspace uses
`0.1.0-rc.1` during development. Identify a preview by its archive digest
or source revision. The compatibility version cannot distinguish builds.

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

### Verification

- Run the offline SDK and decoder checks with the two [bundled synthetic
  streams](docs/PROVENANCE.md#bundled-streams). The hosted Linux workflow also
  checks structure layouts, display order and worker reuse.
- [Historical benchmark data](docs/BENCHMARKS.md) cover direct HEVC and libheif
  whole-image decoding separately. They predate the latest fixes.
- [Random access checks](docs/COMPATIBILITY.md#random-access-and-suffix-sei)
  covered 15 complete streams on native Linux ARM64 and cloud Linux
  x86-64, including multi-slice leading pictures. Both systems also
  passed 97 C ABI comparisons with the decoder from `9c280ef`. Queue
  pressure and external buffer release were rechecked on both systems.
- [Control timing and picture delivery](docs/COMPATIBILITY.md#checks-on-the-fixed-revision)
  were verified on native ARM64 and cloud x86-64 with `5d0fc6a`, including
  97 complete-stream C ABI comparisons on each system.
- In the [earlier endurance test](docs/COMPATIBILITY.md#endurance), two
  ARM64 processes running `c371e94` completed over 24 hours together
  and exited cleanly. Only 14 hours of x86-64 records were verified.
  This review includes no verified 24-hour result for `5d0fc6a` or `9c280ef`.
