// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: HEVC interpolation tables from motion.cc, packed 8/10-bit MC.
//! Packed 8/10-bit motion compensation with 14-bit internal precision.

use crate::Kernels;

pub const LUMA: [[i32; 8]; 4] = [
    [0, 0, 0, 64, 0, 0, 0, 0],
    [-1, 4, -10, 58, 17, -5, 1, 0],
    [-1, 4, -11, 40, 40, -11, 4, -1],
    [0, 1, -5, 17, 58, -10, 4, -1],
];
pub const CHROMA: [[i32; 4]; 8] = [
    [0, 64, 0, 0],
    [-2, 58, 10, -2],
    [-4, 54, 16, -2],
    [-6, 46, 28, -4],
    [-4, 36, 36, -4],
    [-4, 28, 46, -6],
    [-2, 16, 54, -4],
    [-2, 10, 58, -2],
];

/// Top left in quarter (luma) or eighth (chroma) sample units.
#[derive(Clone, Copy, Default)]
pub struct Source<'a> {
    pub bytes: &'a [u8],
    pub stride: usize,
    pub origin: [i32; 2],
}

/// Apply (a*w0 + b*w1 + bias) >> shift, then clip to the output depth.
#[derive(Clone, Copy)]
pub struct Block {
    pub luma: bool,
    pub size: [usize; 2],
    pub weights: [i32; 2],
    pub bias: i32,
    pub shift: u8,
}

