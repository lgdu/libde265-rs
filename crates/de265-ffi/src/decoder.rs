// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: decoder_context from decctx.cc and de265.cc.
use crate::{
    error::*,
    image::{Allocator, Image},
    Handle, Limits,
};
use de265_core::{
    intra::Filters,
    nal::{NalParser, NalUnit},
    params::Metadata,
    video::{BufferedAdmission, Decoder, DisplayPlanes, DEFAULT_PICTURE_BUDGET},
    Error,
};
use std::{collections::VecDeque, ffi::c_int};

pub(crate) struct Rate {
    active: Option<c_int>,
    limit: c_int,
    percent: c_int,
    built_for: Option<(c_int, c_int)>,
    layer_at: [u8; 101],
    ratio_at: [u8; 7],
}

impl Default for Rate {
    fn default() -> Self {
        let mut rate = Self {
            active: None,
            limit: 6,
            percent: 100,
            built_for: None,
            layer_at: [0; 101],
            ratio_at: [0; 7],
        };
        rate.refresh();
        rate
    }
}

impl Rate {
    pub fn highest(&self) -> c_int {
        self.active.unwrap_or(6)
    }

    pub fn set_limit(&mut self, tid: c_int) {
        self.limit = tid.clamp(0, 6);
        self.refresh();
    }

    pub fn set_ratio(&mut self, percent: c_int) {
        self.percent = percent.clamp(0, 100);
        self.refresh();
    }

    fn refresh(&mut self) {
        // Match v1.1.3 calc_tid_and_framerate_ratio: a new limit alone
        // does not invalidate a table whose 100% entry matches the SPS.
        let key = (self.highest(), self.limit);
        if c_int::from(self.layer_at[100]) == key.0 || self.built_for == Some(key) {
            return;
        }
        // With a lower ceiling, rebuilding for each slice would overwrite
        // exactly the same entries. Preserve the other entries, including
        // old ratio steps, as in compute_framedrop_table.
        self.built_for = Some(key);
        let high = self.highest() as usize;
        let mut tid = high;
        loop {
            let lower = 100 * tid / (high + 1);
            let upper = 100 * (tid + 1) / (high + 1);
            tid = tid.min(self.limit as usize);
            self.layer_at[lower..=upper].fill(tid as u8);
            self.ratio_at[tid] = upper as u8;
            if tid == 0 {
                break;
            }
            tid -= 1;
        }
    }

    pub fn current(&self) -> c_int {
        self.layer_at[self.percent as usize].into()
    }

    pub fn change(&mut self, delta: c_int) -> c_int {
        if let Some(high) = self.active {
            let tid = (self.current() + delta.signum()).clamp(0, high);
            self.set_ratio(self.ratio_at[tid as usize].into());
        }
        self.percent
    }
}

pub(crate) struct Settings {
    pub allocator: Option<Allocator>,
    pub rate: Rate,
    pub flags: [bool; 9],
    pub dump_fd: [c_int; 4],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            allocator: None,
            rate: Rate::default(),
            flags: [false; 9],
            dump_fd: [-1; 4],
        }
    }
}

impl Settings {
    fn filters(&self) -> Filters {
        match (self.flags[7], self.flags[8]) {
            (true, true) => Filters::None,
            (true, false) => Filters::Sao,
            (false, true) => Filters::Deblock,
            (false, false) => Filters::All,
        }
    }

