// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of the decoder portions of libde265 v1.1.3 nal.{cc,h}.

use crate::{bitstream::BitReader, Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalHeader {
    pub unit_type: u8,
    pub layer_id: u8,
    /// Equal to nuh_temporal_id_plus1 minus one.
    pub temporal_id: u8,
}

impl NalHeader {
    pub fn read(reader: &mut BitReader<'_>) -> Result<Self> {
        if reader.bits_remaining() < 16 {
            return Err(Error::ShortNal);
        }
        // The reference decoder skips forbidden_zero_bit.
        reader.skip_bits(1)?;
        let unit_type = reader.get_bits(6)? as u8;
        let layer_id = reader.get_bits(6)? as u8;
        let temporal_id = (reader.get_bits(3)? as u8)
            .checked_sub(1)
            .ok_or(Error::InvalidTemporalId)?;
        Ok(Self {
            unit_type,
            layer_id,
            temporal_id,
        })
    }

    pub fn is_vcl(self) -> bool {
        self.unit_type <= 31
    }
    pub fn is_idr(self) -> bool {
        matches!(self.unit_type, 19 | 20)
    }
    pub fn is_bla(self) -> bool {
        matches!(self.unit_type, 16..=18)
    }
    pub fn is_cra(self) -> bool {
        self.unit_type == 21
    }
    pub fn is_rap(self) -> bool {
        self.is_idr() || self.is_bla() || self.is_cra()
    }
    pub fn is_irap(self) -> bool {
        matches!(self.unit_type, 16..=23)
    }
    pub fn is_rasl(self) -> bool {
        matches!(self.unit_type, 8 | 9)
    }
    pub fn is_radl(self) -> bool {
        matches!(self.unit_type, 6 | 7)
    }
    pub fn is_reference(self) -> bool {
        (self.unit_type < 16 && self.unit_type % 2 == 1) || self.is_irap()
    }
    pub fn is_sublayer_non_reference(self) -> bool {
        self.unit_type < 16 && self.unit_type % 2 == 0
    }
    pub fn name(self) -> &'static str {
        NAMES
            .get(self.unit_type as usize)
            .copied()
            .unwrap_or("INVALID NAL >= 48")
    }
}

const NAMES: [&str; 48] = [
    "TRAIL_N", // 0
    "TRAIL_R",
    "TSA_N",
    "TSA_R",
    "STSA_N",
    "STSA_R", // 5
    "RADL_N",
    "RADL_R",
    "RASL_N",
    "RASL_R",
    "RESERVED_VCL_N10", // 10
    "RESERVED_VCL_R11",
    "RESERVED_VCL_N12",
    "RESERVED_VCL_R13",
    "RESERVED_VCL_N14",
    "RESERVED_VCL_R15", // 15
    "BLA_W_LP",
    "BLA_W_RADL",
    "BLA_N_LP",
    "IDR_W_RADL",
    "IDR_N_LP", // 20
    "CRA_NUT",
    "RESERVED_IRAP_VCL22",
    "RESERVED_IRAP_VCL23",
    "RESERVED_VCL24",
    "RESERVED_VCL25", // 25
    "RESERVED_VCL26",
    "RESERVED_VCL27",
    "RESERVED_VCL28",
    "RESERVED_VCL29",
    "RESERVED_VCL30", // 30
    "RESERVED_VCL31",
    "VPS",
    "SPS",
    "PPS",
    "AUD", // 35
    "EOS",
    "EOB",
    "FD",
    "PREFIX_SEI",
    "SUFFIX_SEI", // 40
    "RESERVED_NVCL41",
    "RESERVED_NVCL42",
    "RESERVED_NVCL43",
    "RESERVED_NVCL44",
    "RESERVED_NVCL45", // 45
    "RESERVED_NVCL46",
    "RESERVED_NVCL47",
];
