// SPDX-License-Identifier: LGPL-3.0-or-later
// Shared fixed-width loops. Each backend instantiates them with its own
// target features so LLVM can vectorize the regular, contiguous lanes.
macro_rules! transforms {
    ($feature:literal, $lanes:literal) => {
        #[target_feature(enable = $feature)]
        pub(crate) unsafe fn dequant_list<const N: usize>(
            coeff: &mut [i32],
            raster: &[u8; 64],
            dc: u8,
            level: i32,
            shift: u8,
        ) -> bool {
            let round = 1 << (shift - 1);
            let scale = N / 8;
            // Reuse the same factors for 1, 2 or 4 contiguous rows.
            // 32768 * 72 * 255 plus rounding fits in a signed i32.
            let first = coeff[0];
            for (weights, rows) in raster
                .chunks_exact(8)
                .zip(coeff.chunks_exact_mut(N * scale))
            {
                let factors: [i32; N] =
                    std::array::from_fn(|i| level.wrapping_mul(i32::from(weights[i / scale])));
                for row in rows.chunks_exact_mut(N) {
                    for (c, m) in row.iter_mut().zip(factors.iter()) {
                        let v = c.wrapping_mul(*m).wrapping_add(round);
                        *c = (v >> shift).clamp(-32768, 32767);
                    }
                }
            }
            // Keeping DC out of the inner loop gives every lane the same formula.
            if N >= 16 {
                let v = first
                    .wrapping_mul(level)
                    .wrapping_mul(i32::from(dc))
                    .wrapping_add(round);
                coeff[0] = (v >> shift).clamp(-32768, 32767);
            }
            true
        }

        #[target_feature(enable = $feature)]
        pub(crate) unsafe fn dequant(coeff: &mut [i32], factor: i32, shift: u8) -> bool {
            let round = 1 << (shift - 1);
            // With 15-bit levels, 32768 * 65535 + round fits in i32.
            for group in coeff.chunks_exact_mut($lanes) {
                for c in group {
                    let v = c.wrapping_mul(factor).wrapping_add(round);
                    *c = (v >> shift).clamp(-32768, 32767);
                }
            }
            true
        }

        #[target_feature(enable = $feature)]
        pub(crate) unsafe fn planar(n: usize, left: &[i32], top: &[i32], dst: &mut [i32]) -> bool {
            use std::num::Wrapping as W;
            let side = W(n as i32);
            let shift = n.trailing_zeros() as usize + 1;
            let top_right = W(top[n]);
            let bottom_left = W(left[left.len() - 1 - n]);
            for (y, row) in dst.chunks_exact_mut(n).enumerate() {
                let a = W(left[left.len() - 1 - y]);
                let h = W(y as i32 + 1);
                let base = side * a + h * bottom_left + side;
                let dx = top_right - a;
                for (j, (pixels, above)) in row
                    .chunks_exact_mut($lanes)
                    .zip(top.chunks_exact($lanes))
                    .enumerate()
                {
                    for i in 0..$lanes {
                        let w = W((j * $lanes + i) as i32 + 1);
                        let pred = base + w * dx + (side - h) * W(above[i]);
                        pixels[i] = pixels[i].saturating_add((pred >> shift).0);
                    }
                }
            }
            true
        }

        #[target_feature(enable = $feature)]
        pub(crate) unsafe fn dct<const N: usize>(
            coeff: &mut [i32],
            matrix: &[[i8; 32]; 32],
            shift: u8,
            mut prediction: Option<(&mut [u8], usize)>,
        ) -> bool {
            // Transpose as we go to keep the multiply-adds contiguous.
            // 32 * 90 * 32768 + rounding fits in an i32 in both passes.
            let mut tmp = [[0i32; N]; N];
            let mut columns = 0u32;
            for (j, row) in coeff.chunks_exact(N).enumerate() {
                // A zero row adds no basis vector to any column.
                if N >= 16 && row == [0; N] {
                    continue;
                }
                let basis = &matrix[j * (32 / N)];
                for (x, (sum, &c)) in tmp.iter_mut().zip(row).enumerate() {
                    if c != 0 {
                        columns |= 1 << x;
                        for i in 0..N {
                            sum[i] = sum[i].wrapping_add(c.wrapping_mul(i32::from(basis[i])));
                        }
                    }
                }
            }
            let rounding = 1i32 << (shift - 1);
            for (y, row) in coeff.chunks_exact_mut(N).enumerate() {
                let mut sum = [0i32; N];
                // An empty column stays zero through rounding and clipping.
                let mut active = columns;
                while active != 0 {
                    let j = active.trailing_zeros() as usize;
                    active &= active - 1;
                    let c = (tmp[j][y].wrapping_add(64) >> 7).clamp(-32768, 32767);
                    if c != 0 {
                        let basis = &matrix[j * (32 / N)];
                        for i in 0..N {
                            sum[i] = sum[i].wrapping_add(c.wrapping_mul(i32::from(basis[i])));
                        }
                    }
                }
                if let Some((pixels, stride)) = &mut prediction {
                    let start = y * *stride;
                    let dst = &mut pixels[start..start + N];
                    for i in 0..N {
                        let delta = sum[i].wrapping_add(rounding) >> shift;
                        dst[i] = i32::from(dst[i]).wrapping_add(delta).clamp(0, 255) as u8;
                    }
                } else {
                    for (v, a) in row.iter_mut().zip(sum) {
                        *v = a.wrapping_add(rounding) >> shift;
                    }
                }
            }
            true
        }
    };
}
