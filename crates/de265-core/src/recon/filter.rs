// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Copyright (c) 2026 Dirk Farin <dirk.farin@gmail.com>
// 2026-12-15: Rust port of deblock.cc, fallback-deblk.h and sao.cc.

use super::{
    transform::chroma_qp, workers::Pool, Filters, Picture, PictureMap, Plane, Result, Samples,
    SlicePrefix,
};
use crate::ctu::{Sao, SaoMode};
use crate::{
    params::{Chroma, PpsPrefix},
    Error,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

// HEVC Table 8-23. Scale thresholds by 2^(BitDepth - 8) after lookup.
const BETA: [i32; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
    20, 22, 24, 26, 28, 30, 32, 34, 36, 38, 40, 42, 44, 46, 48, 50, 52, 54, 56, 58, 60, 62, 64,
];
const TC: [i32; 54] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3,
    3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 9, 10, 11, 13, 14, 16, 18, 20, 22, 24,
];

// Four parallel lines of samples crossing one edge. p is the left or
// upper block, q the right or lower block. Both sides read the old values.
struct Edge {
    start: usize,
    along: usize,
    across: usize,
    write_p: bool,
    write_q: bool,
}

#[inline]
fn strong([a, b, c, d]: [i32; 4], [e, f, ..]: [i32; 4], limit: i32) -> [i32; 3] {
    [
        ((c + 2 * b + 2 * a + 2 * e + f + 4) >> 3).clamp(a - limit, a + limit),
        ((c + b + a + e + 2) >> 2).clamp(b - limit, b + limit),
        ((2 * d + 3 * c + b + a + e + 4) >> 3).clamp(c - limit, c + limit),
    ]
}

fn weak([a, b, c, _]: [i32; 4], delta: i32, limit: i32, second: bool) -> [i32; 2] {
    let extra = if second {
        ((((c + a + 1) >> 1) - b + delta) >> 1).clamp(-limit, limit)
    } else {
        0
    };
    [a + delta, b + extra]
}

impl Edge {
    #[inline]
    fn luma(&self, data: &mut Samples, beta: i32, tc: i32, kernels: de265_simd::Kernels) {
        if beta == 0 || tc == 0 {
            return;
        }
        if self.write_p
            && self.write_q
            && kernels.luma(
                &mut data.bytes,
                data.depth,
                self.start,
                [self.across, self.along],
                beta,
                tc,
            )
        {
            return;
        }
        self.luma_scalar(data, beta, tc)
    }

    fn luma_scalar(&self, data: &mut Samples, beta: i32, tc: i32) {
        let step = self.across;
        let mut dp = 0;
        let mut dq = 0;
        let mut smooth = true;
        let read = |data: &Samples, i: usize| -> ([i32; 4], [i32; 4]) {
            (
                [1, 2, 3, 4].map(|n| data.get(i - n * step)),
                [0, 1, 2, 3].map(|n| data.get(i + n * step)),
            )
        };
        // The two end lines decide filter strength for all four lines.
        let ends = [0, 3].map(|k| read(data, self.start + k * self.along));
        for (p, q) in ends {
            let a = (p[2] - 2 * p[1] + p[0]).abs();
            let b = (q[2] - 2 * q[1] + q[0]).abs();
            dp += a;
            dq += b;
            smooth &= 2 * (a + b) < beta >> 2
                && (p[3] - p[0]).abs() + (q[3] - q[0]).abs() < beta >> 3
                && (p[0] - q[0]).abs() < (5 * tc + 1) >> 1;
        }
        if dp + dq >= beta {
            return;
        }
        let limit = (beta + (beta >> 1)) >> 3;
        let lines = [
            ends[0],
            read(data, self.start + self.along),
            read(data, self.start + 2 * self.along),
            ends[1],
        ];
        for (k, (p, q)) in lines.into_iter().enumerate() {
            let i = self.start + k * self.along;
            if smooth {
                let a = strong(p, q, 2 * tc);
                let b = strong(q, p, 2 * tc);
                for j in 0..3 {
                    if self.write_p {
                        data.set(i - (j + 1) * step, a[j]);
                    }
                    if self.write_q {
                        data.set(i + j * step, b[j]);
                    }
                }
            } else {
                let delta = (9 * (q[0] - p[0]) - 3 * (q[1] - p[1]) + 8) >> 4;
                if delta.abs() >= tc * 10 {
                    continue;
                }
                let d = delta.clamp(-tc, tc);
                if self.write_p {
                    let [a, b] = weak(p, d, tc >> 1, dp < limit);
                    data.set(i - step, a);
                    data.set(i - 2 * step, b);
                }
                if self.write_q {
                    let [a, b] = weak(q, -d, tc >> 1, dq < limit);
                    data.set(i, a);
                    data.set(i + step, b);
                }
            }
        }
    }

    #[inline]
    fn chroma(&self, data: &mut Samples, tc: i32, kernels: de265_simd::Kernels) {
        if tc == 0
            || (data.depth == 8
                && self.write_p
                && self.write_q
                && kernels.chroma8(&mut data.bytes, self.start, [self.across, self.along], tc))
        {
            return;
        }

        self.chroma_scalar(data, tc)
    }

    fn chroma_scalar(&self, data: &mut Samples, tc: i32) {
        let step = self.across;
        for k in 0..4 {
            let i = self.start + k * self.along;
            let p = data.get(i - step);
            let q = data.get(i);
            let delta = ((4 * (q - p) + data.get(i - 2 * step) - data.get(i + step) + 4) >> 3)
                .clamp(-tc, tc);
            if self.write_p {
                data.set(i - step, p + delta);
            }
            if self.write_q {
                data.set(i, q - delta);
            }
        }
    }
}

// Store per-CTB decisions, since a picture can contain multiple independent
// slices and both loop filters run after the last segment is available.
#[derive(Clone, Copy, Default)]
pub(super) struct Region {
    pub slice: u32,
    pub table: u32,
    pub tile: u32,
    pub across: bool,
    pub deblock: crate::params::Deblocking,
}

