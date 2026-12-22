// SPDX-License-Identifier: LGPL-3.0-or-later
//! Little-endian AArch64. The public dispatchers check the CPU and all
//! source and destination spans before entering these functions.
use std::arch::aarch64::*;

pub(crate) mod dct;
pub(crate) mod deblock;
pub(crate) mod loop8;

// One 16-pixel span. The caller supplies exactly two weights per
// sample summing to 32, sixteen residuals and sixteen output bytes.
#[inline]
#[target_feature(enable = "neon")]
unsafe fn angular_span(
    a: uint8x16_t,
    b: uint8x16_t,
    weights: uint8x16x2_t,
    residual: *const i32,
    dst: *mut u8,
) {
    // SAFETY: the two 8-lane sums each consume two groups of four
    // residuals. The caller checked all 16 output bytes.
    unsafe {
        let lo = |v| vget_low_u8(v);
        let low = vmlal_u8(vmull_u8(lo(a), lo(weights.0)), lo(b), lo(weights.1));
        let high = vmlal_high_u8(vmull_high_u8(a, weights.0), b, weights.1);
        // Each sum is at most 32 * 255. Saturating the residual and
        // the addition to i16 preserves the final unsigned byte clip.
        let add = |sum, offset| {
            let p = residual.add(offset);
            let diff = vqmovn_high_s32(vqmovn_s32(vld1q_s32(p)), vld1q_s32(p.add(4)));
            let pred = vreinterpretq_s16_u16(vrshrq_n_u16::<5>(sum));
            vqaddq_s16(pred, diff)
        };
        vst1q_u8(
            dst,
            vqmovun_high_s16(vqmovun_s16(add(low, 0)), add(high, 8)),
        );
    }
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn angular_large<const N: usize>(
    border: &[u8],
    res: &[i32],
    dst: &mut [u8],
    stride: usize,
    direction: crate::LargeAngle<'_>,
) {
    // SAFETY: dispatch checked the complete square, final row and
    // every 16-byte horizontal window. Lookup indices stay in registers.
    unsafe {
        let mut store = |x: usize, y: usize, a, b, weights| {
            angular_span(
                a,
                b,
                weights,
                res.as_ptr().add(y * N + x),
                dst.as_mut_ptr().add(y.wrapping_mul(stride).wrapping_add(x)),
            );
        };
        match direction {
            crate::LargeAngle::Horizontal(plans) => {
                for (group, (offset, plan)) in plans[..N / 16].iter().enumerate() {
                    let idx = vld2q_u8(plan[0].as_ptr());
                    let weights = vld2q_u8(plan[1].as_ptr());
                    for y in 0..N {
                        let refs = vld1q_u8(border.as_ptr().add(offset.wrapping_add(y)));
                        store(
                            group * 16,
                            y,
                            vqtbl1q_u8(refs, idx.0),
                            vqtbl1q_u8(refs, idx.1),
                            weights,
                        );
                    }
                }
            }
            crate::LargeAngle::Vertical(angle) => {
                for y in 0..N {
                    let d = (y as i32 + 1) * angle;
                    let frac = (d & 31) as u8;
                    let weights = uint8x16x2_t(vdupq_n_u8(32 - frac), vdupq_n_u8(frac));
                    let start = (2 * N as i32 + 1 + (d >> 5)) as usize;
                    for x in (0..N).step_by(16) {
                        // At +32 the last row ends at border[4*N].
                        // Reuse the first tap when the second weight is zero.
                        let src = border.as_ptr().add(start + x);
                        store(
                            x,
                            y,
                            vld1q_u8(src),
                            vld1q_u8(src.add(usize::from(frac != 0))),
                            weights,
                        );
                    }
                }
            }
        }
    }
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn angular<const N: usize, const P: usize>(
    border: &[i32; 16],
    residual: &[i32; N],
    plan: &[[u8; P]; 2],
) -> [u8; N] {
    const { assert!(N % 16 == 0 && P == 2 * N) }
    // SAFETY: pack reads both halves of the 16-entry border. Each
    // group also consumes 16 interleaved plan pairs and writes 16 bytes.
    unsafe {
        let pack = |src: &[i32], offset| {
            let p = src.as_ptr().add(offset);
            vqmovn_high_s32(vqmovn_s32(vld1q_s32(p)), vld1q_s32(p.add(4)))
        };
        let refs = vqmovun_high_s16(vqmovun_s16(pack(border, 0)), pack(border, 8));
        let mut pixels = [0; N];
        for start in (0..N).step_by(16) {
            let idx = vld2q_u8(plan[0].as_ptr().add(2 * start));
            let weights = vld2q_u8(plan[1].as_ptr().add(2 * start));
            let a = vqtbl1q_u8(refs, idx.0);
            let b = vqtbl1q_u8(refs, idx.1);
            angular_span(
                a,
                b,
                weights,
                residual.as_ptr().add(start),
                pixels.as_mut_ptr().add(start),
            );
        }
        pixels
    }
}

#[target_feature(enable = "neon")]
pub(super) unsafe fn inverse4(
    coeff: &mut [i32; 16],
    factor: i32,
    shift: u8,
    final_shift: u8,
    sine: bool,
) {
    // SAFETY: the four loads and the interleaved store span exactly
    // 16 i32 elements. Each basis row contains four initialized i16s.
    unsafe {
        let ptr = coeff.as_mut_ptr();
        let inputs = [
            vld1q_s32(ptr),
            vld1q_s32(ptr.add(4)),
            vld1q_s32(ptr.add(8)),
            vld1q_s32(ptr.add(12)),
        ];
        // Rounding must wrap in i32 before the arithmetic shift. At
        // 10 and 8 bits the shift and saturation fit in one instruction.
        let rows = match shift {
            3 => inputs.map(|v| vqshrn_n_s32::<3>(vmlaq_n_s32(vdupq_n_s32(4), v, factor))),
            1 => inputs.map(|v| vqshrn_n_s32::<1>(vmlaq_n_s32(vdupq_n_s32(1), v, factor))),
            _ => {
                let round = vdupq_n_s32(1 << (shift - 1));
                let right = vdupq_n_s32(-i32::from(shift));
                inputs.map(|v| vqmovn_s32(vshlq_s32(vmlaq_n_s32(round, v, factor), right)))
            }
        };

        let transpose = |rows: [int32x4_t; 4]| {
            let [a, b, c, d] = rows.map(|v| vqrshrn_n_s32::<7>(v));
            let ab = vtrn_s16(a, b);
            let cd = vtrn_s16(c, d);
            let even = vtrn_s32(vreinterpret_s32_s16(ab.0), vreinterpret_s32_s16(cd.0));
            let odd = vtrn_s32(vreinterpret_s32_s16(ab.1), vreinterpret_s32_s16(cd.1));
            [
                vreinterpret_s16_s32(even.0),
                vreinterpret_s16_s32(odd.0),
                vreinterpret_s16_s32(even.1),
                vreinterpret_s16_s32(odd.1),
            ]
        };
        let t = vld1_s16(crate::INVERSE4_BASES[usize::from(sine)][0].as_ptr());
        let out = if sine {
            let dst = |[a, b, c, d]: [int16x4_t; 4]| {
                // The last DST row (84, -74, 55, -29) shares the
                // sums of the first two rows except for the b term.
                let p = vmull_lane_s16::<0>(a, t);
                let p = vmlal_lane_s16::<2>(p, c, t);
                let p = vmlal_lane_s16::<3>(p, d, t);
                let q = vmull_lane_s16::<3>(a, t);
                let q = vmlsl_lane_s16::<0>(q, c, t);
                let q = vmlsl_lane_s16::<2>(q, d, t);
                // Doubling 37*b produces 74*b exactly for all i16s and
                // keeps its three uses in one widening multiply.
                let r = vqdmull_n_s16(b, 37);
                let s = vmulq_n_s32(vaddw_s16(vsubl_s16(a, c), d), 74);
                [
                    vaddq_s32(p, r),
                    vaddq_s32(q, r),
                    s,
                    vsubq_s32(vaddq_s32(p, q), r),
                ]
            };
            dst(transpose(dst(rows)))
        } else {
            let dct = |[a, b, c, d]: [int16x4_t; 4]| {
                let e = vshlq_n_s32::<6>(vaddl_s16(a, c));
                let f = vshlq_n_s32::<6>(vsubl_s16(a, c));
                let g = vmlal_lane_s16::<3>(vmull_lane_s16::<1>(b, t), d, t);
                let h = vmlsl_lane_s16::<1>(vmull_lane_s16::<3>(b, t), d, t);
                [
                    vaddq_s32(e, g),
                    vaddq_s32(f, h),
                    vsubq_s32(f, h),
                    vsubq_s32(e, g),
                ]
            };
            dct(transpose(dct(rows)))
        };
        // The final dot products fit in i32. Interleave columns at
        // full precision so prediction can be added before clipping.
        let right = vdupq_n_s32(-i32::from(final_shift));
        let [a, b, c, d] = out.map(|v| vrshlq_s32(v, right));
        vst4q_s32(ptr, int32x4x4_t(a, b, c, d));
    }
}

#[target_feature(enable = "neon")]
unsafe fn samples(p: *const u8, bytes: usize) -> int16x8_t {
    // SAFETY: exactly eight samples, unaligned loads allowed. Depth <= 15
    // leaves the sign bit clear for signed comparisons and multiplies.
    unsafe {
        if bytes == 1 {
            vreinterpretq_s16_u16(vmovl_u8(vld1_u8(p)))
        } else {
            vld1q_s16(p.cast())
        }
    }
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn motion_rows<const N: usize>(
    src: &[u8],
    stride: usize,
    depth: u8,
    dst: &mut [i32],
    width: usize,
    taps: Option<&[i32; N]>,
) -> bool {
    let bytes = if depth == 8 { 1 } else { 2 };
    let scale = i32::from((depth - 8).min(4));
    // SAFETY: motion_rows validates the last tap of the last row. Tap
    // filtering uses groups of eight. Integer expansion needs only four
    // readable samples and must not read the next four at the right edge.
    unsafe {
        for (y, row) in dst.chunks_exact_mut(width).enumerate() {
            let base = src.as_ptr().add(y * stride * bytes);
            if let Some(taps) = taps {
                let shift = vdupq_n_s32(-scale);
                for (i, out) in row.chunks_exact_mut(8).enumerate() {
                    let mut lo = vdupq_n_s32(0);
                    let mut hi = lo;
                    for (j, &tap) in taps.iter().enumerate() {
                        let v = samples(base.add((8 * i + j) * bytes), bytes);
                        lo = vmlal_n_s16(lo, vget_low_s16(v), tap as i16);
                        hi = vmlal_high_n_s16(hi, v, tap as i16);
                    }
                    vst1q_s32(out.as_mut_ptr(), vshlq_s32(lo, shift));
                    vst1q_s32(out.as_mut_ptr().add(4), vshlq_s32(hi, shift));
                }
            } else {
                let shift = vdupq_n_s32(6 - scale);
                for (i, out) in row.chunks_exact_mut(4).enumerate() {
                    let p = base.add(i * 4 * bytes);
                    let v = if bytes == 1 {
                        let four = p.cast::<u32>().read_unaligned();
                        vget_low_u16(vmovl_u8(vreinterpret_u8_u32(vdup_n_u32(four))))
                    } else {
                        vld1_u16(p.cast())
                    };
                    let wide = vreinterpretq_s32_u32(vmovl_u16(v));
                    vst1q_s32(out.as_mut_ptr(), vshlq_s32(wide, shift));
                }
            }
        }
    }
    true
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn fir<const N: usize>(
    src: &[i32],
    dst: &mut [i32],
    stride: usize,
    taps: &[i32; N],
    shift: u8,
) -> bool {
    // SAFETY: the checked FIR span includes (N - 1) * stride after
    // the last output. No pointer arithmetic occurs for an empty dst.
    unsafe {
        let shift = vdupq_n_s32(-i32::from(shift));
        for (i, out) in dst.chunks_exact_mut(4).enumerate() {
            let mut sum = vdupq_n_s32(0);
            for (j, &tap) in taps.iter().enumerate() {
                let v = vld1q_s32(src.as_ptr().add(4 * i + j * stride));
                sum = vmlaq_n_s32(sum, v, tap);
            }
            vst1q_s32(out.as_mut_ptr(), vshlq_s32(sum, shift));
        }
    }
    true
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn sao(
    src: &[u8],
    dst: &mut [u8],
    start: usize,
    depth: u8,
    mode: crate::Sao,
    offsets: [i16; 4],
) -> bool {
    let bytes = if depth == 8 { 1 } else { 2 };
    let last = dst.len() / bytes - 8;
    // SAFETY: sao checked both neighbours and at least eight samples.
    // The tail can overlap a previous store because src is disjoint.
    unsafe {
        let read = |i| samples(src.as_ptr().add(i * bytes), bytes);
        let zero = vdupq_n_s16(0);
        let ceiling = vdupq_n_s16(((1_i32 << depth) - 1) as i16);
        let mut x = 0;
        loop {
            let pos = start + x;
            let v = read(pos);
            let (class, codes) = match mode {
                crate::Sao::Band(first) => {
                    let band = vshlq_s16(v, vdupq_n_s16(5 - i16::from(depth)));
                    let relative = vsubq_s16(band, vdupq_n_s16(i16::from(first)));
                    (vandq_s16(relative, vdupq_n_s16(31)), [0, 1, 2, 3])
                }
                crate::Sao::Edge(step) => {
                    let sign =
                        |n| vreinterpretq_s16_u16(vsubq_u16(vcgtq_s16(n, v), vcgtq_s16(v, n)));
                    (
                        vaddq_s16(sign(read(pos - step)), sign(read(pos + step))),
                        [-2, -1, 1, 2],
                    )
                }
            };
            let mut delta = zero;
            for (code, offset) in codes.into_iter().zip(offsets) {
                let mask = vceqq_s16(class, vdupq_n_s16(code));
                delta = vbslq_s16(mask, vdupq_n_s16(offset), delta);
            }
            let value = vminq_s16(ceiling, vmaxq_s16(zero, vqaddq_s16(v, delta)));
            let out = dst.as_mut_ptr().add(x * bytes);
            if bytes == 1 {
                vst1_u8(out, vqmovun_s16(value));
            } else {
                vst1q_s16(out.cast(), value);
            }
            if x == last {
                break;
            }
            x = (x + 8).min(last);
        }
    }
    true
}

transforms!("neon", 4);

#[cfg(test)]
mod tests {
    use crate::{Acceleration, Kernels};

    #[test]
    fn neon_executes_on_exact_spans_including_a_four_sample_tail() {
        let kernels = Kernels::new(Acceleration::Neon);
        if !std::arch::is_aarch64_feature_detected!("neon") {
            assert_eq!(kernels.level(), Acceleration::Scalar);
            return;
        }
        assert_eq!(kernels.level(), Acceleration::Neon);
        let mut out = [0; 8];
        assert!(kernels.motion_rows::<4>(&[19; 8], 4, 8, &mut out, 4, None));
        assert_eq!(out, [19 << 6; 8]);
        let weights = [-2, 58, 10, -2];
        assert!(kernels.motion_rows(&[5; 11], 11, 8, &mut out, 8, Some(&weights)));
        assert_eq!(out, [5 << 6; 8]);
        assert!(kernels.fir(&[17; 11], &mut out, 1, &weights, 6));
        assert_eq!(out, [17; 8]);
    }
}
