// SPDX-License-Identifier: LGPL-3.0-or-later
//! Admission accounting for the large buffers owned by one video decoder.
//! This is a logical budget. Heap overhead, worker stacks, application-owned
//! pictures and other process memory still require an OS limit.
use super::{Decoder, Motion, Queued};
use crate::{
    nal::NalUnit,
    params::{Metadata, SlicePrefix, SpsPrefix},
    recon::{compensation::Scratch, filter::Region, Cell, Sao},
    Error, Result,
};

/// Default Rust picture storage limit and C workspace target (1 GiB).
pub const DEFAULT_PICTURE_BUDGET: u64 = 1 << 30;

#[derive(Clone, Copy)]
pub(super) enum PictureBudget {
    Limit(u64),
    Workspace(u64),
}

impl Default for PictureBudget {
    fn default() -> Self {
        Self::Limit(DEFAULT_PICTURE_BUDGET)
    }
}

/// Next step for the buffered C adapter. Only Consume removes the input NAL.
#[doc(hidden)]
#[derive(Debug, PartialEq, Eq)]
pub enum BufferedAdmission {
    Consume,
    TakeOutput,
    FinishPrevious,
    DrainPrior,
}

fn capacity<T>(v: &Vec<T>) -> u64 {
    v.capacity() as u64 * size_of::<T>() as u64
}

// Geometry has already passed supported_picture_size. Count the coded
// dimensions, even when the conformance window shows only a small crop.
fn planes(s: &SpsPrefix) -> u64 {
    let (w, h) = (u64::from(s.coded_width), u64::from(s.coded_height));
    let (sx, sy) = s.chroma.subsampling(1);
    let c = if s.has_chroma() {
        super::plane_stride(w as usize / sx) as u64
            * (h / sy as u64)
            * u64::from(s.chroma_depth.div_ceil(8))
    } else {
        0
    };
    super::plane_stride(w as usize) as u64 * h * u64::from(s.luma_depth.div_ceil(8)) + 2 * c + 48
}

// A queued frame can keep a reference alive and also require a packed copy.
// Charge both, including when the fast path is able to share the pixels.
pub(super) fn display_bytes(s: &SpsPrefix) -> u64 {
    planes(s) * 2 + size_of::<Queued>() as u64
}

pub(in crate::recon) fn working_bytes(s: &SpsPrefix) -> Result<u64> {
    if !super::super::supported_picture_size(s.coded_width as usize, s.coded_height as usize) {
        return Err(Error::Unsupported("unaddressable picture geometry"));
    }
    let area = u64::from(s.coded_width) * u64::from(s.coded_height);
    let (cols, rows) = s.ctb_dimensions();
    let grid = u64::from(cols) * u64::from(rows);
    let maps = area / 16 * (size_of::<Cell>() + size_of::<Motion>()) as u64;
    let (sx, sy) = s.chroma.subsampling(1);
    let chroma = if s.has_chroma() {
        2 * area / (sx * sy) as u64
    } else {
        0
    };
    let ready = (area + chroma) / 16 * size_of::<bool>() as u64;
    let regions = grid * (size_of::<Region>() + size_of::<[Sao; 3]>()) as u64;
    // One reconstruction, space for retention, packing and block maps.
    Ok(planes(s) + display_bytes(s) + maps + regions + ready + Scratch::BYTES)
}

impl Decoder {
    /// Set the storage budget checked before starting each picture. Zero
    /// refuses new pictures. Both reset operations preserve this setting.
    /// Already accepted pictures can still be drained. This is not an RSS cap.
    pub fn set_picture_budget_bytes(&mut self, bytes: u64) {
        self.picture_budget = PictureBudget::Limit(bytes);
    }

    /// See [Self::set_picture_budget_bytes].
    pub fn picture_budget_bytes(&self) -> u64 {
        match self.picture_budget {
            PictureBudget::Limit(bytes) | PictureBudget::Workspace(bytes) => bytes,
        }
    }

    /// The C adapter admits required pictures by pixel limit and DPB slots.
    /// Use the remaining target only for reusable buffers and parallel work.
    #[doc(hidden)]
    pub fn set_display_workspace_bytes(&mut self, bytes: u64) {
        self.picture_budget = PictureBudget::Workspace(bytes);
    }

    // The ready queue is maintained incrementally. Only the bounded DPB,
    // reorder buffer and free plane pool are walked on the first slice.
    fn retained_bytes(&self) -> u64 {
        let retained = self
            .dpb
            .values()
            .flatten()
            .map(|pic| {
                pic.planes
                    .iter()
                    .map(|p| capacity(&p.samples.bytes))
                    .sum::<u64>()
                    + capacity(&pic.motion)
                    + capacity(&pic.tables)
            })
            .sum::<u64>();
        let delayed = self.reorder.values().map(|q| q.display_bytes).sum::<u64>();
        self.ready_bytes + retained + delayed
    }

