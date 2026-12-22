# Source and test material

This is an independent Rust port of [strukturag/libde265 v1.1.3](https://github.com/strukturag/libde265/tree/ba62bf4cfb3242f3bf0a45617ff09e35236e4d82).
The decoder implements HEVC parsing, prediction, reconstruction, filtering,
picture ordering and the C ABI in Rust. SIMD paths use Rust intrinsics.
The workspace contains four local crates. It links neither upstream assembly
nor the reference C++ decoder. The public C header and the generated version
header follow the pinned upstream build.

The project is distributed under LGPL-3.0-or-later. Preserve [NOTICE](../NOTICE),
[COPYING.LESSER](../COPYING.LESSER), [COPYING](../COPYING) and the attribution
in each source file. This includes the terms of the [MD5 implementation](../crates/de265-core/src/recon/md5.rs),
which the SDK also carries as `MD5-NOTICE`. MD5 verifies HEVC picture hashes.
Use SHA-256 to identify files. Check the terms applicable to your own binary
distribution and any HEVC patent licensing separately.

## Bundled streams

The project generated both complete Annex B streams with FFmpeg's `testsrc2`
and x265. Both are included under the project license. No footage, photograph,
reference decoder or encoder binary is included. Building and running the
checks does not require FFmpeg or x265.

| Input | Coverage | Visible YUV SHA-256 in display order |
| --- | --- | --- |
| [Main 10](../crates/de265-core/tests/data/main10.h265) | 6 frames, 94 × 66, 10-bit 4:2:0 stored in little-endian words | `fe72f82499d563653fb5a4cd1c3ed1fba9f0b9c043f50751c1f4bfbb2eb73226` |
| [Main WPP](../tools/public/fixtures/motion-wpp.h265) | 75 frames, 316 × 240, 8-bit 4:2:0, three WPP entry points per slice | `6bf723a7a5304ce3a5a11941dbe2788202f1e4ddafc92ae0aa18b56d693fc401` |

From a fresh extraction run `sha256sum --check --strict SHA256SUMS` at the
source root. This checks every listed file against the bundled manifest.
Authenticate the archive digest separately before relying on it.

See [generation and independent verification](../tools/public/fixtures/MOTION.md)
for the Main stream. The [Rust regression](../crates/de265-core/tests/public_motion.rs)
exercises parsing and picture order. The [C client](../tools/public/motion.c)
feeds the entire file in one call and in chunks, checks backpressure, drains
the decoder and tracks buffer releases across resets. Exact queue counts are
observations for this fixture. Applications should follow the return codes
described in the [C API guide](C-API.md).

The source review package includes selected tests. Extended conformance,
application, benchmark and endurance suites require separate media and
infrastructure. Their results cannot be inferred from these two fixtures.
