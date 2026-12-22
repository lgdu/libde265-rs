// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 cabac.cc, scalar decoder only.

use super::{tables::LPS, Context};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registers {
    pub range: u32,
    pub value: u32,
    pub bits_needed: i8,
    pub bytes_read: usize,
}

// Pack the four interval widths together so the model lookup does not
// depend on the previous bin's range. Duplicate states for raw byte indices.
const fn interval_rows(align: u32) -> [u32; 256] {
    let mut rows = [0; 256];
    let mut i = 0;
    while i < rows.len() {
        rows[i] = u32::from_le_bytes(LPS[i & 63]).rotate_left(align);
        i += 1;
    }
    rows
}

#[inline(always)]
fn lps_width(range: u32, packed: u8) -> u32 {
    const ROWS: [u32; 256] = interval_rows(0);
    (ROWS[usize::from(packed)] >> ((range >> 3) & 24)) & 255
}

// Keep up to three speculative bytes below the arithmetic offset. A
// 32-bit refill leaves the 9-bit range and 7 guard bits in bits 39..24.
// The offset is scaled by 2^31. A longer grouped bypass shift may
// wrap, but subtracting the scaled code leaves an exact 40-bit offset.
#[derive(Debug, Clone, Copy)]
struct Window {
    range: u32,
    value: u64,
    bits_needed: i8,
    bytes_read: usize,
}

// While reading significance flags, extend the arithmetic offset by
// 24 bits so the loop can defer refills. Only a prefix consuming at most
// 24 bits can be committed without retaining shifted-in zeros.
struct FlagWindow {
    range: u32,
    value: u64,
    used: u32,
}

impl FlagWindow {
    const EXTRA: u32 = 24;
    // A reachable low-probability subinterval has width at least six.
    const MAX_SHIFT: u32 = 6;
    // Keep bit 8 of the normalized interval in bit 31. Renormalizing
    // then takes exactly clz(range) shifts, with no dependent subtract.
    const ALIGN: u32 = u32::BITS - 9;
    const SCALE: u32 = 31 + Self::EXTRA - Self::ALIGN;

    // Fetch all four widths with just the context. The previous bin's
    // normalized range selects a byte in a register, not a memory address.
    // Rotate column zero into the aligned interval position in advance.
    #[inline(always)]
    fn lps(range: u32, model: Context) -> u32 {
        const ROWS: [u32; 256] = interval_rows(FlagWindow::ALIGN);
        let column_bits = (range >> (Self::ALIGN + 6 - 3)) & 24;
        ROWS[usize::from(model.packed())].rotate_right(column_bits) & (255 << Self::ALIGN)
    }

    #[inline(always)]
    fn new(decoder: &Decoder<'_>) -> Option<Self> {
        if decoder.terminated {
            return None;
        }
        let r = decoder.regs;
        let bytes = decoder.data[r.bytes_read..].first_chunk::<8>()?;
        Some(Self::extend(r, u64::from_be_bytes(*bytes)))
    }

    #[inline(always)]
    fn extend(r: Window, next: u64) -> Self {
        // The next input bit sits at 55 + bits_needed in the extended offset.
        let extra = next >> (8 - r.bits_needed);
        Self {
            range: r.range << Self::ALIGN,
            value: (r.value << Self::EXTRA) | extra,
            used: 0,
        }
    }

    #[inline(always)]
    fn read(&mut self, model: &mut Context) -> u32 {
        let lps = Self::lps(self.range, *model);
        let mps = self.range.wrapping_sub(lps);
        let less_probable = (self.value >> Self::SCALE) as u32 >= mps;
        let range = if less_probable { lps } else { mps };
        let value = self.value.wrapping_sub(if less_probable {
            u64::from(mps) << Self::SCALE
        } else {
            0
        });
        let shift = range.leading_zeros();
        debug_assert!(shift <= Self::MAX_SHIFT);
        self.range = range.wrapping_shl(shift);
        self.value = value.wrapping_shl(shift);
        self.used = self.used.wrapping_add(shift);
        u32::from(model.update(less_probable))
    }

