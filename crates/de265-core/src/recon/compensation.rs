// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of motion.cc and fallback-motion.cc, 8–16 bit samples.

use super::{
    motion::{Motion, Partition},
    video::Reference,
    Plane, Reader,
};
use crate::params::{SlicePrefix, SliceType, Weight};

use de265_simd::motion8::{self, CHROMA, LUMA};

// Adapted from libde265's two-stage fixed-point interpolation. Per-reader
// scratch avoids clearing 50 KiB on every partition. Only initialized spans
// participate in prediction (the unused list has weight zero).
pub(super) struct Scratch {
    // Packed 8-bit kernels reuse the same allocation as the wide path.
    data: Vec<i32>,
}

impl Scratch {
    const SAMPLES: usize = 2 * 4096 + 64 * 71;
    pub(super) const BYTES: u64 = (Self::SAMPLES * size_of::<i32>()) as u64;

    pub fn new() -> super::Result<Self> {
        Ok(Self {
            data: super::allocated(Self::SAMPLES)?,
        })
    }

    // A serial reader owns one segment. Use its effective type, inherited
    // for dependent segments. An I segment cannot enter inter_unit, but a
    // later independent segment of the same picture can still be P or B.
    pub(super) fn for_serial_slice(slice: &SlicePrefix) -> super::Result<Self> {
        match slice.fields.kind {
            SliceType::I => Ok(Self { data: Vec::new() }),
            SliceType::P | SliceType::B => Self::new(),
        }
    }
}

#[test]
fn serial_scratch_uses_the_effective_segment_type() {
    use crate::{
        nal::{InputTag, NalParser},
        params::{Metadata, ParameterSets},
    };

    let mut parser = NalParser::default();
    parser
        .push_data(
            include_bytes!("../../tests/data/main10.h265"),
            InputTag::default(),
        )
        .unwrap();
    parser.flush().unwrap();
    let mut sets = ParameterSets::default();
    let mut seen = Vec::new();
    while let Some(unit) = parser.pop() {
        let Metadata::Slice(mut slice) = sets.inspect(&unit).unwrap() else {
            continue;
        };
        let kind = slice.fields.kind;
        seen.push(kind);
        // Exercise first, subsequent independent, and inherited headers.
        for (first, dependent) in [(true, false), (false, false), (false, true)] {
            slice.first = first;
            slice.dependent = dependent;
            slice.slice_type = (!dependent).then_some(kind);
            let scratch = Scratch::for_serial_slice(&slice).unwrap();
            if kind == SliceType::I {
                assert_eq!(scratch.data.capacity(), 0);
            } else {
                assert_eq!(scratch.data.len(), Scratch::SAMPLES);
            }
        }
    }
    for kind in [SliceType::I, SliceType::P, SliceType::B] {
        assert!(seen.contains(&kind));
    }
}

// Packed interpolation treats stride as the right edge. DPB rows
// already repeat the last coded sample through the alignment padding.
// Exclude the optional display guard so the row count remains exact.
#[inline]
fn motion_source(plane: &Plane, origin: [i32; 2]) -> motion8::Source<'_> {
    let len = plane.stride * plane.height * plane.samples.bytes_per_sample();
    motion8::Source {
        bytes: &plane.samples.bytes[..len],
        stride: plane.stride,
        origin,
    }
}

fn load_row(plane: &Plane, y: usize, x: i32, row: &mut [i32], shift: u8) {
    let start = y * plane.stride;
    if x < 0 || x as usize + row.len() > plane.width {
        for (i, v) in row.iter_mut().enumerate() {
            let col = (x + i as i32).clamp(0, plane.width as i32 - 1) as usize;
            *v = plane.samples.get(start + col) << shift;
        }
        return;
    }
    let pos = start + x as usize;
    let bytes = &plane.samples.bytes;
    if plane.samples.depth == 8 {
        for (v, &b) in row.iter_mut().zip(&bytes[pos..]) {
            *v = i32::from(b) << shift;
        }
    } else {
        for (v, b) in row.iter_mut().zip(bytes[2 * pos..].chunks_exact(2)) {
            *v = i32::from(u16::from_le_bytes([b[0], b[1]])) << shift;
        }
    }
}

fn filter<const N: usize>(
    kernels: de265_simd::Kernels,
    src: &[i32],
    dst: &mut [i32],
    stride: usize,
    taps: &[i32; N],
    shift: u8,
) {
    if kernels.fir(src, dst, stride, taps, shift) {
        return;
    }
    // Absolute tap sum <= 112. Even two passes without an intermediate
    // shift on 16-bit input fit in i32 (112 * 112 * 65535).
    for (i, v) in dst.iter_mut().enumerate() {
        let mut sum = 0i32;
        for (j, &w) in taps.iter().enumerate() {
            sum = sum.wrapping_add(w.wrapping_mul(src[i + j * stride]));
        }
        *v = sum >> shift;
    }
}

