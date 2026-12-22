// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com> (contextmodel.h and slice.cc).
// 2026-12-15: Rust port of libde265 v1.1.3 contextmodel.cc.
use super::{
    index::COUNT,
    tables::{INIT, NEXT_LPS, NEXT_MPS},
};
use crate::{Error, Result};

/// The low six bits hold the state index, bit 6 holds the most probable
/// symbol. State 63 is unreachable.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context(u8);

// Each 16-bit successor holds the next state byte and the decoded bin
// (MPS low half, LPS high half). Select both with a single comparison.
// Duplicate the valid half so the raw byte indexes the table directly.
const NEXT: [u32; 256] = {
    let mut table = [0; 256];
    let mut packed = 0;
    while packed < table.len() {
        let state = packed & 63;
        let mps = ((packed >> 6) & 1) as u8;
        let next_mps = NEXT_MPS[state] + 64 * mps;
        let next_lps = NEXT_LPS[state] + 64 * (mps ^ (state == 0) as u8);
        table[packed] = u32::from_le_bytes([next_mps, mps, next_lps, mps ^ 1]);
        packed += 1;
    }
    table
};

impl Context {
    pub fn new(init_value: u8, qp: i32) -> Self {
        let m = i32::from(init_value >> 4) * 5 - 45;
        let n = i32::from(init_value & 15) * 8 - 16;
        let pre = (((m * qp.clamp(0, 51)) >> 4) + n).clamp(1, 126) as u8;
        if pre <= 63 {
            Self(63 - pre)
        } else {
            // pre = 64 + state already has the MPS bit set.
            Self(pre)
        }
    }

    #[inline(always)]
    pub(super) fn packed(self) -> u8 {
        self.0
    }

    pub fn state(self) -> u8 {
        self.0 & 63
    }
    pub fn mps(self) -> bool {
        self.0 & 64 != 0
    }

    #[inline(always)]
    pub(super) fn update(&mut self, lps: bool) -> bool {
        let next = NEXT[usize::from(self.0)];
        let picked = if lps { next >> 16 } else { next };
        self.0 = picked as u8;
        picked & 256 != 0
    }
}

/// Copying a table makes an independent WPP or slice snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contexts([Context; COUNT]);

impl Contexts {
    /// init_type is derived from the slice type and cabac_init_flag.
    pub fn new(init_type: u8, qp: i32) -> Result<Self> {
        let init = INIT
            .get(usize::from(init_type))
            .ok_or(Error::InvalidParameter("init_type"))?;
        Ok(Self(init.map(|v| {
            if v == 0 {
                Context::default()
            } else {
                Context::new(v, qp)
            }
        })))
    }

    #[inline(always)]
    pub fn get_mut(&mut self, index: usize) -> Result<&mut Context> {
        self.0
            .get_mut(index)
            .ok_or(Error::InvalidParameter("context index"))
    }

    pub fn models(&self) -> &[Context; COUNT] {
        &self.0
    }

    #[inline(always)]
    pub(crate) fn level_contexts(
        &mut self,
        group: usize,
    ) -> Result<(&mut [Context; 4], &mut Context)> {
        use super::index::{
            COEFF_ABS_LEVEL_GREATER1_FLAG as ONE, COEFF_ABS_LEVEL_GREATER2_FLAG as TWO,
        };
        // Four greater1 contexts and one greater2 context per set
        // (four sets for luma, two for chroma).
        let (first, second) = self.0.split_at_mut(TWO);
        let models = group
            .checked_mul(4)
            .and_then(|start| first[ONE..].get_mut(start..))
            .and_then(|tail| tail.first_chunk_mut())
            .ok_or(Error::InvalidParameter("coefficient context set"))?;
        Ok((models, &mut second[group]))
    }
}

/// Absolute context index for significant_coeff_flag (slice.cc).
/// neighbours = right_coded + 2 * below_coded. The final 4x4 position
/// is implicit and never indexes the context table.
pub const fn significance(
    log2_side: u8,
    chroma: bool,
    scan: crate::scan::Scan,
    neighbours: u8,
    x: usize,
    y: usize,
) -> Option<usize> {
    use super::index::SIGNIFICANT_COEFF_FLAG;
    use crate::scan::Scan;
    const SMALL: [usize; 15] = [0, 1, 4, 5, 2, 3, 4, 5, 6, 6, 8, 8, 7, 7, 8];
    if log2_side < 2
        || log2_side > 5
        || neighbours > 3
        || x >= 1 << log2_side
        || y >= 1 << log2_side
    {
        return None;
    }
    let base = SIGNIFICANT_COEFF_FLAG + if chroma { 27 } else { 0 };
    if log2_side == 2 {
        let i = y * 4 + x;
        return if i < SMALL.len() {
            Some(base + SMALL[i])
        } else {
            None
        };
    }
    if x + y == 0 {
        return Some(base);
    }
    let (col, row) = (x % 4, y % 4);
    let ctx = match neighbours {
        0 => match col + row {
            0 => 2,
            1..=2 => 1,
            _ => 0,
        },
        1 => 2usize.saturating_sub(row),
        2 => 2usize.saturating_sub(col),
        _ => 2,
    };
    let offset = if chroma {
        if log2_side == 3 {
            9
        } else {
            12
        }
    } else {
        let group = if x >= 4 || y >= 4 { 3 } else { 0 };
        group
            + match (log2_side, scan) {
                (3, Scan::Diagonal) => 9,
                (3, _) => 15,
                _ => 21,
            }
    };
    Some(base + offset + ctx)
}

#[test]
fn both_successors_match_the_hevc_state_tables() {
    for state in 0..=62 {
        for mps in [0, 1] {
            for lps in [false, true] {
                let mut ctx = Context(state + 64 * mps);
                assert_eq!(ctx.update(lps), (mps != 0) ^ lps);
                let states = if lps { &NEXT_LPS } else { &NEXT_MPS };
                assert_eq!(ctx.state(), states[usize::from(state)]);
                assert_eq!(ctx.mps(), (mps != 0) ^ (lps && state == 0));
            }
        }
    }
}
