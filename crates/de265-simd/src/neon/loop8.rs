// SPDX-License-Identifier: LGPL-3.0-or-later
//! AArch64 NEON loop filters for 8-bit planes.

use crate::Sao;
use std::arch::aarch64::*;

#[target_feature(enable = "neon")]
pub(crate) unsafe fn chroma8(data: &mut [u8], base: usize, stride: usize, vertical: bool, tc: i32) {
    // SAFETY: the dispatcher verified four bytes on each of four rows.
    // A word per row also permits a block ending at the last byte.
    unsafe {
        let start = data.as_mut_ptr().add(base);
        let rows = [0, 1, 2, 3].map(|i: usize| start.add(i.wrapping_mul(stride)).cast::<u32>());
        let words = rows.map(|p| p.read_unaligned());
        let mut pixels = vreinterpretq_u8_u32(vld1q_u32(words.as_ptr()));
        if vertical {
            pixels = vqtbl1q_u8(
                pixels,
                vld1q_u8([0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15].as_ptr()),
            );
        }
        // Four lanes per sample position, in p1, p0, q0, q1 order.
        // Subtract the opposite side to form [p1-q1, p0-q0].
        let far = vget_high_u8(pixels);
        let diff = vreinterpretq_s16_u16(vsubl_u8(vget_low_u8(pixels), vext_u8::<4>(far, far)));
        let sum = vmls_n_s16(vget_low_s16(diff), vget_high_s16(diff), 4);
        let delta = vmin_s16(
            vmax_s16(vrshr_n_s16::<3>(sum), vdup_n_s16(-tc as i16)),
            vdup_n_s16(tc as i16),
        );
        let middle = vget_low_u8(vextq_u8::<4>(pixels, pixels));
        let change = vreinterpretq_u16_s16(vcombine_s16(delta, vneg_s16(delta)));
        let filtered = vqmovun_s16(vreinterpretq_s16_u16(vaddw_u8(change, middle)));
        if vertical {
            // Combine the filtered p0, q0 with unchanged q1, p1 and
            // scatter the four lines back in their original order.
            let outer = vget_low_u8(vextq_u8::<12>(pixels, pixels));
            let out = vreinterpretq_u32_u8(vqtbl1q_u8(
                vcombine_u8(filtered, outer),
                vld1q_u8([12, 0, 4, 8, 13, 1, 5, 9, 14, 2, 6, 10, 15, 3, 7, 11].as_ptr()),
            ));
            rows[0].write_unaligned(vgetq_lane_u32::<0>(out));
            rows[1].write_unaligned(vgetq_lane_u32::<1>(out));
            rows[2].write_unaligned(vgetq_lane_u32::<2>(out));
            rows[3].write_unaligned(vgetq_lane_u32::<3>(out));
        } else {
            let out = vreinterpret_u32_u8(filtered);
            rows[1].write_unaligned(vget_lane_u32::<0>(out));
            rows[2].write_unaligned(vget_lane_u32::<1>(out));
        }
    }
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn sao_block(
    src: &[u8],
    dst: &mut [u8],
    start: usize,
    _depth: u8,
    [stride, width, height]: [usize; 3],
    mode: Sao,
    [a, b, c, d]: [i8; 4],
) {
    // SAFETY: the checked spans include the two edge neighbours and at
    // least 16 samples per row. Only the last vector may overlap a prior
    // store, and all reads use a separate source plane.
    unsafe {
        let offsets = match mode {
            Sao::Band(_) => [a, b, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            Sao::Edge(_) => [a, b, 0, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        };
        let table = vld1q_s8(offsets.as_ptr());
        let last = width - 16;
        for y in 0..height {
            let row = y.wrapping_mul(stride);
            let pixels = src.as_ptr().add(start.wrapping_add(row));
            let out = dst.as_mut_ptr().add(row);
            let mut x = 0;
            loop {
                let p = pixels.add(x);
                let v = vld1q_u8(p);
                let class = match mode {
                    Sao::Band(first) => {
                        // Subtract modulo 256 before dividing by eight.
                        // TBL returns zero for band indices beyond 15.
                        vshrq_n_u8::<3>(vsubq_u8(v, vdupq_n_u8(first.wrapping_mul(8))))
                    }
                    Sao::Edge(step) => {
                        let sign = |n| vsubq_u8(vcgtq_u8(n, v), vcgtq_u8(v, n));
                        let left = sign(vld1q_u8(p.sub(step)));
                        let right = sign(vld1q_u8(p.add(step)));
                        vaddq_u8(vdupq_n_u8(2), vaddq_u8(left, right))
                    }
                };
                let delta = vqtbl1q_s8(table, class);
                vst1q_u8(out.add(x), vsqaddq_u8(v, delta));
                if x == last {
                    break;
                }
                x = (x + 16).min(last);
            }
        }
    }
}
