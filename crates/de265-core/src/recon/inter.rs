// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com>.
// 2026-12-15: Rust port of slice.cc inter coding and prediction units.

use super::{
    motion::{Motion, Partition, Prediction, Vector},
    Block, Cell, Entropy, PictureMap, Reader,
};
use crate::{
    cabac::index::*,
    params::{Inter, SliceType},
    Error, Result,
};

impl Entropy<'_> {
    fn reference_index(&mut self, n: u8) -> Result<usize> {
        if n <= 1 || !self.bit(REF_IDX_LX)? {
            return Ok(0);
        }
        if n == 2 || !self.bit(REF_IDX_LX + 1)? {
            return Ok(1);
        }
        Ok(2 + self.decoder.decode_tu_bypass(u32::from(n - 3))? as usize)
    }

    fn mvd(&mut self) -> Result<Vector> {
        let mut v = [0; 2];
        for e in &mut v {
            *e = i16::from(self.bit(ABS_MVD_GREATER01_FLAG)?);
        }
        for e in &mut v {
            if *e != 0 && self.bit(ABS_MVD_GREATER01_FLAG + 1)? {
                *e = 2;
            }
        }
        for e in &mut v {
            if *e == 0 {
                continue;
            }
            let abs = if *e == 1 {
                1
            } else {
                2 + self.decoder.decode_egk_bypass(1)?.min(32766) as i32
            };
            *e = if self.decoder.decode_bypass()? {
                (-abs) as i16
            } else {
                abs.min(32767) as i16
            };
        }
        Ok(v)
    }
}

impl Reader<'_> {
    fn partitions(&mut self, b: Block, skip: bool) -> Result<([Partition; 4], usize)> {
        let sps = &self.slice.pps.sps;
        let n = b.side();
        let p = Partition::from(b);
        let mut parts = [p; 4];
        if skip || self.bins.bit(PART_MODE)? {
            return Ok((parts, 1));
        }
        let horizontal = self.bins.bit(PART_MODE + 1)?;
        let mut first = n / 2;
        if b.log2 == sps.log2_min_cb {
            if !horizontal && n != 8 && !self.bins.bit(PART_MODE + 2)? {
                return Ok(([0, 1, 2, 3].map(|i| b.child(i).into()), 4));
            }
        } else if sps.amp && !self.bins.bit(PART_MODE + 3)? {
            first = if self.bins.decoder.decode_bypass()? {
                3 * n / 4
            } else {
                n / 4
            };
        }
        if horizontal {
            parts[0].h = first;
            parts[1].y += first;
            parts[1].h -= first;
        } else {
            parts[0].w = first;
            parts[1].x += first;
            parts[1].w -= first;
        }
        Ok((parts, 2))
    }

    fn explicit_motion(&mut self, p: Partition, depth: u8, inter: &Inter) -> Result<Motion> {
        let flags = if self.slice.fields.kind == SliceType::P {
            [true, false]
        } else if p.w + p.h != 12 && self.bins.bit(INTER_PRED_IDC + usize::from(depth))? {
            [true, true]
        } else {
            let l1 = self.bins.bit(INTER_PRED_IDC + 4)?;
            [!l1, l1]
        };
        let mut m = Motion::default();
        for l in 0..2 {
            if !flags[l] {
                continue;
            }
            let index = self.bins.reference_index(inter.active[l])?;
            let delta = if l == 1 && flags[0] && inter.mvd_l1_zero {
                [0, 0]
            } else {
                self.bins.mvd()?
            };
            let choice = usize::from(self.bins.bit(MVP_LX_FLAG)?);
            let pred = self.predictor(p, l, index, choice);
            let mv = std::array::from_fn(|i| pred[i].wrapping_add(delta[i]));
            m.0[l] = Some(Prediction::new(index, mv));
        }
        Ok(m)
    }

    /// Return whether residuals are present and whether the CU has multiple PUs.
    pub(super) fn inter_unit(&mut self, b: Block, depth: u8, skip: bool) -> Result<(bool, bool)> {
        let inter = self
            .slice
            .fields
            .inter
            .as_ref()
            .ok_or(Error::InvalidParameter("missing inter parameters"))?;
        let (parts, count) = self.partitions(b, skip)?;
        let mut merge = false;
        for (number, &p) in parts[..count].iter().enumerate() {
            merge = skip || self.bins.bit(MERGE_FLAG)?;
            let motion = if merge {
                let max = inter.max_merge_candidates;
                let idx = if max > 1 && self.bins.bit(MERGE_IDX)? {
                    1 + self.bins.decoder.decode_tu_bypass(u32::from(max - 2))? as usize
                } else {
                    0
                };
                self.merge(b, p, number, idx)
            } else {
                self.explicit_motion(p, depth, inter)?
            };
            self.compensate(p, motion, skip)?;
            self.picture
                .map
                .set_inter(p, motion, depth, self.qp as i8, skip);
        }
        let coded = !skip && ((count == 1 && merge) || self.bins.bit(RQT_ROOT_CBF)?);
        Ok((coded, count != 1))
    }
}

