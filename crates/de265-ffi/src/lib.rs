// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (c) 2013-2014 struktur AG, Dirk Farin <farin@struktur.de>
// 2026-12-15: Rust port of the libde265 v1.1.3 C interface in de265.cc.
//! C entry points for the HEVC decoder. See include/libde265/de265.h.
//!
//! Callers must serialize access to each live handle, respect image lifetimes,
//! supply valid readable inputs and writable outputs, and never unwind or
//! longjmp through a callback. Only image accessors may be used from an
//! allocation callback. Foreign buffers must satisfy the header's contract.
#![deny(unsafe_op_in_unsafe_fn)]

mod decoder;
mod error;
mod image;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod quality;

use de265_core::nal::{InputTag, NalParser, DEFAULT_MAX_NAL_SIZE};
use decoder::State;
use error::*;
use image::{Allocation, Allocator, Image};
use std::{
    cell::{RefCell, UnsafeCell},
    ffi::{c_char, c_int, c_void},
    panic::{catch_unwind, AssertUnwindSafe},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering::Relaxed},
};

fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

// SAFETY: a non-null out-parameter must be aligned and writable for T.
// Use write rather than forming a reference to uninitialized C storage.
unsafe fn write_out<T>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write(value) };
    }
}

static USERS: AtomicUsize = AtomicUsize::new(0);
static LOG_DISABLED: AtomicBool = AtomicBool::new(false);
static VERBOSITY: AtomicI32 = AtomicI32::new(0);

fn verbose() -> bool {
    !LOG_DISABLED.load(Relaxed) && VERBOSITY.load(Relaxed) > 0
}

#[no_mangle]
extern "C" fn de265_disable_logging() {
    LOG_DISABLED.store(true, Relaxed);
}

#[no_mangle]
extern "C" fn de265_set_verbosity(level: c_int) {
    VERBOSITY.store(level, Relaxed);
}

#[no_mangle]
extern "C" fn de265_get_version() -> *const c_char {
    c"1.1.3".as_ptr()
}
#[no_mangle]
extern "C" fn de265_get_version_number() -> u32 {
    0x0101_0300
}
#[no_mangle]
extern "C" fn de265_get_version_number_major() -> c_int {
    1
}
#[no_mangle]
extern "C" fn de265_get_version_number_minor() -> c_int {
    1
}
#[no_mangle]
extern "C" fn de265_get_version_number_maintenance() -> c_int {
    3
}

#[no_mangle]
extern "C" fn de265_init() -> c_int {
    USERS.fetch_add(1, Relaxed);
    OK
}

