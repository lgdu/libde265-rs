// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com>.
// 2026-12-15: Rust port of residual_coding and coefficient bins from slice.cc.

use super::Entropy;
use crate::{
    cabac::{index::*, significance, BypassPreview},
    scan::Scan,
    Error, Result,
};

// The significance context depends on the position within a 4x4 group,
// the neighbour flags and whether the group is at the origin. Generate
// scan-ordered tables from the same formula used by the syntax reader.
struct Group {
    positions: [u8; 16],
    offsets: [u16; 16],
    contexts: [[[u8; 16]; 4]; 2],
}

impl Group {
    const fn new(scan: Scan, log2: u8, chroma: bool) -> Self {
        let mut group = Self {
            positions: [0; 16],
            offsets: [0; 16],
            contexts: [[[0; 16]; 4]; 2],
        };
        let order = &crate::scan::ORDER4[scan as usize];
        let mut p = 0;
        while p < 16 {
            let (dx, dy) = order[p];
            group.positions[(dx + 4 * dy) as usize] = p as u8;
            group.offsets[p] = dx as u16 + ((dy as u16) << log2);
            let mut other = 0;
            while other < 2 {
                // All non-origin groups share the same formula.
                let x = dx as usize + if log2 == 2 { 0 } else { 4 * other };
                let mut mask = 0;
                while mask < 4 {
                    group.contexts[other][mask][p] =
                        match significance(log2, chroma, scan, mask as u8, x, dy as usize) {
                            Some(index) => index as u8,
                            None => 0, // last 4x4 coefficient is implicit
                        };
                    mask += 1;
                }
                other += 1;
            }
            p += 1;
        }
        group
    }

    fn table(scan: Scan, log2: u8, chroma: bool) -> &'static Self {
        const fn sizes(scan: Scan) -> [[Group; 2]; 4] {
            const fn pair(scan: Scan, log2: u8) -> [Group; 2] {
                [Group::new(scan, log2, false), Group::new(scan, log2, true)]
            }
            [pair(scan, 2), pair(scan, 3), pair(scan, 4), pair(scan, 5)]
        }
        static TABLE: [[[Group; 2]; 4]; 3] = [
            sizes(Scan::Diagonal),
            sizes(Scan::Horizontal),
            sizes(Scan::Vertical),
        ];
        &TABLE[scan as usize][usize::from(log2 - 2)][usize::from(chroma)]
    }
}

pub(super) struct Coding {
    pub chroma: bool,
    pub full_size: bool,
    pub sign_hiding: bool,
    pub skip_context: bool,
    pub align_bypass: bool,
    pub extended: bool,
    pub rice_index: Option<usize>,
    pub range: u8,
}

fn scan_for(log2: u8, mode: u8, full_size: bool) -> Scan {
    if log2 == 2 || (log2 == 3 && full_size) {
        match mode {
            6..=14 => return Scan::Vertical,
            22..=30 => return Scan::Horizontal,
            _ => {}
        }
    }
    Scan::Diagonal
}

// The Rice remainder excludes the base level. Check their sum only after
// resolving the sign: -2^range is legal but +2^range is not.
#[inline]
fn signed_level(magnitude: i32, negative: bool, limit: i32) -> Result<i32> {
    if !(1..=limit - i32::from(!negative)).contains(&magnitude) {
        return Err(Error::InvalidParameter("coefficient magnitude"));
    }
    Ok(if negative { -magnitude } else { magnitude })
}

#[inline]
fn apply_sign(level: i32, signs: u32) -> i32 {
    if signs & 0x8000 == 0 {
        level
    } else {
        level.wrapping_neg()
    }
}

