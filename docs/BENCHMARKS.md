# HEIC and HIF photo benchmarks

The **v0.1.2 candidate** decoded 21 primary images on each of two Linux machines. We compared it with the [published v0.1.1 SDKs](https://github.com/lgdu/libde265-rs/releases/tag/v0.1.1) and [upstream libde265 v1.1.3](https://github.com/strukturag/libde265/tree/ba62bf4cfb3242f3bf0a45617ff09e35236e4d82). Both whole-image modes use unmodified [libheif 1.23.7](https://github.com/strukturag/libheif/releases/tag/v1.23.7).

## Results with the candidate SDKs

We divided upstream time by candidate time. **1× means equal speed.** A is direct HEVC. C and D decode whole images with serial and default Grid scheduling, respectively. Times are geometric means of per-photo medians across 21 photos. The range covers all 21 photo ratios. Peak RSS measures the entire process. A negative change means the candidate used less memory.

![Relative speed of the v0.1.2 candidate on both hosts for Direct HEVC, Serial Grid and Default Grid](benchmarks/speedup.svg)

| Path | CPU | Upstream ms | RC ms | Speed | Range | Upstream MiB | RC MiB | RSS change |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| A | ARM64 | 633.59 | 209.04 | **3.031×** | 2.331–4.424× | 8.36 | 6.23 | −25.54% |
| A | x86-64 | 310.62 | 143.51 | **2.164×** | 1.890–2.662× | 9.73 | 7.73 | −20.59% |
| C | ARM64 | 772.14 | 336.89 | **2.292×** | 1.694–3.226× | 60.28 | 60.21 | −0.11% |
| C | x86-64 | 383.40 | 223.89 | **1.712×** | 1.236–2.096× | 62.12 | 62.28 | +0.26% |
| D | ARM64 | 452.92 | 215.88 | **2.098×** | 1.475–3.069× | 64.30 | 63.15 | −1.80% |
| D | x86-64 | 177.73 | 113.93 | **1.560×** | 1.145–2.005× | 66.05 | 65.30 | −1.13% |

For every photo, the candidate finished sooner than upstream in each mode on both hosts. On x86-64, P21 measured 1.890× upstream speed for direct HEVC and 1.595× for Default Grid. The three plots use the same scale. Each photo ID refers to the same file throughout.

![Direct HEVC, Serial Grid and Default Grid speed relative to upstream for the 21 anonymous photos](benchmarks/by-photo.svg)

### Peak process memory

Direct decoding used less peak RSS than upstream for every photo on both hosts. For Serial Grid, peak RSS was lower on 8 of 21 photos on ARM64 and 4 on x86-64. For Default Grid, the counts were 12 and 10. RSS includes the input and libheif's buffers. It cannot isolate decoder allocations.

![Whole-process peak RSS change for direct and whole-image decoding](benchmarks/peak-rss.svg)

## What the three modes measure

- **A · Direct HEVC** passes complete, pre-extracted NAL units to libde265 on the calling thread with zero workers. An outer `de265_init` reference spans the photo. Tiles run one after another. The timer includes creating, draining and freeing each tile decoder. It excludes the container, orientation, assembly and color conversion. This client does not link libheif.
- **C · Serial Grid** calls `heif_context_set_max_decoding_threads(ctx, 0)` to disable libheif's outer tile parallelism. It decodes and assembles one tile at a time. The plugin still requests one libde265 worker per coded image.
- **D · Default Grid** leaves libheif's default limit of four concurrent tile tasks unchanged. The plugin requests the same one worker per coded image. This limit does not cap the total number of OS threads. P10 is a single coded image, so there is no tile parallelism for that photo.

C and D both start with the entire file in memory. The timer includes context creation, parsing, primary-image selection, decoding, assembly, transformations, layout checks and cleanup at native chroma and bit depth. It excludes file I/O, global initialization, pixel verification and RGB export. Comparing A with C also changes the client and worker policy, so their difference cannot isolate the cost of container parsing.

### How Grid scheduling affects elapsed time

The speed chart compares **libraries within a mode**. The table below compares **modes within a library**, using the same 21 inputs. C and D used the same binaries on each host in separate batches. Each batch interleaved the three libraries. Read C/D as the ratio of wall times. A value above 1× means Default Grid finished sooner. The count shows how often that happened.

| CPU | Library | C wall ms | D wall ms | C/D | D faster | C CPU ms | D CPU ms |
|---|---|---:|---:|---:|---:|---:|---:|
| ARM64 | v1.1.3 | 772.14 | 452.92 | 1.705× | 21/21 | 776.82 | 779.13 |
| ARM64 | v0.1.1 | 336.83 | 215.74 | 1.561× | 21/21 | 337.29 | 341.78 |
| ARM64 | v0.1.2 | 336.89 | 215.88 | 1.561× | 21/21 | 337.58 | 341.81 |
| x86-64 | v1.1.3 | 383.40 | 177.73 | 2.157× | 20/21 | 391.59 | 501.76 |
| x86-64 | v0.1.1 | 264.84 | 126.61 | 2.092× | 20/21 | 265.45 | 336.35 |
| x86-64 | v0.1.2 | 223.89 | 113.93 | 1.965× | 20/21 | 224.48 | 296.37 |

All 20 tiled images finished sooner with Default Grid for each library on both machines. P10 has no Grid. For the candidate it took 1,155.42 ms in C and 1,170.39 ms in D on x86-64, and 1,563.11 ms and 1,560.29 ms respectively on ARM64. Timing differences on that file cannot reflect tile parallelism.

Wall time is how long the caller waits. Process CPU time adds up work across threads. For example, on x86-64 the candidate's elapsed time fell from 223.89 ms to 113.93 ms with parallel tiles, while process CPU time rose from 224.48 ms to 296.37 ms. This overlap can bring whole-image wall time below serial Direct HEVC (143.51 ms). On ARM64, Default Grid still took 215.88 ms versus 209.04 ms for Direct HEVC.

## Comparison with v0.1.1

On Rust 1.85.0, closures in the x86-64 SDK could call out to small vector helpers inside hot loops. The candidate gives the 8×8 inverse transform helpers explicit AVX2 target features and keeps byte shuffles in the motion filter's own target-feature function. In the packaged library, the number of static calls to SIMD intrinsics fell from 67 in the 8×8 transform and one in motion filtering to zero. These counts describe machine code. They do not measure how often each kernel runs.

| Path | CPU | v0.1.1 ms | RC ms | Speed change | Faster | CPU time change |
|---|---|---:|---:|---:|---:|---:|
| A | ARM64 | 208.98 | 209.04 | −0.03% | 9/21 | +0.04% |
| A | x86-64 | 181.28 | 143.51 | +26.32% | 20/21 | −20.84% |
| C | ARM64 | 336.83 | 336.89 | −0.02% | 11/21 | +0.09% |
| C | x86-64 | 264.84 | 223.89 | +18.29% | 20/21 | −15.43% |
| D | ARM64 | 215.74 | 215.88 | −0.06% | 11/21 | +0.01% |
| D | x86-64 | 126.61 | 113.93 | +11.13% | 21/21 | −11.89% |

Speed change is the published v0.1.1 wall time divided by candidate wall time minus one. “Faster” counts photos with lower candidate medians. CPU time change uses candidate CPU time divided by v0.1.1 CPU time minus one.

### Independent checks

For P21, a 54-tile image, x86-64 direct decode time fell from 269.93 ms with v0.1.1 to 128.63 ms with the candidate. Upstream took 243.12 ms. We repeated A and D in six interleaved orders for each selected photo below. This earlier recheck did not cover C. The [288 additional timings](benchmarks/v0.1.2-recheck.csv) are separate from the initial results.

| Path | CPU | Photo | Initial vs upstream | Initial vs v0.1.1 | Repeat vs upstream | Repeat vs v0.1.1 |
|---|---|---|---:|---:|---:|---:|
| A | ARM64 | P01 | 2.853× | +0.19% | 2.854× | −0.26% |
| A | ARM64 | P02 | 3.407× | −1.04% | 3.457× | 0.00% |
| A | ARM64 | P04 | 3.470× | −0.09% | 3.468× | −0.08% |
| A | ARM64 | P05 | 4.424× | +0.17% | 4.473× | +1.31% |
| A | ARM64 | P12 | 3.233× | −0.12% | 3.248× | +0.70% |
| A | ARM64 | P13 | 2.998× | +0.10% | 3.002× | +0.23% |
| A | ARM64 | P14 | 3.744× | −0.04% | 3.733× | +0.17% |
| A | x86-64 | P21 | 1.890× | +109.85% | 1.913× | +112.14% |
| D | ARM64 | P01 | 2.322× | +0.47% | 2.372× | −0.34% |
| D | ARM64 | P02 | 2.796× | +0.49% | 2.762× | +1.04% |
| D | ARM64 | P04 | 2.556× | −0.23% | 2.502× | −1.71% |
| D | ARM64 | P05 | 1.747× | −0.20% | 1.743× | −0.98% |
| D | ARM64 | P12 | 2.431× | +1.27% | 2.407× | +0.76% |
| D | ARM64 | P13 | 2.353× | −1.82% | 2.347× | +1.16% |
| D | ARM64 | P14 | 3.056× | −1.61% | 3.043× | −2.31% |
| D | x86-64 | P21 | 1.595× | +60.30% | 1.602× | +59.47% |

P21 was faster in both batches. Direct decoding on x86-64 reached 1.890× and 1.913× upstream speed. Default Grid reached 1.595× and 1.602×. P05 was the only x86-64 direct case below v0.1.1, by 0.14%. All x86-64 Default Grid medians improved over v0.1.1.

On ARM64, we included photos with a drop above 1% in either the initial measurements or an earlier trial. P14 remained slower than v0.1.1 with Default Grid (−1.61% and −2.31%). Direct decoding changed by less than 0.2% in both batches. Whole-process CPU time increased by 0.75% and 1.40%. The timings do not isolate the cause. P04 lost 1.71% in the repeat after a 0.23% drop initially. The P02 direct and P13 whole-image drops did not repeat. The aggregate ARM64 changes were below 0.1% for A and D.

### Serial Grid recheck

On x86-64, P05 was the only Serial Grid photo slower than v0.1.1 (−0.01%). On ARM64, two photos fell more than 1% below v0.1.1. We repeated each of those in all six library orders. The [36 recheck timings](benchmarks/v0.1.2-serial-recheck.csv) remain separate from the charts.

| Path | CPU | Photo | Initial vs upstream | Initial vs v0.1.1 | Repeat vs upstream | Repeat vs v0.1.1 |
|---|---|---|---:|---:|---:|---:|
| C | ARM64 | P03 | 2.793× | −1.20% | 2.817× | +0.04% |
| C | ARM64 | P20 | 2.508× | −1.01% | 2.559× | +0.12% |

Neither slowdown repeated. Both photos were within 0.2% of v0.1.1 in the second batch.

## Inputs and verification

- The fixed set contains 18 eight-bit and three ten-bit primary images from phones, tablets and cameras. Twenty are HEIF grids and one is a single coded image. The study excludes thumbnails, gain maps, video and sustained service throughput.
- Separate verification runs compared output format, visible byte count and SHA-256 for all three libraries. Both hosts produced matching raw HEVC plane hashes. On each host all three libraries produced identical whole images under both Grid settings. Across hosts, five whole-image hashes differed even with upstream (P07, P08, P10, P16 and P17).
- P10 has conflicting container and video range flags. On both machines libheif 1.23.7 returned an image and the same NCLX/VUI warning (`2/152`) with all three libraries. The client recorded the warning on every pass without enabling autocorrection. A [client that rejects warnings](COMPATIBILITY.md) would reject this image.
- The 378 verification runs and 378 lifecycle audits for A, C and D were separate from all timed measurements. The audits checked pictures, worker requests, flushes, context creation and teardown, and thread creation and joins.

## Machines and builds

- Native Linux ARM64 used two Neoverse N1 cores. The x86-64 host reported an AMD EPYC with two cores and four logical CPUs. Each ratio compares libraries on the same machine. These measurements cannot establish a general architecture ranking.
- Standard Release builds used SIMD without PGO. Both hosts ran the shared library directly from the matching Linux SDK. We checked the release archive and shared object SHA-256 values, loader paths, C ABI version 1.1.3 and libheif backend. The original libraries and each Rust library used the same libheif build on a given host.

Both Rust builds used rustc 1.85.0. We ran the release packaging script natively and extracted the candidate SDKs on the two test hosts. The x86-64 host used GCC 15.2 and GNU ld 2.46, while the published SDK used GCC 13.3 and ld 2.42. Both ARM64 builds used GCC 13.3 and ld 2.42. These results identify specific candidate binaries. The [published archive checksums](https://github.com/lgdu/libde265-rs/releases/download/v0.1.1/SHA256SUMS) apply only to v0.1.1.

| CPU | Build | SHA-256 of `lib/libde265.so.0` |
|---|---|---|
| ARM64 | v0.1.2 candidate | `42a3499591b8698805958efbe084467537a9ad8f2f9e03f549c49a950b5c9eee` |
| x86-64 | v0.1.2 candidate | `06356cc448f1a08aacc2a0acfb04b7178eea6202e0e26c1dd218f927081eea10` |
| ARM64 | published v0.1.1 | `dbd8d74c8a4b52ca5cb0a6b05705ab64533f1cb694fdd95e94e486e64ef8ee35` |
| x86-64 | published v0.1.1 | `af458a3b736918446f1a006a2789468a289d91afe2e91ba57c284ba43e46e9ea` |

## Recompute offline

The [A and D batch](benchmarks/v0.1.2.csv) contains 1,512 measurements. The separate [C batch](benchmarks/v0.1.2-serial.csv) adds 756 for a total of 2,268. Independent rechecks stay separate. Each combination of path, machine and photo ran all six possible library orders once, with a fresh process for each measurement and no profiling hooks. P01–P21 identify the same photos across the current and historical data sets.

For each library we took the median of six runs per photo, then computed geometric means with equal weight per photo. All ratios use unrounded values. Each row records wall time and process CPU time in nanoseconds, peak RSS (`VmHWM`) in KiB, and voluntary and involuntary context switches. CPU time includes all threads. Repeating the decodes requires the original photos, which are excluded from this repository.

Run the [analysis script](benchmarks/recompute.py) here with Python 3.8 or later. The commands below print the table rows for all studies, check the reports and both README tables, and regenerate the English and Chinese v0.1.2 candidate charts, respectively.

```sh
python3 benchmarks/recompute.py
python3 benchmarks/recompute.py --check
python3 benchmarks/recompute.py --svg
```

## Earlier v0.1.1 candidate study

The [previous six-round batch](benchmarks/v0.1.1.csv) measured the v0.1.1 candidate alongside v0.1.0 and upstream. The x86-64 candidate and the subsequently published v0.1.1 library have different digests. The comparison above uses the published library as its baseline.

| Path | CPU | Upstream ms | RC ms | Speed | Range | Upstream MiB | RC MiB | RSS change |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| A | ARM64 | 631.34 | 208.31 | **3.031×** | 2.333–4.415× | 8.36 | 6.23 | −25.55% |
| A | x86-64 | 308.62 | 181.17 | **1.704×** | 0.894–2.248× | 9.74 | 7.73 | −20.65% |
| D | ARM64 | 450.88 | 213.70 | **2.110×** | 1.492–3.127× | 64.14 | 63.28 | −1.34% |
| D | x86-64 | 178.04 | 126.82 | **1.404×** | 0.998–1.744× | 66.01 | 65.26 | −1.14% |

| CPU | Build | SHA-256 of `lib/libde265.so.0` |
|---|---|---|
| ARM64 | v0.1.1 candidate | `dbd8d74c8a4b52ca5cb0a6b05705ab64533f1cb694fdd95e94e486e64ef8ee35` |
| x86-64 | v0.1.1 candidate | `42f41578fac944d7d7ee9e4403ed99c1dc9339edff6a3ebe39ff7f0e06ac6550` |
| ARM64 | v0.1.0 | `e4acc80fcf3490e0eba1354436f7a1b21dd29195ed4dbd9d1caa5d8638cf99c7` |
| x86-64 | v0.1.0 | `f62b00bec10a54fd80afeec8c26da2d315306ec3b6e0d8f288c4742f5ea58f23` |

## Comparison with v0.1.0

The candidate moves each 16×16 and 32×32 inverse transform pass into an explicitly AVX2-enabled function. With Rust 1.85.0 the two x86-64 kernels now contain vector multiply-adds and zero calls to AVX2 helpers, down from 143 and 194 static call sites. The package builder checks both kernels. The dispatch rules and ARM64 implementation are unchanged.

| Path | CPU | v0.1.0 ms | RC ms | Speed change | Faster | CPU time change |
|---|---|---:|---:|---:|---:|---:|
| A | ARM64 | 208.21 | 208.31 | −0.04% | 10/21 | +0.05% |
| A | x86-64 | 416.75 | 181.17 | +130.03% | 21/21 | −56.53% |
| D | ARM64 | 214.14 | 213.70 | +0.21% | 13/21 | +0.04% |
| D | x86-64 | 202.21 | 126.82 | +59.45% | 21/21 | −43.37% |

Speed change is v0.1.0 wall time divided by candidate wall time minus one. “Faster” counts photos with a lower candidate median. CPU time change is candidate CPU time divided by v0.1.0 CPU time minus one. In the initial batch, both x86-64 paths improved on every photo. The aggregate ARM64 differences were under 1%.

### Independent checks for v0.1.1

We repeated both paths for the two ARM64 photos with whole-image speed drops above 1% and for the remaining x86-64 photo below upstream. We kept these [108 additional timings](benchmarks/v0.1.1-recheck.csv) separate. Each batch used all six library orders. The table compares speed against upstream and the speed change from the published SDK.

| Path | CPU | Photo | Initial vs upstream | Initial vs v0.1.0 | Repeat vs upstream | Repeat vs v0.1.0 |
|---|---|---|---:|---:|---:|---:|
| A | ARM64 | P02 | 3.444× | −0.22% | 3.454× | −0.06% |
| A | ARM64 | P15 | 3.682× | −0.54% | 3.698× | 0.00% |
| A | x86-64 | P21 | 0.894× | +1.06% | 0.894× | −0.48% |
| D | ARM64 | P02 | 2.759× | −3.23% | 2.794× | +1.38% |
| D | ARM64 | P15 | 2.987× | −1.09% | 2.961× | −1.35% |
| D | x86-64 | P21 | 0.998× | +1.11% | 0.972× | −1.85% |

The ARM64 P02 whole-image result changed direction. P15 was 1.09% and 1.35% slower than v0.1.0 for whole images, while direct decoding changed by less than 1% in both batches. On x86-64, P21 stayed at 0.894× upstream speed in the direct test. Its small changes against v0.1.0 reversed direction between batches on both paths. The measurements do not isolate the cause of the remaining differences.

## Published v0.1.0 study

The [previous six-round run](benchmarks/v0.1.0.csv) used libheif 1.23.7 and the same inputs. It compared the shipped v0.1.0 SDKs with upstream and an earlier Rust build. Use the [v0.1.1 comparison](#comparison-with-v010) for paired results from the candidate run.

| Path | CPU | Upstream ms | SDK ms | Speed | Range | Upstream MiB | SDK MiB | RSS change |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| A | ARM64 | 632.88 | 208.48 | **3.036×** | 2.333–4.425× | 8.36 | 6.23 | −25.55% |
| A | x86-64 | 312.74 | 418.63 | **0.747×** | 0.276–1.427× | 9.75 | 7.75 | −20.59% |
| D | ARM64 | 451.69 | 215.67 | **2.094×** | 1.486–3.058× | 64.38 | 63.27 | −1.73% |
| D | x86-64 | 181.85 | 205.80 | **0.884×** | 0.518–1.337× | 65.99 | 65.25 | −1.12% |

### Same-host comparison with the earlier Rust build

The same six rounds included a fresh build of `86302fb` with rustc 1.100.1. The published SDKs used rustc 1.85.0. The comparison includes both source and toolchain changes. The historical measurements used libheif 1.18.0. See the [historical study](#historical-study) for that separate data set.

| Path | CPU | 86302fb ms | SDK ms | Speed change | Faster | CPU time change |
|---|---|---:|---:|---:|---:|---:|
| A | ARM64 | 200.64 | 208.48 | −3.76% | 2/21 | +3.92% |
| A | x86-64 | 135.30 | 418.63 | −67.68% | 0/21 | +209.40% |
| D | ARM64 | 210.42 | 215.67 | −2.44% | 3/21 | +2.61% |
| D | x86-64 | 112.82 | 205.80 | −45.18% | 0/21 | +109.83% |

Speed change is earlier wall time divided by SDK wall time minus one. CPU time change is SDK CPU time divided by earlier CPU time minus one. “Faster” counts photos with strictly lower median SDK wall time.

### x86-64 recheck with the same source

We repeated direct HEVC decoding on the same x86-64 host with two 48-tile grids (P01 and P05) and the single coded 10-bit photo (P10). We compared the shipped SDK and upstream with a fresh build of the [v0.1.0 source archive](https://github.com/lgdu/libde265-rs/releases/download/v0.1.0/libde265-rs-0.1.0-source.tar.gz) using rustc 1.100.1, default SIMD and the same Release settings. All three libraries produced matching visible pixels.

Median direct HEVC time in milliseconds, from [six additional interleaved rounds](benchmarks/v0.1.0-recheck.csv) per photo.

| Photo | Upstream | v0.1.0 rebuilt | Published v0.1.0 SDK |
|---|---:|---:|---:|
| P01 | 169.017 | 77.762 | 363.477 |
| P05 | 107.398 | 49.280 | 384.582 |
| P10 | 1750.393 | 634.854 | 1632.116 |

The rebuild was faster than the shipped library on all three photos. The x86-64 SDK still executes AVX2 instructions. With rustc 1.85.0, the inner `pass` closure in [`inverse_large`](https://github.com/lgdu/libde265-rs/blob/v0.1.0/crates/de265-simd/src/x86.rs#L1095) lacks the outer function's AVX2 target feature. Its 16×16 and 32×32 variants contain 143 and 194 static calls to vector helpers, respectively. Under rustc 1.100.1 the same closure has the AVX2 feature and both variants contain zero such calls. These are static call sites. The number of times they execute depends on the photo.

A separate experiment held rustc 1.85.0 and the AMD host fixed. We moved the pass into a private function and compared two builds that differed only in whether the function declared AVX2. Declaring it removed the helper calls and reduced both direct and whole-image time on all three photos. All visible pixels matched. These experimental builds are excluded from the SDK results.

The 54 recheck timings are excluded from the 21-photo results and charts. The three selected photos do not establish performance for a different build across the full set. We did not measure the same release on a second x86-64 CPU family under identical conditions.

## Historical study

The [archived charts](https://github.com/lgdu/libde265-rs/blob/973aebe08653ae8a1f3fb5bbc7325aca92b6e288/docs/BENCHMARKS.md), [original rounds](benchmarks/rounds.csv) and [independent retests](benchmarks/rechecks.csv) below refer to `86302fb` with libheif 1.18.0. The v0.1.2 candidate charts above exclude these measurements.

### What each path measured

- **A · Direct HEVC** fed complete, pre-extracted NAL units to the decoder
  with zero worker threads. One outer `de265_init` reference stayed active
  across all tiles in a photo. Timing included creating and freeing each
  tile decoder. It excluded container parsing, orientation, grid assembly
  and color conversion.
- **D · Whole image** used unmodified libheif 1.18.0 (`537d668`) with its
  default Grid limit of four and one requested decoder worker per coded
  image. Timing began with a complete HEIC or HIF file in memory and
  included parsing, primary-image selection, decoding, assembly and
  cleanup. Output kept native chroma and bit depth. Disk I/O, global
  initialization and pixel export were outside the timer.

Grid parallelism and the amount of work differ between paths. Subtracting
their times would give a misleading estimate of container overhead.

### Results against libde265 v1.1.3

Each time and peak resident set size (RSS) is a geometric mean of 21
per-photo medians. Speedup is upstream time divided by Rust time. The
range spans the slowest and fastest per-photo ratios. A positive RSS
change means greater peak memory usage.

| Path | CPU | Upstream ms | Rust ms | Speedup | Range | Upstream MiB | Rust MiB | RSS change |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| A | ARM64 | 628.15 | 199.39 | **3.150×** | 2.511–4.687× | 8.36 | 6.37 | −23.81% |
| A | x86-64 | 310.99 | 139.23 | **2.234×** | 2.062–2.589× | 9.79 | 7.84 | −19.91% |
| D | ARM64 | 569.09 | 338.81 | **1.680×** | 1.411–2.043× | 82.58 | 83.63 | +1.26% |
| D | x86-64 | 296.13 | 229.99 | **1.288×** | 1.078–1.878× | 84.84 | 85.36 | +0.62% |

All 21 images had lower median wall time than upstream in each comparison.
The labels P01–P21 correspond to the photo IDs in the timing data.

#### Peak process memory

Direct decoding used less peak RSS than upstream on all 21 photos on each
host. When libheif assembled a whole image, only two photos on each host
used less. The measurements include all resident memory in the process,
so they cannot tell us how much a particular component allocated.

### Regressions relative to the earlier Rust build

The same rounds included Rust `d02c354`, before a series of video changes.
Speed change is earlier time divided by later time minus one. CPU change
is later CPU time divided by earlier CPU time minus one. The count uses
strictly faster per-photo medians.

| Path | CPU | d02c354 ms | 86302fb ms | Speed change | Faster | CPU time change |
|---|---|---:|---:|---:|---:|---:|
| A | ARM64 | 198.15 | 199.39 | −0.62% | 0/21 | +0.63% |
| A | x86-64 | 139.36 | 139.23 | +0.09% | 14/21 | −0.10% |
| D | ARM64 | 337.91 | 338.81 | −0.26% | 9/21 | +0.26% |
| D | x86-64 | 229.86 | 229.99 | −0.06% | 9/21 | +0.39% |

On ARM64, all 21 direct medians were slower. Whole-image differences were
small and sometimes changed direction on retest. Two independent sets of
six further rounds explored that variation.

- **Four photos** (P03, P09, P18, P19) covered a consistent x86-64
  whole-image slowdown, a 10-bit image, an 8-bit image without wavefront
  parallel processing and the largest direct ARM64 slowdown.
- **Three photos** (P01, P13, P17) comprised every initial ARM64
  whole-image slowdown of at least 1.50%. Only ARM64 repeated this set.

| Selection | Path | CPU | First run | Retest |
|---|---|---|---:|---:|
| Four photos | A | ARM64 | −0.89% | −0.71% |
| Four photos | A | x86-64 | −0.01% | +0.05% |
| Four photos | D | ARM64 | −0.67% | −0.46% |
| Four photos | D | x86-64 | −0.49% | −0.01% |
| Three photos | A | ARM64 | −0.67% | −0.83% |
| Three photos | D | ARM64 | −1.69% | +0.62% |

The small ARM64 single-thread loss persisted in both selected groups.
Selection followed the initial results, so these repeat measurements stay
separate from the full sample. They cannot identify the cause of a change.

### Historical method and limits

- The fixed set comprised 18 eight-bit and three ten-bit primary images
  from phones, tablets and cameras. Twenty used HEIF grids and one was a
  single coded image. Thumbnails, gain maps, video, sustained service
  throughput and concurrent requests were outside the study.
- The two Linux hosts used a two-core Neoverse-N1 and a Xeon 6982P-C
  with two cores and four logical CPUs. All available logical CPUs were
  eligible without extra affinity restrictions. Each comparison used
  the same machine and libheif build. The builds used Release settings,
  SIMD enabled and no profile-guided optimization. Both Rust revisions
  used rustc 1.100.1.
- Each photo, path and machine had six rounds. Each of the six possible
  library orders ran once, with a fresh process for every measurement.
  The 1,512 primary timings and 396 additional timings used no profiling
  hooks. CPU time sums work across threads. Peak RSS is the Linux process
  high-water mark (`VmHWM`), including compressed input.
- Each library's six values were reduced to a median for each photo.
  Geometric means gave each photo equal weight. All ratios used unrounded
  data. The reported ranges describe variation across photos. These
  measurements alone cannot predict performance on other systems.
- Separate pixel checks found matching visible HEVC plane hashes on both
  machines for all three builds. Within each machine, swapping the decoder
  preserved libheif output format, length and pixel hash. **13 of 21**
  whole-image hashes differed between machines, including with upstream.
  The cross-platform cause remains unresolved.
