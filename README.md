# libde265-rs

**HEVC decoding in Rust with the libde265 C ABI.** Decode HEIC/HIF photos through unmodified libheif and HEVC video through the library or CLI. Independently maintained, based on [libde265 v1.1.3](https://github.com/strukturag/libde265/tree/ba62bf4cfb3242f3bf0a45617ff09e35236e4d82).

[简体中文](README.zh-CN.md) · [Quick start](#quick-start) · [Performance](#performance) · [C API](docs/C-API.md) · [CLI and Rust examples](docs/USAGE.md) · [Contributing](CONTRIBUTING.md)

**[Latest release · v0.1.2](https://github.com/lgdu/libde265-rs/releases/tag/v0.1.2)** · [Source and dynamic SDKs](docs/RELEASE.md#release-assets) for Linux (glibc, x86-64 or ARM64 LE) · [Install and roll back](docs/RELEASE.md)

## Performance

On 21 HEIC/HIF photos, the **v0.1.2 release candidate** decoded whole images through unmodified **libheif 1.23.7** at **2.098×** upstream speed on ARM64 and **1.560×** on x86-64 with the default settings. Each bar compares the candidate with libde265 v1.1.3 on the same host in the same mode.

The published ARM64 shared library matches the tested candidate byte for byte. The published x86-64 library has a different SHA-256 digest. We did not rerun the benchmarks on the release SDKs.

![Speed versus upstream on ARM64 and x86-64. Direct HEVC 3.031× and 2.164×. Serial Grid 2.292× and 1.712×. Default Grid 2.098× and 1.560×.](docs/benchmarks/speedup.svg)

- **Direct HEVC** decodes pre-extracted NAL units one tile at a time, with zero workers. Timing includes creating and freeing each tile decoder.
- **Serial Grid** decodes the entire file in memory with libheif's tile parallelism disabled. Parsing, assembly and image transformations are included.
- **Default Grid** does the same work with up to four tiles in parallel. In both Grid modes the plugin requests one libde265 worker per coded image. Neither timer includes disk I/O or RGB export.

**Why can the whole image finish sooner?** Parallel tiles overlap. On x86-64 the candidate took 223.89 ms with Serial Grid and 113.93 ms with Default Grid, even though [total CPU time increased](docs/BENCHMARKS.md#how-grid-scheduling-affects-elapsed-time). The chart shows elapsed time per photo, aggregated across 21 photos by geometric mean.

### Peak memory

Direct HEVC used less peak process memory than upstream on every photo on both hosts. With libheif the process also holds the input, image buffers and assembled output. Results vary by photo.

![Peak RSS change versus upstream on ARM64 and x86-64. Direct HEVC −25.54% and −20.59%. Serial Grid −0.11% and +0.26%. Default Grid −1.80% and −1.13%.](docs/benchmarks/peak-rss.svg)

<details>
<summary><strong>All 21 photos, comparison counts and test conditions</strong></summary>

Each row follows one photo through all three modes. P10 is the only single coded image. The other 20 files use Grid.

![Speed relative to upstream by photo, with a common scale across the three modes and two hosts.](docs/benchmarks/by-photo.svg)

| Mode | CPU | Speed | Faster | Peak RSS change | Lower RSS |
| --- | --- | ---: | ---: | ---: | ---: |
| Direct HEVC | ARM64 | 3.031× | 21/21 | −25.54% | 21/21 |
| Direct HEVC | x86-64 | 2.164× | 21/21 | −20.59% | 21/21 |
| Serial Grid | ARM64 | 2.292× | 21/21 | −0.11% | 8/21 |
| Serial Grid | x86-64 | 1.712× | 21/21 | +0.26% | 4/21 |
| Default Grid | ARM64 | 2.098× | 21/21 | −1.80% | 12/21 |
| Default Grid | x86-64 | 1.560× | 21/21 | −1.13% | 10/21 |

Each photo ran in six interleaved library orders. We divided the upstream median time by the SDK median time per photo and took the geometric mean of the 21 ratios. RSS change uses SDK divided by upstream minus one. Serial Grid ran in a separate batch with identical binaries. Both Linux hosts used Release builds with SIMD and no PGO. ARM64 used two Neoverse N1 cores. The x86-64 host reported an AMD EPYC with two cores and four logical CPUs.

**[Changes since v0.1.1](docs/BENCHMARKS.md#comparison-with-v011)** on x86-64 were +26.32% for Direct HEVC, +18.29% for Serial Grid and +11.13% for Default Grid after the AVX2 and motion filtering fixes. P21 reached 1.890× upstream speed for Direct HEVC. On ARM64, the corresponding averages changed by −0.03%, −0.02% and −0.06%. P14 was 1.61% slower than v0.1.1 with Default Grid and 2.31% slower in a repeat.

</details>

On each host the three libraries produced identical visible pixels in both Grid modes. Across hosts, five whole-image hashes differed even with upstream. P10 triggered the same color-range warning with all three libraries.

[Benchmark report](docs/BENCHMARKS.md) · [Direct and default timings](docs/benchmarks/v0.1.2.csv) · [Serial Grid timings](docs/benchmarks/v0.1.2-serial.csv) · [Rebuild the charts offline](docs/BENCHMARKS.md#recompute-offline) · [Earlier study](docs/BENCHMARKS.md#historical-study)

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
- The v0.1.2 candidate passed 97 complete-stream C ABI comparisons on each of the two native Linux hosts. The temporal-layer and dynamic filter checks used `5d0fc6a`. For BUMPING_A, Rust follows HM 16.20 and suppresses some pictures that v1.1.3 displays. Deblocking and SAO changes can affect a picture until it is finalized.
- **[4K Main 10 endurance](docs/COMPATIBILITY.md#endurance)** used two ARM64 processes running `9c280ef` together for about 25 h 13 min. Each completed 19 passes and exited cleanly. Both averaged over 24 fps but fell short of the 29.97 fps source rate. Across both processes, 59 within-pass delivery gaps exceeded 200 ms. The earlier x86-64 run on `c371e94` has only 14 verified hours and no final release or exit evidence.
- **[SIMD and reset](docs/COMPATIBILITY.md#012-candidate-checks)** checks covered seven complete streams on ARM64 and x86-64. Across 294 decodes (4,242 frames) with the candidate, v0.1.1 and libde265 v1.1.3, frame counts, visible pixels and C API traces matched for each input at the same stage, including replay after reset.
- The [C ABI](docs/C-API.md#compatibility) excludes private C++ classes. Custom allocator timing and worker reuse can differ from upstream. Limit concurrency, queued input and process resources when handling external files.

[Compatibility and coverage](docs/COMPATIBILITY.md) · [Process isolation](docs/RELEASE.md#process-isolation) · [Changelog](CHANGELOG.md) · [Security reporting](SECURITY.md)

## License

This project is maintained independently. No official endorsement by the libde265 or libheif projects is implied.

[LGPL-3.0-or-later](COPYING.LESSER), with the full [GPL v3 text](COPYING). See [NOTICE](NOTICE) and [provenance](docs/PROVENANCE.md) for upstream credits, modifications and third-party terms. Review media rights and applicable HEVC patent licensing separately before distribution.