/// Unpack a nonempty 4x4 significance mask in reverse scan order.
#[inline]
fn group_positions(significant: u32) -> (usize, u64, bool) {
    debug_assert!((1..=0xffff).contains(&significant));
    // Each entry stores the count and up to eight 4-bit scan
    // positions. Number them 8..=15 so unused nibbles stay zero.
    // Clear the top bit of each nibble for the low byte of the mask.
    const POSITIONS: [(u32, u32); 256] = {
        let mut table = [(0, 0); 256];
        let mut i = 0usize;
        while i < 256 {
            let mut mask = i;
            let mut positions = 0;
            while mask != 0 {
                positions = (positions << 4) | 8 | mask.trailing_zeros();
                mask &= mask - 1;
            }
            table[i] = (i.count_ones(), positions);
            i += 1;
        }
        table
    };
    let (hi_n, hi) = POSITIONS[usize::from((significant >> 8) as u8)];
    let (lo_n, lo) = POSITIONS[usize::from(significant as u8)];
    let count = (hi_n + lo_n) as usize;
    let positions = (u64::from(lo & 0x7777_7777) << (hi_n * 4)) | u64::from(hi);
    // The highest set bit must be at least four scan positions
    // above the lowest set bit to permit sign hiding.
    let can_hide = significant >> 4 >= (significant & significant.wrapping_neg());
    (count, positions, can_hide)
}

