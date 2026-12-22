// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: WPP and tile substreams from decctx.cc and slice.cc.
//
// A job owns one tile, or one CTB row within a tile when WPP is enabled.
// CTB-aligned local coordinates preserve all block and merge alignments.
// Only inter prediction reads the global DPB and needs the picture origin.
use super::{
    compensation::Scratch,
    motion::Motion,
    video::{Lists, RecoveryWarning, References, MAX_WARNINGS},
    workers::Pool,
    CabacState, Cell, Continuation, NalUnit, Picture, PixelFormat, Plane, Reader, Sao, SlicePrefix,
};
use crate::{Error, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};

// A row only needs the preceding row's last line, last 4x4 cells, and
// SAO merge candidates. Each CTB is at most 64x64. Do not include a
// CABAC snapshot in every border: only CTB 1 supplies one per row.
struct Border {
    pixels: [[u8; 128]; 3],
    ready: [[bool; 16]; 3],
    cells: [Cell; 16],
    motions: [super::motion::Motion; 16],
    sao: [Sao; 3],
}

impl Border {
    fn capture(reader: &Reader<'_>, x: usize, y: usize, cols: usize) -> Self {
        let pic = &reader.picture;
        let sps = &reader.slice.pps.sps;
        let side = 1 << sps.log2_ctb;
        let mut edge = Self {
            pixels: [[0; 128]; 3],
            ready: [[false; 16]; 3],
            cells: [Cell::default(); 16],
            motions: Default::default(),
            sao: pic.map.sao[y * cols + x],
        };
        let width = side.min(pic.planes[0].width - x * side);
        let bottom = (y + 1) * side;
        let start = (bottom / 4 - 1) * pic.map.stride + x * side / 4;
        edge.cells[..width / 4].copy_from_slice(&pic.map.cells[start..start + width / 4]);
        if !pic.map.motions.is_empty() {
            edge.motions[..width / 4].copy_from_slice(&pic.map.motions[start..start + width / 4]);
        }
        for c in 0..sps.chroma.components() {
            let p = &pic.planes[c];
            let (sx, sy) = sps.chroma.subsampling(c);
            let bytes = p.samples.bytes_per_sample();
            let len = width / sx * bytes;
            let start = ((bottom / sy - 1) * p.stride + x * side / sx) * bytes;
            edge.pixels[c][..len].copy_from_slice(&p.samples.bytes[start..start + len]);
            let i = (bottom / sy / 4 - 1) * (p.width / 4) + x * side / sx / 4;
            let n = width / sx / 4;
            edge.ready[c][..n].copy_from_slice(&p.ready[i..i + n]);
        }
        edge
    }

    fn install(&self, reader: &mut Reader<'_>, x: usize) {
        let pic = &mut reader.picture;
        let sps = &reader.slice.pps.sps;
        let side = 1 << sps.log2_ctb;
        let width = side.min(pic.planes[0].width - x * side);
        let i = (side / 4 - 1) * pic.map.stride + x * side / 4;
        pic.map.cells[i..i + width / 4].copy_from_slice(&self.cells[..width / 4]);
        if !pic.map.motions.is_empty() {
            pic.map.motions[i..i + width / 4].copy_from_slice(&self.motions[..width / 4]);
        }
        pic.map.sao[x] = self.sao;
        for c in 0..sps.chroma.components() {
            let p = &mut pic.planes[c];
            let (sx, sy) = sps.chroma.subsampling(c);
            let bytes = p.samples.bytes_per_sample();
            let len = width / sx * bytes;
            let start = ((side / sy - 1) * p.stride + x * side / sx) * bytes;
            p.samples.bytes[start..start + len].copy_from_slice(&self.pixels[c][..len]);
            let i = (side / sy / 4 - 1) * (p.width / 4) + x * side / sx / 4;
            let n = width / sx / 4;
            p.ready[i..i + n].copy_from_slice(&self.ready[c][..n]);
        }
    }
}

