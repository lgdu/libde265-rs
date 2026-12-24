// SPDX-License-Identifier: LGPL-3.0-or-later
// 2026-12-15: x86-64 kernels for the Rust reconstruction code.
//! Compile the same integer kernels for four or eight 32-bit lanes.
macro_rules! halves {
    (sse41, $v:expr) => {
        ($v, $v)
    };
    (avx2, $v:expr) => {
        (
            _mm256_castsi256_si128($v),
            _mm256_extracti128_si256::<1>($v),
        )
    };
}

macro_rules! kernels {
    ($name:ident, $feature:literal, $lanes:literal) => {
        #[target_feature(enable = $feature)]
        pub(crate) unsafe fn motion_rows<const N: usize>(
            src: &[u8],
            stride: usize,
            depth: u8,
            dst: &mut [i32],
            width: usize,
            taps: Option<&[i32; N]>,
        ) -> bool {
            let b = if depth == 8 { 1 } else { 2 };
            let shift = (depth - 8).min(4);
            // SAFETY: motion_rows checked every source span and the lane
            // multiple. All loads/stores are unaligned, with no row overread.
            unsafe {
                if let Some(taps) = taps {
                    // Each signed multiply-add sums two adjacent taps. A
                    // second load shifted by one sample gives the odd lanes.
                    let weights: [_; 4] = std::array::from_fn(|i| {
                        let j = 2 * i % N;
                        splat((taps[j] & 0xffff) | (taps[j + 1] << 16))
                    });
                    let shift = _mm_cvtsi32_si128(i32::from(shift));
                    for (y, row) in dst.chunks_exact_mut(width).enumerate() {
                        let base = src.as_ptr().add(y * stride * b);
                        let read = |x| {
                            let p = base.add(x * b);
                            if b == 1 {
                                expand(short_load(p.cast()))
                            } else {
                                load(p.cast())
                            }
                        };
                        for (i, d) in row.chunks_exact_mut(2 * $lanes).enumerate() {
                            let mut even = zero();
                            let mut odd = zero();
                            for (j, &weight) in weights[..N / 2].iter().enumerate() {
                                let x = 2 * (i * $lanes + j);
                                even = add(even, madd(read(x), weight));
                                odd = add(odd, madd(read(x + 1), weight));
                            }
                            let (even, odd) = (sra(even, shift), sra(odd, shift));
                            let (lo, hi) = interleave(even, odd);
                            store(d.as_mut_ptr().cast(), lo);
                            store(d.as_mut_ptr().add($lanes).cast(), hi);
                        }
                    }
                } else {
                    let shift = _mm_cvtsi32_si128(i32::from(6 - shift));
                    for (y, row) in dst.chunks_exact_mut(width).enumerate() {
                        let base = src.as_ptr().add(y * stride * b);
                        for (i, d) in row.chunks_exact_mut($lanes).enumerate() {
                            let p = base.add(i * $lanes * b);
                            let v = if b == 1 {
                                from_bytes(byte_load(p.cast()))
                            } else {
                                from_words(short_load(p.cast()))
                            };
                            store(d.as_mut_ptr().cast(), shl(v, shift));
                        }
                    }
                }
            }
            true
        }

        #[target_feature(enable = $feature)]
        pub(crate) unsafe fn fir<const N: usize>(
            src: &[i32],
            dst: &mut [i32],
            stride: usize,
            taps: &[i32; N],
            shift: u8,
        ) -> bool {
            // SAFETY: Kernels::fir ensures whole vectors and at least
            // dst.len() + (N-1)*stride source samples, without overflow.
            // The two slices cannot alias. No aligned loads are required.
            unsafe {
                let weights = taps.map(|x| splat(x));
                let shift = _mm_cvtsi32_si128(i32::from(shift));
                for (i, out) in dst.chunks_exact_mut($lanes).enumerate() {
                    let mut sum = zero();
                    for (j, w) in weights.iter().enumerate() {
                        let p = src
                            .as_ptr()
                            .add((i * $lanes).wrapping_add(j.wrapping_mul(stride)));
                        sum = add(sum, mul(*w, load(p.cast())));
                    }
                    store(out.as_mut_ptr().cast(), sra(sum, shift));
                }
            }
            true
        }

        #[target_feature(enable = $feature)]
        pub(crate) unsafe fn sao(
            src: &[u8],
            dst: &mut [u8],
            start: usize,
            depth: u8,
            mode: crate::Sao,
            offsets: [i16; 4],
        ) -> bool {
            const LANES: usize = $lanes * 2;
            let b = if depth == 8 { 1 } else { 2 };
            let Some(last) = (dst.len() / b).checked_sub(LANES) else {
                return false;
            };
            // SAFETY: Kernels::sao checked the CPU, the destination
            // length and both neighbours. Each load/store accesses
            // exactly LANES samples, including on the overlapping tail.
            unsafe {
                let samples = |i: usize| {
                    let p = src.as_ptr().add(i * b);
                    if b == 1 {
                        expand(short_load(p.cast()))
                    } else {
                        load(p.cast())
                    }
                };
                let ceiling = word(((1i32 << depth) - 1) as i16);
                let shift = _mm_cvtsi32_si128(i32::from(depth - 5));
                let mut x = 0;
                loop {
                    let pos = start + x;
                    let v = samples(pos);
                    let (class, codes) = match mode {
                        crate::Sao::Band(pos) => {
                            let band = sub(shr(v, shift), word(i16::from(pos)));
                            (and(band, word(31)), [0, 1, 2, 3])
                        }
                        crate::Sao::Edge(step) => {
                            // gt produces -1 for true. Subtracting the
                            // masks gives the signed difference class.
                            let sign = |u| sub(gt(u, v), gt(v, u));
                            (
                                plus(sign(samples(pos - step)), sign(samples(pos + step))),
                                [-2, -1, 1, 2],
                            )
                        }
                    };
                    let mut delta = zero();
                    for j in 0..4 {
                        let mask = eq(class, word(codes[j]));
                        delta = or(delta, and(mask, word(offsets[j])));
                    }
                    let result = min(ceiling, max(zero(), sat(v, delta)));
                    let p = dst.as_mut_ptr().add(x * b);
                    if b == 1 {
                        let (lo, hi) = halves!($name, result);
                        short_store(p.cast(), _mm_packus_epi16(lo, hi));
                    } else {
                        store(p.cast(), result);
                    }
                    // The source stays unchanged when processing the tail twice.
                    if x == last {
                        break;
                    }
                    x = (x + LANES).min(last);
                }
            }
            true
        }

        transforms!($feature, $lanes);
    };
}

