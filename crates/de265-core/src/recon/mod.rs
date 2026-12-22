// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com>.
// 2026-12-15: Rust port of the CTB loop in slice.cc and image.cc.
//! Planar HEVC reconstruction with optional worker threads.

mod compensation;
mod filter;
mod hash;
mod inter;
mod matrices;
mod md5;
mod motion;
mod parallel;
mod predict;
mod residual;
mod stream;
mod transform;
mod tree;
pub mod video;
mod workers;

pub use stream::IntraDecoder;

use crate::{
    cabac::{index, Contexts, Decoder},
    ctu::{read_sao, Sao},
    nal::NalUnit,
    params::{Chroma, SlicePrefix, SliceType, SpsPrefix},
    Error, Result,
};

/// Colour signalling copied from the picture's VUI, without colour conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColourInfo {
    pub full_range: bool,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub chroma_location: [u8; 2],
}

/// Chroma sampling and per-plane precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    pub chroma: Chroma,
    pub luma_depth: u8,
    pub chroma_depth: u8,
}

impl PixelFormat {
    fn from_sps(sps: &SpsPrefix) -> Self {
        Self {
            chroma: sps.chroma,
            luma_depth: sps.luma_depth,
            chroma_depth: sps.chroma_depth,
        }
    }
}

impl std::fmt::Display for PixelFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let model = match self.chroma {
            Chroma::Mono => "gray",
            Chroma::Yuv420 => "yuv420p",
            Chroma::Yuv422 => "yuv422p",
            Chroma::Yuv444 => "yuv444p",
        };
        let y = self.luma_depth;
        if self.chroma != Chroma::Mono && self.chroma_depth != y {
            write!(
                f,
                "planar {} Y={y} Cb/Cr={} bits (little-endian)",
                self.chroma.label(),
                self.chroma_depth
            )
        } else if y == 8 {
            f.write_str(if self.chroma == Chroma::Yuv420 {
                "I420"
            } else {
                model
            })
        } else {
            write!(f, "{model}{y}le")
        }
    }
}

/// Tightly packed visible planes in Y, Cb, Cr order. Monochrome has only Y.
/// Samples above 8 bits occupy the low bits of a little-endian 16-bit word.
#[derive(Debug)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub format: PixelFormat,
    pub colour: Option<ColourInfo>,
    pub data: Vec<u8>,
}

impl Frame {
    /// Visible dimensions in samples. Absent planes return None.
    pub fn plane_dimensions(&self, component: usize) -> Option<(usize, usize)> {
        if component >= self.format.chroma.components() {
            return None;
        }
        let (sx, sy) = self.format.chroma.subsampling(component);
        Some((self.width / sx, self.height / sy))
    }

    /// Borrow the visible Y (0), Cb (1) or Cr (2) bytes without copying.
    pub fn plane(&self, component: usize) -> Option<&[u8]> {
        let (w, h) = self.plane_dimensions(component)?;
        let area = self.width.checked_mul(self.height)?;
        let y = area.checked_mul(usize::from(self.format.luma_depth.div_ceil(8)))?;
        let c = w
            .checked_mul(h)?
            .checked_mul(usize::from(self.format.chroma_depth.div_ceil(8)))?;
        let (start, len) = match component {
            0 => (0, y),
            1 => (y, c),
            2 => (y.checked_add(c)?, c),
            _ => return None,
        };
        self.data.get(start..start.checked_add(len)?)
    }
}

#[derive(Clone, Copy)]
struct Block {
    x: usize,
    y: usize,
    log2: u8,
}

impl Block {
    fn side(self) -> usize {
        1 << self.log2
    }

    fn child(self, i: usize) -> Self {
        let half = self.side() / 2;
        Self {
            x: self.x + (i % 2) * half,
            y: self.y + (i / 2) * half,
            log2: self.log2 - 1,
        }
    }

    fn chroma(self, format: Chroma) -> Self {
        if format == Chroma::Yuv444 {
            return self;
        }
        let (_, sy) = format.subsampling(1);
        Self {
            x: (self.x & !7) / 2,
            y: (self.y & !7) / sy,
            log2: (self.log2 - 1).max(2),
        }
    }
}

fn allocated<T: Default + Clone>(n: usize) -> Result<Vec<T>> {
    storage(n, true, Vec::new())
}

fn storage<T: Default + Clone>(n: usize, initialize: bool, mut v: Vec<T>) -> Result<Vec<T>> {
    // Keep only matching sizes. In particular a small picture following
    // a resolution switch must not keep a large allocation pinned.
    if v.capacity() != n {
        v = Vec::new();
    }
    v.clear();
    v.try_reserve_exact(n)
        .map_err(|_| Error::AllocationFailed)?;
    if initialize {
        v.resize(n, T::default());
    }
    Ok(v)
}

// Keep the exact byte layout used by YUV output and decoded_picture_hash.
// The rest of the reconstruction code always indexes in samples.
struct Samples {
    depth: u8,
    bytes: Vec<u8>,
}

impl Samples {
    #[cfg(test)]
    fn new(len: usize, depth: u8) -> Result<Self> {
        Self::with_storage(len, depth, true, Vec::new())
    }

    fn with_storage(len: usize, depth: u8, initialize: bool, buffer: Vec<u8>) -> Result<Self> {
        let width = match depth {
            8 => 1,
            9..=16 => 2,
            _ => return Err(Error::Unsupported("sample depth")),
        };
        // Leave space for a C image guard without changing the coded
        // sample count. Appending it must not move the pixel allocation.
        let n = len * width;
        // Reusing an initialized plane needs no second full-frame clear.
        // The readiness map starts empty, and incomplete pictures cannot
        // reach filtering, the reference buffer, or output. Row assembly
        // starts with an empty vector but reserves the same full capacity.
        let mut bytes = if initialize && buffer.capacity() == n + 16 {
            buffer
        } else {
            storage(n + 16, false, buffer)?
        };
        if initialize {
            bytes.resize(n, 0);
        }
        Ok(Self { depth, bytes })
    }

    fn bytes_per_sample(&self) -> usize {
        if self.depth == 8 {
            1
        } else {
            2
        }
    }

    fn get(&self, i: usize) -> i32 {
        if self.depth == 8 {
            i32::from(self.bytes[i])
        } else {
            i32::from(u16::from_le_bytes([
                self.bytes[2 * i],
                self.bytes[2 * i + 1],
            ]))
        }
    }

    fn set(&mut self, i: usize, value: i32) {
        if self.depth == 8 {
            self.bytes[i] = value.clamp(0, 255) as u8;
        } else {
            let word = value.clamp(0, (1 << self.depth) - 1) as u16;
            self.bytes[2 * i..2 * i + 2].copy_from_slice(&word.to_le_bytes());
        }
    }
}

