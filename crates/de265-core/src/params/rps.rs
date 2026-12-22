// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 refpic.cc and slice.cc.

use super::{bounded_ue, SpsPrefix};
use crate::{bitstream::BitReader, util::ceil_log2, Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortTermRef {
    pub delta_poc: i16,
    pub used: bool,
}

/// Negative deltas in decreasing order, then positive deltas in increasing order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortTermSet {
    pub pictures: Vec<ShortTermRef>,
}

impl ShortTermSet {
    pub(super) fn read(
        b: &mut BitReader<'_>,
        previous: &[Self],
        in_slice: bool,
        capacity: u8,
    ) -> Result<Self> {
        let mut pictures = Vec::new();
        if !previous.is_empty() && b.flag()? {
            let back = if in_slice {
                bounded_ue(b, previous.len() as u32 - 1, "delta_idx_minus1")? as usize
            } else {
                0
            };
            let reference = &previous[previous.len() - 1 - back];
            let negative = b.flag()?;
            let abs = bounded_ue(b, 32767, "abs_delta_rps_minus1")? as i32 + 1;
            let delta = if negative { -abs } else { abs };
            // Flags are coded in the original order, with the zero POC last.
            for base in reference
                .pictures
                .iter()
                .map(|r| i32::from(r.delta_poc))
                .chain([0])
            {
                let used = b.flag()?;
                if (used || b.flag()?) && base + delta != 0 {
                    pictures.push(short_ref(base + delta, used)?);
                }
            }
            pictures.sort_unstable_by_key(|r| (r.delta_poc > 0, r.delta_poc.unsigned_abs()));
        } else {
            let past = bounded_ue(b, capacity.into(), "num_negative_pics")?;
            let future = bounded_ue(b, u32::from(capacity) - past, "num_positive_pics")?;
            for (count, sign) in [(past, -1), (future, 1)] {
                let mut poc = 0;
                for _ in 0..count {
                    let step = bounded_ue(b, 32767, "delta_poc_minus1")? as i32 + 1;
                    poc += sign * step;
                    pictures.push(short_ref(poc, b.flag()?)?);
                }
            }
        }
        if pictures.len() > usize::from(capacity) {
            return Err(Error::InvalidParameter("short_term_ref_pic_set"));
        }
        Ok(Self { pictures })
    }
}

fn short_ref(delta: i32, used: bool) -> Result<ShortTermRef> {
    let delta_poc = i16::try_from(delta).map_err(|_| Error::InvalidParameter("delta_poc"))?;
    Ok(ShortTermRef { delta_poc, used })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongTermRef {
    pub poc_lsb: u32,
    pub used: bool,
    /// Accumulated cycle within its group if the MSB was signalled.
    pub msb_cycle: Option<u32>,
}

impl LongTermRef {
    pub(super) fn read(b: &mut BitReader<'_>, width: u8) -> Result<Self> {
        Ok(Self {
            poc_lsb: b.get_bits(width)?,
            used: b.flag()?,
            msb_cycle: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct References {
    pub short: ShortTermSet,
    pub long: Vec<LongTermRef>,
}

impl References {
    pub fn used_count(&self) -> u32 {
        (self.short.pictures.iter().filter(|r| r.used).count()
            + self.long.iter().filter(|r| r.used).count()) as u32
    }

    pub(super) fn read(b: &mut BitReader<'_>, sps: &SpsPrefix) -> Result<Self> {
        let sets = &sps.short_term_sets;
        let short = if b.flag()? {
            let i = b.get_bits(ceil_log2(sets.len() as u32))? as usize;
            sets.get(i)
                .ok_or(Error::InvalidParameter("short_term_ref_pic_set_idx"))?
                .clone()
        } else {
            ShortTermSet::read(b, sets, true, sps.max_buffering())?
        };
        let mut long = Vec::new();
        if let Some(table) = &sps.long_term_refs {
            let from_sps = if table.is_empty() {
                0
            } else {
                bounded_ue(b, table.len() as u32, "num_long_term_sps")?
            };
            let extra = bounded_ue(b, 32, "num_long_term_pics")?;
            if short.pictures.len() as u32 + from_sps + extra > u32::from(sps.max_buffering()) {
                return Err(Error::InvalidParameter("reference picture count"));
            }
            let mut cycle = 0u32;
            for i in 0..from_sps + extra {
                if i == from_sps {
                    cycle = 0;
                }
                let mut r = if i < from_sps {
                    let idx = b.get_bits(ceil_log2(table.len() as u32))? as usize;
                    *table
                        .get(idx)
                        .ok_or(Error::InvalidParameter("lt_idx_sps"))?
                } else {
                    LongTermRef::read(b, sps.log2_max_poc_lsb)?
                };
                if b.flag()? {
                    cycle = cycle
                        .checked_add(b.get_uvlc()?)
                        .ok_or(Error::InvalidParameter("delta_poc_msb_cycle_lt"))?;
                    r.msb_cycle = Some(cycle);
                }
                long.push(r);
            }
        }
        Ok(Self { short, long })
    }
}