#[no_mangle]
extern "C" fn de265_free() -> c_int {
    #[allow(deprecated)] // try_update is newer than the Rust 1.85 MSRV.
    match USERS.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1)) {
        Ok(_) => OK,
        Err(_) => 12,
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Limits {
    version: u8,
    pixels: u32,
    nal: u32,
    sei: u32,
}

static DISABLED: Limits = Limits {
    version: 1,
    pixels: 0,
    nal: 0,
    sei: 0,
};

struct Handle {
    // This field has a stable writable address independent of State borrows.
    limits: UnsafeCell<Limits>,
    state: RefCell<State>,
}

// Box::new aborts on allocation failure and Box::try_new is unstable on 1.85.
fn try_box<T>(value: T) -> Option<Box<T>> {
    use std::alloc::{alloc, Layout};
    let layout = Layout::new::<T>();
    if layout.size() == 0 {
        return Some(Box::new(value));
    }
    // SAFETY: For a nonzero size, use the global allocator with Box's
    // exact layout and initialize the storage before transferring ownership.
    unsafe {
        let ptr = alloc(layout).cast::<T>();
        if ptr.is_null() {
            return None;
        }
        ptr.write(value);
        Some(Box::from_raw(ptr))
    }
}

#[no_mangle]
extern "C" fn de265_new_decoder() -> *mut Handle {
    guard(null_mut(), || {
        let Some(handle) = try_box(Handle {
            limits: UnsafeCell::new(Limits {
                version: 1,
                pixels: 8192 * 8192,
                nal: DEFAULT_MAX_NAL_SIZE as u32,
                sei: 256,
            }),
            state: RefCell::new(State::new()),
        }) else {
            return null_mut();
        };
        if de265_init() != OK {
            return null_mut();
        }
        Box::into_raw(handle)
    })
}

#[no_mangle]
unsafe extern "C" fn de265_free_decoder(ctx: *mut Handle) -> c_int {
    guard(FAILED, || {
        let Some(handle) = (unsafe { ctx.as_ref() }) else {
            return INVALID;
        };
        // Release images while the handle is still valid and re-entry blocked.
        let Ok(mut state) = handle.state.try_borrow_mut() else {
            return INVALID;
        };
        state.reset();
        drop(state);
        // SAFETY: each successful new_decoder transfers one box to the caller.
        unsafe { drop(Box::from_raw(ctx)) };
        de265_free()
    })
}

#[no_mangle]
unsafe extern "C" fn de265_get_security_limits(ctx: *mut Handle) -> *mut Limits {
    unsafe { ctx.as_ref() }.map_or(null_mut(), |h| h.limits.get())
}

#[no_mangle]
unsafe extern "C" fn de265_set_security_limits(ctx: *mut Handle, src: *const Limits) {
    let Some(handle) = (unsafe { ctx.as_ref() }) else {
        return;
    };
    let dst = handle.limits.get();
    // Only the version byte is guaranteed for older layouts. Copy by value
    // before writing because src may itself be the live limits pointer.
    unsafe {
        if !src.is_null() && (*src).version >= 1 && (*dst).version >= 1 {
            let limits = src.read();
            dst.write(Limits {
                version: (*dst).version,
                ..limits
            });
        }
    }
}

#[no_mangle]
extern "C" fn de265_get_disabled_security_limits() -> *const Limits {
    &DISABLED
}

// Common boundary for serialized context calls. Reentrant calls from a C
// allocator fail instead of creating a second mutable reference to State.
macro_rules! context_fn {
    (fn $name:ident($ctx:ident $(, $arg:ident: $ty:ty)*) -> $ret:ty,
        $invalid:expr, $panic:expr, |$s:ident, $limits:ident| $body:block) => {
        #[no_mangle]
        unsafe extern "C" fn $name($ctx: *mut Handle, $($arg: $ty),*) -> $ret {
            guard($panic, || {
                // SAFETY: caller owns a live, serialized decoder context.
                let invalid = $invalid;
                let Some(handle) = (unsafe { $ctx.as_ref() }) else { return invalid };
                let Ok(mut state) = handle.state.try_borrow_mut() else { return invalid };
                let $limits = unsafe { *handle.limits.get() };
                let $s = &mut *state;
                $body
            })
        }
    };
}

context_fn!(fn de265_start_worker_threads(_ctx, count: c_int) -> c_int, INVALID, FAILED, |s, _l| {
    // v1.1.3 ignores non-positive requests and silently caps the count at 32.
    if count > 0 { s.start_workers(count as usize) } else { OK }
});

unsafe fn push(
    s: &mut State,
    limits: Limits,
    data: *const c_void,
    len: c_int,
    tag: InputTag,
    nal: bool,
) -> c_int {
    if len < 0 || (nal && len < 2) || (len > 0 && data.is_null()) {
        return INVALID;
    }
    if nal && limits.nal != 0 && len as u32 > limits.nal {
        // v1.1.3 accepts the new boundary before checking the length cap.
        // Do not construct a slice from the rejected payload.
        s.parser.clear_end_of_frame();
        return 20;
    }
    // SAFETY: a nonempty input spans len readable bytes for the duration
    // of this call. NalParser copies them before returning.
    let bytes = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data.cast(), len as usize) }
    };
    s.parser.set_max_nal_size(limits.nal as usize);
    let result = if nal {
        s.parser.push_nal(bytes, tag)
    } else {
        s.parser.push_data(bytes, tag)
    };
    result.map_or_else(code, |_| OK)
}

context_fn!(fn de265_push_data(ctx, data: *const c_void, len: c_int, pts: i64, user: *mut c_void) -> c_int, INVALID, FAILED, |s, limits| {
    unsafe { push(s, limits, data, len, InputTag { pts, user_data: user as usize }, false) }
});

context_fn!(fn de265_push_NAL(ctx, data: *const c_void, len: c_int, pts: i64, user: *mut c_void) -> c_int, INVALID, FAILED, |s, limits| {
    unsafe { push(s, limits, data, len, InputTag { pts, user_data: user as usize }, true) }
});

fn at_boundary(s: &mut State) -> &mut NalParser {
    // v1.1.3 checks the per-NAL cap during input, never when committing
    // the pending Annex B unit (including up to two undecided zeroes).
    // The next push reads the live cap again.
    s.parser.set_max_nal_size(0);
    &mut s.parser
}

fn end(s: &mut State, f: fn(&mut NalParser) -> de265_core::Result<()>) {
    if let Err(e) = f(at_boundary(s)) {
        s.deferred_error = Some(code(e));
    }
}

context_fn!(fn de265_push_end_of_NAL(ctx) -> (), (), (), |s, _l| {
    end(s, NalParser::push_end_of_nal);
});
context_fn!(fn de265_push_end_of_frame(ctx) -> (), (), (), |s, _l| {
    end(s, NalParser::push_end_of_frame);
});
context_fn!(fn de265_flush_data(ctx) -> c_int, INVALID, FAILED, |s, _l| {
    at_boundary(s).flush().map_or_else(code, |_| OK)
});

