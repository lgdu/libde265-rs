// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of decctx.cc and dpb.cc, base layer.
//! HEVC decoding with reference retention and display-order output.
use super::{
    allocated, motion::Motion, reconstruct_video, Buffers, Filters, Frame, Picture, Plane,
};
use crate::{
    nal::{InputTag, NalHeader, NalUnit},
    params::{Metadata, ParameterSets, SeiMessage, SlicePrefix, SliceType},
    Error, Result,
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

mod budget;
mod display;
mod lookahead;
pub(super) use budget::working_bytes;
pub use budget::{BufferedAdmission, DEFAULT_PICTURE_BUDGET};

/// Type and active lists of the first slice, matching the first-CTU trace.
/// Each element is a full picture order count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureInfo {
    pub poc: i32,
    pub kind: SliceType,
    pub lists: [Vec<i32>; 2],
}

#[derive(Debug)]
pub struct Output {
    pub poc: i32,
    /// This picture or one of its references required error recovery.
    pub faulty: bool,
    pub tag: InputTag,
    pub header: NalHeader,
    /// Conformance window in luma samples, left, right, top, bottom.
    pub crop: [u32; 4],
    pub frame: Frame,
}

/// Recoverable diagnostics from [Decoder::recovering]. Missing reference
/// pictures themselves are signalled by [Output::faulty], as in libde265.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryWarning {
    Overflow,
    IncompleteSlice,
    BadEntryPoint,
    CtbOutsidePicture,
    TransformSkipClamped,
    BadSliceHeader,
    MissingPps,
    MissingSps,
    BadSubstreamEnd,
    BadSegmentAddress,
    DependentAtZero,
    NonIncreasingAddress,
    CollocatedMotionOutsideImage,
    ReferenceBitDepthMismatch,
    ReferenceSizeMismatch,
    ReferenceChromaMismatch,
}

pub(super) const MAX_WARNINGS: usize = 20;

// Keep the requested pool alive. In a buffered call without lookahead,
// sending the final component filters to a single worker serializes them
// while the caller waits. An I segment with no parallel substreams can
// also use the serial reconstruction maps, even in a tile-per-slice image.
fn inline_buffered_slice(workers: usize, slice: &SlicePrefix) -> bool {
    if workers != 1 {
        return false;
    }
    let pps = &slice.pps;
    let sps = &pps.sps;
    let intra = slice.fields.kind == SliceType::I;
    if intra && !pps.wpp && slice.entries.is_empty() {
        return true;
    }

    // One worker cannot decode two WPP rows simultaneously. Small pictures
    // rarely amortize the copies. Monochrome intra pictures cannot overlap
    // the 4:2:0 rolling filter with reconstruction, regardless of size.
    slice.first
        && !pps.tiles
        && (u64::from(sps.coded_width) * u64::from(sps.coded_height) <= 1024 * 1024
            || (intra && !sps.has_chroma()))
        && (!pps.wpp || slice.entries.len() + 1 == sps.ctb_dimensions().1 as usize)
}

impl Picture {
    fn into_buffers(self) -> Buffers {
        Buffers {
            cells: self.map.cells,
            motions: self.map.motions,
            planes: self.planes.map(|p| p.samples.bytes),
        }
    }

