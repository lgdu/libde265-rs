// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: port of libde265 v1.1.3 image.cc and de265.cc image accessors.
use crate::{error::*, guard, write_out, Handle};
use de265_core::{
    nal::NalHeader,
    params::Chroma,
    video::{plane_stride, DisplayPlanes, Output, SharedPlanes},
    ColourInfo,
};
use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void};
use std::ptr::{self, null, null_mut};

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Spec {
    format: c_int,
    width: c_int,
    height: c_int,
    alignment: c_int,
    crop_left: c_int,
    crop_right: c_int,
    crop_top: c_int,
    crop_bottom: c_int,
    visible_width: c_int,
    visible_height: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Allocation {
    get: Option<unsafe extern "C" fn(*mut Handle, *mut Spec, *mut Image, *mut c_void) -> c_int>,
    release: Option<unsafe extern "C" fn(*mut Handle, *mut Image, *mut c_void)>,
}

static DEFAULT: Allocation = Allocation {
    get: Some(allocate),
    release: Some(release),
};

#[derive(Clone, Copy)]
pub(crate) struct Allocator {
    pub functions: Allocation,
    pub data: *mut c_void,
}

impl Default for Allocator {
    fn default() -> Self {
        Self {
            functions: DEFAULT,
            data: null_mut(),
        }
    }
}

struct Plane {
    owned: Vec<u8>,
    data: *mut u8,
    stride: c_int,
    user: *mut c_void,
}

// Rust 1.85 does not implement Default for raw pointers.
impl Default for Plane {
    fn default() -> Self {
        Self {
            owned: Vec::new(),
            data: null_mut(),
            stride: 0,
            user: null_mut(),
        }
    }
}

// Only the opaque address crosses the ABI. Each picture keeps a snapshot of
// the allocator so changing the context's allocator cannot mix release pairs.
pub(crate) struct Image {
    spec: Spec,
    chroma: Chroma,
    depths: [u8; 3],
    planes: [Plane; 3],
    shared: Option<SharedPlanes>,
    pts: i64,
    user: Cell<*mut c_void>,
    header: NalHeader,
    colour: Option<ColourInfo>,
    ctx: *mut Handle,
    allocator: Option<Allocator>,
    allocating: bool,
}

impl Image {
    // Only an adopted output has no release callback. Leave every
    // callback-backed allocation intact for its matching release.
    pub(crate) fn recycle(&mut self, decoder: &mut de265_core::video::Decoder) {
        if self.allocator.is_some() {
            return;
        }
        if let Some(shared) = self.shared.take() {
            decoder.recycle_shared(shared);
        } else {
            decoder.recycle_planes(std::array::from_fn(|c| {
                std::mem::take(&mut self.planes[c].owned)
            }));
        }
    }

    // Account for output images retained by the adapter after the core has
    // handed them off. External buffers are charged by their declared stride.
    pub(crate) fn storage_bytes(&self) -> u64 {
        // Pooled mono images still own both inactive plane guards.
        let count = if self.allocator.is_none() {
            self.planes.len()
        } else {
            self.chroma.components()
        };
        (0..count)
            .map(|c| {
                let rows = self.spec.height as u64 / self.chroma.subsampling(c).1 as u64;
                rows * self.planes[c].stride.max(0) as u64 + 16
            })
            .sum()
    }

    fn bytes(&self, channel: usize) -> usize {
        usize::from(self.depths[channel].div_ceil(8))
    }

    fn visible(&self, channel: usize) -> *mut u8 {
        let p = &self.planes[channel];
        if p.data.is_null() {
            return null_mut();
        }
        p.data
            .wrapping_add(self.visible_offset(channel, p.stride.max(0) as usize))
    }

    fn visible_offset(&self, channel: usize, stride: usize) -> usize {
        let (sx, sy) = self.chroma.subsampling(channel);
        let x = self.spec.crop_left as usize / sx;
        let y = self.spec.crop_top as usize / sy;
        y * stride + x * self.bytes(channel)
    }

    fn coded_stride(&self, channel: usize) -> usize {
        let width = self.spec.width as usize / self.chroma.subsampling(channel).0;
        plane_stride(width) * self.bytes(channel)
    }

    // Transfer only the default allocator's read-only views. A Vec<u8> can
    // have a weakly aligned base on some targets. Keep such sources for
    // the same direct row copy used by an explicitly installed allocator.
    fn take_planes(&mut self, planes: &mut Option<DisplayPlanes>) -> Result<bool, c_int> {
        let Some(source) = planes.as_ref() else {
            return Ok(false);
        };
        let count = self.chroma.components();
        for c in 0..count {
            let data = match source {
                DisplayPlanes::Owned(owned) => &owned[c][..],
                DisplayPlanes::Shared(shared) => shared.guarded(c),
            };
            if data.as_ptr().align_offset(16) != 0 {
                return Ok(false);
            }
        }
        match planes.take().ok_or(INVALID)? {
            DisplayPlanes::Owned(owned) => {
                for (c, (plane, mut data)) in self.planes.iter_mut().zip(owned).enumerate() {
                    if c < count {
                        if data.capacity() - data.len() < 16 {
                            return Err(INVALID);
                        }
                        data.resize(data.len() + 16, 0);
                    }
                    // Keep even the inactive buffers for the mono plane pool.
                    plane.owned = data;
                }
            }
            DisplayPlanes::Shared(shared) => self.shared = Some(shared),
        }
        for c in 0..count {
            let rows = self.spec.height as usize / self.chroma.subsampling(c).1;
            let stride = self.coded_stride(c);
            let plane = &mut self.planes[c];
            let data = self
                .shared
                .as_ref()
                .map_or(plane.owned.as_slice(), |owner| owner.guarded(c));
            if data.len() != stride * rows + 16 {
                return Err(INVALID);
            }
            // get_image_plane returns const uint8_t*. set_image_plane only
            // accepts changes during callbacks, so DPB pixels stay immutable.
            plane.data = data.as_ptr().cast_mut();
            plane.stride = stride as c_int;
        }
        self.allocating = false;
        Ok(true)
    }

    /// The caller ensures that the C callback and its userdata remain valid
    /// through release, and that each supplied plane spans the coded dimensions.
    pub(crate) unsafe fn new(
        ctx: *mut Handle,
        alloc: Option<Allocator>,
        output: Output,
        planes: &mut Option<DisplayPlanes>,
    ) -> Result<Box<Self>, c_int> {
        let frame = output.frame;
        let [crop_left, crop_right, crop_top, crop_bottom] = output.crop.map(|v| v as c_int);
        let chroma = frame.format.chroma;
        let mut spec = Spec {
            format: match chroma {
                Chroma::Mono => 1,
                Chroma::Yuv420 => 2,
                Chroma::Yuv422 => 3,
                Chroma::Yuv444 => 4,
            },
            width: frame.width as c_int + crop_left + crop_right,
            height: frame.height as c_int + crop_top + crop_bottom,
            alignment: 16,
            crop_left,
            crop_right,
            crop_top,
            crop_bottom,
            visible_width: frame.width as c_int,
            visible_height: frame.height as c_int,
        };
        let mut image = crate::try_box(Self {
            spec,
            chroma,
            depths: [
                frame.format.luma_depth,
                frame.format.chroma_depth,
                frame.format.chroma_depth,
            ],
            planes: Default::default(),
            shared: None,
            pts: output.tag.pts,
            user: Cell::new(output.tag.user_data as *mut c_void),
            header: output.header,
            colour: frame.colour.map(abi_colour),
            ctx,
            allocator: None,
            allocating: true,
        })
        .ok_or(NO_MEMORY)?;
        if alloc.is_none() && image.take_planes(planes)? {
            return Ok(image);
        }
        let alloc = alloc.unwrap_or_default();
        let (Some(get), Some(_)) = (alloc.functions.get, alloc.functions.release) else {
            return Err(INVALID);
        };
        // Pass a copy of the spec. Callback edits cannot change our bounds.
        if unsafe { get(ctx, &mut spec, &mut *image, alloc.data) } == 0 {
            return Err(NO_MEMORY);
        }
        image.allocating = false;
        image.allocator = Some(alloc);
        // A successful get must be released even on a layout error. Check
        // every plane before writing the first byte into external storage.
        for c in 0..chroma.components() {
            let (sx, sy) = chroma.subsampling(c);
            let p = &image.planes[c];
            let stride = usize::try_from(p.stride).map_err(|_| INVALID)?;
            let bytes = image.bytes(c);
            if p.data.is_null()
                || stride < image.spec.width as usize / sx * bytes
                || stride % bytes != 0
                || stride
                    .checked_mul(image.spec.height as usize / sy)
                    .is_none_or(|n| n > isize::MAX as usize)
            {
                return Err(INVALID);
            }
        }
        for c in 0..chroma.components() {
            let (sx, sy) = chroma.subsampling(c);
            let stride = image.planes[c].stride as usize;
            let width = frame.width / sx * image.bytes(c);
            let dst = image.visible(c);
            // Both addresses point at the visible window, but the callback
            // chooses its own destination stride. Never expose a writable
            // reference to the decoder's prediction or pooled storage.
            let (src, pitch, offset) = if let Some(planes) = planes.as_ref() {
                let data = match planes {
                    DisplayPlanes::Owned(owned) => &owned[c][..],
                    DisplayPlanes::Shared(shared) => shared.guarded(c),
                };
                let pitch = image.coded_stride(c);
                (data, pitch, image.visible_offset(c, pitch))
            } else {
                (frame.plane(c).ok_or(FAILED)?, width, 0)
            };
            for y in 0..frame.height / sy {
                let start = offset + y * pitch;
                let row = src.get(start..start + width).ok_or(INVALID)?;
                // SAFETY: the allocator supplies writable, non-overlapping planes.
                // The crop and stride checks put the entire visible row in bounds.
                unsafe { ptr::copy_nonoverlapping(row.as_ptr(), dst.add(y * stride), width) };
            }
        }
        Ok(image)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        if let Some(alloc) = self.allocator.take() {
            if let Some(release) = alloc.functions.release {
                // SAFETY: the matching successful get_buffer transfers a lease
                // lasting until this one call. The handle is still alive.
                unsafe { release(self.ctx, self, alloc.data) };
            }
        }
    }
}

unsafe extern "C" fn allocate(
    _: *mut Handle,
    _: *mut Spec,
    image: *mut Image,
    _: *mut c_void,
) -> c_int {
    guard(0, || {
        let Some(img) = (unsafe { image.as_mut() }) else {
            return 0;
        };
        if !img.allocating {
            return 0;
        }
        let align = img.spec.alignment as usize;
        // A delegated allocation can fail partway through. Leave any
        // previously registered planes untouched until all are ready.
        let mut planes: [Plane; 3] = Default::default();
        for (c, plane) in planes.iter_mut().enumerate().take(img.chroma.components()) {
            let (sx, sy) = img.chroma.subsampling(c);
            let stride = (img.spec.width as usize / sx).next_multiple_of(align) * img.bytes(c);
            let rows = img.spec.height as usize / sy;
            // Leave 16 zero bytes after the last row, including alignment slack.
            let Some(size) = rows
                .checked_mul(stride)
                .and_then(|n| n.checked_add(16 + align - 1))
            else {
                return 0;
            };
            let mut owned = Vec::<u8>::new();
            if owned.try_reserve_exact(size).is_err() {
                return 0;
            }
            owned.resize(size, 0);
            let base = owned.as_mut_ptr();
            let data = base.wrapping_add(base.align_offset(align));
            *plane = Plane {
                owned,
                data,
                stride: stride as c_int,
                user: null_mut(),
            };
        }
        img.planes = planes;
        1
    })
}

unsafe extern "C" fn release(_: *mut Handle, image: *mut Image, _: *mut c_void) {
    if let Some(img) = unsafe { image.as_mut() } {
        for plane in &mut img.planes {
            // Only free storage actually owned by the default allocator.
            if !plane.owned.is_empty() {
                *plane = Plane::default();
            }
        }
    }
}

#[no_mangle]
pub(crate) extern "C" fn de265_get_default_image_allocation_functions() -> *const Allocation {
    &DEFAULT
}

#[no_mangle]
unsafe extern "C" fn de265_set_image_plane(
    img: *mut Image,
    c: c_int,
    mem: *mut c_void,
    stride: c_int,
    user: *mut c_void,
) {
    let Some(img) = (unsafe { img.as_mut() }) else {
        return;
    };
    if img.allocating {
        if let Some(p) = img.planes.get_mut(c as usize) {
            p.data = mem.cast();
            p.stride = stride;
            p.user = user;
        }
    }
}

#[no_mangle]
unsafe extern "C" fn de265_get_image_plane(
    img: *const Image,
    c: c_int,
    stride: *mut c_int,
) -> *const u8 {
    let Some(img) = (unsafe { img.as_ref() }) else {
        return null();
    };
    let Some(p) = img.planes.get(c as usize) else {
        return null();
    };
    unsafe { write_out(stride, p.stride) };
    if img.allocating {
        p.data
    } else {
        img.visible(c as usize)
    }
}

#[no_mangle]
unsafe extern "C" fn de265_get_image_plane_user_data(img: *const Image, c: c_int) -> *mut c_void {
    unsafe { img.as_ref() }
        .and_then(|img| img.planes.get(c as usize))
        .map_or(null_mut(), |p| p.user)
}

#[no_mangle]
unsafe extern "C" fn de265_get_image_width(img: *const Image, c: c_int) -> c_int {
    match (unsafe { img.as_ref() }, c) {
        (Some(img), _) if (c as usize) < img.chroma.components() => {
            img.spec.visible_width / img.chroma.subsampling(c as usize).0 as c_int
        }
        _ => 0,
    }
}

#[no_mangle]
unsafe extern "C" fn de265_get_image_height(img: *const Image, c: c_int) -> c_int {
    match (unsafe { img.as_ref() }, c) {
        (Some(img), _) if (c as usize) < img.chroma.components() => {
            img.spec.visible_height / img.chroma.subsampling(c as usize).1 as c_int
        }
        _ => 0,
    }
}

#[no_mangle]
unsafe extern "C" fn de265_get_bits_per_pixel(img: *const Image, c: c_int) -> c_int {
    unsafe { img.as_ref() }
        .and_then(|img| img.depths.get(c as usize))
        .map_or(0, |&v| v.into())
}

#[no_mangle]
unsafe extern "C" fn de265_get_chroma_format(img: *const Image) -> c_int {
    unsafe { img.as_ref() }.map_or(0, |img| img.spec.format - 1)
}

#[no_mangle]
pub(crate) unsafe extern "C" fn de265_get_image_PTS(img: *const Image) -> i64 {
    unsafe { img.as_ref() }.map_or(0, |img| img.pts)
}

#[no_mangle]
unsafe extern "C" fn de265_get_image_user_data(img: *const Image) -> *mut c_void {
    unsafe { img.as_ref() }.map_or(null_mut(), |img| img.user.get())
}

#[no_mangle]
unsafe extern "C" fn de265_set_image_user_data(img: *mut Image, user: *mut c_void) {
    if let Some(img) = unsafe { img.as_ref() } {
        img.user.set(user);
    }
}

#[no_mangle]
unsafe extern "C" fn de265_get_image_NAL_header(
    img: *const Image,
    kind: *mut c_int,
    name: *mut *const c_char,
    layer: *mut c_int,
    tid: *mut c_int,
) {
    let Some(img) = (unsafe { img.as_ref() }) else {
        return;
    };
    let h = img.header;
    let text = match h.unit_type {
        0 => c"TRAIL_N",
        1 => c"TRAIL_R",
        2 => c"TSA_N",
        3 => c"TSA_R",
        4 => c"STSA_N",
        5 => c"STSA_R",
        6 => c"RADL_N",
        7 => c"RADL_R",
        8 => c"RASL_N",
        9 => c"RASL_R",
        16 => c"BLA_W_LP",
        17 => c"BLA_W_RADL",
        18 => c"BLA_N_LP",
        19 => c"IDR_W_RADL",
        20 => c"IDR_N_LP",
        21 => c"CRA_NUT",
        _ => c"INVALID NAL",
    };
    unsafe {
        write_out(kind, h.unit_type.into());
        write_out(name, text.as_ptr());
        write_out(layer, h.layer_id.into());
        write_out(tid, h.temporal_id.into());
    }
}

// Match the metadata exposed by v1.1.3 (vui.cc). libheif can perform a
// different colour conversion when a newer code point is passed through.
// The Rust frame retains the original signalling, including P3 and HLG.
fn abi_colour(mut vui: ColourInfo) -> ColourInfo {
    if matches!(vui.colour_primaries, 0 | 3 | 11..) {
        vui.colour_primaries = 2;
    }
    if matches!(vui.transfer_characteristics, 0 | 3 | 18..) {
        vui.transfer_characteristics = 2;
    }
    if vui.matrix_coefficients >= 11 {
        vui.matrix_coefficients = 2;
    }
    vui
}

macro_rules! colour_getter {
    ($name:ident, $field:ident, $default:expr) => {
        #[no_mangle]
        unsafe extern "C" fn $name(img: *const Image) -> c_int {
            unsafe { img.as_ref() }
                .and_then(|img| img.colour)
                .map_or($default, |v| v.$field.into())
        }
    };
}
colour_getter!(de265_get_image_full_range_flag, full_range, 0);
colour_getter!(de265_get_image_colour_primaries, colour_primaries, 2);
colour_getter!(
    de265_get_image_transfer_characteristics,
    transfer_characteristics,
    2
);
colour_getter!(de265_get_image_matrix_coefficients, matrix_coefficients, 2);

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    #[test]
    fn c_image_matches_upstream_vui_ranges() {
        for value in u8::MIN..=u8::MAX {
            let raw = ColourInfo {
                full_range: true,
                colour_primaries: value,
                transfer_characteristics: value,
                matrix_coefficients: value,
                chroma_location: [2, 3],
            };
            let c = abi_colour(raw);
            assert_eq!(
                c.colour_primaries,
                match value {
                    1 | 4..=10 => value,
                    _ => 2,
                }
            );
            assert_eq!(
                c.transfer_characteristics,
                match value {
                    1 | 4..=17 => value,
                    _ => 2,
                }
            );
            assert_eq!(c.matrix_coefficients, if value <= 10 { value } else { 2 });
            assert!(c.full_range);
            assert_eq!(c.chroma_location, raw.chroma_location);
        }
    }

    #[test]
    fn packed_fallback_preserves_pixels_and_zero_guards() {
        use de265_core::{Frame, PixelFormat};
        let len = 128 * 32 + 2 * 32 * 16;
        let data: Vec<_> = (0..len).map(|i| (i % 251) as u8).collect();
        let expected = data.clone();
        let output = Output {
            poc: 0,
            faulty: false,
            tag: Default::default(),
            header: NalHeader {
                unit_type: 20,
                layer_id: 0,
                temporal_id: 0,
            },
            crop: [0; 4],
            frame: Frame {
                width: 64,
                height: 32,
                colour: None,
                format: PixelFormat {
                    chroma: Chroma::Yuv420,
                    luma_depth: 10,
                    chroma_depth: 8,
                },
                data,
            },
        };
        let image = default_image(output);
        assert!(image.allocator.is_some());
        let mut start = 0;
        for (c, (stride, rows)) in [(128, 32), (32, 16), (32, 16)].into_iter().enumerate() {
            assert_eq!(image.planes[c].stride as usize, stride);
            assert_eq!(image.visible(c).align_offset(16), 0);
            let size = stride * rows;
            // SAFETY: the uncropped default allocation includes a 16-byte zero tail.
            let raw = unsafe { std::slice::from_raw_parts(image.visible(c), size + 16) };
            assert_eq!(&raw[..size], &expected[start..start + size]);
            assert_eq!(&raw[size..], &[0; 16]);
            start += size;
        }
    }

    #[test]
    fn transferred_planes_keep_their_addresses_and_zero_guards() {
        for chroma in [Chroma::Mono, Chroma::Yuv420, Chroma::Yuv422, Chroma::Yuv444] {
            for depth in [8, 10] {
                check_transferred(chroma, depth, 64, [0; 4]);
                // Neither luma nor subsampled chroma is 16 samples wide.
                check_transferred(chroma, depth, 40, [0; 4]);
                check_transferred(chroma, depth, 40, [2, 4, 2, 4]);
            }
        }
    }

    fn check_transferred(chroma: Chroma, depth: u8, width: usize, crop: [u32; 4]) {
        let bytes = usize::from(depth.div_ceil(8));
        let count = chroma.components();
        let owned = std::array::from_fn(|c| {
            let (sx, sy) = chroma.subsampling(c);
            let n = if c < count {
                plane_stride(width / sx) * bytes * (32 / sy)
            } else {
                0
            };
            let mut data = Vec::with_capacity(n + 16);
            data.resize(n, 91);
            data
        });
        let addresses = owned.each_ref().map(|v| v.as_ptr());
        let aligned = addresses[..count].iter().all(|p| p.align_offset(16) == 0);
        let mut output = mixed_depth_output();
        output.crop = crop;
        output.frame.width = width - (crop[0] + crop[1]) as usize;
        output.frame.height = 32 - (crop[2] + crop[3]) as usize;
        output.frame.format.chroma = chroma;
        output.frame.format.luma_depth = depth;
        output.frame.format.chroma_depth = depth;
        output.frame.data.clear();
        let mut planes = Some(DisplayPlanes::Owned(owned));
        // SAFETY: the built-in allocator requires no external callbacks.
        let mut image = unsafe { Image::new(null_mut(), None, output, &mut planes) }.unwrap();
        assert_eq!(planes.is_none(), aligned);
        assert_eq!(image.allocator.is_none(), aligned);
        if aligned {
            let bytes: usize = image.planes[..count].iter().map(|p| p.owned.len()).sum();
            assert_eq!(image.storage_bytes(), (bytes + 16 * (3 - count)) as u64);
        }
        for (c, p) in image.planes.iter().enumerate() {
            if c >= count {
                assert!(p.data.is_null());
                assert_eq!(p.stride, 0);
                continue;
            }
            let (sx, sy) = chroma.subsampling(c);
            let stride = (width / sx).next_multiple_of(16) * bytes;
            let offset = (crop[2] as usize / sy) * stride + crop[0] as usize / sx * bytes;
            assert_eq!(p.stride as usize, stride);
            assert_eq!(image.visible(c), p.data.wrapping_add(offset));
            if aligned {
                assert_eq!(p.data.cast_const(), addresses[c]);
                let n = stride * (32 / sy);
                assert!(p.owned[..n].iter().all(|&v| v == 91));
                assert_eq!(&p.owned[n..], &[0; 16]);
            }
        }
        image.recycle(&mut de265_core::video::Decoder::default());
        if aligned {
            assert!(image.planes.iter().all(|p| p.owned.capacity() == 0));
        }
    }

    fn mixed_depth_output() -> Output {
        use de265_core::{Frame, PixelFormat};
        Output {
            poc: 0,
            faulty: false,
            tag: Default::default(),
            header: NalHeader {
                unit_type: 20,
                layer_id: 0,
                temporal_id: 0,
            },
            crop: [2, 4, 2, 0],
            frame: Frame {
                width: 10,
                height: 6,
                colour: None,
                format: PixelFormat {
                    chroma: Chroma::Yuv420,
                    luma_depth: 10,
                    chroma_depth: 8,
                },
                data: vec![1; 150],
            },
        }
    }

    #[test]
    fn callback_copies_only_visible_rows_after_validating_all_planes() {
        #[repr(align(16))]
        struct Buffers {
            planes: [[u8; 64 * 8 + 16]; 3],
            cr_stride: c_int,
            gets: usize,
            releases: usize,
        }

        unsafe extern "C" fn get(
            _: *mut Handle,
            _: *mut Spec,
            img: *mut Image,
            data: *mut c_void,
        ) -> c_int {
            // SAFETY: the test owns all three initialized planes through release.
            let buffers = unsafe { &mut *data.cast::<Buffers>() };
            buffers.gets += 1;
            if buffers.cr_stride == 0 {
                return 0;
            }
            for (c, stride) in [64, 32, buffers.cr_stride].into_iter().enumerate() {
                let p = buffers.planes[c].as_mut_ptr().cast();
                unsafe { de265_set_image_plane(img, c as c_int, p, stride, null_mut()) };
            }
            1
        }

        unsafe extern "C" fn release(_: *mut Handle, _: *mut Image, data: *mut c_void) {
            // SAFETY: same live userdata as in get.
            unsafe { (*data.cast::<Buffers>()).releases += 1 };
        }

        for (paired, cr_stride) in [(false, 32), (true, 0), (true, 1), (true, 32)] {
            let mut buffers = Buffers {
                planes: [[0; 64 * 8 + 16]; 3],
                cr_stride,
                gets: 0,
                releases: 0,
            };
            let alloc = Allocator {
                functions: Allocation {
                    get: Some(get),
                    release: paired.then_some(release),
                },
                data: ptr::from_mut(&mut buffers).cast(),
            };
            let mut output = mixed_depth_output();
            output.frame.data.clear();
            let mut planes = Some(DisplayPlanes::Owned(
                [32 * 8, 16 * 4, 16 * 4].map(|n| (0..n).map(|i| (i % 251 + 1) as u8).collect()),
            ));
            // SAFETY: callbacks ignore ctx. All registered planes live until release.
            let image = unsafe { Image::new(null_mut(), Some(alloc), output, &mut planes) };
            assert_eq!(buffers.gets, usize::from(paired));
            let Some(DisplayPlanes::Owned(source)) = planes else {
                panic!("callback storage must not take ownership of the source");
            };
            if paired && cr_stride == 32 {
                let image = image.unwrap();
                assert_eq!(buffers.releases, 0);
                // Coded 16x8, visible 10x6. The callback doubles each stride.
                let y = (32, 2 * 32 + 4, 2 * 64 + 4, 20, 6);
                let uv = (16, 16 + 1, 32 + 1, 5, 3);
                for (c, (stride, start, target, width, rows)) in [y, uv, uv].into_iter().enumerate()
                {
                    assert_eq!(
                        image.planes[c].data.cast_const(),
                        buffers.planes[c].as_ptr()
                    );
                    let mut expected = [0; 64 * 8 + 16];
                    for row in 0..rows {
                        let src = start + row * stride;
                        let dst = target + row * 2 * stride;
                        expected[dst..dst + width].copy_from_slice(&source[c][src..src + width]);
                    }
                    assert_eq!(buffers.planes[c], expected);
                }
                drop(image);
            } else {
                assert_eq!(
                    image.err(),
                    Some(if cr_stride == 0 { NO_MEMORY } else { INVALID })
                );
                assert!(buffers.planes.iter().flatten().all(|&v| v == 0));
            }
            assert_eq!(buffers.releases, usize::from(paired && cr_stride != 0));
        }
    }

    fn default_image(output: Output) -> Box<Image> {
        // SAFETY: the built-in callbacks never access the context.
        unsafe { Image::new(null_mut(), None, output, &mut None) }.unwrap()
    }

    #[test]
    fn high_depth_left_top_crop_preserves_visible_words() {
        // Coded 24x8, visible 18x6. Stride and offset are bytes, width is samples.
        let y = (64, 2 * 64 + 8, 18, 6);
        for (depth, chroma, uv) in [
            (10, Chroma::Yuv420, (32, 32 + 4, 9, 3)),
            (12, Chroma::Yuv422, (32, 2 * 32 + 4, 9, 6)),
            (12, Chroma::Yuv444, y),
        ] {
            let mut output = mixed_depth_output();
            output.crop = [4, 2, 2, 0];
            output.frame.width = 18;
            output.frame.format.chroma = chroma;
            output.frame.format.luma_depth = depth;
            output.frame.format.chroma_depth = depth;
            let samples = 18 * 6 + 2 * uv.2 * uv.3;
            let expected: Vec<_> = (0..samples)
                .flat_map(|i| ((1u16 << (depth - 1)) + i as u16).to_le_bytes())
                .collect();
            output.frame.data = expected.clone();
            let image = default_image(output);
            let mut src = 0;
            for (c, (stride, offset, width, rows)) in [y, uv, uv].into_iter().enumerate() {
                let plane = &image.planes[c];
                assert_eq!(plane.stride as usize, stride);
                assert_eq!(image.visible(c), plane.data.wrapping_add(offset));
                let base = plane.owned.as_ptr().align_offset(16) + offset;
                for row in 0..rows {
                    let dst = base + row * stride;
                    assert_eq!(
                        &plane.owned[dst..dst + 2 * width],
                        &expected[src..src + 2 * width]
                    );
                    src += 2 * width;
                }
            }
        }
    }

    #[test]
    fn mixed_depth_crops_and_default_plane_padding() {
        let image = default_image(mixed_depth_output());
        for c in 0..3 {
            let plane = &image.planes[c];
            let stride = if c == 0 { 32 } else { 16 };
            let offset = if c == 0 { 2 * 32 + 4 } else { 16 + 1 };
            assert_eq!(plane.stride as usize, stride);
            assert_eq!(plane.data.align_offset(16), 0);
            assert_eq!(image.visible(c), plane.data.wrapping_add(offset));
            let rows = 8 / image.chroma.subsampling(c).1;
            let size = rows * stride;
            // SAFETY: these bytes are within the allocation owned by plane.
            let raw = unsafe { std::slice::from_raw_parts(plane.data, size + 16) };
            assert!(raw[..offset].iter().all(|&v| v == 0));
            assert_eq!(raw[offset], 1);
            assert_eq!(&raw[size..], &[0; 16]);
        }
    }

    #[test]
    fn c_layout() {
        assert_eq!((size_of::<Spec>(), align_of::<Spec>()), (40, 4));
        assert_eq!(
            [
                offset_of!(Spec, format),
                offset_of!(Spec, width),
                offset_of!(Spec, height),
                offset_of!(Spec, alignment),
                offset_of!(Spec, crop_left),
                offset_of!(Spec, crop_right),
                offset_of!(Spec, crop_top),
                offset_of!(Spec, crop_bottom),
                offset_of!(Spec, visible_width),
                offset_of!(Spec, visible_height)
            ],
            [0, 4, 8, 12, 16, 20, 24, 28, 32, 36]
        );
        let p = size_of::<*const c_void>();
        assert_eq!(
            (
                size_of::<Allocation>(),
                align_of::<Allocation>(),
                offset_of!(Allocation, get),
                offset_of!(Allocation, release)
            ),
            (2 * p, p, 0, p)
        );
    }
}
