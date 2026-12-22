// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Copyright (c) 2026 Dirk Farin <dirk.farin@gmail.com>
// 2026-12-15: Rust port of intrapred.cc and intrapred.h.
use super::{Block, Plane};
use de265_simd::{AngularColumns, LargeAngle};

const fn candidates(left: u8, above: u8) -> [u8; 3] {
    if left == above {
        if left < 2 {
            return [0, 1, 26];
        }
        return [left, 2 + (left + 29) % 32, 2 + (left - 1) % 32];
    }
    let third = if left != 0 && above != 0 {
        0
    } else if left != 1 && above != 1 {
        1
    } else {
        26
    };
    [left, above, third]
}

// HEVC 8.4.2. Keep the signalled order for mpm_idx. For a remaining
// mode, omit the three candidates in ascending order. Subtracting the
// number already omitted makes all comparisons independent.
#[derive(Clone, Copy)]
struct LumaModes {
    mpm: [u8; 3],
    thresholds: [u8; 3],
}

const fn mode_table() -> [[LumaModes; 35]; 35] {
    let empty = LumaModes {
        mpm: [0; 3],
        thresholds: [0; 3],
    };
    let mut table = [[empty; 35]; 35];
    let mut i = 0;
    while i < 35 * 35 {
        let (left, above) = (i / 35, i % 35);
        let mpm = candidates(left as u8, above as u8);
        let mut sorted = mpm;
        if sorted[0] > sorted[1] {
            sorted.swap(0, 1);
        }
        if sorted[1] > sorted[2] {
            sorted.swap(1, 2);
        }
        if sorted[0] > sorted[1] {
            sorted.swap(0, 1);
        }
        table[left][above] = LumaModes {
            mpm,
            thresholds: [sorted[0], sorted[1] - 1, sorted[2] - 2],
        };
        i += 1;
    }
    table
}

#[inline]
pub(super) fn luma_mode(left: u8, above: u8, use_mpm: bool, index: u8) -> u8 {
    static MODES: [[LumaModes; 35]; 35] = mode_table();
    let entry = &MODES[usize::from(left)][usize::from(above)];
    if use_mpm {
        entry.mpm[usize::from(index)]
    } else {
        let [a, b, c] = entry.thresholds;
        index + u8::from(index >= a) + u8::from(index >= b) + u8::from(index >= c)
    }
}

// All distances on the boundary are relative to the top-left corner.
// Increasing indices go up the left edge and then right across the top.
const ANGLES: [i32; 35] = [
    0, 0, 32, 26, 21, 17, 13, 9, 5, 2, 0, -2, -5, -9, -13, -17, -21, -26, -32, -26, -21, -17, -13,
    -9, -5, -2, 0, 2, 5, 9, 13, 17, 21, 26, 32,
];
const INVERSE: [i32; 15] = [
    -4096, -1638, -910, -630, -482, -390, -315, -256, -315, -390, -482, -630, -910, -1638, -4096,
];

// Two border indices and two interpolation weights per output pixel,
// in raster order even for horizontal modes. The border window holds
// 16 samples: one full edge for nonnegative 8x8 angles, otherwise
// the corner and samples on both sides of it.
static ANGULAR4: [[[u8; 32]; 2]; 35] = angular_plans(4);
static ANGULAR8: [[[u8; 128]; 2]; 35] = angular_plans(8);

// Each 4x4 plan covers two pairs of rows in raster order. Reuse the
// projections above, expanding each sample index to two byte indices for
// TBL and storing the second weight as a little-endian halfword.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
static ANGULAR4_10: [[[[u8; 16]; 3]; 2]; 35] = {
    let mut plans = [[[[0; 16]; 3]; 2]; 35];
    let mut mode = 2;
    while mode <= 34 {
        let mut i = 0;
        while i < 16 {
            let pair = &mut plans[mode][i / 8];
            let j = 2 * (i % 8);
            let mut tap = 0;
            while tap < 2 {
                let pos = 2 * ANGULAR4[mode][0][2 * i + tap];
                pair[tap][j] = pos;
                pair[tap][j + 1] = pos + 1;
                tap += 1;
            }
            pair[2][j] = ANGULAR4[mode][1][2 * i + 1];
            i += 1;
        }
        mode += 1;
    }
    plans
};

const fn angular_plans<const LEN: usize>(n: usize) -> [[[u8; LEN]; 2]; 35] {
    let mut plans = [[[0; LEN]; 2]; 35];
    let mut mode = 2;
    while mode <= 34 {
        let vertical = mode >= 18;
        let mut k = 0;
        while k < n * n {
            let (line, along) = if vertical {
                (k / n, k % n)
            } else {
                (k % n, k / n)
            };
            let d = (line as i32 + 1) * ANGLES[mode];
            let frac = d & 31;
            let mut j = 0;
            while j < 2 {
                let mut idx = along as i32 + 1 + (d >> 5);
                if j == 1 && frac != 0 {
                    idx += 1;
                }
                if idx < 0 {
                    idx = -((idx * INVERSE[mode - 11] + 128) >> 8);
                }
                let pos = if n == 8 && ANGLES[mode] >= 0 {
                    if vertical {
                        idx - 1
                    } else {
                        16 - idx
                    }
                } else {
                    // See the replacement of the unused -1 slot below.
                    if n == 8 && matches!(ANGLES[mode], -17 | -21) {
                        assert!(idx != -1);
                        if idx == -8 {
                            idx = -1;
                        }
                    }
                    if vertical {
                        7 + idx
                    } else {
                        8 - idx
                    }
                };
                assert!(pos >= 0 && pos < 16);
                plans[mode][0][2 * k + j] = pos as u8;
                plans[mode][1][2 * k + j] = if j == 0 { 32 - frac } else { frac } as u8;
                j += 1;
            }
            k += 1;
        }
        mode += 1;
    }
    plans
}

// For 16 adjacent columns the integer part of the displacement
// changes by at most 15 samples. At a full 32/32 angle the second
// tap is unused, so both taps always fit a single 16-byte shuffle.
const fn column_plans(n: usize) -> [[AngularColumns; 2]; 18] {
    let mut plans = [[(0, [[0; 32]; 2]); 2]; 18];
    let mut mode = 2;
    while mode < 18 {
        let angle = ANGLES[mode];
        let mut group = 0;
        while group < n / 16 {
            let x = (16 * group) as i32 + 1;
            let first = if angle < 0 { x + 15 } else { x };
            let base = (first * angle) >> 5;
            plans[mode][group].0 = (2 * n as i32 + 1 + base) as usize;
            let mut i = 0;
            while i < 16 {
                let d = (x + i as i32) * angle;
                let frac = (d & 31) as u8;
                let idx = ((d >> 5) - base) as u8;
                let next = idx + (frac != 0) as u8;
                assert!(next < 16);
                let p = &mut plans[mode][group].1;
                p[0][2 * i] = idx;
                p[0][2 * i + 1] = next;
                p[1][2 * i] = 32 - frac;
                p[1][2 * i + 1] = frac;
                i += 1;
            }
            group += 1;
        }
        mode += 1;
    }
    plans
}
static HORIZONTAL16: [[AngularColumns; 2]; 18] = column_plans(16);
static HORIZONTAL32: [[AngularColumns; 2]; 18] = column_plans(32);

// LEN = 4 * N + 1. Keeping only the active samples avoids clearing and
// copying a 32x32 border for every small transform block.
struct Border<const LEN: usize>([i32; LEN]);

impl<const LEN: usize> Border<LEN> {
    const ORIGIN: usize = LEN / 2;

