// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of transform.cc and fallback-dct.cc.
use super::matrices::{DCT, DST};
use crate::params::{Chroma, ScalingLists};

// HEVC Table 8-22. The input index can reach 57, but for 4:2:2 and
// 4:4:4 all indices above 51 map to 51 before the bit-depth offset.
#[inline]
pub(super) fn chroma_qp(chroma: Chroma, q: i32) -> i32 {
    if chroma != Chroma::Yuv420 {
        return q.min(51);
    }
    const MAP: [i32; 13] = [29, 30, 31, 32, 33, 33, 34, 34, 35, 35, 36, 36, 37];
    match q.min(57) {
        v @ ..=29 => v,
        v @ 30..=42 => MAP[(v - 30) as usize],
        v => v - 6,
    }
}

pub(super) fn dynamic_range(depth: u8, extended: bool) -> u8 {
    if extended {
        15.max(depth + 6)
    } else {
        15
    }
}

#[derive(Default)]
pub(super) struct Options<'a> {
    pub prediction: Option<(&'a mut [u8], usize)>,
    pub kernels: de265_simd::Kernels,
    /// Only coeff[0] is valid. All AC coefficients are implicitly zero.
    pub dc_only: bool,
    pub skip: bool,
    pub extended: bool,
}

// Fixed-size 4x4 path. For a 15-bit transform range, either pass is
// bounded by 4 * 90 * 32768 plus rounding. Keep the signed intermediate
// clip between passes, also for the intra luma sine transform.
fn inverse4(coeff: &mut [i32], dst: bool, shift: u8) {
    fn pass<const SINE: bool>(input: [i32; 4]) -> [i32; 4] {
        std::array::from_fn(|i| {
            let mut sum = 0i32;
            for j in 0..4 {
                let scale = if SINE { DST[j][i] } else { DCT[j * 8][i] };
                sum = sum.wrapping_add(input[j].wrapping_mul(i32::from(scale)));
            }
            sum
        })
    }
    fn apply<const SINE: bool>(a: &mut [i32; 16], shift: u8) {
        let mut col = [[0i32; 4]; 4];
        for x in 0..4 {
            col[x] = pass::<SINE>(std::array::from_fn(|j| a[4 * j + x]))
                .map(|v| (v.wrapping_add(64) >> 7).clamp(-32768, 32767));
        }
        let round = 1 << (shift - 1);
        for y in 0..4 {
            let out = pass::<SINE>(std::array::from_fn(|j| col[j][y]));
            for x in 0..4 {
                a[4 * y + x] = out[x].wrapping_add(round) >> shift;
            }
        }
    }
    let a = coeff.try_into().expect("4x4 transform");
    if dst {
        apply::<true>(a, shift)
    } else {
        apply::<false>(a, shift)
    }
}

// Keep scaling list expansion at a known block size. Large transforms
// often have entire rows of zero coefficients, especially on stills.
fn dequant_list<const N: usize>(
    coeff: &mut [i32],
    lists: &ScalingLists,
    component: usize,
    level: i32,
    shift: u8,
    kernels: de265_simd::Kernels,
) -> bool {
    if N >= 8 {
        if let Some((weights, dc)) = lists.matrix(N, component) {
            if kernels.dequant_list::<N>(coeff, weights, dc, level, shift) {
                return coeff[1..].iter().all(|&v| v == 0);
            }
        }
    }
    let round = 1 << (shift - 1);
    for (y, row) in coeff.chunks_exact_mut(N).enumerate() {
        if N >= 16 && row == [0; N] {
            continue;
        }
        for (x, c) in row.iter_mut().enumerate() {
            let m = i32::from(lists.factor(N, component, x, y).unwrap_or(16));
            // Signed 15-bit range, level <= 72 and 8-bit weights.
            // 32768 * 72 * 255 plus rounding fits in i32.
            let v = c.wrapping_mul(level).wrapping_mul(m).wrapping_add(round);
            *c = (v >> shift).clamp(-32768, 32767);
        }
    }
    coeff[1..].iter().all(|&v| v == 0)
}