// Active tile in plane sample coordinates. Neighbours from previously
// decoded tiles are not available for prediction.
#[derive(Clone, Copy)]
struct Tile {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
    first_left: usize,
    first_bottom: usize,
}

impl Tile {
    fn contains(self, x: usize, y: usize) -> bool {
        x >= self.left
            && x < self.right
            && y >= self.top
            && y < self.bottom
            && (x >= self.first_left || y >= self.first_bottom)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PictureInit {
    // Parallel WPP jobs append both pixel rows and their syntax maps.
    WppRows,
    // Allocate the syntax maps up front. A serial tiled picture can defer
    // touching pixel rows independently of the availability representation.
    Direct {
        tile_rows: bool,
        columns: bool,
        sao: bool,
        intra_ctb_side: u8,
    },
}

impl PictureInit {
    const FULL: Self = Self::Direct {
        tile_rows: false,
        columns: false,
        sao: true,
        intra_ctb_side: 0,
    };

    fn for_picture(slice: &SlicePrefix, workers: usize, full_rows: bool, fresh: bool) -> Self {
        if full_rows {
            return Self::WppRows;
        }
        let pps = &slice.pps;
        let sps = &pps.sps;
        let serial = workers == 0 && slice.first && slice.address == 0;
        // The first slice cannot cover all tiles. Touch sample pages as
        // queued slices are retired, unless reusing a filled plane.
        let tile_rows = serial
            && !pps.wpp
            && fresh
            && sps.luma_depth > 8
            && (!sps.has_chroma() || sps.chroma_depth > 8)
            && slice.fields.kind == SliceType::I
            && pps.tiles
            && slice.entries.len() + 1 < pps.grid.substream_limit(false) as usize;
        // Only the first segment can launch parallel reconstruction. Later
        // segments keep the same PPS. Constrained intra leaves holes at
        // inter CUs, which cannot be represented by column heights.
        // Serial WPP restarts CABAC at row boundaries but reconstructs
        // samples in the same order. Byte predictors up to 16 use column
        // runs directly, while 32x32 queries them via Plane::available.
        let main10 = sps.luma_depth == 10 && sps.chroma_depth == 10;
        let byte_intra = sps.luma_depth == 8
            && sps.chroma_depth == 8
            && sps.chroma == Chroma::Yuv420
            && slice.fields.kind == SliceType::I;
        let columns = serial && !pps.constrained_intra && ((main10 && !pps.wpp) || byte_intra);
        // Never infer picture-wide SAO from the first slice. Independent
        // slices can opt back in whenever the SPS permits it. Parallel
        // jobs reserve a dense destination even if the map stays Off.
        let sao = workers != 0 || sps.sao || slice.fields.sao != [false; 2];
        // A later independent segment shares the reference set. Inter
        // syntax requires at least one used reference (NumPocTotalCurr).
        // Only PCM and bypass can protect samples from the loop filters.
        // Without either, SAO needs CTB parameters but no 4x4 cells.
        let intra_ctb_side = if columns
            && sps.luma_depth <= 10
            && (3..=6).contains(&sps.log2_ctb)
            && !pps.transquant_bypass
            && sps.pcm.is_none()
            && slice.fields.kind == SliceType::I
            && slice.fields.refs.used_count() == 0
            && matches!(sps.chroma, Chroma::Yuv420 | Chroma::Yuv422)
        {
            1 << sps.log2_ctb
        } else {
            0
        };
        Self::Direct {
            tile_rows,
            columns,
            sao,
            intra_ctb_side,
        }
    }
}

struct Plane {
    tile: Tile,
    width: usize,
    height: usize,
    // Pixel rows use this pitch in samples throughout decoding and display.
    // Availability and syntax maps still describe only the coded rectangle.
    stride: usize,
    samples: Samples,
    ready: Vec<bool>,
    // Exclusive bottom in 4x4 units for each column, instead of ready.
    // Each component advances independently, including both 4:2:2 halves.
    ready_columns: Vec<u32>,
}

impl Plane {
    #[cfg(test)]
    fn new(width: usize, height: usize, depth: u8) -> Result<Self> {
        Self::with_storage(width, height, depth, PictureInit::FULL, Vec::new())
    }

    fn with_storage(
        width: usize,
        height: usize,
        depth: u8,
        init: PictureInit,
        buffer: Vec<u8>,
    ) -> Result<Self> {
        let stride = video::plane_stride(width);
        let initialize = init != PictureInit::WppRows;
        let pixels = matches!(
            init,
            PictureInit::Direct {
                tile_rows: false,
                ..
            }
        );
        let samples = Samples::with_storage(stride * height, depth, pixels, buffer)?;
        // A u32 per four columns fits the full 4x4 map budget at 16 rows.
        let columns = matches!(init, PictureInit::Direct { columns: true, .. })
            && matches!(depth, 8 | 10)
            && height >= 16;
        Ok(Self {
            width,
            height,
            stride,
            tile: Tile {
                left: 0,
                top: 0,
                first_left: 0,
                first_bottom: 0,
                right: width,
                bottom: height,
            },
            samples,
            ready: if columns {
                Vec::new()
            } else {
                storage(width * height / 16, initialize, Vec::new())?
            },
            ready_columns: if columns {
                allocated(width / 4)?
            } else {
                Vec::new()
            },
        })
    }

    // After filtering, write only the unused tail of each row. Packed
    // interpolation kernels can then clamp to the pitch at the right edge.
    // No coded sample changes address, even for non-displayed references.
    fn extend_right(&mut self) {
        if self.width == self.stride {
            return;
        }
        let b = self.samples.bytes_per_sample();
        for row in self.samples.bytes.chunks_exact_mut(self.stride * b) {
            let (coded, padding) = row.split_at_mut(self.width * b);
            if b == 1 {
                padding.fill(coded[coded.len() - 1]);
            } else {
                let edge = &coded[coded.len() - 2..];
                for p in padding.chunks_exact_mut(2) {
                    p.copy_from_slice(edge);
                }
            }
        }
    }

    #[inline]
    fn available(&self, x: usize, y: usize) -> bool {
        self.tile.contains(x, y)
            && if self.ready_columns.is_empty() {
                self.ready[y / 4 * (self.width / 4) + x / 4]
            } else {
                y / 4 < self.ready_columns[x / 4] as usize
            }
    }

    #[inline(always)]
    fn store<const N: usize>(&mut self, b: Block, values: &[i32], constant: i32) {
        let stride = self.stride;
        let start = b.y * stride + b.x;
        let dst = &mut self.samples.bytes;
        if self.samples.depth == 8 {
            for y in 0..N {
                let pos = start + y * stride;
                let row = &mut dst[pos..pos + N];
                let src = &values[y * N..][..N];
                // For a byte prediction, saturation to i16 before and after
                // addition cannot affect the final byte clip. This lets x86
                // pack two vectors of residuals before adding the DC value.
                if cfg!(target_arch = "x86_64") && N >= 16 && (1..=255).contains(&constant) {
                    for i in 0..N {
                        let delta = src[i].clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                        row[i] = delta.saturating_add(constant as i16).clamp(0, 255) as u8;
                    }
                } else {
                    for i in 0..N {
                        row[i] = src[i].saturating_add(constant).clamp(0, 255) as u8;
                    }
                }
            }
        } else {
            let limit = (1 << self.samples.depth) - 1;
            for (d, row) in dst[2 * start..]
                .chunks_mut(2 * stride)
                .zip(values.chunks_exact(N))
            {
                for (v, &a) in d[..2 * N].chunks_exact_mut(2).zip(row) {
                    v.copy_from_slice(
                        &(a.saturating_add(constant).clamp(0, limit) as u16).to_le_bytes(),
                    );
                }
            }
        }
        self.mark_ready::<N>(b);
    }

    #[inline]
    fn mark_ready<const N: usize>(&mut self, b: Block) {
        self.mark_rect(b.x / 4, b.y / 4, N / 4, N / 4);
    }

    // Rectangles are expressed in 4x4 component cells. In tile scan order
    // a fixed column visits CTBs top to bottom. The CU/TU quadrant order
    // preserves this property within a CTB, including partial border CTBs.
    #[inline]
    fn mark_rect(&mut self, x: usize, y: usize, w: usize, h: usize) {
        if !self.ready_columns.is_empty() {
            let columns = &mut self.ready_columns[x..x + w];
            debug_assert!(columns.iter().all(|&end| end as usize == y));
            columns.fill((y + h) as u32);
            return;
        }
        for row in y..y + h {
            let i = row * (self.width / 4) + x;
            self.ready[i..i + w].fill(true);
        }
    }
}

#[test]
fn column_readiness_matches_dense_across_tiles_and_segments() {
    // Partial final CTBs and unequal tile widths, with a new independent
    // slice beginning inside the second CTB row of each tile.
    let mut dense = Plane::new(56, 40, 10).unwrap();
    let mut compact = Plane::with_storage(
        56,
        40,
        10,
        PictureInit::Direct {
            tile_rows: false,
            columns: true,
            sao: true,
            intra_ctb_side: 0,
        },
        Vec::new(),
    )
    .unwrap();
    assert_eq!(compact.ready.capacity(), 0);
    assert_eq!(compact.ready_columns.len(), 14);
    let entire = dense.tile;
    for (left, right) in [(0, 32), (32, 56)] {
        let mut tile = Tile {
            left,
            right,
            ..entire
        };
        for y in (0..40).step_by(16) {
            for x in (left..right).step_by(16) {
                if y == 16 && x == left + 16 {
                    tile.top = y;
                    tile.first_left = x;
                    tile.first_bottom = y + 16;
                }
                compact.tile = tile;
                dense.tile = tile;
                for (dx, dy) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                    if x + dx >= right || y + dy >= 40 {
                        continue;
                    }
                    let (cx, cy) = ((x + dx) / 4, (y + dy) / 4);
                    // 4:2:2 chroma can advance a 4x8 region at once for
                    // inter/PCM or in two consecutive 4x4 transform blocks.
                    for (xx, yy, h) in [(cx, cy, 2), (cx + 1, cy, 1), (cx + 1, cy + 1, 1)] {
                        compact.mark_rect(xx, yy, 1, h);
                        dense.mark_rect(xx, yy, 1, h);
                        for row in (0..=40).step_by(4) {
                            for col in (0..=56).step_by(4) {
                                assert_eq!(compact.available(col, row), dense.available(col, row));
                            }
                        }
                        assert!(!compact.available(usize::MAX, usize::MAX));
                    }
                }
            }
        }
    }
    assert_eq!(compact.ready_columns, [10; 14]);
}

#[test]
fn column_readiness_fits_the_dense_budget_and_tall_images() {
    let init = PictureInit::Direct {
        tile_rows: false,
        columns: true,
        sao: true,
        intra_ctb_side: 0,
    };
    for h in [4, 8, 12, 16, 24] {
        let p = Plane::with_storage(8, h, 10, init, Vec::new()).unwrap();
        assert!(p.ready.capacity() + p.ready_columns.capacity() * size_of::<u32>() <= 8 * h / 16);
    }
    let h = 4 * (usize::from(u16::MAX) + 1);
    let mut p = Plane::with_storage(4, h, 10, init, Vec::new()).unwrap();
    p.mark_rect(0, 0, 1, h / 4);
    assert!(p.available(3, h - 1));
    assert!(!p.available(3, h));
}

#[derive(Clone, Copy, Default)]
struct Cell {
    prediction: u8,
    qp: i8,
    flags: u8,
}

impl Cell {
    // A 64x64 CTB can split down to an 8x8 CU (depth 0..=3).
    // Even a 4x4 prediction partition uses its parent CU depth.
    #[inline]
    fn new(mode: u8, depth: u8, qp: i8, flags: u8) -> Self {
        debug_assert!(mode <= 34 && depth <= 3);
        Self {
            prediction: mode | (depth << 6),
            qp,
            flags,
        }
    }