    // In a serial plane without constrained intra, each height
    // is an exclusive bottom in 4x4 units. Checking the bottom left and
    // the upper run covers both adjacent edges and the corner. Keep the
    // general scan for tile/slice clipping and missing adjacent samples.
    #[inline]
    fn gather_columns<const B: usize>(plane: &Plane, block: Block, mode: u8) -> Self {
        let (x, y) = (block.x, block.y);
        let n = LEN / 4;
        let mid = Self::ORIGIN;
        let tile = plane.tile;
        const { assert!(B == 1 || B == 2) }
        debug_assert_eq!(B, plane.samples.bytes_per_sample());
        debug_assert!(n <= 16 && !plane.ready_columns.is_empty());
        if !tile.contains(x.wrapping_sub(1), y.wrapping_sub(1))
            || x + n > tile.right
            || y + n > tile.bottom
        {
            return Self::gather_runs::<false>(plane, block);
        }
        let cols = &plane.ready_columns[(x - 1) / 4..];
        let bottom = (cols[0] as usize * 4).min(tile.bottom);
        let ready = |&height: &u32| height as usize >= y / 4;
        if bottom < y + n || !cols[1..1 + n / 4].iter().all(ready) {
            return Self::gather_runs::<false>(plane, block);
        }

        // The corner is inside the coded plane. A deferred plane can end
        // before the full extension, so read only rows known to be ready.
        let pitch = plane.stride.wrapping_mul(B);
        let start = (y - 1)
            .wrapping_mul(pitch)
            .wrapping_add((x - 1).wrapping_mul(B));
        let bytes = &plane.samples.bytes[start..];
        let sample = |p: &[u8]| {
            if B == 1 {
                i32::from(p[0])
            } else {
                i32::from(u16::from_le_bytes([p[0], p[1]]))
            }
        };
        let left = |i: usize| {
            let offset = (i + 1).wrapping_mul(pitch);
            sample(&bytes[offset..offset + B])
        };
        // A positive angle uses only its main edge, plus the corner
        // when smoothing. Fill the unused side with that same corner
        // so a flat border can still use the constant-pixel shortcut.
        let mut p = [sample(bytes); LEN];
        if !(2..=9).contains(&mode) {
            let row = &bytes[B..B * (n + 1)];
            for i in 0..n {
                p[mid + 1 + i] = sample(&row[B * i..]);
            }
        }
        if mode < 27 {
            for i in 0..n {
                p[mid - 1 - i] = left(i);
            }
        }
        // DC and both axes never use extensions. Negative angles project
        // into the adjacent edges. Their only extra tap is for smoothing.
        // Planar also needs one endpoint beyond each edge, and one more
        // when smoothing. No block over 16x16 takes this path.
        let smooth = usize::from(Self::uses_filter(mode, n));
        if !matches!(mode, 2..=9 | 27..=34) {
            let extra = usize::from(mode == 0) + smooth;
            if extra == 0 {
                return Self(p);
            }
            let has_left = y + n < bottom;
            let has_top = x + n < tile.right && ready(&cols[1 + n / 4]);
            for i in n..n + extra {
                p[mid - 1 - i] = if has_left { left(i) } else { p[mid - n] };
                p[mid + 1 + i] = if has_top {
                    sample(&bytes[B * (i + 1)..])
                } else {
                    p[mid + n]
                };
            }
            return Self(p);
        }
        // Positive displacement is in 1/32 samples. Round the farthest
        // tap up and include the smoothing neighbour if one can be used.
        let extra = (n * ANGLES[usize::from(mode)] as usize).div_ceil(32);
        let end = (n + extra + smooth).min(mid);
        if mode < 10 {
            // Available left samples are a single prefix. Backfilling
            // the scan's leading gap replicates its last available row.
            let rows = end.min(bottom - y);
            for i in n..rows {
                p[mid - 1 - i] = left(i);
            }
            let last = p[mid - rows];
            p[mid - end..mid - rows].fill(last);
        } else {
            for i in (n..end).step_by(4) {
                let first = mid + 1 + i;
                if x + i < tile.right && ready(&cols[1 + i / 4]) {
                    let row = &bytes[B * (i + 1)..][..4 * B];
                    for (v, src) in p[first..first + 4].iter_mut().zip(row.chunks_exact(B)) {
                        *v = sample(src);
                    }
                } else {
                    let last = p[first - 1];
                    p[first..first + 4].fill(last);
                }
            }
        }
        Self(p)
    }

    // Inside an 8-bit picture the edge runs and corner share one
    // tile/slice bound check. Keep testing each 4x4 readiness bit, since
    // a constrained-intra neighbour or an extension may not be usable.
    #[inline]
    fn gather(plane: &Plane, block: Block, mode: u8) -> Self {
        let (x, y) = (block.x, block.y);
        let n = LEN / 4;
        let sz = Self::ORIGIN;
        let tile = plane.tile;
        if !plane.ready_columns.is_empty() {
            // All dense byte shortcuts below index plane.ready directly.
            // Strong smoothing of a 32x32 luma block needs the midpoint
            // and far endpoint of both edges, even for positive angles.
            if n > 16 {
                return Self::gather_runs::<false>(plane, block);
            }
            return if plane.samples.depth == 8 {
                Self::gather_columns::<1>(plane, block, mode)
            } else {
                Self::gather_columns::<2>(plane, block, mode)
            };
        }
        // DC and axis-aligned modes use only the adjacent runs. Only
        // the axis-aligned luma edge correction also needs the corner.
        let adjacent = matches!(mode, 1 | 10 | 26);
        if (n <= 8 || adjacent)
            && plane.samples.depth == 8
            && tile.contains(x.wrapping_sub(1), y.wrapping_sub(1))
            && x + sz <= tile.right
            && y + sz <= tile.bottom
        {
            let ready_stride = plane.width / 4;
            let c = (y / 4 - 1) * ready_stride + x / 4 - 1;
            let top = &plane.ready[c..][..1 + sz / 4];
            let left = &plane.ready[c + ready_stride..];
            if top[0] && (0..n / 4).all(|i| top[i + 1] && left[i * ready_stride]) {
                let src = &plane.samples.bytes;
                let stride = plane.stride;
                let start = (y - 1) * stride + x - 1;
                let above = &src[start..][..sz + 1];
                let mut p = [0; LEN];
                for i in 0..=n {
                    p[sz + i] = i32::from(above[i]);
                }
                for i in 0..n {
                    p[sz - 1 - i] = i32::from(src[start + (i + 1) * stride]);
                }
                // A 4x4 block has no smoothing. Once all adjacent
                // samples are ready, only planar and positive angles
                // can reach beyond them. No other predictor reads the
                // unused extension (including zero-weight taps).
                if adjacent || (n == 4 && (10..=26).contains(&mode)) {
                    return Self(p);
                }
                for i in (n..sz).step_by(4) {
                    if top[1 + i / 4] {
                        for k in 1..=4 {
                            p[sz + i + k] = i32::from(above[i + k]);
                        }
                    } else {
                        let v = p[sz + i];
                        p[sz + i + 1..sz + i + 5].fill(v);
                    }
                }
                // The lower-left extension contains one or two groups.
                // If neither is available, replicate the last left sample.
                let mut next = p[sz - n];
                for i in (n..sz).step_by(4).rev() {
                    if left[i / 4 * ready_stride] {
                        for k in 1..=4 {
                            p[sz - i - k] = i32::from(src[start + (i + k) * stride]);
                        }
                        next = p[sz - i - 1];
                        // For 8x8 an available near group also backfills
                        // a missing far group at the start of the scan.
                        if i == n && n == 8 && !left[3 * ready_stride] {
                            let fill = p[sz - i - 4];
                            p[..4].fill(fill);
                        }
                    } else {
                        p[sz - i - 4..sz - i].fill(next);
                    }
                }
                return Self(p);
            }
        }
        // The top row of an independent slice has no upper neighbours.
        // Its left runs can still be wholly inside the slice. Check the
        // upper-left limit once, including slices starting partway along
        // a CTB row. Each group still has its own readiness flag.
        if n >= 16
            && plane.samples.depth == 8
            && tile.contains(
                x.wrapping_sub(1),
                if y == tile.top { y } else { y.wrapping_sub(1) },
            )
            && x + sz <= tile.right
            && y + sz <= tile.bottom
        {
            return Self::gather_runs::<true>(plane, block);
        }
        Self::gather_runs::<false>(plane, block)
    }