impl Region {
    fn allows_sao(self, other: Self) -> bool {
        self.tile == other.tile
            && match self.slice.cmp(&other.slice) {
                std::cmp::Ordering::Equal => true,
                std::cmp::Ordering::Less => other.across,
                std::cmp::Ordering::Greater => self.across,
            }
    }
}

struct Component {
    map: Arc<PictureMap>,
    pps: Arc<PpsPrefix>,
    filters: Filters,
    c: usize,
    plane: Plane,
}

impl Component {
    fn run(mut self, stop: &AtomicBool) -> Result<(usize, Plane)> {
        if stop.load(Ordering::Acquire) {
            return Err(Error::WorkerFailed);
        }
        self.map
            .filter_plane(&self.pps, self.filters, self.c, &mut self.plane)?;
        Ok((self.c, self.plane))
    }
}

impl Picture {
    // Only the assembled picture retires these maps. Worker rows
    // remain reusable and a partial picture still needs prediction.
    pub(super) fn release_prediction_maps(&mut self) {
        debug_assert!(self.next.is_none());
        for plane in &mut self.planes {
            plane.ready = Vec::new();
            plane.ready_columns = Vec::new();
        }
        // With packed edges the rolling cells serve only prediction.
        // Retire them before allocating SAO scratch. Dense maps can
        // still contain protection flags and inter prediction state.
        if !self.map.intra_edges.is_empty() && !self.map.sao.is_empty() {
            self.map.cells = Vec::new();
        }
    }

    pub(super) fn filter(
        mut self,
        slice: &SlicePrefix,
        filters: Filters,
        pool: &Pool,
    ) -> Result<Self> {
        // Neither filtering nor reference storage uses these maps.
        self.release_prediction_maps();
        if matches!(filters, Filters::None | Filters::Sao) {
            self.map.intra_edges = Vec::new();
        }
        if filters == Filters::None {
            return Ok(self);
        }
        let pps = &slice.pps;
        let count = pps.sps.chroma.components();
        if pool.len() == 0 {
            if matches!(filters, Filters::Deblock | Filters::All)
                && !self.map.rows_filtered
                && pps.sps.chroma == crate::params::Chroma::Yuv420
                && self.map.uniform_deblock()
            {
                // Only a fully intra picture without PCM or bypass may
                // reuse the first edge decision for both groups of four.
                if slice.fields.kind == crate::params::SliceType::I
                    && self.map.single_slice_or_intra()
                    && !pps.transquant_bypass
                    && pps.sps.pcm.is_none()
                {
                    self.map.deblock_420::<true>(pps, &mut self.planes);
                } else {
                    self.map.deblock_420::<false>(pps, &mut self.planes);
                }
                // All three components have finished deblocking.
                self.map.intra_edges = Vec::new();
                if filters == Filters::All {
                    for (c, plane) in self.planes.iter_mut().enumerate() {
                        self.map.apply_sao(pps, c, plane)?;
                    }
                }
            } else {
                for (c, plane) in self.planes.iter_mut().take(count).enumerate() {
                    self.map.filter_plane(pps, filters, c, plane)?;
                }
            }
        } else if self.map.needs_filter_jobs(filters, count) {
            let map = Arc::new(self.map);
            let mut planes = self.planes.map(Some);
            let jobs = planes
                .iter_mut()
                .take(count)
                .enumerate()
                .map(|(c, p)| Component {
                    map: Arc::clone(&map),
                    pps: Arc::clone(pps),
                    filters,
                    c,
                    plane: p.take().expect("each plane moves exactly once"),
                })
                .collect::<Vec<_>>();
            pool.run(false, jobs, Component::run, |(c, plane)| {
                planes[c] = Some(plane)
            })?;
            self.planes = planes.map(|p| p.expect("all filter jobs returned"));
            self.map = Arc::try_unwrap(map).map_err(|_| Error::WorkerFailed)?;
        }
        // Do not keep a picture-wide filter grid while waiting for a
        // suffix SEI or the next picture boundary. Only cells are recycled.
        self.map.intra_edges = Vec::new();
        Ok(self)
    }
}

// Match the PROTECTED flag set by the coding tree. PCM samples participate
// in SAO unless the SPS explicitly disables filtering. Bypass can
// independently protect any CU, including a PCM CU.
fn sao_may_have_protected_samples(pps: &PpsPrefix) -> bool {
    pps.transquant_bypass || pps.sps.pcm.as_ref().is_some_and(|p| p.disable_filter)
}

impl PictureMap {
    // Decide only after assembling every segment. A different slice can
    // enable deblocking, or just one chroma CTB can still need SAO. WPP
    // rows filtered during reconstruction may still have seams to finish.
    fn needs_filter_jobs(&self, filters: Filters, components: usize) -> bool {
        (matches!(filters, Filters::Deblock | Filters::All)
            && self.regions.iter().any(|r| !r.deblock.disabled))
            || (matches!(filters, Filters::Sao | Filters::All)
                && self
                    .sao
                    .iter()
                    .any(|ctb| ctb[..components].iter().any(|s| s.mode != SaoMode::Off)))
    }

    // No filter reads another component's samples. Each job completes both
    // deblocking passes before SAO reads an immutable view of that plane.
    fn filter_plane(
        &self,
        pps: &PpsPrefix,
        filters: Filters,
        c: usize,
        plane: &mut Plane,
    ) -> Result<()> {
        if matches!(filters, Filters::Deblock | Filters::All) {
            self.deblock(pps, c, plane);
        }
        if matches!(filters, Filters::Sao | Filters::All) {
            self.apply_sao(pps, c, plane)?;
        }
        Ok(())
    }