    #[inline]
    fn mode(self) -> u8 {
        self.prediction & 63
    }

    #[inline]
    fn depth(self) -> u8 {
        self.prediction >> 6
    }

    // The 4x4 map is copied at every WPP row boundary and read by both
    // deblocking passes. Keep the eight independent flags in one byte.
    const LEFT: u8 = 1;
    const TOP: u8 = 2;
    const PU_LEFT: u8 = 4;
    const PU_TOP: u8 = 8;
    const NONZERO: u8 = 16;
    const SKIP: u8 = 32;
    const PROTECTED: u8 = 64;
    const INTER: u8 = 128;

    fn has(&self, mask: u8) -> bool {
        self.flags & mask != 0
    }
}

// An unprotected intra square only needs the two transform edges and
// QpY. At up to 10 bits QpY ranges from -12 through 51, exactly six bits.
#[derive(Clone, Copy, Default)]
struct IntraEdge(u8);

impl IntraEdge {
    #[inline]
    fn pack(cell: Cell) -> Self {
        debug_assert!((-12..=51).contains(&cell.qp));
        debug_assert_eq!(cell.flags & !(Cell::LEFT | Cell::TOP), 0);
        Self(((cell.qp + 12) as u8) << 2 | (cell.flags & (Cell::LEFT | Cell::TOP)))
    }