    fn dump(&self, metadata: &Metadata) {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::fd::FromRawFd;
            let fd = match metadata {
                Metadata::Sps(_) => self.dump_fd[0],
                Metadata::Vps(_) => self.dump_fd[1],
                Metadata::Pps(_) => self.dump_fd[2],
                Metadata::Slice(_) => self.dump_fd[3],
                _ => return,
            };
            if fd < 0 {
                return;
            }
            unsafe extern "C" {
                fn dup(fd: c_int) -> c_int;
            }
            // Duplicate the caller's descriptor. Invalid fds fail at dup, and
            // dropping the Rust file never closes the application's descriptor.
            let copy = unsafe { dup(fd) };
            if copy >= 0 {
                let mut file = unsafe { std::fs::File::from_raw_fd(copy) };
                let _ = writeln!(file, "{metadata:#?}");
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub parser: NalParser,
    video: Decoder,
    pub settings: Settings,
    pub output: VecDeque<(usize, Box<Image>)>,
    // get_next_picture dequeues immediately but lends the image to the caller.
    pub held: Option<Box<Image>>,
    pub warnings: VecDeque<c_int>,
    pub deferred_error: Option<c_int>,
    suffix_count: usize,
    skip_suffix: bool,
    // v1.1.3 still allocates a suppressed RASL and attaches its suffix SEIs.
    // This decoder skips that picture, so the C adapter charges those NALs
    // without reconstructing or checking a hash (PicOutputFlag is 0).
    suppressed_rasl: bool,
    delayed_slice: bool,
    warned_serial: bool,
}

impl State {
    pub fn new() -> Self {
        Self {
            parser: NalParser::for_c_api(),
            video: Decoder::recovering_for_display(),
            ..Self::default()
        }
    }

    pub fn set_flag(&mut self, param: c_int, enabled: bool) {
        if matches!(param, 0 | 6..=8) {
            self.settings.flags[param as usize] = enabled;
            if param == 6 {
                self.video.set_suppress_faulty_pictures(enabled);
            } else {
                self.video
                    .update_display_controls(self.settings.filters(), self.settings.flags[0]);
            }
        }
    }

    pub fn set_acceleration(&mut self, code: c_int) {
        use de265_core::Acceleration::*;
        self.video.set_acceleration(match code {
            0 | 10 | 20 | 30 | 70 => Scalar,
            80 => Neon,
            40 | 50 => Sse41,
            60 => Avx2,
            10000 => Auto,
            _ => return,
        });
    }

    pub fn start_workers(&mut self, count: usize) -> c_int {
        self.video
            .set_worker_threads(count)
            .map_or_else(code, |_| OK)
    }

    pub fn video_pending(&self) -> bool {
        self.video.queued_pictures() != 0
    }

    pub fn take_output(&mut self) {
        self.release_held();
        if let Some((id, image)) = self.output.pop_front() {
            self.video.release_display(id);
            self.held = Some(image);
        }
    }

    pub fn release_held(&mut self) {
        if let Some(mut image) = self.held.take() {
            image.recycle(&mut self.video);
        }
    }

    pub fn reset(&mut self) {
        // A C reset is a seek. Keep the parameter-set cache, active temporal
        // layer and queued diagnostics, but never carry over a picture or NAL.
        self.parser.reset();
        self.video.reset_for_seek();
        self.output.clear();
        self.held = None;
        self.deferred_error = None;
        self.suffix_count = 0;
        self.skip_suffix = false;
        self.suppressed_rasl = false;
        self.delayed_slice = false;
    }

    fn warn(&mut self, warning: c_int) {
        if self.warnings.len() < 20 {
            self.warnings.push_back(warning);
        } else if let Some(last) = self.warnings.back_mut() {
            *last = 1001;
        }
    }

    fn collect_warnings(&mut self) {
        use de265_core::video::RecoveryWarning::*;
        while let Some(warning) = self.video.pop_warning() {
            self.warn(match warning {
                Overflow => 1001,
                IncompleteSlice => 1002,
                BadEntryPoint => 1003,
                CtbOutsidePicture => 1004,
                TransformSkipClamped => 1006,
                BadSliceHeader => 1007,
                MissingPps => 1009,
                MissingSps => 1010,
                BadSubstreamEnd => 1017,
                BadSegmentAddress => 1020,
                DependentAtZero => 1021,
                CollocatedMotionOutsideImage => 1026,
                ReferenceBitDepthMismatch => 1028,
                ReferenceSizeMismatch => 1029,
                ReferenceChromaMismatch => 1032,
                NonIncreasingAddress => 1037,
            });
        }
    }

    fn process(&mut self, unit: NalUnit, limits: Limits) -> Result<(), c_int> {
        let h = unit.header().map_err(code)?;
        let settings = &mut self.settings;
        if h.layer_id != 0 {
            return Ok(());
        }
        let skip = i32::from(h.temporal_id) > settings.rate.current();
        if h.is_vcl() {
            self.skip_suffix = skip;
            self.suppressed_rasl = false;
        }
        // x265 can tag a picture's suffix SEI as TID 0 even when its VCL
        // belongs to TID 1. Never check it against a previous retained frame.
        if skip || (self.skip_suffix && h.unit_type == 40) {
            return Ok(());
        }
        // decode_some processes one segment per VCL step. If the first
        // segment closed a previous picture, it stays one segment behind
        // all the way to the end of this picture, including multi-slice EOF.
        let preceding = self.video.has_pending_picture();
        let close = h.is_vcl()
            && self.parser.pending_units() == 0
            && (self.parser.is_end_of_frame() || self.parser.is_end_of_stream());
        let workers = self.video.worker_threads();
        let mut warn_serial = false;
        let mut multilayer = false;
        let mut missing_hash_sps = false;
        let result =
            self.video
                .push_for_display(unit, settings.filters(), settings.flags[0], |m| {
                    settings.dump(m);
                    match m {
                        Metadata::Pps(pps) => multilayer = pps.multilayer_extension,
                        Metadata::Slice(slice) => {
                            let s = &slice.pps.sps;
                            // decctx.cc activates the SPS before dpb.new_image().
                            // Even a rejected picture updates both TID getters.
                            settings.rate.active = Some(i32::from(s.max_sub_layers) - 1);
                            settings.rate.refresh();
                            if slice.first {
                                // v1.1.3 checks at DPB allocation, once per picture.
                                let pixels = u64::from(s.coded_width) * u64::from(s.coded_height);
                                if limits.pixels != 0 && pixels > u64::from(limits.pixels) {
                                    return Err(Error::ImageTooLarge);
                                }
                                self.delayed_slice = preceding;
                                self.suffix_count = 0;
                            }
                            warn_serial = workers > 0 && !slice.pps.wpp && !slice.pps.tiles;
                        }
                        // v1.1.3 uses the SPS activated by a slice to determine
                        // the number of planes in a decoded-picture hash.
                        Metadata::Sei(messages)
                            if settings.rate.active.is_none()
                                && messages.first().is_some_and(|m| m.picture_hash.is_some()) =>
                        {
                            missing_hash_sps = true;
                        }
                        // A seek keeps the active SPS but drops its picture. Like
                        // v1.1.3, charge suffixes that still belong to an access
                        // unit. A suppressed RASL has no pending image here, but
                        // the original decoder keeps that unit and counts them.
                        // v1.1.3 appends one entry per accepted suffix NAL,
                        // including when the configurable limit is disabled.
                        Metadata::Sei(_)
                            if h.unit_type == 40 && (preceding || self.suppressed_rasl) =>
                        {
                            if limits.sei != 0 && self.suffix_count >= limits.sei as usize {
                                return Err(Error::TooManySeiMessages);
                            }
                            self.suffix_count = self.suffix_count.saturating_add(1);
                        }
                        _ => {}
                    }
                    Ok(settings.rate.current() as u8)
                });
        if result.is_ok() && h.is_vcl() && h.is_rasl() && !self.video.has_open_picture() {
            self.suppressed_rasl = true;
        }
        self.collect_warnings();
        if missing_hash_sps {
            self.warn(1025);
            return Err(1025);
        }
        if multilayer {
            self.warn(UNSUPPORTED);
        }
        if warn_serial && !self.warned_serial && result.is_ok() {
            self.warn(1000);
            self.warned_serial = true;
        }
        match result {
            Ok(Some(_)) if close && !self.delayed_slice => {
                self.video.finish_picture().map(|_| ()).map_err(code)
            }
            Ok(_) => Ok(()),
            Err(e) => {
                let status = match e {
                    Error::InvalidParameter("SEI type" | "SEI length")
                        if matches!(h.unit_type, 39 | 40) =>
                    {
                        // read_sei_NAL also enqueues CANNOT_PROCESS_SEI.
                        self.warn(14);
                        return Err(14);
                    }
                    Error::InvalidParameter("unsupported PPS extension") => {
                        self.warn(UNSUPPORTED);
                        return Err(1006);
                    }
                    Error::InvalidParameter("missing PPS") => 1009,
                    Error::InvalidParameter("missing SPS") => {
                        self.warn(1010);
                        return Err(1006);
                    }
                    Error::InvalidParameter("missing initial slice") => 16,
                    Error::Truncated | Error::GolombOverflow | Error::InvalidParameter(_)
                        if h.unit_type == 34 =>
                    {
                        1006
                    }
                    Error::Truncated | Error::InvalidParameter(_) if h.unit_type == 33 => 1005,
                    _ => code(e),
                };
                if status >= 1000 {
                    self.warn(status);
                }
                if crate::verbose() {
                    use std::io::Write;
                    let _ = writeln!(std::io::stderr(), "libde265: {}: {e}", h.name());
                }
                Err(status)
            }
        }
    }

    // A budget stall must precede parser.pop(), the slice observer and
    // reference marking. Replaying a rejected first slice is not idempotent.
    fn admission(&mut self, limits: Limits, budget: Option<u64>) -> BufferedAdmission {
        use BufferedAdmission::Consume;
        let Some(unit) = self.parser.peek(0) else {
            return Consume;
        };
        let Ok(h) = unit.header() else { return Consume };
        if h.layer_id != 0
            || !h.is_vcl()
            || i32::from(h.temporal_id) > self.settings.rate.current()
            || !matches!(unit.rbsp().first(), Some(b) if b & 0x80 != 0)
        {
            return Consume;
        }
        let outstanding = self
            .output
            .iter()
            .map(|(_, i)| i.storage_bytes())
            .sum::<u64>();
        let Some(available) = budget else {
            // v1.1.3 checks for a free slot before consuming the NAL and
            // checks pixels at the first slice. It has no byte quota on
            // the current picture, references or pictures awaiting output.
            self.video
                .set_display_workspace_bytes(DEFAULT_PICTURE_BUDGET.saturating_sub(outstanding));
            return Consume;
        };
        self.video
            .set_picture_budget_bytes(available.saturating_sub(outstanding));
        self.video
            .buffered_admission(unit, available, limits.pixels)
    }

    /// Advance at most one NAL, one picture boundary, or the final drain.
    /// The handle and any installed allocator must be live for the call.
    pub unsafe fn decode(
        &mut self,
        ctx: *mut Handle,
        limits: Limits,
        budget: Option<u64>,
    ) -> (c_int, c_int) {
        self.release_held();
        if let Some(err) = self.deferred_error.take() {
            return (err, 0);
        }
        let empty = self.parser.complete_units() == 0;
        if empty && !self.parser.is_end_of_stream() && !self.parser.is_end_of_frame() {
            return (WAITING, 1);
        }
        if !self.output.is_empty()
            && (!empty || self.video.has_pending_picture())
            && self.video.display_buffer_full()
        {
            return (FULL, 1);
        }
        let step = match self.admission(limits, budget) {
            BufferedAdmission::TakeOutput => return (FULL, 1),
            BufferedAdmission::FinishPrevious => self.video.finish_picture().map_err(code),
            BufferedAdmission::DrainPrior => self.video.drain().map(|()| true).map_err(code),
            BufferedAdmission::Consume => {
                if let Some(unit) = self.parser.pop() {
                    self.process(unit, limits).map(|_| true)
                } else {
                    self.video
                        .finish_picture()
                        .and_then(|finished| {
                            if !finished {
                                self.video.drain()?;
                            }
                            Ok(finished)
                        })
                        .map_err(code)
                }
            }
        };
        self.collect_warnings();
        while let Some((id, output, planes)) = self.video.pop_for_display_with_id() {
            let mut planes = Some(planes);
            // Reserve before acquiring the caller's output buffer.
            if self.output.try_reserve(1).is_err() {
                self.video.release_display(id);
                return (NO_MEMORY, 0);
            }
            // SAFETY: the context is borrowed exclusively for this step and
            // callbacks are pinned to the lifetime of the resulting image.
            let image = unsafe { Image::new(ctx, self.settings.allocator, output, &mut planes) };
            // Callback-backed images have their own storage. Reclaim their
            // sources immediately, including on allocation or layout errors.
            match planes {
                Some(DisplayPlanes::Owned(owned)) => self.video.recycle_planes(owned),
                Some(DisplayPlanes::Shared(shared)) => self.video.recycle_shared(shared),
                None => {}
            }
            match image {
                Ok(image) => self.output.push_back((id, image)),
                Err(err) => {
                    self.video.release_display(id);
                    return (err, 0);
                }
            }
        }
        match step {
            Err(err) => (err, 0),
            Ok(true) => (OK, 1),
            Ok(false) => (OK, self.output.len() as c_int),
        }
    }
}

#[test]
fn acceleration_ceiling_survives_worker_replacement_and_reset() {
    use de265_core::Acceleration::*;
    let mut s = State::new();
    let mut other = State::new();
    let auto = other.video.acceleration();
    s.set_acceleration(0);
    assert_eq!(s.start_workers(2), OK);
    s.reset();
    assert_eq!(s.video.acceleration(), Scalar);
    assert_eq!(other.video.acceleration(), auto);
    other.set_acceleration(40);
    assert_ne!(other.video.acceleration(), Avx2);
    for (code, ceiling) in [
        (30, Scalar),
        (40, Sse41),
        (50, Sse41),
        (60, Avx2),
        (70, Scalar),
        (80, Neon),
        (10000, Auto),
    ] {
        s.set_acceleration(code);
        let mut d = Decoder::default();
        d.set_acceleration(ceiling);
        assert_eq!(s.video.acceleration(), d.acceleration());
    }
}