    fn deblock(&self, pps: &PpsPrefix, c: usize, plane: &mut Plane) {
        if self.regions.iter().all(|r| r.deblock.disabled) {
            return;
        }
        // Edges eight samples apart never touch the same samples. Visit
        // them in raster order within each pass to keep the map cache hot.
        if self.rows_filtered {
            // Horizontal edges read at most four lines on each side.
            // CTB seams are disjoint from every inner edge at multiples of 8.
            // Even the smallest 4:2:0 CTB has eight chroma rows.
            let (_, sy) = pps.sps.chroma.subsampling(c);
            self.deblock_pass::<false>(pps, c, plane, 0, (1 << pps.sps.log2_ctb) / sy);
        } else {
            self.deblock_pass::<true>(pps, c, plane, 0, 4);
            self.deblock_pass::<false>(pps, c, plane, 0, 8);
        }
    }

    pub(super) fn deblock_row(&self, pps: &PpsPrefix, c: usize, plane: &mut Plane, skip: usize) {
        self.deblock_pass::<true>(pps, c, plane, skip, 4);
        self.deblock_pass::<false>(pps, c, plane, skip, 8);
    }

    // A full-width WPP row in one slice and tile. The top neighbour is
    // prediction storage only. Leave its seam for the assembled picture.
    pub(super) fn deblock_420_row(&self, pps: &PpsPrefix, planes: &mut [Plane; 3], skip: usize) {
        let (plane, chroma) = planes.split_first_mut().unwrap();
        let end = plane.height;
        self.edges::<true, true, false>(pps, 0, plane, chroma, (skip..end).step_by(4));
        self.edges::<false, true, false>(pps, 0, plane, chroma, (skip + 8..end).step_by(8));
    }

    fn deblock_pass<const VERTICAL: bool>(
        &self,
        pps: &PpsPrefix,
        c: usize,
        plane: &mut Plane,
        skip: usize,
        dy: usize,
    ) {
        let start = if VERTICAL { skip } else { skip + dy };
        let rows = (start..plane.height).step_by(dy);
        self.edges::<VERTICAL, false, false>(pps, c, plane, &mut [], rows);
    }

    fn uniform_deblock(&self) -> bool {
        let first = self.regions[0];
        // Inter pictures can also share edge decisions between components.
        // Identical table indices preserve motion comparisons across slices.
        self.regions.iter().all(|r| {
            r.tile == first.tile
                && (if first.across {
                    r.across
                } else {
                    r.slice == first.slice
                })
                && r.table == first.table
                && r.deblock == first.deblock
        })
    }

    fn single_slice_or_intra(&self) -> bool {
        // A final I slice alone cannot rule out earlier P/B slices.
        // prepare_motion allocates for every inter slice. Recycled motion
        // storage can only make us fall back to the single-slice test.
        self.motions.is_empty()
            || self
                .regions
                .iter()
                .all(|r| r.slice == self.regions[0].slice)
    }

    fn deblock_420<const PAIR_INTRA: bool>(&self, pps: &PpsPrefix, planes: &mut [Plane; 3]) {
        self.deblock_420_span::<PAIR_INTRA>(pps, planes, 0..planes[0].width);
    }

    // All CTBs in this tile belong to one segment. Vertical edges are
    // eight samples apart and their four-sample read windows are disjoint.
    // Horizontal edges depend on those results. At a shared vertical seam
    // defer one four-chroma-sample group (eight luma samples) on each side.
    pub(super) fn deblock_tile(&self, pps: &PpsPrefix, planes: &mut [Plane; 3], left: usize) {
        let width = planes[0].width;
        let mut span = 0..width;
        if pps.filter_across_tiles {
            if left != 0 {
                span.start += 8;
            }
            if left + width < pps.sps.coded_width as usize {
                span.end -= 8;
            }
        }
        self.deblock_420_span::<false>(pps, planes, span);
    }

    // Only a complete single-segment picture can reach this pass. The
    // shared parameters allow joint 4:2:0 filtering across its tile seams.
    pub(super) fn deblock_tile_seams(&self, pps: &PpsPrefix, planes: &mut [Plane; 3]) {
        if !pps.filter_across_tiles {
            return;
        }
        let (y, chroma) = planes.split_first_mut().unwrap();
        let log = pps.sps.log2_ctb;
        let columns = pps.grid.columns();
        let seams = columns[1..columns.len() - 1]
            .iter()
            .map(|&col| (col as usize) << log);
        for x in seams.clone() {
            self.filter_edges::<true, true, false, false>(
                pps,
                0,
                y,
                chroma,
                (0..y.height).step_by(4),
                x..x + 1,
            );
        }
        // Process each horizontal seam once across the whole picture.
        // Other horizontal edges lack only the strips beside column seams.
        for pair in pps.grid.rows().windows(2) {
            let top = (pair[0] as usize) << log;
            let end = ((pair[1] as usize) << log).min(y.height);
            if top != 0 {
                self.edges::<false, true, false>(pps, 0, y, chroma, (top..top + 1).step_by(1));
            }
            for x in seams.clone() {
                self.filter_edges::<false, true, false, false>(
                    pps,
                    0,
                    y,
                    chroma,
                    (top + 8..end).step_by(8),
                    x - 8..x + 8,
                );
            }
        }
    }

    fn deblock_420_span<const PAIR_INTRA: bool>(
        &self,
        pps: &PpsPrefix,
        planes: &mut [Plane; 3],
        horizontal: std::ops::Range<usize>,
    ) {
        if self.regions[0].deblock.disabled {
            return;
        }
        let (plane, chroma) = planes.split_first_mut().unwrap();
        // A coding unit covers whole 8x8 squares, so the QP is constant in
        // each square. An intra transform edge on the deblocking grid spans
        // a whole side of that square, even for four 4x4 sub-transforms.
        // Share the boundary and thresholds but test smoothness separately
        // for the two groups of four luma lines.
        let step = if PAIR_INTRA { 8 } else { 4 };
        // A horizontal edge uses four luma lines on either side (two
        // chroma lines). Finish every vertical edge in the strip before
        // starting horizontal edges, including its upper seam. No reads
        // reach the next strip. SAO still waits for the whole picture.
        for start in (0..plane.height).step_by(32) {
            let end = (start + 32).min(plane.height);
            self.edges::<true, true, PAIR_INTRA>(pps, 0, plane, chroma, (start..end).step_by(step));
            self.edge_span::<false, true, PAIR_INTRA>(
                pps,
                0,
                plane,
                chroma,
                (start.max(8)..end).step_by(8),
                horizontal.clone(),
            );
        }
    }