// Narrow chroma blocks don't fill a packed vector. Read W samples
// (W + 3 for horizontal filtering) directly into the first pass, without
// staging a 71-word line and dispatching a filter for each row.
fn narrow_chroma<const W: usize>(
    plane: &Plane,
    start: usize,
    taps: Option<&[i32]>,
    dst: &mut [i32],
    shift: u8,
) {
    let Some(taps) = taps else {
        for (y, row) in dst.chunks_exact_mut(W).enumerate() {
            let first = start + y * plane.stride;
            for (x, v) in row.iter_mut().enumerate() {
                *v = plane.samples.get(first + x) << (6 - shift);
            }
        }
        return;
    };
    let [a, b, c, d] = [taps[0], taps[1], taps[2], taps[3]];
    for (y, row) in dst.chunks_exact_mut(W).enumerate() {
        let first = start + y * plane.stride;
        let pixel = |x| plane.samples.get(first + x);
        for (x, v) in row.iter_mut().enumerate() {
            // Sum of absolute coefficients is at most 84, even 16-bit
            // samples fit in i32. Truncate before the vertical pass.
            *v = a
                .wrapping_mul(pixel(x))
                .wrapping_add(b.wrapping_mul(pixel(x + 1)))
                .wrapping_add(c.wrapping_mul(pixel(x + 2)))
                .wrapping_add(d.wrapping_mul(pixel(x + 3)))
                >> shift;
        }
    }
}

// HEVC 8.5.3.3: preserve the first rounding before vertical filtering.
fn interpolate<const N: usize>(
    plane: &Plane,
    part: Partition,
    mv: [i32; 2],
    taps: &[[i32; N]],
    out: &mut [i32],
    tmp: &mut [i32],
    kernels: de265_simd::Kernels,
) {
    let first_shift = (plane.samples.depth - 8).min(4);
    let denom = taps.len() as i32;
    let [dx, dy] = mv;
    let x0 = part.x as i32 + dx.div_euclid(denom);
    let y0 = part.y as i32 + dy.div_euclid(denom);
    let fx = dx.rem_euclid(denom) as usize;
    let fy = dy.rem_euclid(denom) as usize;
    let left = N as i32 / 2 - 1;
    let rows = part.h + if fy == 0 { 0 } else { N - 1 };
    let w = part.w;
    let out = &mut out[..w * part.h];
    let tmp = &mut tmp[..w * rows];
    let horiz = if fy == 0 { &mut *out } else { &mut *tmp };
    let x = x0 - if fx == 0 { 0 } else { left };
    let y = y0 - if fy == 0 { 0 } else { left };
    let span = w + if fx == 0 { 0 } else { N - 1 };
    let interior =
        x >= 0 && y >= 0 && x as usize + span <= plane.width && y as usize + rows <= plane.height;
    let direct = if interior {
        let start = y as usize * plane.stride + x as usize;
        let coeffs = (fx != 0).then_some(&taps[fx]);
        if N == 4 && matches!(w, 2 | 6) {
            let weights = coeffs.map(|t| t.as_slice());
            if w == 2 {
                narrow_chroma::<2>(plane, start, weights, horiz, first_shift);
            } else {
                narrow_chroma::<6>(plane, start, weights, horiz, first_shift);
            }
            true
        } else {
            kernels.motion_rows(
                &plane.samples.bytes[start * plane.samples.bytes_per_sample()..],
                plane.stride,
                plane.samples.depth,
                horiz,
                w,
                coeffs,
            )
        }
    } else {
        false
    };
    if !direct {
        let mut line = [0; 71];
        for (dy, row) in horiz.chunks_exact_mut(w).enumerate() {
            let sy = (y + dy as i32).clamp(0, plane.height as i32 - 1) as usize;
            if fx == 0 {
                load_row(plane, sy, x, row, 6 - first_shift);
            } else {
                let src = &mut line[..span];
                load_row(plane, sy, x, src, 0);
                filter(kernels, src, row, 1, &taps[fx], first_shift);
            }
        }
    }
    if fy != 0 {
        filter(kernels, tmp, out, w, &taps[fy], 6);
    }
}

fn copy_integer(
    plane: &Plane,
    dst: &mut Plane,
    p: Partition,
    source: Partition,
    mv: [i32; 2],
    fraction: u8,
) -> bool {
    // Arithmetic shifts are exact for integral motion, including negative
    // multiples of four (luma) and eight (chroma).
    if (mv[0] | mv[1]) & ((1 << fraction) - 1) != 0 || plane.samples.depth != dst.samples.depth {
        return false;
    }
    let x = source.x as i32 + (mv[0] >> fraction);
    let y = source.y as i32 + (mv[1] >> fraction);
    if x < 0 || y < 0 || x as usize + p.w > plane.width || y as usize + p.h > plane.height {
        return false;
    }
    let b = plane.samples.bytes_per_sample();
    let from = (y as usize * plane.stride + x as usize) * b;
    let to = (p.y * dst.stride + p.x) * b;
    let src = &plane.samples.bytes[from..];
    let target = &mut dst.samples.bytes[to..];
    let src_stride = plane.stride * b;
    let dst_stride = dst.stride * b;
    // Select a fixed byte count once per partition. LLVM can inline the
    // row moves, including the small 4:2:0 chroma rectangles. Both
    // strides fit a plane row and the validated rectangle stays inside
    // each allocation, so row offsets cannot wrap.
    macro_rules! copy_rows {
        ($n:expr) => {
            for row in 0..p.h {
                let s = &src[row.wrapping_mul(src_stride)..];
                let d = &mut target[row.wrapping_mul(dst_stride)..];
                d[..$n].copy_from_slice(&s[..$n]);
            }
        };
    }
    match p.w * b {
        4 => copy_rows!(4),
        8 => copy_rows!(8),
        16 => copy_rows!(16),
        32 => copy_rows!(32),
        64 => copy_rows!(64),
        // On x86-64 let the runtime select the vector width for 128-byte
        // rows instead of inlining eight baseline SSE loads and stores.
        #[cfg(not(target_arch = "x86_64"))]
        128 => copy_rows!(128),
        n => copy_rows!(n),
    }
    true
}

