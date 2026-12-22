// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 pps.cc.

use super::{bounded_se, bounded_ue, Chroma, ParameterSets, ScalingLists, SpsPrefix, TileGrid};
use crate::{bitstream::BitReader, Error, Result};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Deblocking {
    pub disabled: bool,
    pub beta_offset: i8,
    pub tc_offset: i8,
}

impl Deblocking {
    pub(super) fn read(b: &mut BitReader<'_>) -> Result<Self> {
        if b.flag()? {
            return Ok(Self {
                disabled: true,
                ..Self::default()
            });
        }
        Ok(Self {
            disabled: false,
            beta_offset: 2 * bounded_se(b, -6, 6, "beta_offset_div2")? as i8,
            tc_offset: 2 * bounded_se(b, -6, 6, "tc_offset_div2")? as i8,
        })
    }
}

pub(super) fn chroma_offsets(b: &mut BitReader<'_>) -> Result<[i8; 2]> {
    Ok([
        bounded_se(b, -12, 12, "cb_qp_offset")? as i8,
        bounded_se(b, -12, 12, "cr_qp_offset")? as i8,
    ])
}

#[derive(Debug)]
pub struct PpsRange {
    pub log2_max_transform_skip: u8,
    pub cross_component: bool,
    pub chroma_qp_depth: u8,
    pub chroma_qp_list: Vec<[i8; 2]>,
    pub log2_sao_scale: [u8; 2],
}

impl PpsRange {
    pub(super) fn read(
        b: &mut BitReader<'_>,
        sps: &SpsPrefix,
        transform_skip: bool,
        diagnostics: &mut super::PpsDiagnostics,
    ) -> Result<(Self, bool)> {
        let mut result = Self {
            log2_max_transform_skip: 2,
            cross_component: false,
            chroma_qp_depth: 0,
            chroma_qp_list: Vec::new(),
            log2_sao_scale: [0; 2],
        };
        let extensions = super::Extensions::read(b)?;
        if extensions.range {
            result.read_range(b, sps, transform_skip, diagnostics)?;
        }
        if extensions.other != 0 {
            return Err(Error::InvalidParameter("unsupported PPS extension"));
        }
        Ok((result, extensions.multilayer))
    }

