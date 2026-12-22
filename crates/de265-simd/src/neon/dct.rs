// SPDX-License-Identifier: LGPL-3.0-or-later
//! Four independent lines per vector. Both passes use signed 16-bit
//! inputs and a widening butterfly. Only the first pass clips its output.
use std::arch::aarch64::*;

#[inline]
#[target_feature(enable = "neon")]
pub(crate) unsafe fn inverse8<const SHIFT: i32, const DEQUANT: bool>(
    coeff: &mut [i32; 64],
    factor: i32,
) {
    // Only the first half of each odd basis is needed. Pair the taps
    // in the same order as the 16-point weights supplied by the core.
    const WEIGHTS: crate::PackedDct = {
        let mut m = [[0; 32]; 32];
        let basis = [
            [64, 64, 64, 64],
            [89, 75, 50, 18],
            [83, 36, -36, -83],
            [75, -18, -89, -50],
            [64, -64, -64, 64],
            [50, -89, 18, 75],
            [36, -83, 83, -36],
            [18, -50, 75, -89],
        ];
        let mut i = 0;
        while i < 32 {
            m[i / 4 * 4][i % 4] = basis[i / 4][i % 4];
            i += 1;
        }
        crate::PackedDct::new(&m)
    };
    // SAFETY: the array holds eight complete rows, and NEON is enabled.
    unsafe { inverse::<8, 2, SHIFT, DEQUANT>(coeff, &WEIGHTS.0, factor) }
}