impl Kernels {
    /// Resolve one or two predictors. Reject edges, unsupported widths and
    /// CPUs before writing anything. Workspace can be reused by the wide path.
    #[inline]
    pub fn predict8(
        self,
        block: Block,
        sources: &[Source<'_>],
        dst: &mut [u8],
        stride: usize,
        workspace: &mut [i32],
    ) -> bool {
        self.predict_packed::<false>(block, sources, dst, stride, workspace)
    }

    /// For TEN, source and destination are little-endian 10-bit samples
    /// in 16-bit words. Both strides are in samples, including for TEN.
    #[inline]
    pub fn predict_packed<const TEN: bool>(
        self,
        block: Block,
        sources: &[Source<'_>],
        dst: &mut [u8],
        stride: usize,
        workspace: &mut [i32],
    ) -> bool {
        self.predict_impl::<TEN, false>(block, sources, dst, stride, workspace)
    }

    /// Sources contain all rows without the display guard. Any extra
    /// samples at the right of each row repeat the last coded sample.
    /// Extend the requested rectangle at picture boundaries when enough
    /// scratch is available. The original interior-only API stays strict.
    #[inline]
    pub fn predict_plane<const TEN: bool>(
        self,
        block: Block,
        sources: &[Source<'_>],
        dst: &mut [u8],
        stride: usize,
        workspace: &mut [i32],
    ) -> bool {
        self.predict_impl::<TEN, true>(block, sources, dst, stride, workspace)
    }

    #[inline]
    fn predict_impl<const TEN: bool, const EXTEND: bool>(
        self,
        block: Block,
        sources: &[Source<'_>],
        dst: &mut [u8],
        stride: usize,
        workspace: &mut [i32],
    ) -> bool {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        {
            packed::predict::<TEN, EXTEND>(self, block, sources, dst, stride, workspace)
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        )))]
        {
            let _ = (block, sources, dst, stride, workspace);
            false
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod neon;

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
mod packed {
    use super::*;

    impl Block {
        #[inline]
        pub(super) fn unweighted<const TEN: bool>(self, bi: bool) -> bool {
            // Explicit weights can still specify an identity operation.
            let base = if TEN { 4 } else { 6 } + u8::from(bi);
            self.shift >= base
                && self.bias == (1 << (self.shift - 1))
                && self.weights[0] == (1 << (self.shift - base))
                && (!bi || self.weights[1] == self.weights[0])
        }
    }

    #[derive(Default, Clone, Copy)]
    pub(super) struct Input<'a> {
        pub(super) pixels: &'a [u8],
        pub(super) stride: usize,
        pub(super) fx: usize,
        pub(super) fy: usize,
    }

    // Copy each interior run once. Replicate the closest complete sample
    // on either side, including rectangles lying wholly outside the image.
    #[inline(never)]
    fn extend<const B: usize>(
        src: Source<'_>,
        x: i32,
        y: i32,
        out: &mut [u8],
        span: usize,
    ) -> bool {
        if src.stride == 0 || src.stride > src.bytes.len() / B {
            return false;
        }
        let pitch = src.stride * B;
        if src.bytes.len() % pitch != 0 {
            return false;
        }
        let last = src.bytes.len() / pitch - 1;
        let left = (x.saturating_neg().max(0) as usize).min(span);
        let start = (x.max(0) as usize).min(src.stride);
        let copied = (src.stride - start).min(span - left);
        for (i, row) in out.chunks_exact_mut(span * B).enumerate() {
            let sy = (y.saturating_add(i as i32).max(0) as usize).min(last);
            let source = &src.bytes[sy * pitch..][..pitch];
            let (prefix, rest) = row.split_at_mut(left * B);
            let (middle, suffix) = rest.split_at_mut(copied * B);
            for v in prefix.chunks_exact_mut(B) {
                v.copy_from_slice(&source[..B]);
            }
            middle.copy_from_slice(&source[start * B..][..copied * B]);
            for v in suffix.chunks_exact_mut(B) {
                v.copy_from_slice(&source[pitch - B..]);
            }
        }
        true
    }

    // Each eight-sample window is wholly contained in a row. Overlap
    // the last vector for width 12. Width four has its own short accesses.
    // Keep the body in the x86 target-feature function. A callback here can
    // lose SSSE3 on Rust 1.85 and call a helper for every byte shuffle.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    pub(super) fn columns(w: usize) -> impl Iterator<Item = usize> {
        let last = w.saturating_sub(8);
        (0..last).step_by(8).chain(std::iter::once(last))
    }

    // On AArch64 the callback inlines. Keep the simple increment and
    // single tail there: a chained iterator slows down the NEON filters.
    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    pub(super) fn columns(w: usize, mut f: impl FnMut(usize)) {
        let last = w.saturating_sub(8);
        let mut x = 0;
        while x < last {
            f(x);
            x += 8;
        }
        f(last);
    }

    #[inline]
    pub(super) fn predict<const TEN: bool, const EXTEND: bool>(
        kernels: Kernels,
        block: Block,
        sources: &[Source<'_>],
        dst: &mut [u8],
        stride: usize,
        workspace: &mut [i32],
    ) -> bool {
        let [w, h] = block.size;
        let bytes = if TEN { 2 } else { 1 };
        if kernels.level() == crate::Acceleration::Scalar
            || !(4..=64).contains(&w)
            || w % 4 != 0
            || !(1..=64).contains(&h)
            || !(1..=2).contains(&sources.len())
            || stride < w
            || dst.len() / bytes < w
            || (h - 1)
                .checked_mul(stride)
                .is_none_or(|last| last > dst.len() / bytes - w)
            || workspace.len() < w * (3 * h + 7) / 2
            || block.shift > 14
            || !block.weights.iter().all(|v| (-255..=255).contains(v))
            || block.bias.unsigned_abs() > 1 << 24
        {
            return false;
        }
        let (bits, extra) = if block.luma { (2, 7) } else { (3, 3) };
        let mask = (1 << bits) - 1;
        // Signed 16-bit prediction buffers occupy the first half of the
        // decoder's i32 workspace at most. The tail can hold two 71×71
        // windows even with two bytes per sample, without an allocation.
        let (workspace, mut edges) = workspace.split_at_mut(w * (3 * h + 7) / 2);
        let mut inputs = [Input::default(); 2];
        for (src, input) in sources.iter().zip(&mut inputs) {
            let [dx, dy] = src.origin;
            let (fx, fy) = ((dx & mask) as usize, (dy & mask) as usize);
            let x = (dx >> bits) - if fx != 0 { extra / 2 } else { 0 };
            let y = (dy >> bits) - if fy != 0 { extra / 2 } else { 0 };
            let span = w + if fx != 0 { extra as usize } else { 0 };
            let rows = h + if fy != 0 { extra as usize } else { 0 };
            if x < 0
                || y < 0
                || src.stride < x as usize + span
                || (y as usize + rows)
                    .checked_mul(src.stride)
                    .is_none_or(|end| end > src.bytes.len() / bytes)
            {
                if !EXTEND {
                    return false;
                }
                // All supported widths and tap counts fit a 71×71 window.
                let size = span * rows * bytes;
                let Some((buffer, rest)) = edges.split_at_mut_checked(size.div_ceil(4)) else {
                    return false;
                };
                edges = rest;
                // SAFETY: i32 and u8 have no invalid bit patterns or
                // padding. This tail is disjoint from both the filter
                // scratch and any previous source's extended rectangle.
                let (_, raw, _) = unsafe { buffer.align_to_mut::<u8>() };
                let pixels = &mut raw[..size];
                let ok = if TEN {
                    extend::<2>(*src, x, y, pixels, span)
                } else {
                    extend::<1>(*src, x, y, pixels, span)
                };
                if !ok {
                    return false;
                }
                *input = Input {
                    pixels,
                    stride: span * bytes,
                    fx,
                    fy,
                };
                continue;
            }
            *input = Input {
                pixels: &src.bytes[(y as usize * src.stride + x as usize) * bytes..],
                stride: src.stride * bytes,
                fx,
                fy,
            };
        }
        let stride = stride.wrapping_mul(bytes);
        let inputs = &inputs[..sources.len()];
        // SAFETY: a non-scalar Kernels value guarantees the corresponding
        // features on this architecture. All source, output and scratch
        // spans were checked above. Each initialized i32 gives two i16
        // words with no invalid bit patterns, exclusively borrowed here.
        unsafe {
            let (_, words, _) = workspace.align_to_mut::<i16>();
            #[cfg(target_arch = "x86_64")]
            super::x86::predict::<TEN>(
                block,
                inputs,
                dst,
                stride,
                words,
                kernels.level() == crate::Acceleration::Avx2,
            );
            #[cfg(target_arch = "aarch64")]
            super::neon::predict::<TEN>(block, inputs, dst, stride, words);
        }
        true
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::packed::{columns, Input};
    use super::*;
    use std::arch::x86_64::*;

    #[inline]
    pub(super) unsafe fn predict<const TEN: bool>(
        block: Block,
        inputs: &[Input<'_>],
        dst: &mut [u8],
        stride: usize,
        words: &mut [i16],
        avx2: bool,
    ) {
        let [w, h] = block.size;
        let bytes = if TEN { 2 } else { 1 };
        // SAFETY: packed::predict validates the windows and the CPU.
        unsafe {
            if !TEN
                && w == h
                && w <= 8
                && inputs.len() == 1
                && (inputs[0].fx != 0 || inputs[0].fy != 0)
                && block.unweighted::<false>(false)
            {
                match (block.luma, w) {
                    (true, 8) => return single_square::<8, 8>(inputs[0], dst, stride, &LUMA),
                    (false, 4) => return single_square::<4, 4>(inputs[0], dst, stride, &CHROMA),
                    (false, 8) => return single_square::<8, 4>(inputs[0], dst, stride, &CHROMA),
                    _ => {}
                }
            }
            if inputs.len() == 2
                && block.unweighted::<TEN>(true)
                && inputs.iter().all(|p| p.fx == 0 && p.fy == 0)
            {
                // Dispatch once per block. A constant row length lets AVX2
                // average one to four vectors without an inner width loop.
                match (avx2, w * bytes) {
                    (true, 32) => average_wide::<TEN, 32>(inputs, dst, stride, h),
                    (true, 64) => average_wide::<TEN, 64>(inputs, dst, stride, h),
                    (true, 96) if TEN => average_wide::<TEN, 96>(inputs, dst, stride, h),
                    (true, 128) if TEN => average_wide::<TEN, 128>(inputs, dst, stride, h),
                    _ => average::<TEN>(inputs, dst, stride, w * bytes, h),
                }
                return;
            }
            let (a, rest) = words.split_at_mut(w * h);
            let (b, tmp) = rest.split_at_mut(w * h);
            for (input, out) in inputs.iter().zip([&mut *a, &mut *b]) {
                if avx2 && w % 16 == 0 {
                    if block.luma {
                        wide::<TEN, 8>(*input, w, out, tmp, &LUMA);
                    } else {
                        wide::<TEN, 4>(*input, w, out, tmp, &CHROMA);
                    }
                } else {
                    // A four- or eight-column row fits in one SSE vector.
                    // Specialize both passes and the writeback so neither
                    // needs a width loop or a tail decision for small blocks.
                    match (block.luma, w) {
                        (true, 4) => filter::<TEN, 8, 4>(input, w, out, tmp, &LUMA),
                        (true, 8) => filter::<TEN, 8, 8>(input, w, out, tmp, &LUMA),
                        (false, 4) => filter::<TEN, 4, 4>(input, w, out, tmp, &CHROMA),
                        (false, 8) => filter::<TEN, 4, 8>(input, w, out, tmp, &CHROMA),
                        (true, _) => filter::<TEN, 8, 0>(input, w, out, tmp, &LUMA),
                        (false, _) => filter::<TEN, 4, 0>(input, w, out, tmp, &CHROMA),
                    }
                }
            }
            let bi = inputs.len() == 2;
            if avx2 && w % 16 == 0 && block.unweighted::<TEN>(bi) {
                put_wide::<TEN>(block, a, b, bi, dst, stride);
            } else {
                match w {
                    4 => put::<TEN, 4>(block, a, b, bi, dst, stride),
                    8 => put::<TEN, 8>(block, a, b, bi, dst, stride),
                    _ => put::<TEN, 0>(block, a, b, bi, dst, stride),
                }
            }
        }
    }

    // One identity-weighted 8-bit predictor can be rounded in place. All
    // one-axis sums fit i16 (-6120..=22440). Keep the vertical dot product at i32 until
    // its final rounding so overshoot between the passes is never clipped.
    #[target_feature(enable = "sse4.1")]
    unsafe fn single_square<const W: usize, const N: usize>(
        input: Input<'_>,
        dst: &mut [u8],
        stride: usize,
        taps: &[[i32; N]],
    ) {
        let Input {
            pixels,
            stride: pitch,
            fx,
            fy,
        } = input;
        // SAFETY: the caller selects W = 4 or 8 and square output. The
        // checked source window has N-1 extra samples on each filtered
        // axis. A four-column load/store never reads an adjacent byte.
        unsafe {
            let weights = &taps[if fx != 0 { fx } else { fy }];
            let pairs: [_; 4] = std::array::from_fn(|j| {
                let k = 2 * j % N;
                _mm_set1_epi16(((weights[k] & 255) | (weights[k + 1] << 8)) as i16)
            });
            let mut store = |y: usize, v: __m128i| {
                let p = dst.as_mut_ptr().add(y.wrapping_mul(stride)).cast();
                let bytes = _mm_packus_epi16(v, v);
                if W == 4 {
                    _mm_storeu_si32(p, bytes);
                } else {
                    _mm_storel_epi64(p.cast(), bytes);
                }
            };
            let row = |y: usize, step: usize| {
                let base = pixels.as_ptr().add(y.wrapping_mul(pitch));
                let read = |k: usize| {
                    let p = base.add(k.wrapping_mul(step)).cast();
                    if W == 4 {
                        _mm_loadu_si32(p)
                    } else {
                        _mm_loadl_epi64(p.cast())
                    }
                };
                let mut s = _mm_setzero_si128();
                for (j, &c) in pairs[..N / 2].iter().enumerate() {
                    let p = _mm_unpacklo_epi8(read(2 * j), read(2 * j + 1));
                    s = _mm_add_epi16(s, _mm_maddubs_epi16(p, c));
                }
                s
            };
            if fx == 0 || fy == 0 {
                // PMULHRSW with 512 computes (sum + 32) >> 6.
                let step = if fx == 0 { pitch } else { 1 };
                for y in 0..W {
                    store(y, _mm_mulhrs_epi16(row(y, step), _mm_set1_epi16(512)));
                }
                return;
            }
            // Combine the two six-bit shifts with one final rounding.
            let mut rows = [_mm_setzero_si128(); 15];
            for (y, slot) in rows[..W + N - 1].iter_mut().enumerate() {
                *slot = row(y, 1);
            }
            let vertical: [_; 4] = std::array::from_fn(|j| {
                let k = 2 * j % N;
                _mm_set1_epi32((taps[fy][k] & 65535) | (taps[fy][k + 1] << 16))
            });
            for y in 0..W {
                let mut lo = _mm_set1_epi32(2048);
                let mut hi = lo;
                for (j, &c) in vertical[..N / 2].iter().enumerate() {
                    let a = rows[y + 2 * j];
                    let b = rows[y + 2 * j + 1];
                    lo = _mm_add_epi32(lo, _mm_madd_epi16(_mm_unpacklo_epi16(a, b), c));
                    if W == 8 {
                        hi = _mm_add_epi32(hi, _mm_madd_epi16(_mm_unpackhi_epi16(a, b), c));
                    }
                }
                store(
                    y,
                    _mm_packs_epi32(_mm_srai_epi32::<12>(lo), _mm_srai_epi32::<12>(hi)),
                );
            }
        }
    }

    // A 16-column block fits one AVX2 register of signed prediction samples.
    // The two 128-bit lanes retain their original ordering throughout both
    // passes. For bytes, interleave the even and odd output columns.
    #[target_feature(enable = "avx2")]
    unsafe fn wide<const TEN: bool, const N: usize>(
        input: Input<'_>,
        w: usize,
        out: &mut [i16],
        tmp: &mut [i16],
        taps: &[[i32; N]],
    ) {
        let Input {
            pixels,
            stride,
            fx,
            fy,
        } = input;
        let both = fx != 0 && fy != 0;
        let first = if both {
            &mut tmp[..out.len() + (N - 1) * w]
        } else {
            &mut *out
        };
        // SAFETY: predict checked the complete source and scratch windows.
        // Width is a multiple of 16. All accesses use unaligned operations.
        unsafe {
            let centre = _mm256_set1_epi16(8192);
            let bytes = if TEN { 2 } else { 1 };
            let step = if fx != 0 { bytes } else { stride };
            let weights = &taps[if fx != 0 { fx } else { fy }];
            let pairs: [_; 4] = std::array::from_fn(|j| {
                let k = 2 * j % N;
                if TEN {
                    _mm256_set1_epi32((weights[k] & 65535) | (weights[k + 1] << 16))
                } else {
                    _mm256_set1_epi16(((weights[k] & 255) | (weights[k + 1] << 8)) as i16)
                }
            });
            for (y, row) in first.chunks_exact_mut(w).enumerate() {
                let base = pixels.as_ptr().add(y.wrapping_mul(stride));
                if !TEN && fx != 0 && w % 32 == 0 {
                    // Adjacent tap pairs from 32 source bytes produce 16 even
                    // columns. The same window one byte later gives 16 odd
                    // columns. Interleave and restore raster order across the
                    // AVX2 lane boundary before the optional vertical pass.
                    // The last odd load ends at column w + N - 2.
                    for (x, chunk) in row.chunks_exact_mut(32).enumerate() {
                        let src = base.add(x * 32);
                        let mut even = _mm256_setzero_si256();
                        let mut odd = even;
                        for (j, &c) in pairs[..N / 2].iter().enumerate() {
                            let p = src.add(2 * j);
                            let a = _mm256_loadu_si256(p.cast());
                            let b = _mm256_loadu_si256(p.add(1).cast());
                            even = _mm256_add_epi16(even, _mm256_maddubs_epi16(a, c));
                            odd = _mm256_add_epi16(odd, _mm256_maddubs_epi16(b, c));
                        }
                        let lo = _mm256_unpacklo_epi16(even, odd);
                        let hi = _mm256_unpackhi_epi16(even, odd);
                        let a = _mm256_permute2x128_si256::<0x20>(lo, hi);
                        let b = _mm256_permute2x128_si256::<0x31>(lo, hi);
                        let out = chunk.as_mut_ptr();
                        _mm256_storeu_si256(out.cast(), _mm256_sub_epi16(a, centre));
                        _mm256_storeu_si256(out.add(16).cast(), _mm256_sub_epi16(b, centre));
                    }
                    continue;
                }
                for (x, chunk) in row.chunks_exact_mut(16).enumerate() {
                    let src = base.add(x * 16 * bytes);
                    let read = |i: usize| src.add(i.wrapping_mul(step));
                    let sum = if fx == 0 && fy == 0 {
                        if TEN {
                            _mm256_slli_epi16::<4>(_mm256_loadu_si256(src.cast()))
                        } else {
                            _mm256_slli_epi16::<6>(_mm256_cvtepu8_epi16(_mm_loadu_si128(
                                src.cast(),
                            )))
                        }
                    } else if TEN && fx != 0 {
                        // Horizontal tap pairs are consecutive words in memory.
                        // Compute even and odd output columns separately, then
                        // interleave the packed words within each 128-bit lane.
                        let mut even = _mm256_setzero_si256();
                        let mut odd = even;
                        for (j, &c) in pairs[..N / 2].iter().enumerate() {
                            let a = _mm256_loadu_si256(read(2 * j).cast());
                            let b = _mm256_loadu_si256(read(2 * j + 1).cast());
                            even = _mm256_add_epi32(even, _mm256_madd_epi16(a, c));
                            odd = _mm256_add_epi32(odd, _mm256_madd_epi16(b, c));
                        }
                        let order =
                            _mm_setr_epi8(0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15);
                        let v = _mm256_packs_epi32(
                            _mm256_srai_epi32::<2>(even),
                            _mm256_srai_epi32::<2>(odd),
                        );
                        _mm256_shuffle_epi8(v, _mm256_broadcastsi128_si256(order))
                    } else if TEN {
                        let mut lo = _mm256_setzero_si256();
                        let mut hi = lo;
                        for (j, &c) in pairs[..N / 2].iter().enumerate() {
                            let a = _mm256_loadu_si256(read(2 * j).cast());
                            let b = _mm256_loadu_si256(read(2 * j + 1).cast());
                            lo = _mm256_add_epi32(
                                lo,
                                _mm256_madd_epi16(_mm256_unpacklo_epi16(a, b), c),
                            );
                            hi = _mm256_add_epi32(
                                hi,
                                _mm256_madd_epi16(_mm256_unpackhi_epi16(a, b), c),
                            );
                        }
                        _mm256_packs_epi32(_mm256_srai_epi32::<2>(lo), _mm256_srai_epi32::<2>(hi))
                    } else if fx != 0 {
                        // Consecutive pixels already form the two taps of
                        // one maddubs pair. Offset the second load by one
                        // for the odd outputs and interleave only once.
                        let mut even = _mm_setzero_si128();
                        let mut odd = even;
                        for (j, &c) in pairs[..N / 2].iter().enumerate() {
                            let c = _mm256_castsi256_si128(c);
                            let a = _mm_loadu_si128(read(2 * j).cast());
                            let b = _mm_loadu_si128(read(2 * j + 1).cast());
                            even = _mm_add_epi16(even, _mm_maddubs_epi16(a, c));
                            odd = _mm_add_epi16(odd, _mm_maddubs_epi16(b, c));
                        }
                        _mm256_set_m128i(
                            _mm_unpackhi_epi16(even, odd),
                            _mm_unpacklo_epi16(even, odd),
                        )
                    } else {
                        let mut sum = _mm256_setzero_si256();
                        for (j, &c) in pairs[..N / 2].iter().enumerate() {
                            let a = _mm_loadu_si128(read(2 * j).cast());
                            let b = _mm_loadu_si128(read(2 * j + 1).cast());
                            let v =
                                _mm256_set_m128i(_mm_unpackhi_epi8(a, b), _mm_unpacklo_epi8(a, b));
                            sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16(v, c));
                        }
                        sum
                    };
                    _mm256_storeu_si256(chunk.as_mut_ptr().cast(), _mm256_sub_epi16(sum, centre));
                }
            }
            if !both {
                return;
            }
            let pairs: [_; 4] = std::array::from_fn(|j| {
                let k = 2 * j % N;
                _mm256_set1_epi32((taps[fy][k] & 65535) | (taps[fy][k + 1] << 16))
            });
            for (i, chunk) in out.chunks_exact_mut(16).enumerate() {
                let p = tmp.as_ptr().add(i * 16);
                let read = |j: usize| _mm256_loadu_si256(p.add(j.wrapping_mul(w)).cast());
                let mut lo = _mm256_setzero_si256();
                let mut hi = lo;
                for (j, &c) in pairs[..N / 2].iter().enumerate() {
                    let (a, b) = (read(2 * j), read(2 * j + 1));
                    lo = _mm256_add_epi32(lo, _mm256_madd_epi16(_mm256_unpacklo_epi16(a, b), c));
                    hi = _mm256_add_epi32(hi, _mm256_madd_epi16(_mm256_unpackhi_epi16(a, b), c));
                }
                let v = _mm256_packs_epi32(_mm256_srai_epi32::<6>(lo), _mm256_srai_epi32::<6>(hi));
                _mm256_storeu_si256(chunk.as_mut_ptr().cast(), v);
            }
        }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn put_wide<const TEN: bool>(
        block: Block,
        a: &[i16],
        b: &[i16],
        bi: bool,
        dst: &mut [u8],
        stride: usize,
    ) {
        let [w, h] = block.size;
        let shift = if TEN { 4 } else { 6 } + i32::from(bi);
        // SAFETY: unweighted blocks only. Both packed lists are allocated
        // for w*h samples. Write 16 bytes or 16 words per vector.
        unsafe {
            let round = _mm256_set1_epi16(1 << (shift - 1));
            let centre = _mm256_set1_epi16(if TEN { 512 } else { 128 });
            let shift = _mm_cvtsi32_si128(shift);
            for y in 0..h {
                let d = dst.as_mut_ptr().add(y.wrapping_mul(stride));
                for x in (0..w).step_by(16) {
                    let i = y.wrapping_mul(w).wrapping_add(x);
                    let mut sum = _mm256_loadu_si256(a.as_ptr().add(i).cast());
                    if bi {
                        sum = _mm256_adds_epi16(sum, _mm256_loadu_si256(b.as_ptr().add(i).cast()));
                    }
                    let v = _mm256_add_epi16(
                        _mm256_sra_epi16(_mm256_adds_epi16(sum, round), shift),
                        centre,
                    );
                    if TEN {
                        let v = _mm256_min_epi16(
                            _mm256_max_epi16(v, _mm256_setzero_si256()),
                            _mm256_set1_epi16(1023),
                        );
                        _mm256_storeu_si256(d.add(2 * x).cast(), v);
                    } else {
                        _mm_storeu_si128(
                            d.add(x).cast(),
                            _mm_packus_epi16(
                                _mm256_castsi256_si128(v),
                                _mm256_extracti128_si256::<1>(v),
                            ),
                        );
                    }
                }
            }
        }
    }

    // SAFETY: called under AVX2 dispatch with both source rectangles
    // and the matching output span checked. Width in bytes is 32, 64,
    // 96 or 128, so no scalar tail or overread is necessary.
    #[target_feature(enable = "avx2")]
    unsafe fn average_wide<const TEN: bool, const WIDTH: usize>(
        inputs: &[Input<'_>],
        dst: &mut [u8],
        stride: usize,
        h: usize,
    ) {
        unsafe {
            for y in 0..h {
                let a = inputs[0]
                    .pixels
                    .as_ptr()
                    .add(y.wrapping_mul(inputs[0].stride));
                let b = inputs[1]
                    .pixels
                    .as_ptr()
                    .add(y.wrapping_mul(inputs[1].stride));
                let d = dst.as_mut_ptr().add(y.wrapping_mul(stride));
                for x in (0..WIDTH).step_by(32) {
                    let a = _mm256_loadu_si256(a.add(x).cast());
                    let b = _mm256_loadu_si256(b.add(x).cast());
                    let v = if TEN {
                        _mm256_avg_epu16(a, b)
                    } else {
                        _mm256_avg_epu8(a, b)
                    };
                    _mm256_storeu_si256(d.add(x).cast(), v);
                }
            }
        }
    }

    // Integer bi-prediction cancels the fractional bits. Average
    // directly from both reference planes without touching the workspace.
    #[target_feature(enable = "sse4.1")]
    unsafe fn average<const TEN: bool>(
        inputs: &[Input<'_>],
        dst: &mut [u8],
        stride: usize,
        w: usize,
        h: usize,
    ) {
        // SAFETY: predict validated both w by h source windows and the
        // destination. Load and store only the remaining 16, 8 or 4 bytes.
        unsafe {
            let avg = |a, b| {
                if TEN {
                    _mm_avg_epu16(a, b)
                } else {
                    _mm_avg_epu8(a, b)
                }
            };
            for y in 0..h {
                let a = inputs[0]
                    .pixels
                    .as_ptr()
                    .add(y.wrapping_mul(inputs[0].stride));
                let b = inputs[1]
                    .pixels
                    .as_ptr()
                    .add(y.wrapping_mul(inputs[1].stride));
                let d = dst.as_mut_ptr().add(y.wrapping_mul(stride));
                let mut x = 0;
                while x + 16 <= w {
                    let v = avg(
                        _mm_loadu_si128(a.add(x).cast()),
                        _mm_loadu_si128(b.add(x).cast()),
                    );
                    _mm_storeu_si128(d.add(x).cast(), v);
                    x += 16;
                }
                if w & 8 != 0 {
                    let v = avg(
                        _mm_loadl_epi64(a.add(x).cast()),
                        _mm_loadl_epi64(b.add(x).cast()),
                    );
                    _mm_storel_epi64(d.add(x).cast(), v);
                    x += 8;
                }
                if w & 4 != 0 {
                    let v = avg(_mm_loadu_si32(a.add(x)), _mm_loadu_si32(b.add(x)));
                    _mm_storeu_si32(d.add(x), v);
                }
            }
        }
    }

    #[target_feature(enable = "sse4.1")]
    unsafe fn filter<const TEN: bool, const N: usize, const WIDTH: usize>(
        input: &Input<'_>,
        w: usize,
        out: &mut [i16],
        tmp: &mut [i16],
        taps: &[[i32; N]],
    ) {
        assert!(WIDTH == 0 || WIDTH == w);
        let Input {
            pixels,
            stride,
            fx,
            fy,
        } = *input;
        let both = fx != 0 && fy != 0;
        let first = if both {
            &mut tmp[..out.len() + (N - 1) * w]
        } else {
            &mut *out
        };
        // Centre before narrowing. Uncentred half-pel in both directions
        // can reach 33150. With samples centred on 128 the maximum absolute
        // value is 128*112*112/64 = 25088, including negative filter lobes.
        // SAFETY: predict checked the source rectangle including all taps
        // and reserved two w*h outputs and w*(h+N-1) temporary words.
        unsafe {
            let centre = _mm_set1_epi16(8192);
            let step = if fx != 0 { 1 } else { stride };
            let weights = &taps[if fx != 0 { fx } else { fy }];
            let pairs: [_; 4] = std::array::from_fn(|j| {
                let k = 2 * j % N;
                _mm_set1_epi16(((weights[k] & 255) | (weights[k + 1] << 8)) as i16)
            });
            let word_pairs: [_; 4] = std::array::from_fn(|j| {
                let k = 2 * j % N;
                _mm_set1_epi32((weights[k] & 65535) | (weights[k + 1] << 16))
            });
            for (y, row) in first.chunks_exact_mut(w).enumerate() {
                let base = pixels.as_ptr().add(y.wrapping_mul(stride));
                for x in columns(w) {
                    let read = |i| {
                        let p = base.add(x.wrapping_add(i));
                        if w == 4 {
                            _mm_loadu_si32(p.cast())
                        } else {
                            _mm_loadl_epi64(p.cast())
                        }
                    };
                    let mut sum = _mm_setzero_si128();
                    if TEN {
                        let read = |offset: usize| {
                            let p = base.add((2 * x).wrapping_add(offset)).cast();
                            if w == 4 {
                                _mm_loadl_epi64(p)
                            } else {
                                _mm_loadu_si128(p)
                            }
                        };
                        if fx == 0 && fy == 0 {
                            sum = _mm_slli_epi16::<4>(read(0));
                        } else if fx != 0 {
                            // As in the wide path, use adjacent horizontal
                            // words directly as multiply-add pairs. For four
                            // columns read() zeroes the high four words.
                            let mut even = _mm_setzero_si128();
                            let mut odd = even;
                            for (j, &c) in word_pairs[..N / 2].iter().enumerate() {
                                even = _mm_add_epi32(even, _mm_madd_epi16(read(4 * j), c));
                                odd = _mm_add_epi32(odd, _mm_madd_epi16(read(4 * j + 2), c));
                            }
                            let v = _mm_packs_epi32(
                                _mm_srai_epi32::<2>(even),
                                _mm_srai_epi32::<2>(odd),
                            );
                            sum = _mm_shuffle_epi8(
                                v,
                                _mm_setr_epi8(0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15),
                            );
                        } else {
                            let step = stride;
                            let mut lo = _mm_setzero_si128();
                            let mut hi = lo;
                            for (j, &c) in word_pairs[..N / 2].iter().enumerate() {
                                let a = read((2 * j).wrapping_mul(step));
                                let b = read((2 * j + 1).wrapping_mul(step));
                                lo = _mm_add_epi32(lo, _mm_madd_epi16(_mm_unpacklo_epi16(a, b), c));
                                hi = _mm_add_epi32(hi, _mm_madd_epi16(_mm_unpackhi_epi16(a, b), c));
                            }
                            // Discard the low two bits *before* the vertical
                            // pass. A 10-bit first pass fits in signed words.
                            sum = _mm_packs_epi32(_mm_srai_epi32::<2>(lo), _mm_srai_epi32::<2>(hi));
                        }
                    } else if fx == 0 && fy == 0 {
                        sum = _mm_slli_epi16::<6>(_mm_cvtepu8_epi16(read(0)));
                    } else {
                        for (j, &c) in pairs[..N / 2].iter().enumerate() {
                            let pair = _mm_unpacklo_epi8(
                                read((2 * j).wrapping_mul(step)),
                                read((2 * j + 1).wrapping_mul(step)),
                            );
                            sum = _mm_add_epi16(sum, _mm_maddubs_epi16(pair, c));
                        }
                    }
                    let v = _mm_sub_epi16(sum, centre);
                    let p = row.as_mut_ptr().add(x).cast();
                    if w == 4 {
                        _mm_storel_epi64(p, v)
                    } else {
                        _mm_storeu_si128(p, v)
                    }
                }
            }
            if !both {
                return;
            }
            let pairs: [_; 4] = std::array::from_fn(|j| {
                let k = 2 * j % N;
                _mm_set1_epi32((taps[fy][k] & 65535) | (taps[fy][k + 1] << 16))
            });
            // The second pass crosses row boundaries in packed storage.
            // Tail overlap is valid even for a single four-sample row.
            let short = out.len() == 4;
            for i in columns(out.len()) {
                let read = |j: usize| {
                    let p = tmp.as_ptr().add(i.wrapping_add(j.wrapping_mul(w))).cast();
                    if short {
                        _mm_loadl_epi64(p)
                    } else {
                        _mm_loadu_si128(p)
                    }
                };
                let mut lo = _mm_setzero_si128();
                let mut hi = lo;
                for (j, &c) in pairs[..N / 2].iter().enumerate() {
                    let (a, b) = (read(2 * j), read(2 * j + 1));
                    lo = _mm_add_epi32(lo, _mm_madd_epi16(_mm_unpacklo_epi16(a, b), c));
                    hi = _mm_add_epi32(hi, _mm_madd_epi16(_mm_unpackhi_epi16(a, b), c));
                }
                let v = _mm_packs_epi32(_mm_srai_epi32::<6>(lo), _mm_srai_epi32::<6>(hi));
                let p = out.as_mut_ptr().add(i).cast();
                if short {
                    _mm_storel_epi64(p, v)
                } else {
                    _mm_storeu_si128(p, v)
                }
            }
        }
    }

    #[target_feature(enable = "sse4.1")]
    unsafe fn put<const TEN: bool, const WIDTH: usize>(
        block: Block,
        a: &[i16],
        b: &[i16],
        bi: bool,
        dst: &mut [u8],
        stride: usize,
    ) {
        let [w, h] = block.size;
        assert!(WIDTH == 0 || WIDTH == w);
        let [wa, wb] = block.weights;
        let wb = if bi { wb } else { 0 };
        let plain = block.unweighted::<TEN>(bi);
        // SAFETY: predict checked the destination and both packed lists.
        // Four-wide loads/stores touch only the low four samples.
        unsafe {
            let bias = _mm_set1_epi32(block.bias + (wa + wb) * 8192);
            let weights = _mm_set1_epi32((wa & 65535) | (wb << 16));
            let shift = _mm_cvtsi32_si128(i32::from(block.shift));
            let scale = |v| _mm_sra_epi32(_mm_add_epi32(_mm_madd_epi16(v, weights), bias), shift);
            for y in 0..h {
                for x in columns(w) {
                    let read = |p: &[i16]| {
                        let src = p.as_ptr().add(y.wrapping_mul(w).wrapping_add(x)).cast();
                        if w == 4 {
                            _mm_loadl_epi64(src)
                        } else {
                            _mm_loadu_si128(src)
                        }
                    };
                    let u = read(a);
                    let v = if bi { read(b) } else { _mm_setzero_si128() };
                    let value = if plain {
                        // Saturating sums here are already outside the final
                        // byte range. The only clipping before this is exact.
                        let rounded = if TEN && bi {
                            _mm_srai_epi16::<5>(_mm_adds_epi16(
                                _mm_adds_epi16(u, v),
                                _mm_set1_epi16(16),
                            ))
                        } else if TEN {
                            _mm_srai_epi16::<4>(_mm_adds_epi16(u, _mm_set1_epi16(8)))
                        } else if bi {
                            _mm_srai_epi16::<7>(_mm_adds_epi16(
                                _mm_adds_epi16(u, v),
                                _mm_set1_epi16(64),
                            ))
                        } else {
                            _mm_srai_epi16::<6>(_mm_adds_epi16(u, _mm_set1_epi16(32)))
                        };
                        _mm_add_epi16(rounded, _mm_set1_epi16(if TEN { 512 } else { 128 }))
                    } else {
                        _mm_packs_epi32(
                            scale(_mm_unpacklo_epi16(u, v)),
                            scale(_mm_unpackhi_epi16(u, v)),
                        )
                    };
                    if TEN {
                        let words = _mm_min_epi16(
                            _mm_max_epi16(value, _mm_setzero_si128()),
                            _mm_set1_epi16(1023),
                        );
                        let p = dst
                            .as_mut_ptr()
                            .add(y.wrapping_mul(stride).wrapping_add(2 * x))
                            .cast();
                        if w == 4 {
                            _mm_storel_epi64(p, words)
                        } else {
                            _mm_storeu_si128(p, words)
                        }
                        continue;
                    }
                    let bytes = _mm_packus_epi16(value, value);
                    let p = dst
                        .as_mut_ptr()
                        .add(y.wrapping_mul(stride).wrapping_add(x))
                        .cast();
                    if w == 4 {
                        _mm_storeu_si32(p, bytes)
                    } else {
                        _mm_storel_epi64(p.cast(), bytes)
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_partial_windows_without_mutating_the_destination() {
        let block = Block {
            luma: true,
            size: [4, 1],
            weights: [1, 0],
            bias: 32,
            shift: 6,
        };
        let src = Source {
            bytes: &[123; 88],
            stride: 11,
            origin: [14, 14],
        };
        let mut dst = [76; 4];
        let mut workspace = [0; 20];
        let k = Kernels::default();
        for bad in [
            Source {
                bytes: &src.bytes[..87],
                ..src
            },
            Source {
                stride: usize::MAX,
                ..src
            },
            Source { stride: 0, ..src },
            Source {
                origin: [-1, 14],
                ..src
            },
            Source {
                origin: [14, 18],
                ..src
            },
            Source {
                origin: [18, 14],
                ..src
            },
        ] {
            assert!(!k.predict8(block, &[src, bad], &mut dst, 4, &mut workspace));
        }
        assert!(!k.predict8(block, &[], &mut dst, 4, &mut workspace));
        assert!(!k.predict8(block, &[src], &mut dst[..3], 4, &mut workspace));
        assert!(!k.predict8(block, &[src], &mut dst, 4, &mut workspace[..19]));
        assert!(!Kernels::new(crate::Acceleration::Scalar).predict8(
            block,
            &[src],
            &mut dst,
            4,
            &mut workspace
        ));
        assert_eq!(dst, [76; 4]);
        if matches!(
            k.level(),
            crate::Acceleration::Avx2 | crate::Acceleration::Sse41 | crate::Acceleration::Neon
        ) {
            assert!(k.predict8(block, &[src], &mut dst, 4, &mut workspace));
            assert_eq!(dst, [123; 4]);
        }
    }

    #[test]
    fn main10_first_pass_preserves_signed_extremes() {
        fn check<const N: usize>(taps: &[[i32; N]]) {
            let k = Kernels::default();
            if k.level() == crate::Acceleration::Scalar {
                return;
            }
            let unit = taps.len() as i32;
            // All high/low combinations cover the extrema of every
            // partial sum. Keep overshoots visible by biasing the output.
            for (phase, weights) in taps.iter().enumerate().skip(1) {
                for mask in 0..1 << N {
                    let sample = |i: usize| if mask & (1 << (i % N)) != 0 { 1023 } else { 0 };
                    for width in [4, 8] {
                        let mut pixels = [0u8; 1 + 2 * 15];
                        for (i, v) in pixels[1..].chunks_exact_mut(2).enumerate() {
                            v.copy_from_slice(&(sample(i) as u16).to_le_bytes());
                        }
                        let stride = width + N - 1;
                        let src = Source {
                            bytes: &pixels[1..1 + 2 * stride],
                            stride,
                            origin: [(N as i32 / 2 - 1) * unit + phase as i32, 0],
                        };
                        let block = Block {
                            luma: N == 8,
                            size: [width, 1],
                            weights: [1, 0],
                            bias: 8207,
                            shift: 5,
                        };
                        let mut dst = [0; 16];
                        assert!(k.predict_packed::<true>(
                            block,
                            &[src],
                            &mut dst[..width * 2],
                            width,
                            &mut [0; 40]
                        ));
                        for x in 0..width {
                            let sum: i32 = weights
                                .iter()
                                .enumerate()
                                .map(|(i, t)| t * sample(i + x))
                                .sum();
                            let got = u16::from_le_bytes([dst[2 * x], dst[2 * x + 1]]);
                            assert_eq!(
                                i32::from(got),
                                ((sum >> 2) + block.bias) >> 5,
                                "N={N} phase={phase} mask={mask} x={x}"
                            );
                        }
                    }
                }
            }
        }
        check(&LUMA);
        check(&CHROMA);
    }

    #[test]
    fn main10_integer_average_respects_row_ends_and_rounding() {
        let k = Kernels::default();
        if k.level() == crate::Acceleration::Scalar {
            return;
        }
        for w in [4, 8, 12, 16, 24, 32, 48, 64] {
            // End both inputs and the destination on the last word of
            // the third row. Use odd addresses and three distinct pitches.
            let make = |stride, factor| {
                let mut bytes = vec![0xab];
                for i in 0..3 * stride {
                    let value = ((i * factor + 17) % 1024) as u16;
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
                bytes
            };
            let a = make(w + 1, 101);
            let b = make(w + 3, 64);
            let inputs = [
                Source {
                    bytes: &a[1..],
                    stride: w + 1,
                    origin: [4, 0],
                },
                Source {
                    bytes: &b[1..],
                    stride: w + 3,
                    origin: [12, 0],
                },
            ];
            let block = Block {
                luma: true,
                size: [w, 3],
                weights: [1, 1],
                bias: 16,
                shift: 5,
            };
            let stride = w + 2;
            let mut dst = vec![0xcd; 1 + 2 * (2 * stride + w)];
            let mut expected = dst.clone();
            for y in 0..3 {
                for x in 0..w {
                    let [u, v] = inputs.map(|src| {
                        let pos = 2 * (y * src.stride + src.stride - w + x);
                        u16::from_le_bytes([src.bytes[pos], src.bytes[pos + 1]])
                    });
                    let pos = 1 + 2 * (y * stride + x);
                    expected[pos..pos + 2].copy_from_slice(&(u + v).div_ceil(2).to_le_bytes());
                }
            }
            let mut tmp = [0; 512];
            let short = dst.len() - 1;
            assert!(!k.predict_packed::<true>(
                block,
                &inputs,
                &mut dst[1..short],
                stride,
                &mut tmp
            ));
            assert!(dst.iter().all(|&b| b == 0xcd));
            assert!(k.predict_packed::<true>(block, &inputs, &mut dst[1..], stride, &mut tmp));
            assert_eq!(dst, expected, "width {w}");
        }
    }

    #[test]
    fn main10_small_windows_use_exact_unaligned_spans() {
        let k = Kernels::default();
        if k.level() == crate::Acceleration::Scalar {
            return;
        }
        for w in [4, 8] {
            for (luma, extra, origin) in [(true, 7, 14), (false, 3, 12)] {
                // Both coordinates are fractional. Include the last tap,
                // with no extra readable row, even at an odd address.
                let stride = w + extra;
                let mut bytes = vec![0u8; 1 + stride * (1 + extra) * 2];
                for px in bytes[1..].chunks_exact_mut(2) {
                    px.copy_from_slice(&1019u16.to_le_bytes());
                }
                let src = Source {
                    bytes: &bytes[1..],
                    stride,
                    origin: [origin; 2],
                };
                let block = Block {
                    luma,
                    size: [w, 1],
                    weights: [1, 1],
                    bias: 16,
                    shift: 5,
                };
                let mut dst = vec![76u8; 1 + 2 * w];
                let mut workspace = vec![0; 5 * w];
                let short = Source {
                    bytes: &bytes[1..bytes.len() - 1],
                    ..src
                };
                assert!(!k.predict_packed::<true>(
                    block,
                    &[src, short],
                    &mut dst[1..],
                    w,
                    &mut workspace
                ));
                assert!(dst.iter().all(|&x| x == 76));
                assert!(k.predict_packed::<true>(
                    block,
                    &[src, src],
                    &mut dst[1..],
                    w,
                    &mut workspace
                ));
                assert_eq!(dst[0], 76);
                assert!(dst[1..].chunks_exact(2).all(|px| px == [251, 3]));
            }
        }
    }

    #[test]
    fn overshoot_survives_both_passes_before_weighting() {
        let mut pixels = [0; 88];
        for y in 0..8 {
            for x in 0..8 {
                if LUMA[2][x] * LUMA[2][y] > 0 {
                    pixels[y * 11 + x] = 255;
                }
            }
        }
        let src = Source {
            bytes: &pixels,
            stride: 11,
            origin: [14, 14],
        };
        let block = Block {
            luma: true,
            size: [4, 1],
            weights: [1, 0],
            bias: 128,
            shift: 8,
        };
        let mut dst = [0; 4];
        let k = Kernels::default();
        if matches!(
            k.level(),
            crate::Acceleration::Avx2 | crate::Acceleration::Sse41 | crate::Acceleration::Neon
        ) {
            assert!(k.predict8(block, &[src], &mut dst, 4, &mut [0; 20]));
            // Positive tap products sum to 88² + 24². The uncentred
            // intermediate is 33150, beyond signed 16 bits.
            assert_eq!(dst[0], ((33150 + 128) >> 8) as u8);
        }
    }
}
