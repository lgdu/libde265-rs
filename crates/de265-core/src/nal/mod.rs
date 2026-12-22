// SPDX-License-Identifier: LGPL-3.0-or-later
//! Complete NAL units and incremental Annex B byte streams.

mod header;
mod parser;
pub use header::NalHeader;
pub use parser::{
    InputTag, NalParser, NalUnit, DEFAULT_MAX_NAL_SIZE, MAX_PENDING_BYTES, MAX_PENDING_UNITS,
};
