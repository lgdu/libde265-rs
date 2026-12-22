// SPDX-License-Identifier: LGPL-3.0-or-later
// C SDK regression for the complete motion-wpp.h265 fixture.
// NAL, stall and step counts are fixture-specific observations. The public
// API makes no guarantee about these counts for a general input stream.
#include <libde265/de265.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "motion.c:%d: %s\n", __LINE__, #expr); \
    exit(EXIT_FAILURE); \
} } while (0)

static void ok(de265_error err) {
    if (err != DE265_OK) {
        fprintf(stderr, "libde265 error %d: %s\n", err, de265_get_error_text(err));
        exit(EXIT_FAILURE);
    }
}

// Delegate plane layout to the SDK and account for buffers across reset/free.
struct counts { int acquired, released; };

static int acquire(de265_decoder_context *ctx, de265_image_spec *spec,
                   de265_image *image, void *user) {
    struct counts *counts = user;
    int result = de265_get_default_image_allocation_functions()->get_buffer(ctx, spec, image, user);
    if (result) ++counts->acquired;
    return result;
}

static void release(de265_decoder_context *ctx, de265_image *image, void *user) {
    struct counts *counts = user;
    CHECK(counts->released < counts->acquired);
    ++counts->released;
    de265_get_default_image_allocation_functions()->release_buffer(ctx, image, user);
}

static void write_picture(FILE *out, const de265_image *image, de265_PTS pts) {
    CHECK(de265_get_image_PTS(image) == pts);
    CHECK(de265_get_chroma_format(image) == de265_chroma_420);
    for (int c = 0; c < 3; ++c) {
        int stride, width = c ? 158 : 316, height = c ? 120 : 240;
        CHECK(de265_get_image_width(image, c) == width);
        CHECK(de265_get_image_height(image, c) == height);
        CHECK(de265_get_bits_per_pixel(image, c) == 8);
        const uint8_t *p = de265_get_image_plane(image, c, &stride);
        CHECK(p && stride >= width);
        for (int y = 0; y < height; ++y)
            CHECK(fwrite(p + (size_t)y * stride, 1, width, out) == (size_t)width);
    }
}

enum mode { WHOLE, SPLIT, PRESSURE };

static void check_drained(de265_decoder_context *ctx) {
    CHECK(!de265_peek_next_picture(ctx));
    CHECK(de265_get_number_of_NAL_units_pending(ctx) == 0);
    CHECK(de265_get_number_of_input_bytes_pending(ctx) == 0);
}

static void decode(de265_decoder_context *ctx, const uint8_t *data, int size, enum mode mode) {
    const char *paths[] = {"whole.yuv", "split.yuv", "pressure.yuv"};
    FILE *out = fopen(paths[mode], "wb");
    CHECK(out);
    CHECK(de265_get_parameter_bool(ctx, DE265_DECODER_PARAM_BOOL_SEI_CHECK_HASH));
    int frames = 0, stalls = 0, steps = 0;
    // Each pass has its own PTS so that stale output after reset is visible.
    for (int pos = 0; pos < size;) {
        int n = size - pos;
        if (mode == SPLIT && n > 257) n = 257;
        ok(de265_push_data(ctx, data + pos, n, mode, NULL));
        pos += n;
        if (pos == size) ok(de265_flush_data(ctx));
        // Three parameter sets, 75 slices and 75 decoded-picture hash SEIs.
        if (mode != SPLIT) CHECK(de265_get_number_of_NAL_units_pending(ctx) == 153);

        int more = 1;
        while (more) {
            CHECK(++steps < 4096);
            int pending = de265_get_number_of_NAL_units_pending(ctx);
            int bytes = de265_get_number_of_input_bytes_pending(ctx);
            de265_error err = de265_decode(ctx, &more);
            if (err == DE265_ERROR_WAITING_FOR_INPUT_DATA) {
                CHECK(pos < size && more);
                break;
            }
            int left = de265_get_number_of_NAL_units_pending(ctx);
            if (err == DE265_ERROR_IMAGE_BUFFER_FULL) {
                CHECK(mode == PRESSURE && more && left == pending && de265_peek_next_picture(ctx));
                CHECK(de265_get_number_of_input_bytes_pending(ctx) == bytes);
                ++stalls;
            } else {
                ok(err);
                // Hold pictures until backpressure, then release only one per stall.
                if (mode == PRESSURE && left > 0) continue;
            }
            const de265_image *image;
            while ((image = de265_peek_next_picture(ctx))) {
                CHECK(de265_peek_next_picture(ctx) == image);
                write_picture(out, image, mode);
                de265_release_next_picture(ctx);
                CHECK(++frames <= 75);
                if (err == DE265_ERROR_IMAGE_BUFFER_FULL) break;
            }
        }
    }
    ok(de265_get_warning(ctx));
    CHECK(frames == 75);
    // Observed for this exact stream and one-picture retries on v1.1.3.
    if (mode == PRESSURE) CHECK(stalls == 46 && steps == 202);
    check_drained(ctx);
    CHECK(fclose(out) == 0);
    printf("%s  frames=%d  stalls=%d\n", paths[mode], frames, stalls);
}

int main(int argc, char **argv) {
    CHECK(argc == 3 && (!strcmp(argv[1], "0") || !strcmp(argv[1], "4")));
    FILE *stream = fopen(argv[2], "rb");
    CHECK(stream && fseek(stream, 0, SEEK_END) == 0);
    long size = ftell(stream);
    CHECK(size > 0 && size <= INT_MAX && fseek(stream, 0, SEEK_SET) == 0);
    uint8_t *data = malloc(size);
    CHECK(data && fread(data, 1, size, stream) == (size_t)size);
    CHECK(fclose(stream) == 0);

    ok(de265_init());
    de265_decoder_context *ctx = de265_new_decoder();
    CHECK(ctx);
    int workers = atoi(argv[1]);
    ok(de265_start_worker_threads(ctx, workers));
    de265_set_parameter_bool(ctx, DE265_DECODER_PARAM_BOOL_SEI_CHECK_HASH, 1);
    decode(ctx, data, (int)size, WHOLE);
    de265_reset(ctx);
    check_drained(ctx);

    struct counts counts = {0};
    de265_image_allocation allocator = {acquire, release};
    de265_set_image_allocation_functions(ctx, &allocator, &counts);
    decode(ctx, data, (int)size, SPLIT);
    de265_reset(ctx);
    check_drained(ctx);
    decode(ctx, data, (int)size, PRESSURE);
    ok(de265_free_decoder(ctx));
    // v1.1.3 can bypass the allocator for serial SAO and retain buffers
    // across reset. All buffers actually requested must be returned by now.
    CHECK(!workers || counts.acquired > 0);
    CHECK(counts.acquired == counts.released);
    printf("workers=%d  acquired=%d  released=%d\n", workers, counts.acquired, counts.released);
    ok(de265_free());
    free(data);
    return 0;
}