    fn read_range(
        &mut self,
        b: &mut BitReader<'_>,
        sps: &SpsPrefix,
        transform_skip: bool,
        diagnostics: &mut super::PpsDiagnostics,
    ) -> Result<()> {
        if transform_skip {
            let requested = b.get_uvlc()?;
            let limit = u32::from(sps.log2_max_tb - 2);
            diagnostics.transform_skip_clamped = requested > limit;
            self.log2_max_transform_skip = 2 + requested.min(limit) as u8;
        }
        self.cross_component = b.flag()?;
        if self.cross_component && (!sps.has_chroma() || sps.chroma != Chroma::Yuv444) {
            return Err(Error::InvalidParameter(
                "cross_component_prediction_enabled_flag",
            ));
        }
        if b.flag()? {
            if !sps.has_chroma() {
                return Err(Error::InvalidParameter(
                    "chroma_qp_offset_list_enabled_flag",
                ));
            }
            self.chroma_qp_depth = bounded_ue(
                b,
                u32::from(sps.log2_ctb - sps.log2_min_cb),
                "diff_cu_chroma_qp_offset_depth",
            )? as u8;
            for _ in 0..=bounded_ue(b, 5, "chroma_qp_offset_list_len_minus1")? {
                self.chroma_qp_list.push(chroma_offsets(b)?);
            }
        }
        for (scale, depth) in self
            .log2_sao_scale
            .iter_mut()
            .zip([sps.luma_depth, sps.chroma_depth])
        {
            *scale = bounded_ue(
                b,
                u32::from(depth.saturating_sub(10)),
                "log2_sao_offset_scale",
            )? as u8;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct PpsPrefix {
    pub id: u8,
    pub sps: Arc<SpsPrefix>,
    pub dependent_segments: bool,
    pub output_flag_present: bool,
    pub extra_header_bits: u8,
    pub sign_data_hiding: bool,
    pub cabac_init_present: bool,
    pub default_active: [u8; 2],
    pub init_qp: i32,
    pub constrained_intra: bool,
    pub transform_skip: bool,
    pub cu_qp_delta_depth: Option<u8>,
    pub chroma_offsets: [i8; 2],
    pub slice_chroma_offsets: bool,
    pub weighted_pred: bool,
    pub weighted_bipred: bool,
    pub transquant_bypass: bool,
    pub tiles: bool,
    pub wpp: bool,
    pub grid: TileGrid,
    pub filter_across_tiles: bool,
    pub filter_across_slices: bool,
    pub deblocking_override: bool,
    pub deblocking: Deblocking,
    pub scaling: Option<Arc<ScalingLists>>,
    pub list_modification: bool,
    pub log2_parallel_merge: u8,
    pub header_extension: bool,
    pub range: PpsRange,
    /// Enhancement-layer syntax was skipped after any range extension.
    pub multilayer_extension: bool,
}

impl PpsPrefix {
    pub(super) fn read(
        b: &mut BitReader<'_>,
        sets: &ParameterSets,
        diagnostics: &mut super::PpsDiagnostics,
    ) -> Result<Self> {
        let id = bounded_ue(b, 63, "pps_id")? as u8;
        let sps_id = bounded_ue(b, 15, "pps_seq_parameter_set_id")? as usize;
        let sps = sets.sps[sps_id]
            .clone()
            .ok_or(Error::InvalidParameter("missing SPS"))?;
        let dependent_segments = b.flag()?;
        let output_flag_present = b.flag()?;
        let extra_header_bits = b.get_bits(3)? as u8;
        let sign_data_hiding = b.flag()?;
        let cabac_init_present = b.flag()?;
        let default_active = [
            1 + bounded_ue(b, 15, "num_ref_idx_l0_default_active_minus1")? as u8,
            1 + bounded_ue(b, 15, "num_ref_idx_l1_default_active_minus1")? as u8,
        ];
        let qp_offset = 6 * i32::from(sps.luma_depth - 8);
        let init_qp = 26 + bounded_se(b, -26 - qp_offset, 25, "init_qp_minus26")?;
        let constrained_intra = b.flag()?;
        let transform_skip = b.flag()?;
        let cu_qp_delta_depth = if b.flag()? {
            Some(bounded_ue(
                b,
                u32::from(sps.log2_ctb - sps.log2_min_cb),
                "diff_cu_qp_delta_depth",
            )? as u8)
        } else {
            None
        };
        let chroma_offsets = chroma_offsets(b)?;
        let slice_chroma_offsets = b.flag()?;
        let weighted_pred = b.flag()?;
        let weighted_bipred = b.flag()?;
        let transquant_bypass = b.flag()?;
        let tiles = b.flag()?;
        let wpp = b.flag()?;
        let grid = TileGrid::read(
            b,
            tiles,
            sps.ctb_dimensions(),
            sps.log2_ctb - sps.log2_min_tb,
        )?;
        let filter_across_tiles = tiles && b.flag()?;
        let filter_across_slices = b.flag()?;
        let (deblocking_override, deblocking) = if b.flag()? {
            (b.flag()?, Deblocking::read(b)?)
        } else {
            (false, Deblocking::default())
        };
        let scaling = if b.flag()? {
            if sps.scaling.is_none() {
                return Err(Error::InvalidParameter(
                    "pps_scaling_list_data_present_flag",
                ));
            }
            Some(Arc::new(ScalingLists::read(b)?))
        } else {
            sps.scaling.clone()
        };
        let list_modification = b.flag()?;
        let log2_parallel_merge = 2 + bounded_ue(
            b,
            u32::from(sps.log2_ctb - 2),
            "log2_parallel_merge_level_minus2",
        )? as u8;
        let header_extension = b.flag()?;
        let (range, multilayer_extension) = PpsRange::read(b, &sps, transform_skip, diagnostics)?;
        if multilayer_extension {
            b.skip_extension_data()?;
        }
        b.check_rbsp_trailing_bits()?;
        Ok(Self {
            id,
            sps,
            dependent_segments,
            output_flag_present,
            extra_header_bits,
            sign_data_hiding,
            cabac_init_present,
            default_active,
            init_qp,
            constrained_intra,
            transform_skip,
            cu_qp_delta_depth,
            chroma_offsets,
            slice_chroma_offsets,
            weighted_pred,
            weighted_bipred,
            transquant_bypass,
            tiles,
            wpp,
            grid,
            filter_across_tiles,
            filter_across_slices,
            deblocking_override,
            deblocking,
            scaling,
            list_modification,
            log2_parallel_merge,
            header_extension,
            range,
            multilayer_extension,
        })
    }
}
