// SPDX-License-Identifier: LGPL-3.0-or-later
//! Two-picture reconstruction. Never modify the live parameter sets or
//! the decoded picture buffer on the lookahead thread.
use super::{
    reconstruct_video, Decoder, Filters, Metadata, NalHeader, NalUnit, Picture, ReferenceLists,
    Result, SlicePrefix,
};
use crate::{params::PpsPrefix, recon::workers::Pool};
use std::{sync::Arc, thread};

pub(super) struct Plan<'a> {
    unit: &'a NalUnit,
    slice: SlicePrefix,
    refs: ReferenceLists,
}

pub(super) struct Preview {
    unit: NalUnit,
    pps: Arc<PpsPrefix>,
    pub picture: Picture,
}

impl Preview {
    pub fn matches(&self, unit: &NalUnit, slice: &SlicePrefix, refs: &ReferenceLists) -> bool {
        // No new reference can have entered the DPB between the hint and
        // this VCL. Validate the actual syntax and active lists anyway.
        self.picture.poc == refs.poc
            && Arc::ptr_eq(&self.pps, &slice.pps)
            && self.picture.map.refs.active == refs.ids
            && self.unit == *unit
    }
}

impl Decoder {
    pub(super) fn plan_next<'a>(
        &self,
        h: NalHeader,
        slice: &SlicePrefix,
        keep: &[i32],
        unit: &'a NalUnit,
        allowance: u64,
    ) -> Option<Plan<'a>> {
        // The first picture must change neither prevTid0Pic nor the set
        // of available references except by removing unused pictures.
        // Lower sublayers' _N pictures can be used by higher layers.
        if !h.is_sublayer_non_reference()
            || h.temporal_id + 1 < slice.pps.sps.max_sub_layers
            || !slice.first
        {
            return None;
        }
        let header = unit.header().ok()?;
        if header.layer_id != 0
            || !matches!(header.unit_type, 0..=5)
            || unit.rbsp().first()? & 0x80 == 0
        {
            return None;
        }
        let Metadata::Slice(slice) = self.sets.clone().inspect(unit).ok()? else {
            return None;
        };
        // The preview also retains its own copy of the hinted NAL.
        if super::budget::working_bytes(&slice.pps.sps).ok()?
            + unit.storage_bytes() as u64
            + crate::recon::parallel::workspace_bytes(&self.workers, &slice, unit)
            > allowance
        {
            return None;
        }
        // A long-term LSB lookup can resolve differently after eviction.
        if !slice.fields.refs.long.is_empty() {
            return None;
        }
        let (poc, _) = self.order.derive(header, &slice).ok()?;
        let (refs, _) = self.references(&slice, poc).ok()?;
        if refs.ids.iter().flatten().any(|r| !keep.contains(&r.poc)) {
            return None;
        }
        Some(Plan { unit, slice, refs })
    }
}

impl Plan<'_> {
    fn decode(self, pool: &Pool) -> Result<Picture> {
        reconstruct_video(
            self.unit,
            &self.slice,
            Some(Filters::All),
            self.refs,
            None,
            pool,
        )
    }

    pub fn run(
        self,
        pool: &Pool,
        current: impl FnOnce() -> Result<Picture>,
    ) -> (Result<Picture>, Option<Box<Preview>>) {
        let unit = self.unit;
        let pps = Arc::clone(&self.slice.pps);
        thread::scope(|scope| {
            // Either coordinator may submit row work, never from within
            // a pool job. FIFO submission preserves both dependency chains.
            let next = thread::Builder::new()
                .name("de265-lookahead".into())
                .spawn_scoped(scope, move || self.decode(pool));
            let result = current();
            // A failed prediction is retried at its ordinary input step.
            // Do not expose speculative errors before suffix verification.
            let picture = next.ok().and_then(|t| t.join().ok()).and_then(Result::ok);
            let preview = picture.map(|picture| {
                Box::new(Preview {
                    unit: unit.clone(),
                    pps,
                    picture,
                })
            });
            (result, preview)
        })
    }
}
