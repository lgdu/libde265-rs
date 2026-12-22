// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com>.
// 2026-12-15: Rust port of coding/transform trees in slice.cc and QP derivation in transform.cc.

use super::{predict, residual::Coding, transform, Block, Reader};
use crate::{
    bitstream::BitReader,
    cabac::index::*,
    params::{Chroma, Pcm, SliceType},
    Error, Result,
};

struct TransformModes {
    inter: bool,
    chroma: [u8; 4],
    derived: [bool; 4],
    split: bool,
    max_depth: u8,
}

impl Reader<'_> {
    pub(super) fn coding_tree(&mut self, b: Block, depth: u8) -> Result<()> {
        let pps = &self.slice.pps;
        let sps = &pps.sps;
        let (x, y) = (b.x, b.y);
        let tile = self.picture.planes[0].tile;
        let (w, h) = (self.picture.planes[0].width, self.picture.planes[0].height);
        let contained = x + b.side() <= w && y + b.side() <= h;
        let split = if b.log2 == sps.log2_min_cb {
            false
        } else if !contained {
            true
        } else {
            let left =
                x > 0 && tile.contains(x - 1, y) && self.picture.map.cell(x - 1, y).depth() > depth;
            let above =
                y > 0 && tile.contains(x, y - 1) && self.picture.map.cell(x, y - 1).depth() > depth;
            self.bins
                .bit(SPLIT_CU_FLAG + usize::from(left) + usize::from(above))?
        };
        if self.slice.fields.cu_chroma_offset_enabled && depth <= pps.range.chroma_qp_depth {
            self.chroma_pending = true;
            self.chroma_offset = [0; 2];
        }
        if let Some(diff) = pps.cu_qp_delta_depth {
            if depth == diff || (!split && depth < diff) {
                // Only neighbours within this CTB participate in QP prediction.
                let side = 1usize << sps.log2_ctb;
                let a = if x % side != 0 {
                    i32::from(self.picture.map.cell(x - 1, y).qp)
                } else {
                    self.qp
                };
                let c = if y % side != 0 {
                    i32::from(self.picture.map.cell(x, y - 1).qp)
                } else {
                    self.qp
                };
                self.qp = (a + c + 1) >> 1;
                self.delta_pending = true;
            }
        }
        if split {
            for i in 0..4 {
                let child = b.child(i);
                if child.x < w && child.y < h {
                    self.coding_tree(child, depth + 1)?;
                }
            }
        } else {
            self.bypass = pps.transquant_bypass && self.bins.bit(CU_TRANSQUANT_BYPASS_FLAG)?;
            let intra_slice = self.slice.fields.kind == SliceType::I;
            let skip = if !intra_slice {
                let a = x > 0
                    && tile.contains(x - 1, y)
                    && self.picture.map.cell(x - 1, y).has(super::Cell::SKIP);
                let c = y > 0
                    && tile.contains(x, y - 1)
                    && self.picture.map.cell(x, y - 1).has(super::Cell::SKIP);
                self.bins
                    .bit(CU_SKIP_FLAG + usize::from(a) + usize::from(c))?
            } else {
                false
            };
            let inter = skip || (!intra_slice && !self.bins.bit(PRED_MODE_FLAG)?);
            let predicted_qp = self.qp;
            let skip_filters = if inter {
                let (coded, partitioned) = self.inter_unit(b, depth, skip)?;
                if coded {
                    let modes = TransformModes {
                        inter: true,
                        chroma: [1; 4],
                        derived: [false; 4],
                        split: partitioned && sps.max_depth_inter == 0,
                        max_depth: sps.max_depth_inter,
                    };
                    self.transform_tree(b, &modes, 0, 0, [1, 1])?;
                } else if !skip {
                    // set_inter already marked the edges on skipped CUs.
                    // Even a CU with no residual has a transform edge. Its
                    // neighbour can carry a nonzero coefficient and set bS=1.
                    self.picture.map.mark_transform(b);
                }
                if !pps.constrained_intra {
                    for (i, plane) in self
                        .picture
                        .planes
                        .iter_mut()
                        .take(sps.chroma.components())
                        .enumerate()
                    {
                        let (sx, sy) = sps.chroma.subsampling(i);
                        let width = b.side() >> (sx + 1);
                        let x = b.x >> (sx + 1);
                        let y = b.y >> (sy + 1);
                        plane.mark_rect(x, y, width, b.side() >> (sy + 1));
                    }
                }
                self.bypass
            } else {
                // An I slice cannot queue a skipped copy. In P/B slices the
                // preceding CU can still supply this block's predictors.
                if !intra_slice {
                    self.flush_copies()?;
                }
                let split_part = b.log2 == sps.log2_min_cb && !self.bins.bit(PART_MODE)?;
                let pcm = sps
                    .pcm
                    .as_ref()
                    .filter(|p| !split_part && (p.log2_min..=p.log2_max).contains(&b.log2));
                match pcm {
                    Some(p) if self.bins.decoder.decode_term_bit()? => {
                        self.read_pcm(b, p, depth)?;
                        p.disable_filter || self.bypass
                    }
                    _ => {
                        let modes = self.intra_modes(b, split_part, depth)?;
                        self.transform_tree(b, &modes, 0, 0, [1, 1])?;
                        self.bypass
                    }
                }
            };
            // Prediction installed the CU depth and predicted QP. A delta
            // can appear in a later TU and applies to the entire CU.
            if self.qp == predicted_qp && !skip_filters {
                return Ok(());
            }
            for j in (y..y + b.side()).step_by(4) {
                let start = self.picture.map.cell_index(x, j);
                for cell in &mut self.picture.map.cells[start..start + b.side() / 4] {
                    cell.qp = self.qp as i8;
                    if skip_filters {
                        cell.flags |= super::Cell::PROTECTED;
                    }
                }
            }
        }
        Ok(())
    }

    fn read_pcm(&mut self, b: Block, pcm: &Pcm, cu_depth: u8) -> Result<()> {
        let n = b.side() * b.side();
        let format = self.slice.pps.sps.chroma;
        let (sx, sy) = format.subsampling(1);
        let bytes = (n * usize::from(pcm.luma_depth)
            + (format.components() - 1) * n / sx / sy * usize::from(pcm.chroma_depth))
            / 8;
        let mut bits = BitReader::new(self.bins.decoder.pcm_data(bytes)?);
        for (c, plane) in self
            .picture
            .planes
            .iter_mut()
            .take(format.components())
            .enumerate()
        {
            let (sx, sy) = format.subsampling(c);
            let depth = if c == 0 {
                pcm.luma_depth
            } else {
                pcm.chroma_depth
            };
            let shift = plane
                .samples
                .depth
                .checked_sub(depth)
                .ok_or(Error::InvalidParameter("PCM depth"))?;
            for y in b.y / sy..(b.y + b.side()) / sy {
                let start = y * plane.stride + b.x / sx;
                for i in start..start + b.side() / sx {
                    plane
                        .samples
                        .set(i, (bits.get_bits(depth)? << shift) as i32);
                }
            }
            plane.mark_rect(
                b.x / sx / 4,
                b.y / sy / 4,
                b.side() / sx / 4,
                b.side() / sy / 4,
            );
        }
        // PCM neighbours contribute the DC candidate to mode prediction.
        self.picture.map.set_intra(b, 1, cu_depth, self.qp as i8);
        self.picture.map.mark_transform(b);
        Ok(())
    }

    fn intra_modes(&mut self, b: Block, split: bool, depth: u8) -> Result<TransformModes> {
        let sps = &self.slice.pps.sps;
        let mut flags = [false; 4];
        let flags = &mut flags[..if split { 4 } else { 1 }];
        for flag in flags.iter_mut() {
            *flag = self.bins.bit(PREV_INTRA_LUMA_PRED_FLAG)?;
        }
        for (i, &use_mpm) in flags.iter().enumerate() {
            let part = if split { b.child(i) } else { b };
            let (x, y) = (part.x, part.y);
            let left = if x == 0 || !self.picture.planes[0].tile.contains(x - 1, y) {
                1
            } else {
                self.picture.map.cell(x - 1, y).mode()
            };
            let above = if y % (1 << sps.log2_ctb) == 0 {
                1
            } else {
                self.picture.map.cell(x, y - 1).mode()
            };
            let index = if use_mpm {
                self.bins.decoder.decode_tu_bypass(2)?
            } else {
                self.bins.decoder.decode_fl_bypass(5)?
            };
            let mode = predict::luma_mode(left, above, use_mpm, index as u8);
            self.picture.map.set_intra(part, mode, depth, self.qp as i8);
        }
        // Table 8-3 adjusts angular directions for rectangular 4:2:2 sampling.
        const MODE_422: [u8; 35] = [
            0, 1, 2, 2, 2, 2, 3, 5, 7, 8, 10, 12, 13, 15, 17, 18, 19, 20, 21, 22, 23, 23, 24, 24,
            25, 25, 26, 27, 27, 28, 28, 29, 29, 30, 31,
        ];
        let mut chroma = [1; 4];
        let mut derived = [false; 4];
        if sps.has_chroma() {
            let per_part = split && sps.chroma == Chroma::Yuv444;
            for (i, dst) in chroma
                .iter_mut()
                .take(if per_part { 4 } else { 1 })
                .enumerate()
            {
                let part = if per_part { b.child(i) } else { b };
                let luma = self.picture.map.cell(part.x, part.y).mode();
                let mode = if self.bins.bit(INTRA_CHROMA_PRED_MODE)? {
                    let mode = [0, 26, 10, 1][self.bins.decoder.decode_fl_bypass(2)? as usize];
                    if mode == luma {
                        34
                    } else {
                        mode
                    }
                } else {
                    derived[i] = true;
                    luma
                };
                *dst = if sps.chroma == Chroma::Yuv422 {
                    MODE_422[mode as usize]
                } else {
                    mode
                };
            }
        }
        Ok(TransformModes {
            inter: false,
            chroma,
            derived,
            split,
            max_depth: sps.max_depth_intra + u8::from(split),
        })
    }

    fn transform_tree(
        &mut self,
        b: Block,
        modes: &TransformModes,
        depth: u8,
        part: usize,
        mut chroma: [u8; 2],
    ) -> Result<()> {
        let sps = &self.slice.pps.sps;
        let force = b.log2 > sps.log2_max_tb || (depth == 0 && modes.split);
        let split = force
            || (b.log2 > sps.log2_min_tb
                && depth < modes.max_depth
                && self
                    .bins
                    .bit(SPLIT_TRANSFORM_FLAG + usize::from(5 - b.log2))?);
        if !sps.has_chroma() {
            chroma = [0, 0];
        } else if b.log2 > 2 || sps.chroma == Chroma::Yuv444 {
            // The top and bottom 4:2:2 blocks have separate CBFs. A split
            // 8x8 luma node carries both flags for its last 4x4 child.
            let idx = CBF_CHROMA + usize::from(depth);
            for coded in &mut chroma {
                if *coded != 0 {
                    *coded = u8::from(self.bins.bit(idx)?);
                    if sps.chroma == Chroma::Yuv422 && (!split || b.log2 == 3) {
                        *coded |= u8::from(self.bins.bit(idx)?) << 1;
                    }
                }
            }
        }
        if split {
            for i in 0..4 {
                self.transform_tree(b.child(i), modes, depth + 1, i, chroma)?;
            }
            return Ok(());
        }
        self.picture.map.mark_transform(b);
        let luma = (modes.inter && depth == 0 && chroma == [0, 0])
            || self.bins.bit(CBF_LUMA + usize::from(depth == 0))?;
        if modes.inter && luma {
            for y in (b.y..b.y + b.side()).step_by(4) {
                let start = y / 4 * self.picture.map.stride + b.x / 4;
                for cell in &mut self.picture.map.cells[start..start + b.side() / 4] {
                    cell.flags |= super::Cell::NONZERO;
                }
            }
        }
        if self.delta_pending && (luma || chroma != [0, 0]) {
            self.qp_delta()?;
        }
        if self.chroma_pending && chroma != [0, 0] && !self.bypass {
            self.chroma_pending = false;
            let list = &self.slice.pps.range.chroma_qp_list;
            if self.bins.bit(CU_CHROMA_QP_OFFSET_FLAG)? {
                let mut idx = 0;
                while idx + 1 < list.len() && self.bins.bit(CU_CHROMA_QP_OFFSET_IDX)? {
                    idx += 1;
                }
                self.chroma_offset = *list
                    .get(idx)
                    .ok_or(Error::InvalidParameter("chroma QP list"))?;
            }
        }
        let mode = self.picture.map.cell(b.x, b.y).mode();
        self.decode_block(b, 0, mode, luma, modes.inter, 0)?;
        if sps.has_chroma() && (sps.chroma == Chroma::Yuv444 || b.log2 > 2 || part == 3) {
            let idx = if modes.split && !modes.inter && sps.chroma == Chroma::Yuv444 {
                ((b.x >> (sps.log2_min_cb - 1)) & 1) + 2 * ((b.y >> (sps.log2_min_cb - 1)) & 1)
            } else {
                0
            };
            for (i, coded) in chroma.into_iter().enumerate() {
                let mut tb = b.chroma(sps.chroma);
                let mut scale = 0;
                if self.slice.pps.range.cross_component
                    && luma
                    && (modes.inter || modes.derived[idx])
                {
                    let mut log = 0;
                    while log < 4 && self.bins.bit(LOG2_RES_SCALE_ABS_PLUS1 + 4 * i + log)? {
                        log += 1;
                    }
                    if log != 0 {
                        scale = 1 << (log - 1);
                        if self.bins.bit(RES_SCALE_SIGN_FLAG + i)? {
                            scale = -scale;
                        }
                    }
                }
                self.decode_block(
                    tb,
                    i + 1,
                    modes.chroma[idx],
                    coded & 1 != 0,
                    modes.inter,
                    scale,
                )?;
                if sps.chroma == Chroma::Yuv422 {
                    tb.y += tb.side();
                    self.decode_block(
                        tb,
                        i + 1,
                        modes.chroma[idx],
                        coded & 2 != 0,
                        modes.inter,
                        0,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn qp_delta(&mut self) -> Result<()> {
        self.delta_pending = false;
        if !self.bins.bit(CU_QP_DELTA_ABS)? {
            return Ok(());
        }
        let offset = 6 * i32::from(self.slice.pps.sps.luma_depth - 8);
        let half = (52 + offset) / 2;
        let mut delta = 1 + self
            .bins
            .decoder
            .decode_tu(4, self.bins.models.get_mut(CU_QP_DELTA_ABS + 1)?)?;
        if delta == 5 {
            let extra = self.bins.decoder.decode_egk_bypass(0)?;
            if extra > (half - 5) as u32 {
                return Err(Error::InvalidParameter("cu_qp_delta_abs"));
            }
            delta += extra;
        }
        let delta = if self.bins.decoder.decode_bypass()? {
            -(delta as i32)
        } else {
            delta as i32
        };
        if !(-half..half).contains(&delta) {
            return Err(Error::InvalidParameter("cu_qp_delta"));
        }
        self.qp = (self.qp + delta + offset).rem_euclid(52 + offset) - offset;
        Ok(())
    }

    fn decode_block(
        &mut self,
        b: Block,
        c: usize,
        mode: u8,
        coded: bool,
        inter: bool,
        scale: i32,
    ) -> Result<()> {
        let pps = &self.slice.pps;
        let range = &pps.sps.range;
        let depth = self.picture.planes[c].samples.depth;
        let predict_intra = |plane, samples| {
            predict::reconstruct(
                plane,
                b,
                mode,
                c == 0 && !(range.implicit_rdpcm && self.bypass && matches!(mode, 10 | 26)),
                (!pps.sps.range.intra_smoothing_disabled
                    && (c == 0 || pps.sps.chroma == Chroma::Yuv444))
                    .then_some(c == 0 && pps.sps.strong_intra_smoothing),
                samples,
                self.picture.map.kernels,
            );
        };
        // Uncoded chroma can still receive a scaled luma residual. With
        // no coded luma the syntax cannot signal a nonzero chroma scale.
        if !coded && scale == 0 {
            if !inter {
                predict_intra(&mut self.picture.planes[c], None);
            }
            return Ok(());
        }
        let samples = &mut self.block[..b.side() * b.side()];
        if coded {
            let skip = pps.transform_skip
                && !self.bypass
                && b.log2 <= pps.range.log2_max_transform_skip
                && self.bins.bit(TRANSFORM_SKIP_FLAG + usize::from(c != 0))?;
            let untransformed = skip || self.bypass;
            let dpcm_step = if !untransformed {
                0
            } else if inter {
                if range.explicit_rdpcm && self.bins.bit(RDPCM_FLAG + usize::from(c != 0))? {
                    if self.bins.bit(RDPCM_DIR + usize::from(c != 0))? {
                        b.side()
                    } else {
                        1
                    }
                } else {
                    0
                }
            } else if range.implicit_rdpcm {
                match mode {
                    10 => 1,
                    26 => b.side(),
                    _ => 0,
                }
            } else {
                0
            };
            let dc_only = self.bins.residual(
                samples,
                b.log2,
                mode,
                Coding {
                    chroma: c != 0,
                    full_size: c == 0 || pps.sps.chroma == Chroma::Yuv444,
                    sign_hiding: pps.sign_data_hiding && !self.bypass && dpcm_step == 0,
                    skip_context: range.transform_skip_context && untransformed,
                    align_bypass: range.cabac_bypass_alignment,
                    extended: range.extended_precision,
                    rice_index: range
                        .persistent_rice
                        .then_some(2 * usize::from(c == 0) + usize::from(untransformed)),
                    range: transform::dynamic_range(depth, range.extended_precision),
                },
            )?;
            if !self.bypass {
                let qp = if c == 0 {
                    self.qp
                } else {
                    let qpi = self.qp
                        + i32::from(self.chroma_offset[c - 1])
                        + i32::from(pps.chroma_offsets[c - 1])
                        + i32::from(self.slice.fields.chroma_offsets[c - 1]);
                    transform::chroma_qp(pps.sps.chroma, qpi)
                };
                // No later step may need the residual when the second
                // inverse pass writes directly into the prediction.
                let prediction = if inter
                    && depth == 8
                    && !skip
                    && scale == 0
                    && !pps.range.cross_component
                    && b.side() >= 8
                {
                    let plane = &mut self.picture.planes[c];
                    let start = b.y * plane.stride + b.x;
                    Some((&mut plane.samples.bytes[start..], plane.stride))
                } else {
                    None
                };
                if transform::inverse(
                    samples,
                    b.log2,
                    c + 3 * usize::from(inter),
                    qp,
                    depth,
                    pps.scaling.as_deref(),
                    transform::Options {
                        prediction,
                        kernels: self.picture.map.kernels,
                        dc_only,
                        skip,
                        extended: range.extended_precision,
                    },
                ) {
                    return Ok(());
                }
            } else if dc_only {
                // Bypass consumes spatial samples, including the implicit
                // zeros, before any rotation or residual DPCM.
                samples[1..].fill(0);
            }
            if untransformed && !inter && range.transform_skip_rotation && b.log2 == 2 {
                samples.reverse();
            }
            if dpcm_step != 0 {
                for i in dpcm_step..samples.len() {
                    if dpcm_step > 1 || i % b.side() != 0 {
                        samples[i] = samples[i].saturating_add(samples[i - dpcm_step]);
                    }
                }
            }
        } else {
            // Only the scaled luma contribution is present.
            samples.fill(0);
        }
        if c == 0 && pps.range.cross_component {
            self.luma_residual[..samples.len()].copy_from_slice(samples);
        } else if scale != 0 {
            for (delta, &y) in samples.iter_mut().zip(&self.luma_residual) {
                let adj = (((i64::from(y) << depth) >> pps.sps.luma_depth) * i64::from(scale)) >> 3;
                *delta = (i64::from(*delta) + adj).clamp(-(1 << 28), 1 << 28) as i32;
            }
        }
        if inter {
            let plane = &mut self.picture.planes[c];
            if depth == 8 {
                let start = b.y * plane.stride + b.x;
                for (pixels, deltas) in plane.samples.bytes[start..]
                    .chunks_mut(plane.stride)
                    .zip(samples.chunks_exact(b.side()))
                {
                    for (v, &delta) in pixels[..b.side()].iter_mut().zip(deltas) {
                        *v = i32::from(*v).wrapping_add(delta).clamp(0, 255) as u8;
                    }
                }
                return Ok(());
            }
            for (dy, row) in samples.chunks_exact(b.side()).enumerate() {
                let start = (b.y + dy) * plane.stride + b.x;
                for (x, &delta) in row.iter().enumerate() {
                    let i = start + x;
                    plane.samples.set(i, plane.samples.get(i) + delta);
                }
            }
            return Ok(());
        }
        predict_intra(&mut self.picture.planes[c], Some(samples));
        Ok(())
    }
}

#[cfg(test)]
fn with_cross_component_reader(check: impl FnOnce(&mut Reader<'_>)) {
    use super::{compensation::Scratch, Picture, PixelFormat};
    use crate::{
        nal::{InputTag, NalParser},
        params::{Metadata, ParameterSets},
    };
    use std::sync::Arc;

    let mut parser = NalParser::default();
    parser
        .push_data(
            include_bytes!("../../tests/data/main10.h265"),
            InputTag::default(),
        )
        .unwrap();
    parser.flush().unwrap();
    let mut sets = ParameterSets::default();
    let (unit, mut slice) = loop {
        let unit = parser.pop().unwrap();
        if let Metadata::Slice(s) = sets.inspect(&unit).unwrap() {
            break (unit, s);
        }
    };
    drop(sets);
    let pps = Arc::get_mut(&mut slice.pps).unwrap();
    pps.range.cross_component = true;
    let sps = Arc::get_mut(&mut pps.sps).unwrap();
    sps.chroma = Chroma::Yuv444;
    sps.range.implicit_rdpcm = true;
    sps.range.transform_skip_rotation = true;
    let picture = Picture::new(8, 8, 1, PixelFormat::from_sps(&pps.sps)).unwrap();
    let refs = Default::default();
    let mut reader = Reader::new(
        &slice,
        slice.substream(&unit, 0).unwrap(),
        picture,
        &refs,
        (0, 0),
        Scratch::new().unwrap(),
    )
    .unwrap();
    check(&mut reader);
}

#[test]
fn uncoded_chroma_still_adds_scaled_luma() {
    with_cross_component_reader(|reader| {
        let block = Block {
            x: 0,
            y: 0,
            log2: 3,
        };
        // No neighbours, so both predictors start at the 10-bit midpoint.
        reader.luma_residual[..64].fill(14);
        reader.block.fill(123);
        for (c, scale, expected) in [(1, -4, 505), (2, 0, 512)] {
            reader
                .decode_block(block, c, 1, false, false, scale)
                .unwrap();
            let plane = &reader.picture.planes[c];
            for y in 0..plane.height {
                let start = y * plane.stride;
                assert!((0..plane.width).all(|x| plane.samples.get(start + x) == expected));
                assert!((plane.width..plane.stride).all(|x| plane.samples.get(start + x) == 0));
            }
            assert!(plane.ready.iter().all(|&ready| ready));
        }
    });
}

#[test]
fn bypass_dc_clears_old_levels_before_rotation_and_rdpcm() {
    use crate::cabac::{Context, Decoder};
    with_cross_component_reader(|reader| {
        reader.bypass = true;
        for (log2, mode) in [(2, 10), (3, 10), (3, 26)] {
            // Force one positive unit at the origin. Cross-component
            // prediction saves the residual before adding intra samples.
            reader.bins.decoder = Decoder::new(&[0; 16]).unwrap();
            for idx in 0..COUNT {
                *reader.bins.models.get_mut(idx).unwrap() = Context::new(153, 22);
            }
            reader.block.fill(-99);
            let b = Block { x: 0, y: 0, log2 };
            reader.decode_block(b, 0, mode, true, false, 0).unwrap();
            let n = b.side();
            for (i, &value) in reader.luma_residual[..n * n].iter().enumerate() {
                let one = if n == 4 {
                    i == n * n - 1 // rotated before applying horizontal RDPCM
                } else if mode == 10 {
                    i < n
                } else {
                    i % n == 0
                };
                assert_eq!(value, i32::from(one), "{n} {mode} {i}");
            }
        }
    });
}