    #[inline]
    fn cell(self) -> Cell {
        Cell {
            prediction: 0,
            qp: (self.0 >> 2) as i8 - 12,
            flags: self.0 & (Cell::LEFT | Cell::TOP),
        }
    }
}

type CabacState = (Contexts, [u8; 4]);

// A segment always starts a new arithmetic decoder. Dependent segments
// also need the last CTB's models and the second CTB's WPP snapshot.
struct Continuation {
    address: u32,
    first: u32,
    qp: i32,
    state: CabacState,
    sync: Option<CabacState>,
}

// Per-decoder spare capacity. Never contains a live reference or a
// publicly visible frame, and never grows with the number of pictures.
#[derive(Default)]
struct Buffers {
    planes: [Vec<u8>; 3],
    cells: Vec<Cell>,
    motions: Vec<motion::Motion>,
}

struct Picture {
    next: Option<Box<Continuation>>,
    reference_warnings: Vec<video::RecoveryWarning>,
    reference_faulty: bool,
    deferred_rows: bool,
    poc: i32,
    planes: [Plane; 3],
    map: PictureMap,
}

// Shared read-only by the independent component filters once all CTBs finish.
struct PictureMap {
    rows_filtered: bool,
    kernels: de265_simd::Kernels,
    regions: Vec<filter::Region>,
    refs: video::RefTables,
    // Normally a dense 4x4 grid. Serial intra reconstruction can keep
    // two live CTB rows and a separate byte per 8x8 square for filtering.
    cell_row_mask: usize,
    cells: Vec<Cell>,
    intra_edges: Vec<IntraEdge>,
    motions: Vec<motion::Motion>,
    stride: usize,
    sao: Vec<[Sao; 3]>,
}

impl Picture {
    fn new(w: usize, h: usize, ctbs: usize, format: PixelFormat) -> Result<Self> {
        Self::with_storage(w, h, ctbs, format, PictureInit::FULL, Buffers::default())
    }

    fn with_storage(
        w: usize,
        h: usize,
        ctbs: usize,
        format: PixelFormat,
        init: PictureInit,
        spare: Buffers,
    ) -> Result<Self> {
        let [y, cb, cr] = spare.planes;
        let (sx, sy) = format.chroma.subsampling(1);
        let (cw, ch) = if format.chroma == Chroma::Mono {
            (0, 0)
        } else {
            (w / sx, h / sy)
        };
        // Only use the ring when its two CTB rows plus the edge grid
        // are smaller than the original map. Keep the dense admission budget.
        let (cell_row_mask, count, edges) = match init {
            PictureInit::Direct { intra_ctb_side, .. }
                if intra_ctb_side != 0 && h >= 4 * usize::from(intra_ctb_side) =>
            {
                // Two CTB rows measured in units of four luma samples.
                let rows = 2 * usize::from(intra_ctb_side) / 4;
                (rows - 1, rows * (w / 4), w * h / 64)
            }
            _ => (usize::MAX, w * h / 16, 0),
        };
        Ok(Self {
            next: None,
            reference_warnings: Vec::new(),
            reference_faulty: false,
            deferred_rows: matches!(
                init,
                PictureInit::Direct {
                    tile_rows: true,
                    ..
                }
            ),
            poc: 0,
            // Keep the pixel planes ahead of the syntax maps. With many
            // independent still-image tiles, allocating the maps first can
            // cause repeated heap trims and page faults between decoders.
            planes: [
                Plane::with_storage(w, h, format.luma_depth, init, y)?,
                Plane::with_storage(cw, ch, format.chroma_depth, init, cb)?,
                Plane::with_storage(cw, ch, format.chroma_depth, init, cr)?,
            ],
            map: PictureMap {
                rows_filtered: false,
                kernels: Default::default(),
                regions: allocated(ctbs)?,
                refs: Default::default(),
                cell_row_mask,
                cells: storage(count, init != PictureInit::WppRows, spare.cells)?,
                intra_edges: allocated(edges)?,
                motions: if cell_row_mask == usize::MAX && spare.motions.len() == w * h / 16 {
                    spare.motions
                } else {
                    Vec::new()
                },
                stride: w / 4,
                sao: if matches!(init, PictureInit::Direct { sao: false, .. }) {
                    Vec::new()
                } else {
                    allocated(ctbs)?
                },
            },
        })
    }

    // Grow through this CTB row, including pitch padding. When tile scan
    // returns to an earlier row, keep all pixels from the previous column.
    fn ensure_rows(&mut self, bottom: usize, chroma: Chroma) {
        let bottom = bottom.min(self.planes[0].height);
        for (c, plane) in self.planes[..chroma.components()].iter_mut().enumerate() {
            let rows = bottom / chroma.subsampling(c).1;
            let len = rows * plane.stride * plane.samples.bytes_per_sample();
            if len > plane.samples.bytes.len() {
                debug_assert!(plane.samples.bytes.capacity() >= len + 16);
                plane.samples.bytes.resize(len, 0);
            }
        }
        if bottom == self.planes[0].height {
            self.deferred_rows = false;
        }
    }
}
impl PictureMap {
    // One byte of flags identifies the valid motion entries. Intra-only
    // pictures need no motion allocation. Reused entries remain unreadable
    // until the PU covering them sets INTER in the freshly cleared cell map.
    fn prepare_motion(&mut self, slice: &SlicePrefix) -> Result<()> {
        if slice.fields.kind != SliceType::I && self.motions.is_empty() {
            if self.cell_row_mask != usize::MAX {
                return Err(Error::InvalidParameter("inter segment without references"));
            }
            let s = &slice.pps.sps;
            let n = if self.cells.is_empty() {
                // The full-width WPP destination is assembled by appends.
                s.coded_width as usize * s.coded_height as usize / 16
            } else {
                self.cells.len()
            };
            // A full-width WPP destination gets the motion rows through
            // blit, just like the cells. Reserve without filling the frame.
            self.motions = storage(n, !self.cells.is_empty(), Vec::new())?;
        }
        Ok(())
    }

    #[inline]
    fn motion(&self, index: usize) -> motion::Motion {
        if self.cells[index].has(Cell::INTER) {
            self.motions[index]
        } else {
            motion::Motion::default()
        }
    }

    #[inline]
    fn cell_index(&self, x: usize, y: usize) -> usize {
        ((y / 4) & self.cell_row_mask) * self.stride + x / 4
    }