    #[inline(always)]
    fn commit(self, regs: &mut Window) -> u64 {
        debug_assert!(self.used <= Self::EXTRA);
        let needed = i32::from(regs.bits_needed) + self.used as i32;
        // Discard all shifted-in zeros. The unmasked 40-bit offset still
        // includes the lookahead needed by the next bypass preview.
        let top = self.value >> Self::EXTRA;
        // At most one refill is due. Clear any unconsumed lookahead
        // below the bits that the ordinary reader would have buffered.
        let low = (needed & 31) as u32;
        *regs = Window {
            range: self.range >> Self::ALIGN,
            value: top & (u64::MAX << low),
            bits_needed: low as i8 - 32,
            bytes_read: regs.bytes_read + 4 * usize::from(needed >= 0),
        };
        top
    }
}

// Decode at most eight bypass bins for a short Rice remainder. Store
// the consumed width and decoded value together in one halfword.
const SHORT: [u16; 5 * 256] = {
    // Width 33 always fails the availability check (window <= 32).
    let mut table = [33; 5 * 256];
    let mut i = 0;
    while i < table.len() {
        let preview = i as u8;
        let rice = i >> 8;
        let prefix = preview.leading_ones() as usize;
        let suffix = rice + prefix.saturating_sub(3);
        let width = prefix + 1 + suffix;
        if width <= 8 {
            let code = preview >> (8 - width);
            let base = if prefix <= 3 {
                prefix
            } else {
                2 + (1 << (prefix - 3))
            };
            let low = code & ((1 << suffix) - 1);
            let value = ((base as u8) << rice) + low;
            table[i] = u16::from_le_bytes([width as u8, value]);
        }
        i += 1;
    }
    table
};

// One full refill covers the 31 bits below the arithmetic offset.
const PREVIEW_BITS: u8 = 31;

// A nonempty preview belongs to the current coefficient group. Commit
// it before decoding a longer code or reading any context-coded bin.
#[must_use]
pub(crate) struct BypassPreview {
    word: u32,
    used: u8,
}

impl BypassPreview {
    #[inline(always)]
    pub(crate) fn short_remaining(&mut self, k: u8) -> Option<i32> {
        if self.used == 0 || k > 4 {
            return None;
        }
        // The table entry depends only on its first width bins.
        // Fewer than eight bits can still contain a complete code.
        let bins = self.word.wrapping_shl(self.used.into()) >> (PREVIEW_BITS - 8);
        let [width, value] = SHORT[(usize::from(k) << 8) | usize::from(bins as u8)].to_le_bytes();
        let end = self.used.wrapping_add(width);
        if end > PREVIEW_BITS {
            return None;
        }
        self.used = end;
        Some(i32::from(value))
    }

    // Also accept longer codes on the slow path. A prefix below ten
    // always has a separator, even for extended precision (range <= 22).
    // The largest result with k <= 4 is 2079, well inside 15 bits.
    #[inline(always)]
    fn remainder(&mut self, k: u8) -> Option<i32> {
        debug_assert!(k <= 4);
        let head = self.word.wrapping_shl(u32::from(self.used) + 1);
        let prefix = head.leading_ones();
        let suffix = u32::from(k) + prefix.saturating_sub(3);
        let width = prefix + 1 + suffix;
        if prefix >= 10 || width + u32::from(self.used) > u32::from(PREVIEW_BITS) {
            return None;
        }
        let base = if prefix < 3 {
            prefix << k
        } else {
            (2 << k) + (1 << suffix)
        };
        self.used += width as u8;
        Some((base + ((head >> (32 - width)) & ((1 << suffix) - 1))) as i32)
    }
}

