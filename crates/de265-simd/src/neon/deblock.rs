// SPDX-License-Identifier: LGPL-3.0-or-later
//! Four luma lines per vector. Samples are widened before arithmetic, since
//! the strong filter and even the weak delta can exceed 16 bits at high depth.
//! The dispatcher bounds depth to 8..=16, tc to 6144, beta to 16384.
//! With these bounds, all thresholds and endpoint sums fit in i32.
use std::arch::aarch64::*;

// Transpose two adjacent 4x4 blocks in parallel. The low lanes hold the
// first block, the high lanes the second. Repeating reverses the transpose.
#[inline]
#[target_feature(enable = "neon")]
unsafe fn transpose([a, b, c, d]: [uint16x8_t; 4]) -> [uint16x8_t; 4] {
    // SAFETY: NEON register operations only.
    #[allow(unused_unsafe)]
    unsafe {
        let ab0 = vreinterpretq_u32_u16(vtrn1q_u16(a, b));
        let ab1 = vreinterpretq_u32_u16(vtrn2q_u16(a, b));
        let cd0 = vreinterpretq_u32_u16(vtrn1q_u16(c, d));
        let cd1 = vreinterpretq_u32_u16(vtrn2q_u16(c, d));
        [
            vreinterpretq_u16_u32(vtrn1q_u32(ab0, cd0)),
            vreinterpretq_u16_u32(vtrn1q_u32(ab1, cd1)),
            vreinterpretq_u16_u32(vtrn2q_u32(ab0, cd0)),
            vreinterpretq_u16_u32(vtrn2q_u32(ab1, cd1)),
        ]
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn read4(p: *const u8, depth: u8) -> int32x4_t {
    // SAFETY: the checked rectangle includes exactly four readable samples.
    unsafe {
        let words = if depth == 8 {
            let row = p.cast::<u32>().read_unaligned();
            vget_low_u16(vmovl_u8(vreinterpret_u8_u32(vdup_n_u32(row))))
        } else {
            vld1_u16(p.cast())
        };
        vreinterpretq_s32_u32(vmovl_u16(words))
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn write4(p: *mut u8, depth: u8, v: int32x4_t) {
    // SAFETY: the checked rectangle includes exactly four writable samples.
    unsafe {
        let words = vqmovun_s32(v);
        if depth == 8 {
            let bytes = vqmovn_u16(vcombine_u16(words, words));
            p.cast::<u32>()
                .write_unaligned(vget_lane_u32::<0>(vreinterpret_u32_u8(bytes)));
        } else {
            let max = vdup_n_u16((1u32.wrapping_shl(depth.into()) - 1) as u16);
            vst1_u16(p.cast(), vmin_u16(words, max));
        }
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn weak(
    [p2, p1, p0, q0, q1, q2]: [int32x4_t; 6],
    tc: i32,
    second: [bool; 2],
) -> [int32x4_t; 4] {
    // SAFETY: NEON register operations only.
    #[allow(unused_unsafe)]
    unsafe {
        let nine = vmulq_n_s32(vsubq_s32(q0, p0), 9);
        let delta = vrshrq_n_s32::<4>(vmlsq_n_s32(nine, vsubq_s32(q1, p1), 3));
        let mask = vcltq_s32(vabsq_s32(delta), vdupq_n_s32(tc.wrapping_mul(10)));
        let clip = |v, limit: i32| {
            let v = vmaxq_s32(
                vdupq_n_s32(limit.wrapping_neg()),
                vminq_s32(v, vdupq_n_s32(limit)),
            );
            vandq_s32(vreinterpretq_s32_u32(mask), v)
        };
        let d = clip(delta, tc);
        let adjust = |a, b, c, d| {
            let diff = vsubq_s32(vrhaddq_s32(a, c), b);
            vaddq_s32(b, clip(vhaddq_s32(diff, d), tc >> 1))
        };
        [
            if second[0] { adjust(p0, p1, p2, d) } else { p1 },
            vaddq_s32(p0, d),
            vsubq_s32(q0, d),
            if second[1] {
                adjust(q0, q1, q2, vnegq_s32(d))
            } else {
                q1
            },
        ]
    }
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn weak_luma(
    data: &mut [u8],
    depth: u8,
    start: usize,
    stride: usize,
    tc: i32,
    second: [bool; 2],
) {
    // SAFETY: the caller checked the four columns and six rows from
    // start - 3*stride through start + 2*stride, in samples.
    unsafe {
        let bytes = if depth == 8 { 1 } else { 2 };
        let ptr = data.as_mut_ptr().add((start - 3 * stride) * bytes);
        let rows = std::array::from_fn(|i| read4(ptr.add(i * stride * bytes), depth));
        let [p1, p0, q0, q1] = weak(rows, tc, second);
        write4(ptr.add(2 * stride * bytes), depth, p0);
        write4(ptr.add(3 * stride * bytes), depth, q0);
        if second[0] {
            write4(ptr.add(stride * bytes), depth, p1);
        }
        if second[1] {
            write4(ptr.add(4 * stride * bytes), depth, q1);
        }
    }
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn luma(
    data: &mut [u8],
    depth: u8,
    base: usize,
    stride: usize,
    vertical: bool,
    beta: i32,
    tc: i32,
) {
    // SAFETY: the caller validated the complete 8x4 or 4x8 rectangle.
    // All rows are read before any store, including the two outer samples
    // preserved by the vertical register transpose.
    unsafe {
        let bytes = if depth == 8 { 1 } else { 2 };
        let ptr = data.as_mut_ptr().add(base.wrapping_mul(bytes));
        let row = |i: usize| ptr.add(i.wrapping_mul(stride).wrapping_mul(bytes));
        let [p3, p2, p1, p0, q0, q1, q2, q3] = if vertical {
            let cols = transpose(std::array::from_fn(|i| {
                if depth == 8 {
                    vmovl_u8(vld1_u8(row(i)))
                } else {
                    vld1q_u16(row(i).cast())
                }
            }));
            std::array::from_fn(|i| {
                let col = cols[i % 4];
                let words = if i < 4 {
                    vget_low_u16(col)
                } else {
                    vget_high_u16(col)
                };
                vreinterpretq_s32_u32(vmovl_u16(words))
            })
        } else {
            std::array::from_fn(|i| read4(row(i), depth))
        };
        let twice = |a| vaddq_s32(a, a);
        let ends = |a| vgetq_lane_s32::<0>(a).wrapping_add(vgetq_lane_s32::<3>(a));
        let dp = vabdq_s32(vaddq_s32(p2, p0), twice(p1));
        let dq = vabdq_s32(vaddq_s32(q2, q0), twice(q1));
        let sum = vaddq_s32(dp, dq);
        if ends(sum) >= beta {
            return;
        }
        let below = |v, t| vcltq_s32(v, vdupq_n_s32(t));
        let smooth = vandq_u32(
            below(twice(sum), beta >> 2),
            vandq_u32(
                below(vaddq_s32(vabdq_s32(p3, p0), vabdq_s32(q3, q0)), beta >> 3),
                below(vabdq_s32(p0, q0), tc.wrapping_mul(5).wrapping_add(1) >> 1),
            ),
        );
        // Only the end lines decide the strength for all four lines.
        let strong = (vgetq_lane_u32::<0>(smooth) & vgetq_lane_u32::<3>(smooth)) != 0;
        let mut left = [p3, p2, p1, p0];
        let mut right = [q0, q1, q2, q3];
        if strong {
            let filter = |a, b, c, d, e, f| {
                let limit = vdupq_n_s32(tc << 1);
                let clip = |v, orig| {
                    vmaxq_s32(vsubq_s32(orig, limit), vminq_s32(v, vaddq_s32(orig, limit)))
                };
                let abe = vaddq_s32(vaddq_s32(a, b), e);
                let abce = vaddq_s32(abe, c);
                [
                    clip(vrshrq_n_s32::<3>(vaddq_s32(twice(abe), vaddq_s32(c, f))), a),
                    clip(vrshrq_n_s32::<2>(abce), b),
                    clip(
                        vrshrq_n_s32::<3>(vaddq_s32(abce, twice(vaddq_s32(c, d)))),
                        c,
                    ),
                ]
            };
            [left[3], left[2], left[1]] = filter(p0, p1, p2, p3, q0, q1);
            [right[0], right[1], right[2]] = filter(q0, q1, q2, q3, p0, p1);
        } else {
            let limit = beta.wrapping_add(beta >> 1) >> 3;
            [left[2], left[3], right[0], right[1]] = weak(
                [p2, p1, p0, q0, q1, q2],
                tc,
                [ends(dp) < limit, ends(dq) < limit],
            );
        }
        if vertical {
            let cols = std::array::from_fn(|i| vqmovun_high_s32(vqmovun_s32(left[i]), right[i]));
            let max = vdupq_n_u16((1u32.wrapping_shl(depth.into()) - 1) as u16);
            for (i, v) in transpose(cols).into_iter().enumerate() {
                if depth == 8 {
                    vst1_u8(row(i), vqmovn_u16(v));
                } else {
                    vst1q_u16(row(i).cast(), vminq_u16(v, max));
                }
            }
        } else {
            if strong {
                write4(row(1), depth, left[1]);
                write4(row(6), depth, right[2]);
            }
            write4(row(2), depth, left[2]);
            write4(row(3), depth, left[3]);
            write4(row(4), depth, right[0]);
            write4(row(5), depth, right[1]);
        }
    }
}
