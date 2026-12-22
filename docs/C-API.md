# libde265 C API

The Linux SDK provides `<libde265/de265.h>`, the version header and
`libde265.so.0`. It targets the 56 public C functions in libde265 v1.1.3
on glibc x86-64 and little-endian AArch64. The version functions report
`1.1.3` and `0x01010300` for compatibility. Identify your Rust build by
its source revision and library digest.

## Build the C example

In a source checkout, run `sh tools/build-c-api.sh` and enter
`target/de265`. If you already have the SDK, start in the directory
containing `decode.c`. The example reads a complete Annex B stream on
standard input and writes visible planar pixels in display order.

```sh
(
  export PKG_CONFIG_LIBDIR=lib/pkgconfig
  unset PKG_CONFIG_PATH
  cc -std=c11 -Wall -Wextra decode.c \
    $(pkg-config --define-variable=prefix=. --cflags --libs libde265) -o decode
)
LD_LIBRARY_PATH="$PWD/lib" ldd ./decode
LD_LIBRARY_PATH="$PWD/lib" ./decode < input.h265 > output.yuv
```

Check that `ldd` resolves `libde265.so.0` to this SDK. Keep the original
library available for rollback. C++ callers can include the same header.

## Context lifetime

Create a context with `de265_new_decoder()`, check for `NULL`, then call
`de265_free_decoder(ctx)` exactly once on every exit path. A successful
creation holds an implicit library initialization reference. Services may
also call `de265_init()` once at startup. Pair every explicit call that
returns `DE265_OK` with one `de265_free()`, typically after all contexts
have been freed.

Serialize **all** calls on one context, including queries, picture retrieval,
reset and teardown. Use separate contexts for parallel streams. Internal
workers finish each decoding step before it returns. Never use another
thread to reset or destroy a running decoder.

## Submit, decode and drain

1. Call `de265_push_data` for Annex B chunks including start codes. For
   demultiplexed input use `de265_push_NAL` once per complete unit. Keep
   its two-byte NAL header and emulation prevention bytes, and remove any
   start code or length prefix. Finish a pending Annex B unit with
   `de265_push_end_of_NAL` before switching input methods.
2. Check each push result. The library copies input bytes during the call.
   It stores the PTS and user pointer by value. A picture inherits these
   from its first VCL unit. Keep the pointed-to object alive until you have
   finished using it, allowing for display reordering.
3. Call `de265_decode(ctx, &more)`. After each call, collect all available
   pictures and read `de265_get_warning(ctx)` until it returns `DE265_OK`.
   Follow the status table below. A warning can be queued even after a
   successful decode.
4. At a known frame boundary, `de265_push_end_of_frame` lets the decoder
   finish the frame before more input arrives. At the end of the entire
   input, call `de265_flush_data`, check its result, and continue decoding
   and collecting pictures until success with `more == 0`. EOS and EOB units
   in the stream do not replace this final drain.

| Decode result | Next action |
| --- | --- |
| `DE265_OK` and `more != 0` | Call decode again. During draining, `more` may exceed one. |
| `DE265_OK` and `more == 0` | Finish this batch. After the final flush and picture collection, the stream is drained. |
| `DE265_ERROR_WAITING_FOR_INPUT_DATA` | Supply more data or signal the end of input. Treat this as unexpected after the final flush. |
| `DE265_ERROR_IMAGE_BUFFER_FULL` | Take available pictures and resume decoding. The next NAL is still queued. Resubmitting it would duplicate input. |
| Other errors | Record `de265_get_error_text(err)` and stop the current decode. Free the context or reset at a suitable random access point. |

### Picture ownership

Choose **one** of these protocols for each picture. A null result means
there is no picture ready at this step.

- `de265_get_next_picture` removes the picture from the queue. Read or
  copy its pixels and metadata before the next decoder operation. Calling
  `de265_release_next_picture` as well can discard the following picture.
- `de265_peek_next_picture` leaves the picture at the front. Read or copy
  it and call `de265_release_next_picture` once to advance.