    fn cell(&self, x: usize, y: usize) -> Cell {
        self.cells[self.cell_index(x, y)]
    }

    // Intra prediction only looks left or above, inside the same tile.
    // Tile columns occupy disjoint x ranges even when tile scan returns
    // to the top. After a CTB, only deblocking needs its older state.
    fn save_intra_edges(&mut self, x: usize, y: usize, bottom: usize) {
        let side = (self.cell_row_mask + 1) * 2; // Four samples per cell, two CTB rows.
        let (x, y) = (x * side, y * side);
        let width = side.min(self.stride * 4 - x) / 8;
        let height = side.min(bottom - y) / 8;
        let offset = self.cell_index(x, y);
        // An 8x8 square fits one CU. QP and each exterior transform
        // boundary are common to both groups of four samples, including
        // when four 4x4 transforms meet. Internal edges are never filtered.
        for row in 0..height {
            let src = offset + row * 2 * self.stride;
            let dst = (y / 8 + row) * (self.stride / 2) + x / 8;
            let src = &self.cells[src..src + 2 * width];
            let edges = &mut self.intra_edges[dst..dst + width];
            for (edge, pair) in edges.iter_mut().zip(src.chunks_exact(2)) {
                *edge = IntraEdge::pack(pair[0]);
            }
        }
    }

    #[inline]
    fn set_intra(&mut self, b: Block, mode: u8, depth: u8, qp: i8) {
        // Each prediction partition owns whole cells. Transform edges and
        // protection flags are added after the modes have been decoded.
        let cell = Cell::new(mode, depth, qp, 0);
        let start = self.cell_index(b.x, b.y);
        let n = b.side() / 4;
        if n == 1 {
            self.cells[start] = cell;
            return;
        }
        for y in 0..n {
            let row = start + y * self.stride;
            self.cells[row..row + n].fill(cell);
        }
    }

    fn mark_transform(&mut self, b: Block) {
        let start = self.cell_index(b.x, b.y);
        self.cells[start].flags |= Cell::TOP | Cell::LEFT;
        for i in 1..b.side() / 4 {
            self.cells[start + i].flags |= Cell::TOP;
            self.cells[start + i * self.stride].flags |= Cell::LEFT;
        }
    }
}
impl Picture {
    fn visible(&self, slice: &SlicePrefix) -> Result<Frame> {
        let mut frame = Frame::metadata(slice);
        frame.pack(&self.planes, slice.pps.sps.crop, &mut Vec::new())?;
        Ok(frame)
    }
}

impl Frame {
    fn metadata(slice: &SlicePrefix) -> Self {
        let sps = &slice.pps.sps;
        let (width, height) = (sps.width as usize, sps.height as usize);
        Frame {
            width,
            height,
            format: PixelFormat::from_sps(sps),
            colour: sps.vui.as_ref().map(|vui| ColourInfo {
                full_range: vui.full_range,
                colour_primaries: vui.colour_primaries,
                transfer_characteristics: vui.transfer_characteristics,
                matrix_coefficients: vui.matrix_coefficients,
                chroma_location: vui.chroma_location,
            }),
            data: Vec::new(),
        }
    }

    fn pack(&mut self, planes: &[Plane; 3], crop: [u32; 4], spare: &mut Vec<u8>) -> Result<()> {
        let (width, height) = (self.width, self.height);
        let luma = width * height * planes[0].samples.bytes_per_sample();
        let (sx, sy) = self.format.chroma.subsampling(1);
        let chroma = (self.format.chroma.components() - 1)
            * (width / sx)
            * (height / sy)
            * planes[1].samples.bytes_per_sample();
        // Leave room for the C adapter's 16-byte tail per plane. The Rust
        // frame remains tightly packed and exposes only the visible bytes.
        let needed = luma + chroma + 16 * self.format.chroma.components();
        let mut data = std::mem::take(spare);
        if data.capacity() > 2 * needed {
            data = Vec::new();
        }
        data.try_reserve_exact(needed)
            .map_err(|_| Error::AllocationFailed)?;
        self.data = data;
        self.append_visible(planes.each_ref().map(|p| p.samples.bytes.as_slice()), crop);
        Ok(())
    }

    // Only packed Rust output needs a contiguous copy of the visible window.
    fn append_visible(&mut self, planes: [&[u8]; 3], crop: [u32; 4]) {
        let coded_width = self.width + crop[0] as usize + crop[1] as usize;
        for (i, plane) in planes
            .into_iter()
            .take(self.format.chroma.components())
            .enumerate()
        {
            let (sx, sy) = self.format.chroma.subsampling(i);
            let depth = if i == 0 {
                self.format.luma_depth
            } else {
                self.format.chroma_depth
            };
            let bytes = usize::from(depth.div_ceil(8));
            let stride = video::plane_stride(coded_width / sx) * bytes;
            let width = self.width / sx * bytes;
            let height = self.height / sy;
            let x = crop[0] as usize / sx * bytes;
            let y = crop[2] as usize / sy;
            let rows = &plane[y * stride..(y + height) * stride];
            if width == stride {
                self.data.extend_from_slice(rows);
            } else {
                for row in rows.chunks_exact(stride) {
                    self.data.extend_from_slice(&row[x..x + width]);
                }
            }
        }
    }
}

struct Entropy<'a> {
    decoder: Decoder<'a>,
    models: Contexts,
    rice: [u8; 4],
}
impl Entropy<'_> {
    #[inline(always)]
    fn bit(&mut self, idx: usize) -> Result<bool> {
        self.decoder.decode_bit(self.models.get_mut(idx)?)
    }
}