impl Entropy<'_> {
    fn last_prefixes(&mut self, log2: u8, chroma: bool) -> Result<[u8; 2]> {
        // At most nine bins per coordinate. Precompute the relative
        // context of each bin for the four supported transform sizes.
        const OFFSETS: [[[u8; 9]; 2]; 4] = {
            let mut table = [[[0; 9]; 2]; 4];
            let mut size = 0;
            while size < 4 {
                let log = size + 2;
                let mut bin = 0;
                while bin < 2 * log - 1 {
                    table[size][0][bin] =
                        (3 * size + ((log - 1) >> 2) + (bin >> ((log + 1) >> 2))) as u8;
                    table[size][1][bin] = (15 + (bin >> size)) as u8;
                    bin += 1;
                }
                size += 1;
            }
            table
        };
        let max = log2 * 2 - 1;
        let contexts = &OFFSETS[usize::from(log2 - 2)][usize::from(chroma)][..usize::from(max)];
        let mut result = [max; 2];
        for (dst, base) in result.iter_mut().zip([
            LAST_SIGNIFICANT_COEFFICIENT_X_PREFIX,
            LAST_SIGNIFICANT_COEFFICIENT_Y_PREFIX,
        ]) {
            for (bin, &offset) in contexts.iter().enumerate() {
                let index = base + usize::from(offset);
                if !self.bit(index)? {
                    *dst = bin as u8;
                    break;
                }
            }
        }
        Ok(result)
    }

    fn last_coordinate(&mut self, prefix: u8) -> Result<usize> {
        if prefix < 4 {
            return Ok(prefix.into());
        }
        let bits = (prefix >> 1) - 1;
        let suffix = self.decoder.decode_fl_bypass(bits)?;
        Ok((usize::from(2 + (prefix & 1)) << bits) + suffix as usize)
    }

    #[inline(always)]
    fn remaining(&mut self, rice: u8, range: u8, extended: bool) -> Result<i32> {
        // A complete code of at most eight bins with Rice <= 4 yields
        // at most 63. Even extended precision allows at least ten
        // prefix bins and a 15-bit transform range.
        if let Some(value) = self.decoder.short_remaining(rice) {
            return Ok(value);
        }
        self.remaining_long(rice, range, extended)
    }

    #[inline(never)]
    fn remaining_long(&mut self, rice: u8, range: u8, extended: bool) -> Result<i32> {
        // Limit both code length and the decoded magnitude before shifting.
        let max = u32::from(range) + 3;
        // Extended precision caps the entire codeword at 32 bins. At
        // the prefix limit there is no separator bin and the suffix
        // occupies exactly 'range' bins, including the Rice remainder.
        let stop = if extended {
            32 - u32::from(range)
        } else {
            max + 1
        };
        let prefix = self.decoder.decode_tu_bypass(stop)?;
        if prefix > max {
            return Err(Error::InvalidParameter("coeff_abs_level_remaining"));
        }
        let (base, bits) = if prefix <= 3 {
            (u64::from(prefix), rice)
        } else {
            ((1u64 << (prefix - 3)) + 2, rice + prefix as u8 - 3)
        };
        let bits = if extended && prefix == stop {
            range
        } else {
            bits
        };
        let value = (base << rice) + u64::from(self.decoder.decode_fl_bypass(bits)?);
        if value > 1 << range {
            return Err(Error::InvalidParameter("coefficient magnitude"));
        }
        Ok(value as i32)
    }

    // Keep the short-code loop's preview in registers. Only materialize
    // the cursor on the path that needs to resume or decode a long code.
    #[inline(never)]
    fn resume_level(
        &mut self,
        mut preview: BypassPreview,
        rice: u8,
        coding: &Coding,
    ) -> Result<(BypassPreview, i32)> {
        let value = match self.decoder.resume_remaining(&mut preview, rice)? {
            Some(rem) => rem,
            None => self.remaining(rice, coding.range, coding.extended)?,
        };
        Ok((preview, value))
    }

    /// Decode a nonempty group in reverse scan order, starting with all
    /// magnitudes set to one. Return the next context flag and the signs,
    /// starting with bit 15.
    #[inline(always)]
    fn levels(
        &mut self,
        levels: &mut [i32],
        coding: &Coding,
        set: usize,
        hide: bool,
    ) -> Result<(bool, u32)> {
        debug_assert!((1..=16).contains(&levels.len()) && levels.iter().all(|&v| v == 1));
        let chroma = coding.chroma;
        if set > 3 {
            return Err(Error::InvalidParameter("coefficient context set"));
        }
        let (one, two) = self.models.level_contexts(usize::from(chroma) * 4 + set)?;
        let (mut escape, greater, top) =
            self.decoder.greater_flags(one, two, levels.len().min(8))?;
        let large = escape != 0;
        escape |= 0xff00;
        if large {
            let i = escape.trailing_zeros() as usize;
            // The first large coefficient always gets an extra one.
            // Keep its escape bit only if its magnitude is at least 3.
            levels[i] = 2;
            escape &= escape - u32::from(!greater);
        }
        escape &= (1 << levels.len()) - 1;
        // A lone magnitude of one or two has just a sign left. It never
        // hides that sign and has no Rice code to amortize a preview.
        if levels.len() == 1 && escape == 0 {
            debug_assert!(!hide);
            return Ok((large, u32::from(self.decoder.decode_bypass()?) << 15));
        }
        if coding.align_bypass && escape != 0 {
            self.decoder.align_bypass()?;
        }
        // Left-align the transmitted signs. An omitted last sign stays
        // zero until the parity of the coefficient group is available.
        let n = levels.len() - usize::from(hide);
        let (word, mut preview) = self.decoder.preview_signs(n as u8, top)?;
        let signs = word << (16 - n);
        // Only the first eight escape bits add one to the base level.
        // Later escapes contribute just their Rice remainders.
        let mut parity = levels.len() as u32 ^ u32::from(large);
        if escape != 0 {
            // StatCoeff is updated only for the first escape in this group.
            let mut update = coding.rice_index;
            let mut rice = update.map_or(0, |idx| self.rice[idx] / 4);
            let limit = 1 << coding.range;
            let last = levels.len() - 1;
            while escape != 0 {
                let i = escape.trailing_zeros() as usize;
                escape &= escape - 1;
                let level = &mut levels[i];
                let remaining = if let Some(rem) = preview.short_remaining(rice) {
                    rem
                } else {
                    let (next, rem) = self.resume_level(preview, rice, coding)?;
                    preview = next;
                    rem
                };
                // remaining is bounded by 2^range (range <= 22) and
                // the entire base is at most three.
                // Include the extra base unit in the same parity update
                // as the Rice remainder. Only bit zero affects sign hiding.
                let delta = remaining.wrapping_add(i32::from(i < 8));
                *level = level.wrapping_add(delta);
                parity ^= delta as u32;
                if let Some(idx) = update.take() {
                    let stat = &mut self.rice[idx];
                    if remaining >= (3 << rice) {
                        *stat = (*stat + 1).min(119);
                    } else if 2 * remaining < 1 << rice {
                        *stat = stat.saturating_sub(1);
                    }
                }
                // StatCoeff is capped at 119, so rice never exceeds 29.
                let cap = if coding.rice_index.is_some() { 29 } else { 4 };
                rice = rice
                    .wrapping_add(u8::from(*level > 3i32.wrapping_shl(rice.into())))
                    .min(cap);
                // Only escapes can exceed the allowed dynamic range. Check
                // them in scan order, before attempting to read the next.
                if *level >= limit {
                    let negative =
                        ((signs >> (15 - i)) & 1) | (u32::from(i == last && hide) & parity);
                    signed_level(*level, negative != 0, limit)?;
                }
            }
        }
        // A preview yields at most 2079, so a magnitude error can
        // only occur after the fallback committed the preview.
        self.decoder.commit_preview(&mut preview)?;
        let signs = signs | ((parity & u32::from(hide)) << (16 - levels.len()));
        Ok((large, signs))
    }

    // Keep one shared specialization of levels with a fixed length and no hidden sign.
    #[inline(never)]
    fn single_level(&mut self, coding: &Coding, set: usize) -> Result<i32> {
        let mut level = [1];
        let (_, signs) = self.levels(&mut level, coding, set, false)?;
        Ok(apply_sign(level[0], signs))
    }

    // Decode in reverse scan order. Append the flags directly to
    // the mask, with a leading one for the known last coefficient.
    #[inline]
    fn significant_mask(&mut self, contexts: &[u8], last: bool) -> Result<u32> {
        // Resume with the ordinary reader on a short tail or an invalid
        // index, keeping the successfully decoded prefix.
        let (mut mask, left) =
            self.decoder
                .significance_prefix(&mut self.models, contexts, u32::from(last));
        for &idx in contexts[..left].iter().rev() {
            let bit = self.bit(usize::from(idx))?;
            mask = (mask << 1) | u32::from(bit);
        }
        Ok(mask)
    }

    #[inline(never)]
    fn repeated_mask(&mut self, idx: u8, include_dc: bool) -> Result<u32> {
        let ctx = self.models.get_mut(usize::from(idx))?;
        if let Some(mask) = self.decoder.try_repeated_flags(ctx, include_dc) {
            return Ok(mask);
        }
        let mut mask = 0;
        for _ in 0..15 {
            let bit = self.decoder.decode_bit(ctx)?;
            mask = (mask << 1) | u32::from(bit);
        }
        if include_dc {
            let dc = mask == 0 || self.decoder.decode_bit(ctx)?;
            mask = (mask << 1) | u32::from(dc);
        }
        Ok(mask)
    }

    /// True means only coeff[0] was written and every AC level is
    /// implicitly zero. Otherwise the whole coefficient block is valid.
    pub(super) fn residual(
        &mut self,
        coeff: &mut [i32],
        log2: u8,
        mode: u8,
        coding: Coding,
    ) -> Result<bool> {
        let chroma = coding.chroma;
        let [px, py] = self.last_prefixes(log2, chroma)?;
        if px == 0 && py == 0 {
            // A DC-only block has a single implicit nonzero at the
            // origin. No group flags, sign hiding, or position lookup.
            coeff[0] = self.single_level(&coding, 0)?;
            return Ok(true);
        }
        // Only sparse AC writes need a cleared workspace. Keep the
        // common 4x4 clear fixed-size for the compiler.
        if log2 == 2 {
            coeff[..16].fill(0);
        } else {
            coeff.fill(0);
        }
        let scan = scan_for(log2, mode, coding.full_size);
        let group = Group::table(scan, log2, chroma);
        let skip = [(SIGNIFICANT_COEFF_FLAG_SKIPMODE + usize::from(chroma)) as u8; 16];
        // Prefixes below four are already the coordinates. If both
        // lie in group zero there are no group flags or neighbours.
        if px < 4 && py < 4 {
            let pos = if scan == Scan::Vertical {
                py + 4 * px
            } else {
                px + 4 * py
            };
            let end = usize::from(group.positions[usize::from(pos)]);
            let contexts = if coding.skip_context {
                &skip
            } else {
                &group.contexts[0][0]
            };
            let significant = self.significant_mask(&contexts[..end], true)?;
            self.write_levels(coeff, group, significant, &coding, 0)?;
            return Ok(false);
        }
        let mut x = self.last_coordinate(px)?;
        let mut y = self.last_coordinate(py)?;
        if scan == Scan::Vertical {
            std::mem::swap(&mut x, &mut y);
        }
        let (last_group, last) = scan
            .position(log2, x, y)
            .ok_or(Error::InvalidParameter("last coefficient"))?;
        let groups = scan
            .small_order(log2 - 2)
            .ok_or(Error::InvalidParameter("coefficient group size"))?;
        let stride = 1usize << (log2 - 2);
        let mut neighbours = [0u8; 64];
        let mut prev_large = false;
        for i in (0..=usize::from(last_group)).rev() {
            let (gx, gy) = groups[i];
            let base = usize::from(gx) + stride * usize::from(gy);
            let mask = neighbours[base];
            let is_last = i == usize::from(last_group);
            let explicit = i != 0 && !is_last;
            if explicit
                && !self
                    .bit(CODED_SUB_BLOCK_FLAG + 2 * usize::from(chroma) + usize::from(mask != 0))?
            {
                continue;
            }
            if gx > 0 {
                neighbours[base - 1] |= 1;
            }
            if gy > 0 {
                neighbours[base - stride] |= 2;
            }
            let contexts = if coding.skip_context {
                &skip
            } else {
                &group.contexts[usize::from(i != 0)][usize::from(mask)]
            };
            let origin = 4 * (usize::from(gx) + (usize::from(gy) << log2));
            // Collect a 4x4 significance mask without a branch on each
            // arithmetic bin. The last coefficient is signalled by its
            // coordinates. Intermediate groups can infer their DC bit.
            let significant = if is_last {
                self.significant_mask(&contexts[..usize::from(last)], true)?
            } else if mask == 3 && explicit {
                // Outside the origin group DC uses the same context as AC.
                debug_assert_eq!(contexts[0], contexts[1]);
                self.repeated_mask(contexts[1], true)?
            } else {
                // With both neighbours coded all fifteen AC flags use
                // the same model. DC can still have a distinct context.
                let ac = if mask == 3 {
                    self.repeated_mask(contexts[1], false)?
                } else {
                    self.significant_mask(&contexts[1..], false)?
                };
                let dc = (explicit && ac == 0) || self.bit(usize::from(contexts[0]))?;
                (ac << 1) | u32::from(dc)
            };
            if significant == 0 {
                continue;
            }
            let set = 2 * usize::from(i != 0 && !chroma) + usize::from(prev_large);
            prev_large =
                self.write_levels(&mut coeff[origin..], group, significant, &coding, set)?;
        }
        Ok(false)
    }

    #[inline]
    fn write_levels(
        &mut self,
        coeff: &mut [i32],
        group: &Group,
        significant: u32,
        coding: &Coding,
        set: usize,
    ) -> Result<bool> {
        if significant.is_power_of_two() {
            let level = self.single_level(coding, set)?;
            coeff[usize::from(group.offsets[significant.ilog2() as usize])] = level;
            return Ok(level != 1 && level != -1);
        }
        let (count, mut positions, can_hide) = group_positions(significant);
        let hide = coding.sign_hiding && can_hide;
        let mut levels = [1; 16];
        let (large, mut signs) = self.levels(&mut levels[..count], coding, set, hide)?;
        for &level in &levels[..count] {
            let p = positions & 15;
            positions >>= 4;
            coeff[usize::from(group.offsets[p as usize])] = apply_sign(level, signs);
            signs <<= 1;
        }
        Ok(large)
    }
}