The library owns the image. Treat every plane as read-only because a
reference picture may share the same storage. To keep a picture across
decoder calls or pass it to another thread, copy the visible rows first.

Query `de265_get_chroma_format`, then read the width, height and bit depth
of each present plane with `de265_get_image_width`, `de265_get_image_height`
and `de265_get_bits_per_pixel`. Plane indices 0, 1 and 2 denote Y, Cb and
Cr. Monochrome has only plane 0. `de265_get_image_plane` returns the first
**visible** byte and a stride in **bytes**. The conformance crop has
already been applied. The visible pointer may be unaligned. Planes may
reside in separate allocations.

For each row, copy `width * ((depth + 7) / 8)` bytes and advance by the
returned stride. Samples above eight bits occupy the low bits of a
little-endian 16-bit word. Luma and chroma depths can differ. Query the
layout again after every picture, including after parameter set changes.

## Custom allocators

Register both callbacks with `de265_set_image_allocation_functions`.
Rust copies the table. Keep the callbacks and user data alive while
registered and until the last matching release. `de265_reset` can release
pictures and keeps the registration active for future allocations.
Callbacks run on the calling thread. Use only image accessors and plane
setters as appropriate inside a callback. Avoid reentering the context.
Keep exceptions, unwinding and `longjmp` inside the caller's language
boundary.

In `get_buffer`, allocate separate, fully initialized planes for the
**coded** `spec->width` and `spec->height`. The format describes sampling
even for high bit depths. Query the actual depth on the image.

| Format suffix | Y dimensions | Each of Cb and Cr |
| --- | --- | --- |
| `mono8` | W × H | absent |
| `YUV420P8` | W × H | W/2 × H/2 |
| `YUV422P8` | W × H | W/2 × H |
| `YUV444P8` | W × H | W × H |

1. Respect `spec->alignment` for each base address. Round each coded
   plane width up to a multiple of the alignment in samples, then multiply
   by the bytes per sample to obtain the stride.
2. Check for arithmetic overflow and that the stride fits a C `int`.
   Allocate at least `stride * coded_plane_height + 16` bytes **per plane**,
   including the required trailing space. Initialize the whole allocation.
3. Call `de265_set_image_plane` with the uncropped base, byte stride and
   plane user pointer. Save the original allocation handle there and
   retrieve it with `de265_get_image_plane_user_data` for release. Freeing
   the cropped visible address can be invalid. Inside `get_buffer`, use
   your own base addresses. Rust's `de265_get_image_plane` returns the
   uncropped base of a plane you have set. Upstream computes the visible
   window only after the callback returns.
4. Return nonzero on success. If allocation fails, roll back all partial
   allocations in `get_buffer` and return zero. The decoder reports
   `DE265_ERROR_OUT_OF_MEMORY` and skips the release callback for this
   failed allocation.

Each successful allocation gets one matching `release_buffer` call, even
if a later layout check fails. The ABI cannot verify the actual capacities
or detect all aliases. Replacing the table in Rust affects future allocations.
Existing images retain their original callbacks and user data through
release, including during decoder destruction. Upstream v1.1.3 uses the
context's current user data at release. For portable code, use a fresh
context when switching allocators with buffers outstanding.

In Rust, a `NULL` callback table restores the default path, which can share
reconstruction storage. Upstream v1.1.3 builds with assertions enabled
reject `NULL`. To register the default callbacks with either library, pass
a writable copy of `*de265_get_default_image_allocation_functions()`.
Rust treats a copy as a custom allocator, allocating at delivery and
copying visible rows. Callback timing, frequency and peak buffer occupancy
can differ from upstream, particularly with SAO enabled.

## Workers, seeking and controls

- By default decoding runs on the caller. Call
  `de265_start_worker_threads(ctx, n)` before input and check the result.
  The limit is 32 workers per pool. A request for one worker creates a
  pool even when the caller can run a particular task directly. Repeating
  the count reuses the pool. A nonpositive request preserves the current
  pool. During a size change both pools can briefly exist. A failed
  replacement returns `DE265_ERROR_CANNOT_START_THREADPOOL`
  and leaves the previous pool available. Destruction joins the workers.