    #[inline(never)]
    fn gather_runs<const INNER8: bool>(plane: &Plane, block: Block) -> Self {
        let (x, y) = (block.x, block.y);
        let extent = Self::ORIGIN;
        // Scan up the left edge, then along the top. A 4-sample run
        // cannot straddle a tile, slice or availability boundary. Missing
        // runs copy the previous sample. Backfill the leading gap once.
        let mut p = [0; LEN];
        let mut first = LEN;
        let mut last = 0;
        let lx = x.wrapping_sub(1);
        let ty = y.wrapping_sub(1);
        let stride = plane.stride;
        let src = &plane.samples;
        let available = |x: usize, y: usize| {
            if INNER8 {
                plane.ready[y / 4 * (plane.width / 4) + x / 4]
            } else {
                plane.available(x, y)
            }
        };
        let sample = |i: usize| {
            if INNER8 {
                i32::from(src.bytes[i])
            } else {
                src.get(i)
            }
        };
        for i in (0..extent).step_by(4).rev() {
            let j = extent - 4 - i;
            if available(lx, y + i) {
                first = first.min(j);
                let pos = (y + i) * stride + lx;
                p[j] = sample(pos + 3 * stride);
                p[j + 1] = sample(pos + 2 * stride);
                p[j + 2] = sample(pos + stride);
                last = sample(pos);
                p[j + 3] = last;
            } else {
                p[j..j + 4].fill(last);
            }
        }
        if INNER8 && y == plane.tile.top {
            if first == LEN {
                return Self([128; LEN]);
            }
            let fill = p[first];
            p[..first].fill(fill);
            p[extent..].fill(last);
            return Self(p);
        }
        if available(lx, ty) {
            first = first.min(extent);
            last = sample(ty * stride + lx);
        }
        p[extent] = last;
        for i in (0..extent).step_by(4) {
            let j = extent + 1 + i;
            if available(x + i, ty) {
                first = first.min(j);
                let pos = ty * stride + x + i;
                if INNER8 || src.depth == 8 {
                    for (dst, &v) in p[j..j + 4].iter_mut().zip(&src.bytes[pos..pos + 4]) {
                        *dst = i32::from(v);
                    }
                } else {
                    for k in 0..4 {
                        p[j + k] = src.get(pos + k);
                    }
                }
                last = p[j + 3];
            } else {
                p[j..j + 4].fill(last);
            }
        }
        if first > 0 {
            let fill = p.get(first).copied().unwrap_or(1 << (src.depth - 1));
            p[..first].fill(fill);
        }
        Self(p)
    }

    #[inline]
    fn uses_filter(mode: u8, n: usize) -> bool {
        let threshold = match n {
            8 => 7,
            16 => 1,
            32 => 0,
            _ => return false,
        };
        mode != 1 && mode.abs_diff(26).min(mode.abs_diff(10)) > threshold
    }

    #[inline]
    fn filter(&mut self, mode: u8, n: usize, strong: bool, depth: u8) {
        if !Self::uses_filter(mode, n) {
            return;
        }
        let p = self.0;
        if strong
            && n == 32
            && (p[64] + p[128] - 2 * p[96]).abs() < (1 << (depth - 5))
            && (p[64] + p[0] - 2 * p[32]).abs() < (1 << (depth - 5))
        {
            for i in 1..64 {
                self.0[64 + i] = p[64] + ((i as i32 * (p[128] - p[64]) + 32) >> 6);
                self.0[64 - i] = p[64] + ((i as i32 * (p[0] - p[64]) + 32) >> 6);
            }
        } else {
            for i in Self::ORIGIN - 2 * n + 1..Self::ORIGIN + 2 * n {
                // The weighted sum is bounded by 4 * 65535 + 2.
                self.0[i] = (p[i - 1]
                    .wrapping_add(p[i] << 1)
                    .wrapping_add(p[i + 1])
                    .wrapping_add(2))
                    >> 2;
            }
        }
    }

    fn top(&self, x: usize) -> i32 {
        self.0[Self::ORIGIN + 1 + x]
    }
    fn left(&self, y: usize) -> i32 {
        self.0[Self::ORIGIN - 1 - y]
    }

    #[inline]
    fn planar(&self, n: usize, res: &mut [i32], kernels: de265_simd::Kernels) {
        if kernels.planar(n, &self.0[..Self::ORIGIN], &self.0[Self::ORIGIN + 1..], res) {
            return;
        }
        use std::num::Wrapping as W;
        let side = n as i32;
        for y in 0..n {
            for x in 0..n {
                let w = x as i32 + 1;
                let h = y as i32 + 1;
                // The coefficients sum to 2*n <= 64, each sample
                // is unsigned and at most 16 bits.
                let v = W(side - w) * W(self.left(y))
                    + W(w) * W(self.top(n))
                    + W(side - h) * W(self.top(x))
                    + W(h) * W(self.left(n));
                let delta = (v + W(side)).0 >> (n.trailing_zeros() + 1);
                let dst = &mut res[y * n + x];
                *dst = dst.saturating_add(delta);
            }
        }
    }

    #[inline]
    fn dc(&self, n: usize, res: &mut [i32], edge: bool) -> i32 {
        // Even a full 32x32 border of 16-bit samples sums to less than
        // 2^22. Apply the constant component in Plane::store so only the
        // edge corrections need to be added to the residual here.
        let sum = (0..n).fold(0i32, |s, i| {
            s.wrapping_add(self.top(i)).wrapping_add(self.left(i))
        });
        let dc = sum.wrapping_add(n as i32) >> (1 + n.trailing_zeros());
        if edge {
            res[0] = res[0].saturating_add(((self.left(0) + 2 * dc + self.top(0) + 2) >> 2) - dc);
            for i in 1..n {
                res[i] = res[i].saturating_add(((self.top(i) + 3 * dc + 2) >> 2) - dc);
                res[i * n] = res[i * n].saturating_add(((self.left(i) + 3 * dc + 2) >> 2) - dc);
            }
        }
        dc
    }

    #[inline]
    fn angular(&mut self, n: usize, mode: u8, res: &mut [i32], edge: bool, depth: u8) {
        let vertical = mode >= 18;
        let angle = ANGLES[mode as usize];
        if angle == 0 {
            // Axis-aligned prediction uses only the adjacent row/column.
            // Correct the leading edge before adding the residual so we
            // can write each output once, with no horizontal reversal.
            let adjust = |base: i32, opposite: i32| {
                let diff = (opposite - self.0[Self::ORIGIN]) >> 1;
                (base + diff).clamp(0, (1 << depth) - 1)
            };
            if vertical {
                for (y, row) in res.chunks_exact_mut(n).enumerate() {
                    let first = if edge {
                        adjust(self.top(0), self.left(y))
                    } else {
                        self.top(0)
                    };
                    row[0] = row[0].saturating_add(first);
                    for (x, dst) in row[1..].iter_mut().enumerate() {
                        *dst = dst.saturating_add(self.top(x + 1));
                    }
                }
            } else {
                for (y, row) in res.chunks_exact_mut(n).enumerate() {
                    let base = self.left(y);
                    if y == 0 && edge {
                        for (x, dst) in row.iter_mut().enumerate() {
                            *dst = dst.saturating_add(adjust(base, self.top(x)));
                        }
                    } else {
                        for dst in row {
                            *dst = dst.saturating_add(base);
                        }
                    }
                }
            }
            return;
        }
        // Normalize horizontal modes to the same contiguous reference line.
        // The border is private to this block and is consumed by prediction.
        if !vertical {
            self.0[Self::ORIGIN - 2 * n..=Self::ORIGIN + 2 * n].reverse();
        }
        Self::project_negative(&mut self.0, n, mode, angle);
        for line in 0..n {
            let predict = self.angular_line(n, line, angle);
            if vertical {
                for (i, v) in res[line * n..][..n].iter_mut().enumerate() {
                    *v = v.saturating_add(predict(i));
                }
            } else {
                for (i, row) in res.chunks_exact_mut(n).enumerate() {
                    row[line] = row[line].saturating_add(predict(i));
                }
            }
        }
    }

    #[inline]
    fn project_negative<T: Copy>(p: &mut [T; LEN], n: usize, mode: u8, angle: i32) {
        if angle < 0 {
            let inv = INVERSE[usize::from(mode - 11)];
            let low = 1 + ((n as i32 * angle) >> 5);
            // Each projected index is at least as far from the origin as
            // its destination. Fill from the origin to preserve the source.
            for i in (low..0).rev() {
                let distance = (i * inv + 128) >> 8;
                p[Self::ORIGIN - (-i) as usize] = p[Self::ORIGIN - distance as usize];
            }
        }
    }

    #[inline]
    fn angular_line(&self, n: usize, line: usize, angle: i32) -> impl Fn(usize) -> i32 + '_ {
        let displacement = (line as i32 + 1) * angle;
        let frac = displacement & 31;
        let start = (Self::ORIGIN as i32 + 1 + (displacement >> 5)) as usize;
        let src = &self.0[start..start + n + usize::from(frac != 0)];
        move |i| {
            if frac == 0 {
                src[i]
            } else {
                // Two nonnegative weights sum to 32. Even 16-bit
                // samples fit in 21 bits, including the rounding term.
                (src[i]
                    .wrapping_mul(32 - frac)
                    .wrapping_add(src[i + 1].wrapping_mul(frac))
                    .wrapping_add(16))
                    >> 5
            }
        }
    }

    // A vertical angle consumes one contiguous reference run per output
    // row. Add the residual while storing the pixels, avoiding a second
    // pass over a 16x16 or 32x32 block of intermediate i32 values.
    #[inline]
    fn vertical_u8<const N: usize>(
        &mut self,
        plane: &mut Plane,
        block: Block,
        mode: u8,
        res: &[i32],
    ) {
        let angle = ANGLES[mode as usize];
        Self::project_negative(&mut self.0, N, mode, angle);
        let start = block.y * plane.stride + block.x;
        for y in 0..N {
            let predict = self.angular_line(N, y, angle);
            let src = &res[y * N..][..N];
            let dst = &mut plane.samples.bytes[start + y * plane.stride..][..N];
            for x in 0..N {
                dst[x] = src[x].saturating_add(predict(x)).clamp(0, 255) as u8;
            }
        }
        plane.mark_ready::<N>(block);
    }
}

