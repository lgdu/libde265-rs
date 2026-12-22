// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 decctx.cc parameter-set handling.
//! Base-layer parameter sets and slice headers. Compressed slice data is not decoded.

mod picture;
mod profile;
mod rps;
mod scaling;
mod sei;
mod slice;
mod sps;
mod tiles;
mod vui;

use crate::{bitstream::BitReader, nal::NalUnit, Error, Result};
pub use picture::{Deblocking, PpsPrefix, PpsRange};
pub use profile::{Ordering, Profile, ProfileTierLevel, VpsPrefix};
pub use rps::{LongTermRef, References, ShortTermRef, ShortTermSet};
pub use scaling::ScalingLists;
pub use sei::{HashKind, PictureHash, SeiMessage};
pub use slice::{EntryPoint, Inter, SliceFields, SlicePrefix, SliceType, Weight, Weights};
pub use sps::{Chroma, Pcm, SpsPrefix, SpsRange};
use std::sync::Arc;
pub use tiles::TileGrid;
pub use vui::{Hrd, Restrictions, Timing, Vui};

fn bounded_ue(bits: &mut BitReader<'_>, max: u32, name: &'static str) -> Result<u32> {
    let v = bits.get_uvlc()?;
    if v > max {
        return Err(Error::InvalidParameter(name));
    }
    Ok(v)
}

fn bounded_se(b: &mut BitReader<'_>, min: i32, max: i32, field: &'static str) -> Result<i32> {
    let value = b.get_svlc()?;
    if !(min..=max).contains(&value) {
        return Err(Error::InvalidParameter(field));
    }
    Ok(value)
}

#[derive(Default)]
struct Extensions {
    range: bool,
    multilayer: bool,
    other: u8,
}

impl Extensions {
    fn read(b: &mut BitReader<'_>) -> Result<Self> {
        if !b.flag()? {
            return Ok(Self::default());
        }
        Ok(Self {
            range: b.flag()?,
            multilayer: b.flag()?,
            other: b.get_bits(6)? as u8,
        })
    }
}

/// Non-fatal syntax diagnostics survive a later error in the same PPS.
#[derive(Default)]
pub(crate) struct PpsDiagnostics {
    pub transform_skip_clamped: bool,
}

#[derive(Debug)]
pub enum Metadata {
    Vps(Arc<VpsPrefix>),
    Sps(Arc<SpsPrefix>),
    Pps(Arc<PpsPrefix>),
    Slice(SlicePrefix),
    Sei(Vec<SeiMessage>),
    Other,
}

/// An SPS update invalidates associated PPS slots, but existing slices
/// continue to own their immutable PPS and SPS snapshots.
#[derive(Clone, Debug)]
pub struct ParameterSets {
    previous: Option<slice::Previous>,
    vps: [Option<Arc<VpsPrefix>>; 16],
    sps: [Option<Arc<SpsPrefix>>; 16],
    pps: [Option<Arc<PpsPrefix>>; 64],
}

impl Default for ParameterSets {
    fn default() -> Self {
        Self {
            previous: None,
            vps: Default::default(),
            sps: Default::default(),
            pps: std::array::from_fn(|_| None),
        }
    }
}

impl ParameterSets {
    /// The next dependent segment cannot inherit slice syntax across a seek.
    pub(crate) fn forget_picture(&mut self) {
        self.previous = None;
    }

    pub fn vps(&self, id: u8) -> Option<&VpsPrefix> {
        self.vps.get(id as usize)?.as_deref()
    }
    pub fn sps(&self, id: u8) -> Option<&SpsPrefix> {
        self.sps.get(id as usize)?.as_deref()
    }
    pub fn pps(&self, id: u8) -> Option<&PpsPrefix> {
        self.pps.get(id as usize)?.as_deref()
    }

    pub fn inspect(&mut self, unit: &NalUnit) -> Result<Metadata> {
        self.inspect_with_diagnostics(unit, &mut PpsDiagnostics::default(), false)
    }

    pub(crate) fn inspect_with_diagnostics(
        &mut self,
        unit: &NalUnit,
        diagnostics: &mut PpsDiagnostics,
        display_only: bool,
    ) -> Result<Metadata> {
        let header = unit.header()?;
        if header.layer_id != 0 {
            return Ok(Metadata::Other);
        }
        let mut bits = BitReader::new(unit.rbsp());
        match header.unit_type {
            32 => {
                let vps = Arc::new(VpsPrefix::read(&mut bits)?);
                self.vps[vps.id as usize] = Some(Arc::clone(&vps));
                Ok(Metadata::Vps(vps))
            }
            33 => {
                let sps = Arc::new(SpsPrefix::read(&mut bits)?);
                self.sps[sps.id as usize] = Some(Arc::clone(&sps));
                for slot in &mut self.pps {
                    if slot.as_ref().is_some_and(|p| p.sps.id == sps.id) {
                        *slot = None;
                    }
                }
                Ok(Metadata::Sps(sps))
            }
            34 => {
                let pps = Arc::new(PpsPrefix::read(&mut bits, self, diagnostics)?);
                self.pps[pps.id as usize] = Some(Arc::clone(&pps));
                Ok(Metadata::Pps(pps))
            }
            0..=9 | 16..=21 => Ok(Metadata::Slice(SlicePrefix::read(
                &mut bits, header, unit, self,
            )?)),
            39 | 40 => {
                let components = if header.unit_type == 40 {
                    self.previous.as_ref().map(|prev| {
                        if prev.pps.sps.chroma == Chroma::Mono {
                            1
                        } else {
                            3
                        }
                    })
                } else {
                    None
                };
                Ok(Metadata::Sei(sei::read_messages(
                    unit.rbsp(),
                    components,
                    display_only,
                )?))
            }
            35..=37 => {
                self.forget_picture();
                Ok(Metadata::Other)
            }
            _ => Ok(Metadata::Other),
        }
    }
}