- `de265_reset` discards queued input, pictures, references and end markers.
  It retains parsed VPS, SPS and PPS, unread warnings, settings, security
  limits, the allocator and workers. Collect warnings before seeking. Resume
  at a random access point with the required parameter sets. Create a fresh
  context when switching to an unrelated stream.
- Call `de265_set_limit_TID` before the first picture. As in v1.1.3, changing
  the limit alone can leave the active frame rate table unchanged. Check
  `de265_get_current_TID` after the first slice activates the SPS. The
  effective layer determines the picture's reorder constraints.
- `de265_set_parameter_int` with `DE265_DECODER_PARAM_ACCELERATION_CODE`
  sets a per-decoder ceiling in Rust. The default `de265_acceleration_AUTO` detects
  CPU features. On x86-64, `de265_acceleration_SSE4` and
  `de265_acceleration_AVX` allow up to SSE4.1 and `de265_acceleration_AVX2`
  allows up to AVX2. On little-endian AArch64, `de265_acceleration_NEON`
  enables NEON when supported. All remaining defined values on each
  platform select scalar code. Unknown values preserve the setting.
  Upstream can select different kernels for the same enum value.
  The actual kernel depends on CPU support, block size, bit depth and stride.
- Deblocking and SAO settings affect a picture until it is finalized, often
  on the next accepted first slice or when draining. Already finalized
  pictures awaiting display retain their pixels. Disabling a filter can
  change both output pixels and subsequent predictions.
- `DE265_DECODER_PARAM_BOOL_SEI_CHECK_HASH` checks a supplied decoded picture
  hash after filtering and before cropping for pictures marked for output.
  The C API processes only the first message in each SEI NAL. A hash in
  a later message in that NAL is skipped. The setting survives
  `de265_reset`. Missing hashes are allowed. A mismatch returns
  `DE265_ERROR_CHECKSUM_MISMATCH`. Leave the coded filters enabled for
  this check.

## Security limits

Use the versioned structure returned by `de265_get_security_limits(ctx)`.
The pointer is borrowed from the decoder. Keep its version intact. This
example changes just the pixel limit before submitting any input.

```c
de265_security_limits limits = *de265_get_security_limits(ctx);
limits.max_image_size_pixels = 100000000u;
de265_set_security_limits(ctx, &limits);
```

| Field | Default | What counts |
| --- | ---: | --- |
| `max_image_size_pixels` | 67,108,864 | Coded luma width × height before cropping, checked at the first slice. |
| `max_NAL_size_bytes` | 16 MiB | One NAL including the header. Complete NAL input counts submitted bytes. Annex B counts bytes after removing start codes and emulation prevention bytes. |
| `max_SEI_messages` | 256 | Accepted suffix SEI NAL units per picture, including suppressed RASL pictures. Several messages in one NAL count once. |

Values equal to the limit are accepted. Zero disables the corresponding
check. Passing `de265_get_disabled_security_limits()` to the setter disables
all three checks. The template is read-only. Raising the pixel limit permits
pictures larger than 8192² luma samples. Coded dimensions, alignment,
addressable storage and allocation requirements still apply.

The C API has no separate 128 MiB queue cap. The 1 GiB workspace target
guides optional parallel work and cache retention. Required pictures and
references can exceed it. Pending-byte queries omit indices, allocator
overhead and decoded pictures. Bound queued input, concurrency, process
memory and time separately.

## Compatibility

The public ABI covers C callers and C++ clients using the C header.
Private C++ classes and internal layouts are outside that contract. Allow
for differences in diagnostics, concealment, output timing and allocation
behavior. At random access points, Rust honors picture suppression rules
even where v1.1.3 emits additional frames. High-depth crop offsets use
bytes per sample. Color accessors retain the v1.1.3 code point mapping,
including its treatment of P3 primaries and HLG transfer as unspecified.
