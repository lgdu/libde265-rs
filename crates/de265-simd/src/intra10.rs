// SPDX-License-Identifier: LGPL-3.0-or-later
//! Little-endian NEON reconstruction of a 10-bit HEVC intra block.
use super::{Acceleration, Kernels};
use std::arch::aarch64::*;

/// The border is in left-to-top order except for horizontal angles,
/// which use the reversed border. Negative angles are already projected.
#[derive(Clone, Copy)]
pub enum Intra10 {
    Planar,
    Dc { edge: bool },
    Axis { horizontal: bool, edge: bool },
    Angle { horizontal: bool, delta: i32 },
}

impl Kernels {
    /// Predict four rows from a 16-sample 10-bit border. Each row pair
    /// uses two byte-index vectors and eight little-endian weights in
    /// 0..=32. The output pitch is in samples.
    #[inline]
    pub fn angular4_10(
        self,
        border: &[i32; 16],
        res: Option<&[i32; 16]>,
        dst: &mut [u8],
        stride: usize,
        plan: &[[[u8; 16]; 3]; 2],
    ) -> bool {
        if self.0 != Acceleration::Neon
            || stride < 4
            || dst.len() < 8
            || stride > (dst.len() - 8) / 6
        {
            return false;
        }
        // SAFETY: NEON is available, the inputs have fixed lengths and
        // the fourth row ends at byte 6*stride + 8 or earlier.
        unsafe { angular4_10(border, res, dst, stride, plan) }
        true
    }

