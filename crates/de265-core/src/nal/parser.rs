// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 nal-parser.{cc,h}.

use super::NalHeader;
use crate::{bitstream::BitReader, Error, Result};
use std::collections::VecDeque;

// Locate the first candidate in an escaped byte stream. A borrow can also
// mark a byte following a match, so use only the least significant set bit.
// Little-endian conversion keeps it first in input order on every target.
#[inline]
fn before_byte<const BYTE: u8>(data: &[u8]) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let mut rest = data;
    while let Some(word) = rest.first_chunk::<8>() {
        let v = u64::from_le_bytes(*word) ^ u64::from_le_bytes([BYTE; 8]);
        let hits = v.wrapping_sub(ONES) & !v & HIGH;
        if hits != 0 {
            return data.len() - rest.len() + hits.trailing_zeros() as usize / 8;
        }
        rest = &rest[8..];
    }
    data.len() - rest.len() + rest.iter().position(|&b| b == BYTE).unwrap_or(rest.len())
}

pub const DEFAULT_MAX_NAL_SIZE: usize = 16 * 1024 * 1024;

/// Native Rust bound on queued payload and skip indices, independent of the NAL size limit.
pub const MAX_PENDING_BYTES: usize = 128 * 1024 * 1024;
/// Native Rust bound on queued units, including the open one.
pub const MAX_PENDING_UNITS: usize = 65_536;

#[derive(Clone, Copy)]
struct Budget {
    nal: usize,
    storage: usize,
}

/// Metadata copied by value. The opaque token is never dereferenced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputTag {
    pub pts: i64,
    pub user_data: usize,
}

/// Header and de-escaped payload. Only the parser can construct a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NalUnit {
    bytes: Vec<u8>,
    skipped: Vec<usize>,
    pub tag: InputTag,
}

impl NalUnit {
    fn new(tag: InputTag) -> Self {
        Self {
            bytes: Vec::new(),
            skipped: Vec::new(),
            tag,
        }
    }

