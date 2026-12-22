// SPDX-License-Identifier: LGPL-3.0-or-later
//! CPU dispatch for the decoder. No global overrides. A kernel returning
//! false leaves its output intact so the core can run the portable version.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
#[macro_use]
mod transforms;
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod intra10;
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
pub use intra10::Intra10;
pub mod motion8;
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod neon;
#[cfg(target_arch = "x86_64")]
mod x86;

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
use neon::{deblock, loop8};
#[cfg(target_arch = "x86_64")]
use x86::{self as deblock, self as loop8};

// 4x4 DCT and DST columns in output order for both vector backends.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
const INVERSE4_BASES: [[[i16; 4]; 4]; 2] = {
    const DCT: [[i16; 4]; 4] = [
        [64, 83, 64, 36],
        [64, 36, -64, -83],
        [64, -36, -64, 83],
        [64, -83, 64, -36],
    ];
    const DST: [[i16; 4]; 4] = [
        [29, 74, 84, 55],
        [55, 74, -29, -84],
        [74, 0, -74, 74],
        [84, -74, 55, -29],
    ];
    [DCT, DST]
};

/// Instruction set ceiling, applied independently to each decoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Acceleration {
    Scalar,
    Sse41,
    Avx2,
    Neon,
    #[default]
    Auto,
}

impl std::str::FromStr for Acceleration {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(Self::Auto),
            "scalar" => Ok(Self::Scalar),
            "sse41" => Ok(Self::Sse41),
            "avx2" => Ok(Self::Avx2),
            "neon" => Ok(Self::Neon),
            _ => Err("expected auto, scalar, sse41, avx2 or neon"),
        }
    }
}

/// Border offset and pairs of shuffle indices and weights for 16 columns.
pub type AngularColumns = (usize, [[u8; 32]; 2]);

/// Horizontal displacements vary by column, vertical ones by row.
#[derive(Clone, Copy)]
pub enum LargeAngle<'a> {
    Horizontal(&'a [AngularColumns; 2]),
    Vertical(i32),
}

/// Private field prevents constructing a level the CPU does not support.
#[derive(Debug, Clone, Copy)]
pub struct Kernels(Acceleration);

impl Default for Kernels {
    fn default() -> Self {
        Self::new(Acceleration::Auto)
    }
}

