# libde265-rs

**HEVC decoding in Rust with the libde265 C ABI.** Decode HEIC/HIF photos through unmodified libheif and HEVC video through the library or CLI. Independently maintained, based on [libde265 v1.1.3](https://github.com/strukturag/libde265/tree/ba62bf4cfb3242f3bf0a45617ff09e35236e4d82).

[简体中文](README.zh-CN.md) · [Quick start](#quick-start) · [Performance](#performance) · [C API](docs/C-API.md) · [CLI and Rust examples](docs/USAGE.md) · [Contributing](CONTRIBUTING.md)

**[Latest release · v0.1.0](https://github.com/lgdu/libde265-rs/releases/tag/v0.1.0)** · [Source and dynamic SDKs](docs/RELEASE.md#release-assets) for Linux (glibc, x86-64 or ARM64 LE) · [Install and roll back](docs/RELEASE.md)

## Performance

We measured the **v0.1.1 release candidate** on 21 HEIC/HIF photos from phones, tablets and cameras. With **libheif 1.23.7**, whole-image speed relative to libde265 v1.1.3 was **2.110× on ARM64** and **1.404× on x86-64**. A ratio of 1× means equal speed.

![Direct HEVC speed was 3.031× on ARM64 and 1.704× on x86-64 relative to upstream. Whole-image speed was 2.110× and 1.404×.](docs/benchmarks/speedup.svg)

- **Direct HEVC** decodes pre-extracted NAL units on the calling thread with zero workers. Timing includes creating and freeing each tile decoder.
- **Whole image** starts with a file in memory. Unmodified libheif 1.23.7 parses the container, decodes up to four Grid tiles in parallel and assembles the image at native bit depth and chroma. The timer excludes disk I/O and RGB export.

**What changed on x86-64?** The candidate fixes repeated function calls in the AVX2 inverse transforms. On the same AMD EPYC host it was **2.300× as fast as v0.1.0** for direct decoding and **1.595× as fast** for whole images. All 21 improved over v0.1.0 in the first batch. On P21, direct decoding remained at 0.894× upstream speed in two batches. Whole-image speed measured 0.998× and 0.972×. [Compare the builds](docs/BENCHMARKS.md#comparison-with-v010)

### Peak memory

Direct decoding used less peak process memory than upstream on all 21 photos on both hosts. With libheif assembling whole images, peak RSS was lower for 12 photos on ARM64 and 9 on x86-64.

![Change in peak RSS on ARM64 and x86-64, respectively. Direct HEVC −25.55% and −20.65%. Whole image −1.34% and −1.14%.](docs/benchmarks/peak-rss.svg)

<details>
<summary><strong>All 21 photos, comparison counts and test conditions</strong></summary>

Each pair of markers represents the same photo on both machines. The IDs match the [v0.1.1 measurements](docs/benchmarks/v0.1.1.csv).

![Whole-image speed ranges from 1.492 to 3.127× on ARM64 and 0.998 to 1.744× on x86-64.](docs/benchmarks/by-photo.svg)

| Measurement | CPU | Speed | Faster | Peak RSS change | Lower RSS |
| --- | --- | ---: | ---: | ---: | ---: |
| Direct HEVC | ARM64 | 3.031× | 21/21 | −25.55% | 21/21 |
| Direct HEVC | x86-64 | 1.704× | 20/21 | −20.65% | 21/21 |
| Whole image | ARM64 | 2.110× | 21/21 | −1.34% | 12/21 |
| Whole image | x86-64 | 1.404× | 20/21 | −1.14% | 9/21 |

We divided the upstream median time by the SDK median time for each photo over six interleaved rounds, then took the geometric mean of the 21 ratios. RSS change uses SDK divided by upstream minus one. Both Linux hosts used Release builds with SIMD and no PGO. ARM64 used two Neoverse N1 cores. The x86-64 host reported an AMD EPYC with two cores and four logical CPUs.

</details>

Swapping decoders preserved all visible pixels on each host. Across hosts, 5 of 21 whole-image hashes differed even with upstream. One photo triggered the same color-range warning with all three libraries.

[Benchmark report](docs/BENCHMARKS.md) · [All 1,512 timings](docs/benchmarks/v0.1.1.csv) · [Rebuild the charts offline](docs/BENCHMARKS.md#recompute-offline) · [Earlier study](docs/BENCHMARKS.md#historical-study)

## Quick start

Run these commands from the repository root with Rust 1.85 or newer, a system linker and GNU coreutils. Cargo needs only the four local packages. This example decodes the complete synthetic Main 10 sample and verifies both its embedded picture hashes and the visible output.

```sh
cargo build --release --workspace --locked --offline
target/release/de265-decode --check-hash crates/de265-core/tests/data/main10.h265 > target/main10.yuv
echo "fe72f82499d563653fb5a4cd1c3ed1fba9f0b9c043f50751c1f4bfbb2eb73226  target/main10.yuv" | sha256sum -c -
```

Expect six 94×66 frames in `yuv420p10le` format, totaling 111,672 bytes. The CLI reads Annex B streams. For HEIC and HIF files, use a container library such as libheif to extract the coded data, assemble image grids and handle color conversion.

With a C compiler, pkg-config, ldd and cmp installed on Linux, run [`sh tools/check-public.sh`](tools/check-public.sh) for an offline comparison of CLI and C output. Decoding runs on the calling thread by default. The decoder automatically selects SSE4.1, AVX2, NEON or scalar code where applicable. Standard Release builds need no PGO.

## C API

The shared library exports all 56 public C functions and uses the SONAME `libde265.so.0`. The C API, pkg-config and CMake report `1.1.3` for compatibility. Use the package version and SHA-256 digest to identify the Rust build.

Build the included [C example](crates/de265-ffi/examples/decode.c) with pkg-config and decode the same complete sample.

```sh
sh tools/build-c-api.sh
(
  cd target/de265
  export PKG_CONFIG_PATH=lib/pkgconfig
  cc -std=c11 decode.c $(pkg-config --define-variable=prefix=. --cflags --libs libde265) -o ../decode-c
)
LD_LIBRARY_PATH="$PWD/target/de265/lib" target/decode-c < crates/de265-core/tests/data/main10.h265 > target/main10-c.yuv
cmp target/main10.yuv target/main10-c.yuv
```

The final command compares the result byte for byte with the CLI output from the quick start. Keep the system library installed and scope the trial to one process. For a service rollout or rollback, start new processes and verify the library they actually loaded before moving traffic. See [CMake and pkg-config](docs/RELEASE.md#cmake), [trial and rollback](docs/RELEASE.md#trial-and-rollback) and [allocator requirements](docs/C-API.md#custom-allocators).

## Rust API

The local `de265-core` crate provides a NAL parser, parameter sets and a video decoder. Submit complete NAL units, retrieve available pictures and drain the decoder at the end of the stream. See the [streaming example](docs/USAGE.md#streaming-video). The crates are currently unpublished.

## Compatibility and known limits

- Tests with unmodified libheif 1.18.0 and 1.23.7 covered 21 primary images, 13 thumbnails and 5 HDR gain maps. Visible pixels matched on the same host with each libheif version. With libheif 1.23.7, a strict client rejected one primary image with both decoders because the container and stream signaled different color ranges. HDR composition remains unverified.
- The v0.1.1 candidate passed 97 complete-stream C ABI comparisons on each of the two native Linux hosts. The temporal-layer and dynamic filter checks used `5d0fc6a`. For BUMPING_A, Rust follows HM 16.20 and suppresses some pictures that v1.1.3 displays. Deblocking and SAO changes can affect a picture until it is finalized.
- **[4K Main 10 endurance](docs/COMPATIBILITY.md#endurance)** used two ARM64 processes running `9c280ef` together for about 25 h 13 min. Each completed 19 passes and exited cleanly. Both averaged over 24 fps but fell short of the 29.97 fps source rate. Across both processes, 59 within-pass delivery gaps exceeded 200 ms. The earlier x86-64 run on `c371e94` has only 14 verified hours and no final release or exit evidence.
- **[SIMD and reset](docs/COMPATIBILITY.md#011-candidate-checks)** checks covered seven complete streams on ARM64 and x86-64. Across 294 decodes (4,242 frames) with the candidate, v0.1.0 and libde265 v1.1.3, frame counts, visible pixels and C API traces matched for each input at the same stage, including replay after reset.
- The [C ABI](docs/C-API.md#compatibility) excludes private C++ classes. Custom allocator timing and worker reuse can differ from upstream. Limit concurrency, queued input and process resources when handling external files.

[Compatibility and coverage](docs/COMPATIBILITY.md) · [Process isolation](docs/RELEASE.md#process-isolation) · [Changelog](CHANGELOG.md) · [Security reporting](SECURITY.md)

## License

This project is maintained independently. No official endorsement by the libde265 or libheif projects is implied.

[LGPL-3.0-or-later](COPYING.LESSER), with the full [GPL v3 text](COPYING). See [NOTICE](NOTICE) and [provenance](docs/PROVENANCE.md) for upstream credits, modifications and third-party terms. Review media rights and applicable HEVC patent licensing separately before distribution.