// Keep intermediates in vector registers in the NEON-only caller.
#[inline(always)]
unsafe fn butterfly<const N: usize>(src: [int16x4_t; N], w: &[[i32; 16]; 16]) -> [int32x4_t; N] {
    const { assert!(matches!(N, 8 | 16 | 32)) }
    // SAFETY: the packed weights are pairs of signed 16-bit coefficients
    // in little-endian order. One vector reads four pairs from columns
    // i..i+4, with i ≤ 12 and row ≤ 15. Even for signed i8 weights
    // each accumulator is bounded by 32 * 128 * 32768.
    unsafe {
        let taps = |j: usize, i: usize| vld1q_s16(w[j].as_ptr().add(i).cast());
        let pair = |a, b, w| {
            [
                vmlal_laneq_s16::<1>(vmull_laneq_s16::<0>(a, w), b, w),
                vmlal_laneq_s16::<3>(vmull_laneq_s16::<2>(a, w), b, w),
            ]
        };
        let [a, b] = pair(src[0], src[N / 2], taps(0, 0));
        let [c, d] = pair(src[N / 4], src[3 * N / 4], taps(1, 0));
        let mut out = [vdupq_n_s32(0); N];
        out[0] = vaddq_s32(a, c);
        out[1] = vaddq_s32(b, d);
        out[2] = vsubq_s32(b, d);
        out[3] = vsubq_s32(a, c);
        // Extend the even outputs with four odd dot products at a time.
        // The opposite half of each odd basis is its negated reflection.
        macro_rules! extend {
            ($m:literal, $i:literal) => {{
                let mut o = [vdupq_n_s32(0); 4];
                for j in 0..$m / 4 {
                    let a = src[(4 * j + 1) * (N / $m)];
                    let b = src[(4 * j + 3) * (N / $m)];
                    let w = taps($m / 4 + j, $i);
                    o[0] = vmlal_laneq_s16::<1>(vmlal_laneq_s16::<0>(o[0], a, w), b, w);
                    o[1] = vmlal_laneq_s16::<3>(vmlal_laneq_s16::<2>(o[1], a, w), b, w);
                    o[2] = vmlal_laneq_s16::<5>(vmlal_laneq_s16::<4>(o[2], a, w), b, w);
                    o[3] = vmlal_laneq_s16::<7>(vmlal_laneq_s16::<6>(o[3], a, w), b, w);
                }
                for (j, odd) in o.into_iter().enumerate() {
                    let i = $i + j;
                    out[$m - 1 - i] = vsubq_s32(out[i], odd);
                    out[i] = vaddq_s32(out[i], odd);
                }
            }};
        }
        extend!(8, 0);
        if N >= 16 {
            extend!(16, 0);
            extend!(16, 4);
        }
        if N == 32 {
            extend!(32, 0);
            extend!(32, 4);
            extend!(32, 8);
            extend!(32, 12);
        }
        out
    }
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn inverse<
    const N: usize,
    const GROUPS: usize,
    const SHIFT: i32,
    const DEQUANT: bool,
>(
    coeff: &mut [i32],
    w: &[[i32; 16]; 16],
    factor: i32,
) {
    const { assert!(matches!(N, 8 | 16 | 32)) }
    const { assert!(GROUPS == N / 4) }
    const { assert!(!DEQUANT || (N == 8 && SHIFT == 12)) }
    debug_assert_eq!(coeff.len(), N * N);
    // SAFETY: dispatch checked N full rows. Every load and store below
    // addresses a 4x4 tile whose origin is a multiple of four in 0..N.
    // Finish all vertical reads before overwriting the coefficient block.
    unsafe {
        let mut tmp = [std::mem::MaybeUninit::<[int16x4_t; N]>::uninit(); GROUPS];
        for x in (0..N).step_by(4) {
            let src = std::array::from_fn(|y| {
                let v = vld1q_s32(coeff.as_ptr().add(y * N + x));
                if DEQUANT {
                    // Round in i32 before combining the shift and signed clip.
                    vqshrn_n_s32::<2>(vmlaq_n_s32(vdupq_n_s32(2), v, factor))
                } else {
                    vqmovn_s32(v)
                }
            });
            let col = butterfly::<N>(src, w);
            for (j, values) in col.chunks_exact(4).enumerate() {
                // Round and clip first, then transpose the four i16 rows.
                let r = |i: usize| vqrshrn_n_s32::<7>(values[i]);
                let ab = vtrn_s16(r(0), r(1));
                let cd = vtrn_s16(r(2), r(3));
                let zip = |a, b| vtrn_s32(vreinterpret_s32_s16(a), vreinterpret_s32_s16(b));
                let ac = zip(ab.0, cd.0);
                let bd = zip(ab.1, cd.1);
                // Each group contains N vectors, with the same alignment
                // as an array of four. Write just the current four columns.
                let tiles = tmp[j].as_mut_ptr().cast::<[int16x4_t; 4]>();
                tiles.add(x / 4).write([
                    vreinterpret_s16_s32(ac.0),
                    vreinterpret_s16_s32(bd.0),
                    vreinterpret_s16_s32(ac.1),
                    vreinterpret_s16_s32(bd.1),
                ]);
            }
        }
        for (j, src) in tmp.iter().enumerate() {
            // Each of the N/4 active groups received N/4 disjoint
            // four-vector writes above, covering the entire group.
            let row = butterfly::<N>(*src.assume_init_ref(), w);
            for (k, values) in row.chunks_exact(4).enumerate() {
                // Keep the horizontal result in i32 until prediction.
                let r = |i: usize| vrshrq_n_s32::<SHIFT>(values[i]);
                let ab = vtrnq_s32(r(0), r(1));
                let cd = vtrnq_s32(r(2), r(3));
                let mut store = |i: usize, a, b| {
                    let p = coeff.as_mut_ptr().add((4 * j + i) * N + 4 * k);
                    let a = vreinterpretq_s64_s32(a);
                    let b = vreinterpretq_s64_s32(b);
                    vst1q_s32(p, vreinterpretq_s32_s64(vzip1q_s64(a, b)));
                    vst1q_s32(p.add(2 * N), vreinterpretq_s32_s64(vzip2q_s64(a, b)));
                };
                store(0, ab.0, cd.0);
                store(1, ab.1, cd.1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Acceleration, Kernels, PackedDct};

    // Rebuild the HEVC basis from its first column, independently of
    // the tap pairing, butterfly and reflection used by the kernel.
    fn basis() -> [[i8; 32]; 32] {
        let mut matrix = [[0; 32]; 32];
        let magnitudes = [
            64, 90, 90, 90, 89, 88, 87, 85, 83, 82, 80, 78, 75, 73, 70, 67, 64, 61, 57, 54, 50, 46,
            43, 38, 36, 31, 25, 22, 18, 13, 9, 4,
        ];
        for (k, row) in matrix.iter_mut().enumerate() {
            for (x, dst) in row.iter_mut().enumerate() {
                let angle = (2 * x + 1) * k % 128;
                let angle = angle.min(128 - angle);
                *dst = if angle < 32 {
                    magnitudes[angle]
                } else {
                    -magnitudes[64 - angle]
                };
            }
        }
        matrix
    }

    #[test]
    fn butterflies_match_wide_transform() {
        let kernels = Kernels::new(Acceleration::Neon);
        if kernels.level() != Acceleration::Neon {
            return;
        }
        let matrix = basis();
        let packed = PackedDct::new(&matrix);
        let mut seed = 265u32;
        for (n, last) in [(8, 10), (8, 12), (16, 10), (16, 12), (32, 12)] {
            let mut data = [0i32; 1026];
            for trial in 0..n * n + 128 {
                data.fill(0);
                data[0] = i32::MIN;
                data[n * n + 1] = i32::MAX;
                let coeff = &mut data[1..=n * n];
                if trial < n * n {
                    coeff[trial] = if trial % 2 == 0 { -32768 } else { 32767 };
                } else {
                    for c in &mut *coeff {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        *c = match trial % 4 {
                            0 => {
                                if seed >> 31 == 0 {
                                    -32768
                                } else {
                                    32767
                                }
                            }
                            1 => (seed as i32) >> 24,
                            2 => (seed as i32) >> 16,
                            _ => {
                                if seed & 7 == 0 {
                                    (seed as i32) >> 16
                                } else {
                                    0
                                }
                            }
                        };
                    }
                }
                let mut expect = coeff.to_vec();
                for shift in [7, last] {
                    let input = expect.clone();
                    for x in 0..n {
                        for y in 0..n {
                            let sum = (0..n)
                                .map(|k| {
                                    i64::from(input[k * n + x]) * i64::from(matrix[k * (32 / n)][y])
                                })
                                .sum::<i64>();
                            let out = (sum + (1 << (shift - 1))) >> shift;
                            expect[x * n + y] = if shift == 7 {
                                out.clamp(-32768, 32767)
                            } else {
                                out
                            } as i32;
                        }
                    }
                }
                if n == 8 {
                    assert!(kernels.inverse8((&mut *coeff).try_into().unwrap(), last, None));
                } else {
                    assert!(kernels.inverse_large(coeff, &packed, last));
                }
                assert_eq!(coeff, expect, "size={n}, shift={last}, trial={trial}");
                assert_eq!(data[0], i32::MIN);
                assert_eq!(data[n * n + 1], i32::MAX);
            }
        }
    }

    #[test]
    fn butterfly_dispatch_declines_other_shapes_shifts_and_fusion() {
        let kernels = Kernels::new(Acceleration::Neon);
        let packed = PackedDct::new(&basis());
        let mut small = [1; 64];
        let mut pixels = [91; 64];
        let mut large = [1; 1024];
        assert!(!kernels.inverse8(&mut small, 11, None));
        assert!(!kernels.inverse8(&mut small, 12, Some((&mut pixels, 8))));
        assert!(!kernels.inverse8(&mut small, 10, Some((&mut pixels, 8))));
        assert!(!kernels.inverse_large(&mut large, &packed, 10));
        assert!(!kernels.inverse_large(&mut large, &packed, 11));
        assert!(!kernels.inverse_large(&mut large[..256], &packed, 11));
        assert!(!kernels.inverse_large(&mut large[..1023], &packed, 12));
        assert!(!kernels.inverse_large(&mut large[..257], &packed, 12));
        assert!(!kernels.inverse_large(&mut large[..255], &packed, 10));
        assert_eq!(small, [1; 64]);
        assert_eq!(pixels, [91; 64]);
        assert_eq!(large, [1; 1024]);
    }
}