    fn edges<const VERTICAL: bool, const JOINT_420: bool, const PAIR_INTRA: bool>(
        &self,
        pps: &PpsPrefix,
        c: usize,
        plane: &mut Plane,
        chroma: &mut [Plane],
        rows: std::iter::StepBy<std::ops::Range<usize>>,
    ) {
        let start = if VERTICAL { 8 } else { 0 };
        self.edge_span::<VERTICAL, JOINT_420, PAIR_INTRA>(
            pps,
            c,
            plane,
            chroma,
            rows,
            start..plane.width,
        );
    }

    fn edge_span<const VERTICAL: bool, const JOINT_420: bool, const PAIR_INTRA: bool>(
        &self,
        pps: &PpsPrefix,
        c: usize,
        plane: &mut Plane,
        chroma: &mut [Plane],
        rows: std::iter::StepBy<std::ops::Range<usize>>,
        columns: std::ops::Range<usize>,
    ) {
        // Select the cell layout once per pass, outside the edge loop.
        // Inter and WPP joint passes always use the dense grid.
        if (!JOINT_420 || PAIR_INTRA) && !self.intra_edges.is_empty() {
            self.filter_edges::<VERTICAL, JOINT_420, PAIR_INTRA, true>(
                pps, c, plane, chroma, rows, columns,
            );
        } else {
            debug_assert!(self.intra_edges.is_empty());
            self.filter_edges::<VERTICAL, JOINT_420, PAIR_INTRA, false>(
                pps, c, plane, chroma, rows, columns,
            );
        }
    }

    fn filter_edges<
        const VERTICAL: bool,
        const JOINT_420: bool,
        const PAIR_INTRA: bool,
        const PACKED: bool,
    >(
        &self,
        pps: &PpsPrefix,
        c: usize,
        plane: &mut Plane,
        chroma: &mut [Plane],
        rows: std::iter::StepBy<std::ops::Range<usize>>,
        columns: std::ops::Range<usize>,
    ) {
        let (grid_stride, grid_log) = if PACKED {
            (self.stride / 2, 3)
        } else {
            (self.stride, 2)
        };
        let cell = |index: usize| {
            if PACKED {
                self.intra_edges[index].cell()
            } else {
                self.cells[index]
            }
        };
        let log = pps.sps.log2_ctb;
        // A worker owns only the CTBs in its local luma grid.
        let cols = (self.stride * 4).div_ceil(1 << log);
        let region = |x: usize, y: usize| self.regions[(y >> log) * cols + (x >> log)];
        // Shifting this mask by CU depth leaves CU side minus one.
        let ctb_mask = (1usize << log) - 1;
        let shift = plane.samples.depth - 8;
        let (sx, sy) = if JOINT_420 {
            (1, 1)
        } else {
            pps.sps.chroma.subsampling(c)
        };
        let stride = plane.stride;
        let (dx, across, along) = if VERTICAL {
            (8, 1, stride)
        } else {
            (4, stride, 1)
        };
        // In a vertical joint pass each entry gives the first line to
        // recheck relative to this strip, WPP row or tile seam. Fall back
        // to normal comparisons past 8K width or a u8 line offset.
        let first = rows.clone().next().unwrap_or(0);
        let mut resume = [0u8; 1024];
        for py in rows {
            let y = py * sy;
            // The joint pass has uniform parameters across the row. In a
            // WPP workspace the first CTB may belong to the top halo.
            let joint = if JOINT_420 {
                region(0, y)
            } else {
                Region::default()
            };
            let start = (y >> grid_log) * grid_stride;
            let step = if VERTICAL { 1 } else { grid_stride };
            let mut next = columns.start;
            while next < columns.end {
                let px = next;
                next += if PAIR_INTRA { 8 } else { dx };
                let x = px * sx;
                let index = start + (x >> grid_log);
                let q = cell(index);
                let (edge, pu) = if VERTICAL {
                    (super::Cell::LEFT, super::Cell::PU_LEFT)
                } else {
                    (super::Cell::TOP, super::Cell::PU_TOP)
                };
                // A skipped CU has just one PU and no transform splits.
                // In the joint pass px is a luma coordinate. The CU can
                // only have a vertical edge at its left end, or a
                // horizontal one across its entire top.
                let end_of_cu = |depth| (px | (ctb_mask >> depth)) + 1;
                let boundary = q.has(edge | pu);
                if !PAIR_INTRA && JOINT_420 && (VERTICAL || !boundary) && q.has(super::Cell::SKIP) {
                    next = end_of_cu(q.depth());
                    if VERTICAL && px / 8 < resume.len() && py - first < usize::from(resume[px / 8])
                    {
                        continue;
                    }
                }
                if !boundary {
                    continue;
                }
                let p = cell(index - step);
                // Chroma can only be changed next to an intra block.
                let inter = !PAIR_INTRA && (p.flags & q.flags & super::Cell::INTER) != 0;
                if !JOINT_420 && c != 0 && inter {
                    continue;
                }
                let (cur, prev) = if JOINT_420 {
                    (joint, joint)
                } else {
                    let cur = region(x, y);
                    let prev = region(x - usize::from(VERTICAL), y - usize::from(!VERTICAL));
                    if cur.deblock.disabled
                        || cur.tile != prev.tile
                        || (!cur.across && cur.slice != prev.slice)
                    {
                        continue;
                    }
                    (cur, prev)
                };
                let params = cur.deblock;
                if !PAIR_INTRA && p.has(super::Cell::PROTECTED) && q.has(super::Cell::PROTECTED) {
                    continue;
                }
                let strength = if !inter {
                    2
                } else if (q.has(edge)
                    && (p.has(super::Cell::NONZERO) || q.has(super::Cell::NONZERO)))
                    || self.motion_differs(
                        self.motions[index - step],
                        prev.table,
                        self.motions[index],
                        cur.table,
                    )
                {
                    1
                } else {
                    0
                };
                if strength == 0 {
                    if JOINT_420 && p.flags & q.flags & super::Cell::SKIP != 0 {
                        // Neither CU has residuals. Motion and references
                        // stay fixed until the smaller aligned CU ends.
                        let depth = p.depth().max(q.depth());
                        if !VERTICAL {
                            next = end_of_cu(depth);
                        } else if px / 8 < resume.len() {
                            let end = (py | (ctb_mask >> depth)) + 1;
                            resume[px / 8] = u8::try_from(end - first).unwrap_or(0);
                        }
                    }
                    continue;
                }
                let edge = Edge {
                    start: py * stride + px,
                    across,
                    along,
                    write_p: PAIR_INTRA || !p.has(super::Cell::PROTECTED),
                    write_q: PAIR_INTRA || !q.has(super::Cell::PROTECTED),
                };
                let qp = (i32::from(p.qp) + i32::from(q.qp) + 1) >> 1;
                let tc = |qp: i32| {
                    TC[(qp + 2 * (strength - 1) + i32::from(params.tc_offset)).clamp(0, 53)
                        as usize]
                        << shift
                };
                let data = &mut plane.samples;
                if JOINT_420 || c == 0 {
                    let beta = BETA[(qp + i32::from(params.beta_offset)).clamp(0, 51) as usize];
                    edge.luma(data, beta << shift, tc(qp), self.kernels);
                    if PAIR_INTRA {
                        let second = Edge {
                            start: edge.start + 4 * along,
                            ..edge
                        };
                        second.luma(data, beta << shift, tc(qp), self.kernels);
                    }
                    // Each eligible chroma edge coincides with a luma
                    // decision at twice the sample coordinates. Only a
                    // strength of two can affect either chroma plane.
                    if JOINT_420
                        && strength == 2
                        && x % (2 * dx) == 0
                        && y % (if VERTICAL { 8 } else { 16 }) == 0
                    {
                        for (c, component) in chroma.iter_mut().enumerate() {
                            let stride = component.stride;
                            let edge = Edge {
                                start: (y / 2) * stride + x / 2,
                                across: if VERTICAL { 1 } else { stride },
                                along: if VERTICAL { stride } else { 1 },
                                ..edge
                            };
                            let qpc =
                                chroma_qp(Chroma::Yuv420, qp + i32::from(pps.chroma_offsets[c]));
                            let index = (qpc + 2 + i32::from(params.tc_offset)).clamp(0, 53);
                            let limit = TC[index as usize] << (component.samples.depth - 8);
                            edge.chroma(&mut component.samples, limit, self.kernels);
                        }
                    }
                } else {
                    let qpi = qp + i32::from(pps.chroma_offsets[c - 1]);
                    let qpc = chroma_qp(pps.sps.chroma, qpi);
                    edge.chroma(data, tc(qpc), self.kernels);
                }
            }
        }
    }