pub(super) mod sse41 {
    use std::arch::x86_64::{
        _mm_add_epi16 as plus, _mm_add_epi32 as add, _mm_adds_epi16 as sat, _mm_and_si128 as and,
        _mm_cmpeq_epi16 as eq, _mm_cmpgt_epi16 as gt, _mm_cvtepu16_epi32 as from_words,
        _mm_cvtepu8_epi16 as expand, _mm_cvtepu8_epi32 as from_bytes,
        _mm_loadl_epi64 as short_load, _mm_loadu_si128 as load, _mm_loadu_si32 as byte_load,
        _mm_madd_epi16 as madd, _mm_max_epi16 as max, _mm_min_epi16 as min, _mm_mullo_epi32 as mul,
        _mm_or_si128 as or, _mm_set1_epi16 as word, _mm_set1_epi32 as splat,
        _mm_setzero_si128 as zero, _mm_sll_epi32 as shl, _mm_sra_epi32 as sra,
        _mm_srl_epi16 as shr, _mm_storel_epi64 as short_store, _mm_storeu_si128 as store,
        _mm_sub_epi16 as sub, *,
    };
    #[target_feature(enable = "sse4.1")]
    unsafe fn interleave(a: __m128i, b: __m128i) -> (__m128i, __m128i) {
        // SAFETY: the target feature guarantees SSE2.
        #[allow(unused_unsafe)]
        unsafe {
            (_mm_unpacklo_epi32(a, b), _mm_unpackhi_epi32(a, b))
        }
    }
    kernels!(sse41, "sse4.1", 4);
}

pub(super) mod avx2 {
    use std::arch::x86_64::{
        _mm256_add_epi16 as plus, _mm256_add_epi32 as add, _mm256_adds_epi16 as sat,
        _mm256_and_si256 as and, _mm256_cmpeq_epi16 as eq, _mm256_cmpgt_epi16 as gt,
        _mm256_cvtepu16_epi32 as from_words, _mm256_cvtepu8_epi16 as expand,
        _mm256_cvtepu8_epi32 as from_bytes, _mm256_loadu_si256 as load, _mm256_madd_epi16 as madd,
        _mm256_max_epi16 as max, _mm256_min_epi16 as min, _mm256_mullo_epi32 as mul,
        _mm256_or_si256 as or, _mm256_set1_epi16 as word, _mm256_set1_epi32 as splat,
        _mm256_setzero_si256 as zero, _mm256_sll_epi32 as shl, _mm256_sra_epi32 as sra,
        _mm256_srl_epi16 as shr, _mm256_storeu_si256 as store, _mm256_sub_epi16 as sub,
        _mm_loadl_epi64 as byte_load, _mm_loadu_si128 as short_load,
        _mm_storeu_si128 as short_store, *,
    };
    #[target_feature(enable = "avx2")]
    unsafe fn interleave(a: __m256i, b: __m256i) -> (__m256i, __m256i) {
        // SAFETY: unpack operates within 128-bit halves. Reorder those
        // halves to obtain two contiguous vectors of eight samples.
        #[allow(unused_unsafe)]
        unsafe {
            let (lo, hi) = (_mm256_unpacklo_epi32(a, b), _mm256_unpackhi_epi32(a, b));
            (
                _mm256_permute2x128_si256::<0x20>(lo, hi),
                _mm256_permute2x128_si256::<0x31>(lo, hi),
            )
        }
    }
    kernels!(avx2, "avx2", 8);
}

// Four lines at a time. For a vertical edge, transpose two 4x4 blocks
// before and after filtering. Both orientations use the same equations.
use std::arch::x86_64::*;

#[inline]
#[target_feature(enable = "sse4.1")]
unsafe fn transpose([a, b, c, d]: [__m128i; 4]) -> [__m128i; 4] {
    // SAFETY: only SSE2 register operations under SSE4.1 dispatch.
    #[allow(unused_unsafe)]
    unsafe {
        let ab = _mm_unpacklo_epi32(a, b);
        let cd = _mm_unpacklo_epi32(c, d);
        let ef = _mm_unpackhi_epi32(a, b);
        let gh = _mm_unpackhi_epi32(c, d);
        [
            _mm_unpacklo_epi64(ab, cd),
            _mm_unpackhi_epi64(ab, cd),
            _mm_unpacklo_epi64(ef, gh),
            _mm_unpackhi_epi64(ef, gh),
        ]
    }
}

#[target_feature(enable = "sse4.1")]
pub(super) unsafe fn luma(
    data: &mut [u8],
    depth: u8,
    base: usize,
    stride: usize,
    vertical: bool,
    beta: i32,
    tc: i32,
) {
    // SAFETY: the caller checked all eight samples across four lines.
    // Select the load size and orientation once, outside the eight reads.
    unsafe {
        match (vertical, depth == 8) {
            (true, true) => filter_luma::<true, true>(data, depth, base, stride, beta, tc),
            (true, false) => filter_luma::<true, false>(data, depth, base, stride, beta, tc),
            (false, true) => filter_luma::<false, true>(data, depth, base, stride, beta, tc),
            (false, false) => filter_luma::<false, false>(data, depth, base, stride, beta, tc),
        }
    }
}

