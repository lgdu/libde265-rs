// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of the VPS and profile_tier_level in vps.cc.

use super::{bounded_ue, Hrd, Timing};
use crate::{bitstream::BitReader, Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub space: u8,
    pub high_tier: bool,
    pub idc: u8,
    pub compatibility: u32,
    pub progressive: bool,
    pub interlaced: bool,
    pub non_packed: bool,
    pub frame_only: bool,
}

impl Profile {
    fn read(b: &mut BitReader<'_>) -> Result<Self> {
        let p = Self {
            space: b.get_bits(2)? as u8,
            high_tier: b.flag()?,
            idc: b.get_bits(5)? as u8,
            compatibility: b.get_bits(32)?,
            progressive: b.flag()?,
            interlaced: b.flag()?,
            non_packed: b.flag()?,
            frame_only: b.flag()?,
        };
        b.skip_bits(44)?;
        Ok(p)
    }
}

#[derive(Debug)]
pub struct ProfileTierLevel {
    pub general: Profile,
    pub level_idc: u8,
    pub sublayer_profiles: [Option<Profile>; 6],
    pub sublayer_levels: [Option<u8>; 6],
}

impl ProfileTierLevel {
    pub(super) fn read(b: &mut BitReader<'_>, layers: u8) -> Result<Self> {
        if !(1..=7).contains(&layers) {
            return Err(Error::InvalidParameter("max_sub_layers"));
        }
        let mut p = Self {
            general: Profile::read(b)?,
            level_idc: b.get_bits(8)? as u8,
            sublayer_profiles: [None; 6],
            sublayer_levels: [None; 6],
        };
        let count = usize::from(layers - 1);
        let mut present = [(false, false); 6];
        for entry in &mut present[..count] {
            *entry = (b.flag()?, b.flag()?);
        }
        if count != 0 {
            b.skip_bits(2 * (8 - count))?;
        }
        for (i, &(profile, level)) in present[..count].iter().enumerate() {
            if profile {
                p.sublayer_profiles[i] = Some(Profile::read(b)?);
            }
            if level {
                p.sublayer_levels[i] = Some(b.get_bits(8)? as u8);
            }
        }
        Ok(p)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ordering {
    pub max_buffering: u8,
    pub max_reorder: u8,
    pub max_latency_increase_plus1: u32,
}

pub(super) fn ordering(b: &mut BitReader<'_>, layers: u8) -> Result<Vec<Ordering>> {
    let mut result = vec![Ordering::default(); usize::from(layers)];
    let start = if b.flag()? { 0 } else { result.len() - 1 };
    for entry in &mut result[start..] {
        let max = bounded_ue(b, 15, "max_dec_pic_buffering_minus1")?;
        *entry = Ordering {
            max_buffering: max as u8 + 1,
            max_reorder: bounded_ue(b, max, "max_num_reorder_pics")? as u8,
            max_latency_increase_plus1: b.get_uvlc()?,
        };
    }
    let inferred = result[start];
    result[..start].fill(inferred);
    Ok(result)
}

#[derive(Debug)]
pub struct VpsPrefix {
    /// Opaque extension data is skipped for base-layer decoding.
    pub extension: bool,
    pub id: u8,
    pub max_layers: u8,
    pub max_sub_layers: u8,
    pub temporal_id_nesting: bool,
    pub profile: ProfileTierLevel,
    pub ordering: Vec<Ordering>,
    pub max_layer_id: u8,
    pub layer_sets: Vec<u64>,
    pub timing: Option<Timing>,
    pub hrd: Vec<(u16, Hrd)>,
}

impl VpsPrefix {
    pub fn read(b: &mut BitReader<'_>) -> Result<Self> {
        let id = b.get_bits(4)? as u8;
        b.skip_bits(2)?;
        let max_layers = b.get_bits(6)? as u8 + 1;
        if max_layers > 63 {
            return Err(Error::InvalidParameter("vps_max_layers"));
        }
        let max_sub_layers = b.get_bits(3)? as u8 + 1;
        let temporal_id_nesting = b.flag()?;
        b.skip_bits(16)?;
        let profile = ProfileTierLevel::read(b, max_sub_layers)?;
        let ordering = ordering(b, max_sub_layers)?;
        let max_layer_id = b.get_bits(6)? as u8;
        let count = 1 + bounded_ue(b, 1023, "vps_num_layer_sets_minus1")?;
        let mut layer_sets = vec![1];
        for _ in 1..count {
            let mut mask = 0;
            for id in 0..=max_layer_id {
                mask |= u64::from(b.flag()?) << id;
            }
            layer_sets.push(mask);
        }
        let mut hrd = Vec::new();
        let timing = if b.flag()? {
            let timing = Timing::read(b)?;
            let n = bounded_ue(b, count, "vps_num_hrd_parameters")?;
            let mut previous = None;
            for i in 0..n {
                let idx = bounded_ue(b, count - 1, "hrd_layer_set_idx")? as u16;
                let inherit = i != 0 && !b.flag()?;
                let params = Hrd::read(b, max_sub_layers, if inherit { previous } else { None })?;
                previous = Some(params);
                hrd.push((idx, params));
            }
            Some(timing)
        } else {
            None
        };
        let extension = b.flag()?;
        if extension {
            b.skip_extension_data()?;
        }
        b.check_rbsp_trailing_bits()?;
        Ok(Self {
            extension,
            ordering,
            max_layer_id,
            layer_sets,
            timing,
            hrd,
            id,
            max_layers,
            max_sub_layers,
            temporal_id_nesting,
            profile,
        })
    }
}
