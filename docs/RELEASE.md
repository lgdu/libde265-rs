# Build, install and roll back the Linux SDK

[简体中文](RELEASE.zh-CN.md)

## Release assets

These examples use **v0.1.2**. Check the [Releases page](https://github.com/lgdu/libde265-rs/releases)
for availability. For v0.1.1, use [the matching instructions](https://github.com/lgdu/libde265-rs/blob/v0.1.1/docs/RELEASE.md).
The SDKs target Linux with glibc. Use `uname -m` to select the CPU.

| File | Contents |
| --- | --- |
| `libde265-rs-0.1.2-source.tar.gz` | Corresponding source for both SDKs, CLI source, build scripts, examples and tests |
| `libde265-rs-0.1.2-linux-x86_64-gnu-sdk.tar.gz` | x86-64 dynamic SDK |
| `libde265-rs-0.1.2-linux-aarch64-gnu-sdk.tar.gz` | Little-endian ARM64 dynamic SDK |
| `SHA256SUMS` | SHA-256 digests of the three archives |

The SDKs include the shared library, headers, pkg-config and CMake files,
examples and license notices. Build the CLI from source. No static library,
libheif, prebuilt GStreamer plugin or system installer is included.
The C API, pkg-config and CMake report `1.1.3` for upstream compatibility.
Both implementations use `libde265.so.0`. Keep the package and library
digests to identify the exact build.

### Verify and unpack

Save the four files in a clean directory. GitHub's automatic **Source code**
downloads use different archive bytes. Use the named source archive above
when checking the SDK's `BUILD.txt`. Verify the [build attestations](#build-attestations)
before trusting the checksums. On the target machine run

```sh
set -eu
sha256sum --strict --check SHA256SUMS
base=libde265-rs-0.1.2
sdk="$PWD/$base-linux-$(uname -m)-gnu-sdk"
tar -xzf "$base-source.tar.gz"
tar -xzf "$sdk.tar.gz"
(cd "$base" && sha256sum --strict --quiet --check SHA256SUMS)
(cd "$sdk" && sha256sum --strict --quiet --check SHA256SUMS)
test "$(readlink "$sdk/lib/libde265.so")" = libde265.so.0
cat "$sdk/BUILD.txt"
```

Check the runtime dependencies and required symbol versions on your host.
Keep the system library in place. Use [pkg-config](#pkg-config) or
[CMake](#cmake) for a client and follow [trial and rollback](#trial-and-rollback)
before switching traffic.

## Native CI and packages

The public workflow builds on GitHub-hosted Ubuntu 24.04 x86-64 and
ARM64 machines with Rust 1.85.0 and stable. Pushes and pull requests
run the full offline checks below, C and Rust layout checks, picture
ordering and worker reuse. The fixtures are the two [complete bundled
streams](PROVENANCE.md#bundled-streams). Real photos, performance and
endurance testing are outside this job.

On main, pushes and manual runs also build packages with Rust 1.85.0.
Both machines must report the same source archive digest and distinct
SDK digests. The default run prints SHA-256 values and discards packages.
It does not upload files, create a tag or publish a release.

To reproduce one build, use a clean public checkout or unpack the matching
source archive. Install Python 3.11+, the full check tools below and the
official native Rust 1.85.0 toolchain, including its license notices.
From the source root choose a new output directory and run

```sh
export RUSTUP_TOOLCHAIN=1.85.0
python3 -B tools/public/package.py --arch "$(uname -m)" ../dist
(cd ../dist && sha256sum --strict --check SHA256SUMS)
```

The [packager](../tools/public/package.py) checks the source manifest
and reads the workspace version. It builds from a fresh extraction with
a clean Cargo environment, Release optimizations, default SIMD, no PGO
and mapped source paths. GNU `nm` scans the full shared library for
out-of-line Rust SIMD intrinsic wrappers. GNU `objdump` checks for AVX2
instructions in the 8×8, 16×16 and 32×32 inverse transforms and an SSE
shuffle in motion filtering on x86-64. On ARM64 it checks for NEON
vector multiplies in the inverse transform. These static checks complement
the pixel tests. The packager then extracts the SDK, verifies the ELF
architecture, dependencies and SONAME, and exercises the installed
library through pkg-config, C, C++ and CMake. Check `BUILD.txt` in the
SDK for the compiler, required symbol versions and matching source digest.
Keep the source archive available alongside the SDK.

### Optional public artifacts

Only select **distribute** on a manual run of the official public main
branch after approval for public binary distribution. After all four
checks and the source comparison pass, each architecture rebuilds its
packages on a fresh host. Only byte-identical rebuilds are transferred.
These transfers are publicly downloadable for one day, even if a later
transfer or signing job fails. A separate job verifies both downloads,
attests the source, both SDKs and the combined `SHA256SUMS`, then uploads
the combined set for seven days. If a transfer has expired, rerun the full
workflow. These jobs cannot create a tag or GitHub Release.

## Build attestations

Use a recent [GitHub CLI](https://cli.github.com/manual/gh_attestation_verify)
to verify the downloads against the public workflow and full commit ID.
For a published release, resolve the tag as shown below and compare it
with the revision you trust. For pre-release checks of the combined
Actions artifact, supply the reviewed commit ID directly instead.
The workflow builds from `main` before the tag is created.

```sh
set -eu
revision=$(gh api repos/lgdu/libde265-rs/commits/v0.1.2 --jq .sha)
test "${#revision}" -eq 40
for file in SHA256SUMS ./*.tar.gz; do
  gh attestation verify "$file" --repo lgdu/libde265-rs \
    --signer-workflow lgdu/libde265-rs/.github/workflows/public.yml \
    --source-digest "$revision" --source-ref refs/heads/main
done
sha256sum --strict --check SHA256SUMS
```

To replace the library, build the matching sources
and select the new prefix at process startup. To relink a client, use its
object files with the new SDK's linker flags. See [trial and rollback](#trial-and-rollback).

## Build from source

Use a native Linux host with Rust 1.85 or newer, a system linker, a POSIX
shell and GNU coreutils. The offline check also requires a C11 compiler,
pkg-config, `ldd` and `cmp`. Run these commands from the source root with
Cargo's default target directory.

```sh
rustc -Vv
sh tools/check-public.sh
sh tools/build-c-api.sh
sdk="$PWD/target/de265"
sha256sum "$sdk/lib/libde265.so.0"
readelf -d "$sdk/lib/libde265.so.0" | grep -E 'SONAME|NEEDED'
readelf --version-info "$sdk/lib/libde265.so.0" | grep GLIBC_
```

The [offline check](../tools/check-public.sh) builds its own temporary
copy. The [SDK build](../tools/build-c-api.sh) creates the directory to
keep. Both use locked Release builds with CPU dispatch. The last two
commands use GNU binutils to inspect the actual library. Check the
required glibc symbols and runtime dependencies on the intended host.
Toolchain and build environment changes can alter these requirements.

To check exports, C++ and CMake clients and the complete Main WPP stream,
run `sh tools/check-public.sh --full`. Install a C++11 compiler, CMake
3.15 or newer, its build tool and GNU binutils for this extended check.

The SDK contains the shared library, linker symlink, headers, pkg-config
and CMake files, examples, C API notes and license notices. To install it
for a trial, copy the **whole** directory into a fresh, trusted prefix.
Preserve symlinks and keep separate directories for each architecture
and build. The following assumes a new destination.

```sh
prefix="$HOME/.local/opt/libde265-rs/0.1.2-$(uname -m)-trial"
mkdir -p "$(dirname "$prefix")"
mkdir "$prefix" && cp -a "$sdk/." "$prefix/"
```

Leave the system library in place. Keep the SDK directory writable only
by trusted administrators when running a service. The commands below
use the build directory. Set `sdk` to your installed prefix to try a
relocated copy.

## pkg-config

Build the included C client against the SDK and run it with the same
complete Main 10 sample as the [CLI example](USAGE.md#decode-the-sample).
The subshell confines the pkg-config search to the SDK. The local prefix
override keeps compiler flags usable in a source path containing spaces.
Run from the matching source root with `sdk` set to the absolute path
of a disposable SDK copy. The example writes a client into that copy.

```sh
mkdir -p target
(
  set -eu
  cd "$sdk"
  unset PKG_CONFIG_PATH PKG_CONFIG_SYSROOT_DIR
  export PKG_CONFIG_LIBDIR=lib/pkgconfig
  pkg-config --exact-version=1.1.3 libde265
  cc -std=c11 -Wall -Wextra decode.c \
    $(pkg-config --define-variable=prefix=. --cflags --libs libde265) -o decode
)
LD_LIBRARY_PATH="$sdk/lib" ldd "$sdk/decode"
LD_LIBRARY_PATH="$sdk/lib" "$sdk/decode" < crates/de265-core/tests/data/main10.h265 > target/client.yuv
echo 'fe72f82499d563653fb5a4cd1c3ed1fba9f0b9c043f50751c1f4bfbb2eb73226  target/client.yuv' | sha256sum -c -
```

For an existing build that needs other packages too, prepend
`$sdk/lib/pkgconfig` to its pkg-config search path and check
`pkg-config --variable=pcfiledir libde265`. The linker uses `-lde265`.
The dynamic loader makes a separate choice at runtime.

## CMake

The package name is `libde265` and the imported target is `de265`. In an
external project with a copy of the SDK's `decode.c`, save this as
`CMakeLists.txt`.

```cmake
cmake_minimum_required(VERSION 3.15)
project(decode_client LANGUAGES C)
find_package(libde265 1.1.3 EXACT CONFIG REQUIRED)
add_executable(decode_client decode.c)
target_link_libraries(decode_client PRIVATE de265)
```

In that project's directory, with `sdk` still pointing to the absolute
SDK path, configure a fresh build directory. C++ projects can link
the same target and use the C header.

```sh
cmake -S . -B build -Dlibde265_DIR="$sdk/lib/cmake/libde265" -DCMAKE_BUILD_TYPE=Release
cmake --build build
LD_LIBRARY_PATH="$sdk/lib" ldd build/decode_client
```

## Trial and rollback

1. Keep the existing application, its launch environment and its original
   shared libraries available. In a fresh process, record the resolved
   library path and baseline output on complete, representative inputs.
2. Start a second process with the SDK library directory first in its
   library search path. For a trusted directly linked executable, inspect
   `ldd` under the same environment. A plugin can load the decoder later.
   In that case inspect the running process's mapped libraries or trace
   loading during a real decode. The version string alone cannot tell you
   which library was used.
3. Compare visible output, frame count, warnings, latency and memory.
   For HEIC and HIF, keep the libheif version, plugin selection, host and
   output format fixed. Check that the application actually produced
   the expected file or pixels. See [known differences](COMPATIBILITY.md).
4. Move traffic gradually. Drain existing requests and let the old
   processes exit. Keep a library loaded throughout the lifetime of its
   contexts, workers, borrowed pictures and callbacks.
5. To roll back, start fresh processes under the original environment,
   verify the resolved path and baseline output, and move traffic back.
   An embedded RPATH or RUNPATH may still point to the SDK. If necessary,
   restore the original application build and recheck the loaded path.

For example, on a system with `heif-convert` and a dynamically linked
libde265 plugin, trace a single conversion of a local HEIC photo. Inspect
the loader's initialization lines to distinguish an actual load from
paths it tried while searching.

```sh
LD_DEBUG=libs LD_LIBRARY_PATH="$sdk/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
  heif-convert input.heic trial.png 2> loader.log
grep 'calling init: .*libde265' loader.log
test -s trial.png
```

Disable tracing for any timing runs. A statically linked decoder or a
different HEVC backend requires a separate integration plan.

## Process isolation

Run external media jobs under a low-privilege account. Bound active
requests, queued bytes, output storage, CPU time, wall time and total
process memory. Account for container parsing, grid assembly, pixel
conversion and application copies in the same budget. For services,
use supervised workers with OS resource limits and a deadline enforced
outside the decoding process. Drain pictures as you feed data. The
[per-decoder limits](C-API.md#security-limits) cover only part of the
workload. See [private reporting guidance](../SECURITY.md).

## Before redistribution

Keep the corresponding source, build instructions, toolchain details,
license texts and third-party notices together with the exact binaries.
Verify checksums against a trusted source. A digest by itself does not
authenticate a publisher. Review the [LGPL](../COPYING.LESSER),
[GPL text](../COPYING), [NOTICE](../NOTICE) and
[source provenance](PROVENANCE.md) for your distribution method.
Consider relinking and installation obligations, media rights and any
applicable HEVC patent licensing separately.
