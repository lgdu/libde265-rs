// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Single-picture subset of the decctx.cc input and output loop.

use super::{reconstruct, Filters, Frame, Picture};
use crate::{
    nal::NalUnit,
    params::{Metadata, ParameterSets, SlicePrefix, SliceType},
    Error, Result,
};

/// Intra decoder. Each push consumes one complete NAL and returns at
/// most one visible frame. Start a new decoder for each independent stream.
pub struct IntraDecoder {
    sets: ParameterSets,
    workers: super::workers::Pool,
    filters: Filters,
    skip_inter: bool,
    skipping: bool,
    verify: bool,
    pending: Option<(Picture, SlicePrefix)>,
}

impl IntraDecoder {
    pub fn new(filters: Filters) -> Self {
        Self {
            sets: ParameterSets::default(),
            workers: super::workers::Pool::default(),
            filters,
            skip_inter: false,
            skipping: false,
            verify: false,
            pending: None,
        }
    }

    /// Require a decoded_picture_hash suffix SEI for each decoded I picture.
    /// Hold the full coded picture until the hash matches.
    pub fn verified() -> Self {
        Self {
            verify: true,
            ..Self::new(Filters::All)
        }
    }

    /// Limit CPU instructions for subsequent reconstruction. Unsupported
    /// levels fall back to the best supported lower level.
    pub fn set_acceleration(&mut self, ceiling: crate::Acceleration) {
        self.workers.kernels = de265_simd::Kernels::new(ceiling);
    }

    /// Active CPU level. Individual kernels may fall back to scalar.
    pub fn acceleration(&self) -> crate::Acceleration {
        self.workers.kernels.level()
    }

    /// Set the worker count (0 for serial decoding, up to 32 workers).
    pub fn set_worker_threads(&mut self, count: usize) -> Result<()> {
        self.workers.set(count)
    }

    /// Ignore inter pictures and extract I pictures in bitstream order.
    pub fn skip_inter(mut self) -> Self {
        self.skip_inter = true;
        self
    }

    pub fn push(&mut self, unit: &NalUnit) -> Result<Option<Frame>> {
        let header = unit.header()?;
        if header.layer_id != 0 {
            return Ok(None);
        }
        let partial = self.pending.as_ref().is_some_and(|(p, _)| p.next.is_some());
        if partial && !header.is_vcl() {
            return Err(Error::Truncated);
        }
        if !partial && self.pending.is_some() && matches!(header.unit_type, 0..=37 | 39) {
            self.pending = None;
            return Err(Error::MissingPictureHash);
        }
        match self.sets.inspect(unit)? {
            Metadata::Slice(slice) => {
                let prev = if let Some((picture, previous)) = self.pending.take() {
                    super::check_segment(&previous, &slice)?;
                    Some(picture)
                } else {
                    None
                };
                if slice.first {
                    self.skipping = false;
                }
                if self.skip_inter && (self.skipping || slice.fields.kind != SliceType::I) {
                    self.skipping = true;
                    return Ok(None);
                }
                let picture = reconstruct(unit, &slice, self.filters, prev, &self.workers)?;
                if self.verify || picture.next.is_some() {
                    self.pending = Some((picture, slice));
                } else {
                    return picture.visible(&slice).map(Some);
                }
            }
            Metadata::Sei(messages) if header.unit_type == 40 && self.pending.is_some() => {
                if let Some(hash) = messages.into_iter().find_map(|m| m.picture_hash) {
                    let (picture, slice) = self.pending.take().ok_or(Error::MissingPictureHash)?;
                    picture.verify(&hash)?;
                    return picture.visible(&slice).map(Some);
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// Call after the NAL parser is flushed and drained.
    pub fn finish(self) -> Result<()> {
        if let Some((picture, _)) = self.pending {
            Err(if picture.next.is_some() {
                Error::Truncated
            } else {
                Error::MissingPictureHash
            })
        } else {
            Ok(())
        }
    }
}
