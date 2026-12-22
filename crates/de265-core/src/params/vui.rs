// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 vui.cc and VPS timing.

use super::bounded_ue;
use crate::{bitstream::BitReader, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub units_in_tick: u32,
    pub time_scale: u32,
    pub ticks_per_poc: Option<u32>,
}

impl Timing {
    pub(super) fn read(b: &mut BitReader<'_>) -> Result<Self> {
        Ok(Self {
            units_in_tick: b.get_bits(32)?,
            time_scale: b.get_bits(32)?,
            ticks_per_poc: if b.flag()? {
                Some(b.get_uvlc()? + 1)
            } else {
                None
            },
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Hrd {
    pub nal: bool,
    pub vcl: bool,
    pub sub_pic: bool,
    pub sub_pic_in_pic_timing: bool,
    pub du_increment_bits: u8,
    pub dpb_output_du_bits: u8,
    pub initial_removal_bits: u8,
    pub au_removal_bits: u8,
    pub dpb_output_bits: u8,
    pub cpb_counts: [u8; 7],
}

impl Hrd {
    // Keep the delay lengths needed for SEI. Consume rate and buffer
    // descriptions without allocating a CPB simulator for each layer set.
    pub(super) fn read(b: &mut BitReader<'_>, layers: u8, inherited: Option<Self>) -> Result<Self> {
        let mut h = inherited.unwrap_or_default();
        if inherited.is_none() {
            h.nal = b.flag()?;
            h.vcl = b.flag()?;
            if h.nal || h.vcl {
                h.sub_pic = b.flag()?;
                if h.sub_pic {
                    b.skip_bits(8)?;
                    h.du_increment_bits = b.get_bits(5)? as u8 + 1;
                    h.sub_pic_in_pic_timing = b.flag()?;
                    h.dpb_output_du_bits = b.get_bits(5)? as u8 + 1;
                }
                b.skip_bits(if h.sub_pic { 12 } else { 8 })?;
                h.initial_removal_bits = b.get_bits(5)? as u8 + 1;
                h.au_removal_bits = b.get_bits(5)? as u8 + 1;
                h.dpb_output_bits = b.get_bits(5)? as u8 + 1;
            }
        }
        for count in &mut h.cpb_counts[..usize::from(layers)] {
            let fixed = b.flag()? || b.flag()?;
            let low_delay = if fixed {
                b.get_uvlc()?;
                false
            } else {
                b.flag()?
            };
            *count = if low_delay {
                1
            } else {
                bounded_ue(b, 31, "cpb_cnt_minus1")? as u8 + 1
            };
            for present in [h.nal, h.vcl] {
                if !present {
                    continue;
                }
                for _ in 0..*count {
                    b.get_uvlc()?;
                    b.get_uvlc()?;
                    if h.sub_pic {
                        b.get_uvlc()?;
                        b.get_uvlc()?;
                    }
                    b.flag()?;
                }
            }
        }
        Ok(h)
    }
}

#[derive(Debug)]
pub struct Restrictions {
    pub tiles_fixed: bool,
    pub motion_over_boundaries: bool,
    pub restricted_lists: bool,
    pub min_spatial_segmentation: u16,
    pub max_bytes_per_pic_denom: u8,
    pub max_bits_per_min_cu_denom: u8,
    pub log2_max_mv_length: [u8; 2],
}

#[derive(Debug)]
pub struct Vui {
    pub sar: Option<(u16, u16)>,
    pub overscan_appropriate: Option<bool>,
    pub video_format: u8,
    pub full_range: bool,
    /// Raw values, including newer colour identifiers (e.g. HLG).
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub chroma_location: [u8; 2],
    pub neutral_chroma: bool,
    pub field_seq: bool,
    pub frame_field_info: bool,
    /// Left, right, top, bottom in window units, separate from SPS cropping.
    pub display_window: [u32; 4],
    pub timing: Option<Timing>,
    pub hrd: Option<Hrd>,
    pub restrictions: Option<Restrictions>,
}

const SAR: [(u16, u16); 16] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

fn advisory(b: &mut BitReader<'_>, max: u32, fallback: u32) -> Result<u32> {
    let v = b.get_uvlc()?;
    Ok(if v <= max { v } else { fallback })
}

impl Vui {
    pub(super) fn read(b: &mut BitReader<'_>, layers: u8) -> Result<Self> {
        let sar = if b.flag()? {
            match b.get_bits(8)? {
                id @ 1..=16 => Some(SAR[id as usize - 1]),
                255 => Some((b.get_bits(16)? as u16, b.get_bits(16)? as u16)),
                _ => None,
            }
        } else {
            None
        };
        let overscan_appropriate = if b.flag()? { Some(b.flag()?) } else { None };
        let mut video_format = 5;
        let mut full_range = false;
        let mut colour = [2; 3];
        if b.flag()? {
            video_format = b.get_bits(3)?.min(5) as u8;
            full_range = b.flag()?;
            if b.flag()? {
                for item in &mut colour {
                    *item = b.get_bits(8)? as u8;
                }
            }
        }
        let mut chroma_location = [0; 2];
        if b.flag()? {
            for v in &mut chroma_location {
                *v = advisory(b, 5, 0)? as u8;
            }
        }
        let neutral_chroma = b.flag()?;
        let field_seq = b.flag()?;
        let frame_field_info = b.flag()?;
        let mut display_window = [0; 4];
        if b.flag()? {
            for v in &mut display_window {
                *v = b.get_uvlc()?;
            }
        }
        let timing = if b.flag()? {
            Some(Timing::read(b)?)
        } else {
            None
        };
        let hrd = if timing.is_some() && b.flag()? {
            Some(Hrd::read(b, layers, None)?)
        } else {
            None
        };
        let restrictions = if b.flag()? {
            Some(Restrictions {
                tiles_fixed: b.flag()?,
                motion_over_boundaries: b.flag()?,
                restricted_lists: b.flag()?,
                min_spatial_segmentation: advisory(b, 4095, 0)? as u16,
                max_bytes_per_pic_denom: advisory(b, 16, 2)? as u8,
                max_bits_per_min_cu_denom: advisory(b, 16, 1)? as u8,
                log2_max_mv_length: [advisory(b, 15, 15)? as u8, advisory(b, 15, 15)? as u8],
            })
        } else {
            None
        };
        Ok(Self {
            sar,
            overscan_appropriate,
            video_format,
            full_range,
            colour_primaries: colour[0],
            transfer_characteristics: colour[1],
            matrix_coefficients: colour[2],
            chroma_location,
            neutral_chroma,
            field_seq,
            frame_field_info,
            display_window,
            timing,
            hrd,
            restrictions,
        })
    }
}
