// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com> (contextmodel.h and slice.cc).
// 2026-12-15: Rust port of libde265 v1.1.3 contextmodel.{cc,h} and cabac.cc.
//! First context index of each syntax element, in upstream table order.
pub const SAO_MERGE_FLAG: usize = 0;
pub const SAO_TYPE_IDX: usize = 1;
pub const SPLIT_CU_FLAG: usize = 2;
pub const CU_SKIP_FLAG: usize = 5;
pub const PART_MODE: usize = 8;
pub const PREV_INTRA_LUMA_PRED_FLAG: usize = 12;
pub const INTRA_CHROMA_PRED_MODE: usize = 13;
pub const CBF_LUMA: usize = 14;
pub const CBF_CHROMA: usize = 16;
pub const SPLIT_TRANSFORM_FLAG: usize = 20;
pub const CU_CHROMA_QP_OFFSET_FLAG: usize = 23;
pub const CU_CHROMA_QP_OFFSET_IDX: usize = 24;
pub const LAST_SIGNIFICANT_COEFFICIENT_X_PREFIX: usize = 25;
pub const LAST_SIGNIFICANT_COEFFICIENT_Y_PREFIX: usize = 43;
pub const CODED_SUB_BLOCK_FLAG: usize = 61;
pub const SIGNIFICANT_COEFF_FLAG: usize = 65;
pub const SIGNIFICANT_COEFF_FLAG_SKIPMODE: usize = 107;
pub const COEFF_ABS_LEVEL_GREATER1_FLAG: usize = 109;
pub const COEFF_ABS_LEVEL_GREATER2_FLAG: usize = 133;
pub const CU_QP_DELTA_ABS: usize = 139;
pub const TRANSFORM_SKIP_FLAG: usize = 141;
pub const RDPCM_FLAG: usize = 143;
pub const RDPCM_DIR: usize = 145;
pub const MERGE_FLAG: usize = 147;
pub const MERGE_IDX: usize = 148;
pub const PRED_MODE_FLAG: usize = 149;
pub const ABS_MVD_GREATER01_FLAG: usize = 150;
pub const MVP_LX_FLAG: usize = 152;
pub const RQT_ROOT_CBF: usize = 153;
pub const REF_IDX_LX: usize = 154;
pub const INTER_PRED_IDC: usize = 156;
pub const CU_TRANSQUANT_BYPASS_FLAG: usize = 161;
pub const LOG2_RES_SCALE_ABS_PLUS1: usize = 162;
pub const RES_SCALE_SIGN_FLAG: usize = 170;
pub const COUNT: usize = 172;