// SAFETY: only new() can select these variants. Avx2 also requires SSE4.1.
// Target functions use checked slices or validate all vector bounds locally.
macro_rules! dispatch {
    ($self:expr, $name:ident $(::<$size:ident>)? ($($arg:expr),*)) => {{
        #[cfg(target_arch = "x86_64")]
        match $self.0 {
            Acceleration::Avx2 => unsafe { x86::avx2::$name$(::<$size>)?($($arg),*) },
            Acceleration::Sse41 => unsafe { x86::sse41::$name$(::<$size>)?($($arg),*) },
            _ => false,
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        match $self.0 {
            Acceleration::Neon => unsafe { neon::$name$(::<$size>)?($($arg),*) },
            _ => false,
        }
        #[cfg(not(any(target_arch = "x86_64", all(target_arch = "aarch64", target_endian = "little"))))]
        {
            let _ = ($($arg),*);
            false
        }
    }};
}

/// Tap pairs shared by both passes of the 16- and 32-point HEVC DCT.
/// Construct once from the standard 32x32 HEVC integer transform matrix.
pub struct PackedDct([[i32; 16]; 16]);

impl PackedDct {
    pub const fn new(matrix: &[[i8; 32]; 32]) -> Self {
        // First pair the 2-point transform's two rows. At each subsequent
        // size only the odd rows are new. The even part reuses the preceding
        // stage, and the second half of the outputs follows by reflection.
        let mut weights = [[0; 16]; 16];
        let mut j = 0usize;
        while j < 16 {
            // For n = 4, 8, 16, 32 the odd pairs begin at n/4.
            let (a, b) = if j == 0 {
                (0, 16)
            } else {
                let start = 1 << j.ilog2();
                let step = 8 / start;
                let k = 4 * (j - start);
                ((k + 1) * step, (k + 3) * step)
            };
            let mut i = 0;
            while i < 16 {
                weights[j][i] = matrix[a][i] as u16 as i32 | ((matrix[b][i] as i32) << 16);
                i += 1;
            }
            j += 1;
        }
        Self(weights)
    }
}

impl Kernels {
    pub fn new(ceiling: Acceleration) -> Self {
        use Acceleration::*;
        #[cfg(target_arch = "x86_64")]
        if matches!(ceiling, Sse41 | Avx2 | Auto) && std::is_x86_feature_detected!("sse4.1") {
            if matches!(ceiling, Avx2 | Auto) && std::is_x86_feature_detected!("avx2") {
                return Self(Avx2);
            }
            return Self(Sse41);
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if matches!(ceiling, Neon | Auto) && std::arch::is_aarch64_feature_detected!("neon") {
            return Self(Neon);
        }
        let _ = ceiling;
        Self(Scalar)
    }

    pub fn level(self) -> Acceleration {
        self.0
    }

    /// First motion-compensation pass directly from an interior block of
    /// unsigned 8..=15-bit samples (little endian above 8 bits). Stride and
    /// width are in samples. With no taps, preserve the fractional bits for
    /// vertical filtering or weighting. Each row of dst is tightly packed.
    #[inline]
    pub fn motion_rows<const N: usize>(
        self,
        src: &[u8],
        stride: usize,
        depth: u8,
        dst: &mut [i32],
        width: usize,
        taps: Option<&[i32; N]>,
    ) -> bool {
        let len = src.len() / if depth == 8 { 1 } else { 2 };
        let lanes = if taps.is_some() { 8 } else { 4 };
        if self.0 == Acceleration::Scalar
            || !(8..=15).contains(&depth)
            || !matches!(N, 4 | 8)
            || width == 0
            || width % lanes != 0
            || dst.is_empty()
            || dst.len() % width != 0
            || taps.is_some_and(|t| t.iter().any(|&v| !(-128..=127).contains(&v)))
        {
            return false;
        }
        let span = width + if taps.is_some() { N - 1 } else { 0 };
        if stride < span || span > len || dst.len() / width - 1 > (len - span) / stride {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 && width % (lanes * 2) != 0 {
            // SAFETY: AVX2 dispatch also guarantees SSE4.1. The checks
            // above cover every row, including the very last tap.
            return unsafe { x86::sse41::motion_rows(src, stride, depth, dst, width, taps) };
        }
        dispatch!(self, motion_rows::<N>(src, stride, depth, dst, width, taps))
    }

    /// Integer motion filter, stride 1 for horizontal and width for vertical.
    #[inline]
    pub fn fir<const N: usize>(
        self,
        src: &[i32],
        dst: &mut [i32],
        stride: usize,
        taps: &[i32; N],
        shift: u8,
    ) -> bool {
        if !matches!(N, 4 | 8)
            || shift > 6
            || dst.len() % 4 != 0
            || stride > src.len().saturating_sub(dst.len()) / (N - 1)
            || dst.len() > src.len()
        {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 && dst.len() % 8 != 0 {
            // SAFETY: the AVX2 dispatch level also checks SSE4.1.
            return unsafe { x86::sse41::fir(src, dst, stride, taps, shift) };
        }
        dispatch!(self, fir(src, dst, stride, taps, shift))
    }
}

/// SAO classification within a CTB. Edge distance is in samples.
#[derive(Clone, Copy)]
pub enum Sao {
    Band(u8),
    Edge(usize),
}

impl Kernels {
    /// Process a contiguous row with available neighbours in a separate plane.
    #[inline]
    pub fn sao(
        self,
        src: &[u8],
        dst: &mut [u8],
        start: usize,
        depth: u8,
        mode: Sao,
        offsets: [i16; 4],
    ) -> bool {
        if self.0 == Acceleration::Scalar || !(8..=15).contains(&depth) {
            return false;
        }
        let width = if depth == 8 { 1 } else { 2 };
        let n = dst.len() / width;
        let step = match mode {
            Sao::Edge(d) => d,
            Sao::Band(_) => 0,
        };
        let Some(end) = (src.len() / width).checked_sub(n) else {
            return false;
        };
        if n < 8 || dst.len() % width != 0 || start < step || start > end || step > end - start {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 && n < 16 {
            // SAFETY: AVX2 detection includes SSE4.1.
            return unsafe { x86::sse41::sao(src, dst, start, depth, mode, offsets) };
        }
        dispatch!(self, sao(src, dst, start, depth, mode, offsets))
    }

    /// Apply 8-bit SAO to an entire rectangle sharing one classification
    /// and offset table. Both buffers use the same pitch. The destination
    /// slice starts at the first output byte, the source starts at start.
    #[inline]
    pub fn sao8_block(
        self,
        src: &[u8],
        dst: &mut [u8],
        start: usize,
        layout: [usize; 3],
        mode: Sao,
        offsets: [i16; 4],
    ) -> bool {
        self.sao_block(src, dst, start, 8, layout, mode, offsets)
    }

    /// Apply SAO to a rectangle. Pitch, width, start and edge distance are in samples.
    /// Samples deeper than 8 bits occupy two little-endian bytes.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn sao_block(
        self,
        src: &[u8],
        dst: &mut [u8],
        start: usize,
        depth: u8,
        layout: [usize; 3],
        mode: Sao,
        offsets: [i16; 4],
    ) -> bool {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        {
            let [stride, width, height] = layout;
            let (lanes, bytes) = match (self.0, depth) {
                (Acceleration::Avx2, 8) => (32, 1),
                (Acceleration::Avx2, 9..=15) => (16, 2),
                (Acceleration::Neon, 8) => (16, 1),
                _ => return false,
            };
            if width < lanes
                || stride < width
                || height == 0
                || !offsets.iter().all(|&v| i8::try_from(v).is_ok())
            {
                return false;
            }
            let step = match mode {
                Sao::Band(_) => 0,
                Sao::Edge(d) => d,
            };
            let Some(end) = (height - 1)
                .checked_mul(stride)
                .and_then(|span| span.checked_add(width))
            else {
                return false;
            };
            let len = src.len() / bytes;
            if start < step
                || start > len
                || end > dst.len() / bytes
                || end > len - start
                || step > len - start - end
            {
                return false;
            }
            // SAFETY: AVX2 or NEON is present. The rectangle and
            // all source neighbours fit their respective buffers.
            unsafe {
                loop8::sao_block(
                    src,
                    dst,
                    start,
                    depth,
                    layout,
                    mode,
                    offsets.map(|v| v as i8),
                )
            };
            true
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        )))]
        {
            let _ = (src, dst, start, depth, layout, mode, offsets);
            false
        }
    }

    /// Reconstruct 4x4 8-bit pixels using pairs of border indices and
    /// weights summing to 32. Returns None when scalar prediction is needed.
    #[inline]
    pub fn angular4(
        self,
        border: &[i32; 16],
        residual: &[i32; 16],
        plan: &[[u8; 32]; 2],
    ) -> Option<[u8; 16]> {
        #[cfg(target_arch = "x86_64")]
        if matches!(self.0, Acceleration::Sse41 | Acceleration::Avx2) {
            // SAFETY: both levels require SSE4.1. All inputs have fixed
            // lengths and the indices only select bytes within a register.
            return Some(unsafe { x86::angular4(border, residual, plan) });
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if self.0 == Acceleration::Neon {
            // SAFETY: NEON was detected and all three inputs have fixed
            // lengths. Table lookups never address memory.
            return Some(unsafe { neon::angular(border, residual, plan) });
        }
        let _ = (self, border, residual, plan);
        None
    }

    /// Reconstruct an 8x8 byte block. Each raster-order sample uses two
    /// indices into the 16-entry border and weights summing to 32.
    #[inline]
    pub fn angular8(
        self,
        border: &[i32; 16],
        residual: &[i32; 64],
        plan: &[[u8; 128]; 2],
    ) -> Option<[u8; 64]> {
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 {
            // SAFETY: AVX2 is present and all buffers have fixed lengths.
            return Some(unsafe { x86::angular8(border, residual, plan) });
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if self.0 == Acceleration::Neon {
            // SAFETY: NEON was detected and the fixed spans hold four
            // groups of 16 pixels and their interpolation pairs.
            return Some(unsafe { neon::angular(border, residual, plan) });
        }
        let _ = (self, border, residual, plan);
        None
    }

    /// Reconstruct 16x16 or 32x32 8-bit angular prediction. Border
    /// samples have already been projected for any negative angle.
    #[inline]
    pub fn angular_large<const N: usize>(
        self,
        border: &[u8],
        res: &[i32],
        dst: &mut [u8],
        stride: usize,
        direction: LargeAngle<'_>,
    ) -> bool {
        if !matches!(N, 16 | 32)
            || border.len() != 4 * N + 1
            || res.len() != N * N
            || stride < N
            || dst.len() < N
            || N - 1 > (dst.len() - N) / stride
        {
            return false;
        }
        let available = match direction {
            LargeAngle::Horizontal(plans) => plans[..N / 16]
                .iter()
                .all(|p| p.0 <= border.len() - (N - 1) - 16),
            LargeAngle::Vertical(angle) => (-32..=32).contains(&angle),
        };
        if !available {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 {
            // SAFETY: AVX2 is available. Complete rows and horizontal
            // windows fit. A vertical tap can move at most N samples.
            unsafe { x86::angular_large::<N>(border, res, dst, stride, direction) };
            return true;
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if self.0 == Acceleration::Neon {
            // SAFETY: NEON is available. The same bounds cover both
            // 16-byte taps, 16 residuals and 16 output bytes per span.
            unsafe { neon::angular_large::<N>(border, res, dst, stride, direction) };
            return true;
        }
        false
    }

    /// Dequantize and invert one 4x4 HEVC block with the standard 15-bit
    /// transform range. The sine basis is used only for intra luma.
    #[inline]
    pub fn inverse4(
        self,
        coeff: &mut [i32; 16],
        factor: i32,
        shift: u8,
        final_shift: u8,
        sine: bool,
    ) -> bool {
        if !(1..=65535).contains(&factor)
            || !(1..=12).contains(&shift)
            || !(4..=12).contains(&final_shift)
        {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        if matches!(self.0, Acceleration::Sse41 | Acceleration::Avx2) {
            // SAFETY: both dispatch levels require SSE4.1. The array
            // contains four full rows and the shifts are bounded above.
            unsafe { x86::inverse4(coeff, factor, shift, final_shift, sine) };
            return true;
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if self.0 == Acceleration::Neon {
            // SAFETY: NEON was detected, all four rows are present and
            // the shifts are bounded above.
            unsafe { neon::inverse4(coeff, factor, shift, final_shift, sine) };
            return true;
        }
        let _ = (self, coeff, factor, shift, final_shift, sine);
        false
    }

    /// Inverse quantization and DCT for an 8-bit 8x8 block without a
    /// scaling list. The multiplier excludes the common factor of 16.
    #[inline]
    pub fn dequant_inverse8(self, coeff: &mut [i32; 64], factor: i64) -> bool {
        if !(1..=65535).contains(&factor) {
            return false;
        }
        self.inverse8_impl::<true>(coeff, 12, None, factor as i32)
    }

    /// HEVC 8x8 DCT with dequantized 15-bit transform coefficients.
    #[inline]
    pub fn inverse8(
        self,
        coeff: &mut [i32; 64],
        shift: u8,
        prediction: Option<(&mut [u8], usize)>,
    ) -> bool {
        self.inverse8_impl::<false>(coeff, shift, prediction, 0)
    }

    #[inline]
    fn inverse8_impl<const DEQUANT: bool>(
        self,
        coeff: &mut [i32; 64],
        shift: u8,
        prediction: Option<(&mut [u8], usize)>,
        factor: i32,
    ) -> bool {
        if let Some((pixels, stride)) = &prediction {
            if *stride < 8 || pixels.len() < 8 || *stride > (pixels.len() - 8) / 7 {
                return false;
            }
        }
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 && (4..=12).contains(&shift) {
            // SAFETY: runtime dispatch guarantees AVX2. The array contains
            // eight complete rows. The last optional row includes all 8 pixels.
            unsafe { x86::inverse8::<DEQUANT>(coeff, shift, prediction, factor) };
            return true;
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if self.0 == Acceleration::Neon && prediction.is_none() {
            // SAFETY: NEON is available, and the array holds a full 8x8 block.
            unsafe {
                match shift {
                    10 => neon::dct::inverse8::<10, false>(coeff, 0),
                    12 => neon::dct::inverse8::<12, DEQUANT>(coeff, factor),
                    _ => return false,
                }
            }
            return true;
        }
        let _ = (self, coeff, shift, prediction, factor);
        false
    }

    /// Inverse DCT of 16 or 32 rows of signed 16-bit levels. The horizontal
    /// pass keeps 32-bit output for the later prediction step.
    #[inline]
    pub fn inverse_large(self, coeff: &mut [i32], weights: &PackedDct, shift: u8) -> bool {
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 && (4..=12).contains(&shift) {
            // SAFETY: AVX2 was detected, the shift is bounded, and the
            // slices have exactly N rows of N coefficients.
            unsafe {
                match coeff.len() {
                    256 => x86::inverse_large::<16>(coeff, &weights.0, shift),
                    1024 => x86::inverse_large::<32>(coeff, &weights.0, shift),
                    _ => return false,
                }
            }
            return true;
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if self.0 == Acceleration::Neon {
            // SAFETY: NEON is available. Each case checks exactly N full
            // rows and selects the horizontal shift for the bit depth.
            unsafe {
                match (coeff.len(), shift) {
                    (256, 10) => neon::dct::inverse::<16, 4, 10, false>(coeff, &weights.0, 0),
                    (256, 12) => neon::dct::inverse::<16, 4, 12, false>(coeff, &weights.0, 0),
                    (1024, 12) => neon::dct::inverse::<32, 8, 12, false>(coeff, &weights.0, 0),
                    _ => return false,
                }
            }
            return true;
        }
        let _ = (self, coeff, &weights.0, shift);
        false
    }

    /// HEVC inverse DCT with standard 15-bit transform dynamic range.
    /// Caller supplies dequantized coefficients and the HEVC integer basis.
    #[inline]
    pub fn dct<const N: usize>(
        self,
        coeff: &mut [i32],
        matrix: &[[i8; 32]; 32],
        shift: u8,
    ) -> bool {
        self.dct_with_prediction::<N>(coeff, matrix, shift, None)
    }

    /// With an 8-bit prediction plane, complete the addition during the
    /// final transform pass. In that case coeff is workspace, not output.
    #[inline]
    pub fn dct_with_prediction<const N: usize>(
        self,
        coeff: &mut [i32],
        matrix: &[[i8; 32]; 32],
        shift: u8,
        prediction: Option<(&mut [u8], usize)>,
    ) -> bool {
        if !matches!(N, 8 | 16 | 32) || coeff.len() != N * N || !(4..=12).contains(&shift) {
            return false;
        }
        if let Some((pixels, stride)) = &prediction {
            if *stride < N || pixels.len() < N || N - 1 > (pixels.len() - N) / stride {
                return false;
            }
        }
        dispatch!(self, dct::<N>(coeff, matrix, shift, prediction))
    }

    /// Inverse quantization of signed 15-bit transform coefficients.
    /// The 8x8 raster is replicated to the block size. Above 8x8, the
    /// first coefficient uses its separately signalled DC weight.
    #[inline]
    pub fn dequant_list<const N: usize>(
        self,
        coeff: &mut [i32],
        raster: &[u8; 64],
        dc: u8,
        level: i32,
        shift: u8,
    ) -> bool {
        if !matches!(N, 8 | 16 | 32)
            || coeff.len() != N * N
            || !(1..=72).contains(&level)
            || !(1..=16).contains(&shift)
        {
            return false;
        }
        dispatch!(self, dequant_list::<N>(coeff, raster, dc, level, shift))
    }

    /// Uniform scaling list, 15-bit levels. Factor excludes the common
    /// multiplier of 16, already removed from the right shift.
    #[inline]
    pub fn dequant(self, coeff: &mut [i32], factor: i64, shift: u8) -> bool {
        if !(1..=65535).contains(&factor) || !(1..=12).contains(&shift) || coeff.len() % 8 != 0 {
            return false;
        }
        dispatch!(self, dequant(coeff, factor as i32, shift))
    }

    /// Combine planar prediction, residual and final byte clipping.
    /// The border holds 8-bit samples, starting with the reversed left edge.
    #[inline]
    pub fn planar8<const N: usize>(
        self,
        border: &[i32],
        res: &[i32],
        dst: &mut [u8],
        stride: usize,
    ) -> bool {
        if !matches!(N, 8 | 16 | 32)
            || border.len() != 4 * N + 1
            || res.len() != N * N
            || stride < N
            || dst.len() < N
            || N - 1 > (dst.len() - N) / stride
        {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        if self.0 == Acceleration::Avx2 {
            // SAFETY: AVX2 is present and buffers hold all N complete rows.
            unsafe { x86::planar8::<N>(border, res, dst, stride) }
            return true;
        }
        false
    }

    /// Add planar intra prediction. The left border is in reverse order.
    #[inline]
    pub fn planar(self, n: usize, left: &[i32], top: &[i32], dst: &mut [i32]) -> bool {
        if !matches!(n, 8 | 16 | 32) || dst.len() != n * n || left.len() <= n || top.len() <= n {
            return false;
        }
        dispatch!(self, planar(n, left, top, dst))
    }

    /// Deblock four lines of 8-bit chroma, with both sides writable.
    #[inline]
    pub fn chroma8(self, data: &mut [u8], start: usize, steps: [usize; 2], tc: i32) -> bool {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        {
            let (vertical, stride) = match steps {
                [1, stride] => (true, stride),
                [stride, 1] => (false, stride),
                _ => return false,
            };
            let Some(base) = steps[0].checked_mul(2).and_then(|n| start.checked_sub(n)) else {
                return false;
            };
            if self.0 == Acceleration::Scalar
                || !(1..=24).contains(&tc)
                || stride < 4
                || base > data.len()
                || data.len() - base < 4
                || stride > (data.len() - base - 4) / 3
            {
                return false;
            }
            // SAFETY: SSE4.1 or NEON is present. Each of four rows
            // starting at base spans four bytes, entirely within data.
            unsafe { loop8::chroma8(data, base, stride, vertical, tc) };
            true
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        )))]
        {
            let _ = (data, start, steps, tc);
            false
        }
    }

    /// Decide and filter all four lines of a luma edge with both sides
    /// writable. The two steps are across and along the edge, in samples.
    #[inline]
    pub fn luma(
        self,
        data: &mut [u8],
        depth: u8,
        start: usize,
        steps: [usize; 2],
        beta: i32,
        tc: i32,
    ) -> bool {
        let (vertical, stride, width, rows) = match steps {
            [1, stride] => (true, stride, 8, 4),
            [stride, 1] => (false, stride, 4, 8),
            _ => return false,
        };
        let Some(base) = steps[0].checked_mul(4).and_then(|x| start.checked_sub(x)) else {
            return false;
        };
        let len = data.len() / if depth == 8 { 1 } else { 2 };
        if self.0 == Acceleration::Scalar
            || !(8..=16).contains(&depth)
            || !(1..=16384).contains(&beta)
            || !(1..=6144).contains(&tc)
            || stride < width
            || base > len
            || len - base < width
            || stride > (len - base - width) / (rows - 1)
        {
            return false;
        }
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        {
            // SAFETY: SSE4.1 or NEON is present. Each complete row,
            // including the unchanged outer samples, is in this slice.
            unsafe { deblock::luma(data, depth, base, stride, vertical, beta, tc) };
            true
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        )))]
        {
            let _ = vertical;
            false
        }
    }

    /// Apply the weak luma filter to a writable four-column horizontal edge.
    pub fn weak_luma(
        self,
        data: &mut [u8],
        depth: u8,
        start: usize,
        stride: usize,
        tc: i32,
        second: [bool; 2],
    ) -> bool {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        {
            let len = data.len() / if depth == 8 { 1 } else { 2 };
            if self.0 == Acceleration::Scalar
                || !(8..=16).contains(&depth)
                || !(1..=6144).contains(&tc)
                || stride < 4
                || start > len
                || stride > start / 3
                || stride > (len - start) / 3
            {
                return false;
            }
            // SAFETY: SSE4.1 or NEON is present. Rows start at
            // start-3*stride through start+2*stride with >=4 samples each.
            unsafe {
                deblock::weak_luma(data, depth, start, stride, tc, second);
            }
            true
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        )))]
        {
            let _ = (data, depth, start, stride, tc, second);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_and_edge_checks_cover_the_last_byte() {
        let kernels = Kernels::default();
        let mut out = [7; 32];
        for stride in [22, 24, usize::MAX] {
            assert!(!kernels.motion_rows(&[1; 91], stride, 10, &mut out, 16, Some(&[1; 8])));
        }
        assert!(!kernels.motion_rows(&[1; 128], 24, 16, &mut out, 16, Some(&[1; 8])));
        assert!(!kernels.motion_rows(&[1; 128], 24, 10, &mut out, 0, Some(&[1; 8])));
        assert_eq!(out, [7; 32]);
        let mut pixels = [100; 63];
        for (start, steps) in [
            (4, [1, 8]),
            (16, [4, 1]),
            (3, [1, 8]),
            (16, [usize::MAX, 1]),
        ] {
            assert!(!kernels.luma(&mut pixels, 10, start, steps, 64, 4));
        }
        assert_eq!(pixels, [100; 63]);
    }

    #[test]
    fn byte_filters_reject_short_or_overflowing_rectangles_without_writes() {
        let kernels = Kernels::default();
        let mut buf = [91; 63];
        for (start, steps) in [
            (1, [1, 4]),
            (8, [usize::MAX, 1]),
            (2, [1, usize::MAX]),
            (8, [4, 1]),
        ] {
            assert!(!kernels.chroma8(&mut buf[..15], start, steps, 3));
        }
        for layout in [
            [32, 32, 2],
            [15, 15, 1],
            [31, 32, 1],
            [usize::MAX, 32, 4],
            [usize::MAX, 32, 2],
            [33, 32, 0],
        ] {
            assert!(!kernels.sao8_block(&[7; 66], &mut buf, 1, layout, Sao::Edge(1), [3; 4]));
        }
        for (start, step) in [(0, 1), (1, 2), (2, 1), (usize::MAX, 1), (1, usize::MAX)] {
            assert!(!kernels.sao8_block(
                &[7; 34],
                &mut buf,
                start,
                [32, 32, 1],
                Sao::Edge(step),
                [3; 4]
            ));
        }
        assert!(!kernels.sao8_block(&[7; 34], &mut buf, 1, [32, 32, 1], Sao::Band(3), [128; 4]));
        // In the 10-bit path a partial word cannot complete either
        // the final output or the right neighbour of the last sample.
        assert!(!kernels.sao_block(&[7; 68], &mut buf, 1, 10, [32, 32, 1], Sao::Edge(1), [3; 4]));
        assert!(!kernels.sao_block(&[7; 35], &mut buf, 1, 10, [16, 16, 1], Sao::Edge(1), [3; 4]));
        assert!(!kernels.sao_block(
            &[7; 68],
            &mut buf,
            1,
            10,
            [16, 16, 1],
            Sao::Band(3),
            [128; 4]
        ));
        assert_eq!(buf, [91; 63]);
    }

    #[test]
    fn ceilings_are_checked_against_host_features() {
        use Acceleration::*;
        #[cfg(not(target_arch = "x86_64"))]
        let available = Scalar;
        #[cfg(target_arch = "x86_64")]
        let mut available = Scalar;
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("sse4.1") {
            available = Sse41;
        }
        assert_eq!(Kernels::new(Scalar).level(), Scalar);
        assert_eq!(Kernels::new(Sse41).level(), available);
        #[cfg(target_arch = "x86_64")]
        if available == Sse41 && std::is_x86_feature_detected!("avx2") {
            available = Avx2;
        }
        assert_eq!(Kernels::new(Avx2).level(), available);
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        let neon = if std::arch::is_aarch64_feature_detected!("neon") {
            Neon
        } else {
            Scalar
        };
        #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
        let neon = Scalar;
        assert_eq!(Kernels::new(Neon).level(), neon);
        assert_eq!(
            Kernels::default().level(),
            if neon == Neon { Neon } else { available }
        );
        assert!("unknown".parse::<Acceleration>().is_err());
    }

    #[test]
    fn dequant_inverse8_matches_separate_passes() {
        let input: [i32; 64] =
            std::array::from_fn(|i| [i32::MIN, i32::MAX, -32768, 32767, -1, 1, -3, 0, 5][i % 9]);
        for level in [
            Acceleration::Scalar,
            Acceleration::Sse41,
            Acceleration::Avx2,
            Acceleration::Neon,
        ] {
            let k = Kernels::new(level);
            let enabled = matches!(k.level(), Acceleration::Avx2 | Acceleration::Neon);
            for factor in [0, 1, 40, 57, 1024, 65535, 65536] {
                let mut block = input;
                let ok = k.dequant_inverse8(&mut block, factor);
                assert_eq!(ok, enabled && (1..=65535).contains(&factor));
                if ok {
                    let mut expected = input.map(|v| {
                        (v.wrapping_mul(factor as i32).wrapping_add(2) >> 2).clamp(-32768, 32767)
                    });
                    assert!(k.inverse8(&mut expected, 12, None));
                    assert_eq!(block, expected, "{level:?} factor={factor}");
                } else {
                    assert_eq!(block, input);
                }
            }
        }
    }

    #[test]
    fn expanded_weight_rows_match_wide_dequant() {
        fn check<const N: usize>(k: Kernels) {
            let weights = std::array::from_fn(|i| (i as u8).wrapping_mul(59));
            let input: Vec<i32> = (0..N * N)
                .map(|i| [-32768, 32767, 0, -1, 1, -1023, 139][i % 7])
                .collect();
            for (level, shift) in [(40, 1u8), (57, 6), (72, 16)] {
                let mut coeff = input.clone();
                if !k.dequant_list::<N>(&mut coeff, &weights, 255, level, shift) {
                    assert_eq!(k.level(), Acceleration::Scalar);
                    assert_eq!(coeff, input);
                    continue;
                }
                for (i, (&result, &raw)) in coeff.iter().zip(&input).enumerate() {
                    let column = (i % N) * 8 / N;
                    let row = (i / N) * 8 / N;
                    let weight = if i == 0 && N > 8 {
                        255
                    } else {
                        weights[row * 8 + column]
                    };
                    let scaled = i64::from(raw) * i64::from(weight) * i64::from(level);
                    let rounded = (scaled + (1i64 << (shift - 1))) >> shift;
                    assert_eq!(i64::from(result), rounded.clamp(-32768, 32767));
                }
            }
        }
        for ceiling in [
            Acceleration::Scalar,
            Acceleration::Sse41,
            Acceleration::Avx2,
            Acceleration::Neon,
        ] {
            let k = Kernels::new(ceiling);
            check::<8>(k);
            check::<16>(k);
            check::<32>(k);
        }
    }

    #[test]
    fn large_transform_declines_wrong_spans_and_shifts_without_writing() {
        let kernels = Kernels::default();
        let weights = PackedDct::new(&[[0; 32]; 32]);
        let mut data = [42; 1025];
        for len in [255, 257, 1023, 1025] {
            assert!(!kernels.inverse_large(&mut data[..len], &weights, 12));
        }
        for shift in [0, 3, 13, u8::MAX] {
            assert!(!kernels.inverse_large(&mut data[..256], &weights, shift));
        }
        assert_eq!(data, [42; 1025]);
    }

    #[test]
    fn large_angular_windows_are_bounded_before_writing() {
        fn check<const N: usize>() {
            let k = Kernels::default();
            let input: Vec<u8> = (0..=4 * N).map(|i| i as u8).collect();
            let res = vec![0; N * N];
            let mut out = vec![0xaa; N * N];
            let last = input.len() - (N - 1) - 16;
            let mut groups = [(last, [[0; 32]; 2]); 2];
            for (_, taps) in &mut groups {
                taps[0].fill(15);
                taps[1].fill(16);
            }
            let vertical = LargeAngle::Vertical(32);
            for invalid in [-33, 33, i32::MIN, i32::MAX] {
                assert!(!k.angular_large::<N>(
                    &input,
                    &res,
                    &mut out,
                    N,
                    LargeAngle::Vertical(invalid)
                ));
            }
            for invalid in [last + 1, usize::MAX] {
                let mut bad = groups;
                bad[N / 16 - 1].0 = invalid;
                assert!(!k.angular_large::<N>(
                    &input,
                    &res,
                    &mut out,
                    N,
                    LargeAngle::Horizontal(&bad)
                ));
            }
            assert!(!k.angular_large::<N>(&input[..4 * N], &res, &mut out, N, vertical));
            assert!(!k.angular_large::<N>(&input, &res[..N * N - 1], &mut out, N, vertical));
            assert!(!k.angular_large::<N>(&input, &res, &mut out[..N * N - 1], N, vertical));
            assert!(!k.angular_large::<N>(&input, &res, &mut out, N - 1, vertical));
            assert!(!k.angular_large::<N>(&input, &res, &mut out, usize::MAX, vertical));
            assert!(out.iter().all(|&v| v == 0xaa));
            for direction in [vertical, LargeAngle::Horizontal(&groups)] {
                let ran = k.angular_large::<N>(&input, &res, &mut out, N, direction);
                assert_eq!(
                    ran,
                    matches!(k.level(), Acceleration::Avx2 | Acceleration::Neon)
                );
                if ran {
                    assert_eq!(out[N * N - 1], input[4 * N]);
                }
                out.fill(0xaa);
            }
        }
        check::<16>();
        check::<32>();
    }

    #[test]
    fn fused_planar_preserves_row_padding_and_clips_extreme_residuals() {
        fn check<const N: usize>() {
            let k = Kernels::new(Acceleration::Avx2);
            let stride = N + 3;
            let edge: Vec<i32> = (0..4 * N + 1)
                .map(|i| ((i * i * 11 + i * 31 + 29) & 255) as i32)
                .collect();
            let res: Vec<i32> = (0..N * N)
                .map(|i| match i {
                    0 => i32::MIN,
                    1 => i32::MAX,
                    _ => ((i * 13) % 283) as i32 - 141,
                })
                .collect();
            let len = (N - 1) * stride + N;
            let mut dst = vec![0xaa; len];
            assert!(!k.planar8::<N>(&edge, &res, &mut dst, usize::MAX));
            assert!(!k.planar8::<N>(&edge, &res[..N * N - 1], &mut dst, stride));
            assert!(!k.planar8::<N>(&edge[..4 * N], &res, &mut dst, stride));
            assert!(!k.planar8::<N>(&edge, &res, &mut dst[..len - 1], stride));
            assert_eq!(dst, vec![0xaa; len]);
            let ran = k.planar8::<N>(&edge, &res, &mut dst, stride);
            assert_eq!(ran, k.level() == Acceleration::Avx2);
            let mut expected = vec![0xaa; len];
            if ran {
                for y in 0..N {
                    for x in 0..N {
                        let pred = ((N - 1 - x) as i32 * edge[2 * N - 1 - y]
                            + (x + 1) as i32 * edge[3 * N + 1]
                            + (N - 1 - y) as i32 * edge[2 * N + 1 + x]
                            + (y + 1) as i32 * edge[N - 1]
                            + N as i32)
                            / (2 * N) as i32;
                        expected[y * stride + x] =
                            res[y * N + x].saturating_add(pred).clamp(0, 255) as u8;
                    }
                }
            }
            assert_eq!(dst, expected);
        }
        check::<8>();
        check::<16>();
        check::<32>();
    }

    #[test]
    fn refused_spans_are_never_touched() {
        for ceiling in [
            Acceleration::Scalar,
            Acceleration::Sse41,
            Acceleration::Avx2,
            Acceleration::Neon,
        ] {
            let k = Kernels::new(ceiling);
            let mut v = [11; 16];
            let mut b = [31; 64];
            assert!(!k.fir(&[0; 32], &mut v, usize::MAX, &[1; 4], 2));
            assert!(!k.fir(&[0; 22], &mut v, 1, &[1; 8], 0));
            assert!(!k.fir(&[0; 24], &mut v[..15], 1, &[1; 8], 0));
            assert!(!k.sao(&[0; 64], &mut b, 0, 8, Sao::Edge(1), [0; 4]));
            assert!(!k.sao(&[0; 80], &mut b, 1, 10, Sao::Edge(usize::MAX), [0; 4]));
            assert!(!k.weak_luma(&mut b, 10, 16, 8, 1, [true; 2]));
            assert!(!k.weak_luma(&mut b, 8, usize::MAX, 8, 1, [true; 2]));
            assert!(!k.inverse4(&mut v, 65536, 7, 12, true));
            assert!(!k.inverse4(&mut v, 1, 0, 12, false));
            assert!(!k.inverse4(&mut v, 1, 5, 13, true));
            let mut wide = [23; 64];
            let weights = [7; 64];
            assert!(!k.dequant_list::<4>(&mut v, &weights, 16, 40, 3));
            assert!(!k.dequant_list::<8>(&mut wide[..63], &weights, 16, 40, 3));
            assert!(!k.dequant_list::<8>(&mut wide, &weights, 16, 40, 0));
            assert!(!k.dequant_list::<8>(&mut wide, &weights, 16, 73, 1));
            assert!(!k.inverse8(&mut wide, 0, None));
            assert!(!k.inverse8(&mut wide, 12, Some((&mut b[..63], 8))));
            assert!(!k.inverse8(&mut wide, 12, Some((&mut b, usize::MAX))));
            assert_eq!(wide, [23; 64]);
            assert!(!k.dequant(&mut v, 65536, 7));
            assert!(!k.planar(4, &[0; 8], &[0; 8], &mut v));
            assert!(!k.dct::<8>(&mut v, &[[0; 32]; 32], 7));
            assert_eq!(v, [11; 16]);
            assert_eq!(b, [31; 64]);
        }
    }
}
