// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: port of the two libde265 v1.1.3 quality.cc functions imported
// by the upstream dec265 executable in addition to the public C API.
// Linux uses the Itanium C++ names and the C calling convention for these
// free functions. Eager binding requires both even when -m is not selected.
use std::ffi::c_int;

#[export_name = "_Z3MSEPKhiS0_iii"]
unsafe extern "C" fn mse(
    img: *const u8,
    img_stride: c_int,
    reference: *const u8,
    ref_stride: c_int,
    width: c_int,
    height: c_int,
) -> f64 {
    if img.is_null() || reference.is_null() || width <= 0 || height <= 0 {
        return f64::NAN;
    }
    let mut sum = 0.0;
    for y in 0..height as isize {
        // SAFETY: callers provide two 8-bit planes, each row readable for
        // width bytes. Only the current row is borrowed, excluding padding.
        let (a, b) = unsafe {
            let a = img.offset(y * img_stride as isize);
            let b = reference.offset(y * ref_stride as isize);
            (
                std::slice::from_raw_parts(a, width as usize),
                std::slice::from_raw_parts(b, width as usize),
            )
        };
        let mut line = 0u32;
        for (&left, &right) in a.iter().zip(b) {
            let delta = u32::from(left.abs_diff(right));
            line = line.wrapping_add(delta * delta);
        }
        sum += f64::from(line) / f64::from(width);
    }
    sum / f64::from(height)
}

#[export_name = "_Z4PSNRd"]
extern "C" fn psnr(mse: f64) -> f64 {
    if mse == 0.0 {
        return 99.99999;
    }
    10.0 * (255.0 * 255.0 / mse).log10()
}

#[cfg(test)]
mod tests {
    #[test]
    fn independent_strides_and_identical_pixels() {
        let a = [0, 10, 255, 6, 255];
        let b = [1, 8, 3, 251];
        let error = unsafe { super::mse(a.as_ptr(), 3, b.as_ptr(), 2, 2, 2) };
        assert_eq!(error, 7.5);
        assert_eq!(super::psnr(0.0), 99.99999);
        assert_eq!(super::psnr(255.0 * 255.0), 0.0);
    }
}