// One producer and one consumer per adjacent pair of WPP rows. Never
// block a producer on free space: with a single worker the consumer
// cannot start until after its entire top row has completed.
struct RowLink {
    state: Mutex<Published>,
    ready: Condvar,
}

struct Published {
    borders: Vec<Border>,
    sync: Option<CabacState>,
    waiting_for: Option<usize>,
    closed: bool,
}

struct Publisher(Arc<RowLink>);

impl RowLink {
    fn new(cols: usize) -> Self {
        Self {
            state: Mutex::new(Published {
                borders: Vec::with_capacity(cols),
                sync: None,
                waiting_for: None,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn receive(&self, reader: &mut Reader<'_>, from: usize, need: usize) -> Result<usize> {
        let mut state = self.state.lock().map_err(|_| Error::WorkerFailed)?;
        if state.borders.len() < need {
            state.waiting_for = Some(need);
            state = self
                .ready
                .wait_while(state, |s| !s.closed && s.borders.len() < need)
                .map_err(|_| Error::WorkerFailed)?;
            if state.borders.len() < need {
                return Err(Error::WorkerFailed);
            }
        }
        // Catch up in one acquisition when several CTBs are already
        // available. As in serial decoding, any published CTB is valid.
        for (i, border) in state.borders[from..].iter().enumerate() {
            border.install(reader, from + i);
        }
        if let Some((models, rice)) = state.sync.take() {
            reader.bins.models = models;
            reader.bins.rice = rice;
        }
        Ok(state.borders.len())
    }
}

impl Publisher {
    fn publish(&self, reader: &Reader<'_>, x: usize, y: usize, cols: usize) -> Result<()> {
        let edge = Border::capture(reader, x, y, cols);
        let mut state = self.0.state.lock().map_err(|_| Error::WorkerFailed)?;
        debug_assert_eq!(x, state.borders.len());
        state.borders.push(edge);
        if x == 1 {
            state.sync = Some((reader.bins.models.clone(), reader.bins.rice));
        }
        if state.waiting_for == Some(x + 1) {
            state.waiting_for = None;
            drop(state);
            self.0.ready.notify_one();
        }
        Ok(())
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        // Errors and panics must wake every dependent row. The waiter
        // checks the predicate under this same lock before sleeping.
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        drop(state);
        self.0.ready.notify_one();
    }
}

struct Input {
    early_deblock: bool,
    kernels: de265_simd::Kernels,
    slice: SlicePrefix,
    references: References,
    ids: Lists,
    poc: i32,
}

#[derive(Clone, Copy)]
struct Area {
    // CTB coordinates and dimensions, excluding the top neighbour row.
    x: usize,
    y: usize,
    cols: usize,
    rows: usize,
    tile: u32,
    padding: usize,
}

struct Task {
    input: Arc<Input>,
    area: Area,
    last: bool,
    data: Vec<u8>,
    above: Option<Arc<RowLink>>,
    below: Option<Publisher>,
    spare: Option<Box<Workspace>>,
}

// Decoder-local, with no reference pictures. The key separates WPP rows
// from tiles and includes the full format, not just luma dimensions.
#[derive(Default)]
pub(super) struct WorkspaceCache {
    key: Option<(PixelFormat, u32, u32, u8, bool)>,
    items: std::collections::VecDeque<Box<Workspace>>,
}

struct Workspace {
    picture: Picture,
    scratch: Scratch,
}

// Limit both the search cost on fine grids and the retained space on
// large pictures. The decoder's picture budget takes precedence over both.
const TILE_CACHE_BYTES: u64 = 8 << 20;

fn cache_limit(pool: &Pool, slice: &SlicePrefix) -> usize {
    if !slice.pps.wpp {
        16
    } else if !slice.pps.tiles {
        (pool.len() + 1).min(8)
    } else {
        1
    }
}

impl WorkspaceCache {
    // Only the coordinator accesses this cache between completed batches.
    pub(super) fn storage_bytes(&self) -> u64 {
        self.items.iter().map(|w| w.storage_bytes()).sum()
    }

    fn take(&mut self, w: usize, h: usize) -> Option<Box<Workspace>> {
        let index = self.items.iter().rposition(|entry| {
            let plane = &entry.picture.planes[0];
            plane.width == w && plane.height == h
        })?;
        self.items.swap_remove_back(index)
    }

    fn put(&mut self, entry: Box<Workspace>, limit: usize, wpp: bool) {
        if self.items.len() < limit
            && (wpp || self.storage_bytes() + entry.storage_bytes() <= TILE_CACHE_BYTES)
        {
            self.items.push_back(entry);
        }
    }
}

// Estimate the largest concurrent substream buffers, including prefetched
// rows, their top halos, and returned workspaces held during the batch.
// Tiles are disjoint. WPP can cover each CTB twice with the extra halo.
pub(super) fn workspace_bytes(pool: &Pool, slice: &SlicePrefix, unit: &NalUnit) -> u64 {
    if !enabled(pool, slice) {
        return 0;
    }
    let (cols, rows) = slice.pps.sps.ctb_dimensions();
    let (cols, rows) = (u64::from(cols), u64::from(rows));
    let wpp = slice.pps.wpp;
    let tasks = slice.entries.len() as u64 + 1;
    let live = pool.len() as u64 + u64::from(wpp);
    let cached = cache_limit(pool, slice) as u64;
    let count = tasks.min(live + cached);
    let blocks = if wpp {
        2 * cols * rows.min(count)
    } else {
        cols * rows
    };
    let side = 1u64 << slice.pps.sps.log2_ctb;
    // Bound every tile by 16-bit 4:4:4 with aligned sample rows, even
    // when a tile is just one 8-sample CTB wide. The maps stay dense.
    let per_block = side.next_multiple_of(16) * side * 6
        + side * side / 16 * (size_of::<Cell>() + size_of::<Motion>() + 3) as u64
        + (size_of::<super::filter::Region>() + size_of::<[Sao; 3]>()) as u64;
    let links = if wpp {
        live.min(tasks) * (size_of::<RowLink>() as u64 + cols * size_of::<Border>() as u64)
    } else {
        0
    };
    blocks * per_block
        + links
        + unit.storage_bytes() as u64
        + count * (Scratch::BYTES + size_of::<Workspace>() as u64 + 3 * 16) // plane guards
}

impl Workspace {
    fn storage_bytes(&self) -> u64 {
        let pic = &self.picture;
        let pixels = pic
            .planes
            .iter()
            .map(|p| p.samples.bytes.capacity() + p.ready.capacity() * size_of::<bool>())
            .sum::<usize>();
        let maps = pic.map.cells.capacity() * size_of::<Cell>()
            + pic.map.motions.capacity() * size_of::<Motion>()
            + pic.map.regions.capacity() * size_of::<super::filter::Region>()
            + pic.map.sao.capacity() * size_of::<[Sao; 3]>();
        let lists = pic
            .map
            .refs
            .active
            .iter()
            .map(|list| list.capacity() * size_of::<super::video::RefId>())
            .sum::<usize>();
        let warnings = pic.reference_warnings.capacity() * size_of::<RecoveryWarning>();
        (pixels + maps + lists + warnings + size_of::<Self>()) as u64 + Scratch::BYTES
    }

    // The cache key already matched the CTB size and pixel format. A
    // fresh reader replaces the reference lists, POC and CABAC state.
    fn acquire(
        spare: Option<Box<Self>>,
        w: usize,
        h: usize,
        ctbs: usize,
        format: PixelFormat,
    ) -> Result<Self> {
        if let Some(mut old) = spare {
            let pic = &mut old.picture;
            if pic.planes[0].width == w && pic.planes[0].height == h {
                // As for whole-picture reuse, only freshly reconstructed
                // samples with a ready bit may supply prediction. The top
                // neighbour is installed before the first dependent CTB.
                for p in &mut pic.planes {
                    p.ready.fill(false);
                }
                pic.map.cells.fill(Cell::default());
                pic.map.regions.fill(Default::default());
                pic.map.sao.fill(Default::default());
                debug_assert_eq!(pic.map.sao.len(), ctbs);
                debug_assert!(pic.next.is_none());
                return Ok(*old);
            }
        }
        Ok(Self {
            picture: Picture::new(w, h, ctbs, format)?,
            scratch: Scratch::new()?,
        })
    }
}

impl Task {
    fn run(mut self, stop: &AtomicBool) -> Result<(Area, Box<Workspace>)> {
        let a = self.area;
        let s = &self.input.slice;
        let sps = &s.pps.sps;
        let (origin, w, h) = a.geometry(sps);
        let Workspace {
            picture: mut pic,
            scratch,
        } = Workspace::acquire(
            self.spare.take(),
            w,
            h,
            a.cols * (a.rows + a.padding),
            PixelFormat::from_sps(sps),
        )?;
        pic.map.refs.active.clone_from(&self.input.ids);
        pic.poc = self.input.poc;
        pic.map.kernels = self.input.kernels;
        pic.map.prepare_motion(s)?;
        let mut reader = Reader::new(s, &self.data, pic, &self.input.references, origin, scratch)?;
        let mut received = 0;
        let mut sync = None;
        for row in 0..a.rows {
            let y = row + a.padding;
            for x in 0..a.cols {
                if stop.load(Ordering::Acquire) {
                    return Err(Error::WorkerFailed);
                }
                // Wait for top-right as well as top. With a one-CTB-wide tile
                // there is no second CTB, so retain the initial models.
                if let Some(above) = &self.above {
                    let need = (x + 2).min(a.cols);
                    if received < need {
                        received = above.receive(&mut reader, received, need)?;
                    }
                }
                reader.ctb(x, y, a.cols, a.tile, 0)?;
                // A WPP consumer needs the pixels before publication. Other
                // jobs can coalesce adjacent skip copies across CTBs, just
                // like serial reconstruction, until a reader needs them.
                if let Some(below) = &self.below {
                    reader.flush_copies()?;
                    below.publish(&reader, x, y, a.cols)?;
                }
                if self.last && s.pps.wpp && x == 1 {
                    sync = Some((reader.bins.models.clone(), reader.bins.rice));
                }
                if reader.bins.decoder.decode_term_bit()? {
                    if !self.last {
                        return Err(Error::InvalidParameter("unused slice entry points"));
                    }
                    reader.flush_copies()?;
                    // The final substream may end mid-row. A following segment
                    // continues on the assembled picture via the serial path.
                    let cols = sps.ctb_dimensions().0 as usize;
                    let addr = ((a.y + row) * cols + a.x + x) as u32;
                    let (_, ts) = s.pps.grid.raster_to_tile(addr).ok_or(Error::Truncated)?;
                    if let Some(address) = s.pps.grid.tile_to_raster(ts + 1) {
                        reader.picture.next = Some(Box::new(Continuation {
                            address,
                            first: 0,
                            qp: reader.qp,
                            sync,
                            state: (reader.bins.models, reader.bins.rice),
                        }));
                    }
                    return Ok(self.finish(reader.picture, reader.scratch));
                }
            }
        }
        if self.last {
            return Err(Error::InvalidParameter("end_of_slice_segment_flag"));
        }
        if !reader.bins.decoder.decode_term_bit()? {
            return Err(Error::InvalidParameter("end_of_sub_stream_one_bit"));
        }
        reader.flush_copies()?;
        Ok(self.finish(reader.picture, reader.scratch))
    }

    fn finish(&self, mut picture: Picture, scratch: Scratch) -> (Area, Box<Workspace>) {
        // All unfiltered prediction borders have already been published.
        // Defer shared edges until the coordinator has both neighbours.
        if self.input.early_deblock {
            let pps = &self.input.slice.pps;
            let skip = self.area.padding << pps.sps.log2_ctb;
            if !pps.wpp {
                if picture.next.is_none() {
                    let left = self.area.x << pps.sps.log2_ctb;
                    picture.map.deblock_tile(pps, &mut picture.planes, left);
                }
            } else if pps.sps.chroma == crate::params::Chroma::Yuv420 && picture.next.is_none() {
                picture.map.deblock_420_row(pps, &mut picture.planes, skip);
            } else {
                for (c, plane) in picture
                    .planes
                    .iter_mut()
                    .enumerate()
                    .take(pps.sps.chroma.components())
                {
                    let (_, sy) = pps.sps.chroma.subsampling(c);
                    picture.map.deblock_row(pps, c, plane, skip / sy);
                }
            }
        }
        (self.area, Box::new(Workspace { picture, scratch }))
    }
}

fn blit<T: Copy + Default>(
    src: &[T],
    width: usize,
    dst: &mut Vec<T>,
    stride: usize,
    offset: usize,
) {
    if width == stride {
        if offset >= dst.len() {
            // Workers may finish out of order. Leave an initialized gap
            // for earlier rows, then overwrite that gap when they arrive.
            dst.resize(offset, T::default());
            dst.extend_from_slice(src);
            return;
        }
        dst[offset..offset + src.len()].copy_from_slice(src);
        return;
    }
    for (y, row) in src.chunks_exact(width).enumerate() {
        let start = offset + y * stride;
        dst[start..start + width].copy_from_slice(row);
    }
}

fn merge_samples(from: &Plane, to: &mut Plane, x: usize, y: usize, skip: usize) {
    let bytes = from.samples.bytes_per_sample();
    let src_stride = from.stride * bytes;
    let dst_stride = to.stride * bytes;
    let src = &from.samples.bytes[skip * src_stride..];
    let offset = y * dst_stride + x * bytes;
    debug_assert_eq!(bytes, to.samples.bytes_per_sample());
    debug_assert!(x + from.width <= to.width);
    if from.width == to.width {
        // Full-width WPP may start with only reserved capacity. Append
        // complete rows, including the padding after the very last row.
        debug_assert_eq!(src_stride, dst_stride);
        blit(src, src_stride, &mut to.samples.bytes, dst_stride, offset);
    } else {
        // A narrow tile can have the same stride as the whole picture.
        // Copy only its coded samples, leaving adjacent tiles untouched.
        let width = from.width * bytes;
        for (i, row) in src.chunks_exact(src_stride).enumerate() {
            let start = offset + i * dst_stride;
            to.samples.bytes[start..start + width].copy_from_slice(&row[..width]);
        }
    }
}

// Once the worker has finished all required in-row deblocking, only
// horizontal CTB seams and the collocated 16x16 grid need motion vectors.
// With deblocking disabled only the grid is read, by Stored::new.
// The first 4x4 line is already part of that grid. Copy whole grid lines
// for contiguous writes. Never apply this to a live prediction workspace.
fn merge_filtered_motion(src: &[Motion], dst: &mut [Motion], stride: usize) {
    debug_assert_eq!(src.len(), dst.len());
    for start in (0..src.len()).step_by(4 * stride) {
        dst[start..start + stride].copy_from_slice(&src[start..start + stride]);
    }
    let last = src.len() - stride;
    dst[last..].copy_from_slice(&src[last..]);
}

// Jobs finish out of order. Only warnings need tile-scan order, not the
// pixel copies or the return of row workspaces to the cache.
type OrderedWarnings = Vec<((u32, usize), RecoveryWarning)>;

impl Area {
    fn geometry(self, sps: &super::SpsPrefix) -> ((usize, usize), usize, usize) {
        let side = 1 << sps.log2_ctb;
        let origin = (self.x * side, (self.y - self.padding) * side);
        let w = (self.cols * side).min(sps.coded_width as usize - origin.0);
        let h = ((self.rows + self.padding) * side).min(sps.coded_height as usize - origin.1);
        (origin, w, h)
    }

    #[cold]
    fn collect_warnings(self, src: &mut Vec<RecoveryWarning>, pending: &mut OrderedWarnings) {
        let key = (self.tile, self.y);
        let start = pending.partition_point(|&(pos, _)| pos < key);
        // Keep the first MAX_WARNINGS plus one to signal queue overflow.
        // Dropping the drain also clears any excess before workspace reuse.
        for (i, warning) in (start..=MAX_WARNINGS).zip(src.drain(..)) {
            if pending.len() > MAX_WARNINGS {
                pending.pop();
            }
            pending.insert(i, (key, warning));
        }
    }

    fn merge(self, src: &mut Picture, dst: &mut Picture, slice: &SlicePrefix, compact: bool) {
        dst.reference_faulty |= std::mem::take(&mut src.reference_faulty);
        let sps = &slice.pps.sps;
        let side = 1 << sps.log2_ctb;
        let (x, y, skip) = (self.x * side, self.y * side, self.padding * side);
        for c in 0..sps.chroma.components() {
            let (sx, sy) = sps.chroma.subsampling(c);
            let (from, to) = (&src.planes[c], &mut dst.planes[c]);
            merge_samples(from, to, x / sx, y / sy, skip / sy);
            // Prediction cannot cross a tile boundary. Only the last tile
            // can end mid-tile and need its availability map on continuation.
            // WPP jobs own rows, so an earlier row can still be a neighbour.
            if !compact && (slice.pps.wpp || src.next.is_some()) {
                blit(
                    &from.ready[skip / sy / 4 * (from.width / 4)..],
                    from.width / 4,
                    &mut to.ready,
                    to.width / 4,
                    y / sy / 4 * (to.width / 4) + x / sx / 4,
                );
            }
        }
        let cols = sps.ctb_dimensions().0 as usize;
        let start = self.y * cols + self.x;
        let pad = self.padding * self.cols;
        // The destination already contains Off when SAO is disabled in
        // the SPS. A slice-level flag alone would not cover later slices.
        if sps.sao {
            blit(
                &src.map.sao[pad..],
                self.cols,
                &mut dst.map.sao,
                cols,
                start,
            );
        }
        blit(
            &src.map.regions[pad..],
            self.cols,
            &mut dst.map.regions,
            cols,
            start,
        );
        blit(
            &src.map.cells[skip / 4 * src.map.stride..],
            src.map.stride,
            &mut dst.map.cells,
            dst.map.stride,
            y / 4 * dst.map.stride + x / 4,
        );
        if slice.fields.kind != crate::params::SliceType::I {
            let motion = &src.map.motions[skip / 4 * src.map.stride..];
            let start = y / 4 * dst.map.stride + x / 4;
            // Only a full-width WPP row qualifies. While the destination
            // is growing, initialize all entries through the normal blit.
            // If the last slice ends early, reconstruct_video discards the
            // whole compact picture before replaying it serially.
            if compact && slice.pps.wpp && start + motion.len() <= dst.map.motions.len() {
                debug_assert_eq!(src.map.stride, dst.map.stride);
                debug_assert_eq!(self.rows, 1);
                merge_filtered_motion(
                    motion,
                    &mut dst.map.motions[start..start + motion.len()],
                    src.map.stride,
                );
            } else {
                blit(
                    motion,
                    src.map.stride,
                    &mut dst.map.motions,
                    dst.map.stride,
                    start,
                );
            }
        }
        if src.next.is_some() {
            dst.next = src.next.take();
        }
    }
}

pub(super) fn enabled(pool: &Pool, slice: &SlicePrefix) -> bool {
    pool.len() > 0 && slice.first && !slice.entries.is_empty()
}

pub(super) struct Assembly {
    pub early_deblock: bool,
    pub compact: bool,
}

pub(super) fn decode(
    pool: &Pool,
    unit: &NalUnit,
    slice: &SlicePrefix,
    references: &References,
    picture: &mut Picture,
    assembly: Assembly,
    mut rolling: Option<&mut super::filter::RowFilter>,
) -> Result<bool> {
    if !enabled(pool, slice) {
        if slice.first && pool.len() != 0 {
            *pool.workspaces.lock().map_err(|_| Error::WorkerFailed)? = WorkspaceCache::default();
        }
        return Ok(false);
    }
    let input = Arc::new(Input {
        early_deblock: assembly.early_deblock,
        kernels: pool.kernels,
        slice: slice.clone(),
        references: references.clone(),
        ids: picture.map.refs.active.clone(),
        poc: picture.poc,
    });
    let grid = &slice.pps.grid;
    let mut jobs = Vec::new();
    let mut tile = 0;
    'tiles: for yr in grid.rows().windows(2) {
        for xr in grid.columns().windows(2) {
            let rows = if slice.pps.wpp {
                1
            } else {
                (yr[1] - yr[0]) as usize
            };
            for y in (yr[0]..yr[1]).step_by(rows) {
                let index = jobs.len();
                let last = index == slice.entries.len();
                let area = Area {
                    x: xr[0] as usize,
                    y: y as usize,
                    cols: (xr[1] - xr[0]) as usize,
                    rows,
                    tile,
                    padding: usize::from(y != yr[0]),
                };
                let has_next = !last && slice.pps.wpp && y + 1 < yr[1];
                // Validate all entry points up front, but copy compressed
                // bytes only as the queue accepts each task. The first
                // worker can start before the remaining rows are copied.
                let data = slice.substream(unit, index).ok_or(Error::Truncated)?;
                jobs.push((area, last, data, has_next));
                if last {
                    break 'tiles;
                }
            }
            tile += 1;
        }
    }
    if jobs.len() != slice.entries.len() + 1 {
        return Err(Error::InvalidParameter("slice entry points"));
    }
    // Keep one WPP row queued while the caller merges a completed one.
    // Only the caller touches the cache, never a worker. Move it out
    // before submitting any work. On cancellation discard the whole batch.
    let sps = &slice.pps.sps;
    let key = (!slice.pps.wpp || !slice.pps.tiles).then(|| {
        (
            PixelFormat::from_sps(sps),
            sps.coded_width,
            sps.coded_height,
            sps.log2_ctb,
            slice.pps.wpp,
        )
    });
    let mut cache = std::mem::take(&mut *pool.workspaces.lock().map_err(|_| Error::WorkerFailed)?);
    if cache.key != key {
        cache.items.clear();
        cache.key = key;
    }
    let limit = cache_limit(pool, slice);
    let spare = std::cell::RefCell::new(cache);
    let mut above = None;
    let jobs = jobs.into_iter().map(|(area, last, data, has_next)| {
        let mut job = Task {
            input: Arc::clone(&input),
            area,
            last,
            data: data.to_vec(),
            above: above.take(),
            below: None,
            spare: None,
        };
        // Allocate links only for submitted rows. Never link tiles.
        if has_next {
            let link = Arc::new(RowLink::new(job.area.cols));
            job.below = Some(Publisher(Arc::clone(&link)));
            above = Some(link);
        }
        // Nonuniform grids and the clipped right/bottom edges can all
        // have different sizes, even with the same SPS.
        let (_, w, h) = area.geometry(sps);
        job.spare = spare.borrow_mut().take(w, h);
        job
    });
    let mut warnings = OrderedWarnings::new();
    pool.run(slice.pps.wpp, jobs, Task::run, |(area, mut workspace)| {
        if !workspace.picture.reference_warnings.is_empty() {
            area.collect_warnings(&mut workspace.picture.reference_warnings, &mut warnings);
        }
        area.merge(&mut workspace.picture, picture, slice, assembly.compact);
        if let Some(filter) = rolling.as_mut() {
            if picture.next.is_none() {
                filter.merge(picture, &slice.pps, area.y);
            }
        }
        spare.borrow_mut().put(workspace, limit, slice.pps.wpp);
    })?;
    for (_, warning) in warnings {
        picture.reference_warning(warning);
    }
    if key.is_some() {
        *pool.workspaces.lock().map_err(|_| Error::WorkerFailed)? = spare.into_inner();
    }
    Ok(true)
}