// SIMD output is already clipped. Publish the 4x4 availability
// flags only once all rows have been copied.
#[inline]
fn store_pixels<const N: usize>(plane: &mut Plane, block: Block, pixels: &[u8]) {
    debug_assert_eq!(pixels.len(), N * N);
    let start = block.y * plane.stride + block.x;
    for (y, row) in pixels.chunks_exact(N).enumerate() {
        let i = start + y * plane.stride;
        plane.samples.bytes[i..i + N].copy_from_slice(row);
    }
    plane.mark_ready::<N>(block);
}

// The sample comes from the reconstructed border or its midpoint fallback
// and is already in range. Only the coded rectangle becomes available.
#[inline]
fn fill_block<const N: usize>(plane: &mut Plane, block: Block, value: i32) {
    let start = block.y * plane.stride + block.x;
    let dst = &mut plane.samples.bytes;
    if plane.samples.depth == 8 {
        for y in 0..N {
            let i = start + y * plane.stride;
            dst[i..i + N].fill(value as u8);
        }
    } else {
        let sample = (value as u16).to_le_bytes();
        for y in 0..N {
            let i = 2 * (start + y * plane.stride);
            for pair in dst[i..i + 2 * N].chunks_exact_mut(2) {
                pair.copy_from_slice(&sample);
            }
        }
    }
    plane.mark_ready::<N>(block);
}

pub(super) fn reconstruct(
    plane: &mut Plane,
    block: Block,
    mode: u8,
    luma: bool,
    smoothing: Option<bool>,
    res: Option<&mut [i32]>,
    kernels: de265_simd::Kernels,
) {
    // Keep the row width constant through prediction, clipping and storage.
    match block.log2 {
        2 => reconstruct_size::<4, 17>(plane, block, mode, luma, smoothing, res, kernels),
        3 => reconstruct_size::<8, 33>(plane, block, mode, luma, smoothing, res, kernels),
        4 => reconstruct_size::<16, 65>(plane, block, mode, luma, smoothing, res, kernels),
        5 => reconstruct_size::<32, 129>(plane, block, mode, luma, smoothing, res, kernels),
        _ => unreachable!(),
    }
}

