# Decode HEVC from the command line or Rust

Use `de265-decode` for an Annex B HEVC elementary stream. Use a container
reader for MP4, HEIC or HIF. For photos, libheif can supply the NAL units
through the [C API](C-API.md), assemble grids, apply transformations and
convert colors. See [installing the shared library](RELEASE.md) and
[compatibility](COMPATIBILITY.md).

## Decode the sample

Run from the source root with Rust 1.85 or newer, a system linker and GNU
coreutils. These examples use Cargo's default target directory. All four
packages build from the local workspace.

```sh
cargo build --workspace --release --locked --offline
sample=crates/de265-core/tests/data/main10.h265
target/release/de265-decode --check-hash "$sample" > target/main10.yuv
echo 'fe72f82499d563653fb5a4cd1c3ed1fba9f0b9c043f50751c1f4bfbb2eb73226  target/main10.yuv' | sha256sum -c -
```

Expect six 94×66 frames in display order, totaling 111,672 bytes. Each
frame has a 94×66 Y plane followed by 47×33 Cb and Cr planes. Each sample
occupies the low ten bits of a little-endian 16-bit word. There are no
frame headers or padding. The CLI writes diagnostics to standard error.

The two checks cover different data. `--check-hash` requires a matching
decoded picture hash in a suffix SEI for every accepted picture, before
cropping. The SHA-256 above covers the entire visible output file. Omit
`--check-hash` for streams without those optional SEI messages.

## Inspect a stream and compare execution paths

The second [synthetic stream](../tools/public/fixtures/MOTION.md) uses
wavefront parallel processing (WPP) and reordered I, P and B pictures.
The visible output is 75 frames of 316×240, 8-bit planar 4:2:0.

```sh
sample=tools/public/fixtures/motion-wpp.h265
target/release/de265-inspect --list "$sample"
target/release/de265-decode --accel scalar --check-hash "$sample" > target/serial.yuv
target/release/de265-decode -t 4 --check-hash - < "$sample" > target/workers.yuv
cmp target/serial.yuv target/workers.yuv
echo '6bf723a7a5304ce3a5a11941dbe2788202f1e4ddafc92ae0aa18b56d693fc401  target/workers.yuv' | sha256sum -c -
```

| Option for `de265-decode` | Effect |
| --- | --- |
| `-` as the input path | Read Annex B from standard input. |
| `--trace` | Print picture order counts and first-slice reference lists in decode order. |
| `--threads N` or `-t N` | Use 0 to 32 workers. The default of 0 runs on the calling thread. |
| `--accel auto` | Select AVX2, SSE4.1, NEON or scalar code as available. Other ceilings are `scalar`, `sse41`, `avx2` and `neon`. Individual operations may fall back to scalar. |
| `--frame-threads 2` | Allow a second picture to run when references permit. This may increase latency and memory use. The default is 1. |
| `--allow-resolution-change` | Report each segment's first frame number, starting at zero, and its dimensions on standard error. The pixel format must stay constant. |

For an offline comparison with the included C client, run
[`sh tools/check-public.sh`](../tools/check-public.sh). This also checks the
input digest and which shared library the client loads. It requires a C11
compiler, pkg-config, `ldd` and `cmp` on a supported Linux host.

For extended checks, run the following from the source root. The first
command adds SDK export checks, C++ and CMake clients, and the WPP stream
with zero and four decoder workers. It requires a C++11 compiler, CMake
3.15 or newer, a build tool and GNU binutils. The second command selects
the Rust integration test for the same complete motion stream.

```sh
sh tools/check-public.sh --full
cargo test -p de265-core --release --locked --offline --test public_motion
```

## Streaming video

Use [de265-core](../crates/de265-core/src/lib.rs) as a local path dependency.
The following entry assumes the application and decoder source directories
are siblings and the latter is named `libde265-rs-0.1.2`.

```toml
[dependencies]
de265-core = { path = "../libde265-rs-0.1.2/crates/de265-core" }
```

Feed the [NAL parser](../crates/de265-core/src/nal/parser.rs) chunks from
one stream. A chunk may end in the middle of a NAL unit. The parser returns
complete units, and the [video decoder](../crates/de265-core/src/recon/video.rs)
holds reference pictures and reorders output. A successful push may produce
zero or several displayable pictures.

```rust
use de265_core::nal::{InputTag, NalParser};
use de265_core::video::{Decoder, Output};

pub fn decode<'a>(
    chunks: impl IntoIterator<Item = &'a [u8]>,
    mut display: impl FnMut(Output),
) -> de265_core::Result<()> {
    let mut parser = NalParser::default();
    let mut decoder = Decoder::default();
    let mut drain = |parser: &mut NalParser, decoder: &mut Decoder| -> de265_core::Result<()> {
        while let Some(nal) = parser.pop() {
            decoder.push(&nal)?;
            while let Some(picture) = decoder.pop() {
                display(picture);
            }
        }
        Ok(())
    };
    for chunk in chunks {
        parser.push_data(chunk, InputTag::default())?;
        drain(&mut parser, &mut decoder)?;
    }
    parser.flush()?;
    drain(&mut parser, &mut decoder)?;
    decoder.flush()?;
    while let Some(picture) = decoder.pop() {
        display(picture);
    }
    Ok(())
}
```

At end of input, finish the parser first to deliver the last NAL. Then flush
the decoder to deliver delayed pictures. An EOS unit within a stream can be
followed by another coded sequence. Reserve the final flush for the end of
the entire input.

- If a demuxer already supplies complete NAL units, call `parser.push_nal`
  with the two-byte header and emulation prevention bytes intact. Strip the
  container length field or Annex B start code.
- `Output` owns its frame. `poc` is the picture order count, and `tag` comes
  from its first VCL unit. `frame.data` holds tightly packed visible planes.
  Use `frame.plane(c)` and `frame.plane_dimensions(c)` for each component.
  Monochrome frames have only plane 0. Read `frame.format` for chroma sampling
  and the separate luma and chroma depths. `frame.colour` carries optional
  signal metadata. The decoder leaves color conversion to the application.
- Use `Decoder::verified()` to require embedded hashes. To configure workers,
  call `decoder.set_worker_threads(n)?` before feeding input. In Rust, zero
  restores serial decoding. Both reset operations preserve these settings.
- To seek, reset the parser and call `decoder.reset_for_seek()` to retain
  parsed parameter sets. Resume at a random access point with the applicable
  parameter sets. For a different stream, reset the parser and use
  `decoder.reset()` to discard the previous parameter sets.

## Resource limits in Rust

`NalParser::default()` limits a NAL to 16 MiB and the queue to 65,536
units and 128 MiB of unescaped data and indices. `NalParser::with_limits`
can tighten the queue limits. Feed bounded chunks and drain regularly.
The native Rust video decoder checks estimated picture storage against
1 GiB by default. `set_picture_budget_bytes` changes this limit and zero
rejects new pictures. The [C security limits](C-API.md#security-limits)
have different semantics. Use [process isolation](RELEASE.md#process-isolation)
to bound the whole workload.
