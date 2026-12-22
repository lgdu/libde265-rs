// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: libde265 v1.1.3 de265.cc error codes and static C strings.
use de265_core::Error;
use std::ffi::{c_char, c_int};

pub const OK: c_int = 0;
pub const NO_MEMORY: c_int = 7;
pub const FULL: c_int = 9;
pub const WAITING: c_int = 13;
pub const FAILED: c_int = 18;
pub const INVALID: c_int = 21;
pub const UNSUPPORTED: c_int = 502;

pub fn code(err: Error) -> c_int {
    match err {
        Error::ShortNal | Error::MixedInput => INVALID,
        Error::NalTooLarge => 20,
        Error::ImageTooLarge => 19,
        Error::TooManySeiMessages => 1036,
        Error::AllocationFailed | Error::InputQueueFull | Error::PictureBudgetExceeded => NO_MEMORY,
        Error::ThreadStart => 10,
        Error::WorkerFailed => FAILED,
        Error::HashMismatch(_) => 5,
        Error::MissingPictureHash => 14,
        Error::Unsupported(_) => UNSUPPORTED,
        Error::Truncated => 17,
        Error::MissingReference(_) => FAILED,
        _ => 8,
    }
}

#[no_mangle]
extern "C" fn de265_isOK(err: c_int) -> c_int {
    (err == OK || err >= 1000).into()
}

#[no_mangle]
extern "C" fn de265_get_error_text(err: c_int) -> *const c_char {
    match err {
        0 => c"no error",
        1 => c"no such file",
        4 => c"coefficient out of image bounds",
        5 => c"image checksum mismatch",
        6 => c"CTB outside of image area",
        7 => c"out of memory",
        8 => c"coded parameter out of range",
        9 => c"DPB/output queue full",
        10 => c"cannot start decoding threads",
        11 => c"global library initialization failed",
        12 => c"cannot free library data (not initialized",
        13 => c"no more input data, decoder stalled",
        14 => c"SEI data cannot be processed",
        15 => c"command-line parameter error",
        16 => c"first slice missing, cannot decode dependent slice",
        17 => c"premature end of slice data",
        18 => c"unspecified decoding error",
        19 => c"image size exceeds security limit",
        20 => c"NAL unit size exceeds security limit",
        21 => c"invalid argument",
        502 => c"unimplemented decoder feature",
        1000 => c"Cannot run decoder multi-threaded because stream does not support WPP",
        1001 => c"Too many warnings queued",
        1002 => c"Premature end of slice segment",
        1003 => c"Incorrect entry-point offsets",
        1004 => c"CTB outside of image area (concealing stream error...)",
        1005 => c"sps header invalid",
        1006 => c"pps header invalid",
        1007 => c"slice header invalid",
        1008 => c"impossible motion vector scaling",
        1009 => c"non-existing PPS referenced",
        1010 => c"non-existing SPS referenced",
        1011 => c"both predFlags[] are zero in MC",
        1012 => c"non-existing reference picture accessed",
        1013 => c"numMV_P != numMV_Q in deblocking",
        1014 => c"number of short-term ref-pic-sets out of range",
        1015 => c"short-term ref-pic-set index out of range",
        1016 => c"faulty reference picture list",
        1017 => c"end_of_sub_stream_one_bit not set to 1 when it should be",
        1018 => c"maximum number of reference pictures exceeded",
        1019 => c"invalid chroma format in SPS header",
        1020 => c"slice segment address invalid",
        1021 => c"dependent slice with address 0",
        1022 => c"number of threads limited to maximum amount",
        1023 => c"non-existing long-term reference candidate specified in slice header",
        1024 => c"cannot apply SAO because we ran out of memory",
        1025 => c"SPS header missing, cannot decode SEI",
        1026 => c"collocated motion-vector is outside image area",
        1027 => c"PCM bit-depth too large",
        1028 => c"Bit-depth of reference image does not match current image",
        1029 => c"Size of reference image does not match current size in SPS",
        1030 => c"Chroma format of current image does not match chroma in SPS",
        1031 => c"Bit-depth of current image does not match SPS",
        1032 => c"Chroma format of reference image does not match current image",
        1033 => c"Access with invalid slice header index",
        1034 => c"Transform block split below minimum transform size",
        1035 => c"Rice parameter or StatCoeff out of range, clamped",
        1036 => c"number of SEI messages exceeds security limit, dropped",
        1037 => c"slice segment address not increasing within picture, slice segment dropped",
        _ => c"unknown error",
    }
    .as_ptr()
}
