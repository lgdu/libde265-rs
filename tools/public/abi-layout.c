// SPDX-License-Identifier: LGPL-3.0-or-later
// C layout assertions for the installed SDK header.
#define _POSIX_C_SOURCE 200809L
#include <libde265/de265.h>
#include <time.h>
#include <assert.h>
#include <inttypes.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define OK(x) assert((x) == DE265_OK)
#define OFFSET(T, f, n) _Static_assert(offsetof(T, f) == (n), #f)
typedef de265_image_spec Spec;
typedef de265_image_allocation Alloc;
typedef de265_security_limits Limits;
_Static_assert(sizeof(de265_PTS) == 8 && sizeof(de265_error) == 4, "ABI");
_Static_assert(sizeof(Spec) == 40 && _Alignof(Spec) == 4, "spec");
OFFSET(Spec, format, 0); OFFSET(Spec, width, 4); OFFSET(Spec, height, 8);
OFFSET(Spec, alignment, 12); OFFSET(Spec, crop_left, 16); OFFSET(Spec, crop_right, 20);
OFFSET(Spec, crop_top, 24); OFFSET(Spec, crop_bottom, 28);
OFFSET(Spec, visible_width, 32); OFFSET(Spec, visible_height, 36);
_Static_assert(sizeof(Alloc) == 2 * sizeof(void *) && _Alignof(Alloc) == _Alignof(void *), "allocation");
OFFSET(Alloc, get_buffer, 0); OFFSET(Alloc, release_buffer, sizeof(void *));
_Static_assert(sizeof(Limits) == 16 && _Alignof(Limits) == 4, "limits");
OFFSET(Limits, version, 0); OFFSET(Limits, max_image_size_pixels, 4);
OFFSET(Limits, max_NAL_size_bytes, 8); OFFSET(Limits, max_SEI_messages, 12);
_Static_assert(de265_chroma_mono == 0 && de265_chroma_420 == 1 &&
               de265_chroma_422 == 2 && de265_chroma_444 == 3, "chroma");
