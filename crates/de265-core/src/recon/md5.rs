// SPDX-License-Identifier: LGPL-3.0-or-later
// 2026-12-15: Rust adaptation of libde265 md5.cc for decoded picture verification.
/*
 * This is an OpenSSL-compatible implementation of the RSA Data Security, Inc.
 * MD5 Message-Digest Algorithm (RFC 1321).
 *
 * Homepage:
 * http://openwall.info/wiki/people/solar/software/public-domain-source-code/md5
 *
 * Author:
 * Alexander Peslyak, better known as Solar Designer <solar at openwall.com>
 *
 * This software was written by Alexander Peslyak in 2001.  No copyright is
 * claimed, and the software is hereby placed in the public domain.
 * In case this attempt to disclaim copyright and place the software in the
 * public domain is deemed null and void, then the software is
 * Copyright (c) 2001 Alexander Peslyak and it is hereby released to the
 * general public under the following terms:
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted.
 *
 * There's ABSOLUTELY NO WARRANTY, express or implied.
 *
 * (This is a heavily cut-down "BSD license".)
 *
 */

const K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];
const ROT: [[u32; 4]; 4] = [
    [7, 12, 17, 22],
    [5, 9, 14, 20],
    [4, 11, 16, 23],
    [6, 10, 15, 21],
];

fn compress(state: &mut [u32; 4], block: &[u8]) {
    let words: [u32; 16] = std::array::from_fn(|i| {
        u32::from_le_bytes(block[4 * i..4 * i + 4].try_into().expect("four bytes"))
    });
    let [mut a, mut b, mut c, mut d] = *state;
    for (i, k) in K.iter().enumerate() {
        let (f, g) = match i / 16 {
            0 => (d ^ (b & (c ^ d)), i),
            1 => (c ^ (d & (b ^ c)), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), 7 * i % 16),
        };
        let v = a.wrapping_add(f).wrapping_add(*k).wrapping_add(words[g]);
        [a, b, c, d] = [d, b.wrapping_add(v.rotate_left(ROT[i / 16][i % 4])), b, c];
    }
    for (dst, v) in state.iter_mut().zip([a, b, c, d]) {
        *dst = dst.wrapping_add(v);
    }
}

/// Hash a logical byte stream. Only blocks spanning segments and the
/// final padding need staging. Compress complete input blocks in place.
pub(super) fn digest<'a>(segments: impl IntoIterator<Item = &'a [u8]>) -> [u8; 16] {
    let mut state = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut tail = [0; 64];
    let mut used = 0usize;
    let mut bytes = 0u64;
    for mut data in segments {
        bytes = bytes.wrapping_add(data.len() as u64);
        if used != 0 {
            let take = (64 - used).min(data.len());
            tail[used..used + take].copy_from_slice(&data[..take]);
            used += take;
            if used < 64 {
                continue;
            }
            compress(&mut state, &tail);
            data = &data[take..];
        }
        let mut chunks = data.chunks_exact(64);
        for chunk in &mut chunks {
            compress(&mut state, chunk);
        }
        let rest = chunks.remainder();
        used = rest.len();
        tail[..used].copy_from_slice(rest);
    }
    tail[used] = 0x80;
    tail[used + 1..].fill(0);
    if used >= 56 {
        compress(&mut state, &tail);
        tail[..56].fill(0);
    }
    tail[56..].copy_from_slice(&bytes.wrapping_mul(8).to_le_bytes());
    compress(&mut state, &tail);
    let mut out = [0; 16];
    for (chunk, v) in out.chunks_exact_mut(4).zip(state) {
        chunk.copy_from_slice(&v.to_le_bytes());
    }
    out
}

#[test]
fn rfc_1321_vectors() {
    for (text, hex) in [
        ("", "d41d8cd98f00b204e9800998ecf8427e"),
        ("abc", "900150983cd24fb0d6963f7d28e17f72"),
        (
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            "d174ab98d277d9f5a5611c2c9f419d9f",
        ),
        (&"1234567890".repeat(8), "57edf4a22be3c955ac49da2e2107b67a"),
    ] {
        let bytes = digest([text.as_bytes()]);
        for (i, b) in bytes.iter().enumerate() {
            assert_eq!(*b, u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap());
        }
        for size in 1..=text.len() {
            assert_eq!(digest(text.as_bytes().chunks(size)), bytes);
        }
    }
}

#[test]
fn splits_at_block_and_padding_boundaries() {
    let input: [u8; 257] = std::array::from_fn(|i| i as u8);
    for len in [0, 55, 56, 63, 64, 65, 119, 120, 127, 128, 129, 257] {
        let stream = &input[..len];
        let whole = digest([stream]);
        for at in 0..=len {
            let (head, rest) = stream.split_at(at);
            assert_eq!(digest([head, &[], rest]), whole, "len {len}, split {at}");
        }
    }
}