// Keep the size-specific loops and stack frames separate.
#[inline(never)]
fn reconstruct_size<const N: usize, const LEN: usize>(
    plane: &mut Plane,
    block: Block,
    mode: u8,
    luma: bool,
    smoothing: Option<bool>,
    res: Option<&mut [i32]>,
    kernels: de265_simd::Kernels,
) {
    debug_assert_eq!(LEN, 4 * N + 1);
    let mut border = Border::<LEN>::gather(plane, block, mode);
    // Smoothing and every HEVC predictor preserve a constant border.
    // Without a residual, fill the pixels directly instead of clearing,
    // adding and clipping a block of zeros. Unused extensions may be zero.
    if N >= 8 && border.0[1..] == border.0[..4 * N] {
        if let Some(values) = res {
            plane.store::<N>(block, &values[..N * N], border.0[0]);
        } else {
            fill_block::<N>(plane, block, border.0[0]);
        }
        return;
    }
    // A 4x4 border is never smoothed. Horizontal and negative angles
    // use the same precomputed projection as the byte path. The luma
    // edge correction for the two axis modes still runs in intra10.
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    if N == 4 && plane.samples.depth == 10 && mode >= 2 && !(luma && matches!(mode, 10 | 26)) {
        let offset = usize::from(mode >= 18);
        let start = 2 * (block.y * plane.stride + block.x);
        if kernels.angular4_10(
            border.0[offset..][..16].try_into().unwrap(),
            res.as_deref().map(|v| v[..16].try_into().unwrap()),
            &mut plane.samples.bytes[start..],
            plane.stride,
            &ANGULAR4_10[usize::from(mode)],
        ) {
            plane.mark_ready::<N>(block);
            return;
        }
    }
    // Expose the fixed extent to the vectorizer. Saturating residual
    // additions preserve the final sample clip even for extreme values.
    let mut zero;
    let res = if let Some(values) = res {
        &mut values[..N * N]
    } else {
        zero = [[0i32; N]; N];
        zero.as_flattened_mut()
    };
    // HEVC never smooths a 4x4 border. Axis-aligned luma prediction
    // has its own edge filter, handled by the scalar path below.
    if N == 4 && plane.samples.depth == 8 && mode >= 2 && !(luma && matches!(mode, 10 | 26)) {
        let offset = usize::from(mode >= 18);
        if let Some(pixels) = kernels.angular4(
            border.0[offset..][..16].try_into().unwrap(),
            (&res[..16]).try_into().unwrap(),
            &ANGULAR4[usize::from(mode)],
        ) {
            store_pixels::<N>(plane, block, &pixels);
            return;
        }
    }
    if let Some(strong) = smoothing {
        border.filter(mode, N, strong, plane.samples.depth);
    }
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    if plane.samples.depth == 10 && kernels.level() == de265_simd::Acceleration::Neon {
        use de265_simd::Intra10;
        let edge = luma && N < 32;
        let mut projected;
        let mut refs = &border.0;
        let predictor = match mode {
            0 => Intra10::Planar,
            1 => Intra10::Dc { edge },
            10 | 26 => Intra10::Axis {
                horizontal: mode == 10,
                edge,
            },
            _ => {
                let horizontal = mode < 18;
                let delta = ANGLES[usize::from(mode)];
                if horizontal || delta < 0 {
                    // Preserve the unmodified border for the scalar fallback.
                    projected = if horizontal {
                        std::array::from_fn(|i| border.0[4 * N - i])
                    } else {
                        border.0
                    };
                    Border::<LEN>::project_negative(&mut projected, N, mode, delta);
                    refs = &projected;
                }
                Intra10::Angle { horizontal, delta }
            }
        };
        let start = 2 * (block.y * plane.stride + block.x);
        if kernels.intra10::<N>(
            refs,
            res,
            &mut plane.samples.bytes[start..],
            plane.stride,
            predictor,
        ) {
            plane.mark_ready::<N>(block);
            return;
        }
    }
    if N >= 16
        && plane.samples.depth == 8
        && matches!(mode, 2..=9 | 11..=25 | 27..=34)
        && matches!(
            kernels.level(),
            de265_simd::Acceleration::Avx2 | de265_simd::Acceleration::Neon
        )
    {
        let angle = ANGLES[mode as usize];
        let (direction, mut refs) = if mode < 18 {
            let plans = if N == 16 {
                &HORIZONTAL16
            } else {
                &HORIZONTAL32
            };
            (
                LargeAngle::Horizontal(&plans[mode as usize]),
                std::array::from_fn(|i| border.0[4 * N - i] as u8),
            )
        } else {
            (LargeAngle::Vertical(angle), border.0.map(|v| v as u8))
        };
        Border::<LEN>::project_negative(&mut refs, N, mode, angle);
        let start = block.y * plane.stride + block.x;
        if kernels.angular_large::<N>(
            &refs,
            res,
            &mut plane.samples.bytes[start..],
            plane.stride,
            direction,
        ) {
            plane.mark_ready::<N>(block);
            return;
        }
    }
    // Mode 26 has a separate luma edge correction.
    if N >= 16 && plane.samples.depth == 8 && matches!(mode, 18..=25 | 27..=34) {
        border.vertical_u8::<N>(plane, block, mode, res);
        return;
    }
    if N >= 8 && mode == 0 && plane.samples.depth == 8 {
        let start = block.y * plane.stride + block.x;
        if kernels.planar8::<N>(
            &border.0,
            res,
            &mut plane.samples.bytes[start..],
            plane.stride,
        ) {
            plane.mark_ready::<N>(block);
            return;
        }
    }
    if N == 8
        && matches!(
            kernels.level(),
            de265_simd::Acceleration::Avx2 | de265_simd::Acceleration::Neon
        )
        && plane.samples.depth == 8
        && mode >= 2
        && !(luma && matches!(mode, 10 | 26))
    {
        let vertical = mode >= 18;
        let angle = ANGLES[mode as usize];
        let offset = if angle >= 0 {
            if vertical {
                17
            } else {
                0
            }
        } else {
            // At -17 and -21 the projection can reach -8 but never
            // uses -1. Reuse that slot so one shuffle still suffices.
            if matches!(angle, -17 | -21) {
                if vertical {
                    border.0[15] = border.0[8];
                } else {
                    border.0[17] = border.0[24];
                }
            }
            8 + usize::from(vertical)
        };
        if let Some(pixels) = kernels.angular8(
            border.0[offset..][..16].try_into().unwrap(),
            (&res[..64]).try_into().unwrap(),
            &ANGULAR8[usize::from(mode)],
        ) {
            store_pixels::<N>(plane, block, &pixels);
            return;
        }
    }
    match mode {
        0 => border.planar(N, res, kernels),
        1 => {
            let dc = border.dc(N, res, luma && N < 32);
            plane.store::<N>(block, res, dc);
            return;
        }
        _ => border.angular(N, mode, res, luma && N < 32, plane.samples.depth),
    }
    plane.store::<N>(block, res, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_luma_indices_match_candidate_order_and_remaining_modes() {
        for left in 0..35 {
            for above in 0..35 {
                let mpm = candidates(left, above);
                for (i, mode) in mpm.into_iter().enumerate() {
                    assert_eq!(luma_mode(left, above, true, i as u8), mode);
                }
                let remaining = (0..35).filter(|m| !mpm.contains(m));
                for (i, mode) in remaining.enumerate() {
                    assert_eq!(luma_mode(left, above, false, i as u8), mode);
                }
            }
        }
    }

    #[test]
    fn neighbours_select_three_different_probable_modes() {
        assert_eq!(candidates(0, 1), [0, 1, 26]);
        assert_eq!(candidates(26, 26), [26, 25, 27]);
        assert_eq!(candidates(2, 2), [2, 33, 3]);
        assert_eq!(candidates(34, 34), [34, 33, 3]);
        for a in 0..35 {
            for b in 0..35 {
                let [a, b, c] = candidates(a, b);
                assert!(a != b && b != c && a != c && c < 35);
            }
        }
    }

    #[test]
    fn main10_column_gather_matches_full_scan_for_each_predictor() {
        check_column_gather(10);
    }

    #[test]
    fn byte_column_gather_matches_full_scan_for_each_predictor() {
        check_column_gather(8);
    }

    fn check_column_gather(depth: u8) {
        use super::super::PictureInit;
        use crate::Acceleration::Scalar;
        use de265_simd::Kernels;

        fn check<const LEN: usize>(log2: u8, depth: u8) {
            let n = LEN / 4;
            let side = 2 * n + 12;
            let init = PictureInit::Direct {
                tile_rows: false,
                columns: true,
                sao: false,
                intra_ctb_side: 0,
            };
            let mut plane = Plane::with_storage(side, side, depth, init, Vec::new()).unwrap();
            let full = plane.tile;
            let bytes = plane.samples.bytes_per_sample();
            assert!(plane.ready.is_empty());
            for i in 0..plane.stride * side {
                plane
                    .samples
                    .set(i, ((i * i * 373 + 71 * i + 3) & ((1 << depth) - 1)) as i32);
            }
            let block = Block { x: 8, y: 8, log2 };
            // Unused extensions may be filled with the corner. Compare
            // the predictions after filtering rather than those unused taps.
            let predict = |mut border: Border<LEN>, mode, luma| {
                let mut out = [0; 256];
                let pixels = &mut out[..n * n];
                if luma {
                    border.filter(mode, n, true, depth);
                }
                match mode {
                    0 => border.planar(n, pixels, Kernels::new(Scalar)),
                    1 => {
                        let dc = border.dc(n, pixels, luma);
                        for v in pixels {
                            *v += dc;
                        }
                    }
                    _ => border.angular_reference(n, mode, pixels, luma, depth),
                }
                out
            };
            // Cover each extension mask, partial left run, tile clipping,
            // incomplete first CTB row of a slice and missing adjacent runs.
            for case in 0..8 {
                plane.tile = full;
                match case {
                    1 => plane.tile.bottom = block.y + n,
                    2 => plane.tile.right = block.x + n,
                    3 => {
                        plane.tile.first_left = block.x;
                        plane.tile.first_bottom = block.y + n;
                    }
                    4 => plane.tile.top = block.y,
                    5 => plane.tile.left = block.x,
                    // Deferred 10-bit planes need not have initialized
                    // any sample rows beyond the current CTB row.
                    7 => plane
                        .samples
                        .bytes
                        .truncate(bytes * plane.stride * (block.y + n)),
                    _ => {}
                }
                let max_left = if case == 7 { n } else { 2 * n };
                for left in (0..=max_left).step_by(4) {
                    for mask in 0..1 << (n / 4) {
                        plane.ready_columns.fill((block.y / 4) as u32);
                        plane.ready_columns[1] = ((block.y + left) / 4) as u32;
                        for i in 0..n / 4 {
                            if mask & (1 << i) == 0 {
                                plane.ready_columns[2 + n / 4 + i] = 0;
                            }
                        }
                        if case == 6 {
                            plane.ready_columns[2] = 0;
                        }
                        let full_border = Border::<LEN>::gather_runs::<false>(&plane, block);
                        for mode in 0..=34 {
                            let short = Border::<LEN>::gather(&plane, block, mode);
                            for luma in [false, true] {
                                let expected = predict(Border(full_border.0), mode, luma);
                                let actual = predict(Border(short.0), mode, luma);
                                assert_eq!(
                                    &actual[..n * n], &expected[..n * n],
                                    "n={n} mode={mode} luma={luma} case={case} left={left} mask={mask}"
                                );
                            }
                        }
                    }
                }
            }
        }
        check::<17>(2, depth);
        check::<33>(3, depth);
        check::<65>(4, depth);
    }

    #[test]
    fn interior_gather_matches_general_for_every_readiness_mask() {
        let mut plane = Plane::new(24, 32, 8).unwrap();
        for i in 0..plane.stride * plane.height {
            plane.samples.set(i, (i as i32 * 37 + 31) & 255);
        }
        let stride = plane.width / 4;
        let corner = stride + 1;
        // One corner and up to four independent ready bits per edge.
        for mask in 0..512 {
            for i in 0..=4 {
                plane.ready[corner + i] = mask & (1 << i) != 0;
            }
            for i in 1..=4 {
                plane.ready[corner + i * stride] = mask & (1 << (4 + i)) != 0;
            }
            let four = Block {
                x: 8,
                y: 8,
                log2: 2,
            };
            let eight = Block {
                x: 8,
                y: 8,
                log2: 3,
            };
            assert_eq!(
                Border::<17>::gather(&plane, four, 0).0,
                Border::<17>::gather_runs::<false>(&plane, four).0
            );
            assert_eq!(
                Border::<33>::gather(&plane, eight, 0).0,
                Border::<33>::gather_runs::<false>(&plane, eight).0
            );
        }
    }

    #[test]
    fn large_borders_respect_slice_start_and_missing_left_groups() {
        let mut plane = Plane::new(128, 160, 8).unwrap();
        for (i, pixel) in plane.samples.bytes.iter_mut().enumerate() {
            *pixel = (i * 53 + i / 128) as u8;
        }
        plane.tile.top = 64;
        plane.tile.first_bottom = 128;
        // Leave the previous slice marked ready to detect reads across
        // the top boundary. Also start the new slice in the second CTB.
        for left in [0, 64] {
            plane.tile.first_left = left;
            for y in [64, 96] {
                let block = Block { x: 64, y, log2: 5 };
                for pattern in [0, 1, 0x9d6b, 0xffff] {
                    plane.ready.fill(true);
                    for i in 0..16 {
                        plane.ready[(y / 4 + i) * 32 + 15] = pattern & (1 << i) != 0;
                    }
                    assert_eq!(
                        Border::<129>::gather(&plane, block, 0).0,
                        Border::<129>::gather_runs::<false>(&plane, block).0,
                    );
                    let small = Block { log2: 4, ..block };
                    assert_eq!(
                        Border::<65>::gather(&plane, small, 0).0,
                        Border::<65>::gather_runs::<false>(&plane, small).0,
                    );
                }
            }
        }
    }

    #[test]
    fn dc_edge_corrections_match_direct_prediction_before_clipping() {
        fn check<const LEN: usize>(log2: u8) {
            let b = Block { x: 4, y: 4, log2 };
            let n = b.side();
            for depth in [8, 10, 16] {
                let mut p = Plane::new(2 * n + 4, 2 * n + 4, depth).unwrap();
                for i in 0..p.stride * p.height {
                    p.samples
                        .set(i, (i * 109 + i * i * 7) as i32 & ((1 << depth) - 1));
                }
                for luma in [false, true] {
                    p.ready.fill(true);
                    let border = Border::<LEN>::gather_runs::<false>(&p, b);
                    let sum: i32 = (0..n).map(|i| border.top(i) + border.left(i)).sum();
                    let dc = (sum + n as i32) / (2 * n) as i32;
                    let mut res: Vec<i32> = (0..n * n)
                        .map(|i| match i % 13 {
                            0 => i32::MAX,
                            1 => i32::MIN,
                            _ => (i * 13 % 511) as i32 - 255,
                        })
                        .collect();
                    let before = res.clone();
                    reconstruct(
                        &mut p,
                        b,
                        1,
                        luma,
                        Some(true),
                        Some(&mut res),
                        Default::default(),
                    );
                    for (i, &delta) in before.iter().enumerate() {
                        let (x, y) = (i % n, i / n);
                        let pred = if !luma || n == 32 {
                            dc
                        } else {
                            match (x, y) {
                                (0, 0) => (border.top(0) + 2 * dc + border.left(0) + 2) >> 2,
                                (0, _) => (border.left(y) + 3 * dc + 2) >> 2,
                                (_, 0) => (border.top(x) + 3 * dc + 2) >> 2,
                                _ => dc,
                            }
                        };
                        assert_eq!(
                            p.samples.get((b.y + y) * p.stride + b.x + x),
                            delta.saturating_add(pred).clamp(0, (1 << depth) - 1)
                        );
                    }
                }
            }
        }
        check::<17>(2);
        check::<33>(3);
        check::<65>(4);
        check::<129>(5);
    }

    #[test]
    fn short_four_border_matches_full_scan_for_each_predictor() {
        let b = Block {
            x: 4,
            y: 4,
            log2: 2,
        };
        let mut plane = Plane::new(12, 16, 8).unwrap();
        for (i, byte) in plane.samples.bytes.iter_mut().enumerate() {
            *byte = (i * 23 + i * i * 11 + 53) as u8;
        }
        for mask in 0..32 {
            for (i, pos) in [3, 6, 0, 1, 2].into_iter().enumerate() {
                plane.ready[pos] = mask & (1 << i) != 0;
            }
            let full = Border::<17>::gather_runs::<false>(&plane, b);
            for mode in 0..=34 {
                for luma in [true, false] {
                    let mut expected = [0; 16];
                    match mode {
                        0 => full.planar(
                            4,
                            &mut expected,
                            de265_simd::Kernels::new(crate::Acceleration::Scalar),
                        ),
                        1 => {
                            let dc = full.dc(4, &mut expected, luma);
                            for value in &mut expected {
                                *value += dc;
                            }
                        }
                        _ => full.angular_reference(4, mode, &mut expected, luma, 8),
                    }
                    reconstruct(&mut plane, b, mode, luma, None, None, Default::default());
                    for (y, row) in expected.chunks_exact(4).enumerate() {
                        for (x, &v) in row.iter().enumerate() {
                            assert_eq!(
                                plane.samples.get((b.y + y) * plane.stride + b.x + x),
                                v,
                                "mask={mask} mode={mode} luma={luma}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn compact_borders_match_scan_order_with_gaps_and_tile_edges() {
        fn check<const LEN: usize>(log2: u8, plane: &Plane, x: usize, y: usize) {
            let b = Block { x, y, log2 };
            let mut scanned = Vec::new();
            let extent = 2 * b.side();
            for (xx, yy) in (0..extent)
                .rev()
                .map(|i| (x.wrapping_sub(1), y + i))
                .chain(std::iter::once((x.wrapping_sub(1), y.wrapping_sub(1))))
                .chain((0..extent).map(|i| (x + i, y.wrapping_sub(1))))
            {
                scanned.push(
                    plane
                        .available(xx, yy)
                        .then(|| plane.samples.get(yy * plane.stride + xx)),
                );
            }
            let mut last = scanned
                .iter()
                .flatten()
                .copied()
                .next()
                .unwrap_or(1 << (plane.samples.depth - 1));
            let expected: Vec<_> = scanned
                .iter()
                .map(|v| {
                    last = v.unwrap_or(last);
                    last
                })
                .collect();
            assert_eq!(Border::<LEN>::gather(plane, b, 0).0.as_slice(), expected);
        }
        for depth in [8, 10, 16] {
            let mut plane = Plane::new(100, 96, depth).unwrap();
            for i in 0..plane.stride * plane.height {
                plane.samples.set(
                    i,
                    (i as i32 * 89 + (i / plane.stride) as i32) & ((1 << depth) - 1),
                );
            }
            for pattern in 0..5 {
                for (i, ready) in plane.ready.iter_mut().enumerate() {
                    *ready = match pattern {
                        0 => false,
                        1 => true,
                        _ => (i * 13 + i / (plane.width / 4)) % pattern == 0,
                    };
                }
                if pattern == 4 {
                    plane.tile.left = 8;
                    plane.tile.top = 8;
                    plane.tile.first_left = 20;
                    plane.tile.first_bottom = 24;
                    plane.tile.right = 92;
                    plane.tile.bottom = 92;
                }
                for y in (0..=64).step_by(8) {
                    for x in (0..=64).step_by(8) {
                        check::<17>(2, &plane, x, y);
                        check::<33>(3, &plane, x, y);
                        check::<65>(4, &plane, x, y);
                        check::<129>(5, &plane, x, y);
                    }
                }
            }
        }
    }

    #[test]
    fn uncoded_blocks_match_explicit_zero_residuals() {
        for log2 in 2..=5 {
            let b = Block { x: 4, y: 4, log2 };
            let n = b.side();
            let width = 2 * n + 4;
            for depth in [8, 10, 12, 16] {
                for flat in [true, false] {
                    // Leave unrelated rows and readiness bits as sentinels.
                    let make_plane = || {
                        let mut plane = Plane::new(width, width, depth).unwrap();
                        plane.samples.bytes.fill(0xa5);
                        for i in 3..4 + 2 * n {
                            let v = (1 << depth) - if flat { 3 } else { i as i32 };
                            plane.samples.set(3 * plane.stride + i, v);
                            plane.samples.set(i * plane.stride + 3, v);
                            plane.ready[i / 4] = true;
                            plane.ready[i / 4 * (width / 4)] = true;
                        }
                        plane
                    };
                    let (mut actual, mut expected) = (make_plane(), make_plane());
                    for mode in 0..35 {
                        let mut zeros = [0; 1024];
                        reconstruct(
                            &mut actual,
                            b,
                            mode,
                            true,
                            Some(true),
                            None,
                            Default::default(),
                        );
                        reconstruct(
                            &mut expected,
                            b,
                            mode,
                            true,
                            Some(true),
                            Some(&mut zeros),
                            Default::default(),
                        );
                        assert_eq!(actual.samples.bytes, expected.samples.bytes);
                        assert_eq!(actual.ready, expected.ready);
                    }
                    assert!(actual.stride > width);
                    let bytes = actual.samples.bytes_per_sample();
                    for row in actual.samples.bytes.chunks_exact(actual.stride * bytes) {
                        assert!(row[width * bytes..].iter().all(|&v| v == 0xa5));
                    }
                }
            }
        }
    }

    #[test]
    fn main10_deferred_columns_match_dense_scalar_including_padding() {
        check_column_reconstruction(10);
    }

    #[test]
    fn byte_columns_match_dense_scalar_including_padding() {
        check_column_reconstruction(8);
    }

    #[test]
    fn byte_columns_preserve_both_edges_for_strong_smoothing() {
        use super::super::PictureInit;
        let init = PictureInit::Direct {
            tile_rows: false,
            columns: true,
            sao: false,
            intra_ctb_side: 0,
        };
        let mut plane = Plane::with_storage(68, 68, 8, init, vec![]).unwrap();
        let block = Block {
            x: 4,
            y: 4,
            log2: 5,
        };
        plane.ready_columns.fill(1);
        plane.ready_columns[0] = 17;
        // From bottom left to top right the endpoints and midpoints lie
        // on a line. Only strong smoothing reconstructs the missing ramp.
        let corner = 3 * plane.stride + 3;
        for i in [0, 32, 64] {
            plane.samples.set(corner + i * plane.stride, 128 - i as i32);
            plane.samples.set(corner + i, 128 + i as i32);
        }
        for mode in [0, 2, 18, 34] {
            let mut border = Border::<129>::gather(&plane, block, mode);
            border.filter(mode, 32, true, 8);
            assert_eq!(border.0, std::array::from_fn(|i| 64 + i as i32));
        }
    }

    fn check_column_reconstruction(depth: u8) {
        use super::super::PictureInit;
        use crate::Acceleration::{Auto, Scalar};
        use de265_simd::Kernels;

        let columns = PictureInit::Direct {
            tile_rows: false,
            columns: true,
            sao: false,
            intra_ctb_side: 0,
        };
        for log2 in 2..=5 {
            let block = Block { x: 8, y: 8, log2 };
            let n = block.side();
            let side = 2 * n + 12;
            // Limit the top extension by the tile and the left extension
            // by the last allocated row. The dense plane has all rows.
            for extra in [0, 4, n] {
                let rows = block.y + n + extra;
                let mut compact = Plane::with_storage(side, side, depth, columns, vec![]).unwrap();
                let mut dense = Plane::new(side, side, depth).unwrap();
                compact.tile.right = block.x + 2 * n - extra;
                dense.tile = compact.tile;
                let bytes = compact.samples.bytes_per_sample();
                assert!(compact.ready.is_empty());
                compact
                    .samples
                    .bytes
                    .truncate(bytes * compact.stride * rows);
                dense.samples.bytes.fill(0xa5);
                for i in 0..compact.stride * rows {
                    dense
                        .samples
                        .set(i, ((i * i * 131 + 17 * i) & ((1 << depth) - 1)) as i32);
                }
                let initial = dense.samples.bytes.clone();
                let end = compact.samples.bytes.len();
                for mode in 0..=34 {
                    for luma in [false, true] {
                        for coded in [false, true] {
                            compact.samples.bytes.copy_from_slice(&initial[..end]);
                            dense.samples.bytes.copy_from_slice(&initial);
                            compact.ready_columns.fill(2);
                            compact.ready_columns[..2].fill((rows / 4) as u32);
                            for (i, ready) in dense.ready.iter_mut().enumerate() {
                                *ready =
                                    i / (side / 4) < compact.ready_columns[i % (side / 4)] as usize;
                            }
                            for (p, acceleration) in [(&mut dense, Scalar), (&mut compact, Auto)] {
                                let mut residual: Vec<_> = (0..n * n)
                                    .map(|i| match i % 7 {
                                        0 => i32::MIN,
                                        1 => i32::MAX,
                                        _ => ((i as i32 * 59) & 511) - 256,
                                    })
                                    .collect();
                                reconstruct(
                                    p,
                                    block,
                                    mode,
                                    luma,
                                    luma.then_some(true),
                                    coded.then_some(&mut residual),
                                    Kernels::new(acceleration),
                                );
                            }
                            assert_eq!(
                                compact.samples.bytes,
                                &dense.samples.bytes[..end],
                                "n={n} extra={extra} mode={mode} luma={luma} coded={coded}"
                            );
                            for (i, &ready) in dense.ready.iter().enumerate() {
                                assert_eq!(
                                    ready,
                                    i / (side / 4) < compact.ready_columns[i % (side / 4)] as usize
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn main10_all_modes_match_scalar_with_random_borders_and_extreme_residuals() {
        use crate::Acceleration::{Neon, Scalar};
        use de265_simd::Kernels;
        let mut seed = 0x4152_ab19_u32;
        let mut rand = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as i32
        };
        for log2 in 2..=5 {
            let b = Block { x: 4, y: 4, log2 };
            let n = b.side();
            let side = 4 + 2 * n;
            for luma in [false, true] {
                for pattern in 0..4 {
                    let mut original = Plane::new(side, side, 10).unwrap();
                    original.samples.bytes.fill(0xa5);
                    for i in 3..side {
                        let sample = |v| match pattern {
                            1 => (v & 1) * 1023,
                            2 => 1023 - (v & 3),
                            _ => v & 1023,
                        };
                        original
                            .samples
                            .set(3 * original.stride + i, sample(rand()));
                        original
                            .samples
                            .set(i * original.stride + 3, sample(rand()));
                        original.ready[i / 4] = pattern != 3 || rand() & 1 == 0;
                        original.ready[i / 4 * (side / 4)] = pattern != 3 || rand() & 1 == 0;
                    }
                    for mode in 0..=34 {
                        let residual: Vec<_> = (0..n * n)
                            .map(|i| match i % 17 {
                                0 => i32::MIN,
                                1 => i32::MAX,
                                2 => i32::from(i16::MIN),
                                3 => i32::from(i16::MAX),
                                4 => 0,
                                _ => (rand() & 2047) - 1024,
                            })
                            .collect();
                        let run = |level, coded: bool| {
                            let mut p = Plane::new(side, side, 10).unwrap();
                            p.samples.bytes.copy_from_slice(&original.samples.bytes);
                            p.ready.copy_from_slice(&original.ready);
                            let mut values = residual.clone();
                            reconstruct(
                                &mut p,
                                b,
                                mode,
                                luma,
                                luma.then_some(pattern != 0),
                                coded.then_some(&mut values),
                                Kernels::new(level),
                            );
                            (p.samples.bytes, p.ready)
                        };
                        assert_eq!(
                            run(Neon, true),
                            run(Scalar, true),
                            "n={n} mode={mode} luma={luma} pattern={pattern}"
                        );
                        if n == 4 {
                            assert_eq!(
                                run(Neon, false),
                                run(Scalar, false),
                                "uncoded n={n} mode={mode} luma={luma} pattern={pattern}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn missing_borders_and_clipping_in_all_modes_and_sizes() {
        for log2 in 2..=5 {
            let b = Block { x: 0, y: 0, log2 };
            let n = b.side();
            for depth in 8..=16 {
                let mut plane = Plane::new(n, n, depth).unwrap();
                for mode in 0..35 {
                    let mut res = vec![0; n * n];
                    res[0] = -(1 << depth);
                    res[1] = 1 << depth;
                    reconstruct(
                        &mut plane,
                        b,
                        mode,
                        true,
                        Some(true),
                        Some(&mut res),
                        Default::default(),
                    );
                    assert_eq!(plane.samples.get(0), 0);
                    assert_eq!(plane.samples.get(1), (1 << depth) - 1);
                    for i in 2..n * n {
                        let pos = (i / n) * plane.stride + i % n;
                        assert_eq!(plane.samples.get(pos), 1 << (depth - 1));
                    }
                }
            }
        }
    }

    impl<const LEN: usize> Border<LEN> {
        fn angular_reference(&self, n: usize, mode: u8, res: &mut [i32], edge: bool, depth: u8) {
            let vertical = mode >= 18;
            let angle = ANGLES[mode as usize];
            let sign = if vertical { 1 } else { -1 };
            let sample = |i: i32| {
                let idx = if i < 0 {
                    -((i * INVERSE[usize::from(mode - 11)] + 128) >> 8)
                } else {
                    i
                };
                self.0[(Self::ORIGIN as i32 + sign * idx) as usize]
            };
            for line in 0..n {
                let displacement = (line as i32 + 1) * angle;
                let frac = displacement & 31;
                for i in 0..n {
                    let idx = i as i32 + 1 + (displacement >> 5);
                    let pred = if edge && angle == 0 && i == 0 {
                        let opposite =
                            self.0[(Self::ORIGIN as i32 - sign * (line as i32 + 1)) as usize];
                        (sample(1) + ((opposite - self.0[Self::ORIGIN]) >> 1))
                            .clamp(0, (1 << depth) - 1)
                    } else if frac == 0 {
                        sample(idx)
                    } else {
                        ((32 - frac) * sample(idx) + frac * sample(idx + 1) + 16) >> 5
                    };
                    let pos = if vertical { line * n + i } else { i * n + line };
                    res[pos] += pred;
                }
            }
        }
    }

    #[test]
    fn reconstruct_four_matches_scalar_with_missing_neighbours_and_clipping() {
        use crate::Acceleration::*;
        use de265_simd::Kernels;
        let b = Block {
            x: 4,
            y: 4,
            log2: 2,
        };
        let mut seed = 177u32;
        // Left, below-left, corner, above and above-right are independent.
        for mask in 0..32 {
            for luma in [true, false] {
                for mode in 0..=34 {
                    let mut src = [0; 16 * 16];
                    for byte in &mut src {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        *byte = (seed >> 24) as u8;
                    }
                    let run = |level| {
                        let mut plane = Plane::new(16, 16, 8).unwrap();
                        plane.samples.bytes[..src.len()].copy_from_slice(&src);
                        for (i, pos) in [4, 8, 0, 1, 2].into_iter().enumerate() {
                            plane.ready[pos] = mask & (1 << i) != 0;
                        }
                        let mut res = if mask & 1 == 0 {
                            [0; 16]
                        } else {
                            [
                                i32::MIN,
                                1,
                                -1,
                                2,
                                0,
                                -111,
                                127,
                                -20,
                                31,
                                -255,
                                255,
                                42,
                                3,
                                -3,
                                128,
                                i32::MAX,
                            ]
                        };
                        reconstruct(
                            &mut plane,
                            b,
                            mode,
                            luma,
                            Some(true),
                            Some(&mut res),
                            Kernels::new(level),
                        );
                        (plane.samples.bytes, plane.ready)
                    };
                    let expected = run(Scalar);
                    assert!(expected.1[5]);
                    for level in [Sse41, Avx2, Neon] {
                        if Kernels::new(level).level() == level {
                            assert_eq!(run(level), expected, "{level:?} {mode} {mask} {luma}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reconstruct_eight_matches_scalar_with_filtered_edges_and_clipping() {
        use de265_simd::{Acceleration::*, Kernels};
        let b = Block {
            x: 8,
            y: 8,
            log2: 3,
        };
        for mask in 0..32 {
            for mode in 2..=34 {
                for luma in [true, false] {
                    let run = |level| {
                        let mut plane = Plane::new(32, 32, 8).unwrap();
                        for (i, byte) in plane.samples.bytes.iter_mut().enumerate() {
                            *byte = (i * i * 53 + mask * 29 + i * 37) as u8;
                        }
                        // Corner, above, above-right, left, below-left.
                        for (bit, cells) in [[9, 9], [10, 11], [12, 13], [17, 25], [33, 41]]
                            .iter()
                            .enumerate()
                        {
                            for &i in cells {
                                plane.ready[i] = mask & (1 << bit) != 0;
                            }
                        }
                        let mut res: [i32; 64] = std::array::from_fn(|i| match i {
                            0 => i32::MAX,
                            63 => i32::MIN,
                            _ => ((i * 29 + mask) % 191) as i32 - 95,
                        });
                        reconstruct(
                            &mut plane,
                            b,
                            mode,
                            luma,
                            luma.then_some(true),
                            Some(&mut res),
                            Kernels::new(level),
                        );
                        (plane.samples.bytes, plane.ready)
                    };
                    let expected = run(Scalar);
                    for level in [Avx2, Neon] {
                        if Kernels::new(level).level() == level {
                            assert_eq!(
                                run(level),
                                expected,
                                "{level:?} mode={mode} mask={mask} luma={luma}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn angular_modes_match_direct_projection_and_preserve_padding() {
        fn check<const LEN: usize>(log2: u8) {
            let b = Block { x: 4, y: 4, log2 };
            let n = b.side();
            let w = 2 * n + 4;
            for gaps in [false, true] {
                let mut plane = Plane::new(w, w, 8).unwrap();
                assert!(plane.stride > w);
                plane.samples.bytes.fill(0xa5);
                for i in 3..w {
                    plane.samples.bytes[3 * plane.stride + i] = (i * 47 + 11) as u8;
                    plane.samples.bytes[i * plane.stride + 3] = (i * 73 + 5) as u8;
                    plane.ready[i / 4] = !gaps || i / 4 % 3 != 0;
                    plane.ready[i / 4 * (w / 4)] = !gaps || i / 4 % 3 == 1;
                }
                let pixels = plane.samples.bytes.clone();
                let ready = plane.ready.clone();
                for mode in 2..=34 {
                    for smoothing in [None, Some(false), Some(true)] {
                        plane.samples.bytes.copy_from_slice(&pixels);
                        plane.ready.copy_from_slice(&ready);
                        let mut edge = Border::<LEN>::gather_runs::<false>(&plane, b);
                        if let Some(strong) = smoothing {
                            edge.filter(mode, n, strong, 8);
                        }
                        let mut prediction = vec![0; n * n];
                        edge.angular_reference(
                            n,
                            mode,
                            &mut prediction,
                            smoothing.is_some() && n < 32,
                            8,
                        );
                        let mut res: Vec<i32> = (0..n * n)
                            .map(|i| match i {
                                0 => i32::MIN,
                                1 => i32::MAX,
                                _ => (i * 37 % 511) as i32 - 255,
                            })
                            .collect();
                        let mut expected = pixels.clone();
                        let mut expected_ready = ready.clone();
                        for (i, &pred) in prediction.iter().enumerate() {
                            let (x, y) = (b.x + i % n, b.y + i / n);
                            expected[y * plane.stride + x] =
                                res[i].saturating_add(pred).clamp(0, 255) as u8;
                            expected_ready[y / 4 * (w / 4) + x / 4] = true;
                        }
                        reconstruct(
                            &mut plane,
                            b,
                            mode,
                            smoothing.is_some(),
                            smoothing,
                            Some(&mut res),
                            Default::default(),
                        );
                        assert_eq!(
                            plane.samples.bytes, expected,
                            "n={n} mode={mode} gaps={gaps}"
                        );
                        assert_eq!(plane.ready, expected_ready);
                    }
                }
            }
        }
        check::<33>(3);
        check::<65>(4);
        check::<129>(5);
    }

    #[test]
    fn angular_matches_direct_projection() {
        fn check<const LEN: usize>() {
            let n = LEN / 4;
            for mode in 2..=34 {
                for depth in [8, 10, 16] {
                    let data: [i32; LEN] =
                        std::array::from_fn(|i| ((i * i * 179) % (1 << depth)) as i32);
                    for edge in [false, true] {
                        let mut expected: Vec<i32> = (0..n * n).map(|i| i as i32 - 300).collect();
                        let mut actual = expected.clone();
                        Border(data).angular_reference(n, mode, &mut expected, edge, depth);
                        Border(data).angular(n, mode, &mut actual, edge, depth);
                        assert_eq!(actual, expected, "n={n} mode={mode} depth={depth}");
                    }
                }
            }
        }
        check::<17>();
        check::<33>();
        check::<65>();
        check::<129>();
    }

    #[test]
    fn negative_angles_project_onto_the_opposite_border() {
        let mut p = Border::<129>(std::array::from_fn(|i| i as i32));
        let mut res = [0; 16];
        p.angular(4, 18, &mut res, false, 8);
        assert_eq!(
            res,
            [64, 65, 66, 67, 63, 64, 65, 66, 62, 63, 64, 65, 61, 62, 63, 64]
        );
    }
}

#[test]
fn planar_matches_scalar_on_asymmetric_borders() {
    use crate::Acceleration::*;
    fn check<const LEN: usize>() {
        let n = LEN / 4;
        let border = Border::<LEN>(std::array::from_fn(|i| (i * i * 179 % 65536) as i32));
        let input: Vec<i32> = (0..n * n).map(|i| i as i32 - 300).collect();
        let mut expected = input.clone();
        border.planar(n, &mut expected, de265_simd::Kernels::new(Scalar));
        for level in [Sse41, Avx2, Neon] {
            let mut out = input.clone();
            border.planar(n, &mut out, de265_simd::Kernels::new(level));
            assert_eq!(out, expected);
        }
    }
    check::<17>();
    check::<33>();
    check::<65>();
    check::<129>();
}

#[cfg(test)]
pub(super) fn benchmark() {
    use std::hint::black_box;
    let border = Border::<129>(std::array::from_fn(|i| (i * 149 % 1024) as i32));
    let mut dst = [0; 256];
    super::time_kernel("planar 16x16", 30_000, |kernels| {
        dst.fill(0);
        black_box(&border).planar(16, &mut dst, kernels);
        black_box(&dst);
    });
    for (log2, name) in [(2, "intra 4x4"), (3, "intra 8x8")] {
        let b = Block { x: 8, y: 8, log2 };
        let mut plane = Plane::new(32, 32, 8).unwrap();
        plane.ready.fill(true);
        for (i, v) in plane.samples.bytes.iter_mut().enumerate() {
            *v = (i * i * 17 + i * 31) as u8;
        }
        let mut mode = 2;
        super::time_kernel(name, 100_000, |kernels| {
            let mut residual = [0; 64];
            reconstruct(
                &mut plane,
                b,
                mode,
                true,
                Some(true),
                Some(&mut residual[..b.side() * b.side()]),
                kernels,
            );
            black_box(&plane.samples.bytes);
            mode = if mode == 34 { 2 } else { mode + 1 };
        });
    }
}
