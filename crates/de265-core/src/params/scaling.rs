// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 sps.cc scaling lists.

use super::{bounded_se, bounded_ue};
use crate::{bitstream::BitReader, scan::Scan, Result};

const INTRA: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 16, 17, 16, 17, 18, 17, 18, 18, 17, 18, 21, 19, 20,
    21, 20, 19, 21, 24, 22, 22, 24, 24, 22, 22, 24, 25, 25, 27, 30, 27, 25, 25, 29, 31, 35, 35, 31,
    29, 36, 41, 44, 41, 36, 47, 54, 54, 47, 65, 70, 65, 88, 88, 115,
];
const INTER: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 17, 18, 18, 18, 18, 18, 18, 20, 20, 20,
    20, 20, 20, 20, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 28, 28, 28, 28, 28,
    28, 33, 33, 33, 33, 33, 41, 41, 41, 41, 54, 54, 54, 71, 71, 91,
];

#[derive(Debug, Clone, Copy)]
struct Matrix {
    dc: u8,
    raster: [u8; 64],
}

impl Matrix {
    fn from_scan(side: usize, values: &[u8; 64], dc: u8) -> Self {
        let mut raster = [0; 64];
        let log2 = if side == 4 { 2 } else { 3 };
        let order = Scan::Diagonal.small_order(log2).expect("4x4 and 8x8 scans");
        for (&(x, y), &value) in order.iter().zip(values) {
            raster[usize::from(y) * side + usize::from(x)] = value;
        }
        Self { dc, raster }
    }
}

#[derive(Debug)]
pub struct ScalingLists([[Matrix; 6]; 4]);

impl Default for ScalingLists {
    fn default() -> Self {
        let flat = Matrix {
            dc: 16,
            raster: [16; 64],
        };
        let intra = Matrix::from_scan(8, &INTRA, 16);
        let inter = Matrix::from_scan(8, &INTER, 16);
        let row = [intra, intra, intra, inter, inter, inter];
        Self([[flat; 6], row, row, row])
    }
}

impl ScalingLists {
    pub(super) fn read(b: &mut BitReader<'_>) -> Result<Self> {
        let mut lists = Self::default();
        for (size, row) in lists.0.iter_mut().enumerate() {
            let step = if size == 3 { 3 } else { 1 };
            let side = if size == 0 { 4 } else { 8 };
            for id in (0..6).step_by(step) {
                if !b.flag()? {
                    let back =
                        bounded_ue(b, (id / step) as u32, "scaling_list_pred_matrix_id_delta")?
                            as usize;
                    row[id] = row[id - back * step];
                } else {
                    let dc = if size > 1 {
                        (8 + bounded_se(b, -7, 247, "scaling_list_dc_coef_minus8")?) as u8
                    } else {
                        8
                    };
                    let mut next = dc;
                    let mut values = [0; 64];
                    for value in &mut values[..side * side] {
                        let d = bounded_se(b, -128, 127, "scaling_list_delta_coef")?;
                        next = next.wrapping_add(d as u8);
                        *value = next;
                    }
                    row[id] = Matrix::from_scan(side, &values, dc);
                }
            }
        }
        Ok(lists)
    }

    /// ScalingFactor for a 4, 8, 16 or 32 sample transform. Chroma 32x32
    /// uses the corresponding 16x16 list. Larger lists are expanded on demand.
    pub fn factor(&self, side: usize, id: usize, x: usize, y: usize) -> Option<u8> {
        if x >= side || y >= side {
            return None;
        }
        let (raster, dc) = self.matrix(side, id)?;
        if side >= 16 && (x, y) == (0, 0) {
            return Some(dc);
        }
        let width = side.min(8);
        let scale = side / width;
        Some(raster[(y / scale) * width + x / scale])
    }

    #[inline]
    pub(crate) fn is_flat_4x4(&self, id: usize) -> bool {
        self.0[0]
            .get(id)
            .is_some_and(|m| m.raster[..16] == [16; 16])
    }

    pub(crate) fn matrix(&self, side: usize, id: usize) -> Option<(&[u8; 64], u8)> {
        let size = match side {
            4 => 0,
            8 => 1,
            16 => 2,
            32 if id == 0 || id == 3 => 3,
            32 => 2,
            _ => return None,
        };
        let m = self.0[size].get(id)?;
        Some((&m.raster, m.dc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_sixteen_selected_4x4_weights_must_be_flat() {
        let mut lists = ScalingLists::default();
        for id in 0..6 {
            lists.0[0][id].raster[16..].fill(0);
            assert!(lists.is_flat_4x4(id));
            for i in 0..16 {
                lists.0[0][id].raster[i] = 17;
                assert!(!lists.is_flat_4x4(id));
                lists.0[0][id].raster[i] = 16;
            }
        }
    }

    #[test]
    fn luma_and_chroma_choose_the_correct_32x32_matrix_and_dc() {
        let mut lists = ScalingLists::default();
        for size in [2, 3] {
            for (id, matrix) in lists.0[size].iter_mut().enumerate() {
                let tag = (size * 10 + id) as u8;
                *matrix = Matrix {
                    dc: 160 + tag,
                    raster: std::array::from_fn(|i| tag + i as u8),
                };
            }
        }
        // Luma uses the two 32x32 lists (0 and 3). Each 4:4:4 chroma
        // component reuses its own 16x16 list expanded to a 32x32 grid.
        for (id, tag) in [30, 21, 22, 33, 24, 25].into_iter().enumerate() {
            assert_eq!(lists.factor(32, id, 0, 0), Some(160 + tag));
            assert_eq!(lists.factor(32, id, 1, 0), Some(tag));
            assert_eq!(lists.factor(32, id, 3, 3), Some(tag));
            assert_eq!(lists.factor(32, id, 4, 0), Some(tag + 1));
            assert_eq!(lists.factor(32, id, 0, 4), Some(tag + 8));
            assert_eq!(lists.factor(32, id, 31, 31), Some(tag + 63));
        }
    }
}