impl super::Picture {
    #[cold]
    fn report_unusable(&mut self, entry: &Reference, list: usize, motion: Motion, weighted: bool) {
        let Reference::Mismatch(pic, warning) = entry else {
            return;
        };
        // v1.1.3 folds identical unweighted L0/L1 predictors before checking
        // their formats. The mid-grey average itself is unchanged.
        if let (1, false, [Some(a), Some(b)]) = (list, weighted, motion.0) {
            if a.mv() == b.mv() && self.map.refs.active[0][a.index()].poc == pic.poc {
                return;
            }
        }
        self.reference_warning(*warning);
    }
}

#[inline]
fn component_rect(
    p: Partition,
    origin: (usize, usize),
    xs: usize,
    ys: usize,
) -> (Partition, Partition) {
    let part = Partition {
        x: p.x >> xs,
        y: p.y >> ys,
        w: p.w >> xs,
        h: p.h >> ys,
    };
    let source = Partition {
        x: part.x + (origin.0 >> xs),
        y: part.y + (origin.1 >> ys),
        ..part
    };
    (part, source)
}

impl Reader<'_> {
    // Leave the empty check at the call site, including CTB publication
    // and slice termination. Only a real copy needs the rectangle.
    #[inline(always)]
    pub(super) fn flush_copies(&mut self) -> super::Result<()> {
        if let Some((planes, p)) = self.pending_copy {
            self.pending_copy = None;
            self.copy_skipped(planes, p)?;
        }
        Ok(())
    }

    fn copy_skipped(&mut self, planes: &[Plane; 3], p: Partition) -> super::Result<()> {
        let chroma = self.slice.pps.sps.chroma;
        for (c, src) in planes.iter().enumerate().take(chroma.components()) {
            let (sx, sy) = chroma.subsampling(c);
            let (part, source) = component_rect(p, self.origin, sx - 1, sy - 1);
            // Available references match the coded picture. A merged row
            // can exceed 64 samples, so never send it to filter scratch.
            if !copy_integer(
                src,
                &mut self.picture.planes[c],
                part,
                source,
                [0, 0],
                if c == 0 { 2 } else { 3 },
            ) {
                return Err(crate::Error::InvalidParameter("invalid skipped reference"));
            }
        }
        Ok(())
    }

    pub(super) fn compensate(
        &mut self,
        p: Partition,
        motion: Motion,
        skip: bool,
    ) -> super::Result<()> {
        let weights = self
            .slice
            .fields
            .inter
            .as_ref()
            .and_then(|s| s.weights.as_ref());
        let sps = &self.slice.pps.sps;
        let kernels = self.picture.map.kernels;
        // Each partition uses the same reference picture and vector on
        // every component. Compact the active lists once, keeping missing
        // predictors in order for weighting and mid-grey reconstruction.
        let mut selected = [(None, [0; 2], None); 2];
        let mut count = 0;
        for (l, pred) in motion.0.iter().enumerate() {
            let Some(a) = pred else {
                continue;
            };
            let entry = &self.references[l][a.index()];
            let planes = if let Reference::Available(reference) = entry {
                Some(&reference.planes)
            } else {
                self.picture
                    .report_unusable(entry, l, motion, weights.is_some());
                None
            };
            let table = weights.map(|w| &w.lists[l][a.index()]);
            selected[count] = (planes, a.mv().map(i32::from), table);
            count += 1;
        }
        let selected = &selected[..count];
        // A skipped CU has one prediction and no residual. Only defer
        // direct copies of all components. Later merge candidates need
        // the motion map immediately, but never read reconstructed pixels.
        if skip && p.w >= 16 {
            if let [(Some(planes), [0, 0], table)] = selected {
                let identity = match (table, weights) {
                    (Some(t), Some(w)) => (0..sps.chroma.components())
                        .all(|c| t[c].offset == 0 && t[c].weight == 1 << w.log2_denom[c]),
                    _ => true,
                };
                if identity {
                    if let Some((last, rect)) = &mut self.pending_copy {
                        if std::ptr::eq(*last, *planes)
                            && rect.y == p.y
                            && rect.h == p.h
                            && rect.x + rect.w == p.x
                        {
                            rect.w += p.w;
                            return Ok(());
                        }
                        self.flush_copies()?;
                    }
                    self.pending_copy = Some((planes, p));
                    return Ok(());
                }
            }
        }
        self.flush_copies()?;
        'component: for c in 0..sps.chroma.components() {
            // HEVC subsampling factors are always one or two.
            let (sx, sy) = sps.chroma.subsampling(c);
            let (xs, ys) = (sx - 1, sy - 1);
            let (part, source) = component_rect(p, self.origin, xs, ys);
            let fraction = if c == 0 { 2 } else { 3 };
            // A colocated unweighted reference needs no per-component
            // weight setup or vector scaling. Keep the same span checks.
            if let [(Some(planes), [0, 0], None)] = selected {
                if copy_integer(
                    &planes[c],
                    &mut self.picture.planes[c],
                    part,
                    source,
                    [0, 0],
                    fraction,
                ) {
                    continue;
                }
            }
            let mut offset = 0;
            let depth = self.picture.planes[c].samples.depth;
            let precision = 14 - depth.min(12);
            let offset_shift = if sps.range.high_precision_offsets {
                0
            } else {
                depth - 8
            };
            let denom = precision + weights.map_or(0, |w| w.log2_denom[c]);
            let mut coeff = [0; 2];
            let packed = matches!(depth, 8 | 10)
                && part.w % 4 == 0
                && matches!(
                    kernels.level(),
                    crate::Acceleration::Sse41
                        | crate::Acceleration::Avx2
                        | crate::Acceleration::Neon
                );
            let mut sources = [motion8::Source::default(); 2];
            let mut refs = [None; 2];
            for (index, &(planes, mut mv, table)) in selected.iter().enumerate() {
                let w = table.map_or(
                    Weight {
                        weight: 1,
                        offset: 0,
                    },
                    |t| t[c],
                );
                offset += w.offset << offset_shift;
                coeff[index] = w.weight;
                let Some(planes) = planes else { continue };
                let plane = &planes[c];
                if c != 0 {
                    mv[0] *= 2 >> xs;
                    mv[1] *= 2 >> ys;
                }
                if count == 1
                    && w.offset == 0
                    && w.weight == 1 << (denom - precision)
                    && copy_integer(
                        plane,
                        &mut self.picture.planes[c],
                        part,
                        source,
                        mv,
                        fraction,
                    )
                {
                    continue 'component;
                }
                refs[index] = Some((plane, mv));
                // Reuse the scaled vector for the packed path. Keep an
                // empty source for unavailable or incompatible references.
                if packed && plane.samples.depth == depth {
                    let unit = 1 << fraction;
                    sources[index] = motion_source(
                        plane,
                        [
                            source.x as i32 * unit + mv[0],
                            source.y as i32 * unit + mv[1],
                        ],
                    );
                }
            }
            let (bias, shift) = if count == 2 {
                ((offset + 1) << denom, denom + 1)
            } else {
                ((offset << denom) + (1 << (denom - 1)), denom)
            };
            let dst = &mut self.picture.planes[c];
            if packed {
                let block = motion8::Block {
                    luma: c == 0,
                    size: [part.w, part.h],
                    weights: coeff,
                    bias,
                    shift,
                };
                let start = (part.y * dst.stride + part.x) * dst.samples.bytes_per_sample();
                let output = &mut dst.samples.bytes[start..];
                let sources = &sources[..count];
                let scratch = &mut self.scratch.data;
                let done = if depth == 10 {
                    kernels.predict_plane::<true>(block, sources, output, dst.stride, scratch)
                } else {
                    kernels.predict_plane::<false>(block, sources, output, dst.stride, scratch)
                };
                if done {
                    continue;
                }
            }
            let len = part.w * part.h;
            let (a, rest) = self.scratch.data.split_at_mut(len);
            let (b, tmp) = rest.split_at_mut(len);
            let mut buf = [a, b];
            for (prediction, r) in buf.iter_mut().zip(&refs[..count]) {
                // HEVC 8.3.3. All filters preserve the mid-grey replacement
                // for an unavailable reference, including fractional bits.
                if let Some((plane, mv)) = r {
                    if c == 0 {
                        interpolate(plane, source, *mv, &LUMA, prediction, tmp, kernels);
                    } else {
                        interpolate(plane, source, *mv, &CHROMA, prediction, tmp, kernels);
                    }
                } else {
                    prediction.fill(1 << (depth - 1 + precision));
                }
            }
            let bytes = dst.samples.bytes_per_sample();
            let max = (1 << depth) - 1;
            for y in 0..part.h {
                let start = ((part.y + y) * dst.stride + part.x) * bytes;
                let row = &mut dst.samples.bytes[start..start + part.w * bytes];
                let span = y * part.w..(y + 1) * part.w;
                let values = buf[0][span.clone()]
                    .iter()
                    .zip(&buf[1][span])
                    .map(|(&a, &b)| {
                        // Even two 16-bit predictors with maximum weights (255)
                        // and offsets fit in signed 32 bits after the first shift.
                        let sum = a
                            .wrapping_mul(coeff[0])
                            .wrapping_add(b.wrapping_mul(coeff[1]));
                        (sum.wrapping_add(bias) >> shift).clamp(0, max)
                    });
                if bytes == 1 {
                    for (d, v) in row.iter_mut().zip(values) {
                        *d = v as u8;
                    }
                } else {
                    for (d, v) in row.chunks_exact_mut(2).zip(values) {
                        d.copy_from_slice(&(v as u16).to_le_bytes());
                    }
                }
            }
        }
        Ok(())
    }
}