// Both DCT passes use a constant first basis vector. Preserve the
// intermediate rounding and clip before adding the residual to pixels.
#[inline]
fn inverse_dc(
    coeff: &mut [i32],
    n: usize,
    limit: i64,
    final_shift: u8,
    prediction: Option<(&mut [u8], usize)>,
) -> bool {
    let dc = ((i64::from(coeff[0]) * 64 + 64) >> 7).clamp(-limit, limit - 1);
    let delta = ((dc * 64 + (1 << (final_shift - 1))) >> final_shift) as i32;
    if let Some((pixels, stride)) = prediction {
        for row in pixels.chunks_mut(stride).take(n) {
            for v in &mut row[..n] {
                *v = i32::from(*v).wrapping_add(delta).clamp(0, 255) as u8;
            }
        }
        return true;
    }
    coeff.fill(delta);
    false
}

/// True if the final pass has already written the prediction plane.
pub(super) fn inverse(
    coeff: &mut [i32],
    log2: u8,
    component: usize,
    qp: i32,
    depth: u8,
    scaling: Option<&ScalingLists>,
    mut options: Options<'_>,
) -> bool {
    const LEVEL: [i64; 6] = [40, 45, 51, 57, 64, 72];
    let n = 1usize << log2;
    // QP is signed for Main 10. Apply the bit-depth offset after the
    // chroma mapping, keeping the unshifted QP for deblocking.
    let qp = (qp + 6 * i32::from(depth - 8)).max(0);
    let factor = LEVEL[(qp % 6) as usize] << (qp / 6);
    let skip = options.skip;
    let range = dynamic_range(depth, options.extended);
    let limit = 1i64 << range;
    let shift = depth + log2 + 10 - range;
    let final_shift = 5 + range - depth;
    let rounding = 1 << (final_shift - 1);
    let dst = n == 4 && component == 0;
    if options.dc_only {
        if !skip && !dst {
            // The last significant position was (0, 0). Use the exact
            // scaling-list entry for this component and read no AC slots.
            let m = scaling
                .and_then(|s| s.factor(n, component, 0, 0))
                .unwrap_or(16);
            let value = (i64::from(coeff[0]) * factor * i64::from(m) + (1 << (shift - 1))) >> shift;
            coeff[0] = value.clamp(-limit, limit - 1) as i32;
            return inverse_dc(coeff, n, limit, final_shift, options.prediction);
        }
        // Transform skip and the 4x4 intra luma sine basis both need
        // the actual zero samples at all remaining positions.
        coeff[1..].fill(0);
    }
    // Fixed-size dequantization also avoids a second pass to detect DC
    // for the 4x4 sine transform. Even a signed 16-bit coefficient at
    // factor 65535 leaves headroom for the rounding term.
    // A default 4x4 scaling list also has weight 16 in every slot,
    // so cancelling four shift bits preserves the exact rounding.
    if log2 == 2
        && range == 15
        && !skip
        && factor <= 65535
        && scaling.is_none_or(|s| s.is_flat_4x4(component))
    {
        let a: &mut [i32; 16] = coeff.try_into().expect("4x4 coefficients");
        if options
            .kernels
            .inverse4(a, factor as i32, shift - 4, final_shift, component == 0)
        {
            return false;
        }
        let round = 1 << (shift - 5);
        for v in a.iter_mut() {
            *v = (v.wrapping_mul(factor as i32).wrapping_add(round) >> (shift - 4))
                .clamp(-32768, 32767);
        }
        inverse4(a, component == 0, final_shift);
        return false;
    }
    // For an 8-bit intra 8x8 without a scaling list, removing the
    // common factor 16 leaves a two-bit dequant shift. The DC-only
    // shortcut above already handled the implicit AC entries. Fuse
    // the remaining coefficient loads with the first DCT pass.
    if log2 == 3
        && depth == 8
        && component < 3
        && !skip
        && scaling.is_none()
        && options.prediction.is_none()
        && options
            .kernels
            .dequant_inverse8(coeff.try_into().expect("8x8 coefficients"), factor)
    {
        return false;
    }
    let mut dc_only = true;
    if range == 15
        && !skip
        && scaling.is_none()
        && options.kernels.dequant(coeff, factor, shift - 4)
    {
        dc_only = coeff[1..].iter().all(|&v| v == 0);
    } else if let Some(lists) =
        scaling.filter(|_| range == 15 && !skip && qp / 6 < i32::from(shift))
    {
        // Cancel the common power of two before the multiply and round.
        let level = LEVEL[(qp % 6) as usize] as i32;
        let shift = shift - (qp / 6) as u8;
        dc_only = match n {
            4 => dequant_list::<4>(coeff, lists, component, level, shift, options.kernels),
            8 => dequant_list::<8>(coeff, lists, component, level, shift, options.kernels),
            16 => dequant_list::<16>(coeff, lists, component, level, shift, options.kernels),
            32 => dequant_list::<32>(coeff, lists, component, level, shift, options.kernels),
            _ => unreachable!(),
        };
    } else {
        for (i, c) in coeff.iter_mut().enumerate() {
            if *c == 0 {
                continue;
            }
            dc_only &= i == 0;
            let m = scaling
                .filter(|_| !skip || n == 4)
                .and_then(|s| s.factor(n, component, i % n, i / n))
                .unwrap_or(16);
            let value = (i64::from(*c) * factor * i64::from(m) + (1 << (shift - 1))) >> shift;
            *c = value.clamp(-limit, limit - 1) as i32;
            if skip {
                *c = (((i64::from(*c) << (5 + log2)) + rounding) >> final_shift) as i32;
            }
        }
    }
    if skip {
        return false;
    }
    // Vertical, then horizontal. The first stage clips to the configured
    // transform range. The final sum is clipped after adding prediction.
    if dc_only && !dst {
        return inverse_dc(coeff, n, limit, final_shift, options.prediction);
    }
    if range == 15 && n == 4 {
        inverse4(coeff, dst, final_shift);
        return false;
    }
    let add = options.prediction.is_some();
    // Keep direct inter prediction on the fused path below.
    const WEIGHTS: de265_simd::PackedDct = de265_simd::PackedDct::new(&DCT);
    if !add && range == 15 && n >= 16 && options.kernels.inverse_large(coeff, &WEIGHTS, final_shift)
    {
        return false;
    }
    if range == 15
        && n == 8
        && options.kernels.inverse8(
            coeff.try_into().expect("8x8 coefficients"),
            final_shift,
            options.prediction.as_mut().map(|(p, s)| (&mut **p, *s)),
        )
    {
        return add;
    }
    if range == 15
        && match n {
            8 => options.kernels.dct_with_prediction::<8>(
                coeff,
                &DCT,
                final_shift,
                options.prediction,
            ),
            16 => options.kernels.dct_with_prediction::<16>(
                coeff,
                &DCT,
                final_shift,
                options.prediction,
            ),
            32 => options.kernels.dct_with_prediction::<32>(
                coeff,
                &DCT,
                final_shift,
                options.prediction,
            ),
            _ => false,
        }
    {
        return add;
    }
    let mut tmp = [0i64; 1024];
    for j in 0..n {
        let row: &[i8] = if dst {
            &DST[j]
        } else {
            &DCT[j * (32 / n)][..n]
        };
        for x in 0..n {
            let c = coeff[j * n + x];
            if c == 0 {
                continue;
            }
            for y in 0..n {
                tmp[y * n + x] += i64::from(row[y]) * i64::from(c);
            }
        }
    }
    let mut row_sum = [0i64; 32];
    for (y, out) in coeff.chunks_exact_mut(n).enumerate() {
        row_sum.fill(0);
        for j in 0..n {
            let c = ((tmp[y * n + j] + 64) >> 7).clamp(-limit, limit - 1);
            if c == 0 {
                continue;
            }
            let row: &[i8] = if dst {
                &DST[j]
            } else {
                &DCT[j * (32 / n)][..n]
            };
            for (v, m) in row_sum.iter_mut().zip(row) {
                *v += i64::from(*m) * c;
            }
        }
        for (v, sum) in out.iter_mut().zip(row_sum) {
            *v = ((sum + rounding) >> final_shift) as i32;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_dequant_matches_wide_product_and_rounding() {
        fn check<const N: usize>() {
            let lists = ScalingLists::default();
            for id in 0..6 {
                for (shift, power, level) in [(5, 0, 40), (8, 2, 57), (16, 15, 72)] {
                    // Include an empty row, both signed limits, and the
                    // smallest right shift after cancelling powers of two.
                    let mut block = vec![0; N * N];
                    for (i, c) in block.iter_mut().enumerate() {
                        if i / N != 1 {
                            *c = [-32768, 32767, -7, 0, -1, 1, 8][i % 7];
                        }
                    }
                    let mut expected = block.clone();
                    let factor = i64::from(level) << power;
                    for (i, c) in expected.iter_mut().enumerate() {
                        let m = lists.factor(N, id, i % N, i / N).unwrap();
                        let value = i64::from(*c) * factor * i64::from(m);
                        *c = ((value + (1i64 << (shift - 1))) >> shift).clamp(-32768, 32767) as i32;
                    }
                    let dequant = |coeff: &mut [i32]| {
                        dequant_list::<N>(
                            coeff,
                            &lists,
                            id,
                            level,
                            shift - power,
                            de265_simd::Kernels::default(),
                        )
                    };
                    assert!(!dequant(&mut block));
                    assert_eq!(block, expected);
                    block[1..].fill(0);
                    assert!(dequant(&mut block));
                }
            }
        }
        check::<4>();
        check::<8>();
        check::<16>();
        check::<32>();
    }

    #[test]
    fn dc_term_reconstructs_a_constant_for_every_dct_size() {
        for log2 in 2..=5 {
            let mut coeff = vec![0; 1 << (2 * log2)];
            coeff[0] = 64 << log2;
            // At QP=0 this dequantizes to 5120 independent of size.
            inverse(&mut coeff, log2, 1, 0, 8, None, Options::default());
            assert!(coeff.iter().all(|&v| v == 40));
        }
    }

    #[test]
    fn implicit_dc_matches_zeroed_block_for_dct_dst_and_skip() {
        let lists = ScalingLists::default();
        for log2 in 2..=5 {
            let len = 1 << (2 * log2);
            for depth in 8..=16 {
                for extended in [false, true] {
                    let limit = 1 << dynamic_range(depth, extended);
                    for (id, qp) in [(0, -48), (0, 22), (1, 51), (2, 0), (3, 17), (5, 57)] {
                        for scaling in [None, Some(&lists)] {
                            for skip in [false, true] {
                                for dc in [-limit, -65, -1, 1, 63, limit - 1] {
                                    let decode = |dc_only| {
                                        let mut coeff =
                                            vec![if dc_only { i32::MIN } else { 0 }; len];
                                        coeff[0] = dc;
                                        assert!(!inverse(
                                            &mut coeff,
                                            log2,
                                            id,
                                            qp,
                                            depth,
                                            scaling,
                                            Options {
                                                dc_only,
                                                skip,
                                                extended,
                                                ..Default::default()
                                            },
                                        ));
                                        coeff
                                    };
                                    assert_eq!(
                                        decode(true),
                                        decode(false),
                                        "{log2} {depth} {id} {qp} {extended} {skip} {dc}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn chroma_qp_distinguishes_input_index_from_mapped_qp() {
        for (index, mapped_420) in [
            (-9, -9),
            (29, 29),
            (30, 29),
            (42, 37),
            (43, 37),
            (51, 45),
            (52, 46),
            (56, 50),
            (57, 51),
            (63, 51),
        ] {
            assert_eq!(chroma_qp(Chroma::Yuv420, index), mapped_420);
            for chroma in [Chroma::Yuv422, Chroma::Yuv444] {
                assert_eq!(chroma_qp(chroma, index), index.min(51));
            }
        }
    }

    #[test]
    fn ten_bit_dequantization_preserves_negative_qp_and_clips_at_the_minimum() {
        for (qp, expected) in [(-24, 40), (-12, 40), (-6, 80), (0, 160)] {
            let mut coeff = [0; 16];
            coeff[0] = 256;
            inverse(&mut coeff, 2, 1, qp, 10, None, Options::default());
            assert_eq!(coeff, [expected; 16]);
        }
    }

    #[test]
    fn sine_basis_and_transform_skip_are_distinct() {
        let mut a = [0; 16];
        a[0] = 256;
        let mut b = a;
        inverse(&mut a, 2, 0, 0, 8, None, Options::default());
        inverse(
            &mut b,
            2,
            0,
            0,
            8,
            None,
            Options {
                skip: true,
                ..Default::default()
            },
        );
        assert_eq!([a[0], a[3], a[15]], [8, 24, 69]);
        assert_eq!(b[0], 160);
        assert!(b[1..].iter().all(|&v| v == 0));
    }

    #[test]
    fn transform_skip_above_4x4_uses_flat_scaling() {
        let lists = ScalingLists::default();
        for log2 in 3..=5 {
            let n = 1 << log2;
            for id in 0..6 {
                // The default matrix has a non-flat high-frequency factor.
                assert!(lists.factor(n, id, n - 1, n - 1).unwrap() > 16);
                let mut coeff = vec![0; n * n];
                coeff[n * n - 1] = 64;
                coeff[n * n - 2] = -64;
                let expected = coeff.clone();
                // At QP 4, 8-bit skip with factor 16 preserves the input.
                inverse(
                    &mut coeff,
                    log2,
                    id,
                    4,
                    8,
                    Some(&lists),
                    Options {
                        skip: true,
                        ..Default::default()
                    },
                );
                assert_eq!(coeff, expected);
            }
        }
    }

    #[test]
    fn extended_precision_preserves_large_signed_skip_coefficients() {
        for depth in 10..=16 {
            let mut coeff = [0; 16];
            coeff[..2].copy_from_slice(&[1 << 21, -(1 << 21)]);
            // The extended transform range is depth + 6. A 4x4 skip
            // shifts this down by four bits, with rounding on both signs.
            inverse(
                &mut coeff,
                2,
                0,
                51,
                depth,
                None,
                Options {
                    skip: true,
                    extended: true,
                    ..Default::default()
                },
            );
            let expected = 1 << (depth + 2);
            assert_eq!(&coeff[..2], &[expected, -expected]);
            assert!(coeff[2..].iter().all(|&v| v == 0));
        }
    }

    #[test]
    fn extreme_scaled_coefficients_clip_before_transform() {
        let mut coeff = [i32::from(i16::MAX); 16];
        coeff[0] = i32::from(i16::MIN);
        inverse(
            &mut coeff,
            2,
            0,
            51,
            8,
            Some(&ScalingLists::default()),
            Options {
                skip: true,
                ..Default::default()
            },
        );
        assert_eq!(coeff[0], -1024);
        assert_eq!(coeff[1], 1024);
    }
}

#[test]
fn small_inverse_basis_vectors_match_scalar_at_all_depths() {
    use crate::Acceleration::*;
    let lists = ScalingLists::default();
    // Excite every coefficient separately, including the 4x4 luma
    // sine basis. Large signed levels exercise both intermediate clips.
    for (log2, component) in [(2, 0), (2, 1), (3, 0)] {
        let len = 1 << (2 * log2);
        for depth in 8..=16 {
            for i in 0..len {
                for value in [-32768, -3, 5, 32767] {
                    let decode = |level, scaling| {
                        let mut block = [0; 64];
                        block[i] = value;
                        inverse(
                            &mut block[..len],
                            log2,
                            component,
                            24 - 6 * i32::from(depth - 8),
                            depth,
                            scaling,
                            Options {
                                kernels: de265_simd::Kernels::new(level),
                                ..Default::default()
                            },
                        );
                        block
                    };
                    let expected = decode(Scalar, None);
                    for level in [Sse41, Avx2, Neon] {
                        assert_eq!(
                            decode(level, None),
                            expected,
                            "{log2} {component} {depth} {i} {value} {level:?}"
                        );
                        if log2 == 2 {
                            assert_eq!(decode(level, Some(&lists)), expected);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn inverse4_matches_wrapping_dequant_and_wide_final_pass() {
    use crate::Acceleration::*;
    let input = [
        i32::MAX,
        i32::MIN,
        32767,
        -32768,
        32768,
        -32769,
        1,
        -1,
        -7,
        32,
        0,
        -127,
        93,
        -80,
        i32::MAX - 3,
        i32::MIN + 3,
    ];
    for level in [Sse41, Avx2, Neon] {
        let kernels = de265_simd::Kernels::new(level);
        if kernels.level() != level {
            continue;
        }
        for sine in [false, true] {
            for factor in [1, 40, 72, 1024, 32768, 65535] {
                for shift in 1..=12 {
                    for last in 4..=12 {
                        let mut expected = input.map(|v| {
                            (v.wrapping_mul(factor).wrapping_add(1 << (shift - 1)) >> shift)
                                .clamp(-32768, 32767)
                        });
                        inverse4(&mut expected, sine, last);
                        let mut block = input;
                        assert!(kernels.inverse4(&mut block, factor, shift, last, sine));
                        assert_eq!(block, expected, "{level:?} {sine} {factor} {shift} {last}");
                    }
                }
            }
        }
    }
}

#[test]
fn large_dct_impulses_match_both_basis_directions() {
    let kernels = de265_simd::Kernels::default();
    let weights = de265_simd::PackedDct::new(&DCT);
    for n in [16, 32] {
        let shifts: &[u8] = match kernels.level() {
            crate::Acceleration::Avx2 => &[4, 10, 12],
            crate::Acceleration::Neon if n == 16 => &[10, 12],
            crate::Acceleration::Neon => &[12],
            _ => return,
        };
        let step = 32 / n;
        for j in 0..n {
            // Exercise each frequency once per dimension, off the diagonal.
            let k = (5 * j + 7) % n;
            let level = if j % 2 == 0 { -32768 } else { 32767 };
            for &shift in shifts {
                let mut block = vec![0; n * n];
                block[j * n + k] = level;
                assert!(kernels.inverse_large(&mut block, &weights, shift));
                for (y, row) in block.chunks_exact(n).enumerate() {
                    let col = (level * i32::from(DCT[j * step][y]) + 64) >> 7;
                    for (&result, &basis) in row.iter().zip(&DCT[k * step]) {
                        assert_eq!(
                            result,
                            (col * i32::from(basis) + (1 << (shift - 1))) >> shift
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn dequant_and_dct_match_wide_scalar_for_all_sizes() {
    use crate::Acceleration::*;
    for log2 in 2..=5 {
        for depth in [8, 10, 12, 16] {
            for qp in [-12, 0, 17, 33, 51] {
                for sparse in [false, true] {
                    let decode = |level| {
                        let mut block = (0..1usize << (2 * log2))
                            .map(|i| {
                                if sparse && i % 7 != 0 {
                                    return 0;
                                }
                                [-32768, 32767, -31, 20, 7, 0, -1, 1, 11, -5, 2]
                                    [(i * i + i / 3) % 11]
                            })
                            .collect::<Vec<_>>();
                        inverse(
                            &mut block,
                            log2,
                            1,
                            qp,
                            depth,
                            None,
                            Options {
                                kernels: de265_simd::Kernels::new(level),
                                ..Default::default()
                            },
                        );
                        block
                    };
                    let expected = decode(Scalar);
                    for level in [Sse41, Avx2, Neon] {
                        assert_eq!(decode(level), expected, "{depth} {qp} {log2} {level:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) fn benchmark() {
    use std::hint::black_box;
    let input: [i32; 256] = std::array::from_fn(|i| if i % 5 == 0 { i as i32 - 127 } else { 0 });
    super::time_kernel("dequant + DST 4x4", 500_000, |kernels| {
        let mut coeff = black_box([12i32; 16]);
        inverse(
            &mut coeff,
            2,
            0,
            24,
            8,
            None,
            Options {
                kernels,
                ..Default::default()
            },
        );
        black_box(&coeff);
    });
    super::time_kernel("dequant + DCT 8x8", 80_000, |kernels| {
        let mut coeff: [i32; 64] = black_box(input[..64].try_into().unwrap());
        inverse(
            &mut coeff,
            3,
            0,
            24,
            8,
            None,
            Options {
                kernels,
                ..Default::default()
            },
        );
        black_box(&coeff);
    });
    super::time_kernel("dequant + DCT 16x16", 10_000, |kernels| {
        let mut coeff = black_box(input);
        inverse(
            &mut coeff,
            4,
            1,
            24,
            10,
            None,
            Options {
                kernels,
                ..Default::default()
            },
        );
        black_box(&coeff);
    });
}

#[test]
fn fused_inter_transform_matches_separate_addition() {
    use crate::Acceleration::*;
    for log2 in [3, 4, 5] {
        let n = 1 << log2;
        let stride = n + 7;
        for dc in [false, true] {
            let input: Vec<_> = (0..n * n)
                .map(|i| {
                    if dc && i != 0 {
                        0
                    } else {
                        ((13 * i + 1) % 47) as i32 - 20
                    }
                })
                .collect();
            let pixels: Vec<_> = (0..stride * (n - 1) + n).map(|i| (i * 73) as u8).collect();
            let mut expected = pixels.clone();
            let mut values = input.clone();
            let add = |dst: &mut [u8], delta: &[i32]| {
                for y in 0..n {
                    for x in 0..n {
                        let v = &mut dst[y * stride + x];
                        *v = (i32::from(*v) + delta[y * n + x]).clamp(0, 255) as u8;
                    }
                }
            };
            inverse(
                &mut values,
                log2,
                3,
                23,
                8,
                None,
                Options {
                    kernels: de265_simd::Kernels::new(Scalar),
                    ..Default::default()
                },
            );
            add(&mut expected, &values);
            for level in [Scalar, Sse41, Avx2, Neon] {
                let mut coeff = input.clone();
                if dc {
                    coeff[1..].fill(i32::MAX);
                }
                let mut actual = pixels.clone();
                let kernels = de265_simd::Kernels::new(level);
                let fused = inverse(
                    &mut coeff,
                    log2,
                    3,
                    23,
                    8,
                    None,
                    Options {
                        kernels,
                        dc_only: dc,
                        prediction: Some((&mut actual, stride)),
                        ..Default::default()
                    },
                );
                assert_eq!(fused, dc || kernels.level() != Scalar);
                if !fused {
                    add(&mut actual, &coeff);
                }
                assert_eq!(actual, expected, "{level:?} {n} {dc}");
            }
        }
    }
}