    fn apply_sao(&self, pps: &PpsPrefix, c: usize, plane: &mut Plane) -> Result<()> {
        let sps = &pps.sps;
        let cols = sps.ctb_dimensions().0 as usize;
        if self.sao.iter().all(|s| s[c].mode == SaoMode::Off) {
            return Ok(());
        }
        let ch = (1usize << sps.log2_ctb) / sps.chroma.subsampling(c).1;
        let first = self.regions[0];
        let uniform = self
            .regions
            .iter()
            .all(|r| r.tile == first.tile && r.slice == first.slice);
        let mut scratch = SaoRow::new(plane, ch)?;
        for row in 0..self.sao.len() / cols {
            scratch.apply(self, pps, c, plane, row, uniform);
        }
        Ok(())
    }

    fn sao_row(
        &self,
        pps: &PpsPrefix,
        c: usize,
        plane: &Plane,
        row: usize,
        uniform: bool,
        dst: &mut Samples,
    ) {
        let sps = &pps.sps;
        let (sx, sy) = sps.chroma.subsampling(c);
        let cols = sps.ctb_dimensions().0 as usize;
        let cw = (1usize << sps.log2_ctb) / sx;
        let ch = (1usize << sps.log2_ctb) / sy;
        let y0 = row * ch;
        let y1 = (y0 + ch).min(plane.height);
        let stride = plane.stride;
        let base = y0 * stride;
        let bytes = plane.samples.bytes_per_sample();
        let may_protect = sao_may_have_protected_samples(pps);
        for col in 0..cols {
            let addr = row * cols + col;
            let sao = self.sao[addr][c];
            let x0 = col * cw;
            let region = self.regions[addr];
            let x1 = (x0 + cw).min(plane.width);
            let (mode, pad_x, pad_y) = match sao.mode {
                SaoMode::Off => continue,
                SaoMode::Band(pos) => (de265_simd::Sao::Band(pos), 0, 0),
                SaoMode::Edge(class) => {
                    let step = [1, stride, stride + 1, stride - 1][class as usize];
                    (
                        de265_simd::Sao::Edge(step),
                        usize::from(class != 1),
                        usize::from(class != 0),
                    )
                }
            };
            // In a uniform region, adjacent CTBs also supply valid
            // vector neighbours. Retain the scalar path at picture
            // edges and at potentially restricted tile/slice edges.
            let left = x0 + if uniform && x0 > 0 { 0 } else { pad_x };
            let right = x1
                - if uniform && x1 < plane.width {
                    0
                } else {
                    pad_x
                };
            let top = y0 + if uniform && y0 > 0 { 0 } else { pad_y };
            let bottom = y1
                - if uniform && y1 < plane.height {
                    0
                } else {
                    pad_y
                };
            // Inside a single tile and slice, any excluded pixels are at
            // picture borders where edge offsets cannot apply. Their
            // original samples are already present in the destination.
            if uniform && !may_protect && top < bottom && left < right {
                let start = top * stride + left;
                if self.kernels.sao_block(
                    &plane.samples.bytes,
                    &mut dst.bytes[(start - base) * bytes..],
                    start,
                    plane.samples.depth,
                    [stride, right - left, bottom - top],
                    mode,
                    sao.offsets,
                ) {
                    continue;
                }
            }
            for y in y0..y1 {
                let start = y * stride + left;
                let end = y * stride + right;
                let fast = y >= top
                    && y < bottom
                    && start < end
                    && !may_protect
                    && self.kernels.sao(
                        &plane.samples.bytes,
                        &mut dst.bytes[(start - base) * bytes..(end - base) * bytes],
                        start,
                        plane.samples.depth,
                        mode,
                        sao.offsets,
                    );
                let left_end = if fast { left } else { x1 };
                let right_start = if fast { right } else { x1 };
                for x in (x0..left_end).chain(right_start..x1) {
                    if may_protect
                        && self.cells[((y * sy) / 4) * self.stride + (x * sx) / 4]
                            .has(super::Cell::PROTECTED)
                    {
                        continue;
                    }
                    // Only edge samples can touch another CTB. Diagonal
                    // classes can reach a different slice at a corner.
                    if x == x0 || y == y0 || x + 1 == x0 + cw || y + 1 == y0 + ch {
                        if let SaoMode::Edge(class) = sao.mode {
                            let (dx, dy) =
                                [(1isize, 0isize), (0, 1), (1, 1), (1, -1)][class as usize];
                            let available = |sign: isize| {
                                let nx = x.wrapping_add_signed(dx * sign);
                                let ny = y.wrapping_add_signed(dy * sign);
                                nx < plane.width
                                    && ny < plane.height
                                    && region.allows_sao(self.regions[(ny / ch) * cols + nx / cw])
                            };
                            if !available(1) || !available(-1) {
                                continue;
                            }
                        }
                    }
                    let i = y * stride + x;
                    dst.set(
                        i - base,
                        plane.samples.get(i) + i32::from(offset(plane, x, y, sao)),
                    );
                }
            }
        }
    }
}