    /// The two-byte NAL header followed by the RBSP, without the start code.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn rbsp(&self) -> &[u8] {
        &self.bytes[2..]
    }
    pub fn header(&self) -> Result<NalHeader> {
        NalHeader::read(&mut BitReader::new(&self.bytes))
    }

    /// Zero-based positions in the original escaped NAL including its header.
    pub fn skipped_positions(&self) -> &[usize] {
        &self.skipped
    }

    /// Match NAL_unit::num_skipped_bytes_before for slice entry point offsets.
    /// Return the cumulative count through the last applicable skipped byte.
    pub fn skipped_bytes_before(&self, byte_position: usize, header_length: usize) -> usize {
        let end = header_length.saturating_add(byte_position);
        let count = self.skipped.partition_point(|&offset| offset <= end);
        if count != 0 && self.skipped[count - 1] >= header_length {
            count
        } else {
            0
        }
    }

    /// De-escaped data plus skip indices, excluding spare capacity.
    pub fn storage_bytes(&self) -> usize {
        self.bytes.len() + size_of_val(self.skipped.as_slice())
    }

    fn append(&mut self, bytes: &[u8], budget: Budget) -> Result<()> {
        if budget.nal != 0 && self.bytes.len().saturating_add(bytes.len()) > budget.nal {
            return Err(Error::NalTooLarge);
        }
        if self.storage_bytes().saturating_add(bytes.len()) > budget.storage {
            return Err(Error::InputQueueFull);
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(|_| Error::AllocationFailed)?;
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn record_skip(&mut self, storage: usize) -> Result<()> {
        if self.storage_bytes() + size_of::<usize>() > storage {
            return Err(Error::InputQueueFull);
        }
        self.skipped
            .try_reserve(1)
            .map_err(|_| Error::AllocationFailed)?;
        self.skipped.push(self.bytes.len() + self.skipped.len());
        Ok(())
    }
}

// States 0..2, 3..4 and 5..7 of NAL_Parser::push_data, respectively.
// Hold up to two zeroes across calls until the next byte disambiguates them.
#[derive(Debug, Clone, Copy)]
enum Phase {
    Seeking(u8),
    Header,
    Payload(u8),
}

#[derive(Debug)]
struct Pending {
    unit: NalUnit,
    phase: Phase,
}

/// Incremental parser for one stream. Drain the completed queue with
/// [Self::pop] after each push to bound memory across many units.
#[derive(Debug)]
pub struct NalParser {
    pending: Option<Pending>,
    queue: VecDeque<NalUnit>,
    queued_bytes: usize,
    queued_storage: usize,
    max_storage: usize,
    max_units: usize,
    max_nal_size: usize,
    strict_headers: bool,
    end_of_frame: bool,
    end_of_stream: bool,
}

impl Default for NalParser {
    fn default() -> Self {
        Self::with_max_nal_size(DEFAULT_MAX_NAL_SIZE)
    }
}

impl NalParser {
    /// v1.1.3 applies max_NAL_size_bytes to each NAL independently.
    /// The C adapter has no separate quota for the number of units or
    /// their total bytes. VecDeque::try_reserve checks capacity before each
    /// enqueue. Keep payload and index accounting within addressable storage.
    #[doc(hidden)]
    pub fn for_c_api() -> Self {
        Self {
            max_storage: isize::MAX as usize,
            max_units: usize::MAX,
            ..Self::default()
        }
    }

    /// A zero limit disables the per-unit limit, following libde265.
    pub fn with_max_nal_size(max_nal_size: usize) -> Self {
        Self::with_limits(max_nal_size, MAX_PENDING_BYTES, MAX_PENDING_UNITS)
    }

    /// Use smaller budgets for streams whose size is known. Only the first
    /// argument treats zero as unlimited. Storage counts de-escaped bytes and
    /// skip indices, not allocator overhead or decoded pictures.
    pub fn with_limits(max_nal_size: usize, max_storage: usize, max_units: usize) -> Self {
        Self {
            pending: None,
            queue: VecDeque::new(),
            queued_bytes: 0,
            queued_storage: 0,
            max_storage: max_storage.min(MAX_PENDING_BYTES),
            max_units: max_units.min(MAX_PENDING_UNITS),
            max_nal_size,
            strict_headers: false,
            end_of_frame: false,
            end_of_stream: false,
        }
    }

    pub fn set_max_nal_size(&mut self, bytes: usize) {
        self.max_nal_size = bytes;
    }

    /// Before feeding a stream, opt into rejecting nonzero leading junk,
    /// incomplete NAL headers and forbidden header bits. The default follows
    /// libde265. This does not validate the payload or detect every truncation.
    pub fn set_strict_headers(&mut self, enabled: bool) {
        self.strict_headers = enabled;
    }

    fn check_header(&self, bytes: &[u8]) -> Result<()> {
        if self.strict_headers {
            if bytes[0] & 0x80 != 0 {
                return Err(Error::InvalidParameter("forbidden_zero_bit"));
            }
            if bytes[1] & 7 == 0 {
                return Err(Error::InvalidTemporalId);
            }
        }
        Ok(())
    }

    /// Includes any partially assembled unit, but not undecided zeroes.
    pub fn pending_bytes(&self) -> usize {
        self.queued_bytes + self.pending.as_ref().map_or(0, |p| p.unit.bytes.len())
    }

    /// Buffered payload and skip indices, excluding vector capacity slack.
    pub fn pending_storage_bytes(&self) -> usize {
        self.queued_storage + self.pending.as_ref().map_or(0, |p| p.unit.storage_bytes())
    }

    pub fn pending_units(&self) -> usize {
        self.queue.len() + usize::from(self.pending.is_some())
    }

    pub fn complete_units(&self) -> usize {
        self.queue.len()
    }
    pub fn is_end_of_frame(&self) -> bool {
        self.end_of_frame
    }

    /// Clear only the previous frame boundary. This lets a caller reject a
    /// size-limited NAL before borrowing its payload, as in libde265 v1.1.3.
    pub fn clear_end_of_frame(&mut self) {
        self.end_of_frame = false;
    }

    pub fn is_end_of_stream(&self) -> bool {
        self.end_of_stream
    }

    // At most one open unit. Recompute its allowance when a caller drains
    // the queue or a start code commits the previous unit in the same chunk.
    fn budget(&self) -> Result<Budget> {
        if self.queue.len() >= self.max_units {
            return Err(Error::InputQueueFull);
        }
        Ok(Budget {
            nal: self.max_nal_size,
            storage: self.max_storage - self.queued_storage,
        })
    }

    fn enqueue(&mut self, unit: NalUnit) -> Result<()> {
        self.queue
            .try_reserve(1)
            .map_err(|_| Error::AllocationFailed)?;
        self.queued_bytes += unit.bytes.len();
        self.queued_storage += unit.storage_bytes();
        self.queue.push_back(unit);
        Ok(())
    }

    /// Borrow a completed unit without consuming it. Index zero is the
    /// next unit returned by [Self::pop]. Excludes the open NAL.
    pub fn peek(&self, index: usize) -> Option<&NalUnit> {
        self.queue.get(index)
    }

    pub fn pop(&mut self) -> Option<NalUnit> {
        let unit = self.queue.pop_front()?;
        self.queued_bytes -= unit.bytes.len();
        self.queued_storage -= unit.storage_bytes();
        Some(unit)
    }

    /// Feed an arbitrary Annex B fragment. On error, an unfinished unit is
    /// discarded. Already queued units survive and the next push seeks a start code.
    pub fn push_data(&mut self, data: &[u8], tag: InputTag) -> Result<()> {
        self.end_of_frame = false;
        let mut budget = self.budget()?;
        let Pending {
            mut unit,
            mut phase,
        } = self.pending.take().unwrap_or_else(|| Pending {
            unit: NalUnit::new(tag),
            phase: Phase::Seeking(0),
        });

        // The caller can lower the cap between fragments. A split start
        // code may commit the old unit without appending another byte.
        if budget.nal != 0 && unit.bytes.len() > budget.nal {
            return Err(Error::NalTooLarge);
        }
        let mut rest = data;
        while !rest.is_empty() {
            // A payload run without zero bytes cannot contain a start
            // code or an emulation-prevention byte. Keep pending zeros
            // and header bytes on the byte-at-a-time state machine.
            if matches!(phase, Phase::Payload(0)) {
                let n = before_byte::<0>(rest);
                unit.append(&rest[..n], budget)?;
                rest = &rest[n..];
            }
            let Some((&byte, tail)) = rest.split_first() else {
                break;
            };
            rest = tail;
            phase = match (phase, byte) {
                (Phase::Seeking(2), 1) => Phase::Header,
                (Phase::Seeking(n), 0) => Phase::Seeking((n + 1).min(2)),
                (Phase::Seeking(_), _) if self.strict_headers => {
                    return Err(Error::InvalidParameter("nonzero Annex B prefix"));
                }
                (Phase::Seeking(_), _) => Phase::Seeking(0),
                (Phase::Header, _) => {
                    unit.append(&[byte], budget)?;
                    if unit.bytes.len() == 2 {
                        self.check_header(&unit.bytes)?;
                        Phase::Payload(0)
                    } else {
                        Phase::Header
                    }
                }
                (Phase::Payload(2), 1) => {
                    self.enqueue(unit)?;
                    budget = self.budget()?;
                    unit = NalUnit::new(tag);
                    Phase::Header
                }
                (Phase::Payload(2), 3) => {
                    unit.append(&[0, 0], budget)?;
                    unit.record_skip(budget.storage)?;
                    Phase::Payload(0)
                }
                (Phase::Payload(2), 0) => {
                    unit.append(&[0], budget)?;
                    Phase::Payload(2)
                }
                (Phase::Payload(n), 0) => Phase::Payload(n + 1),
                (Phase::Payload(n), _) => {
                    unit.append(&[0, 0, byte][2 - usize::from(n)..], budget)?;
                    Phase::Payload(0)
                }
            };
        }
        self.pending = Some(Pending { unit, phase });
        Ok(())
    }

    /// Submit one complete escaped unit including the header, without a start code.
    pub fn push_nal(&mut self, data: &[u8], tag: InputTag) -> Result<()> {
        if self.pending.is_some() {
            return Err(Error::MixedInput);
        }
        if data.len() < 2 {
            return Err(Error::ShortNal);
        }
        self.check_header(data)?;
        self.clear_end_of_frame();
        if self.max_nal_size != 0 && data.len() > self.max_nal_size {
            return Err(Error::NalTooLarge);
        }
        let budget = self.budget()?;
        if data.len() > budget.storage {
            return Err(Error::InputQueueFull);
        }
        let mut unit = NalUnit::new(tag);
        unit.bytes
            .try_reserve_exact(data.len())
            .map_err(|_| Error::AllocationFailed)?;
        // In a complete NAL only 00 00 03 can change the payload. Search
        // the original bytes so adjacent escape sequences never overlap.
        let mut copied = 0;
        let mut cursor = 2;
        while cursor < data.len() {
            cursor += before_byte::<3>(&data[cursor..]);
            if cursor == data.len() {
                break;
            }
            if data[cursor - 2..cursor] == [0, 0] {
                unit.bytes.extend_from_slice(&data[copied..cursor]);
                copied = cursor + 1;
                // Keep one byte charged for each unprocessed input byte.
                unit.record_skip(budget.storage - (data.len() - copied))?;
            }
            cursor += 1;
        }
        unit.bytes.extend_from_slice(&data[copied..]);
        self.enqueue(unit)
    }

    /// Commit any payload, including trailing zeroes. An incomplete header
    /// after a start code is dropped unless strict header checking is enabled.
    pub fn push_end_of_nal(&mut self) -> Result<()> {
        if let Some(Pending { mut unit, phase }) = self.pending.take() {
            match phase {
                Phase::Payload(n) => {
                    unit.append(&[0, 0][..usize::from(n)], self.budget()?)?;
                    self.enqueue(unit)?;
                }
                Phase::Header if self.strict_headers => return Err(Error::ShortNal),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn push_end_of_frame(&mut self) -> Result<()> {
        self.push_end_of_nal()?;
        self.end_of_frame = true;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.push_end_of_nal()?;
        self.end_of_stream = true;
        Ok(())
    }

    /// Forget queued data and end markers, retaining limits and header policy.
    pub fn reset(&mut self) {
        *self = Self {
            strict_headers: self.strict_headers,
            max_nal_size: self.max_nal_size,
            max_storage: self.max_storage,
            max_units: self.max_units,
            ..Self::default()
        };
    }
}

#[test]
fn queue_policy_survives_reset() {
    for (mut parser, storage, units) in [
        (NalParser::default(), MAX_PENDING_BYTES, MAX_PENDING_UNITS),
        (NalParser::with_limits(0, 4096, 7), 4096, 7),
        (
            NalParser::with_limits(0, usize::MAX, usize::MAX),
            MAX_PENDING_BYTES,
            MAX_PENDING_UNITS,
        ),
        (NalParser::for_c_api(), isize::MAX as usize, usize::MAX),
    ] {
        parser.set_max_nal_size(12345);
        parser.reset();
        assert_eq!(parser.max_storage, storage);
        assert_eq!(parser.max_units, units);
        assert_eq!(parser.max_nal_size, 12345);
        assert_eq!(parser.pending_storage_bytes(), 0);
    }
}
