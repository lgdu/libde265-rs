# libde265-rs

An independent Rust port of the [libde265 v1.1.3](https://github.com/strukturag/libde265/tree/ba62bf4cfb3242f3bf0a45617ff09e35236e4d82) HEVC decoder. It decodes HEIC and HIF photos through unmodified libheif and supports HEVC video decoding.

[简体中文](README.zh-CN.md) · [CLI and Rust examples](docs/USAGE.md) · [C API](docs/C-API.md) · [Installation and rollback](docs/RELEASE.md) · [Contributing](CONTRIBUTING.md)

**[v0.1.0](https://github.com/lgdu/libde265-rs/releases)** · [Source and dynamic SDKs](docs/RELEASE.md#release-assets) for glibc Linux on x86-64 and little-endian ARM64. Build the CLI from source or use the SDK with a C or C++ application.

The shared library exports all 56 public C functions and uses the SONAME `libde265.so.0`. The C API, pkg-config and CMake report `1.1.3` for compatibility with upstream. Identify the Rust build by its package version and SHA-256 digest.

## Performance

**Historical photo benchmark · Rust `86302fb` vs upstream libde265 v1.1.3.** Each ratio is the geometric mean across the same 21 HEIC/HIF primary images from phones, tablets and cameras. For each photo we divided the upstream median time by the Rust median time over six interleaved rounds. These measurements apply to `86302fb` only and predate the fixes in `5d0fc6a`.

| Work measured | ARM64 | x86-64 |
| --- | ---: | ---: |
| Single-threaded HEVC, complete NAL units submitted directly, 0 workers | **3.150×** | **2.234×** |
| Whole image through unmodified libheif 1.18.0, default Grid parallelism | **1.680×** | **1.288×** |

The first path uses pre-extracted data. The second starts with an in-memory file and includes parsing and image assembly, with up to four Grid tiles in parallel. Each comparison used the same Linux host and standard Release builds with SIMD enabled and no PGO. ARM64 used two Neoverse N1 cores. The x86-64 host used a Xeon 6982P-C with two cores and four logical CPUs.

Whole-image peak RSS increased by **1.26%** on ARM64 and **0.62%** on x86-64 relative to upstream. Direct ARM64 decoding was **0.62% slower** than the earlier Rust build `d02c354`. Swapping libraries preserved visible pixels on each host. Across hosts, 13 of 21 whole-image hashes differed even with upstream. The cause remains unresolved.

[Method, results and limits](docs/BENCHMARKS.md) · [All rounds](docs/benchmarks/rounds.csv) · [Retests](docs/benchmarks/rechecks.csv) · [Recompute offline](docs/BENCHMARKS.md#recompute-offline)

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
- Revisions `5d0fc6a` and `9c280ef` each passed 97 complete-stream C ABI comparisons on native ARM64 and cloud x86-64. The temporal-layer and dynamic filter checks used `5d0fc6a`. For BUMPING_A, Rust follows HM 16.20 and suppresses some pictures that v1.1.3 displays. Deblocking and SAO changes can affect a picture until it is finalized.
- **[4K Main 10 endurance](docs/COMPATIBILITY.md#endurance)** used two ARM64 processes running `9c280ef` together for about 25 h 13 min. Each completed 19 passes and exited cleanly. Both averaged over 24 fps but fell short of the 29.97 fps source rate. Across both processes, 59 within-pass delivery gaps exceeded 200 ms. The earlier x86-64 run on `c371e94` has only 14 verified hours and no final release or exit evidence.
- **[SIMD and reset](docs/COMPATIBILITY.md#simd-and-reset)** checks covered seven complete streams on ARM64 and x86-64. Across 196 decodes (2,828 frames) with Rust and libde265 v1.1.3, frame counts, visible pixels and C API traces matched for each input at the same stage, including replay after reset.
- The [C ABI](docs/C-API.md#compatibility) excludes private C++ classes. Custom allocator timing and worker reuse can differ from upstream. Limit concurrency, queued input and process resources when handling external files.

[Compatibility and coverage](docs/COMPATIBILITY.md) · [Process isolation](docs/RELEASE.md#process-isolation) · [Changelog](CHANGELOG.md) · [Security reporting](SECURITY.md)

## License

This project is maintained independently. No official endorsement by the libde265 or libheif projects is implied.

[LGPL-3.0-or-later](COPYING.LESSER), with the full [GPL v3 text](COPYING). See [NOTICE](NOTICE) and [provenance](docs/PROVENANCE.md) for upstream credits, modifications and third-party terms. Review media rights and applicable HEVC patent licensing separately before distribution.
