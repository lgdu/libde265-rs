// SPDX-License-Identifier: LGPL-3.0-or-later
//! Safe Rust port of libde265's input, syntax, CABAC and video reconstruction.
#![forbid(unsafe_code)]

pub mod bitstream;
pub mod cabac;
pub mod ctu;
mod recon;
pub use de265_simd::Acceleration;
pub use recon::{video, ColourInfo, Frame, PixelFormat};
/// Standalone intra-picture reconstruction and I-picture extraction.
pub mod intra {
    pub use crate::recon::{decode_picture, Filters, Frame, IntraDecoder};
}
pub mod nal;
pub mod params;
pub mod scan;
pub mod util;

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    InvalidWidth,
    Truncated,
    GolombOverflow,
    InvalidTrailingBits,
    ShortNal,
    InvalidTemporalId,
    MixedInput,
    NalTooLarge,
    InputQueueFull,
    PictureBudgetExceeded,
    ImageTooLarge,
    TooManySeiMessages,
    AllocationFailed,
    ThreadStart,
    WorkerFailed,
    MissingPictureHash,
    MissingReference(i32),
    HashMismatch(&'static str),
    InvalidParameter(&'static str),
    Unsupported(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidWidth => "a bit read must fit in 32 bits",
            Self::Truncated => "truncated bitstream",
            Self::GolombOverflow => "Exp-Golomb prefix exceeds 31 zero bits",
            Self::InvalidTrailingBits => "invalid RBSP trailing bits",
            Self::ShortNal => "NAL is missing its two-byte header",
            Self::InvalidTemporalId => "nuh_temporal_id_plus1 is zero",
            Self::MixedInput => "finish the pending Annex B unit before pushing a complete NAL",
            Self::ImageTooLarge => "image exceeds the configured pixel limit",
            Self::TooManySeiMessages => "too many SEI messages in an access unit",
            Self::PictureBudgetExceeded => "decoder picture storage budget exceeded",
            Self::InputQueueFull => "pending NAL queue exceeds its storage or unit limit",
            Self::NalTooLarge => "NAL size exceeds the configured limit",
            Self::ThreadStart => "cannot start decoding threads",
            Self::WorkerFailed => "decoding worker stopped",
            Self::AllocationFailed => "unable to allocate storage",
            Self::MissingReference(poc) => {
                return write!(f, "missing reference picture with POC {poc}")
            }
            Self::MissingPictureHash => "missing decoded_picture_hash suffix SEI",
            Self::HashMismatch(plane) => {
                return write!(f, "decoded picture hash mismatch for {plane}")
            }
            Self::Unsupported(feature) => {
                return write!(f, "unsupported decoding feature: {feature}")
            }
            Self::InvalidParameter(field) => return write!(f, "invalid parameter: {field}"),
        })
    }
}

impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