#[target_feature(enable = "sse4.1")]
unsafe fn filter_luma<const VERTICAL: bool, const BYTE: bool>(
    data: &mut [u8],
    depth: u8,
    base: usize,
    stride: usize,
    beta: i32,
    tc: i32,
) {
    // SAFETY: checked rectangle of 4x8 or 8x4. Read all samples before
    // writing. The 32-bit equations include 16-bit depths without overflow.
    unsafe {
        let at = |i: usize| {
            if VERTICAL {
                base.wrapping_add((i % 4).wrapping_mul(stride))
                    .wrapping_add(i / 4 * 4)
            } else {
                base.wrapping_add(i.wrapping_mul(stride))
            }
        };
        let read = |i| {
            let p = at(i);
            if BYTE {
                _mm_cvtepu8_epi32(_mm_loadu_si32(data.as_ptr().add(p)))
            } else {
                _mm_cvtepu16_epi32(_mm_loadl_epi64(
                    data.as_ptr().add(2usize.wrapping_mul(p)).cast(),
                ))
            }
        };
        let orient = |v| if VERTICAL { transpose(v) } else { v };
        let [p3, p2, p1, p0] = orient([read(0), read(1), read(2), read(3)]);
        let [q0, q1, q2, q3] = orient([read(4), read(5), read(6), read(7)]);
        let add = _mm_add_epi32;
        let sub = _mm_sub_epi32;
        let abs = _mm_abs_epi32;
        let splat = _mm_set1_epi32;
        let twice = |a| add(a, a);
        let ends = |v| _mm_cvtsi128_si32(v) + _mm_extract_epi32::<3>(v);
        let dp = abs(sub(add(p2, p0), twice(p1)));
        let dq = abs(sub(add(q2, q0), twice(q1)));
        if ends(add(dp, dq)) >= beta {
            return;
        }
        let below = |v, t| _mm_cmpgt_epi32(splat(t), v);
        let smooth = _mm_and_si128(
            below(twice(add(dp, dq)), beta >> 2),
            _mm_and_si128(
                below(add(abs(sub(p3, p0)), abs(sub(q3, q0))), beta >> 3),
                below(abs(sub(p0, q0)), (5 * tc + 1) >> 1),
            ),
        );
        let mut l = [p3, p2, p1, p0];
        let mut r = [q0, q1, q2, q3];
        // Only the first and last of the four lines decide the strength.
        if _mm_movemask_ps(_mm_castsi128_ps(smooth)) & 9 == 9 {
            let strong = |a, b, c, d, e, f| {
                let clip = |v, orig| {
                    _mm_max_epi32(
                        sub(orig, splat(2 * tc)),
                        _mm_min_epi32(v, add(orig, splat(2 * tc))),
                    )
                };
                let avg8 = |v| _mm_srai_epi32::<3>(add(v, splat(4)));
                let ab = add(a, b);
                [
                    clip(avg8(add(add(c, f), twice(add(ab, e)))), a),
                    clip(_mm_srai_epi32::<2>(add(add(ab, add(c, e)), splat(2))), b),
                    clip(avg8(add(add(ab, add(c, e)), twice(add(c, d)))), c),
                ]
            };
            [l[3], l[2], l[1]] = strong(p0, p1, p2, p3, q0, q1);
            [r[0], r[1], r[2]] = strong(q0, q1, q2, q3, p0, p1);
        } else {
            let limit = (beta + (beta >> 1)) >> 3;
            [l[2], l[3], r[0], r[1]] = weak_values(
                [p2, p1, p0, q0, q1, q2],
                tc,
                [ends(dp) < limit, ends(dq) < limit],
            );
        }
        if BYTE && VERTICAL {
            // Saturate each four-column half, then transpose its bytes.
            // Joining the two halves restores the original eight bytes
            // per row, including the untouched outer samples.
            let pack = |[a, b, c, d]: [__m128i; 4]| {
                let lo = _mm_packus_epi32(a, b);
                let hi = _mm_packus_epi32(c, d);
                _mm_shuffle_epi8(
                    _mm_packus_epi16(lo, hi),
                    _mm_setr_epi8(0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15),
                )
            };
            let (left, right) = (pack(l), pack(r));
            let mut pair = |i, rows| {
                _mm_storel_epi64(data.as_mut_ptr().add(at(i)).cast(), rows);
                _mm_storel_epi64(
                    data.as_mut_ptr().add(at(i + 1)).cast(),
                    _mm_srli_si128::<8>(rows),
                );
            };
            pair(0, _mm_unpacklo_epi32(left, right));
            pair(2, _mm_unpackhi_epi32(left, right));
            return;
        }
        let mut write = |i, v| {
            let p = at(i);
            let v = if BYTE {
                v
            } else {
                _mm_min_epi32(v, splat((1 << depth) - 1))
            };
            let words = _mm_packus_epi32(v, v);
            if BYTE {
                _mm_storeu_si32(data.as_mut_ptr().add(p), _mm_packus_epi16(words, words));
            } else {
                _mm_storel_epi64(data.as_mut_ptr().add(2usize.wrapping_mul(p)).cast(), words);
            }
        };
        if !VERTICAL {
            // Horizontal p3 and q3 are never changed.
            for i in 1..=3 {
                write(i, l[i]);
                write(7 - i, r[3 - i]);
            }
            return;
        }
        for (i, v) in orient(l).into_iter().enumerate() {
            write(i, v);
        }
        for (i, v) in orient(r).into_iter().enumerate() {
            write(i + 4, v);
        }
    }
}

#[inline]
#[target_feature(enable = "sse4.1")]
unsafe fn weak_values(
    [p2, p1, p0, q0, q1, q2]: [__m128i; 6],
    tc: i32,
    second: [bool; 2],
) -> [__m128i; 4] {
    // SAFETY: SSE4.1 register arithmetic only.
    #[allow(unused_unsafe)]
    unsafe {
        let nine = _mm_mullo_epi32(_mm_sub_epi32(q0, p0), _mm_set1_epi32(9));
        let three = _mm_mullo_epi32(_mm_sub_epi32(q1, p1), _mm_set1_epi32(3));
        let delta =
            _mm_srai_epi32::<4>(_mm_add_epi32(_mm_sub_epi32(nine, three), _mm_set1_epi32(8)));
        let mask = _mm_cmpgt_epi32(_mm_set1_epi32(10 * tc), _mm_abs_epi32(delta));
        let clip = |v, limit: i32| {
            _mm_max_epi32(
                _mm_set1_epi32(-limit),
                _mm_min_epi32(v, _mm_set1_epi32(limit)),
            )
        };
        let d = _mm_and_si128(mask, clip(delta, tc));
        let adjust = |a, b, c, d| {
            let avg = _mm_srai_epi32::<1>(_mm_add_epi32(_mm_add_epi32(a, c), _mm_set1_epi32(1)));
            let diff = _mm_srai_epi32::<1>(_mm_add_epi32(_mm_sub_epi32(avg, b), d));
            _mm_add_epi32(b, _mm_and_si128(mask, clip(diff, tc >> 1)))
        };

        [
            if second[0] { adjust(p0, p1, p2, d) } else { p1 },
            _mm_add_epi32(p0, d),
            _mm_sub_epi32(q0, d),
            if second[1] {
                adjust(q0, q1, q2, _mm_sub_epi32(_mm_setzero_si128(), d))
            } else {
                q1
            },
        ]
    }
}

// A horizontal deblocking edge is exactly four columns, even on AVX2.
#[target_feature(enable = "sse4.1")]
pub(super) unsafe fn weak_luma(
    data: &mut [u8],
    depth: u8,
    start: usize,
    stride: usize,
    tc: i32,
    second: [bool; 2],
) {
    use std::arch::x86_64::*;
    // SAFETY: the caller checked the 6 rows of 4 consecutive samples.
    // Finish all six reads before writing any of the middle four rows.
    unsafe {
        let byte = depth == 8;
        let read = |i: usize| {
            if byte {
                _mm_cvtepu8_epi32(_mm_loadu_si32(data.as_ptr().add(i)))
            } else {
                _mm_cvtepu16_epi32(_mm_loadl_epi64(data.as_ptr().add(i * 2).cast()))
            }
        };
        let samples = std::array::from_fn(|k| read(start - 3 * stride + k * stride));
        let [p1, p0, q0, q1] = weak_values(samples, tc, second);
        let mut write = |i: usize, v| {
            let v = _mm_min_epi32(v, _mm_set1_epi32((1 << depth) - 1));
            let words = _mm_packus_epi32(v, v);
            if byte {
                _mm_storeu_si32(data.as_mut_ptr().add(i), _mm_packus_epi16(words, words));
            } else {
                _mm_storel_epi64(data.as_mut_ptr().add(i * 2).cast(), words);
            }
        };

        write(start - stride, p0);
        write(start, q0);
        if second[0] {
            write(start - 2 * stride, p1);
        }
        if second[1] {
            write(start + stride, q1);
        }
    }
}

