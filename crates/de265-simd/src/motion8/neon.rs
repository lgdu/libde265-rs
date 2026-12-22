// SPDX-License-Identifier: LGPL-3.0-or-later
//! Packed motion compensation on little-endian AArch64. All strides passed
//! to this module are in bytes, except the tightly packed filter workspace.
use super::{
    packed::{columns, Input},
    Block, CHROMA, LUMA,
};
use std::arch::aarch64::*;

// The width-four path must never touch the following four samples, even
// when an output vector ends on the final pixel of the final row.
#[inline]
#[target_feature(enable = "neon")]
unsafe fn words(p: *const i16, short: bool) -> int16x8_t {
    // SAFETY: the caller checked a span of four or eight samples.
    unsafe {
        if short {
            // Short stores consume only the low lanes.
            vcombine_s16(vld1_s16(p), vdup_n_s16(0))
        } else {
            vld1q_s16(p)
        }
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn store_words(p: *mut i16, short: bool, v: int16x8_t) {
    // SAFETY: the caller checked a span of four or eight samples.
    unsafe {
        if short {
            vst1_s16(p, vget_low_s16(v));
        } else {
            vst1q_s16(p, v);
        }
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn load<const TEN: bool>(p: *const u8, short: bool) -> int16x8_t {
    // SAFETY: each tap was checked for four or eight complete samples.
    unsafe {
        if TEN {
            return words(p.cast(), short);
        }
        let v = if short {
            vreinterpret_u8_u32(vdup_n_u32(p.cast::<u32>().read_unaligned()))
        } else {
            vld1_u8(p)
        };
        vreinterpretq_s16_u16(vmovl_u8(v))
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn store<const TEN: bool>(p: *mut u8, short: bool, v: int16x8_t) {
    // SAFETY: packed::predict checked the complete destination window.
    unsafe {
        if TEN {
            let v = vminq_s16(vmaxq_s16(v, vdupq_n_s16(0)), vdupq_n_s16(1023));
            store_words(p.cast(), short, v);
        } else {
            let v = vqmovun_s16(v);
            if short {
                p.cast::<u32>()
                    .write_unaligned(vget_lane_u32::<0>(vreinterpret_u32_u8(v)));
            } else {
                vst1_u8(p, v);
            }
        }
    }
}

// The vertical second pass needs 32-bit products. Shift before narrowing.
#[inline]
#[target_feature(enable = "neon")]
unsafe fn convolve<const N: usize>(
    taps: &[i32; N],
    src: *const i16,
    step_words: usize,
    short: bool,
) -> int16x8_t {
    // SAFETY: filter supplies N-1 extra packed intermediate rows.
    unsafe {
        let mut lo = vdupq_n_s32(0);
        let mut hi = lo;
        for (i, &tap) in taps.iter().enumerate() {
            let v = words(src.add(i.wrapping_mul(step_words)), short);
            lo = vmlal_n_s16(lo, vget_low_s16(v), tap as i16);
            hi = vmlal_high_n_s16(hi, v, tap as i16);
        }
        vshrn_high_n_s32::<6>(vshrn_n_s32::<6>(lo), hi)
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn filter<const TEN: bool, const N: usize>(
    input: Input<'_>,
    w: usize,
    out: &mut [i16],
    tmp: &mut [i16],
    taps: &[[i32; N]],
) {
    let Input {
        pixels,
        stride,
        fx,
        fy,
    } = input;
    let both = fx != 0 && fy != 0;
    let first = if both {
        &mut tmp[..out.len() + (N - 1) * w]
    } else {
        &mut *out
    };
    let bytes = if TEN { 2 } else { 1 };
    let step = if fx != 0 { bytes } else { stride };
    let mut weights = taps[if fx != 0 { fx } else { fy }];
    if TEN {
        // For each fractional phase the remaining positive and negative
        // tap sums each have magnitude <= 31. Even 31*1023 fits in i16.
        for tap in &mut weights[N / 2 - 1..=N / 2] {
            *tap = tap.wrapping_sub(32);
        }
    }
    // SAFETY: the validated rectangle includes all N-1 extra samples on
    // each active axis. columns overlaps the final vector inside the row.
    // All products and sums used for offsets fit within those spans.
    unsafe {
        let centre = vdupq_n_s16(8192);
        for (y, row) in first.chunks_exact_mut(w).enumerate() {
            let base = pixels.as_ptr().add(y.wrapping_mul(stride));
            columns(w, |x| {
                let src = base.add(x.wrapping_mul(bytes));
                let read = |i: usize| load::<TEN>(src.add(i.wrapping_mul(step)), w == 4);
                let sum = if fx == 0 && fy == 0 {
                    if TEN {
                        vshlq_n_s16::<4>(read(0))
                    } else {
                        vshlq_n_s16::<6>(read(0))
                    }
                } else {
                    // For 8-bit samples, 255 * max(sum(abs(taps))) = 28560 fits in i16.
                    let mut sum = vdupq_n_s16(0);
                    for (i, &tap) in weights.iter().enumerate() {
                        sum = vmlaq_n_s16(sum, read(i), tap as i16);
                    }
                    if TEN {
                        // (sum + 32*(a+b)) >> 2 = (sum >> 2) + 8*(a+b).
                        let pair = vaddq_s16(read(N / 2 - 1), read(N / 2));
                        vsraq_n_s16::<2>(vshlq_n_s16::<3>(pair), sum)
                    } else {
                        sum
                    }
                };
                // Centre before the second pass to preserve overshoots.
                store_words(row.as_mut_ptr().add(x), w == 4, vsubq_s16(sum, centre));
            });
        }
        if both {
            // Contiguous rows allow vectors to straddle row boundaries.
            let short = out.len() == 4;
            columns(out.len(), |i| {
                let v = convolve(&taps[fy], tmp.as_ptr().add(i), w, short);
                store_words(out.as_mut_ptr().add(i), short, v);
            });
        }
    }
}

// Fixed widths let the compiler issue independent averages across an
// entire row without a column loop or a separate last vector.
#[target_feature(enable = "neon")]
unsafe fn average10<const W: usize>(inputs: &[Input<'_>], dst: &mut [u8], stride: usize, h: usize) {
    let (a, b) = (inputs[0], inputs[1]);
    // SAFETY: predict dispatches only for two checked W by h Main 10
    // windows and a matching destination. Four samples use an 8-byte
    // access. All other dispatched widths are multiples of eight samples.
    unsafe {
        for y in 0..h {
            let left = a.pixels.as_ptr().add(y.wrapping_mul(a.stride));
            let right = b.pixels.as_ptr().add(y.wrapping_mul(b.stride));
            let row = dst.as_mut_ptr().add(y.wrapping_mul(stride));
            for x in (0..W * 2).step_by(16) {
                let u = load::<true>(left.add(x), W == 4);
                let v = load::<true>(right.add(x), W == 4);
                // Preserve signed rounding and clipping even for words
                // with nonzero bits above the nominal sample depth.
                store::<true>(row.add(x), W == 4, vrhaddq_s16(u, v));
            }
        }
    }
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn predict<const TEN: bool>(
    block: Block,
    inputs: &[Input<'_>],
    dst: &mut [u8],
    stride: usize,
    workspace: &mut [i16],
) {
    let [w, h] = block.size;
    let short = w == 4;
    let bytes = if TEN { 2 } else { 1 };
    let bi = inputs.len() == 2;
    let plain = block.unweighted::<TEN>(bi);
    // SAFETY: packed::predict checked every source, output and workspace
    // span. Offsets are bounded by the last complete vector of each row.
    unsafe {
        if bi && plain && inputs.iter().all(|p| p.fx == 0 && p.fy == 0) {
            // Cancel the fractional bits for integer bi-prediction.
            if TEN {
                match w {
                    4 => return average10::<4>(inputs, dst, stride, h),
                    8 => return average10::<8>(inputs, dst, stride, h),
                    16 => return average10::<16>(inputs, dst, stride, h),
                    32 => return average10::<32>(inputs, dst, stride, h),
                    64 => return average10::<64>(inputs, dst, stride, h),
                    _ => {}
                }
            }
            for y in 0..h {
                columns(w, |x| {
                    let read = |input: Input<'_>| {
                        let offset = y
                            .wrapping_mul(input.stride)
                            .wrapping_add(x.wrapping_mul(bytes));
                        load::<TEN>(input.pixels.as_ptr().add(offset), short)
                    };
                    let out = dst
                        .as_mut_ptr()
                        .add(y.wrapping_mul(stride).wrapping_add(x.wrapping_mul(bytes)));
                    store::<TEN>(out, short, vrhaddq_s16(read(inputs[0]), read(inputs[1])));
                });
            }
            return;
        }
        let (a, rest) = workspace.split_at_mut(w * h);
        let (b, tmp) = rest.split_at_mut(w * h);
        for (&input, out) in inputs.iter().zip([&mut *a, &mut *b]) {
            if block.luma {
                filter::<TEN, 8>(input, w, out, tmp, &LUMA);
            } else {
                filter::<TEN, 4>(input, w, out, tmp, &CHROMA);
            }
        }
        let [wa, wb] = block.weights;
        let wb = if bi { wb } else { 0 };
        let bias = vdupq_n_s32(block.bias + 8192 * (wa + wb));
        let shift = vdupq_n_s32(-i32::from(block.shift));
        for y in 0..h {
            let row = dst.as_mut_ptr().add(y.wrapping_mul(stride));
            columns(w, |x| {
                let i = y.wrapping_mul(w).wrapping_add(x);
                let u = words(a.as_ptr().add(i), short);
                let v = if bi {
                    words(b.as_ptr().add(i), short)
                } else {
                    vdupq_n_s16(0)
                };
                let result = if plain {
                    // A saturated sum already lies outside the output
                    // range. vrshr supplies the single final rounding.
                    let scaled = match (TEN, bi) {
                        (true, true) => vrshrq_n_s16::<5>(vqaddq_s16(u, v)),
                        (true, false) => vrshrq_n_s16::<4>(u),
                        (false, true) => vrshrq_n_s16::<7>(vqaddq_s16(u, v)),
                        (false, false) => vrshrq_n_s16::<6>(u),
                    };
                    vaddq_s16(scaled, vdupq_n_s16(if TEN { 512 } else { 128 }))
                } else {
                    let scale = |a, b| {
                        let sum = vmlal_n_s16(bias, a, wa as i16);
                        let sum = vmlal_n_s16(sum, b, wb as i16);
                        vqmovn_s32(vshlq_s32(sum, shift))
                    };
                    vcombine_s16(
                        scale(vget_low_s16(u), vget_low_s16(v)),
                        scale(vget_high_s16(u), vget_high_s16(v)),
                    )
                };
                store::<TEN>(row.add(x.wrapping_mul(bytes)), short, result);
            });
        }
    }
}