// SAO consults at most one line outside its CTB row. Keep the last
// filtered line pending until the next row has seen the old samples.
struct SaoRow {
    dst: Samples,
    stride_bytes: usize,
    delayed: bool,
    height: usize,
}

impl SaoRow {
    fn new(plane: &Plane, height: usize) -> Result<Self> {
        let stride_bytes = plane.stride * plane.samples.bytes_per_sample();
        Ok(Self {
            // The block kernel shares a pitch between the plane and scratch.
            // Copy whole rows so unused samples survive the delayed write.
            // One extra line at the end holds the delayed result. Scratch
            // is never exported, so it needs no C image guard.
            dst: Samples {
                depth: plane.samples.depth,
                bytes: super::allocated(stride_bytes * (height.min(plane.height) + 1))?,
            },
            stride_bytes,
            delayed: false,
            height,
        })
    }

    fn apply(
        &mut self,
        map: &PictureMap,
        pps: &PpsPrefix,
        c: usize,
        plane: &mut Plane,
        row: usize,
        uniform: bool,
    ) {
        let cols = pps.sps.ctb_dimensions().0 as usize;
        let units = &map.sao[row * cols..(row + 1) * cols];
        let stride = self.stride_bytes;
        let pending = self.dst.bytes.len() - stride;
        let y0 = row * self.height;
        let y1 = (y0 + self.height).min(plane.height);
        let start_byte = y0 * stride;
        let end_byte = y1 * stride;
        let active = units.iter().any(|u| u[c].mode != SaoMode::Off);
        if active {
            self.dst.bytes[..end_byte - start_byte]
                .copy_from_slice(&plane.samples.bytes[start_byte..end_byte]);
            map.sao_row(pps, c, plane, row, uniform, &mut self.dst);
        }
        if self.delayed {
            plane.samples.bytes[start_byte - stride..start_byte]
                .copy_from_slice(&self.dst.bytes[pending..]);
        }
        self.delayed = active && y1 < plane.height;
        if active {
            let limit = if self.delayed {
                end_byte - stride
            } else {
                end_byte
            };
            plane.samples.bytes[start_byte..limit]
                .copy_from_slice(&self.dst.bytes[..limit - start_byte]);
            if self.delayed {
                self.dst
                    .bytes
                    .copy_within(limit - start_byte..end_byte - start_byte, pending);
            }
        }
    }
}

// The caller owns the assembled picture. Filter a full-width WPP row
// only when its successor has arrived and both horizontal seams are final.
pub(super) struct RowFilter {
    ready: Vec<bool>,
    next: usize,
    sao: [Option<SaoRow>; 3],
}

impl RowFilter {
    pub(super) fn new(picture: &Picture, slice: &SlicePrefix) -> Result<Self> {
        let sps = &slice.pps.sps;
        let mut sao = [None, None, None];
        for (c, slot) in sao.iter_mut().enumerate() {
            if slice.fields.sao[c.min(1)] {
                *slot = Some(SaoRow::new(
                    &picture.planes[c],
                    (1 << sps.log2_ctb) / sps.chroma.subsampling(c).1,
                )?);
            }
        }
        Ok(Self {
            ready: super::allocated(sps.ctb_dimensions().1 as usize)?,
            next: 0,
            sao,
        })
    }

    pub(super) fn merge(&mut self, picture: &mut Picture, pps: &PpsPrefix, row: usize) {
        self.ready[row] = true;
        let map = &picture.map;
        let planes = &mut picture.planes;
        while self.next < self.ready.len() && self.ready[self.next] {
            let row = self.next;
            self.next += 1;
            if row > 0 {
                let y = row << pps.sps.log2_ctb;
                let (luma, chroma) = planes.split_first_mut().unwrap();
                map.edges::<false, true, false>(pps, 0, luma, chroma, (y..y + 1).step_by(1));
                self.apply(map, planes, pps, row - 1);
            }
            if self.next == self.ready.len() {
                self.apply(map, planes, pps, row);
            }
        }
    }

