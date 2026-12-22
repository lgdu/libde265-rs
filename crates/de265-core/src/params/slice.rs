// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors: struktur AG, Dirk Farin and Min Chen <chenm003@163.com>.
// 2026-12-15: Rust port of libde265 v1.1.3 slice.cc and decctx.cc slice headers.

use super::{
    bounded_se, bounded_ue, picture::chroma_offsets, Deblocking, ParameterSets, PpsPrefix,
    References, SpsPrefix,
};
use crate::{
    bitstream::BitReader,
    nal::{NalHeader, NalUnit},
    util::ceil_log2,
    Error, Result,
};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceType {
    B,
    P,
    I,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Weight {
    pub weight: i32,
    pub offset: i32,
}

#[derive(Debug)]
pub struct Weights {
    /// Y, Cb and Cr in each array, for L0 and L1 respectively.
    pub lists: [Vec<[Weight; 3]>; 2],
    pub log2_denom: [u8; 3],
}

impl Weights {
    fn read(b: &mut BitReader<'_>, sps: &SpsPrefix, active: [u8; 2]) -> Result<Self> {
        let luma = bounded_ue(b, 7, "luma_log2_weight_denom")? as i32;
        let chroma = if sps.has_chroma() {
            luma + bounded_se(b, -luma, 7 - luma, "delta_chroma_log2_weight_denom")?
        } else {
            0
        };
        let log2_denom = [luma as u8, chroma as u8, chroma as u8];
        let mut lists = [Vec::new(), Vec::new()];
        let mut count = 0;
        for (list, n) in lists.iter_mut().zip(active) {
            let mut flags = vec![[false; 3]; usize::from(n)];
            for f in &mut flags {
                f[0] = b.flag()?;
            }
            if sps.has_chroma() {
                for f in &mut flags {
                    f[1..].fill(b.flag()?);
                }
            }
            for f in flags {
                let mut row = log2_denom.map(|d| Weight {
                    weight: 1 << d,
                    offset: 0,
                });
                for (i, w) in row.iter_mut().enumerate() {
                    if !f[i] {
                        continue;
                    }
                    count += 1;
                    if count > 24 {
                        return Err(Error::InvalidParameter("weight flags"));
                    }
                    let depth = if i == 0 {
                        sps.luma_depth
                    } else {
                        sps.chroma_depth
                    };
                    let half = if sps.range.high_precision_offsets {
                        1 << (depth - 1)
                    } else {
                        128
                    };
                    w.weight += bounded_se(b, -128, 127, "delta_weight")?;
                    w.offset = if i == 0 {
                        bounded_se(b, -half, half - 1, "luma_offset")?
                    } else {
                        let delta = bounded_se(b, -4 * half, 4 * half - 1, "delta_chroma_offset")?;
                        (half + delta - ((half * w.weight) >> chroma)).clamp(-half, half - 1)
                    };
                }
                list.push(row);
            }
        }
        Ok(Self { lists, log2_denom })
    }
}

#[derive(Debug)]
pub struct Inter {
    pub active: [u8; 2],
    pub modified_lists: [Vec<u8>; 2],
    pub mvd_l1_zero: bool,
    pub cabac_init: bool,
    /// List number and reference index for the collocated picture.
    pub collocated: Option<(u8, u8)>,
    pub weights: Option<Weights>,
    pub max_merge_candidates: u8,
}

impl Inter {
    fn read(
        b: &mut BitReader<'_>,
        pps: &PpsPrefix,
        is_b: bool,
        temporal_mvp: bool,
        used: u32,
    ) -> Result<Self> {
        if used == 0 {
            return Err(Error::InvalidParameter("NumPocTotalCurr"));
        }
        let mut active = pps.default_active;
        if !is_b {
            active[1] = 0;
        }
        if b.flag()? {
            for n in &mut active[..if is_b { 2 } else { 1 }] {
                *n = 1 + bounded_ue(b, 15, "num_ref_idx_active_minus1")? as u8;
            }
        }
        let mut modified_lists = [Vec::new(), Vec::new()];
        if pps.list_modification && used > 1 {
            for (list, n) in modified_lists.iter_mut().zip(active) {
                if n != 0 && b.flag()? {
                    for _ in 0..n {
                        let index = b.get_bits(ceil_log2(used))?;
                        if index >= used {
                            return Err(Error::InvalidParameter("list_entry"));
                        }
                        list.push(index as u8);
                    }
                }
            }
        }
        let mvd_l1_zero = is_b && b.flag()?;
        let cabac_init = pps.cabac_init_present && b.flag()?;
        let collocated = if temporal_mvp {
            let list = usize::from(is_b && !b.flag()?);
            let n = active[list];
            let idx = if n > 1 {
                bounded_ue(b, u32::from(n - 1), "collocated_ref_idx")? as u8
            } else {
                0
            };
            Some((list as u8, idx))
        } else {
            None
        };
        let weighted = if is_b {
            pps.weighted_bipred
        } else {
            pps.weighted_pred
        };
        let weights = if weighted {
            Some(Weights::read(b, &pps.sps, active)?)
        } else {
            None
        };
        let max_merge_candidates = 5 - bounded_ue(b, 4, "five_minus_max_num_merge_cand")? as u8;
        Ok(Self {
            active,
            modified_lists,
            mvd_l1_zero,
            cabac_init,
            collocated,
            weights,
            max_merge_candidates,
        })
    }
}

/// Shared by an independent segment and any following dependent segments.
#[derive(Debug)]
pub struct SliceFields {
    pub kind: SliceType,
    pub output: bool,
    pub colour_plane: u8,
    pub poc_lsb: u32,
    pub refs: References,
    pub temporal_mvp: bool,
    pub sao: [bool; 2],
    pub inter: Option<Inter>,
    pub qp_delta: i32,
    pub qp: i32,
    pub init_type: u8,
    pub chroma_offsets: [i8; 2],
    pub cu_chroma_offset_enabled: bool,
    pub deblocking: Deblocking,
    pub filter_across_slices: bool,
}

impl SliceFields {
    fn read(b: &mut BitReader<'_>, header: NalHeader, pps: &PpsPrefix) -> Result<Self> {
        let sps = &pps.sps;
        b.skip_bits(pps.extra_header_bits.into())?;
        let kind = match b.get_uvlc()? {
            0 => SliceType::B,
            1 => SliceType::P,
            2 => SliceType::I,
            _ => return Err(Error::InvalidParameter("slice_type")),
        };
        let output = !pps.output_flag_present || b.flag()?;
        let colour_plane = if sps.separate_colour_plane {
            b.get_bits(2)? as u8
        } else {
            0
        };
        if colour_plane > 2 {
            return Err(Error::InvalidParameter("colour_plane_id"));
        }
        let (poc_lsb, refs, temporal_mvp) = if header.is_idr() {
            (0, References::default(), false)
        } else {
            (
                b.get_bits(sps.log2_max_poc_lsb)?,
                References::read(b, sps)?,
                sps.temporal_mvp && b.flag()?,
            )
        };
        let sao = [
            sps.sao && b.flag()?,
            sps.sao && sps.has_chroma() && b.flag()?,
        ];
        let inter = if kind == SliceType::I {
            None
        } else {
            Some(Inter::read(
                b,
                pps,
                kind == SliceType::B,
                temporal_mvp,
                refs.used_count(),
            )?)
        };
        let swap = u8::from(inter.as_ref().is_some_and(|i| i.cabac_init));
        let init_type = match kind {
            SliceType::I => 0,
            SliceType::P => 1 + swap,
            SliceType::B => 2 - swap,
        };
        let qp_offset = 6 * i32::from(sps.luma_depth - 8);
        let qp_delta = bounded_se(
            b,
            -qp_offset - pps.init_qp,
            51 - pps.init_qp,
            "slice_qp_delta",
        )?;
        let qp = pps.init_qp + qp_delta;
        let chroma_offsets = if pps.slice_chroma_offsets {
            chroma_offsets(b)?
        } else {
            [0; 2]
        };
        for (pic, slice) in pps.chroma_offsets.into_iter().zip(chroma_offsets) {
            if !(-12..=12).contains(&(pic + slice)) {
                return Err(Error::InvalidParameter("chroma QP offset sum"));
            }
        }
        let cu_chroma_offset_enabled = !pps.range.chroma_qp_list.is_empty() && b.flag()?;
        let deblocking = if pps.deblocking_override && b.flag()? {
            Deblocking::read(b)?
        } else {
            pps.deblocking
        };
        let filter_across_slices =
            if pps.filter_across_slices && (sao[0] || sao[1] || !deblocking.disabled) {
                b.flag()?
            } else {
                pps.filter_across_slices
            };
        Ok(Self {
            kind,
            output,
            colour_plane,
            poc_lsb,
            refs,
            temporal_mvp,
            sao,
            inter,
            qp_delta,
            qp,
            init_type,
            chroma_offsets,
            cu_chroma_offset_enabled,
            deblocking,
            filter_across_slices,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPoint {
    /// Cumulative bytes from the start of slice data, with escape bytes.
    pub escaped: u32,
    /// Cumulative bytes from the start of slice data in the RBSP.
    pub rbsp: usize,
}

#[derive(Debug, Clone)]
pub struct SlicePrefix {
    pub pps: Arc<PpsPrefix>,
    pub first: bool,
    pub no_output_of_prior_pics: bool,
    pub address: u32,
    pub dependent: bool,
    /// Only explicitly signalled values. Use fields for inherited values.
    pub slice_type: Option<SliceType>,
    pub poc_lsb: Option<u32>,
    pub fields: Arc<SliceFields>,
    /// From the first RBSP byte, excluding the NAL header, including alignment.
    pub header_bytes: usize,
    pub entries: Vec<EntryPoint>,
}

#[derive(Clone, Debug)]
pub(super) struct Previous {
    pub(super) pps: Arc<PpsPrefix>,
    fields: Arc<SliceFields>,
    tile_address: u32,
    header: NalHeader,
}

impl SlicePrefix {
    // Shared with the read-only admission check. No segment state is
    // installed until the normal slice parser consumes the unit.
    fn picture_id(b: &mut BitReader<'_>, header: NalHeader) -> Result<(bool, usize)> {
        let discard = header.is_irap() && b.flag()?;
        let id = bounded_ue(b, 63, "slice_pic_parameter_set_id")?;
        Ok((discard, id as usize))
    }

    pub(crate) fn first_picture<'a>(
        unit: &NalUnit,
        header: NalHeader,
        sets: &'a ParameterSets,
    ) -> Option<(&'a SpsPrefix, bool)> {
        let mut b = BitReader::new(unit.rbsp());
        if !b.flag().ok()? {
            return None;
        }
        let (discard, id) = Self::picture_id(&mut b, header).ok()?;
        Some((&sets.pps[id].as_ref()?.sps, discard))
    }

    pub(super) fn read(
        b: &mut BitReader<'_>,
        header: NalHeader,
        unit: &NalUnit,
        sets: &mut ParameterSets,
    ) -> Result<Self> {
        let first = b.flag()?;
        if first {
            sets.previous = None;
        }
        let (no_output_of_prior_pics, id) = Self::picture_id(b, header)?;
        let pps = sets.pps[id]
            .clone()
            .ok_or(Error::InvalidParameter("missing PPS"))?;
        let dependent = !first && pps.dependent_segments && b.flag()?;
        let address = if first {
            0
        } else {
            b.get_bits(ceil_log2(pps.sps.ctb_count()))?
        };
        if dependent && address == 0 {
            return Err(Error::InvalidParameter("dependent slice with address zero"));
        }
        let (_, tile_address) = pps
            .grid
            .raster_to_tile(address)
            .ok_or(Error::InvalidParameter("slice_segment_address"))?;
        let previous = if first {
            None
        } else {
            let prev = sets
                .previous
                .as_ref()
                .ok_or(Error::InvalidParameter(if dependent {
                    "missing initial slice"
                } else {
                    "orphan slice segment"
                }))?;
            if !Arc::ptr_eq(&pps, &prev.pps) || header != prev.header {
                return Err(Error::InvalidParameter("inconsistent slice segment"));
            }
            if tile_address <= prev.tile_address {
                return Err(Error::InvalidParameter(
                    "non-increasing slice segment address",
                ));
            }
            Some(prev)
        };
        let fields = match previous {
            Some(prev) if dependent => Arc::clone(&prev.fields),
            _ => Arc::new(SliceFields::read(b, header, &pps)?),
        };
        if let Some(prev) = previous {
            if fields.poc_lsb != prev.fields.poc_lsb {
                return Err(Error::InvalidParameter("inconsistent slice POC"));
            }
        }
        let mut entries = read_entries(b, &pps, address)?;
        if pps.header_extension {
            let n = bounded_ue(b, 1000, "slice_segment_header_extension_length")?;
            b.skip_bits(n as usize * 8)?;
        }
        if !b.flag()? {
            return Err(Error::InvalidParameter("alignment_bit_equal_to_one"));
        }
        while b.position() % 8 != 0 {
            if b.flag()? {
                return Err(Error::InvalidParameter("alignment_bit_equal_to_zero"));
            }
        }
        let header_bytes = b.position() / 8;
        let payload = b.prepare_for_cabac();
        if payload.is_empty() {
            return Err(Error::Truncated);
        }
        adjust_entries(
            &mut entries,
            unit.skipped_positions(),
            header_bytes + 2,
            payload.len(),
        )?;
        sets.previous = Some(Previous {
            pps: Arc::clone(&pps),
            fields: Arc::clone(&fields),
            tile_address,
            header,
        });
        Ok(Self {
            pps,
            first,
            no_output_of_prior_pics,
            address,
            dependent,
            slice_type: (!dependent).then_some(fields.kind),
            poc_lsb: (!dependent).then_some(fields.poc_lsb),
            fields,
            header_bytes,
            entries,
        })
    }

    /// Return one CABAC substream from this segment's unescaped RBSP.
    pub fn substream<'a>(&self, unit: &'a NalUnit, index: usize) -> Option<&'a [u8]> {
        let data = unit.rbsp().get(self.header_bytes..)?;
        let start = if index == 0 {
            0
        } else {
            self.entries.get(index - 1)?.rbsp
        };
        let end = self.entries.get(index).map_or(data.len(), |e| e.rbsp);
        data.get(start..end)
    }
}

fn read_entries(b: &mut BitReader<'_>, pps: &PpsPrefix, address: u32) -> Result<Vec<EntryPoint>> {
    let mut entries = Vec::new();
    if pps.tiles || pps.wpp {
        let count = bounded_ue(
            b,
            pps.grid.substream_limit(pps.wpp) - 1,
            "num_entry_point_offsets",
        )?;
        if count != 0 {
            if address != 0 {
                let limit = pps
                    .grid
                    .entry_limit(address, pps.wpp)
                    .ok_or(Error::InvalidParameter("slice_segment_address"))?;
                if count > limit {
                    return Err(Error::InvalidParameter("unused slice entry points"));
                }
            }
            let width = 1 + bounded_ue(b, 31, "offset_len_minus1")? as u8;
            // At most 10 columns × 8192 CTB rows, 32 bits per offset.
            let count = count as usize;
            let table_bits = count * usize::from(width);
            // Allow at least one alignment bit and one byte per nonempty
            // RBSP substream. Extensions may use more header bits.
            let bytes = b.bits_remaining().saturating_sub(table_bits + 1) / 8;
            if bytes == 0 {
                return Err(Error::Truncated);
            }
            if bytes <= count {
                return Err(Error::InvalidParameter("entry point outside slice"));
            }
            entries
                .try_reserve_exact(count)
                .map_err(|_| Error::AllocationFailed)?;
            let mut offset = 0u32;
            for _ in 0..count {
                let n = b.get_bits(width)?;
                offset = offset
                    .checked_add(n)
                    .and_then(|v| v.checked_add(1))
                    .ok_or(Error::InvalidParameter("entry_point_offset"))?;
                entries.push(EntryPoint {
                    escaped: offset,
                    rbsp: 0,
                });
            }
        }
    }
    Ok(entries)
}

fn adjust_entries(
    entries: &mut [EntryPoint],
    skipped: &[usize],
    header_len: usize,
    data_len: usize,
) -> Result<()> {
    // Header length is measured after unescaping, offsets before unescaping.
    // Count only EPBs inside each half-open payload prefix.
    let mut base = header_len;
    let mut n = 0;
    while n < skipped.len() && skipped[n] < base {
        base += 1;
        n += 1;
    }
    let skips = &skipped[n..];
    let mut previous = 0;
    for entry in entries {
        let offset = entry.escaped as usize;
        let end = base
            .checked_add(offset)
            .ok_or(Error::InvalidParameter("entry point end"))?;
        let count = skips.partition_point(|&pos| pos < end);
        entry.rbsp = offset
            .checked_sub(count)
            .filter(|&v| v > previous && v < data_len)
            .ok_or(Error::InvalidParameter("entry point outside slice"))?;
        previous = entry.rbsp;
    }
    Ok(())
}

#[test]
fn entry_points_account_for_header_and_payload_escapes() {
    let mut entries = [5, 10].map(|escaped| EntryPoint { escaped, rbsp: 0 });
    // Two skips in the ten-byte unescaped header. Escaped payload starts at 12.
    adjust_entries(&mut entries, &[4, 9, 14, 19], 10, 12).unwrap();
    assert_eq!(entries.map(|e| e.rbsp), [4, 8]);
    assert!(adjust_entries(&mut entries, &[4, 9, 14, 19], 10, 8).is_err());
    let mut aligned = [EntryPoint {
        escaped: 5,
        rbsp: 0,
    }];
    adjust_entries(&mut aligned, &[15], 10, 10).unwrap();
    assert_eq!(aligned[0].rbsp, 5);
}
