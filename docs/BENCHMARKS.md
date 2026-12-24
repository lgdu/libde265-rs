# Historical HEIC and HIF decoding benchmarks

This study measured **Rust revision `86302fb`** against **libde265 v1.1.3**
(`ba62bf4`) on 21 primary images. It predates the current source snapshot.
The figures apply to those builds, photos and machines only.

For applications using libheif 1.18.0, the whole-image speedups were
**1.680× on ARM64** and **1.288× on x86-64**. Direct single-threaded HEVC
decoding gave **3.150×** and **2.234×**, respectively. Whole-image peak
memory rose slightly on both machines.

![Historical speedup over libde265 v1.1.3 for direct HEVC and whole-image decoding on two machines](benchmarks/speedup.svg)

## What each path measured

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

## Results against libde265 v1.1.3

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
Each pair of markers below compares the same input on two machines.
The labels P01–P21 correspond to the photo IDs in the timing data.

![Per-photo whole-image speedups over upstream for 21 photos on ARM64 and x86-64](benchmarks/by-photo.svg)

### Peak process memory

Direct decoding used less peak RSS than upstream on all 21 photos on each
host. When libheif assembled a whole image, only two photos on each host
used less. The measurements include all resident memory in the process,
so they cannot tell us how much a particular component allocated.

![Peak RSS relative to upstream fell for direct decoding and rose slightly for whole images on both hosts](benchmarks/peak-rss.svg)

## Regressions relative to the earlier Rust build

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

## Method and limits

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

## Recompute offline

[Primary rounds](benchmarks/rounds.csv) and [independent retests](benchmarks/rechecks.csv)
use stable anonymous photo IDs. Each row records one process, with library
order preserved within each round. Wall and CPU time are in nanoseconds,
peak RSS is in KiB and the last two columns count voluntary and involuntary
context switches. The tables and charts can be recomputed from these data.
Repeating the decoding and pixel checks requires the original photos and
historical builds, which are excluded from this snapshot.

Run the [analysis script](benchmarks/recompute.py) from this document's
directory with Python 3.8 or later. It uses only the standard library.

```sh
python3 benchmarks/recompute.py
python3 benchmarks/recompute.py --check
python3 benchmarks/recompute.py --svg
```

The first command prints the table rows. The second verifies photo
coverage, balanced orders, report values, the three SVGs and the numeric
tables in both READMEs. The last regenerates all three charts.