    /// Add the residual and store clipped little-endian words, using a
    /// pitch in samples. The caller supplies 4*N+1 ten-bit border samples.
    #[inline]
    pub fn intra10<const N: usize>(
        self,
        border: &[i32],
        res: &[i32],
        dst: &mut [u8],
        stride: usize,
        mode: Intra10,
    ) -> bool {
        if self.0 != Acceleration::Neon
            || !matches!(N, 4 | 8 | 16 | 32)
            || border.len() != 4 * N + 1
            || res.len() != N * N
            || stride < N
            || dst.len() / 2 < N
            || stride > (dst.len() / 2 - N) / (N - 1)
            || matches!(mode, Intra10::Angle { delta, .. } if !(-32..=32).contains(&delta))
        {
            return false;
        }
        // SAFETY: NEON is available and every full row fits both slices.
        // An angular tap moves by at most N samples in either direction.
        unsafe { reconstruct::<N>(border, res, dst, stride, mode) }
        true
    }
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn angular4_10(
    border: &[i32; 16],
    res: Option<&[i32; 16]>,
    dst: &mut [u8],
    stride: usize,
    plan: &[[[u8; 16]; 3]; 2],
) {
    // SAFETY: each load pair reads eight of the sixteen input words.
    // Table indices select register bytes only. Each store writes exactly
    // eight bytes within one of the four rows checked by the dispatcher.
    unsafe {
        let pack = |offset| {
            let p = border.as_ptr().add(offset);
            vreinterpretq_u8_s16(vmovn_high_s32(vmovn_s32(vld1q_s32(p)), vld1q_s32(p.add(4))))
        };
        let table = uint8x16x2_t(pack(0), pack(8));
        for (pair, taps) in plan.iter().enumerate() {
            let select = |index: &[u8; 16]| {
                vreinterpretq_u16_u8(vqtbl2q_u8(table, vld1q_u8(index.as_ptr())))
            };
            let a = select(&taps[0]);
            let b = select(&taps[1]);
            let w = vreinterpretq_u16_u8(vld1q_u8(taps[2].as_ptr()));
            // Work modulo 2^16. 32*a + w*(b-a) is in 0..=32736 even
            // when the difference wrapped, so the rounded sum is exact.
            let sum = vmlaq_u16(vshlq_n_u16::<5>(a), vsubq_u16(b, a), w);
            let pred = vrshrq_n_u16::<5>(sum);
            let pixels = if let Some(res) = res {
                let p = res.as_ptr().add(8 * pair);
                // Saturating before addition preserves the final 10-bit clip.
                let diff = vqmovn_high_s32(vqmovn_s32(vld1q_s32(p)), vld1q_s32(p.add(4)));
                let combined = vqaddq_s16(vreinterpretq_s16_u16(pred), diff);
                let clipped = vmaxq_s16(vdupq_n_s16(0), vminq_s16(combined, vdupq_n_s16(1023)));
                vreinterpretq_u16_s16(clipped)
            } else {
                pred
            };
            // The dispatcher bounds 6 * stride + 8 by dst.len().
            let row = dst.as_mut_ptr().add(stride.wrapping_mul(4 * pair));
            vst1_u8(row, vreinterpret_u8_u16(vget_low_u16(pixels)));
            vst1_u8(
                row.add(stride.wrapping_mul(2)),
                vreinterpret_u8_u16(vget_high_u16(pixels)),
            );
        }
    }
}

#[target_feature(enable = "neon")]
unsafe fn reconstruct<const N: usize>(
    border: &[i32],
    res: &[i32],
    dst: &mut [u8],
    stride: usize,
    mode: Intra10,
) {
    // SAFETY: the dispatcher checked the output square and packed residual.
    // x and y are multiples of four for each group, or a complete row
    // within one group. The top and left edges both extend to 2*N samples.
    unsafe {
        let corner = 2 * N;
        let top = border.as_ptr().add(corner + 1);
        let left = |y: usize| *top.sub(y + 2);
        let mut store = |x: usize, y: usize, pred: int32x4_t| {
            // The checked span in intra10 already bounds these products.
            let offset = y.wrapping_mul(stride).wrapping_add(x);
            let p = dst.as_mut_ptr().add(offset.wrapping_mul(2));
            let residual = vld1q_s32(res.as_ptr().add(y * N + x));
            let pixels = vqmovun_s32(vqaddq_s32(pred, residual));
            vst1_u8(p, vreinterpret_u8_u16(vmin_u16(pixels, vdup_n_u16(1023))));
        };
        let side = N as i32;
        let round = |sum| {
            vshlq_s32(
                vaddq_s32(sum, vdupq_n_s32(side)),
                vdupq_n_s32(-1 - N.trailing_zeros() as i32),
            )
        };
        match mode {
            Intra10::Planar => {
                let right = *top.add(N);
                let bottom = left(N);
                let lanes = vld1q_s32([1, 2, 3, 4].as_ptr());
                for x in (0..N).step_by(4) {
                    let w = vaddq_s32(lanes, vdupq_n_s32(x as i32));
                    let a = vld1q_s32(top.add(x));
                    let vertical_step = vsubq_s32(vdupq_n_s32(bottom), a);
                    let mut base = vmlaq_n_s32(vmulq_n_s32(a, side), w, right);
                    let other = vsubq_s32(vdupq_n_s32(side), w);
                    for y in 0..N {
                        base = vaddq_s32(base, vertical_step);
                        store(x, y, round(vmlaq_n_s32(base, other, left(y))));
                    }
                }
            }
            Intra10::Dc { edge } => {
                let mut sum = vdupq_n_s32(0);
                for i in (0..N).step_by(4) {
                    sum = vaddq_s32(sum, vld1q_s32(top.add(i)));
                    sum = vaddq_s32(sum, vld1q_s32(border.as_ptr().add(N + i)));
                }
                let dc = vaddvq_s32(sum).wrapping_add(side) >> (N.trailing_zeros() + 1);
                let flat = vdupq_n_s32(dc);
                for x in (0..N).step_by(4) {
                    if edge {
                        let row = vaddq_s32(vld1q_s32(top.add(x)), vmulq_n_s32(flat, 3));
                        let row = if x == 0 {
                            vsetq_lane_s32::<0>(
                                left(0).wrapping_add(2 * dc).wrapping_add(*top),
                                row,
                            )
                        } else {
                            row
                        };
                        store(x, 0, vrshrq_n_s32::<2>(row));
                    }
                    for y in usize::from(edge)..N {
                        let p = if edge && x == 0 {
                            let v = left(y).wrapping_add(3 * dc + 2) >> 2;
                            vsetq_lane_s32::<0>(v, flat)
                        } else {
                            flat
                        };
                        store(x, y, p);
                    }
                }
            }
            Intra10::Axis { horizontal, edge } => {
                let origin = *top.sub(1);
                for x in (0..N).step_by(4) {
                    let above = vld1q_s32(top.add(x));
                    for y in 0..N {
                        let pred = if horizontal {
                            let row = vdupq_n_s32(left(y));
                            if edge && y == 0 {
                                let diff = vhsubq_s32(above, vdupq_n_s32(origin));
                                vmaxq_s32(
                                    vdupq_n_s32(0),
                                    vminq_s32(vaddq_s32(row, diff), vdupq_n_s32(1023)),
                                )
                            } else {
                                row
                            }
                        } else if edge && x == 0 {
                            let d = left(y).wrapping_sub(origin) >> 1;
                            vsetq_lane_s32::<0>((*top).wrapping_add(d).clamp(0, 1023), above)
                        } else {
                            above
                        };
                        store(x, y, pred);
                    }
                }
            }
            Intra10::Angle { horizontal, delta } => {
                // The second tap is not read at integral displacements,
                // including the last four samples at the full +32 angle.
                let predict = |line: usize, along: usize| {
                    let d = (line as i32 + 1).wrapping_mul(delta);
                    let frac = d & 31;
                    let i = ((corner as i32 + 1 + (d >> 5)) as usize).wrapping_add(along);
                    let p = border.as_ptr().add(i);
                    let a = vld1q_s32(p);
                    let b = vld1q_s32(p.add(usize::from(frac != 0)));
                    vrshrq_n_s32::<5>(vmlaq_n_s32(vmulq_n_s32(a, 32 - frac), b, frac))
                };
                if horizontal {
                    // Four adjacent columns share a 4x4 transpose, so
                    // residual loads and pixel stores stay in raster order.
                    for x in (0..N).step_by(4) {
                        for y in (0..N).step_by(4) {
                            let a = predict(x, y);
                            let b = predict(x + 1, y);
                            let c = predict(x + 2, y);
                            let d = predict(x + 3, y);
                            let ab = vtrnq_s32(a, b);
                            let cd = vtrnq_s32(c, d);
                            let low = |a, b| vcombine_s32(vget_low_s32(a), vget_low_s32(b));
                            let high = |a, b| vcombine_s32(vget_high_s32(a), vget_high_s32(b));
                            store(x, y, low(ab.0, cd.0));
                            store(x, y + 1, low(ab.1, cd.1));
                            store(x, y + 2, high(ab.0, cd.0));
                            store(x, y + 3, high(ab.1, cd.1));
                        }
                    }
                } else {
                    for y in 0..N {
                        for x in (0..N).step_by(4) {
                            store(x, y, predict(y, x));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angular4_10_checks_last_row_and_skips_uncoded_residuals() {
        let k = Kernels::new(Acceleration::Neon);
        let border = [1023; 16];
        let mut plan = [[[0; 16]; 3]; 2];
        for pair in &mut plan {
            for idx in &mut pair[..2] {
                for lane in idx.chunks_exact_mut(2) {
                    lane[1] = 1;
                }
            }
        }
        let mut dst = [0xa5; 39];
        assert!(!k.angular4_10(&border, None, &mut dst[..37], 5, &plan));
        assert!(!k.angular4_10(&border, None, &mut dst, 3, &plan));
        assert!(!k.angular4_10(&border, None, &mut dst, usize::MAX, &plan));
        assert!(!Kernels::new(Acceleration::Scalar).angular4_10(&border, None, &mut dst, 5, &plan));
        assert_eq!(dst, [0xa5; 39]);
        if k.level() == Acceleration::Neon {
            for res in [None, Some(&[i32::MIN; 16])] {
                assert!(k.angular4_10(&border, res, &mut dst[1..], 5, &plan));
                assert_eq!(dst[0], 0xa5);
                let expected = if res.is_some() { [0, 0] } else { [255, 3] };
                for row in dst[1..].chunks(10) {
                    assert_eq!(&row[..8], expected.repeat(4));
                    assert!(row[8..].iter().all(|&b| b == 0xa5));
                }
            }
        }
    }

    #[test]
    fn intra10_checks_each_window_and_handles_unaligned_rows() {
        let k = Kernels::new(Acceleration::Neon);
        let (b, r) = ([1023; 17], [1; 16]);
        // No room after the 4th sample of the last row of stride 5.
        let mut dst = [0xa5; 39];
        let mode = Intra10::Planar;
        assert!(!k.intra10::<4>(&b, &r, &mut dst[..37], 5, mode));
        assert!(!k.intra10::<4>(&b[..16], &r, &mut dst, 5, mode));
        assert!(!k.intra10::<4>(&b, &r[..15], &mut dst, 5, mode));
        assert!(!k.intra10::<4>(&b, &r, &mut dst, 3, mode));
        assert!(!k.intra10::<4>(&b, &r, &mut dst, usize::MAX, mode));
        assert!(!Kernels::new(Acceleration::Scalar).intra10::<4>(&b, &r, &mut dst, 5, mode));
        for delta in [i32::MIN, -33, 33, i32::MAX] {
            let bad = Intra10::Angle {
                horizontal: true,
                delta,
            };
            assert!(!k.intra10::<4>(&b, &r, &mut dst, 5, bad));
        }
        assert_eq!(dst, [0xa5; 39]);
        if k.level() == Acceleration::Neon {
            assert!(k.intra10::<4>(&b, &r, &mut dst[1..], 5, mode));
            assert_eq!(dst[0], 0xa5);
            for row in dst[1..].chunks(10) {
                assert_eq!(&row[..8], [0xff, 3].repeat(4));
                assert!(row[8..].iter().all(|&b| b == 0xa5));
            }
        }
    }
}
