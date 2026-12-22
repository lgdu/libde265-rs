// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com>.
// 2026-12-15: Rust port of the start of read_coding_tree_unit in slice.cc.
//! Syntax through the first coding-block size at the origin of a picture.

use crate::{
    cabac::{index, Contexts, Decoder, Registers},
    nal::NalUnit,
    params::SlicePrefix,
    Error, Result,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SaoMode {
    #[default]
    Off,
    Band(u8),
    Edge(u8),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sao {
    pub mode: SaoMode,
    pub offsets: [i16; 4],
}

#[derive(Debug, PartialEq, Eq)]
pub struct FirstCtuPrefix {
    pub sao: [Sao; 3],
    pub first_cb_size: u8,
    pub registers: Registers,
}

impl FirstCtuPrefix {
    /// Read the SAO parameters and the top-left branch of the coding
    /// quadtree. Stop before the first coding unit's prediction syntax.
    pub fn read(unit: &NalUnit, slice: &SlicePrefix) -> Result<Self> {
        if !slice.first {
            return Err(Error::InvalidParameter("expected first slice"));
        }
        let f = &slice.fields;
        let sps = &slice.pps.sps;
        let mut d = Decoder::new(slice.substream(unit, 0).ok_or(Error::Truncated)?)?;
        let mut models = Contexts::new(f.init_type, f.qp)?;
        let sao = read_sao(&mut d, &mut models, slice)?;
        let mut side = 1u8 << sps.log2_ctb;
        // No left or upper neighbours at the origin, even after a split.
        while side > 1 << sps.log2_min_cb {
            let contained = u32::from(side) <= sps.coded_width.min(sps.coded_height);
            if contained && !d.decode_bit(models.get_mut(index::SPLIT_CU_FLAG)?)? {
                break;
            }
            side /= 2;
        }
        Ok(Self {
            sao,
            first_cb_size: side,
            registers: d.registers(),
        })
    }
}

/// Read non-merged parameters. The first CTU cannot merge with a neighbour.
pub(crate) fn read_sao(
    d: &mut Decoder<'_>,
    models: &mut Contexts,
    slice: &SlicePrefix,
) -> Result<[Sao; 3]> {
    let mut components = [Sao::default(); 3];
    let sps = &slice.pps.sps;
    let mut kind = 0;
    let mut class = 0;
    for (i, plane) in components.iter_mut().enumerate() {
        let channel = usize::from(i != 0);
        if !slice.fields.sao[channel] {
            continue;
        }
        // Cb and Cr share type and edge class, but each has its own band position.
        if i < 2 {
            kind = if d.decode_bit(models.get_mut(index::SAO_TYPE_IDX)?)? {
                1 + u8::from(d.decode_bypass()?)
            } else {
                0
            };
        }
        if kind == 0 {
            continue;
        }
        let depth = if i == 0 {
            sps.luma_depth
        } else {
            sps.chroma_depth
        };
        let max = (1 << (depth.min(10) - 5)) - 1;
        for v in &mut plane.offsets {
            *v = d.decode_tu_bypass(max)? as i16;
        }
        plane.mode = if kind == 1 {
            for v in &mut plane.offsets {
                if *v != 0 && d.decode_bypass()? {
                    *v = -*v;
                }
            }
            SaoMode::Band(d.decode_fl_bypass(5)? as u8)
        } else {
            plane.offsets[2] *= -1;
            plane.offsets[3] *= -1;
            if i < 2 {
                class = d.decode_fl_bypass(2)? as u8;
            }
            SaoMode::Edge(class)
        };
        for v in &mut plane.offsets {
            *v <<= slice.pps.range.log2_sao_scale[channel];
        }
    }
    Ok(components)
}
