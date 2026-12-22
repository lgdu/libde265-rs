// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 bitstream.{cc,h}.
//! MSB-first bit reader. Invalid widths and missing bits are reported to the caller.

use crate::{Error, Result};

/// The next unread bit occupies the high bit of the reservoir.
#[derive(Clone, Copy, Debug)]
pub struct BitReader<'a> {
    data: &'a [u8],
    next: usize,
    word: u64,
    valid: u8,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            next: 0,
            word: 0,
            valid: 0,
        }
    }

    pub fn bits_remaining(&self) -> usize {
        (self.data.len() - self.next)
            .saturating_mul(8)
            .saturating_add(self.valid.into())
    }

    pub fn position(&self) -> usize {
        self.next.saturating_mul(8) - self.valid as usize
    }

    fn refill(&mut self) {
        while self.valid <= 56 && self.next < self.data.len() {
            self.word |= u64::from(self.data[self.next]) << (56 - self.valid);
            self.valid += 8;
            self.next += 1;
        }
    }

    pub fn peek_bits(&mut self, n: u8) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if n > 32 {
            return Err(Error::InvalidWidth);
        }
        if self.valid < n {
            self.refill();
            if self.valid < n {
                return Err(Error::Truncated);
            }
        }
        Ok((self.word >> (64 - n)) as u32)
    }

    pub fn get_bits(&mut self, n: u8) -> Result<u32> {
        let value = self.peek_bits(n)?;
        self.word <<= n;
        self.valid -= n;
        Ok(value)
    }

    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.get_bits(1)? != 0)
    }

    pub fn skip_bits(&mut self, mut n: usize) -> Result<()> {
        if n > self.bits_remaining() {
            return Err(Error::Truncated);
        }
        while n > 0 {
            let step = n.min(32);
            self.get_bits(step as u8)?;
            n -= step;
        }
        Ok(())
    }

    pub fn skip_to_byte_boundary(&mut self) {
        let skip = self.valid % 8;
        self.word <<= skip;
        self.valid -= skip;
    }

    /// Return all byte-aligned unread data, including prefetched bytes.
    pub fn prepare_for_cabac(&mut self) -> &'a [u8] {
        self.skip_to_byte_boundary();
        self.next -= usize::from(self.valid / 8);
        self.valid = 0;
        self.word = 0;
        &self.data[self.next..]
    }

    /// HEVC ue(v) allows up to 31 leading zeroes (value up to 2^32 - 2).
    pub fn get_uvlc(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return Err(Error::GolombOverflow);
            }
        }
        Ok(((1u32 << zeros) - 1) + self.get_bits(zeros)?)
    }

    pub fn get_svlc(&mut self) -> Result<i32> {
        let v = self.get_uvlc()?;
        Ok(if v & 1 == 0 {
            -((v / 2) as i32)
        } else {
            (v.div_ceil(2)) as i32
        })
    }

    /// Only for opaque enhancement-layer data at the very end of an RBSP.
    /// Leave the last set bit for the usual trailing-bits check.
    pub(crate) fn skip_extension_data(&mut self) -> Result<()> {
        let end = self
            .data
            .iter()
            .rposition(|&b| b != 0)
            .ok_or(Error::InvalidTrailingBits)?;
        // A large byte buffer can fit the address space even when its bit
        // offsets do not (in particular on 32-bit targets).
        let last_byte = end
            .checked_mul(8)
            .ok_or(Error::Unsupported("RBSP bit offset"))?;
        let stop = last_byte + 7 - self.data[end].trailing_zeros() as usize;
        self.skip_bits(
            stop.checked_sub(self.position())
                .ok_or(Error::InvalidTrailingBits)?,
        )
    }

    /// Like libde265, accept zero padding after the rbsp_stop_one_bit.
    pub fn check_rbsp_trailing_bits(&mut self) -> Result<()> {
        if !self.flag()? {
            return Err(Error::InvalidTrailingBits);
        }
        while self.bits_remaining() != 0 {
            if self.get_bits(self.bits_remaining().min(32) as u8)? != 0 {
                return Err(Error::InvalidTrailingBits);
            }
        }
        Ok(())
    }
}