// HEVC 8.5.3.3: horizontal and vertical interpolation. Both outputs
// retain max(2, 14 - BitDepth) fractional bits. For 10-bit separable filtering
// the two low bits must be discarded before the vertical pass.
#[cfg(test)]
fn reference<const N: usize>(
    plane: &Plane,
    part: Partition,
    mv: [i32; 2],
    taps: &[[i32; N]],
    out: &mut [i32],
) {
    let first_shift = (plane.samples.depth - 8).min(4);
    let denom = taps.len() as i32;
    let [dx, dy] = mv;
    let x0 = part.x as i32 + dx.div_euclid(denom);
    let y0 = part.y as i32 + dy.div_euclid(denom);
    let fx = dx.rem_euclid(denom) as usize;
    let fy = dy.rem_euclid(denom) as usize;
    let left = N as i32 / 2 - 1;
    let mut tmp = [0i32; 64 * 71];
    let extra = if fy == 0 { 0 } else { N - 1 };
    for y in 0..part.h + extra {
        let sy = (y0 + y as i32 - if fy == 0 { 0 } else { left }).clamp(0, plane.height as i32 - 1)
            as usize;
        let at = |x: i32| {
            plane
                .samples
                .get(sy * plane.stride + x.clamp(0, plane.width as i32 - 1) as usize)
        };
        for x in 0..part.w {
            let sx = x0 + x as i32;
            let value = if fx == 0 {
                at(sx) << 6
            } else {
                let mut v = 0;
                for (i, w) in taps[fx].iter().enumerate() {
                    v += w * at(sx + i as i32 - left);
                }
                v
            } >> first_shift;
            if fy == 0 {
                out[y * part.w + x] = value;
            } else {
                tmp[y * part.w + x] = value;
            }
        }
    }
    if fy != 0 {
        for (i, dst) in out[..part.w * part.h].iter_mut().enumerate() {
            let mut v = 0;
            for (j, w) in taps[fy].iter().enumerate() {
                v += w * tmp[i + j * part.w];
            }
            *dst = v >> 6;
        }
    }
}