    fn apply(&mut self, map: &PictureMap, planes: &mut [Plane; 3], pps: &PpsPrefix, row: usize) {
        for (c, (slot, plane)) in self.sao.iter_mut().zip(planes).enumerate() {
            if let Some(scratch) = slot {
                scratch.apply(map, pps, c, plane, row, true);
            }
        }
    }
}

fn offset(plane: &Plane, x: usize, y: usize, sao: Sao) -> i16 {
    let stride = plane.stride;
    let i = y * stride + x;
    let v = plane.samples.get(i);
    match sao.mode {
        SaoMode::Off => 0,
        SaoMode::Band(pos) => {
            let band = (((v >> (plane.samples.depth - 5)) - i32::from(pos)) & 31) as usize;
            sao.offsets.get(band).copied().unwrap_or(0)
        }
        SaoMode::Edge(class) => {
            if (class != 1 && (x == 0 || x + 1 == plane.width))
                || (class != 0 && (y == 0 || y + 1 == plane.height))
            {
                return 0;
            }
            let step = [1, stride, stride + 1, stride - 1][class as usize];
            let sign = |other| (v - plane.samples.get(other)).signum();
            let [a, b, c, d] = sao.offsets;
            [a, b, 0, c, d][(sign(i - step) + sign(i + step) + 2) as usize]
        }
    }
}

#[test]
fn sao_interior_matches_scalar_at_unaligned_offsets_and_tails() {
    use crate::Acceleration::*;
    use de265_simd::Kernels;
    for depth in 8..=16 {
        let mut p = Plane::new(68, 4, depth).unwrap();
        let b = p.samples.bytes_per_sample();
        let stride = p.stride;
        for i in 0..stride * p.height {
            p.samples
                .set(i, ((i * 13337 + i * i * 97) & ((1 << depth) - 1)) as i32);
        }
        let start = stride + 1;
        for level in [Sse41, Avx2, Neon] {
            let kernels = Kernels::new(level);
            for n in [8, 9, 15, 16, 31, 62, 64] {
                for mode in (0..4).map(SaoMode::Edge).chain((0..32).map(SaoMode::Band)) {
                    let kind = match mode {
                        SaoMode::Band(pos) => de265_simd::Sao::Band(pos),
                        SaoMode::Edge(d) => {
                            de265_simd::Sao::Edge([1, stride, stride + 1, stride - 1][d as usize])
                        }
                        _ => unreachable!(),
                    };
                    let sao = Sao {
                        mode,
                        offsets: [32767, 1, -5, -32768],
                    };
                    let mut out = vec![0xa5; n * b + 2];
                    let ran = kernels.sao(
                        &p.samples.bytes,
                        &mut out[1..n * b + 1],
                        start,
                        depth,
                        kind,
                        sao.offsets,
                    );
                    assert_eq!(ran, depth <= 15 && kernels.level() != Scalar);
                    if ran {
                        let mut expected = Samples::new(n, depth).unwrap();
                        for x in 0..n {
                            expected.set(
                                x,
                                p.samples.get(start + x) + i32::from(offset(&p, 1 + x, 1, sao)),
                            );
                        }
                        assert_eq!(&out[1..n * b + 1], expected.bytes);
                    }
                    assert_eq!((out[0], out[n * b + 1]), (0xa5, 0xa5));
                }
            }
        }
    }
}

#[test]
fn luma_edge_directions_match_scalar_for_strong_weak_and_bypass() {
    use crate::Acceleration::*;
    let mut seed = 23u32;
    for depth in [8, 9, 10, 12, 15, 16] {
        let max = (1 << depth) - 1;
        for (across, along) in [(1, 11), (7, 1)] {
            let edge = Edge {
                start: 4 * across + 1,
                across,
                along,
                write_p: true,
                write_q: true,
            };
            for i in 0..384 {
                let mut src = Samples::new(edge.start + 3 * (along + across) + 1, depth).unwrap();
                let base = [0, max / 2, max][i % 3];
                let noise = [2, 9, 31, max][i / 3 % 4];
                for j in 0..src.bytes.len() / src.bytes_per_sample() {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    src.set(j, base + ((seed >> 8) as i32 % (noise * 2 + 1)) - noise);
                }
                let beta = [16, 64, 64 << (depth - 8)][i / 12 % 3];
                let tc = [1, 5, 24 << (depth - 8)][i / 36 % 3];
                let run = |level| {
                    let mut s = Samples {
                        depth,
                        bytes: src.bytes.clone(),
                    };
                    let kernels = de265_simd::Kernels::new(level);
                    if kernels.level() != Scalar {
                        assert!(kernels.luma(
                            &mut s.bytes,
                            depth,
                            edge.start,
                            [across, along],
                            beta,
                            tc
                        ));
                    } else {
                        edge.luma(&mut s, beta, tc, kernels);
                    }
                    s.bytes
                };
                let expected = run(Scalar);
                for level in [Sse41, Avx2, Neon] {
                    assert_eq!(run(level), expected, "{depth} {across} {i} {level:?}");
                }
            }
        }
    }
}

#[test]
fn chroma8_matches_scalar_in_both_orientations() {
    use crate::Acceleration::*;
    use de265_simd::Kernels;
    let mut seed = 710u32;
    for (across, along) in [(1, 4), (1, 11), (4, 1), (11, 1)] {
        for tc in 1..=24 {
            let edge = Edge {
                start: 2 * across + 1,
                across,
                along,
                write_p: true,
                write_q: true,
            };
            for _ in 0..32 {
                let mut pixels = vec![0u8; 1 + 3 * (along + across) + 1];
                for v in &mut pixels {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    *v = (seed >> 24) as u8;
                }
                let mut expected = Samples {
                    bytes: pixels.clone(),
                    depth: 8,
                };
                edge.chroma(&mut expected, tc, Kernels::new(Scalar));
                for level in [Sse41, Avx2, Neon] {
                    let kernels = Kernels::new(level);
                    let mut actual = pixels.clone();
                    let ran = kernels.chroma8(&mut actual, edge.start, [across, along], tc);
                    assert_eq!(ran, kernels.level() != Scalar);
                    if ran {
                        assert_eq!(actual, expected.bytes, "{across} {along} {tc}");
                    }
                }
            }
        }
    }
}