    // Keep one extra occurrence so Decoder::warn can signal overflow. A
    // replayed WPP segment discards its first pass together with this queue.
    pub(super) fn reference_warning(&mut self, warning: RecoveryWarning) {
        // A failed temporal candidate can fall back to another candidate.
        // Track unusable prediction pixels even after the warning queue fills.
        self.reference_faulty |= warning != RecoveryWarning::CollocatedMotionOutsideImage;
        if self.reference_warnings.len() <= MAX_WARNINGS {
            self.reference_warnings.push(warning);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RefId {
    pub poc: i32,
    pub long: bool,
}

pub(super) type Lists = [Vec<RefId>; 2];

// Motion indices are local to an independent slice. Save a table only when
// the mapping changes. A picture with uniform lists allocates no history.
#[derive(Default)]
pub(super) struct RefTables {
    pub active: Lists,
    previous: Vec<Lists>,
}

impl RefTables {
    pub fn select(&mut self, first: bool, lists: Lists) {
        if first {
            self.active = lists;
        } else if lists != self.active {
            self.previous
                .push(std::mem::replace(&mut self.active, lists));
        }
    }

    pub fn index(&self) -> u32 {
        self.previous.len() as u32
    }

    pub fn at(&self, index: u32) -> &Lists {
        self.previous.get(index as usize).unwrap_or(&self.active)
    }
}

// Future pictures only address collocated motion on a 16x16 grid. Drop
// the full 4x4 syntax map, SAO parameters and prediction availability.
pub(super) struct Stored {
    pub poc: i32,
    faulty: bool,
    refs: RefTables,
    tables: Vec<u32>,
    pub planes: [Plane; 3],
    motion: Vec<Motion>,
    stride: usize,
}

impl Stored {
    fn new(
        picture: Picture,
        faulty: bool,
        slice: &SlicePrefix,
        spare: &mut Buffers,
    ) -> Result<Self> {
        let stride = picture.planes[0].width.div_ceil(16);
        let rows = picture.planes[0].height.div_ceil(16);
        let mut motion = if picture.map.motions.is_empty() {
            Vec::new()
        } else {
            allocated(stride * rows)?
        };
        let mut tables = if picture.map.refs.index() == 0 {
            Vec::new()
        } else {
            allocated(stride * rows)?
        };
        let log = slice.pps.sps.log2_ctb;
        let cols = slice.pps.sps.ctb_dimensions().0 as usize;
        for (i, m) in motion.iter_mut().enumerate() {
            let (x, y) = (i % stride * 16, i / stride * 16);
            *m = picture.map.motion(y / 4 * picture.map.stride + x / 4);
            if let Some(table) = tables.get_mut(i) {
                *table = picture.map.regions[(y >> log) * cols + (x >> log)].table;
            }
        }
        spare.cells = picture.map.cells;
        spare.motions = picture.map.motions;
        Ok(Self {
            poc: picture.poc,
            faulty,
            refs: picture.map.refs,
            tables,
            planes: picture.planes,
            motion,
            stride,
        })
    }
    pub(super) fn collocated(
        &self,
        x: usize,
        y: usize,
    ) -> std::result::Result<Option<(Motion, &Lists)>, RecoveryWarning> {
        // The referenced position is the top-left of the 16x16 cell, even
        // when only part of that cell belongs to the collocated picture.
        let (x, y) = (x & !15, y & !15);
        if x >= self.planes[0].width || y >= self.planes[0].height {
            return Err(RecoveryWarning::CollocatedMotionOutsideImage);
        }
        let i = y / 16 * self.stride + x / 16;
        let Some(&m) = self.motion.get(i) else {
            return Ok(None);
        };
        Ok(m.inter()
            .then(|| (m, self.refs.at(self.tables.get(i).copied().unwrap_or(0)))))
    }
}

/// Display ownership for the built-in C allocator. Reference pixels
/// are immutable until both the DPB and the last image have let go.
#[doc(hidden)]
pub enum DisplayPlanes {
    Owned([Vec<u8>; 3]),
    Shared(SharedPlanes),
}

#[doc(hidden)]
pub struct SharedPlanes(Arc<Stored>);

/// Reconstruction and display pitch for a validated coded plane width,
/// in samples. Byte stride is this value times the component sample size.
#[doc(hidden)]
pub const fn plane_stride(width: usize) -> usize {
    width.next_multiple_of(16)
}

impl SharedPlanes {
    /// Includes the initialized 16-byte guard following the last row.
    pub fn guarded(&self, c: usize) -> &[u8] {
        &self.0.planes[c].samples.bytes
    }

    fn pixels(&self, c: usize) -> &[u8] {
        let bytes = self.guarded(c);
        &bytes[..bytes.len() - 16]
    }
}

struct Queued {
    latency: u32,
    display_id: usize,
    display_bytes: u64,
    output: Output,
    planes: DisplayPlanes,
}

// v1.1.3 reads both switches when decode_some closes the picture, which
// can be several calls after reconstruction of the last segment.
struct DisplayFinish {
    filters: Filters,
    check_hash: bool,
    suffixes: Vec<SeiMessage>,
    pass: FilterPass,
}

enum FilterPass {
    Deferred { inline: bool },
    // WPP rows and tiles may have overwritten prediction samples and
    // discarded motion lines. Keep the original, already owned VCL only
    // for this one complete segment, never a second copy of the picture.
    Fused { applied: Filters, unit: NalUnit },
}

struct Pending {
    finish: Option<DisplayFinish>,
    // Highest decoded sublayer when this picture activated its SPS.
    // This is not the temporal_id of the picture itself.
    highest_tid: Option<u8>,
    h: NalHeader,
    tag: InputTag,
    picture: Picture,
    slice: SlicePrefix,
    keep: Vec<i32>,
    reset: bool,
    faulty: bool,
}

// A missing reference has no motion. A format mismatch can still supply
// collocated motion metadata, but must never supply prediction pixels.
#[derive(Clone)]
pub(super) enum Reference {
    Missing,
    Available(Arc<Stored>),
    Mismatch(Arc<Stored>, RecoveryWarning),
}

impl Reference {
    fn select(pic: &Arc<Stored>, sps: &crate::params::SpsPrefix, recover: bool) -> Result<Self> {
        use RecoveryWarning::*;
        let [y, cb, _] = &pic.planes;
        let (sx, sy) = sps.chroma.subsampling(1);
        let chroma_size = if sps.has_chroma() {
            (y.width / sx, y.height / sy)
        } else {
            (0, 0)
        };
        let size = (y.width, y.height) != (sps.coded_width as usize, sps.coded_height as usize);
        let depth = y.samples.depth != sps.luma_depth || cb.samples.depth != sps.chroma_depth;
        let chroma = (cb.width, cb.height) != chroma_size;
        if !recover {
            // Preserve strict mode's error order for simultaneous changes.
            if size {
                return Err(Error::Unsupported("reference size change"));
            }
            if chroma {
                return Err(Error::Unsupported("reference chroma change"));
            }
            if depth {
                return Err(Error::Unsupported("reference bit depth change"));
            }
        }
        // motion.cc checks size, depth, then chroma, once per used predictor.
        let mismatch = if size {
            ReferenceSizeMismatch
        } else if depth {
            ReferenceBitDepthMismatch
        } else if chroma {
            ReferenceChromaMismatch
        } else {
            return Ok(Self::Available(Arc::clone(pic)));
        };
        Ok(Self::Mismatch(Arc::clone(pic), mismatch))
    }

    pub(super) fn motion_picture(&self) -> Option<&Stored> {
        match self {
            Self::Missing => None,
            Self::Available(pic) | Self::Mismatch(pic, _) => Some(pic),
        }
    }
}

pub(super) type References = [Vec<Reference>; 2];

#[derive(Default)]
pub(super) struct ReferenceLists {
    pub(super) spare: Buffers,
    pub poc: i32,
    pub ids: Lists,
    pub pictures: References,
    faulty: bool,
}

#[derive(Default)]
struct Order {
    prev: Option<i32>,
    suppress_rasl: bool,
    after_eos: bool,
}

fn extend_poc(prev: i32, lsb: i32, period: i32) -> Result<i32> {
    let last = prev.rem_euclid(period);
    let delta = lsb - last;
    let delta = if delta <= -(period / 2) {
        delta + period
    } else if delta > period / 2 {
        delta - period
    } else {
        delta
    };
    prev.checked_add(delta)
        .ok_or(Error::InvalidParameter("picture order count"))
}

impl Order {
    fn derive(&self, h: NalHeader, slice: &SlicePrefix) -> Result<(i32, bool)> {
        let reset =
            h.is_idr() || h.is_bla() || (h.is_cra() && (self.after_eos || self.prev.is_none()));
        let period = 1 << slice.pps.sps.log2_max_poc_lsb;
        let lsb = slice.fields.poc_lsb as i32;
        let poc = if reset {
            lsb
        } else {
            extend_poc(self.prev.unwrap_or(0), lsb, period)?
        };
        Ok((poc, reset))
    }
    fn commit(&mut self, h: NalHeader, poc: i32, reset: bool) {
        if h.is_irap() {
            self.suppress_rasl = reset;
        }
        if h.temporal_id == 0 && !h.is_sublayer_non_reference() && !h.is_rasl() && !h.is_radl() {
            self.prev = Some(poc);
        }
    }
}

// Reordering can release a run of pictures at an IDR. A single spare
// loses most of those allocations; keep a bounded stack for that burst.
// No kept reference, displayed plane or application allocation can enter it.
type PlaneSet = [Vec<u8>; 3];

#[derive(Default)]
struct PlanePool {
    sizes: Option<[usize; 3]>,
    limit: usize,
    free: Vec<PlaneSet>,
}

impl PlanePool {
    // Four UHD Main 10 sets fit within this budget. For a picture
    // larger than the budget, keep only the next working set.
    const BUDGET: usize = 96 * 1024 * 1024;

    fn configure(&mut self, sps: &crate::params::SpsPrefix) {
        let w = sps.coded_width as usize;
        let h = sps.coded_height as usize;
        // The syntax may be valid even if reconstruction will reject the size.
        if !super::supported_picture_size(w, h) {
            return;
        }
        let (sx, sy) = sps.chroma.subsampling(1);
        let y = plane_stride(w) * h * usize::from(sps.luma_depth.div_ceil(8));
        let c = if sps.has_chroma() {
            plane_stride(w / sx) * (h / sy) * usize::from(sps.chroma_depth.div_ceil(8))
        } else {
            0
        };
        let sizes = [y + 16, c + 16, c + 16];
        if self.sizes != Some(sizes) {
            self.free.clear();
            self.limit = (Self::BUDGET / sizes.iter().sum::<usize>()).clamp(1, 4);
            self.sizes = Some(sizes);
        }
    }

    fn put(&mut self, planes: PlaneSet) {
        if self.free.len() < self.limit.max(1)
            && self
                .sizes
                .is_none_or(|sizes| sizes == planes.each_ref().map(Vec::capacity))
            && self.free.try_reserve(1).is_ok()
        {
            self.free.push(planes);
        }
    }

    fn release(&mut self, stored: Arc<Stored>) {
        if let Some(picture) = Arc::into_inner(stored) {
            self.put(picture.planes.map(|p| p.samples.bytes));
        }
    }
}

/// Push complete, de-escaped NAL units in decoding order. Drain [Self::pop]
/// after every push and once more after [Self::flush]. The default decoder
/// is strict. Use [Self::recovering] for input with packet loss.
#[derive(Default)]
pub struct Decoder {
    sets: ParameterSets,
    order: Order,
    // Keep even the POC of a concealed reference until it leaves the RPS.
    // A later long-term lookup may supply only the low bits of that POC.
    dpb: BTreeMap<i32, Option<Arc<Stored>>>,
    workers: super::workers::Pool,
    verify: bool,
    recover: bool,
    suppress_faulty: bool,
    warnings: VecDeque<RecoveryWarning>,
    pending: Option<Pending>,
    preview: Option<Box<lookahead::Preview>>,
    reorder: BTreeMap<i32, Queued>,
    // Prefix already bumped by H.265 but still awaiting v1.1.3 C delivery.
    output_due: usize,
    display_only: bool,
    display_slots: display::Slots,
    spare_output: Vec<u8>,
    spare: Buffers,
    pool: PlanePool,
    release_prior: bool,
    ready: VecDeque<Queued>,
    ready_bytes: u64,
    picture_budget: budget::PictureBudget,
}

impl Decoder {
    /// Conceal unavailable references, skip PPSs referring to a missing SPS,
    /// and resume at the next picture after missing segments. Only fully
    /// reconstructed pictures can be published.
    /// Holds a completed picture until the next boundary so that a repeated
    /// last segment can still mark it faulty. Check [Self::pop_warning]
    /// after each input step and after draining.
    /// Unsupported features, resource errors and failed hashes remain errors.
    pub fn recovering() -> Self {
        Self {
            recover: true,
            ..Self::default()
        }
    }

    /// C adapter mode. Retrieve pictures exclusively through
    /// [Self::pop_for_display] so no packed Rust output needs reserving.
    /// Like libde265, only check optional hashes on pictures marked for output.
    #[doc(hidden)]
    pub fn recovering_for_display() -> Self {
        Self {
            display_only: true,
            ..Self::recovering()
        }
    }

    /// Affect future publication only. A suppressed picture still participates
    /// in prediction and POC derivation. This setting survives [Self::reset].
    pub fn set_suppress_faulty_pictures(&mut self, suppress: bool) {
        self.suppress_faulty = suppress;
    }

    /// Return the oldest recovery warning. The queue holds up to 20 entries.
    pub fn pop_warning(&mut self) -> Option<RecoveryWarning> {
        self.warnings.pop_front()
    }

    fn warn(&mut self, warning: RecoveryWarning) {
        if self.warnings.len() < MAX_WARNINGS {
            self.warnings.push_back(warning);
        } else if let Some(last) = self.warnings.back_mut() {
            *last = RecoveryWarning::Overflow;
        }
    }

    // Only handle faults from the bitstream. In particular, never turn an
    // observer's rejection, an allocation failure or a worker error into OK.
    fn slice_error(&mut self, error: Error, check_hash: bool) -> Result<Option<PictureInfo>> {
        use RecoveryWarning::*;
        if !self.recover {
            return Err(error);
        }
        if let Some(pending) = &mut self.pending {
            pending.faulty = true;
        }
        let warning = match error {
            Error::InvalidParameter("missing PPS" | "slice_pic_parameter_set_id") => MissingPps,
            Error::InvalidParameter("missing SPS") => MissingSps,
            Error::InvalidParameter(
                "slice_type" | "inconsistent slice segment" | "inconsistent slice POC",
            ) => BadSliceHeader,
            Error::InvalidParameter("dependent slice with address zero") => DependentAtZero,
            Error::InvalidParameter(
                "non-increasing slice segment address" | "overlapping slice segments",
            ) => NonIncreasingAddress,
            Error::InvalidParameter("slice_segment_address") => {
                self.warn(BadSegmentAddress);
                return Err(error);
            }
            Error::InvalidParameter("orphan slice segment") => return Ok(None),
            Error::InvalidParameter("non-contiguous slice segments") => IncompleteSlice,
            Error::InvalidParameter("entry point outside slice" | "unused slice entry points") => {
                BadEntryPoint
            }
            Error::InvalidParameter("end_of_slice_segment_flag") => CtbOutsidePicture,
            Error::InvalidParameter("end_of_sub_stream_one_bit") => BadSubstreamEnd,
            Error::Truncated if !check_hash => IncompleteSlice,
            _ => return Err(error),
        };
        self.warn(warning);
        Ok(None)
    }

    /// Require a matching decoded_picture_hash suffix for each accepted
    /// picture before publishing its pixels or retaining it as a reference.
    pub fn verified() -> Self {
        Self {
            verify: true,
            ..Self::default()
        }
    }

    fn should_check_hash(&self, requested: bool, output: bool) -> bool {
        // v1.1.3 sei.cc skips PicOutputFlag == 0 in the C adapter. Suppressed
        // RASLs never reach pending, so the slice flag suffices here.
        self.verify || (requested && (!self.display_only || output))
    }

    /// Limit CPU instructions for subsequent reconstruction. Unsupported
    /// levels fall back to the best supported lower level.
    pub fn set_acceleration(&mut self, ceiling: crate::Acceleration) {
        self.preview = None;
        self.workers.kernels = de265_simd::Kernels::new(ceiling);
    }

    /// Active CPU level. Individual kernels may fall back to scalar.
    pub fn acceleration(&self) -> crate::Acceleration {
        self.workers.kernels.level()
    }

    /// Set the number of reusable decoding workers (maximum 32).
    /// Zero restores serial decoding. The configuration survives reset.
    pub fn set_worker_threads(&mut self, count: usize) -> Result<()> {
        self.preview = None;
        self.workers.set(count)
    }

    /// Number of background workers owned by this decoder.
    pub fn worker_threads(&self) -> usize {
        self.workers.len()
    }

    /// Discard buffered pictures and parameter sets, preserving verification policy.
    pub fn reset(&mut self) {
        self.reset_with_sets(ParameterSets::default());
    }

    /// Seek within the same stream, retaining the VPS, SPS and PPS already parsed.
    /// As in libde265's C API, resume at a random access point. Use [Self::reset]
    /// instead when opening an independent stream with unrelated parameter sets.
    pub fn reset_for_seek(&mut self) {
        let mut sets = std::mem::take(&mut self.sets);
        sets.forget_picture();
        self.reset_with_sets(sets);
    }

    fn reset_with_sets(&mut self, sets: ParameterSets) {
        self.workers.workspaces = Default::default();
        *self = Self {
            sets,
            workers: std::mem::take(&mut self.workers),
            verify: self.verify,
            recover: self.recover,
            display_only: self.display_only,
            suppress_faulty: self.suppress_faulty,
            picture_budget: self.picture_budget,
            ..Self::default()
        };
    }

    pub fn pop(&mut self) -> Option<Output> {
        let mut ready = self.take_ready()?;
        self.release_display(ready.display_id);
        match ready.planes {
            DisplayPlanes::Owned(planes) => {
                ready
                    .output
                    .frame
                    .append_visible(planes.each_ref().map(Vec::as_slice), ready.output.crop);
                self.pool.put(planes);
            }
            DisplayPlanes::Shared(shared) => {
                ready
                    .output
                    .frame
                    .append_visible(std::array::from_fn(|c| shared.pixels(c)), ready.output.crop);
                self.recycle_shared(shared);
            }
        }
        Some(ready.output)
    }

    /// Preserve the adapter that only takes exclusive plane ownership.
    #[doc(hidden)]
    pub fn pop_for_c(&mut self) -> Option<(Output, Option<[Vec<u8>; 3]>)> {
        let front = self.ready.front()?;
        // The old adapter has no stride field. Only expose raw planes
        // when concatenating them still yields the visible Rust layout.
        let frame = &front.output.frame;
        if front.output.crop == [0; 4]
            && matches!(front.planes, DisplayPlanes::Owned(_))
            && (0..frame.format.chroma.components()).all(|c| {
                let width = frame.width / frame.format.chroma.subsampling(c).0;
                width == plane_stride(width)
            })
        {
            let (output, Some(DisplayPlanes::Owned(planes))) = self.pop_for_display()? else {
                unreachable!()
            };
            Some((output, Some(planes)))
        } else {
            self.pop().map(|output| (output, None))
        }
    }

    /// When the C allocator takes the planes, Output carries metadata only.
    #[doc(hidden)]
    pub fn pop_for_display(&mut self) -> Option<(Output, Option<DisplayPlanes>)> {
        let (id, output, planes) = self.pop_for_display_with_id()?;
        self.release_display(id);
        Some((output, Some(planes)))
    }

    /// Identity survives display reordering and an external allocator copying
    /// the image. POC, PTS and caller-provided tags can all repeat.
    #[doc(hidden)]
    pub fn pop_for_display_with_id(&mut self) -> Option<(usize, Output, DisplayPlanes)> {
        let mut ready = self.take_ready()?;
        self.spare_output = std::mem::take(&mut ready.output.frame.data);
        Some((ready.display_id, ready.output, ready.planes))
    }

    /// An image may outlive its DPB entry. Never reclaim a live reference.
    #[doc(hidden)]
    pub fn recycle_shared(&mut self, shared: SharedPlanes) {
        self.pool.release(shared.0);
    }

    /// Reuse a released C image only after its borrow has ended.
    #[doc(hidden)]
    pub fn recycle_planes(&mut self, planes: [Vec<u8>; 3]) {
        self.pool.put(planes);
    }

    /// Offer a previously consumed output allocation for reuse. The decoder
    /// keeps at most one empty buffer and drops it on reset. No reference
    /// picture is ever exposed through the returned frame.
    pub fn recycle_output_buffer(&mut self, mut data: Vec<u8>) {
        data.clear();
        self.spare_output = data;
    }

    fn bump(&mut self, max: usize) -> Result<()> {
        // Reserve the whole display batch before removing any pictures from
        // the reorder queue. A failed reservation leaves them available to drain.
        self.ready
            .try_reserve(self.reorder.len().saturating_sub(max))
            .map_err(|_| Error::AllocationFailed)?;
        while self.reorder.len() > max {
            if let Some(mut entry) = self.reorder.first_entry() {
                if !self.display_only {
                    // Rust pop() returns tightly packed pixels and cannot
                    // fail. The C path never needs this staging buffer.
                    let Queued { output, planes, .. } = entry.get_mut();
                    let bytes = match planes {
                        DisplayPlanes::Owned(planes) => {
                            planes.iter().map(Vec::len).sum::<usize>() + 48
                        }
                        DisplayPlanes::Shared(shared) => {
                            (0..3).map(|c| shared.guarded(c).len()).sum()
                        }
                    };
                    if self.spare_output.capacity() > bytes {
                        self.spare_output = Vec::new();
                    }
                    self.spare_output
                        .try_reserve_exact(bytes)
                        .map_err(|_| Error::AllocationFailed)?;
                    output.frame.data = std::mem::take(&mut self.spare_output);
                }
                let ready = entry.remove();
                self.output_due = self.output_due.saturating_sub(1);
                self.ready_bytes += ready.display_bytes;
                self.ready.push_back(ready);
            }
        }
        Ok(())
    }

    fn release_prior_pictures(&mut self) -> Result<()> {
        if self.release_prior {
            self.bump(0)?;
            self.release_prior = false;
        }
        Ok(())
    }

    /// The current picture can still receive suffix SEI messages.
    pub fn has_pending_picture(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.picture.next.is_none())
    }

    /// A picture is still being assembled, including an unfinished multi-slice picture.
    #[doc(hidden)]
    pub fn has_open_picture(&self) -> bool {
        self.pending.is_some()
    }

    /// Pictures awaiting a boundary, display reordering, or retrieval.
    pub fn queued_pictures(&self) -> usize {
        usize::from(self.pending.is_some()) + self.reorder.len() + self.ready.len()
    }

    /// v1.1.3 dpb::has_free_dpb_picture checks before consuming a NAL.
    /// Count an image once even if it is both referenced and awaiting output.
    #[doc(hidden)]
    pub fn display_buffer_full(&self) -> bool {
        self.display_slots.full(self.pending.is_some())
    }

    /// Called when a picture leaves the external FIFO (or fails to enter it).
    #[doc(hidden)]
    pub fn release_display(&mut self, id: usize) {
        self.display_slots.release(id);
    }

    /// Close one access unit without losing its references or draining B frames.
    pub fn finish_picture(&mut self) -> Result<bool> {
        self.release_prior_pictures()?;
        if self.pending.is_none() {
            return Ok(false);
        }
        if !self.has_pending_picture() {
            if self.recover {
                self.pending = None;
                self.warn(RecoveryWarning::IncompleteSlice);
                return Ok(true);
            }
            return Err(Error::Truncated);
        }
        if self.verify {
            return Err(Error::MissingPictureHash);
        }
        if let Some(mut pending) = self.pending.take() {
            if let Some(finish) = pending.finish.take() {
                pending.picture = self.finish_display(pending.picture, &pending.slice, finish)?;
            }
            self.commit(pending)?;
        }
        Ok(true)
    }

    /// Parameter writes also affect an uncommitted picture, including
    /// the last one before end-of-stream. Published pictures are immutable.
    #[doc(hidden)]
    pub fn update_display_controls(&mut self, filters: Filters, check_hash: bool) {
        if let Some(finish) = self.pending.as_mut().and_then(|p| p.finish.as_mut()) {
            finish.filters = filters;
            finish.check_hash = check_hash;
        }
    }

    fn finish_display(
        &self,
        picture: Picture,
        slice: &SlicePrefix,
        finish: DisplayFinish,
    ) -> Result<Picture> {
        let picture = match finish.pass {
            FilterPass::Deferred { inline } => {
                if inline {
                    picture.filter(slice, finish.filters, &super::workers::Pool::default())?
                } else {
                    picture.filter(slice, finish.filters, &self.workers)?
                }
            }
            FilterPass::Fused { applied, unit } if applied != finish.filters => {
                // Reference marking and header inspection have already run.
                // The DPB cannot advance until this picture is committed.
                // Replay pixels only, serially, reusing the original storage.
                let (mut refs, _) = self.references(slice, picture.poc)?;
                let mut serial = super::workers::Pool::default();
                serial.kernels = picture.map.kernels;
                refs.spare = picture.into_buffers();
                let replay =
                    reconstruct_video(&unit, slice, Some(finish.filters), refs, None, &serial)?;
                // Only a complete single segment is eligible for replay.
                // Never commit an unfinished reconstruction as a reference.
                if replay.next.is_some() {
                    return Err(Error::InvalidParameter("incomplete picture"));
                }
                replay
            }
            FilterPass::Fused { .. } => picture,
        };
        if self.should_check_hash(finish.check_hash, slice.fields.output) {
            for hash in finish
                .suffixes
                .iter()
                .filter_map(|m| m.picture_hash.as_ref())
            {
                picture.verify(hash)?;
            }
        }
        Ok(picture)
    }

    /// Release delayed output while preserving references for later input.
    pub fn drain(&mut self) -> Result<()> {
        self.finish_picture()?;
        self.bump(0)?;
        Ok(())
    }

    /// Release all delayed output and discard references. Idempotent.
    pub fn flush(&mut self) -> Result<()> {
        self.preview = None;
        self.drain()?;
        self.dpb.clear();
        self.display_slots.retire(&[]);
        self.order = Order::default();
        Ok(())
    }

    fn references(&self, s: &SlicePrefix, poc: i32) -> Result<(ReferenceLists, Vec<i32>)> {
        let mut refs = ReferenceLists {
            poc,
            ..Default::default()
        };
        let mut keep = Vec::new();
        let mut groups: [Vec<RefId>; 3] = Default::default();
        for r in &s.fields.refs.short.pictures {
            let id = poc
                .checked_add(i32::from(r.delta_poc))
                .ok_or(Error::InvalidParameter("short-term POC"))?;
            // Missing StFoll pictures are ignored, unlike StCurr and LtFoll.
            if r.used || self.dpb.contains_key(&id) {
                keep.push(id);
            }
            if r.used {
                groups[usize::from(id > poc)].push(RefId {
                    poc: id,
                    long: false,
                });
            }
        }
        let period = 1i32 << s.pps.sps.log2_max_poc_lsb;
        for r in &s.fields.refs.long {
            let lsb = r.poc_lsb as i32;
            let id = if let Some(cycle) = r.msb_cycle {
                let msb = i64::from(poc)
                    - i64::from(s.fields.poc_lsb)
                    - i64::from(period) * i64::from(cycle);
                i32::try_from(msb + i64::from(lsb))
                    .map_err(|_| Error::InvalidParameter("long-term POC"))?
            } else {
                let mut candidates = self
                    .dpb
                    .keys()
                    .copied()
                    .filter(|x| x.rem_euclid(period) == lsb);
                // v1.1.3 uses the signalled LSB as the POC when the MSB
                // cannot be recovered from the decoded picture buffer.
                let id = match candidates.next() {
                    Some(id) => id,
                    None if self.recover => lsb,
                    None if !r.used => continue,
                    None => return Err(Error::MissingReference(lsb)),
                };
                if candidates.next().is_some() {
                    return Err(Error::InvalidParameter("ambiguous long-term POC"));
                }
                id
            };
            if self.recover || self.dpb.contains_key(&id) {
                keep.push(id);
            }
            if r.used {
                groups[2].push(RefId {
                    poc: id,
                    long: true,
                });
            }
        }
        // Integrity follows the full *current* reference set, even when
        // list modification removes a picture from the active predictors.
        // Pictures retained only for future use do not taint this picture.
        let lookup = |id: RefId| self.dpb.get(&id.poc).and_then(Option::as_ref);
        refs.faulty = groups
            .iter()
            .flatten()
            .any(|&id| lookup(id).is_none_or(|stored| stored.faulty));
        if let Some(inter) = &s.fields.inter {
            for l in 0..2 {
                let order: Vec<_> = groups[l]
                    .iter()
                    .chain(&groups[1 - l])
                    .chain(&groups[2])
                    .copied()
                    .collect();
                if order.is_empty() {
                    return Err(Error::InvalidParameter("empty reference list"));
                }
                for n in 0..usize::from(inter.active[l]) {
                    let index = inter.modified_lists[l]
                        .get(n)
                        .map_or(n % order.len(), |&v| usize::from(v));
                    let id = *order
                        .get(index)
                        .ok_or(Error::InvalidParameter("reference list index"))?;
                    refs.ids[l].push(id);
                    let Some(pic) = lookup(id) else {
                        if !self.recover {
                            return Err(Error::MissingReference(id.poc));
                        }
                        refs.pictures[l].push(Reference::Missing);
                        continue;
                    };
                    refs.pictures[l].push(Reference::select(pic, &s.pps.sps, self.recover)?);
                }
            }
        }
        Ok((refs, keep))
    }

    /// Returns the first slice's reference lists, independent of when
    /// its visible pixels are released in presentation order.
    pub fn push(&mut self, unit: &NalUnit) -> Result<Option<PictureInfo>> {
        self.push_with_lookahead(unit, None)
    }

    /// Like [Self::push], with an optional hint about the next VCL unit.
    /// The caller must still push every unit, including suffix SEI and
    /// the hinted slice. At most one independent picture is reconstructed
    /// ahead on a scoped thread sharing the current row pool. Display,
    /// verification, reference changes and errors remain in input order.
    /// Incorrect hints are discarded. Recovery always uses the serial path.
    pub fn push_with_lookahead(
        &mut self,
        unit: &NalUnit,
        next_vcl: Option<&NalUnit>,
    ) -> Result<Option<PictureInfo>> {
        match self.process(
            Cow::Borrowed(unit),
            Filters::All,
            self.recover,
            false,
            next_vcl,
            |_| Ok(None),
        ) {
            // An early PPS cannot be installed. The stream may send a
            // complete SPS/PPS pair before any slice needs it. The buffered
            // ABI instead returns the PPS status for this particular step.
            Err(Error::InvalidParameter("missing SPS")) if self.recover => {
                self.warn(RecoveryWarning::MissingSps);
                Ok(None)
            }
            result => {
                if result.is_err() {
                    self.preview = None;
                }
                result
            }
        }
    }

    /// Defer publication until the next access unit or [Self::finish_picture].
    /// The observer can reject a parsed header before allocating the picture.
    /// Optional hash checking accepts streams with no decoded_picture_hash.
    /// A [Self::verified] decoder still requires a hash.
    pub fn push_buffered(
        &mut self,
        unit: &NalUnit,
        filters: Filters,
        check_hash: bool,
        inspect: impl FnOnce(&Metadata) -> Result<()>,
    ) -> Result<Option<PictureInfo>> {
        self.preview = None;
        self.process(Cow::Borrowed(unit), filters, true, check_hash, None, |m| {
            inspect(m).map(|()| None)
        })
    }

    /// The C adapter resolves its frame-rate table after SPS activation.
    /// Retain that decision across segments and subsequent control changes.
    #[doc(hidden)]
    pub fn push_for_display(
        &mut self,
        unit: NalUnit,
        filters: Filters,
        check_hash: bool,
        inspect: impl FnOnce(&Metadata) -> Result<u8>,
    ) -> Result<Option<PictureInfo>> {
        self.preview = None;
        self.process(Cow::Owned(unit), filters, true, check_hash, None, |m| {
            inspect(m).map(Some)
        })
    }

    fn process(
        &mut self,
        input: Cow<'_, NalUnit>,
        filters: Filters,
        buffered: bool,
        check_hash: bool,
        next_vcl: Option<&NalUnit>,
        inspect: impl FnOnce(&Metadata) -> Result<Option<u8>>,
    ) -> Result<Option<PictureInfo>> {
        let unit = input.as_ref();
        let h = unit.header()?;
        // A suffix may verify and commit the preceding picture. Everything
        // else either consumes the prediction now or invalidates it.
        let preview = if h.unit_type == 40 {
            None
        } else {
            self.preview.take()
        };
        if h.layer_id != 0 {
            return Ok(None);
        }
        if h.is_vcl() {
            self.release_prior_pictures()?;
        }
        let first = h.is_vcl() && unit.rbsp().first().is_some_and(|b| b & 0x80 != 0);
        let complete = self.has_pending_picture();
        if self.pending.is_some() && !complete {
            // Never consume the next first_slice_segment_in_pic_flag as a
            // continuation of a damaged access unit (especially an IDR).
            if !h.is_vcl() || (self.recover && first) {
                self.finish_picture()?;
            }
        } else if complete
            && (first
                || (!self.recover && h.is_vcl())
                || ((!buffered || self.verify) && matches!(h.unit_type, 32..=35 | 39)))
        {
            // In buffered mode, new parameter sets may replace those in
            // the cache before the next VCL closes the previous picture.
            // Pending keeps that picture's own PPS and SPS alive.
            self.finish_picture()?;
        }
        let mut diagnostics = crate::params::PpsDiagnostics::default();
        let parsed = self
            .sets
            .inspect_with_diagnostics(unit, &mut diagnostics, self.display_only);
        if self.recover && diagnostics.transform_skip_clamped {
            self.warn(RecoveryWarning::TransformSkipClamped);
        }
        let metadata = match parsed {
            Err(e) if h.is_vcl() => return self.slice_error(e, check_hash),
            other => other?,
        };
        let mut highest_tid = inspect(&metadata)?;
        if let Metadata::Sei(mut messages) = metadata {
            if let (40, Some(finish)) = (
                h.unit_type,
                self.pending.as_mut().and_then(|p| p.finish.as_mut()),
            ) {
                // The C parser reads only the first message per NAL. Reuse
                // its allocation, and keep no unrelated payloads.
                if messages.first().is_some_and(|m| m.picture_hash.is_some()) {
                    if finish.suffixes.is_empty() {
                        finish.suffixes = messages;
                    } else {
                        finish
                            .suffixes
                            .try_reserve(messages.len())
                            .map_err(|_| Error::AllocationFailed)?;
                        finish.suffixes.append(&mut messages);
                    }
                }
                return Ok(None);
            }
            if let (40, Some(pending)) = (h.unit_type, &self.pending) {
                if self.should_check_hash(check_hash, pending.slice.fields.output) {
                    for hash in messages.iter().filter_map(|m| m.picture_hash.as_ref()) {
                        if let Err(err) = pending.picture.verify(hash) {
                            self.pending = None;
                            return Err(err);
                        }
                    }
                    if self.verify && messages.iter().any(|m| m.picture_hash.is_some()) {
                        let pending = self.pending.take().ok_or(Error::MissingPictureHash)?;
                        self.commit(pending)?;
                    }
                }
            }
            return Ok(None);
        }
        if h.unit_type == 36 {
            // EOS ends a sequence, not necessarily the bitstream. Keep the
            // reorder queue until the next IRAP or the caller's final drain.
            // Buffered C delivery closes the last AU on the next VCL step.
            if !buffered {
                self.finish_picture()?;
            }
            self.order.after_eos = true;
        } else if h.unit_type == 37 && !self.display_only {
            // v1.1.3 consumes EOB as a NAL. Only the C caller's end
            // marker initiates the final decode_some / drain steps.
            self.flush()?;
        }
        let Metadata::Slice(slice) = metadata else {
            return Ok(None);
        };
        if self.recover && !slice.first {
            // ParameterSets may still have syntax for a lost first segment.
            // Never resume it without matching reconstructed CTBs.
            if self.pending.is_none() {
                // H.265 8.1.3: RASL pictures associated with an IRAP that has
                // NoRaslOutputFlag equal to 1 are not output. This decoder
                // discards the whole picture, so no pending image remains for
                // later segments. Those segments, including dependent ones,
                // must be skipped with the picture rather than reported as a
                // missing first slice (C API error 16).
                if self.order.suppress_rasl && h.is_rasl() {
                    return Ok(None);
                }
                return if slice.dependent {
                    Err(Error::InvalidParameter("missing initial slice"))
                } else {
                    Ok(None)
                };
            }
            if self.has_pending_picture() {
                return self.slice_error(
                    Error::InvalidParameter("overlapping slice segments"),
                    check_hash,
                );
            }
        }
        let (tag, prev, damaged, first_slice) = if let Some(pending) = self.pending.take() {
            super::check_segment(&pending.slice, &slice)?;
            highest_tid = pending.highest_tid;
            (
                pending.tag,
                Some(pending.picture),
                pending.faulty,
                Some(pending.slice),
            )
        } else {
            (unit.tag, None, false, None)
        };
        let (poc, reset) = self.order.derive(h, &slice)?;
        if slice.first {
            self.pool.configure(&slice.pps.sps);
        }
        if reset && slice.first {
            // H.265 §8.1 and C.5.2.2: a CRA starting a new CVS forces
            // NoOutputOfPriorPicsFlag, independent of the signalled bit.
            // Already bumped pictures are outside the normative DPB.
            if h.is_cra() || slice.no_output_of_prior_pics {
                while self.reorder.len() > self.output_due {
                    if let Some((_, q)) = self.reorder.pop_last() {
                        self.display_slots.release(q.display_id);
                    }
                }
            }
            // decode_some processes at most one picture per VCL step.
            // If this step closed the preceding picture, the RAP flushes
            // its remaining delayed frames on the next step. References
            // and POC state, however, must change before prediction.
            self.retire(&[]);
            self.order = Order::default();
            if buffered && complete {
                self.release_prior = true;
            } else {
                self.bump(0)?;
            }
        }
        if self.order.suppress_rasl && h.is_rasl() {
            return Ok(None);
        }
        let (mut refs, keep) = self.references(&slice, poc)?;
        let faulty = damaged || refs.faulty;
        let cached = preview.filter(|p| prev.is_none() && p.matches(unit, &slice, &refs));
        let allowance = if slice.first {
            self.admit_picture(&slice.pps.sps)?
        } else {
            0
        };
        if cached.is_none() && prev.is_none() {
            // Mark unused references before allocating the new picture
            // (HEVC 8.3.2). All slices share the same RPS, including the
            // references kept for future pictures but absent from L0/L1.
            // As in libde265, a subsequent slice error does not undo
            // this marking. Defer it when verification is requested at
            // the first slice, or when commit still has to reject the RPS.
            if slice.first
                && !self.verify
                && !check_hash
                && !keep.contains(&poc)
                && !self.reorder.contains_key(&poc)
                && slice
                    .pps
                    .sps
                    .ordering
                    .last()
                    .is_some_and(|order| keep.len() < usize::from(order.max_buffering))
            {
                self.retire(&keep);
            }
            refs.spare = std::mem::take(&mut self.spare);
            refs.spare.planes = self.pool.free.pop().unwrap_or_default();
        }
        // Keep the configured pool intact when running a buffered
        // segment inline or when additional WPP/tile workspaces do not fit.
        let extra = super::parallel::workspace_bytes(&self.workers, &slice, unit);
        let inline = buffered && inline_buffered_slice(self.workers.len(), &slice);
        let serial = (inline || extra > allowance).then(|| {
            let mut pool = super::workers::Pool::default();
            pool.kernels = self.workers.kernels;
            pool
        });
        let allowance = allowance.saturating_sub(extra);
        let ahead = next_vcl
            .filter(|_| cached.is_none() && prev.is_none() && !buffered && serial.is_none())
            .and_then(|next| self.plan_next(h, &slice, &keep, next, allowance));
        let workers = serial.as_ref().unwrap_or(&self.workers);
        // Only the C entry point transfers ownership. Keep the borrowed
        // Rust API's eager filtering and suffix verification unchanged.
        let display = self.display_only && matches!(input, Cow::Owned(_));
        let deferred = display && !super::parallel::enabled(workers, &slice);
        let reconstruct = || {
            reconstruct_video(
                unit,
                &slice,
                (!deferred).then_some(filters),
                refs,
                prev,
                workers,
            )
        };
        let result = if let Some(preview) = cached {
            Ok(preview.picture)
        } else if let Some(ahead) = ahead {
            let (current, preview) = ahead.run(&self.workers, reconstruct);
            self.preview = preview;
            current
        } else {
            reconstruct()
        };
        let mut picture = match result {
            Ok(picture) => picture,
            Err(e) => return self.slice_error(e, check_hash),
        };
        let faulty = faulty || picture.reference_faulty;
        for warning in picture.reference_warnings.drain(..) {
            self.warn(warning);
        }
        let incomplete = picture.next.is_some();
        if incomplete {
            self.preview = None;
        }
        // A VCL step closing the preceding picture leaves this slice
        // scheduled for the next VCL step or finish_picture. Until then
        // RemoveReferencesList has not run (decctx.cc, decode_some).
        if self.display_only {
            if slice.first {
                self.display_slots.begin(complete, &keep);
            }
            if !complete {
                self.display_slots.retire(&keep);
            }
        }
        let slice = first_slice.unwrap_or(slice);
        let info = (!incomplete).then(|| PictureInfo {
            poc,
            kind: slice.fields.kind,
            lists: picture
                .map
                .refs
                .at(0)
                .each_ref()
                .map(|list| list.iter().map(|r| r.poc).collect()),
        });
        let finish = (display && !incomplete).then(|| DisplayFinish {
            filters,
            check_hash,
            suffixes: Vec::new(),
            pass: if deferred {
                FilterPass::Deferred {
                    inline: serial.is_some(),
                }
            } else {
                FilterPass::Fused {
                    applied: filters,
                    unit: input.into_owned(),
                }
            },
        });
        let pending = Pending {
            finish,
            highest_tid,
            h,
            tag,
            picture,
            slice,
            keep,
            reset,
            faulty,
        };
        if incomplete || self.verify || buffered {
            self.pending = Some(pending);
        } else {
            self.commit(pending)?;
        }
        Ok(info)
    }

    fn retire(&mut self, keep: &[i32]) {
        self.dpb.retain(|id, slot| {
            if keep.contains(id) {
                return true;
            }
            // Display order and the active reference set are independent.
            if let Some(stored) = slot.take() {
                self.pool.release(stored);
            }
            false
        });
    }

    // A standards-mandated bump makes output irrevocable. The Rust API
    // can deliver it now. For the C adapter keep v1.1.3's presentation
    // schedule: the prefix shares the same bounded reorder storage until
    // normal output, IRAP or drain. A later IRAP may discard only the tail.
    fn require_output(&mut self, remaining: usize) -> Result<()> {
        if self.display_only {
            self.output_due = self.output_due.max(self.reorder.len() - remaining);
            Ok(())
        } else {
            self.bump(remaining)
        }
    }

    // H.265 C.5.2.2: after reference marking, make room for the new
    // picture. The normative DPB is the union of the RPS and not-yet-
    // bumped pictures. Images in ready or the application's FIFO are
    // already output for this purpose. Walk backwards to find the largest
    // suffix that fits: bumping a reference does not free its slot.
    fn make_room(&mut self, keep: &[i32], capacity: usize) -> Result<()> {
        let mut occupied = keep.len();
        if occupied + self.reorder.len() >= capacity {
            for (remaining, poc) in self.reorder.keys().rev().enumerate() {
                if !keep.contains(poc) {
                    occupied += 1;
                    if occupied >= capacity {
                        return self.require_output(remaining);
                    }
                }
            }
        }
        Ok(())
    }

    fn commit(&mut self, pending: Pending) -> Result<()> {
        self.release_prior_pictures()?;
        let Pending {
            finish: _,
            highest_tid,
            h,
            tag,
            mut picture,
            slice,
            mut keep,
            reset,
            faulty,
        } = pending;
        let poc = picture.poc;
        let layers = &slice.pps.sps.ordering;
        let full = layers
            .last()
            .ok_or(Error::InvalidParameter("sublayer ordering"))?;
        let ordering = highest_tid
            .and_then(|tid| layers.get(usize::from(tid)))
            .unwrap_or(full);
        // Check the post-commit set, including placeholder slots, before
        // publishing this reference or exposing its pixels to the caller.
        keep.sort_unstable();
        keep.dedup();
        if keep.contains(&poc) || self.reorder.contains_key(&poc) {
            return Err(Error::InvalidParameter("duplicate POC"));
        }
        // An _N picture is non-reference in its own sublayer. A higher
        // TemporalId may still use it, for example TSA_N in VPSID_A_VIDYO.
        let retain = h.is_reference() || h.temporal_id + 1 < slice.pps.sps.max_sub_layers;
        if retain && keep.len() >= usize::from(ordering.max_buffering) {
            return Err(Error::InvalidParameter("reference buffer full"));
        }
        let display = slice.fields.output && !(faulty && self.suppress_faulty);
        if retain || display {
            for plane in &mut picture.planes {
                plane.extend_right();
                if retain && display {
                    let data = &mut plane.samples.bytes;
                    debug_assert!(data.capacity() - data.len() >= 16);
                    data.resize(data.len() + 16, 0);
                }
            }
        }
        let (stored, planes) = if retain {
            let pic = Arc::new(Stored::new(picture, faulty, &slice, &mut self.spare)?);
            let planes = display.then(|| DisplayPlanes::Shared(SharedPlanes(pic.clone())));
            (Some(pic), planes)
        } else {
            self.spare.cells = picture.map.cells;
            self.spare.motions = picture.map.motions;
            let owned = picture.planes.map(|p| p.samples.bytes);
            if display {
                (None, Some(DisplayPlanes::Owned(owned)))
            } else {
                self.pool.put(owned);
                (None, None)
            }
        };
        self.make_room(&keep, usize::from(ordering.max_buffering))?;
        self.retire(&keep);
        let display_id = if self.display_only {
            self.display_slots.commit(poc, display, &keep)
        } else {
            0
        };
        if self.recover {
            for id in keep {
                self.dpb.entry(id).or_default();
            }
        }
        if let Some(planes) = planes {
            self.reorder.insert(
                poc,
                Queued {
                    latency: 0,
                    display_id,
                    display_bytes: budget::display_bytes(&slice.pps.sps),
                    output: Output {
                        poc,
                        faulty,
                        tag,
                        header: h,
                        crop: slice.pps.sps.crop,
                        frame: Frame::metadata(&slice),
                    },
                    planes,
                },
            );
        }
        if let Some(stored) = stored {
            self.dpb.insert(poc, Some(stored));
        }
        self.order.commit(h, poc, reset);
        // C.5.2.3 and (7-9). Only new output pictures increment the
        // latency of pictures that follow them in presentation order.
        // A zero increase_plus1 disables the test, not all reordering.
        let reorder = usize::from(ordering.max_reorder);
        if display && ordering.max_latency_increase_plus1 != 0 {
            let limit = u64::from(ordering.max_reorder)
                + u64::from(ordering.max_latency_increase_plus1 - 1);
            let mut due = None;
            for (remaining, (_, q)) in self
                .reorder
                .range_mut((std::ops::Bound::Excluded(poc), std::ops::Bound::Unbounded))
                .rev()
                .enumerate()
            {
                q.latency = q.latency.saturating_add(1);
                if u64::from(q.latency) >= limit {
                    // First hit in descending order also bumps every
                    // earlier picture, including the one just inserted.
                    due = Some(remaining);
                    break;
                }
            }
            if let Some(remaining) = due {
                self.require_output(remaining)?;
            }
        }
        // A lower sublayer can require output before the C API would
        // publish it. Protect that prefix against NoOutputOfPriorPicsFlag
        // without advancing the caller's normal presentation schedule.
        let delivery = usize::from(full.max_reorder);
        if reorder < delivery && self.reorder.len() > reorder {
            self.require_output(reorder)?;
        }
        self.bump(delivery)
    }
}