#[test]
fn negative_fractional_positions_replicate_borders_for_all_phases() {
    let p = Partition {
        x: 0,
        y: 0,
        w: 8,
        h: 8,
    };
    for depth in 8..=16 {
        let mut plane = Plane::new(8, 8, depth).unwrap();
        let maximum = (1 << depth) - 1;
        let expected = maximum << (14 - depth.min(12));
        for y in 0..plane.height {
            for x in 0..plane.width {
                plane.samples.set(y * plane.stride + x, maximum);
            }
        }
        for x in -8..0 {
            for y in -8..0 {
                let mut out = [0; 64];
                interpolate(
                    &plane,
                    p,
                    [x, y],
                    &CHROMA,
                    &mut out,
                    &mut [0; 64 * 71],
                    Default::default(),
                );
                assert_eq!(out, [expected; 64]);
                out.fill(0);
                interpolate(
                    &plane,
                    p,
                    [x, y],
                    &LUMA,
                    &mut out,
                    &mut [0; 64 * 71],
                    Default::default(),
                );
                assert_eq!(out, [expected; 64]);
            }
        }
    }
}

#[test]
fn narrow_chroma_matches_reference_at_last_tap_and_clamped_edges() {
    for depth in [8, 10, 16] {
        for w in [2, 6] {
            let mut plane = Plane::new(w + 3, 7, depth).unwrap();
            for y in 0..plane.height {
                for x in 0..plane.width {
                    let i = y * plane.width + x;
                    let v = if i % 3 == 0 { 0 } else { (1 << depth) - 1 };
                    plane.samples.set(y * plane.stride + x, v);
                }
            }
            let part = Partition {
                x: 1,
                y: 1,
                w,
                h: 4,
            };
            for mv in [[1, 7], [7, 0], [16, 1], [9, 7], [-9, -1]] {
                let mut actual = [i32::MIN; 25];
                let mut expected = actual;
                reference(&plane, part, mv, &CHROMA, &mut expected);
                interpolate(
                    &plane,
                    part,
                    mv,
                    &CHROMA,
                    &mut actual,
                    &mut [0; 42],
                    de265_simd::Kernels::default(),
                );
                assert_eq!(actual, expected, "{depth} {w} {mv:?}");
            }
        }
    }
}