context_fn!(fn de265_get_number_of_input_bytes_pending(ctx) -> c_int, 0, 0, |s, _l| {
    c_int::try_from(s.parser.pending_bytes()).unwrap_or(c_int::MAX)
});
context_fn!(fn de265_get_number_of_NAL_units_pending(ctx) -> c_int, 0, 0, |s, _l| {
    c_int::try_from(s.parser.pending_units()).unwrap_or(c_int::MAX)
});

context_fn!(fn de265_decode(ctx, more: *mut c_int) -> c_int, INVALID, FAILED, |s, limits| {
    unsafe { write_out(more, 0) };
    let (status, next) = unsafe { s.decode(ctx, limits, None) };
    unsafe { write_out(more, next) };
    status
});

context_fn!(fn de265_decode_data(ctx, data: *const c_void, len: c_int) -> c_int, INVALID, FAILED, |s, limits| {
    // v1.1.3 treats every non-positive length as a flush.
    if len <= 0 {
        if let Err(err) = at_boundary(s).flush() { return code(err); }
    } else {
        let err = unsafe { push(s, limits, data, len, InputTag::default(), false) };
        if err != OK { return err; }
    }
    // Always perform the first step, including any deferred parser error.
    // At EOS, more can be just the number of pictures awaiting retrieval.
    // Leave those queued for the caller instead of spinning on that count.
    loop {
        let (err, more) = unsafe { s.decode(ctx, limits, None) };
        match err {
            WAITING => return OK,
            OK if more != 0 && (s.parser.complete_units() != 0 || s.video_pending()) => {}
            _ => return err,
        }
    }
});

context_fn!(fn de265_reset(ctx) -> (), (), (), |s, _l| { s.reset(); });
context_fn!(fn de265_get_warning(ctx) -> c_int, INVALID, FAILED, |s, _l| {
    s.warnings.pop_front().unwrap_or(OK)
});

context_fn!(fn de265_peek_next_picture(ctx) -> *const Image, null(), null(), |s, _l| {
    s.output.front().map_or(null(), |(_, image)| &**image)
});
context_fn!(fn de265_get_next_picture(ctx) -> *const Image, null(), null(), |s, _l| {
    s.take_output();
    s.held.as_deref().map_or(null(), std::ptr::from_ref)
});
context_fn!(fn de265_release_next_picture(ctx) -> (), (), (), |s, _l| {
    s.take_output();
    s.release_held();
});

context_fn!(fn de265_set_image_allocation_functions(ctx, functions: *const Allocation, data: *mut c_void) -> (), (), (), |s, _l| {
    // Reinstalling the library's own static table restores direct plane
    // ownership. A caller-supplied table still gets its exact callback pair.
    s.settings.allocator = if functions == image::de265_get_default_image_allocation_functions() {
        None
    } else {
        unsafe { functions.as_ref() }.map(|&functions| Allocator { functions, data })
    };
});

context_fn!(fn de265_set_parameter_bool(ctx, param: c_int, value: c_int) -> (), (), (), |s, _l| {
    s.set_flag(param, value != 0);
});
context_fn!(fn de265_get_parameter_bool(ctx, param: c_int) -> c_int, 0, 0, |s, _l| {
    s.settings.flags.get(param as usize).copied().unwrap_or(false).into()
});
context_fn!(fn de265_set_parameter_int(ctx, param: c_int, value: c_int) -> (), (), (), |s, _l| {
    if param == 5 { s.set_acceleration(value); }
    if (1..=4).contains(&param) { s.settings.dump_fd[param as usize - 1] = value; }
});

context_fn!(fn de265_get_highest_TID(ctx) -> c_int, 0, 0, |s, _l| { s.settings.rate.highest() });
context_fn!(fn de265_get_current_TID(ctx) -> c_int, 0, 0, |s, _l| { s.settings.rate.current() });
context_fn!(fn de265_set_limit_TID(ctx, tid: c_int) -> (), (), (), |s, _l| {
    s.settings.rate.set_limit(tid);
});
context_fn!(fn de265_set_framerate_ratio(ctx, percent: c_int) -> (), (), (), |s, _l| {
    s.settings.rate.set_ratio(percent);
});
context_fn!(fn de265_change_framerate(ctx, delta: c_int) -> c_int, 0, 0, |s, _l| {
    s.settings.rate.change(delta)
});

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    #[test]
    fn security_limits_layout() {
        assert_eq!((size_of::<Limits>(), align_of::<Limits>()), (16, 4));
        assert_eq!(
            [
                offset_of!(Limits, version),
                offset_of!(Limits, pixels),
                offset_of!(Limits, nal),
                offset_of!(Limits, sei)
            ],
            [0, 4, 8, 12]
        );
    }
}
