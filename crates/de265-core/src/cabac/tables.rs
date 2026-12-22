// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// Original authors include Min Chen <chenm003@163.com> (contextmodel.h and slice.cc).
// 2026-12-15: Rust port of libde265 v1.1.3 contextmodel.{cc,h} and cabac.cc.
use super::index::COUNT;
// I, P, B. Zero marks an unused context, left in the zero state.
#[rustfmt::skip]
pub(super) const INIT:[[u8;COUNT];3] = [
    [
        // SAO_MERGE_FLAG
        153,
        // SAO_TYPE_IDX
        200,
        // SPLIT_CU_FLAG
        139, 141, 157,
        // CU_SKIP_FLAG
        0, 0, 0,
        // PART_MODE
        184, 154, 139, 154,
        // PREV_INTRA_LUMA_PRED_FLAG
        184,
        // INTRA_CHROMA_PRED_MODE
        63,
        // CBF_LUMA
        111, 141,
        // CBF_CHROMA
        94, 138, 182, 154,
        // SPLIT_TRANSFORM_FLAG
        153, 138, 138,
        // CU_CHROMA_QP_OFFSET_FLAG
        154,
        // CU_CHROMA_QP_OFFSET_IDX
        154,
        // LAST_SIGNIFICANT_COEFFICIENT_X_PREFIX
        110, 110, 124, 125, 140, 153, 125, 127, 140, 109, 111, 143,
        127, 111, 79, 108, 123, 63,
        // LAST_SIGNIFICANT_COEFFICIENT_Y_PREFIX
        110, 110, 124, 125, 140, 153, 125, 127, 140, 109, 111, 143,
        127, 111, 79, 108, 123, 63,
        // CODED_SUB_BLOCK_FLAG
        91, 171, 134, 141,
        // SIGNIFICANT_COEFF_FLAG
        111, 111, 125, 110, 110, 94, 124, 108, 124, 107, 125, 141,
        179, 153, 125, 107, 125, 141, 179, 153, 125, 107, 125, 141,
        179, 153, 125, 140, 139, 182, 182, 152, 136, 152, 136, 153,
        136, 139, 111, 136, 139, 111,
        // SIGNIFICANT_COEFF_FLAG_SKIPMODE
        141, 111,
        // COEFF_ABS_LEVEL_GREATER1_FLAG
        140, 92, 137, 138, 140, 152, 138, 139, 153, 74, 149, 92,
        139, 107, 122, 152, 140, 179, 166, 182, 140, 227, 122, 197,
        // COEFF_ABS_LEVEL_GREATER2_FLAG
        138, 153, 136, 167, 152, 152,
        // CU_QP_DELTA_ABS
        154, 154,
        // TRANSFORM_SKIP_FLAG
        139, 139,
        // RDPCM_FLAG
        0, 0,
        // RDPCM_DIR
        0, 0,
        // MERGE_FLAG
        0,
        // MERGE_IDX
        0,
        // PRED_MODE_FLAG
        0,
        // ABS_MVD_GREATER01_FLAG
        0, 0,
        // MVP_LX_FLAG
        0,
        // RQT_ROOT_CBF
        0,
        // REF_IDX_LX
        0, 0,
        // INTER_PRED_IDC
        0, 0, 0, 0, 0,
        // CU_TRANSQUANT_BYPASS_FLAG
        154,
        // LOG2_RES_SCALE_ABS_PLUS1
        154, 154, 154, 154, 154, 154, 154, 154,
        // RES_SCALE_SIGN_FLAG
        154, 154,
    ],
    [
        // SAO_MERGE_FLAG
        153,
        // SAO_TYPE_IDX
        185,
        // SPLIT_CU_FLAG
        107, 139, 126,
        // CU_SKIP_FLAG
        197, 185, 201,
        // PART_MODE
        154, 139, 154, 154,
        // PREV_INTRA_LUMA_PRED_FLAG
        154,
        // INTRA_CHROMA_PRED_MODE
        152,
        // CBF_LUMA
        153, 111,
        // CBF_CHROMA
        149, 107, 167, 154,
        // SPLIT_TRANSFORM_FLAG
        124, 138, 94,
        // CU_CHROMA_QP_OFFSET_FLAG
        154,
        // CU_CHROMA_QP_OFFSET_IDX
        154,
        // LAST_SIGNIFICANT_COEFFICIENT_X_PREFIX
        125, 110, 94, 110, 95, 79, 125, 111, 110, 78, 110, 111,
        111, 95, 94, 108, 123, 108,
        // LAST_SIGNIFICANT_COEFFICIENT_Y_PREFIX
        125, 110, 94, 110, 95, 79, 125, 111, 110, 78, 110, 111,
        111, 95, 94, 108, 123, 108,
        // CODED_SUB_BLOCK_FLAG
        121, 140, 61, 154,
        // SIGNIFICANT_COEFF_FLAG
        155, 154, 139, 153, 139, 123, 123, 63, 153, 166, 183, 140,
        136, 153, 154, 166, 183, 140, 136, 153, 154, 166, 183, 140,
        136, 153, 154, 170, 153, 123, 123, 107, 121, 107, 121, 167,
        151, 183, 140, 151, 183, 140,
        // SIGNIFICANT_COEFF_FLAG_SKIPMODE
        140, 140,
        // COEFF_ABS_LEVEL_GREATER1_FLAG
        154, 196, 196, 167, 154, 152, 167, 182, 182, 134, 149, 136,
        153, 121, 136, 137, 169, 194, 166, 167, 154, 167, 137, 182,
        // COEFF_ABS_LEVEL_GREATER2_FLAG
        107, 167, 91, 122, 107, 167,
        // CU_QP_DELTA_ABS
        154, 154,
        // TRANSFORM_SKIP_FLAG
        139, 139,
        // RDPCM_FLAG
        139, 139,
        // RDPCM_DIR
        139, 139,
        // MERGE_FLAG
        110,
        // MERGE_IDX
        122,
        // PRED_MODE_FLAG
        149,
        // ABS_MVD_GREATER01_FLAG
        140, 198,
        // MVP_LX_FLAG
        168,
        // RQT_ROOT_CBF
        79,
        // REF_IDX_LX
        153, 153,
        // INTER_PRED_IDC
        95, 79, 63, 31, 31,
        // CU_TRANSQUANT_BYPASS_FLAG
        154,
        // LOG2_RES_SCALE_ABS_PLUS1
        154, 154, 154, 154, 154, 154, 154, 154,
        // RES_SCALE_SIGN_FLAG
        154, 154,
    ],
    [
        // SAO_MERGE_FLAG
        153,
        // SAO_TYPE_IDX
        160,
        // SPLIT_CU_FLAG
        107, 139, 126,
        // CU_SKIP_FLAG
        197, 185, 201,
        // PART_MODE
        154, 139, 154, 154,
        // PREV_INTRA_LUMA_PRED_FLAG
        183,
        // INTRA_CHROMA_PRED_MODE
        152,
        // CBF_LUMA
        153, 111,
        // CBF_CHROMA
        149, 92, 167, 154,
        // SPLIT_TRANSFORM_FLAG
        224, 167, 122,
        // CU_CHROMA_QP_OFFSET_FLAG
        154,
        // CU_CHROMA_QP_OFFSET_IDX
        154,
        // LAST_SIGNIFICANT_COEFFICIENT_X_PREFIX
        125, 110, 124, 110, 95, 94, 125, 111, 111, 79, 125, 126,
        111, 111, 79, 108, 123, 93,
        // LAST_SIGNIFICANT_COEFFICIENT_Y_PREFIX
        125, 110, 124, 110, 95, 94, 125, 111, 111, 79, 125, 126,
        111, 111, 79, 108, 123, 93,
        // CODED_SUB_BLOCK_FLAG
        121, 140, 61, 154,
        // SIGNIFICANT_COEFF_FLAG
        170, 154, 139, 153, 139, 123, 123, 63, 124, 166, 183, 140,
        136, 153, 154, 166, 183, 140, 136, 153, 154, 166, 183, 140,
        136, 153, 154, 170, 153, 138, 138, 122, 121, 122, 121, 167,
        151, 183, 140, 151, 183, 140,
        // SIGNIFICANT_COEFF_FLAG_SKIPMODE
        140, 140,
        // COEFF_ABS_LEVEL_GREATER1_FLAG
        154, 196, 167, 167, 154, 152, 167, 182, 182, 134, 149, 136,
        153, 121, 136, 122, 169, 208, 166, 167, 154, 152, 167, 182,
        // COEFF_ABS_LEVEL_GREATER2_FLAG
        107, 167, 91, 107, 107, 167,
        // CU_QP_DELTA_ABS
        154, 154,
        // TRANSFORM_SKIP_FLAG
        139, 139,
        // RDPCM_FLAG
        139, 139,
        // RDPCM_DIR
        139, 139,
        // MERGE_FLAG
        154,
        // MERGE_IDX
        137,
        // PRED_MODE_FLAG
        134,
        // ABS_MVD_GREATER01_FLAG
        169, 198,
        // MVP_LX_FLAG
        168,
        // RQT_ROOT_CBF
        79,
        // REF_IDX_LX
        153, 153,
        // INTER_PRED_IDC
        95, 79, 63, 31, 31,
        // CU_TRANSQUANT_BYPASS_FLAG
        154,
        // LOG2_RES_SCALE_ABS_PLUS1
        154, 154, 154, 154, 154, 154, 154, 154,
        // RES_SCALE_SIGN_FLAG
        154, 154,
    ],
];
pub(super) const LPS: [[u8; 4]; 64] = [
    [128, 176, 208, 240],
    [128, 167, 197, 227],
    [128, 158, 187, 216],
    [123, 150, 178, 205],
    [116, 142, 169, 195],
    [111, 135, 160, 185],
    [105, 128, 152, 175],
    [100, 122, 144, 166],
    [95, 116, 137, 158],
    [90, 110, 130, 150],
    [85, 104, 123, 142],
    [81, 99, 117, 135],
    [77, 94, 111, 128],
    [73, 89, 105, 122],
    [69, 85, 100, 116],
    [66, 80, 95, 110],
    [62, 76, 90, 104],
    [59, 72, 86, 99],
    [56, 69, 81, 94],
    [53, 65, 77, 89],
    [51, 62, 73, 85],
    [48, 59, 69, 80],
    [46, 56, 66, 76],
    [43, 53, 63, 72],
    [41, 50, 59, 69],
    [39, 48, 56, 65],
    [37, 45, 54, 62],
    [35, 43, 51, 59],
    [33, 41, 48, 56],
    [32, 39, 46, 53],
    [30, 37, 43, 50],
    [29, 35, 41, 48],
    [27, 33, 39, 45],
    [26, 31, 37, 43],
    [24, 30, 35, 41],
    [23, 28, 33, 39],
    [22, 27, 32, 37],
    [21, 26, 30, 35],
    [20, 24, 29, 33],
    [19, 23, 27, 31],
    [18, 22, 26, 30],
    [17, 21, 25, 28],
    [16, 20, 23, 27],
    [15, 19, 22, 25],
    [14, 18, 21, 24],
    [14, 17, 20, 23],
    [13, 16, 19, 22],
    [12, 15, 18, 21],
    [12, 14, 17, 20],
    [11, 14, 16, 19],
    [11, 13, 15, 18],
    [10, 12, 15, 17],
    [10, 12, 14, 16],
    [9, 11, 13, 15],
    [9, 11, 12, 14],
    [8, 10, 12, 14],
    [8, 9, 11, 13],
    [7, 9, 11, 12],
    [7, 9, 10, 12],
    [7, 8, 10, 11],
    [6, 8, 9, 11],
    [6, 7, 9, 10],
    [6, 7, 8, 9],
    [2, 2, 2, 2],
];
pub(super) const NEXT_LPS: [u8; 64] = [
    0, 0, 1, 2, 2, 4, 4, 5, 6, 7, 8, 9, 9, 11, 11, 12, 13, 13, 15, 15, 16, 16, 18, 18, 19, 19, 21,
    21, 22, 22, 23, 24, 24, 25, 26, 26, 27, 27, 28, 29, 29, 30, 30, 30, 31, 32, 32, 33, 33, 33, 34,
    34, 35, 35, 35, 36, 36, 36, 37, 37, 37, 38, 38, 63,
];
pub(super) const NEXT_MPS: [u8; 64] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
    27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50,
    51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 62, 63,
];
