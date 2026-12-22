// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of the integer helpers in libde265 v1.1.3 util.h.
//! Use the standard clamp, signum and div_ceil operations for Clip3, Sign and ceil_div.

use crate::{Error, Result};

/// Number of bits needed to identify one of `count` alternatives.
pub fn ceil_log2(count: u32) -> u8 {
    (u32::BITS - count.saturating_sub(1).leading_zeros()) as u8
}

/// Clip a reconstructed sample before narrowing it to its storage type.
pub fn clip_bit_depth(value: i32, depth: u8) -> Result<u16> {
    if !(8..=16).contains(&depth) {
        return Err(Error::InvalidParameter("bit_depth"));
    }
    Ok(value.clamp(0, (1 << depth) - 1) as u16)
}

#[test]
fn bounds() {
    assert_eq!(
        [0, 1, 2, 3, 4, 5, 65536, u32::MAX].map(ceil_log2),
        [0, 0, 1, 2, 2, 3, 16, 32]
    );
    assert_eq!(clip_bit_depth(i32::MIN, 8), Ok(0));
    assert_eq!(clip_bit_depth(i32::MAX, 8), Ok(255));
    assert_eq!(clip_bit_depth(1234, 10), Ok(1023));
    assert_eq!(clip_bit_depth(i32::MAX, 16), Ok(u16::MAX));
    assert!(clip_bit_depth(1, 32).is_err());
}