struct Reader<'a> {
    // Skip CUs may mark their cells ready before the colocated samples
    // are copied. Flush before intra reads or handing off reconstructed pixels.
    pending_copy: Option<(&'a [Plane; 3], motion::Partition)>,
    scratch: compensation::Scratch,
    references: &'a video::References,
    collocated: Option<(usize, &'a video::Reference)>,
    // Top-left of the local workspace in full-resolution reference coordinates.
    origin: (usize, usize),
    slice: &'a SlicePrefix,
    picture: Picture,
    bins: Entropy<'a>,
    qp: i32,
    delta_pending: bool,
    bypass: bool,
    chroma_pending: bool,
    chroma_offset: [i8; 2],
    luma_residual: [i32; 1024],
    block: [i32; 1024],
}

impl<'a> Reader<'a> {
    fn sao(&mut self, x: usize, y: usize, cols: usize) -> Result<()> {
        if self.slice.fields.sao == [false, false] {
            return Ok(());
        }
        let addr = y * cols + x;
        let tile = self.picture.planes[0].tile;
        let log2 = self.slice.pps.sps.log2_ctb;
        self.picture.map.sao[addr] = if x > 0
            && tile.contains((x - 1) << log2, y << log2)
            && self.bins.bit(index::SAO_MERGE_FLAG)?
        {
            self.picture.map.sao[addr - 1]
        } else if y > 0
            && tile.contains(x << log2, (y - 1) << log2)
            && self.bins.bit(index::SAO_MERGE_FLAG)?
        {
            self.picture.map.sao[addr - cols]
        } else {
            read_sao(&mut self.bins.decoder, &mut self.bins.models, self.slice)?
        };
        Ok(())
    }

    fn new(
        slice: &'a SlicePrefix,
        data: &'a [u8],
        picture: Picture,
        references: &'a video::References,
        origin: (usize, usize),
        scratch: compensation::Scratch,
    ) -> Result<Self> {
        let collocated = slice.fields.inter.as_ref().and_then(|inter| {
            let (list, index) = inter.collocated?;
            let list = usize::from(list);
            Some((list, references[list].get(usize::from(index))?))
        });
        Ok(Self {
            pending_copy: None,
            references,
            collocated,
            origin,
            slice,
            picture,
            bins: Entropy {
                decoder: Decoder::new(data)?,
                models: Contexts::new(slice.fields.init_type, slice.fields.qp)?,
                rice: [0; 4],
            },
            qp: slice.fields.qp,
            delta_pending: false,
            bypass: false,
            chroma_pending: false,
            chroma_offset: [0; 2],
            luma_residual: [0; 1024],
            block: [0; 1024],
            scratch,
        })
    }

    fn ctb(&mut self, x: usize, y: usize, cols: usize, id: u32, first: u32) -> Result<()> {
        let slice = self.slice;
        let log2 = slice.pps.sps.log2_ctb;
        self.picture.map.regions[y * cols + x] = filter::Region {
            slice: first,
            table: self.picture.map.refs.index(),
            tile: if slice.pps.filter_across_tiles { 0 } else { id },
            across: slice.fields.filter_across_slices,
            deblock: slice.fields.deblocking,
        };
        self.sao(x, y, cols)?;
        self.coding_tree(
            Block {
                x: x << log2,
                y: y << log2,
                log2,
            },
            0,
        )
    }

    fn decode(&mut self, unit: &'a NalUnit, cols: usize, rows: usize) -> Result<()> {
        let slice = self.slice;
        let pps = &slice.pps;
        let log2 = pps.sps.log2_ctb;
        let grid = &pps.grid;
        let mut stream = 0;
        let initial = (self.bins.models.clone(), [0; 4]);
        let mut sync = None;
        let mut first = slice.address;
        let mut carry = None;
        if let Some(prev) = self.picture.next.take() {
            if slice.address != prev.address {
                return Err(Error::InvalidParameter("non-contiguous slice segments"));
            }
            if slice.dependent {
                first = prev.first;
                sync = prev.sync;
                carry = Some((prev.state, prev.qp));
            }
        }
        let (first_tile, _) = grid.raster_to_tile(first).ok_or(Error::Truncated)?;
        let first = first as usize;
        let (_, start) = grid.raster_to_tile(slice.address).ok_or(Error::Truncated)?;
        let mut tile = None;
        for ts in start..(cols * rows) as u32 {
            let addr = if pps.tiles {
                grid.tile_to_raster(ts).ok_or(Error::Truncated)?
            } else {
                ts
            };
            let (x, y) = (addr as usize % cols, addr as usize / cols);
            let id = if pps.tiles {
                grid.raster_to_tile(addr).ok_or(Error::Truncated)?.0
            } else {
                0
            };
            let nx = grid.columns().len() - 1;
            let col = id as usize % nx;
            let row = id as usize / nx;
            let x0 = grid.columns()[col] as usize;
            let y0 = grid.rows()[row] as usize;
            let tile_start = x == x0 && y == y0;
            if tile != Some(id) {
                tile = Some(id);
                // The first row of an independent slice may start inside
                // the tile. Only its suffix is available to the next row.
                let (left, top) = if id == first_tile {
                    (first % cols, first / cols)
                } else {
                    (x0, y0)
                };
                for (c, plane) in self.picture.planes.iter_mut().enumerate() {
                    let (sx, sy) = pps.sps.chroma.subsampling(c);
                    let cw = (1usize << log2) / sx;
                    let ch = (1usize << log2) / sy;
                    plane.tile = Tile {
                        left: x0 * cw,
                        top: top * ch,
                        first_left: left * cw,
                        first_bottom: (top + 1) * ch,
                        right: (grid.columns()[col + 1] as usize * cw).min(plane.width),
                        bottom: (grid.rows()[row + 1] as usize * ch).min(plane.height),
                    };
                }
            }
            let row_start = pps.wpp && x == x0;
            if ts == start || tile_start || row_start {
                let (state, qp) = if tile_start {
                    sync = None;
                    (initial.clone(), slice.fields.qp)
                } else if row_start {
                    (
                        sync.take().unwrap_or_else(|| initial.clone()),
                        slice.fields.qp,
                    )
                } else {
                    carry
                        .take()
                        .unwrap_or_else(|| (initial.clone(), slice.fields.qp))
                };
                if ts != start {
                    stream += 1;
                    self.bins.decoder =
                        Decoder::new(slice.substream(unit, stream).ok_or(Error::Truncated)?)?;
                }
                (self.bins.models, self.bins.rice) = state;
                self.qp = qp;
            }
            if self.picture.deferred_rows && (ts == start || x == x0) {
                self.picture.ensure_rows((y + 1) << log2, pps.sps.chroma);
            }
            self.ctb(x, y, cols, id, first as u32)?;
            if self.picture.map.cell_row_mask != usize::MAX {
                self.picture
                    .map
                    .save_intra_edges(x, y, self.picture.planes[0].height);
            }
            if pps.wpp && x == x0 + 1 {
                sync = Some((self.bins.models.clone(), self.bins.rice));
            }
            if self.bins.decoder.decode_term_bit()? {
                self.flush_copies()?;
                if stream != slice.entries.len() {
                    return Err(Error::InvalidParameter("unused slice entry points"));
                }
                if let Some(address) = grid.tile_to_raster(ts + 1) {
                    self.picture.next = Some(Box::new(Continuation {
                        address,
                        first: first as u32,
                        qp: self.qp,
                        sync,
                        state: (self.bins.models.clone(), self.bins.rice),
                    }));
                }
                return Ok(());
            }
            let end = x + 1 == grid.columns()[col + 1] as usize
                && (pps.wpp || y + 1 == grid.rows()[row + 1] as usize);
            if end && ts + 1 < (rows * cols) as u32 && !self.bins.decoder.decode_term_bit()? {
                return Err(Error::InvalidParameter("end_of_sub_stream_one_bit"));
            }
        }
        Err(Error::InvalidParameter("end_of_slice_segment_flag"))
    }
}

/// Select a reconstruction stage for output. Signalled filter disable flags
/// always take precedence.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Filters {
    None,
    Deblock,
    Sao,
    #[default]
    All,
}

