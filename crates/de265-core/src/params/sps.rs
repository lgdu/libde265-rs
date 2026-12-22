// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of the SPS and geometry calculations in sps.cc.

use super::{
    bounded_ue, profile::ordering, LongTermRef, Ordering, ProfileTierLevel, ScalingLists,
    ShortTermSet, Vui,
};
use crate::{bitstream::BitReader, Error, Result};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chroma {
    Mono,
    Yuv420,
    Yuv422,
    Yuv444,
}

impl Chroma {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mono => "mono",
            Self::Yuv420 => "4:2:0",
            Self::Yuv422 => "4:2:2",
            Self::Yuv444 => "4:4:4",
        }
    }

    /// Number of coded planes, including luma.
    pub fn components(self) -> usize {
        if self == Self::Mono {
            1
        } else {
            3
        }
    }

    /// Width and height of one sample in luma coordinates.
    pub fn subsampling(self, component: usize) -> (usize, usize) {
        if component == 0 {
            return (1, 1);
        }
        let (sx, sy) = self.window_units();
        (sx as usize, sy as usize)
    }

    fn window_units(self) -> (u32, u32) {
        match self {
            Self::Mono | Self::Yuv444 => (1, 1),
            Self::Yuv420 => (2, 2),
            Self::Yuv422 => (2, 1),
        }
    }
}

#[derive(Debug)]
pub struct Pcm {
    pub luma_depth: u8,
    pub chroma_depth: u8,
    pub log2_min: u8,
    pub log2_max: u8,
    pub disable_filter: bool,
}

#[derive(Debug, Default)]
pub struct SpsRange {
    pub transform_skip_rotation: bool,
    pub transform_skip_context: bool,
    pub implicit_rdpcm: bool,
    pub explicit_rdpcm: bool,
    pub extended_precision: bool,
    pub intra_smoothing_disabled: bool,
    pub high_precision_offsets: bool,
    pub persistent_rice: bool,
    pub cabac_bypass_alignment: bool,
}

#[derive(Debug)]
pub struct SpsPrefix {
    pub id: u8,
    pub vps_id: u8,
    pub max_sub_layers: u8,
    pub temporal_id_nesting: bool,
    pub profile: ProfileTierLevel,
    pub chroma: Chroma,
    pub separate_colour_plane: bool,
    pub coded_width: u32,
    pub coded_height: u32,
    /// Left, right, top and bottom in luma samples.
    pub crop: [u32; 4],
    pub width: u32,
    pub height: u32,
    pub luma_depth: u8,
    pub chroma_depth: u8,
    pub log2_max_poc_lsb: u8,
    pub log2_min_cb: u8,
    pub log2_ctb: u8,
    pub ordering: Vec<Ordering>,
    pub log2_min_tb: u8,
    pub log2_max_tb: u8,
    pub max_depth_inter: u8,
    pub max_depth_intra: u8,
    pub scaling: Option<Arc<ScalingLists>>,
    pub amp: bool,
    pub sao: bool,
    pub pcm: Option<Pcm>,
    pub short_term_sets: Vec<ShortTermSet>,
    pub long_term_refs: Option<Vec<LongTermRef>>,
    pub temporal_mvp: bool,
    pub strong_intra_smoothing: bool,
    pub vui: Option<Vui>,
    pub range: SpsRange,
    /// Present in sps_multilayer_extension().
    pub inter_view_mv_vert_constraint: Option<bool>,
    /// Nonzero when opaque sps_extension_data_flag bits may follow.
    pub extension_4bits: u8,
}