#[target_feature(enable = "sse4.1")]
pub(super) unsafe fn chroma8(data: &mut [u8], base: usize, stride: usize, vertical: bool, tc: i32) {
    // SAFETY: caller verified all four complete rows and the 8-bit tc range.
    unsafe {
        let rows = [0, 1, 2, 3].map(|i: usize| {
            data.as_mut_ptr()
                .add(base.wrapping_add(i.wrapping_mul(stride)))
        });
        let clip = |sum| {
            let d = _mm_srai_epi16::<3>(_mm_add_epi16(sum, _mm_set1_epi16(4)));
            _mm_min_epi16(
                _mm_set1_epi16(tc as i16),
                _mm_max_epi16(_mm_set1_epi16(-tc as i16), d),
            )
        };
        if vertical {
            // A row holds [p1,p0,q0,q1]. Two adjacent dot products
            // followed by a horizontal add give 4*(q0-p0) + p1-q1.
            let [a, b, c, d] = rows.map(|p| _mm_loadu_si32(p));
            let pixels = _mm_unpacklo_epi64(_mm_unpacklo_epi32(a, b), _mm_unpacklo_epi32(c, d));
            let pairs =
                _mm_maddubs_epi16(pixels, _mm_set1_epi32(i32::from_le_bytes([1, 252, 4, 255])));
            let delta = clip(_mm_hadd_epi16(pairs, pairs));
            let changes = _mm_unpacklo_epi16(delta, _mm_sub_epi16(_mm_setzero_si128(), delta));
            // Delta fits in one signed byte. Preserve p1 and q1.
            let bias = _mm_set1_epi8(-128);
            let offsets = _mm_shuffle_epi8(
                changes,
                _mm_setr_epi8(-1, 0, 2, -1, -1, 4, 6, -1, -1, 8, 10, -1, -1, 12, 14, -1),
            );
            let out = _mm_xor_si128(bias, _mm_adds_epi8(_mm_xor_si128(bias, pixels), offsets));
            _mm_storeu_si32(rows[0], out);
            _mm_storeu_si32(rows[1], _mm_srli_si128::<4>(out));
            _mm_storeu_si32(rows[2], _mm_srli_si128::<8>(out));
            _mm_storeu_si32(rows[3], _mm_srli_si128::<12>(out));
        } else {
            let [p1, p, q, q1] = rows.map(|p| _mm_cvtepu8_epi16(_mm_loadu_si32(p)));
            let delta = clip(_mm_add_epi16(
                _mm_slli_epi16::<2>(_mm_sub_epi16(q, p)),
                _mm_sub_epi16(p1, q1),
            ));
            let out = _mm_packus_epi16(_mm_add_epi16(p, delta), _mm_sub_epi16(q, delta));
            _mm_storeu_si32(rows[1], out);
            _mm_storeu_si32(rows[2], _mm_srli_si128::<8>(out));
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn sao_block(
    src: &[u8],
    dst: &mut [u8],
    start: usize,
    depth: u8,
    [stride, width, height]: [usize; 3],
    mode: crate::Sao,
    [a, b, c, d]: [i8; 4],
) {
    // SAFETY: the wrapper checked both rectangles, including any neighbours.
    // Even the last, potentially overlapping vector fits the selected row.
    unsafe {
        let bias = _mm256_set1_epi8(-128);
        let table = _mm256_broadcastsi128_si256(match mode {
            crate::Sao::Band(_) => _mm_setr_epi8(a, b, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
            crate::Sao::Edge(_) => _mm_setr_epi8(a, b, 0, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
        });
        if depth > 8 {
            let ceiling = _mm256_set1_epi16(((1i32 << depth) - 1) as i16);
            let shift = _mm_cvtsi32_si128(i32::from(depth - 5));
            let last = width - 16;
            for y in 0..height {
                // All offsets below are in 16-bit samples. Unaligned
                // loads and stores also support odd byte addresses.
                let row = y.wrapping_mul(stride);
                let pixels = src.as_ptr().cast::<u16>().add(start.wrapping_add(row));
                let out = dst.as_mut_ptr().cast::<u16>().add(row);
                let mut x = 0;
                loop {
                    let p = pixels.add(x);
                    let v = _mm256_loadu_si256(p.cast());
                    let class = match mode {
                        crate::Sao::Band(pos) => {
                            let band = _mm256_sub_epi16(
                                _mm256_srl_epi16(v, shift),
                                _mm256_set1_epi16(i16::from(pos)),
                            );
                            _mm256_min_epu16(
                                _mm256_and_si256(band, _mm256_set1_epi16(31)),
                                _mm256_set1_epi16(4),
                            )
                        }
                        crate::Sao::Edge(step) => {
                            let sign = |q| {
                                let u = _mm256_loadu_si256(q);
                                _mm256_sub_epi16(_mm256_cmpgt_epi16(u, v), _mm256_cmpgt_epi16(v, u))
                            };
                            _mm256_add_epi16(
                                _mm256_set1_epi16(2),
                                _mm256_add_epi16(
                                    sign(p.sub(step).cast()),
                                    sign(p.add(step).cast()),
                                ),
                            )
                        }
                    };
                    // Look up the offset in each high byte, then sign
                    // extend the byte to its lane before saturating.
                    let lookup = _mm256_shuffle_epi8(table, _mm256_slli_epi16::<8>(class));
                    let delta = _mm256_srai_epi16::<8>(lookup);
                    let sum = _mm256_adds_epi16(v, delta);
                    let result =
                        _mm256_min_epi16(ceiling, _mm256_max_epi16(_mm256_setzero_si256(), sum));
                    _mm256_storeu_si256(out.add(x).cast(), result);
                    if x == last {
                        break;
                    }
                    x = (x + 16).min(last);
                }
            }
            return;
        }
        let last = width - 32;
        for y in 0..height {
            let row = y.wrapping_mul(stride);
            let pixels = src.as_ptr().add(start.wrapping_add(row));
            let out = dst.as_mut_ptr().add(row);
            let mut x = 0;
            loop {
                let p = pixels.add(x);
                let raw = _mm256_loadu_si256(p.cast());
                // Sign-bias the unsigned sample so comparison and saturating
                // addition can both stay in signed byte lanes.
                let v = _mm256_xor_si256(raw, bias);
                let class = match mode {
                    crate::Sao::Band(pos) => {
                        let diff =
                            _mm256_sub_epi8(raw, _mm256_set1_epi8(pos.wrapping_mul(8) as i8));
                        let band =
                            _mm256_and_si256(_mm256_srli_epi16::<3>(diff), _mm256_set1_epi8(31));
                        // All unused bands index the same zero entry.
                        _mm256_min_epu8(band, _mm256_set1_epi8(4))
                    }
                    crate::Sao::Edge(step) => {
                        let sign = |q| {
                            let u = _mm256_xor_si256(_mm256_loadu_si256(q), bias);
                            _mm256_sub_epi8(_mm256_cmpgt_epi8(u, v), _mm256_cmpgt_epi8(v, u))
                        };
                        _mm256_add_epi8(
                            _mm256_set1_epi8(2),
                            _mm256_add_epi8(sign(p.sub(step).cast()), sign(p.add(step).cast())),
                        )
                    }
                };
                let delta = _mm256_shuffle_epi8(table, class);
                let result = _mm256_xor_si256(bias, _mm256_adds_epi8(v, delta));
                _mm256_storeu_si256(out.add(x).cast(), result);
                if x == last {
                    break;
                }
                x = (x + 32).min(last);
            }
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn planar8<const N: usize>(
    border: &[i32],
    res: &[i32],
    dst: &mut [u8],
    stride: usize,
) {
    // SAFETY: N is 8, 16 or 32. The caller has checked all N rows of residual
    // and output, and the border spans both full edges and their extensions.
    unsafe {
        let pack = |p: *const i32| {
            let r = p.cast::<__m256i>();
            _mm256_packs_epi32(_mm256_loadu_si256(r), _mm256_loadu_si256(r.add(1)))
        };
        let br = border.as_ptr();
        let left = br.add(2 * N - 1);
        let top = br.add(2 * N + 1);
        if N == 8 {
            // A row is exactly eight i32s. Narrow the top edge once,
            // then advance the vertical interpolation one row at a time.
            // At most 16 * 255 + 8 fits in a positive signed 16-bit lane.
            let pack_row = |p: *const i32| {
                let v = _mm256_loadu_si256(p.cast());
                _mm_packs_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v))
            };
            let above = pack_row(top);
            let step = _mm_sub_epi16(_mm_set1_epi16(*left.sub(8) as i16), above);
            let w = _mm_setr_epi16(1, 2, 3, 4, 5, 6, 7, 8);
            let eight = _mm_set1_epi16(8);
            let right = _mm_set1_epi16(*top.add(8) as i16);
            let weight = _mm_sub_epi16(eight, w);
            let mut base = _mm_add_epi16(
                _mm_add_epi16(_mm_slli_epi16::<3>(above), eight),
                _mm_mullo_epi16(w, right),
            );
            for y in 0..8 {
                base = _mm_add_epi16(base, step);
                let side = _mm_set1_epi16(*left.sub(y) as i16);
                let pred = _mm_srli_epi16::<4>(_mm_add_epi16(base, _mm_mullo_epi16(weight, side)));
                let sum = _mm_adds_epi16(pred, pack_row(res.as_ptr().add(8 * y)));
                _mm_storel_epi64(
                    dst.as_mut_ptr().add(y * stride).cast(),
                    _mm_packus_epi16(sum, sum),
                );
            }
            return;
        }
        let n = _mm256_set1_epi16(N as i16);
        let right = _mm256_set1_epi16(*top.add(N) as i16);
        let bottom = _mm256_set1_epi16(*left.sub(N) as i16);
        let shift = _mm_cvtsi32_si128(1 + N.trailing_zeros() as i32);
        for x in (0..N).step_by(16) {
            // Same lane order as packs_epi32 for top and residual.
            let w = _mm256_add_epi16(
                _mm256_set1_epi16(x as i16),
                _mm256_setr_epi16(1, 2, 3, 4, 9, 10, 11, 12, 5, 6, 7, 8, 13, 14, 15, 16),
            );
            let weight = _mm256_sub_epi16(n, w);
            let above = pack(top.add(x));
            let step = _mm256_sub_epi16(bottom, above);
            // Base = N * above + w * right + rounding. Each new row
            // exchanges one unit of top weight for bottom weight.
            let mut base = _mm256_add_epi16(
                n,
                _mm256_add_epi16(_mm256_mullo_epi16(n, above), _mm256_mullo_epi16(w, right)),
            );
            for y in 0..N {
                base = _mm256_add_epi16(base, step);
                let side = _mm256_set1_epi16(*left.sub(y) as i16);
                let sum = _mm256_add_epi16(base, _mm256_mullo_epi16(weight, side));
                let pred = _mm256_srl_epi16(sum, shift);
                // Prediction is in [0,255], so i16 saturation before
                // final clipping preserves the exact byte result.
                let delta = pack(res.as_ptr().add(y * N + x));
                let out = _mm256_adds_epi16(pred, delta);
                let pair = _mm256_packus_epi16(out, out);
                let pixels = _mm_unpacklo_epi32(
                    _mm256_castsi256_si128(pair),
                    _mm256_extracti128_si256::<1>(pair),
                );
                _mm_storeu_si128(dst.as_mut_ptr().add(y * stride + x).cast(), pixels);
            }
        }
    }
}

#[target_feature(enable = "sse4.1")]
pub(super) unsafe fn angular4(
    border: &[i32; 16],
    residual: &[i32; 16],
    plan: &[[u8; 32]; 2],
) -> [u8; 16] {
    // SAFETY: pack reads pairs of 16-byte rows starting at row 0 or 2.
    // Each plan array holds two vectors, and the output holds exactly one.
    unsafe {
        let pack = |src: &[i32; 16], i| {
            let p = src.as_ptr().cast::<__m128i>();
            _mm_packs_epi32(_mm_loadu_si128(p.add(i)), _mm_loadu_si128(p.add(i + 1)))
        };
        let refs = _mm_packus_epi16(pack(border, 0), pack(border, 2));
        let predict = |i| {
            let idx = _mm_loadu_si128(plan[0].as_ptr().cast::<__m128i>().add(i));
            let weights = _mm_loadu_si128(plan[1].as_ptr().cast::<__m128i>().add(i));
            let sum = _mm_maddubs_epi16(_mm_shuffle_epi8(refs, idx), weights);
            // At most 32 * 255. Rounded high multiply computes (sum + 16) >> 5.
            let v = _mm_mulhrs_epi16(sum, _mm_set1_epi16(1024));
            // i16 saturation cannot affect the final clip to [0, 255].
            _mm_adds_epi16(v, pack(residual, i * 2))
        };
        let mut pixels = [0; 16];
        _mm_storeu_si128(
            pixels.as_mut_ptr().cast(),
            _mm_packus_epi16(predict(0), predict(1)),
        );
        pixels
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn angular_large<const N: usize>(
    border: &[u8],
    res: &[i32],
    dst: &mut [u8],
    stride: usize,
    direction: crate::LargeAngle<'_>,
) {
    // SAFETY: The caller has checked complete rows, including all
    // 16-byte horizontal windows. Shuffle indices never address memory.
    unsafe {
        let mut store = |x: usize, y: usize, pred| {
            let p = res.as_ptr().add(y * N + x).cast::<__m256i>();
            let diff = _mm256_packs_epi32(_mm256_loadu_si256(p), _mm256_loadu_si256(p.add(1)));
            // Saturation at i16 cannot affect the final byte clip.
            let out = _mm256_adds_epi16(pred, _mm256_permute4x64_epi64::<0xd8>(diff));
            let pixels = _mm_packus_epi16(
                _mm256_castsi256_si128(out),
                _mm256_extracti128_si256::<1>(out),
            );
            _mm_storeu_si128(
                dst.as_mut_ptr()
                    .add(y.wrapping_mul(stride).wrapping_add(x))
                    .cast(),
                pixels,
            );
        };
        match direction {
            crate::LargeAngle::Horizontal(plans) => {
                for (group, (offset, plan)) in plans[..N / 16].iter().enumerate() {
                    let indices = _mm256_loadu_si256(plan[0].as_ptr().cast());
                    let weights = _mm256_loadu_si256(plan[1].as_ptr().cast());
                    for y in 0..N {
                        let src =
                            _mm_loadu_si128(border.as_ptr().add(offset.wrapping_add(y)).cast());
                        let pairs = _mm256_shuffle_epi8(_mm256_broadcastsi128_si256(src), indices);
                        let sum = _mm256_maddubs_epi16(pairs, weights);
                        // The sum is at most 32 * 255. Rounded high multiplication
                        // by 1024 computes (sum + 16) >> 5.
                        store(
                            group * 16,
                            y,
                            _mm256_mulhrs_epi16(sum, _mm256_set1_epi16(1024)),
                        );
                    }
                }
            }
            crate::LargeAngle::Vertical(angle) => {
                for y in 0..N {
                    let d = (y as i32 + 1) * angle;
                    let frac = d & 31;
                    let start = (2 * N as i32 + 1 + (d >> 5)) as usize;
                    // First tap is in [N+1, 3*N+1]. Its upper limit can
                    // only be attained on a row with no second tap.
                    let w = _mm256_set1_epi16((frac << 10) as i16);
                    for x in (0..N).step_by(16) {
                        let src = border.as_ptr().add(start + x);
                        let a = _mm256_cvtepu8_epi16(_mm_loadu_si128(src.cast()));
                        let b = _mm256_cvtepu8_epi16(_mm_loadu_si128(
                            src.add(usize::from(frac != 0)).cast(),
                        ));
                        let delta = _mm256_mulhrs_epi16(_mm256_sub_epi16(b, a), w);
                        store(x, y, _mm256_add_epi16(a, delta));
                    }
                }
            }
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn angular8(
    border: &[i32; 16],
    residual: &[i32; 64],
    plan: &[[u8; 128]; 2],
) -> [u8; 64] {
    // SAFETY: border has four vectors, each plan has four 32-byte
    // vectors and each iteration consumes sixteen i32 residuals.
    unsafe {
        let r = border.as_ptr().cast::<__m128i>();
        let pack = |i| _mm_packs_epi32(_mm_loadu_si128(r.add(i)), _mm_loadu_si128(r.add(i + 1)));
        let refs = _mm256_broadcastsi128_si256(_mm_packus_epi16(pack(0), pack(2)));
        // A sum is at most 32 * 255. Rounded high multiply by 1024
        // gives (sum + 16) >> 5, and saturating at i16 preserves the
        // byte clip. Each lane-local pack needs its middle two 64-bit
        // groups exchanged to restore raster order.
        let row_pair = |i| {
            let idx = _mm256_loadu_si256(plan[0].as_ptr().cast::<__m256i>().add(i));
            let weights = _mm256_loadu_si256(plan[1].as_ptr().cast::<__m256i>().add(i));
            let sum = _mm256_maddubs_epi16(_mm256_shuffle_epi8(refs, idx), weights);
            let v = _mm256_mulhrs_epi16(sum, _mm256_set1_epi16(1024));
            let p = residual.as_ptr().cast::<__m256i>().add(2 * i);
            let diff = _mm256_packs_epi32(_mm256_loadu_si256(p), _mm256_loadu_si256(p.add(1)));
            _mm256_adds_epi16(v, _mm256_permute4x64_epi64::<0xd8>(diff))
        };
        let mut pixels = [0; 64];
        for i in 0..2 {
            let v = _mm256_packus_epi16(row_pair(2 * i), row_pair(2 * i + 1));
            _mm256_storeu_si256(
                pixels.as_mut_ptr().cast::<__m256i>().add(i),
                _mm256_permute4x64_epi64::<0xd8>(v),
            );
        }
        pixels
    }
}

// Table columns in output order. A pair of PMADDWDs evaluates four
// independent rows or columns. The dequantized and vertical results saturate to i16.
#[target_feature(enable = "sse4.1")]
pub(super) unsafe fn inverse4(
    coeff: &mut [i32; 16],
    factor: i32,
    shift: u8,
    final_shift: u8,
    sine: bool,
) {
    let basis = &crate::INVERSE4_BASES[usize::from(sine)];
    // SAFETY: the four disjoint rows of the fixed-size array each span
    // exactly 16 initialized bytes. No alignment beyond i32 is required.
    unsafe {
        let round = _mm_set1_epi32(1 << (shift - 1));
        let factor = _mm_set1_epi32(factor);
        let shift = _mm_cvtsi32_si128(i32::from(shift));
        let ptr = coeff.as_mut_ptr().cast::<__m128i>();
        let dequant = |i| {
            let v = _mm_loadu_si128(ptr.add(i));
            _mm_sra_epi32(_mm_add_epi32(_mm_mullo_epi32(v, factor), round), shift)
        };
        let even = _mm_packs_epi32(dequant(0), dequant(2));
        let odd = _mm_packs_epi32(dequant(1), dequant(3));
        let dot = |lo, hi, i: usize| {
            let [a, b, c, d] = basis[i];
            let pair = |x: i16, y: i16| _mm_set1_epi32(i32::from(x as u16) | (i32::from(y) << 16));
            _mm_add_epi32(
                _mm_madd_epi16(lo, pair(a, b)),
                _mm_madd_epi16(hi, pair(c, d)),
            )
        };
        let lo = _mm_unpacklo_epi16(even, odd);
        let hi = _mm_unpackhi_epi16(even, odd);
        let vertical = |i| _mm_srai_epi32::<7>(_mm_add_epi32(dot(lo, hi, i), _mm_set1_epi32(64)));
        let even = _mm_packs_epi32(vertical(0), vertical(2));
        let odd = _mm_packs_epi32(vertical(1), vertical(3));
        let top = _mm_unpacklo_epi32(even, odd);
        let bottom = _mm_unpackhi_epi32(even, odd);
        let lo = _mm_unpacklo_epi64(top, bottom);
        let hi = _mm_unpackhi_epi64(top, bottom);
        let round = _mm_set1_epi32(1 << (final_shift - 1));
        let shift = _mm_cvtsi32_si128(i32::from(final_shift));
        let horizontal = |i| _mm_sra_epi32(_mm_add_epi32(dot(lo, hi, i), round), shift);
        // Preserve i32 results until prediction is added, including at 16 bits.
        let (a, b, c, d) = (horizontal(0), horizontal(1), horizontal(2), horizontal(3));
        let left = _mm_unpacklo_epi32(a, b);
        let right = _mm_unpacklo_epi32(c, d);
        _mm_storeu_si128(ptr, _mm_unpacklo_epi64(left, right));
        _mm_storeu_si128(ptr.add(1), _mm_unpackhi_epi64(left, right));
        let left = _mm_unpackhi_epi32(a, b);
        let right = _mm_unpackhi_epi32(c, d);
        _mm_storeu_si128(ptr.add(2), _mm_unpacklo_epi64(left, right));
        _mm_storeu_si128(ptr.add(3), _mm_unpackhi_epi64(left, right));
    }
}

// Eight columns at once for the vertical pass, two rows at a time for
// the horizontal pass. Odd basis vectors change sign under reflection.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn inverse8<const DEQUANT: bool>(
    coeff: &mut [i32; 64],
    shift: u8,
    mut prediction: Option<(&mut [u8], usize)>,
    factor: i32,
) {
    // Paired tap weights for the first four outputs.
    const WEIGHTS: [[i16; 8]; 4] = [
        [64, 64, 64, -64, 64, -64, 64, 64],   // 0, 4
        [83, 36, 36, -83, -36, 83, -83, -36], // 2, 6
        [89, 75, 75, -18, 50, -89, 18, -50],  // 1, 3
        [50, 18, -89, -50, 18, 75, 75, -89],  // 5, 7
    ];

    // Rust 1.85 can outline closures without the enclosing AVX2 feature,
    // turning individual intrinsics into calls. Keep these three helpers
    // out of line with their own explicit target feature.
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    unsafe fn pair<const DEQUANT: bool>(
        a: usize,
        b: usize,
        ptr: *const __m256i,
        factor: i32,
    ) -> __m256i {
        // SAFETY: both indices are in 0..8. Each unaligned load reads
        // exactly one 32-byte row of the 64-element coefficient array.
        unsafe {
            let load = |row| {
                let v = _mm256_loadu_si256(ptr.add(row));
                if DEQUANT {
                    // The following signed pack supplies the dequantization clip.
                    let product = _mm256_mullo_epi32(v, _mm256_set1_epi32(factor));
                    _mm256_srai_epi32::<2>(_mm256_add_epi32(product, _mm256_set1_epi32(2)))
                } else {
                    v
                }
            };
            let ab = _mm256_packs_epi32(load(a), load(b));
            let swizzle = _mm_setr_epi8(0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15);
            _mm256_shuffle_epi8(ab, _mm256_broadcastsi128_si256(swizzle))
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline(never)]
    unsafe fn vertical(
        i: usize,
        a: __m256i,
        b: __m256i,
        c: __m256i,
        d: __m256i,
    ) -> (__m256i, __m256i) {
        // SAFETY: only AVX2 register operations. Rust 1.85 requires an
        // explicit unsafe block for these intrinsics.
        #[allow(unused_unsafe)]
        unsafe {
            let mul = |src, j: usize| {
                let w = WEIGHTS[j];
                let taps = i32::from(w[2 * i] as u16) | (i32::from(w[2 * i + 1]) << 16);
                _mm256_madd_epi16(src, _mm256_set1_epi32(taps))
            };
            let even = _mm256_add_epi32(
                _mm256_add_epi32(mul(a, 0), mul(b, 1)),
                _mm256_set1_epi32(64),
            );
            let odd = _mm256_add_epi32(mul(c, 2), mul(d, 3));
            (
                _mm256_srai_epi32::<7>(_mm256_add_epi32(even, odd)),
                _mm256_srai_epi32::<7>(_mm256_sub_epi32(even, odd)),
            )
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline(never)]
    unsafe fn horizontal(
        lo: __m256i,
        hi: __m256i,
        i: usize,
        rounding: __m256i,
        bits: __m128i,
        prediction: &mut Option<(&mut [u8], usize)>,
        ptr: *mut __m256i,
    ) {
        // SAFETY: i and i + 1 are in 0..8. Each store touches one 32-byte
        // coefficient row or eight prediction bytes, including on the last
        // row where dispatch checked the span. Each tap table spans 16 bytes.
        unsafe {
            let mut store = |y: usize, values| {
                if let Some((pixels, stride)) = prediction {
                    let row = pixels.as_mut_ptr().add(y * *stride).cast();
                    let pred = _mm256_cvtepu8_epi32(_mm_loadl_epi64(row));
                    let sum = _mm256_add_epi32(pred, values);
                    let words = _mm_packs_epi32(
                        _mm256_castsi256_si128(sum),
                        _mm256_extracti128_si256::<1>(sum),
                    );
                    _mm_storel_epi64(row, _mm_packus_epi16(words, words));
                } else {
                    _mm256_storeu_si256(ptr.add(y), values);
                }
            };
            // Saturation here implements the signed 15-bit intermediate clip.
            let rows = _mm256_permute4x64_epi64::<0xd8>(_mm256_packs_epi32(lo, hi));
            let pairs = _mm_setr_epi8(0, 1, 8, 9, 4, 5, 12, 13, 2, 3, 6, 7, 10, 11, 14, 15);
            let rows = _mm256_shuffle_epi8(rows, _mm256_broadcastsi128_si256(pairs));
            let mul = |src, j: usize| {
                let w = _mm_loadu_si128(WEIGHTS[j].as_ptr().cast());
                _mm256_madd_epi16(src, _mm256_broadcastsi128_si256(w))
            };
            let even = _mm256_add_epi32(
                rounding,
                _mm256_add_epi32(
                    mul(_mm256_shuffle_epi32::<0x00>(rows), 0),
                    mul(_mm256_shuffle_epi32::<0x55>(rows), 1),
                ),
            );
            let odd = _mm256_add_epi32(
                mul(_mm256_shuffle_epi32::<0xaa>(rows), 2),
                mul(_mm256_shuffle_epi32::<0xff>(rows), 3),
            );
            let left = _mm256_sra_epi32(_mm256_add_epi32(even, odd), bits);
            let right =
                _mm256_shuffle_epi32::<0x1b>(_mm256_sra_epi32(_mm256_sub_epi32(even, odd), bits));
            store(i, _mm256_permute2x128_si256::<0x20>(left, right));
            store(i + 1, _mm256_permute2x128_si256::<0x31>(left, right));
        }
    }

    // SAFETY: dispatch checked AVX2, the shift and any prediction span.
    // All eight coefficient rows are read before the first in-place store.
    unsafe {
        let ptr = coeff.as_mut_ptr().cast::<__m256i>();
        let a = pair::<DEQUANT>(0, 4, ptr, factor);
        let b = pair::<DEQUANT>(2, 6, ptr, factor);
        let c = pair::<DEQUANT>(1, 3, ptr, factor);
        let d = pair::<DEQUANT>(5, 7, ptr, factor);
        let (r0, r7) = vertical(0, a, b, c, d);
        let (r1, r6) = vertical(1, a, b, c, d);
        let (r2, r5) = vertical(2, a, b, c, d);
        let (r3, r4) = vertical(3, a, b, c, d);
        let rounding = _mm256_set1_epi32(1 << (shift - 1));
        let bits = _mm_cvtsi32_si128(i32::from(shift));
        horizontal(r0, r1, 0, rounding, bits, &mut prediction, ptr);
        horizontal(r2, r3, 2, rounding, bits, &mut prediction, ptr);
        horizontal(r4, r5, 4, rounding, bits, &mut prediction, ptr);
        horizontal(r6, r7, 6, rounding, bits, &mut prediction, ptr);
    }
}

// Transpose two groups of four input rows, then exchange the 128-bit halves.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn transpose8(a: [__m256i; 8]) -> [__m256i; 8] {
    // SAFETY: only AVX2 register operations. Older Rust requires an
    // explicit unsafe block for these intrinsics.
    #[allow(unused_unsafe)]
    unsafe {
        let [a, b, c, d, e, f, g, h] = a;
        let zip = |a, b, c, d| {
            let ab = _mm256_unpacklo_epi32(a, b);
            let cd = _mm256_unpacklo_epi32(c, d);
            let ba = _mm256_unpackhi_epi32(a, b);
            let dc = _mm256_unpackhi_epi32(c, d);
            [
                _mm256_unpacklo_epi64(ab, cd),
                _mm256_unpackhi_epi64(ab, cd),
                _mm256_unpacklo_epi64(ba, dc),
                _mm256_unpackhi_epi64(ba, dc),
            ]
        };
        let [a, b, c, d] = zip(a, b, c, d);
        let [e, f, g, h] = zip(e, f, g, h);
        [
            _mm256_permute2x128_si256::<0x20>(a, e),
            _mm256_permute2x128_si256::<0x20>(b, f),
            _mm256_permute2x128_si256::<0x20>(c, g),
            _mm256_permute2x128_si256::<0x20>(d, h),
            _mm256_permute2x128_si256::<0x31>(a, e),
            _mm256_permute2x128_si256::<0x31>(b, f),
            _mm256_permute2x128_si256::<0x31>(c, g),
            _mm256_permute2x128_si256::<0x31>(d, h),
        ]
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn inverse_large<const N: usize>(
    coeff: &mut [i32],
    w: &[[i32; 16]; 16],
    shift: u8,
) {
    const { assert!(N == 16 || N == 32) }
    // On Rust 1.85 a closure here loses the enclosing AVX2 feature and
    // emits out-of-line calls for individual intrinsics. Give both passes
    // one explicitly targeted kernel and keep it out of the caller.
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    unsafe fn pass<const N: usize>(src: &[i32], dst: *mut i32, bits: u8, w: &[[i32; 16]; 16]) {
        // SAFETY: Both calls below supply disjoint N*N buffers, N = 16 or
        // 32, and a shift in 4..=12. Each eight-lane access fits one row.
        // The largest dot product is bounded by N * 90 * 32768 plus rounding.
        unsafe {
            let round = _mm256_set1_epi32(1 << (bits - 1));
            let count = _mm_cvtsi32_si128(i32::from(bits));
            for x in (0..N).step_by(8) {
                // Pack and interleave rows for signed multiply-adds on eight
                // columns at once. On pass two this also performs the HEVC
                // clip to signed 16-bit after vertical rounding.
                let pair = |a, b| {
                    let read = |i| _mm256_loadu_si256(src.as_ptr().add(i * N + x).cast());
                    let packed = _mm256_packs_epi32(read(a), read(b));
                    let swizzle =
                        _mm_setr_epi8(0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15);
                    _mm256_shuffle_epi8(packed, _mm256_broadcastsi128_si256(swizzle))
                };
                let mut rows = [_mm256_setzero_si256(); N];
                let v = pair(0, N / 2);
                for (i, row) in rows[..2].iter_mut().enumerate() {
                    *row =
                        _mm256_add_epi32(round, _mm256_madd_epi16(v, _mm256_set1_epi32(w[0][i])));
                }
                // For each size M, the even part already occupies M/2 rows.
                // Combine it with odd taps in place, before moving to 2*M.
                macro_rules! extend {
                    ($m:expr) => {{
                        let pairs: [_; $m / 4] = std::array::from_fn(|j| {
                            let k = j * 4 + 1;
                            pair(k * (N / $m), (k + 2) * (N / $m))
                        });
                        for i in 0..$m / 2 {
                            let mut odd = _mm256_setzero_si256();
                            for k in 0..$m / 4 {
                                let mul = _mm256_madd_epi16(
                                    pairs[k],
                                    _mm256_set1_epi32(w[$m / 4 + k][i]),
                                );
                                odd = _mm256_add_epi32(odd, mul);
                            }
                            rows[$m - 1 - i] = _mm256_sub_epi32(rows[i], odd);
                            rows[i] = _mm256_add_epi32(rows[i], odd);
                        }
                    }};
                }
                extend!(4);
                extend!(8);
                extend!(16);
                if N == 32 {
                    extend!(32);
                }
                // Transpose on store so both passes use the same kernel.
                for y in (0..N).step_by(8) {
                    let out = transpose8(std::array::from_fn(|i| {
                        _mm256_sra_epi32(rows[y + i], count)
                    }));
                    for (j, v) in out.into_iter().enumerate() {
                        _mm256_storeu_si256(dst.add((x + j) * N + y).cast(), v);
                    }
                }
            }
        }
    }

    // SAFETY: The caller checked AVX2, the coefficient length and shift.
    // The first pass fills all N*N entries in disjoint 8x8 tiles before
    // the second pass reads any intermediate value.
    unsafe {
        let mut tmp = std::mem::MaybeUninit::<[[i32; N]; N]>::uninit();
        pass::<N>(coeff, tmp.as_mut_ptr().cast(), 7, w);
        pass::<N>(
            tmp.assume_init_ref().as_flattened(),
            coeff.as_mut_ptr(),
            shift,
            w,
        );
    }
}