/// Reconstruct a single-slice I picture. Use [IntraDecoder] for multi-slice input.
/// Supply the NAL and the corresponding
/// header returned by [`crate::params::ParameterSets::inspect`].
pub fn decode_picture(unit: &NalUnit, slice: &SlicePrefix, filters: Filters) -> Result<Frame> {
    let pps = &slice.pps;
    if !slice.first || slice.entries.len() + 1 != pps.grid.substream_limit(pps.wpp) as usize {
        return Err(Error::Unsupported(
            "expected one slice covering the picture",
        ));
    }
    let picture = reconstruct(unit, slice, filters, None, &workers::Pool::default())?;
    if picture.next.is_some() {
        return Err(Error::Truncated);
    }
    picture.visible(slice)
}

fn reconstruct(
    unit: &NalUnit,
    slice: &SlicePrefix,
    filters: Filters,
    prev: Option<Picture>,
    workers: &workers::Pool,
) -> Result<Picture> {
    if slice.fields.kind != SliceType::I {
        return Err(Error::Unsupported("requires an I slice"));
    }
    // These standalone intra entry points do not go through video admission.
    if slice.first && video::working_bytes(&slice.pps.sps)? > video::DEFAULT_PICTURE_BUDGET {
        return Err(Error::PictureBudgetExceeded);
    }
    reconstruct_video(
        unit,
        slice,
        Some(filters),
        video::ReferenceLists::default(),
        prev,
        workers,
    )
}

// Geometry and addressability only. Admission accounts for the actual
// chroma format, bit depth and block maps. Allow three 16-bit 4:4:4 planes
// with aligned strides and a 16-byte guard each, even on 32-bit targets.
fn supported_picture_size(w: usize, h: usize) -> bool {
    let axis = 1..=usize::from(u16::MAX);
    axis.contains(&w)
        && axis.contains(&h)
        && video::plane_stride(w)
            .checked_mul(h)
            .is_some_and(|n| n <= (isize::MAX as usize - 48) / 6)
}

#[test]
fn picture_geometry_checks_addressability() {
    assert!(supported_picture_size(8192, 8192));
    assert!(supported_picture_size(8192, 8256));
    assert!(supported_picture_size(12288, 9216));
    assert_eq!(supported_picture_size(65535, 65535), usize::BITS >= 64);
    assert!(!supported_picture_size(65536, 8));
    assert!(!supported_picture_size(8, 0));
    assert!(!supported_picture_size(usize::MAX, 2));
}

fn reconstruct_video(
    unit: &NalUnit,
    slice: &SlicePrefix,
    postprocess: Option<Filters>,
    refs: video::ReferenceLists,
    prev: Option<Picture>,
    workers: &workers::Pool,
) -> Result<Picture> {
    let pps = &slice.pps;
    let sps = &pps.sps;
    if slice.first != prev.is_none() {
        return Err(Error::InvalidParameter("incomplete picture"));
    }
    if sps.separate_colour_plane {
        return Err(Error::Unsupported("separate colour planes"));
    }
    let (w, h) = (sps.coded_width as usize, sps.coded_height as usize);
    let min = 1 << sps.log2_min_cb;
    if w % min != 0 || h % min != 0 || sps.log2_min_tb >= sps.log2_min_cb {
        return Err(Error::InvalidParameter("coding block geometry"));
    }
    if !supported_picture_size(w, h) {
        return Err(Error::Unsupported("unaddressable picture geometry"));
    }
    let (cols, rows) = sps.ctb_dimensions();
    let full_rows = parallel::enabled(workers, slice)
        && pps.wpp
        && !pps.tiles
        && slice.entries.len() + 1 == rows as usize;
    let mut picture = if let Some(prev) = prev {
        if prev.poc != refs.poc {
            return Err(Error::InvalidParameter("inconsistent picture POC"));
        }
        prev
    } else {
        let init = PictureInit::for_picture(
            slice,
            workers.len(),
            full_rows,
            refs.spare.planes[0].is_empty(),
        );
        Picture::with_storage(
            w,
            h,
            (cols * rows) as usize,
            PixelFormat::from_sps(sps),
            init,
            refs.spare,
        )?
    };
    if picture.deferred_rows && (slice.fields.kind != SliceType::I || workers.len() != 0) {
        picture.ensure_rows(h, sps.chroma);
    }
    picture.poc = refs.poc;
    picture.map.kernels = workers.kernels;
    picture.map.refs.select(slice.first, refs.ids);
    picture.map.prepare_motion(slice)?;
    // A tile starts on a 16-luma-sample boundary for the joint chroma
    // pass. All tile entries must be present; check the final CTB below.
    let full_tiles = parallel::enabled(workers, slice)
        && pps.tiles
        && !pps.wpp
        && sps.chroma == Chroma::Yuv420
        && sps.log2_ctb >= 4
        && slice.entries.len() + 1 == pps.grid.substream_limit(false) as usize;
    // Deferred C output needs all filter decisions intact, including
    // motion and intra edges. Compact WPP/tile assembly is never deferred.
    debug_assert!(postprocess.is_some() || !parallel::enabled(workers, slice));
    let filters = postprocess.unwrap_or(Filters::None);
    let early_deblock = (full_rows || full_tiles)
        && !slice.fields.deblocking.disabled
        && matches!(filters, Filters::All | Filters::Deblock);
    let mut rolling =
        if full_rows && early_deblock && filters == Filters::All && sps.chroma == Chroma::Yuv420 {
            Some(filter::RowFilter::new(&picture, slice)?)
        } else {
            None
        };
    // Full-width WPP workers exchange prediction borders directly. Even
    // without deblocking, the caller can omit the readiness map and merge
    // only the motion lines needed by future references and filter seams.
    let compact = full_rows || early_deblock;
    let parallel = parallel::decode(
        workers,
        unit,
        slice,
        &refs.pictures,
        &mut picture,
        parallel::Assembly {
            early_deblock,
            compact,
        },
        rolling.as_mut(),
    )?;
    let replay = compact && picture.next.is_some();
    if replay {
        // The last row or tile can end early. Replay so the next segment
        // sees unfiltered samples and complete prediction maps.
        let tables = std::mem::take(&mut picture.map.refs);
        drop(picture);
        picture = Picture::new(w, h, (cols * rows) as usize, PixelFormat::from_sps(sps))?;
        picture.poc = refs.poc;
        picture.map.kernels = workers.kernels;
        picture.map.refs = tables;
        picture.map.prepare_motion(slice)?;
    } else if full_tiles && early_deblock {
        picture.map.deblock_tile_seams(pps, &mut picture.planes);
        // All deblocking is complete. SAO must read the final seam pixels.
        let remaining = if filters == Filters::All && slice.fields.sao != [false; 2] {
            Filters::Sao
        } else {
            Filters::None
        };
        return picture.filter(slice, remaining, workers);
    } else if rolling.is_some() {
        // The row filter bypasses Picture::filter. Even empty readiness
        // maps have reserved capacity that must not follow the reference.
        picture.release_prediction_maps();
        return Ok(picture);
    } else if early_deblock {
        picture.map.rows_filtered = true;
    }
    if !parallel || replay {
        let data = slice.substream(unit, 0).ok_or(Error::Truncated)?;
        let mut reader = Reader::new(
            slice,
            data,
            picture,
            &refs.pictures,
            (0, 0),
            compensation::Scratch::for_serial_slice(slice)?,
        )?;
        reader.decode(unit, cols as usize, rows as usize)?;
        picture = reader.picture;
    }
    if picture.next.is_some() {
        return Ok(picture);
    }
    if picture.deferred_rows {
        return Err(Error::Truncated);
    }
    if postprocess.is_none() {
        picture.release_prediction_maps();
        return Ok(picture);
    }
    picture.filter(slice, filters, workers)
}