    fn cached_bytes(&mut self) -> u64 {
        let rows = self
            .workers
            .workspaces
            .get_mut()
            .unwrap_or_else(|e| e.into_inner());
        rows.storage_bytes()
            + self.pool.free.iter().flatten().map(capacity).sum::<u64>()
            + capacity(&self.spare_output)
            + capacity(&self.spare.cells)
            + capacity(&self.spare.motions)
    }

    /// Check the next buffered first slice without committing the header.
    /// The configured limit already excludes client surfaces. after_release
    /// is the budget if the client returns all of them.
    #[doc(hidden)]
    pub fn buffered_admission(
        &self,
        unit: &NalUnit,
        after_release: u64,
        max_pixels: u32,
    ) -> BufferedAdmission {
        use BufferedAdmission::*;
        let Ok(h) = unit.header() else { return Consume };
        if h.layer_id != 0 || !matches!(h.unit_type, 0..=9 | 16..=21) {
            return Consume;
        }
        let Some((s, discard)) = SlicePrefix::first_picture(unit, h, &self.sets) else {
            return Consume;
        };
        if (max_pixels != 0
            && u64::from(s.coded_width) * u64::from(s.coded_height) > u64::from(max_pixels))
            || (self.pending.is_none() && h.is_rasl() && self.order.suppress_rasl)
        {
            return Consume;
        }
        let Ok(work) = working_bytes(s) else {
            return Consume;
        };
        // Do not mask an oversized picture as a retryable stall.
        if work > after_release {
            return Consume;
        }
        let limit = self.picture_budget_bytes();
        let reset = h.is_idr()
            || h.is_bla()
            || (h.is_cra()
                && (self.order.after_eos || (self.order.prev.is_none() && self.pending.is_none())));
        // Do not pre-drain pictures a post-EOS CRA must discard.
        let discard = discard || h.is_cra();
        let retained = if reset {
            // An IRAP retires the DPB before allocating. A previous deferred
            // bump precedes the new header's no_output_of_prior_pics flag.
            let retain = if discard && !self.release_prior {
                self.output_due
            } else {
                self.reorder.len()
            };
            self.ready_bytes
                + self
                    .reorder
                    .values()
                    .take(retain)
                    .map(|q| q.display_bytes)
                    .sum::<u64>()
        } else {
            self.retained_bytes()
        };
        // A pending picture can still add a reference and delayed output.
        // Near the limit, commit that boundary separately and check again.
        let pending = self
            .pending
            .as_ref()
            .and_then(|p| working_bytes(&p.slice.pps.sps).ok())
            .unwrap_or(0);
        if work + retained + pending <= limit {
            return Consume;
        }
        if self.pending.is_some() {
            return if work > limit {
                TakeOutput
            } else {
                FinishPrevious
            };
        }
        if work + retained <= after_release {
            return TakeOutput;
        }
        // Even after draining the client, a RAP may need to publish the
        // previous GOP's tail first. Never force display of ordinary B frames
        // or act on a malformed RAP before checking its full slice header.
        if !self.reorder.is_empty()
            && (self.release_prior || (reset && !discard))
            && matches!(self.sets.clone().inspect(unit), Ok(Metadata::Slice(_)))
        {
            return DrainPrior;
        }
        Consume
    }

    // Returns the allowance for an optional second picture. The current
    // picture has priority. Free idle caches before refusing new work.
    pub(super) fn admit_picture(&mut self, s: &SpsPrefix) -> Result<u64> {
        let required = self.retained_bytes() + working_bytes(s)?;
        let limit = self.picture_budget_bytes();
        let cached = self.cached_bytes();
        if required + cached <= limit {
            return Ok(limit - required - cached);
        }
        self.pool.free.clear();
        self.spare = Default::default();
        self.spare_output = Vec::new();
        self.workers.workspaces = Default::default();
        // Drop spare buffers before exceeding the target. The reference
        // pictures are required for correct prediction and cannot be freed
        // by asking the C caller to retrieve more output.
        match self.picture_budget {
            PictureBudget::Workspace(_) => Ok(limit.saturating_sub(required)),
            PictureBudget::Limit(_) => limit
                .checked_sub(required)
                .ok_or(Error::PictureBudgetExceeded),
        }
    }

    pub(super) fn take_ready(&mut self) -> Option<Queued> {
        let next = self.ready.pop_front()?;
        self.ready_bytes -= next.display_bytes;
        Some(next)
    }
}
