// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of libde265 v1.1.3 sei.cc message and hash parsing.

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashKind {
    Md5,
    Crc,
    Checksum,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PictureHash {
    pub kind: HashKind,
    /// One digest for monochrome or three in Y, Cb, Cr order.
    pub digests: Vec<Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SeiMessage {
    pub payload_type: u16,
    pub payload_size: u32,
    pub picture_hash: Option<PictureHash>,
}

fn read_extended(data: &mut &[u8]) -> Result<u32> {
    let mut value = 0u32;
    loop {
        let (&byte, rest) = data.split_first().ok_or(Error::Truncated)?;
        *data = rest;
        value = value
            .checked_add(u32::from(byte))
            .ok_or(Error::InvalidParameter("SEI length"))?;
        if byte != 255 {
            return Ok(value);
        }
    }
}

fn read_hash(payload: &[u8], components: Option<usize>) -> Result<PictureHash> {
    let (&tag, bytes) = payload.split_first().ok_or(Error::Truncated)?;
    let (kind, len) = match tag {
        0 => (HashKind::Md5, 16),
        1 => (HashKind::Crc, 2),
        2 => (HashKind::Checksum, 4),
        _ => return Err(Error::InvalidParameter("hash_type")),
    };
    if !(bytes.len() == len || bytes.len() == 3 * len)
        || components.is_some_and(|n| bytes.len() != n * len)
    {
        return Err(Error::InvalidParameter("decoded_picture_hash size"));
    }
    Ok(PictureHash {
        kind,
        digests: bytes.chunks_exact(len).map(<[u8]>::to_vec).collect(),
    })
}

pub(super) fn read_messages(
    rbsp: &[u8],
    components: Option<usize>,
    first_only: bool,
) -> Result<Vec<SeiMessage>> {
    let end = rbsp
        .iter()
        .rposition(|&v| v != 0)
        .ok_or(Error::InvalidTrailingBits)?;
    if rbsp[end] != 0x80 || end == 0 {
        return Err(Error::InvalidTrailingBits);
    }
    let mut data = &rbsp[..end];
    let mut result = Vec::new();
    while !data.is_empty() {
        let payload_type = u16::try_from(read_extended(&mut data)?)
            .map_err(|_| Error::InvalidParameter("SEI type"))?;
        let payload_size = read_extended(&mut data)?;
        let (payload, rest) = data
            .split_at_checked(payload_size as usize)
            .ok_or(Error::Truncated)?;
        data = rest;
        let picture_hash = if payload_type == 132 {
            Some(read_hash(payload, components)?)
        } else {
            None
        };
        result.try_reserve(1).map_err(|_| Error::AllocationFailed)?;
        result.push(SeiMessage {
            payload_type,
            payload_size,
            picture_hash,
        });
        // v1.1.3 read_sei_NAL calls read_sei once. In particular, a later
        // message is not a separate suffix entry or another hash to check.
        // Native metadata inspection still returns every message.
        if first_only {
            break;
        }
    }
    Ok(result)
}