impl PictureMap {
    fn set_inter(&mut self, p: Partition, motion: Motion, depth: u8, qp: i8, skip: bool) {
        // A skipped CU has one PU and no transform subdivision. Its
        // deblocking edges coincide with the PU edges.
        let (flags, top, left) = if skip {
            (
                Cell::INTER | Cell::SKIP,
                Cell::PU_TOP | Cell::TOP,
                Cell::PU_LEFT | Cell::LEFT,
            )
        } else {
            (Cell::INTER, Cell::PU_TOP, Cell::PU_LEFT)
        };
        let mut cell = Cell::new(1, depth, qp, flags | top);
        let mut start = p.y / 4 * self.stride + p.x / 4;
        for _ in 0..p.h / 4 {
            let end = start + p.w / 4;
            self.motions[start..end].fill(motion);
            let row = &mut self.cells[start..end];
            row.fill(cell);
            row[0].flags |= left;
            cell.flags = flags;
            start += self.stride;
        }
    }
}

#[test]
fn prediction_writes_only_owned_cells_and_skip_edges() {
    use super::{Picture, PixelFormat};
    use crate::params::Chroma;
    let format = PixelFormat {
        chroma: Chroma::Yuv420,
        luma_depth: 10,
        chroma_depth: 10,
    };
    let mut map = Picture::new(32, 32, 1, format).unwrap().map;
    let motion = Motion([Some(Prediction::new(1, [12, -7])), None]);
    map.motions.resize(map.cells.len(), Motion::default());
    for (w, h, skip) in [(4, 8, false), (16, 12, false), (8, 8, true), (16, 16, true)] {
        map.cells.fill(Cell::default());
        map.motions.fill(Motion::default());
        let p = Partition { x: 8, y: 8, w, h };
        map.set_inter(p, motion, 2, -4, skip);
        for (i, c) in map.cells.iter().enumerate() {
            let (x, y) = (i % map.stride * 4, i / map.stride * 4);
            if (8..8 + w).contains(&x) && (8..8 + h).contains(&y) {
                let mut expected = Cell::INTER;
                if skip {
                    expected |= Cell::SKIP;
                }
                if x == 8 {
                    expected |= Cell::PU_LEFT | if skip { Cell::LEFT } else { 0 };
                }
                if y == 8 {
                    expected |= Cell::PU_TOP | if skip { Cell::TOP } else { 0 };
                }
                assert_eq!((c.mode(), c.depth(), c.qp, c.flags), (1, 2, -4, expected));
                assert_eq!(map.motions[i], motion);
            } else {
                assert_eq!((c.mode(), c.depth(), c.qp, c.flags), (0, 0, 0, 0));
                assert_eq!(map.motions[i], Motion::default());
            }
        }
    }
}