fn check_segment(previous: &SlicePrefix, slice: &SlicePrefix) -> Result<()> {
    let (a, b) = (&previous.fields, &slice.fields);
    if !std::sync::Arc::ptr_eq(&previous.pps, &slice.pps)
        || slice.first
        || a.poc_lsb != b.poc_lsb
        || a.refs != b.refs
        || previous.no_output_of_prior_pics != slice.no_output_of_prior_pics
        || a.output != b.output
    {
        return Err(Error::InvalidParameter("inconsistent picture segments"));
    }
    Ok(())
}

#[test]
fn serial_tile_rows_preserve_pixels_padding_and_guard_capacity() {
    for (chroma, columns) in [
        (Chroma::Mono, false),
        (Chroma::Yuv420, false),
        (Chroma::Yuv422, false),
        (Chroma::Yuv444, false),
        (Chroma::Yuv420, true),
        (Chroma::Yuv422, true),
    ] {
        let format = PixelFormat {
            chroma,
            luma_depth: 10,
            chroma_depth: if columns { 10 } else { 12 },
        };
        let init = PictureInit::Direct {
            tile_rows: true,
            columns,
            sao: false,
            intra_ctb_side: 0,
        };
        let mut picture =
            Picture::with_storage(88, 72, 9, format, init, Buffers::default()).unwrap();
        assert_eq!(picture.map.cells.len(), 88 * 72 / 16);
        let bases = picture.planes.each_ref().map(|p| p.samples.bytes.as_ptr());
        for plane in &picture.planes[..chroma.components()] {
            assert!(plane.samples.bytes.is_empty());
            assert!(!plane.available(plane.width - 1, plane.height - 1));
            assert!(plane.samples.bytes.capacity() >= plane.stride * plane.height * 2 + 16);
        }
        // First tile spans two CTB rows. A new column revisits row zero.
        picture.ensure_rows(32, chroma);
        for (c, plane) in picture.planes[..chroma.components()].iter_mut().enumerate() {
            assert_eq!(
                plane.samples.bytes.len(),
                32 / chroma.subsampling(c).1 * plane.stride * 2
            );
            let rows = 32 / chroma.subsampling(c).1;
            assert_eq!(!plane.ready_columns.is_empty(), columns);
            plane.mark_rect(0, 0, 1, rows / 4);
            assert!(plane.available(0, rows - 1));
            assert!(!plane.available(0, rows));
            assert!(!plane.available(4, 0));
            plane.samples.set(plane.width - 1, 917);
        }
        picture.ensure_rows(64, chroma);
        let last = picture.planes[0].stride * 64 - 1;
        picture.planes[0].samples.set(last, 991);
        picture.ensure_rows(32, chroma);
        assert!(picture.deferred_rows);
        assert_eq!(picture.planes[0].samples.get(last), 991);
        picture.ensure_rows(96, chroma); // partial final CTB
        assert!(!picture.deferred_rows);
        for (c, plane) in picture.planes[..chroma.components()].iter_mut().enumerate() {
            // A later inter segment may have forced complete allocation.
            // This must not publish any of the newly materialized rows.
            let rows = 32 / chroma.subsampling(c).1;
            assert!(plane.available(0, rows - 1));
            assert!(!plane.available(0, rows));
            plane.mark_rect(0, rows / 4, 1, (plane.height - rows) / 4);
            assert!(plane.available(0, plane.height - 1));
            assert_eq!(plane.samples.bytes.as_ptr(), bases[c]);
            assert_eq!(plane.samples.bytes.len(), plane.stride * plane.height * 2);
            assert_eq!(plane.samples.get(plane.stride * plane.height - 1), 0);
            plane.extend_right();
            assert_eq!(plane.samples.get(plane.stride - 1), 917);
        }
        if chroma == Chroma::Mono {
            assert!(picture.planes[1..]
                .iter()
                .all(|p| p.samples.bytes.is_empty()));
        }
    }
}

#[cfg(test)]
fn time_kernel(name: &str, count: u32, mut run: impl FnMut(de265_simd::Kernels)) {
    use crate::Acceleration::*;
    use std::{hint::black_box, time::Instant};
    for level in [Scalar, Sse41, Avx2, Neon] {
        let kernels = de265_simd::Kernels::new(level);
        if kernels.level() != level {
            continue;
        }
        let mut ns = [0.; 5];
        for elapsed in &mut ns {
            let begin = Instant::now();
            for _ in 0..count {
                run(black_box(kernels));
            }
            *elapsed = begin.elapsed().as_secs_f64() * 1e9 / f64::from(count);
        }
        ns.sort_by(f64::total_cmp);
        println!("{name:<20} {level:?} {:.2} ns", ns[2]);
    }
}

#[test]
#[ignore = "local measurement, run in release mode with --nocapture"]
fn benchmark_kernels() {
    compensation::benchmark();
    transform::benchmark();
    filter::benchmark();
    predict::benchmark();
}
