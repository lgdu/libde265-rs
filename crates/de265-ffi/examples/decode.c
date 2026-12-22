// SPDX-License-Identifier: LGPL-3.0-or-later
// Decode an Annex B stream on stdin to visible planar Y, Cb, Cr on stdout.
// On little-endian Linux each sample above 8 bits uses a little-endian 16-bit word.
#include <libde265/de265.h>
#include <stdio.h>
#include <stdlib.h>

static int write_picture(const de265_image *img) {
    int planes = de265_get_chroma_format(img) == de265_chroma_mono ? 1 : 3;
    for (int c = 0; c < planes; ++c) {
        int stride;
        const uint8_t *p = de265_get_image_plane(img, c, &stride);
        size_t row_size = (size_t)de265_get_image_width(img, c) *
                          ((de265_get_bits_per_pixel(img, c) + 7) / 8);
        for (int y = 0; y < de265_get_image_height(img, c); ++y)
            if (fwrite(p + (size_t)y * stride, 1, row_size, stdout) != row_size) return 0;
    }
    return 1;
}

int main(void) {
    de265_decoder_context *ctx = de265_new_decoder();
    if (!ctx) return EXIT_FAILURE;
    uint8_t buf[40960];
    int status = EXIT_FAILURE;
    for (;;) {
        size_t n = fread(buf, 1, sizeof(buf), stdin);
        if (ferror(stdin)) break;
        de265_error err = n ? de265_push_data(ctx, buf, (int)n, 0, NULL)
                            : de265_flush_data(ctx);
        if (err != DE265_OK) {
            fprintf(stderr, "%s\n", de265_get_error_text(err));
            break;
        }
        int more = 1;
        while (more) {
            err = de265_decode(ctx, &more);
            const de265_image *img;
            while ((img = de265_get_next_picture(ctx)))
                if (!write_picture(img)) goto done;
            if (err == DE265_ERROR_WAITING_FOR_INPUT_DATA && n) break;
            if (err != DE265_OK && err != DE265_ERROR_IMAGE_BUFFER_FULL) {
                fprintf(stderr, "%s\n", de265_get_error_text(err));
                goto done;
            }
        }
        if (!n) {
            if (fflush(stdout) == 0) status = EXIT_SUCCESS;
            break;
        }
    }
done:
    de265_free_decoder(ctx);
    return status;
}