#[derive(Debug, Clone)]
pub struct Decoder<'a> {
    data: &'a [u8],
    regs: Window,
    terminated: bool,
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self> {
        let first = data.first_chunk::<2>().ok_or(Error::Truncated)?;
        let value = u32::from(u16::from_be_bytes(*first));
        if value >= 510 << 7 {
            return Err(Error::InvalidParameter("CABAC initial offset"));
        }
        Ok(Self {
            data,
            regs: Window {
                range: 510,
                value: u64::from(value) << 24,
                bits_needed: -8,
                bytes_read: 2,
            },
            terminated: false,
        })
    }

    pub fn registers(&self) -> Registers {
        // Preserve the byte-at-a-time public trace, including zero low
        // bits and the exact byte cursor where a PCM block would start.
        let r = self.regs;
        let ahead = (-1 - r.bits_needed) / 8;
        let bits_needed = r.bits_needed + ahead * 8;
        Registers {
            range: r.range,
            value: (r.value >> 24) as u32 & (u32::MAX << (8 + bits_needed)),
            bits_needed,
            bytes_read: r.bytes_read - ahead as usize,
        }
    }

    #[inline(always)]
    fn active(&self) -> Result<()> {
        if self.terminated {
            return Err(Error::InvalidParameter("CABAC already terminated"));
        }
        Ok(())
    }

    // At most one byte is required by a single bin. Commit after the
    // refill succeeds, keeping the registers and context in sync on error.
    #[inline(always)]
    fn shift(&mut self, range: u32, value: u64, shift: u32) -> Result<()> {
        // -32..=-1 plus at most 8, or 31 with a full word available.
        let mut needed = self.regs.bits_needed.wrapping_add(shift as i8);
        let mut value = value.wrapping_shl(shift);
        if needed >= 0 {
            let pos = self.regs.bytes_read;
            let tail = &self.data[pos..];
            if let Some(word) = tail.first_chunk::<4>() {
                value |= u64::from(u32::from_be_bytes(*word)).wrapping_shl(needed as u32);
                self.regs.bytes_read = pos.wrapping_add(4);
                needed -= 32;
            } else {
                let byte = *tail.first().ok_or(Error::Truncated)?;
                // A short tail only uses shifts of up to eight bits.
                debug_assert!(needed < 8);
                value |= u64::from(byte).wrapping_shl(24 + needed as u32);
                self.regs.bytes_read = pos.wrapping_add(1);
                needed -= 8;
            }
        }
        self.regs.bits_needed = needed;
        self.regs.range = range;
        self.regs.value = value;
        Ok(())
    }

    #[inline(always)]
    fn renormalize(&mut self, range: u32, value: u64) -> Result<()> {
        // Normalize the selected interval to nine bits. A normalized
        // u32 has 23 leading zeros, including after a termination bin.
        debug_assert!((6..=510).contains(&range));
        let shift = range.leading_zeros().wrapping_sub(23);
        self.shift(range.wrapping_shl(shift), value, shift)
    }

    #[inline(always)]
    pub fn decode_bit(&mut self, ctx: &mut Context) -> Result<bool> {
        self.active()?;
        let r = self.regs;
        let lps = lps_width(r.range, ctx.packed());
        let mps = r.range.wrapping_sub(lps);
        let scaled = u64::from(mps) << 31;
        let less_probable = r.value >= scaled;
        let range = if less_probable { lps } else { mps };
        let value = r.value.wrapping_sub(if less_probable { scaled } else { 0 });
        self.renormalize(range, value)?;
        Ok(ctx.update(less_probable))
    }

    // The first eight nonzero coefficients can have a greater1 flag.
    // Contexts advance 1, 2, 3, 3, ... until a one switches all remaining
    // bins to 0. The first one also implies a single greater2 bin after
    // these flags. Only update the real models once the whole prefix fits.
    #[inline(always)]
    pub(crate) fn greater_flags(
        &mut self,
        contexts: &mut [Context; 4],
        greater2: &mut Context,
        end: usize,
    ) -> Result<(u32, bool, Option<u64>)> {
        debug_assert!((1..=8).contains(&end));
        if end == 1 {
            let first = self.decode_bit(&mut contexts[1])?;
            return Ok((u32::from(first), first && self.decode_bit(greater2)?, None));
        }
        if let Some(mut window) = FlagWindow::new(self) {
            let [mut c0, mut c1, mut c2, mut c3] = *contexts;
            let mut mask = window.read(&mut c1);
            let second = if mask == 0 { &mut c2 } else { &mut c0 };
            mask |= window.read(second) << 1;
            let mut active = if mask == 0 { c3 } else { c0 };
            for i in 2..end {
                let flag = window.read(&mut active);
                if flag != 0 && mask == 0 {
                    c3 = active;
                    active = c0;
                }
                mask |= flag.wrapping_shl(i as u32);
            }
            let mut two = *greater2;
            let greater = mask != 0 && window.read(&mut two) != 0;
            if window.used <= FlagWindow::EXTRA {
                // Even if commit consumes four bytes, new() read eight.
                let top = window.commit(&mut self.regs);
                if mask == 0 {
                    c3 = active;
                } else {
                    c0 = active;
                }
                *contexts = [c0, c1, c2, c3];
                *greater2 = two;
                return Ok((mask, greater, Some(top)));
            }
        }
        let mask = self.greater_flags_serial(contexts, end)?;
        Ok((mask, mask != 0 && self.decode_bit(greater2)?, None))
    }

    #[inline(never)]
    fn greater_flags_serial(&mut self, contexts: &mut [Context; 4], end: usize) -> Result<u32> {
        let mut mask = 0;
        for i in 0..end {
            let index = if mask == 0 { (i + 1).min(3) } else { 0 };
            mask |= u32::from(self.decode_bit(&mut contexts[index])?) << i;
        }
        Ok(mask)
    }

    // All 15 AC flags in a fully surrounded group use one context.
    // Keep the context local until the entire group is known to fit.
    #[inline(always)]
    pub(crate) fn try_repeated_flags(
        &mut self,
        ctx: &mut Context,
        include_dc: bool,
    ) -> Option<u32> {
        let mut window = FlagWindow::new(self)?;
        let mut model = *ctx;
        let mut mask = 0;
        for _ in 0..15 {
            mask = (mask << 1) | window.read(&mut model);
        }
        if include_dc {
            // In an explicitly coded intermediate group with both neighbours
            // present, DC shares the AC context and can be inferred for AC=0.
            let dc = if mask == 0 {
                1
            } else {
                window.read(&mut model)
            };
            mask = (mask << 1) | dc;
        }
        if window.used > FlagWindow::EXTRA {
            return None;
        }
        window.commit(&mut self.regs);
        *ctx = model;
        Some(mask)
    }

    // Mixed contexts are updated in place. Commit before the next
    // bin could exceed the available lookahead. A bad index is left
    // for the ordinary reader, after committing all successful bins.
    #[inline(always)]
    pub(crate) fn significance_prefix(
        &mut self,
        models: &mut super::Contexts,
        contexts: &[u8],
        mut mask: u32,
    ) -> (u32, usize) {
        let mut len = contexts.len();
        // Avoid setting up the extended window for very short prefixes.
        if len < 5 {
            return (mask, len);
        }
        let Some(mut window) = FlagWindow::new(self) else {
            return (mask, len);
        };
        for &idx in contexts.iter().rev() {
            let Ok(model) = models.get_mut(usize::from(idx)) else {
                break;
            };
            mask = (mask << 1) | window.read(model);
            len -= 1;
            if window.used > FlagWindow::EXTRA - FlagWindow::MAX_SHIFT {
                break;
            }
        }
        window.commit(&mut self.regs);
        (mask, len)
    }

    pub fn decode_term_bit(&mut self) -> Result<bool> {
        self.active()?;
        let range = self.regs.range - 2;
        if self.regs.value >= u64::from(range) << 31 {
            self.terminated = true;
            self.regs.range = range;
        } else {
            self.renormalize(range, self.regs.value)?;
        }
        Ok(self.terminated)
    }

    /// A PCM termination bin leaves the byte cursor at the raw samples.
    /// Resume arithmetic decoding after them without reinitializing contexts.
    pub(crate) fn pcm_data(&mut self, len: usize) -> Result<&'a [u8]> {
        if !self.terminated {
            return Err(Error::InvalidParameter("missing PCM termination"));
        }
        let (samples, tail) = self.data[self.registers().bytes_read..]
            .split_at_checked(len)
            .ok_or(Error::Truncated)?;
        *self = Self::new(tail)?;
        Ok(samples)
    }

    pub fn align_bypass(&mut self) -> Result<()> {
        self.active()?;
        if self.regs.value >= 256 << 31 {
            return Err(Error::InvalidParameter("CABAC bypass alignment"));
        }
        self.regs.range = 256;
        Ok(())
    }

    #[inline(always)]
    pub fn decode_bypass(&mut self) -> Result<bool> {
        self.active()?;
        self.shift(self.regs.range, self.regs.value, 1)?;
        let scaled = u64::from(self.regs.range) << 31;
        let bit = self.regs.value >= scaled;
        self.regs.value = self.regs.value.wrapping_sub(if bit { scaled } else { 0 });
        Ok(bit)
    }

    pub fn decode_tu(&mut self, max: u32, ctx: &mut Context) -> Result<u32> {
        for i in 0..max {
            if !self.decode_bit(ctx)? {
                return Ok(i);
            }
        }
        Ok(max)
    }

    #[inline]
    pub fn decode_tu_bypass(&mut self, max: u32) -> Result<u32> {
        for i in 0..max {
            if !self.decode_bypass()? {
                return Ok(i);
            }
        }
        Ok(max)
    }

    #[inline(always)]
    pub fn decode_fl_bypass(&mut self, width: u8) -> Result<u32> {
        if width > 32 {
            return Err(Error::InvalidWidth);
        }
        if width == 0 {
            return Ok(0);
        }
        if width == 1 {
            return self.decode_bypass().map(u32::from);
        }
        // A coefficient group emits 1–16 sign bins at a time. With four
        // refill bytes available a single shift can consume all of them.
        // The largest offset is below 2^40, so even 16 shifts fit in u64.
        if width <= 16 && self.data.len().wrapping_sub(self.regs.bytes_read) >= 4 {
            self.active()?;
            self.shift(self.regs.range, self.regs.value, u32::from(width))?;
            let top = (self.regs.value >> 31) as u32;
            let bins = top / self.regs.range;
            self.regs.value = self
                .regs
                .value
                .wrapping_sub(u64::from(bins.wrapping_mul(self.regs.range)) << 31);
            return Ok(bins);
        }
        self.decode_fl_bypass_tail(width)
    }

    #[inline(never)]
    fn decode_fl_bypass_tail(&mut self, width: u8) -> Result<u32> {
        let mut value = 0;
        let mut width = width;
        // Bypass bins share an unchanged range. Shift in up to a byte,
        // then one quotient gives the bins and the remainder the offset.
        // At EOF finish one bit at a time to preserve the register state
        // of the last successful bin on truncated input.
        while width >= 4 && self.regs.bytes_read < self.data.len() {
            self.active()?;
            let bits = width.min(8);
            self.shift(self.regs.range, self.regs.value, u32::from(bits))?;
            let bins = ((self.regs.value >> 31) as u32) / self.regs.range;
            value = (value << bits) | bins;
            self.regs.value -= u64::from(bins * self.regs.range) << 31;
            width -= bits;
        }
        for _ in 0..width {
            value = (value << 1) | u32::from(self.decode_bypass()?);
        }
        Ok(value)
    }

    // Active CABAC ranges are normalized to 256..=510. For at most eight
    // bypass bins, top < range * 2^8 < 2^17. Rounding the reciprocal
    // up at 32 fractional bits introduces less than 1/32768 error. This
    // cannot reach the next integer, at least 1/range away.
    #[inline(always)]
    fn bypass_quotient(top: u32, range: u32) -> u32 {
        const INV: [u32; 256] = {
            let mut inv = [0; 256];
            let mut i = 0;
            while i < inv.len() {
                inv[i] = (1u64 << 32).div_ceil(256 + i as u64) as u32;
                i += 1;
            }
            inv
        };
        debug_assert!((256..=510).contains(&range) && top < range << 8);
        let inv = INV[usize::from(range as u8)];
        ((u64::from(top) * u64::from(inv)) >> 32) as u32
    }

    // Preview eight bypass bins with a single quotient. The Rice parameter
    // and preview select the consumed width and decoded value.
    // Codes crossing the refill boundary use the original scalar reader.
    #[inline(always)]
    pub(crate) fn short_remaining(&mut self, k: u8) -> Option<i32> {
        if k > 4 || self.terminated {
            return None;
        }
        let bins = Self::bypass_quotient((self.regs.value >> 23) as u32, self.regs.range);
        let [width, value] = SHORT[(usize::from(k) << 8) | usize::from(bins as u8)].to_le_bytes();
        let needed = self.regs.bits_needed.wrapping_add(width as i8);
        if needed >= 0 {
            return None;
        }
        // A width of 33 always failed the refill check above.
        let code = bins >> (8 - width);
        self.regs.value = self
            .regs
            .value
            .wrapping_shl(u32::from(width))
            .wrapping_sub((u64::from(code) * u64::from(self.regs.range)) << 31);
        self.regs.bits_needed = needed;
        Some(i32::from(value))
    }

    // With 31 bypass bins, top < range * 2^31 < 2^40. Rounding the
    // 64-bit reciprocal up adds less than 2^-24 to the quotient, below
    // the smallest gap to the next integer (1/510). Only the high half
    // of the product is needed.
    #[inline(always)]
    fn preview_quotient(top: u64, range: u32) -> u32 {
        const INV: [u64; 256] = {
            let mut table = [0; 256];
            let mut i = 0;
            while i < table.len() {
                table[i] = (1u128 << 64).div_ceil(256 + i as u128) as u64;
                i += 1;
            }
            table
        };
        debug_assert!((256..=510).contains(&range) && top < u64::from(range) << PREVIEW_BITS);
        ((u128::from(top) * u128::from(INV[usize::from(range as u8)])) >> 64) as u32
    }

    #[inline(always)]
    fn preview_word(&self) -> Option<u32> {
        // Both targets have a native multiply-high instruction.
        let r = self.regs;
        if self.terminated || !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            return None;
        }
        let next = self.data[r.bytes_read..].first_chunk::<4>()?;
        let extra = u64::from(u32::from_be_bytes(*next)) >> (-r.bits_needed);
        Some(Self::preview_quotient(r.value | extra, r.range))
    }

    // Signs and remaining levels share a fixed arithmetic range. Read
    // ahead without moving the cursor. On a short tail use the ordinary
    // decoder so truncation preserves the last successfully decoded bin.
    #[inline(always)]
    pub(crate) fn preview_signs(
        &mut self,
        n: u8,
        top: Option<u64>,
    ) -> Result<(u32, BypassPreview)> {
        debug_assert!((1..=16).contains(&n));
        // Bypass alignment can change the range between the last flag and
        // the signs, so compute the quotient only now.
        let word = match top {
            Some(value) if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) => {
                let word = Self::preview_quotient(value, self.regs.range);
                debug_assert_eq!(Some(word), self.preview_word());
                Some(word)
            }
            _ => self.preview_word(),
        };
        if let Some(word) = word {
            return Ok((word >> (PREVIEW_BITS - n), BypassPreview { word, used: n }));
        }
        Ok((
            self.decode_fl_bypass(n)?,
            BypassPreview { word: 0, used: 0 },
        ))
    }

    // A group can outlive its first window. Try a complete longer code
    // in place, then restart at the same code after committing the prefix.
    // On None the caller can immediately resume ordinary bin decoding.
    #[inline(always)]
    pub(crate) fn resume_remaining(
        &mut self,
        preview: &mut BypassPreview,
        k: u8,
    ) -> Result<Option<i32>> {
        if k <= 4 && preview.used != 0 {
            if let Some(value) = preview.remainder(k) {
                return Ok(Some(value));
            }
        }
        self.commit_preview(preview)?;
        if k <= 4 {
            if let Some(word) = self.preview_word() {
                preview.word = word;
                return Ok(preview.remainder(k));
            }
        }
        Ok(None)
    }

    #[inline(always)]
    pub(crate) fn commit_preview(&mut self, preview: &mut BypassPreview) -> Result<()> {
        if preview.used != 0 {
            let code = preview.word >> (PREVIEW_BITS - preview.used);
            self.shift(self.regs.range, self.regs.value, u32::from(preview.used))?;
            // Both terms are taken modulo 2^64. Their difference is
            // nonnegative and below range * 2^31, even on a refill.
            let scaled = (u64::from(code) * u64::from(self.regs.range)) << 31;
            self.regs.value = self.regs.value.wrapping_sub(scaled);
            preview.used = 0;
        }
        Ok(())
    }

    /// Truncated Rice for coefficient decoding with cTRMax = 4 << k.
    pub fn decode_tr_bypass(&mut self, k: u8) -> Result<u32> {
        if k > 29 {
            return Err(Error::InvalidWidth);
        }
        let prefix = self.decode_tu_bypass(4)?;
        if prefix == 4 {
            return Ok(4 << k);
        }
        Ok((prefix << k) | self.decode_fl_bypass(k)?)
    }

    pub fn decode_egk_bypass(&mut self, mut k: u8) -> Result<u32> {
        if k > 31 {
            return Err(Error::InvalidWidth);
        }
        let mut base = 0u32;
        while self.decode_bypass()? {
            if k == 31 {
                return Err(Error::GolombOverflow);
            }
            base += 1 << k;
            k += 1;
        }
        Ok(base + self.decode_fl_bypass(k)?)
    }
}