#[test]
fn every_motion_phase_matches_direct_filtering() {
    use crate::Acceleration::*;
    fn compare<const N: usize>(taps: &[[i32; N]], depth: u8, w: usize, interior: bool) {
        let mut plane = Plane::new(80, 16, depth).unwrap();
        for i in 0..80 * 16 {
            plane
                .samples
                .set(i, ((i * 953 + i * i * 37) & ((1 << depth) - 1)) as i32);
        }
        let mut tmp = [i32::MIN; 64 * 71];
        let mut actual = [i32::MIN; 64 * 8];
        let mut expected = actual;
        let part = Partition {
            x: if interior {
                7
            } else if w == 64 {
                16
            } else {
                0
            },
            y: if interior { 5 } else { 0 },
            w,
            h: 8,
        };
        for dx in 0..taps.len() as i32 {
            for dy in -(taps.len() as i32)..0 {
                reference(&plane, part, [dx, dy], taps, &mut expected);
                for level in [Scalar, Sse41, Avx2, Neon] {
                    actual.fill(i32::MIN);
                    interpolate(
                        &plane,
                        part,
                        [dx, dy],
                        taps,
                        &mut actual,
                        &mut tmp,
                        de265_simd::Kernels::new(level),
                    );
                    assert_eq!(actual, expected, "{depth} {w} {dx} {dy} {level:?}");
                }
            }
        }
    }
    for depth in [8, 10, 12, 15, 16] {
        for w in [2, 4, 6, 8, 12, 16, 24, 32, 64] {
            for interior in [false, true] {
                compare(&LUMA, depth, w, interior);
                compare(&CHROMA, depth, w, interior);
            }
        }
    }
}

#[cfg(test)]
pub(super) fn benchmark() {
    use std::hint::black_box;
    let line: Vec<i32> = (0..71).map(|i| (i * 137) % 1024).collect();
    let mut out = [0; 64];
    let mut measure = |name, n, luma| {
        super::time_kernel(name, 100_000, |k| {
            if luma {
                filter(
                    k,
                    black_box(&line),
                    &mut out[..n],
                    1,
                    black_box(&LUMA[2]),
                    2,
                );
            } else {
                filter(
                    k,
                    black_box(&line),
                    &mut out[..n],
                    1,
                    black_box(&CHROMA[3]),
                    2,
                );
            }
            black_box(&out);
        });
    };
    measure("8 taps x 32", 32, true);
    measure("4 taps x 16", 16, false);
    let mut plane = Plane::new(48, 24, 10).unwrap();
    for i in 0..48 * 24 {
        plane.samples.set(i, ((i * 137) % 1024) as i32);
    }
    let part = Partition {
        x: 7,
        y: 4,
        w: 32,
        h: 16,
    };
    let mut block = [0; 32 * 16];
    let mut tmp = [0; 32 * 16];
    super::time_kernel("luma MC 32x16", 10_000, |k| {
        interpolate(
            black_box(&plane),
            part,
            [2, 0],
            &LUMA,
            &mut block,
            &mut tmp,
            k,
        );
        black_box(&block);
    });
}

#[test]
fn packed_motion_matches_full_precision_for_all_phases_and_weights() {
    use crate::Acceleration::{Avx2, Neon, Sse41};
    for level in [Sse41, Avx2, Neon] {
        let kernels = de265_simd::Kernels::new(level);
        if kernels.level() == level {
            compare_packed::<false>(kernels);
            compare_packed::<true>(kernels);
        }
    }
}