#[test]
fn sao_rectangles_match_scalar_for_wrapping_bands_and_edges() {
    use crate::Acceleration::*;
    let kernels = de265_simd::Kernels::default();
    for depth in [8, 9, 10, 12, 15, 16] {
        let mut plane = Plane::new(73, 6, depth).unwrap();
        let w = plane.stride;
        let bytes = plane.samples.bytes_per_sample();
        let ceiling = (1 << depth) - 1;
        for i in 0..6 * w {
            plane.samples.set(i, (i * i * 31 + i * 73) as i32 & ceiling);
        }
        for n in [15, 16, 17, 31, 32, 33, 62, 64, 71] {
            for mode in (0..4).map(SaoMode::Edge).chain((0..32).map(SaoMode::Band)) {
                let kind = match mode {
                    SaoMode::Band(pos) => de265_simd::Sao::Band(pos),
                    SaoMode::Edge(d) => de265_simd::Sao::Edge([1, w, w + 1, w - 1][d as usize]),
                    _ => unreachable!(),
                };
                let sao = Sao {
                    mode,
                    offsets: [-128, 7, -3, 127],
                };
                let mut out = vec![0x89; (3 * w + n) * bytes + 1];
                let mut expected = out.clone();
                let ran = kernels.sao_block(
                    &plane.samples.bytes,
                    &mut out[1..],
                    w + 1,
                    depth,
                    [w, n, 4],
                    kind,
                    sao.offsets,
                );
                assert_eq!(
                    ran,
                    match (kernels.level(), depth) {
                        (Neon, 8) | (Avx2, 9..=15) => n >= 16,
                        (Avx2, 8) => n >= 32,
                        _ => false,
                    }
                );
                if ran {
                    for y in 1..=4 {
                        for x in 1..=n {
                            let delta = i32::from(offset(&plane, x, y, sao));
                            let value = (plane.samples.get(y * w + x) + delta).clamp(0, ceiling);
                            let i = ((y - 1) * w + x - 1) * bytes + 1;
                            expected[i..i + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
                        }
                    }
                }
                assert_eq!(out, expected, "{mode:?} {n} depth {depth}");
            }
        }
    }
}

#[test]
fn weak_horizontal_luma_matches_both_scalar_sides() {
    use crate::Acceleration::*;
    for depth in [8, 10, 12, 16] {
        for tc in [1, 4, 17, 100] {
            let mut data = Samples::new(6 * 7 + 1, depth).unwrap();
            for i in 0..42 {
                data.set(
                    i,
                    [0, 128, (1 << depth) - 1, 32][i % 4] + (i * 19 % 37) as i32 - 15,
                );
            }
            let start = 22;
            for second in [[true, true], [false, true], [true, false], [false, false]] {
                let mut expected = Samples {
                    depth,
                    bytes: data.bytes.clone(),
                };
                for x in start..start + 4 {
                    let p = std::array::from_fn(|j| data.get(x - 7 * (1 + j.min(2))));
                    let q = std::array::from_fn(|j| data.get(x + 7 * j.min(2)));
                    let d = (9 * (q[0] - p[0]) - 3 * (q[1] - p[1]) + 8) >> 4;
                    if d.abs() < 10 * tc {
                        let d = d.clamp(-tc, tc);
                        for (j, v) in weak(p, d, tc >> 1, second[0]).into_iter().enumerate() {
                            expected.set(x - 7 * (1 + j), v);
                        }
                        for (j, v) in weak(q, -d, tc >> 1, second[1]).into_iter().enumerate() {
                            expected.set(x + 7 * j, v);
                        }
                    }
                }
                for level in [Sse41, Avx2, Neon] {
                    let kernels = de265_simd::Kernels::new(level);
                    let mut actual = data.bytes.clone();
                    let ran = kernels.weak_luma(&mut actual, depth, start, 7, tc, second);
                    assert_eq!(ran, kernels.level() != Scalar);
                    if ran {
                        assert_eq!(actual, expected.bytes);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) fn benchmark() {
    use std::hint::black_box;
    let mut p = Plane::new(64, 4, 10).unwrap();
    for i in 0..256 {
        p.samples.set(i, (i * 173 % 1024) as i32);
    }
    let mut row = Samples::new(62, 10).unwrap();
    for (name, mode, kind) in [
        ("SAO edge x 62", SaoMode::Edge(2), de265_simd::Sao::Edge(65)),
        (
            "SAO band x 62",
            SaoMode::Band(17),
            de265_simd::Sao::Band(17),
        ),
    ] {
        let sao = Sao {
            mode,
            offsets: [4, 1, -1, -3],
        };
        super::time_kernel(name, 30_000, |kernels| {
            let p = black_box(&p);
            if !kernels.sao(&p.samples.bytes, &mut row.bytes, 65, 10, kind, sao.offsets) {
                for x in 0..62 {
                    row.set(
                        x,
                        p.samples.get(x + 65) + i32::from(offset(p, x + 1, 1, sao)),
                    );
                }
            }
            black_box(&row);
        });
    }
    let edge = Edge {
        start: 16,
        along: 1,
        across: 4,
        write_p: true,
        write_q: true,
    };
    let mut data = Samples::new(32, 8).unwrap();
    let mut src = [100u8; 32];
    src[16..].fill(110);
    super::time_kernel("weak luma x 4", 100_000, |kernels| {
        data.bytes.copy_from_slice(black_box(&src));
        edge.luma(&mut data, 64, 4, kernels);
        black_box(&data);
    });
}