impl SpsPrefix {
    pub fn read(b: &mut BitReader<'_>) -> Result<Self> {
        let vps_id = b.get_bits(4)? as u8;
        let max_sub_layers = b.get_bits(3)? as u8 + 1;
        let temporal_id_nesting = b.flag()?;
        let profile = ProfileTierLevel::read(b, max_sub_layers)?;
        let id = bounded_ue(b, 15, "sps_id")? as u8;
        let chroma = match b.get_uvlc()? {
            0 => Chroma::Mono,
            1 => Chroma::Yuv420,
            2 => Chroma::Yuv422,
            3 => Chroma::Yuv444,
            _ => return Err(Error::InvalidParameter("chroma_format_idc")),
        };
        let separate_colour_plane = chroma == Chroma::Yuv444 && b.flag()?;
        let coded_width = bounded_ue(b, 65535, "pic_width_in_luma_samples")?;
        let coded_height = bounded_ue(b, 65535, "pic_height_in_luma_samples")?;
        let (wx, wy) = chroma.window_units();
        let mut crop = [0; 4];
        if b.flag()? {
            for (value, unit) in crop.iter_mut().zip([wx, wx, wy, wy]) {
                *value = bounded_ue(b, 65535, "conf_win_offset")? * unit;
            }
        }
        let width = coded_width
            .checked_sub(crop[0] + crop[1])
            .filter(|v| *v != 0)
            .ok_or(Error::InvalidParameter("visible_width"))?;
        let height = coded_height
            .checked_sub(crop[2] + crop[3])
            .filter(|v| *v != 0)
            .ok_or(Error::InvalidParameter("visible_height"))?;
        let luma_depth = 8 + bounded_ue(b, 8, "bit_depth_luma_minus8")? as u8;
        let chroma_depth = 8 + bounded_ue(b, 8, "bit_depth_chroma_minus8")? as u8;
        let log2_max_poc_lsb = 4 + bounded_ue(b, 12, "log2_max_pic_order_cnt_lsb_minus4")? as u8;

        let ordering = ordering(b, max_sub_layers)?;
        let log2_min_cb = 3 + bounded_ue(b, 3, "log2_min_luma_coding_block_size_minus3")? as u8;
        let log2_ctb = log2_min_cb
            + bounded_ue(
                b,
                u32::from(6 - log2_min_cb),
                "log2_diff_max_min_luma_coding_block_size",
            )? as u8;
        let log2_min_tb = 2 + bounded_ue(b, 3, "log2_min_transform_block_size_minus2")? as u8;
        let max_depth = log2_ctb
            .checked_sub(log2_min_tb)
            .ok_or(Error::InvalidParameter("log2_min_tb"))?;
        // Reject unusable geometry before a replacement SPS invalidates
        // the active PPS. Only coded dimensions require CB alignment.
        let min_cb = 1 << log2_min_cb;
        if coded_width % min_cb != 0 || coded_height % min_cb != 0 || log2_min_tb >= log2_min_cb {
            return Err(Error::InvalidParameter("coding block geometry"));
        }
        let log2_max_tb = log2_min_tb
            + bounded_ue(
                b,
                u32::from(log2_ctb.min(5) - log2_min_tb),
                "log2_diff_max_min_transform_block_size",
            )? as u8;
        let max_depth_inter =
            bounded_ue(b, max_depth.into(), "max_transform_hierarchy_depth_inter")? as u8;
        let max_depth_intra =
            bounded_ue(b, max_depth.into(), "max_transform_hierarchy_depth_intra")? as u8;
        let scaling = if b.flag()? {
            Some(Arc::new(if b.flag()? {
                ScalingLists::read(b)?
            } else {
                ScalingLists::default()
            }))
        } else {
            None
        };
        let amp = b.flag()?;
        let sao = b.flag()?;
        let pcm = if b.flag()? {
            let y = b.get_bits(4)? as u8 + 1;
            let c = b.get_bits(4)? as u8 + 1;
            if y > luma_depth || c > chroma_depth {
                return Err(Error::InvalidParameter("pcm_sample_bit_depth"));
            }
            let limit = log2_ctb.min(5);
            let log2_min = 3 + bounded_ue(
                b,
                u32::from(limit - 3),
                "log2_min_pcm_luma_coding_block_size_minus3",
            )? as u8;
            let log2_max = log2_min
                + bounded_ue(
                    b,
                    u32::from(limit - log2_min),
                    "log2_diff_max_min_pcm_luma_coding_block_size",
                )? as u8;
            Some(Pcm {
                luma_depth: y,
                chroma_depth: c,
                log2_min,
                log2_max,
                disable_filter: b.flag()?,
            })
        } else {
            None
        };
        let n = bounded_ue(b, 64, "num_short_term_ref_pic_sets")?;
        let mut short_term_sets = Vec::new();
        let capacity = ordering[usize::from(max_sub_layers - 1)].max_buffering;
        for _ in 0..n {
            let set = ShortTermSet::read(b, &short_term_sets, false, capacity)?;
            short_term_sets.push(set);
        }
        let long_term_refs = if b.flag()? {
            let n = bounded_ue(b, 32, "num_long_term_ref_pics_sps")?;
            Some(
                (0..n)
                    .map(|_| LongTermRef::read(b, log2_max_poc_lsb))
                    .collect::<Result<Vec<_>>>()?,
            )
        } else {
            None
        };
        let temporal_mvp = b.flag()?;
        let strong_intra_smoothing = b.flag()?;
        let vui = if b.flag()? {
            Some(Vui::read(b, max_sub_layers)?)
        } else {
            None
        };
        let extensions = super::Extensions::read(b)?;
        // 3D and screen content coding can change base-layer syntax.
        if extensions.other & 0x30 != 0 {
            return Err(Error::InvalidParameter("unsupported SPS extension"));
        }
        let range = if extensions.range {
            SpsRange {
                transform_skip_rotation: b.flag()?,
                transform_skip_context: b.flag()?,
                implicit_rdpcm: b.flag()?,
                explicit_rdpcm: b.flag()?,
                extended_precision: b.flag()?,
                intra_smoothing_disabled: b.flag()?,
                high_precision_offsets: b.flag()?,
                persistent_rice: b.flag()?,
                cabac_bypass_alignment: b.flag()?,
            }
        } else {
            SpsRange::default()
        };
        let inter_view_mv_vert_constraint = extensions.multilayer.then(|| b.flag()).transpose()?;
        if extensions.other != 0 {
            b.skip_extension_data()?;
        }
        b.check_rbsp_trailing_bits()?;
        Ok(Self {
            ordering,
            log2_min_tb,
            log2_max_tb,
            max_depth_inter,
            max_depth_intra,
            scaling,
            amp,
            sao,
            pcm,
            short_term_sets,
            long_term_refs,
            temporal_mvp,
            strong_intra_smoothing,
            vui,
            range,
            inter_view_mv_vert_constraint,
            extension_4bits: extensions.other,
            id,
            vps_id,
            max_sub_layers,
            temporal_id_nesting,
            profile,
            chroma,
            separate_colour_plane,
            coded_width,
            coded_height,
            crop,
            width,
            height,
            luma_depth,
            chroma_depth,
            log2_max_poc_lsb,
            log2_min_cb,
            log2_ctb,
        })
    }

    pub fn ctb_dimensions(&self) -> (u32, u32) {
        let side = 1u32 << self.log2_ctb;
        (
            self.coded_width.div_ceil(side),
            self.coded_height.div_ceil(side),
        )
    }

    pub fn ctb_count(&self) -> u32 {
        let (w, h) = self.ctb_dimensions();
        w * h
    }

    pub fn has_chroma(&self) -> bool {
        !self.separate_colour_plane && self.chroma != Chroma::Mono
    }

    pub(super) fn max_buffering(&self) -> u8 {
        self.ordering[usize::from(self.max_sub_layers - 1)].max_buffering
    }
}