#[cfg(test)]
fn compare_packed<const TEN: bool>(kernels: de265_simd::Kernels) {
    let depth = if TEN { 10 } else { 8 };
    let bytes = if TEN { 2 } else { 1 };
    let max = (1 << depth) - 1;
    let mut plane = Plane::new(76, 20, depth).unwrap();
    for i in 0..plane.stride * plane.height {
        plane
            .samples
            .set(i, ((i * 37 + ((i * i) >> 5)) as i32) & max);
    }
    let mut scratch = Scratch::new().unwrap();
    for luma in [true, false] {
        let unit = if luma { 4 } else { 8 };
        for w in [4, 8, 12, 16, 24, 32, 48, 64] {
            let part = Partition {
                x: 5,
                y: 6,
                w,
                h: 5,
            };
            let mut pred = [[0; 64 * 5]; 2];
            for dx in 0..unit {
                for dy in 0..unit {
                    let mvs = [[dx, dy], [dy, dx]];
                    let sources = mvs.map(|[x, y]| {
                        motion_source(&plane, [part.x as i32 * unit + x, part.y as i32 * unit + y])
                    });
                    for (out, mv) in pred.iter_mut().zip(mvs) {
                        if luma {
                            reference(&plane, part, mv, &LUMA, out)
                        } else {
                            reference(&plane, part, mv, &CHROMA, out)
                        }
                    }
                    for (count, weights, bias, shift) in [
                        (1, [1, 0], 1 << (13 - depth), 14 - depth),
                        (2, [1, 1], 1 << (14 - depth), 15 - depth),
                        (2, [8, 8], 512, 10),
                        (1, [-19, 0], 127 * 1024 + 512, 10),
                        (2, [255, -128], -7 * 8192, 14),
                    ] {
                        let block = motion8::Block {
                            luma,
                            size: [w, 5],
                            weights,
                            bias,
                            shift,
                        };
                        let mut actual = [73; 2 * 67 * 5];
                        let mut expected = actual;
                        for i in 0..5 * w {
                            let [a, b] = weights;
                            let sum = a * pred[0][i] + b * pred[1][i] + bias;
                            let pos = (i / w * 67 + i % w) * bytes;
                            let pixel = ((sum >> shift).clamp(0, max) as u16).to_le_bytes();
                            expected[pos..pos + bytes].copy_from_slice(&pixel[..bytes]);
                        }
                        assert!(kernels.predict_packed::<TEN>(
                            block,
                            &sources[..count],
                            &mut actual[..(4 * 67 + w) * bytes],
                            67,
                            &mut scratch.data
                        ));
                        assert_eq!(actual, expected, "{luma} {w} {dx} {dy} {weights:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn extended_motion_matches_clamped_samples_on_both_lists() {
    for level in [
        crate::Acceleration::Sse41,
        crate::Acceleration::Avx2,
        crate::Acceleration::Neon,
    ] {
        let kernels = de265_simd::Kernels::new(level);
        if kernels.level() == level {
            for width in [64, 68] {
                check_edges::<false>(kernels, width);
                check_edges::<true>(kernels, width);
            }
        }
    }
}

#[cfg(test)]
fn check_edges<const TEN: bool>(kernels: de265_simd::Kernels, width: usize) {
    let depth = if TEN { 10 } else { 8 };
    let b = if TEN { 2 } else { 1 };
    let max = (1 << depth) - 1;
    let mut plane = Plane::new(width, 64, depth).unwrap();
    for i in 0..plane.stride * plane.height {
        plane
            .samples
            .set(i, ((i * i + 107 * i + i / 4) as i32) & max);
    }
    plane.extend_right();
    plane.samples.bytes.extend_from_slice(&[0xa5; 16]);
    let mut scratch = Scratch::new().unwrap();
    for luma in [true, false] {
        // Include each wide integer average, including 96-byte Main 10
        // rows, with one or both reference windows on a picture edge.
        for w in [4, 12, 16, 32, 48, 64] {
            let p = Partition {
                x: 0,
                y: 0,
                w,
                h: w,
            };
            for mvs in [
                [[-1, -3], [9, 7]],
                [[-1024, 0], [1024, 0]],
                [[1, 1025], [2, -1027]],
                [[0, -8], [24, 32]],
                // A 64-sample row can end within the repeated right edge.
                [[31, 0], [47, 1]],
                [[-17, 0], [0, 0]],
            ] {
                let src = mvs.map(|origin| motion_source(&plane, origin));
                let mut predicted = [[0; 4096]; 2];
                for (out, mv) in predicted.iter_mut().zip(mvs) {
                    if luma {
                        reference(&plane, p, mv, &LUMA, out);
                    } else {
                        reference(&plane, p, mv, &CHROMA, out);
                    }
                }
                for count in [1, 2] {
                    let shift = 14 - depth + (count - 1) as u8;
                    let block = motion8::Block {
                        size: [w, w],
                        luma,
                        weights: [1, (count - 1) as i32],
                        bias: 1 << (shift - 1),
                        shift,
                    };
                    let mut actual = vec![0; w * w * b];
                    assert!(kernels.predict_plane::<TEN>(
                        block,
                        &src[..count],
                        &mut actual,
                        w,
                        &mut scratch.data
                    ));
                    for (i, bytes) in actual.chunks_exact(b).enumerate() {
                        let sum = predicted[0][i] + block.weights[1] * predicted[1][i];
                        let expected = ((sum + block.bias) >> shift).clamp(0, max) as u16;
                        assert_eq!(
                            bytes,
                            &expected.to_le_bytes()[..b],
                            "{depth} {width} {w} {mvs:?} {i}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn integer_motion_matches_scalar_samples_and_preserves_margins() {
    for depth in [8, 10, 16] {
        let mut src = Plane::new(84, 72, depth).unwrap();
        for i in 0..src.stride * src.height {
            src.samples.set(i, ((i * 107) & ((1 << depth) - 1)) as i32);
        }
        for bits in [2, 3] {
            let unit = 1 << bits;
            for w in [2, 4, 8, 12, 16, 32, 64] {
                let p = Partition {
                    x: 4,
                    y: 2,
                    w,
                    h: if w == 64 { 64 } else { 6 },
                };
                let source = Partition { x: 16, y: 8, ..p };
                let mut dst = Plane::new(72, p.y + p.h, depth).unwrap();
                let past_bottom = (src.height - source.y - p.h + 1) as i32 * unit;
                let past_right = (src.width - source.x - p.w + 1) as i32 * unit;
                for mv in [
                    [1, 0],
                    [0, -1],
                    [-17 * unit, 0],
                    [0, past_bottom],
                    [past_right, 0],
                ] {
                    assert!(!copy_integer(&src, &mut dst, p, source, mv, bits));
                    assert!(dst.samples.bytes.iter().all(|&v| v == 0));
                }
                // Both endpoints reach the coded border. The strides differ.
                for (x, y) in [(0, 0), (src.width - w, src.height - p.h)] {
                    let mv = [(x as i32 - 16) * unit, (y as i32 - 8) * unit];
                    assert!(copy_integer(&src, &mut dst, p, source, mv, bits));
                    for j in 0..dst.height {
                        for i in 0..dst.stride {
                            let expected = if (p.x..p.x + w).contains(&i) && j >= p.y {
                                src.samples.get((y + j - p.y) * src.stride + x + i - p.x)
                            } else {
                                0
                            };
                            assert_eq!(dst.samples.get(j * dst.stride + i), expected);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn single_square_motion_matches_clamped_reference_and_preserves_guards() {
    use crate::Acceleration::{Avx2, Neon, Sse41};
    for level in [Sse41, Avx2, Neon] {
        let kernels = de265_simd::Kernels::new(level);
        if kernels.level() == level {
            check_square(kernels, 8, &LUMA);
            check_square(kernels, 4, &CHROMA);
            check_square(kernels, 8, &CHROMA);
            check_square(kernels, 32, &LUMA);
            check_square(kernels, 64, &LUMA);
            check_square(kernels, 32, &CHROMA);
        }
    }
}

#[cfg(test)]
fn check_square<const N: usize>(kernels: de265_simd::Kernels, w: usize, taps: &[[i32; N]]) {
    let unit = taps.len() as i32;
    let side = w + N - 1;
    let part = Partition {
        x: 0,
        y: 0,
        w,
        h: w,
    };
    let mut plane = Plane::new(side, side, 8).unwrap();
    for i in 0..plane.stride * side {
        // Hard transitions exercise unclipped intermediate overshoot in both directions.
        let v = ((i * i + 113 * i + 7) % 509) as i32 - 128;
        plane.samples.set(i, v.clamp(0, 255));
    }
    plane.extend_right();
    let mut scratch = Scratch::new().unwrap();
    for fx in 0..unit {
        for fy in 0..unit {
            let extent = |f| if f == 0 { w } else { side };
            let (span, rows) = (extent(fx), extent(fy));
            // Misalign the base and put the last required tap at the end
            // of the allocation, with no extra byte even for width four.
            let mut tight = vec![0xa5; 1 + span * rows].into_boxed_slice();
            for (row, src) in tight[1..]
                .chunks_exact_mut(span)
                .zip(plane.samples.bytes.chunks_exact(plane.stride))
            {
                row.copy_from_slice(&src[..span]);
            }
            let inside = |f| {
                if f == 0 {
                    0
                } else {
                    (N as i32 / 2 - 1) * unit + f
                }
            };
            let edge = (side as i32 - 2) * unit;
            for (extend, origin) in [
                (false, [inside(fx), inside(fy)]),
                (true, [fx - unit, fy - unit]),
                (true, [edge + fx, edge + fy]),
            ] {
                let src = if extend {
                    motion_source(&plane, origin)
                } else {
                    motion8::Source {
                        bytes: &tight[1..],
                        stride: span,
                        origin,
                    }
                };
                let mut pred = vec![0; w * w];
                reference(&plane, part, origin, taps, &mut pred);
                // Include the largest identity scale and a near miss.
                for (weight, shift, stride) in [(1, 6, w), (128, 13, w + 3), (127, 13, w + 3)] {
                    let block = motion8::Block {
                        luma: N == 8,
                        size: [w, w],
                        weights: [weight, 0],
                        bias: 1 << (shift - 1),
                        shift,
                    };
                    let mut actual = vec![0xa5; 6 + w * (w + 3)];
                    let mut expected = actual.clone();
                    for (i, &value) in pred[..w * w].iter().enumerate() {
                        let pixel = (value * weight + block.bias) >> shift;
                        expected[3 + i / w * stride + i % w] = pixel.clamp(0, 255) as u8;
                    }
                    let end = 3 + (w - 1) * stride + w;
                    let short_dst = &mut actual[3..end - 1];
                    assert!(!kernels.predict8(block, &[src], short_dst, stride, &mut scratch.data));
                    assert!(actual.iter().all(|&b| b == 0xa5));
                    let dst = &mut actual[3..end];
                    if extend {
                        assert!(kernels.predict_plane::<false>(
                            block,
                            &[src],
                            dst,
                            stride,
                            &mut scratch.data
                        ));
                    } else {
                        let short = motion8::Source {
                            bytes: &src.bytes[..src.bytes.len() - 1],
                            ..src
                        };
                        assert!(!kernels.predict8(block, &[short], dst, stride, &mut scratch.data));
                        assert!(dst.iter().all(|&b| b == 0xa5));
                        assert!(kernels.predict8(block, &[src], dst, stride, &mut scratch.data));
                    }
                    assert_eq!(
                        actual, expected,
                        "{N} taps, {w}x{w}, {origin:?}, weight {weight}"
                    );
                }
            }
        }
    }
}
