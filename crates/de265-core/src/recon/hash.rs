// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of sei.cc picture hashes for 8–16 bit planes.

use super::{md5, Picture, Plane};
use crate::{
    params::{HashKind, PictureHash},
    Error, Result,
};

// Coded rows include the conformance window margins but no stride padding.
// Samples are already stored in the little-endian byte order required by SEI.
fn coded_rows(plane: &Plane) -> impl Iterator<Item = &[u8]> {
    let bytes = plane.samples.bytes_per_sample();
    let width = plane.width * bytes;
    let stride = plane.stride * bytes;
    plane
        .samples
        .bytes
        .chunks_exact(stride.max(1))
        .take(plane.height)
        .map(move |row| &row[..width])
}

fn md5_sum(plane: &Plane) -> [u8; 16] {
    if plane.stride == plane.width {
        let len = plane.width * plane.height * plane.samples.bytes_per_sample();
        md5::digest([&plane.samples.bytes[..len]])
    } else {
        md5::digest(coded_rows(plane))
    }
}

fn crc(plane: &Plane) -> u16 {
    // Shift the two zero bytes through the initial state before the
    // parallel update. Equivalent to appending 16 zeros in the bit loop.
    let mut crc = 0xffffu16;
    for row in std::iter::once(&[0, 0][..]).chain(coded_rows(plane)) {
        for &byte in row {
            let s = u16::from(byte) ^ (crc >> 8);
            let t = s ^ (s >> 4);
            crc = (crc << 8) ^ t ^ (t << 5) ^ (t << 12);
        }
    }
    crc
}

fn checksum(plane: &Plane) -> u32 {
    let mut sum = 0u32;
    let bytes = plane.samples.bytes_per_sample();
    for (y, row) in coded_rows(plane).enumerate() {
        for (x, sample) in row.chunks_exact(bytes).enumerate() {
            // Both bytes use the same sample coordinates.
            let mask = (x ^ y ^ (x >> 8) ^ (y >> 8)) as u8;
            for &v in sample {
                sum = sum.wrapping_add(u32::from(v ^ mask));
            }
        }
    }
    sum
}

impl Picture {
    /// The SEI covers the coded rectangle after filtering, before cropping.
    pub(super) fn verify(&self, hash: &PictureHash) -> Result<()> {
        if hash.digests.len() != if self.planes[1].width == 0 { 1 } else { 3 } {
            return Err(Error::InvalidParameter("decoded_picture_hash size"));
        }
        for (i, (plane, expected)) in self.planes.iter().zip(&hash.digests).enumerate() {
            let ok = match hash.kind {
                HashKind::Md5 => md5_sum(plane) == expected.as_slice(),
                HashKind::Crc => crc(plane).to_be_bytes() == expected.as_slice(),
                HashKind::Checksum => checksum(plane).to_be_bytes() == expected.as_slice(),
            };
            if !ok {
                return Err(Error::HashMismatch(["Y", "Cb", "Cr"][i]));
            }
        }
        Ok(())
    }
}

#[test]
fn picture_hashes_exclude_alignment_bytes_and_guard() {
    // Golden values from dense rows with RFC 1321 MD5, bitwise CRC-16
    // (polynomial 0x1021, 16 trailing zeros), and sample-coordinate XOR.
    for (width, height, depth, md5, expected_crc, expected_sum) in [
        (
            24,
            5,
            8,
            0xeb0f7691_8793b2a1_a5e61c88_050a0a54u128,
            0x9879,
            15536,
        ),
        (
            68,
            9,
            10,
            0xa8484922_f88a1a60_335745c5_93ac7f03,
            0x55a7,
            98871,
        ),
        (
            32,
            4,
            16,
            0xaddf6abd_e3767468_c3f79b0b_2b70a08d,
            0x4fe0,
            17826,
        ),
    ] {
        let mut plane = Plane::new(width, height, depth).unwrap();
        let stride = plane.stride;
        assert_eq!(stride, width.next_multiple_of(16));
        plane.samples.bytes.extend_from_slice(&[0; 16]);
        for sentinel in [0xa5, 0x5a] {
            plane.samples.bytes.fill(sentinel);
            for y in 0..height {
                for x in 0..width {
                    let value = (x * 157 + y * 1031 + 181) & ((1 << depth) - 1);
                    plane.samples.set(y * stride + x, value as i32);
                }
            }
            assert_eq!(u128::from_be_bytes(md5_sum(&plane)), md5);
            assert_eq!(crc(&plane), expected_crc);
            assert_eq!(checksum(&plane), expected_sum);
        }
    }
}
