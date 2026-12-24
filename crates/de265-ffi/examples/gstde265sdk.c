// SPDX-License-Identifier: LGPL-3.0-or-later
// Optional GStreamer client. Build separately from libde265.so.0.
// h265parse ! video/x-h265,stream-format=byte-stream,alignment=au ! de265sdkdec
#include <gst/video/gstvideodecoder.h>
#include <libde265/de265.h>
#include <string.h>

#ifndef PACKAGE
#define PACKAGE "libde265-rs"
#endif

typedef struct {
    GstVideoDecoder parent;
    de265_decoder_context *ctx;
    GstVideoCodecState *input;
    GstVideoInfo output;
    guint pending;
    gsize bytes;
    gboolean drained;
} SdkDecoder;

typedef GstVideoDecoderClass SdkDecoderClass;
G_DEFINE_TYPE(SdkDecoder, sdk_decoder, GST_TYPE_VIDEO_DECODER)

static GstStaticPadTemplate sink_template = GST_STATIC_PAD_TEMPLATE(
    "sink", GST_PAD_SINK, GST_PAD_ALWAYS,
    GST_STATIC_CAPS("video/x-h265, stream-format=(string)byte-stream, alignment=(string)au"));
static GstStaticPadTemplate src_template = GST_STATIC_PAD_TEMPLATE(
    "src", GST_PAD_SRC, GST_PAD_ALWAYS,
    GST_STATIC_CAPS(GST_VIDEO_CAPS_MAKE("{ I420, I420_10LE }")));

static void close_context(SdkDecoder *self) {
    if (self->ctx) de265_free_decoder(self->ctx);
    self->ctx = NULL;
    self->pending = 0;
    self->bytes = 0;
    self->drained = FALSE;
}

static gboolean open_context(SdkDecoder *self) {
    close_context(self);
    self->ctx = de265_new_decoder();
    if (!self->ctx || de265_start_worker_threads(self->ctx, 2) != DE265_OK) {
        close_context(self);
        return FALSE;
    }
    return TRUE;
}

static gboolean stop(GstVideoDecoder *dec) {
    SdkDecoder *self = (SdkDecoder *)dec;
    close_context(self);
    g_clear_pointer(&self->input, gst_video_codec_state_unref);
    return TRUE;
}

static GstFlowReturn drain(GstVideoDecoder *dec);

static gboolean set_format(GstVideoDecoder *dec, GstVideoCodecState *input) {
    SdkDecoder *self = (SdkDecoder *)dec;
    // Deliver delayed B pictures using the previous output caps first.
    if (drain(dec) != GST_FLOW_OK) return FALSE;
    stop(dec);
    self->input = gst_video_codec_state_ref(input);
    gst_video_info_init(&self->output);
    return open_context(self);
}

static gboolean flush(GstVideoDecoder *dec) {
    SdkDecoder *self = (SdkDecoder *)dec;
    if (!self->ctx) return TRUE;
    // v1.1.3 may retain EOS across de265_reset. The parser supplies the
    // parameter sets again at random access points after a drained stream.
    if (self->drained) return open_context(self);
    de265_reset(self->ctx);
    self->pending = 0;
    self->bytes = 0;
    return TRUE;
}

static gboolean configure(SdkDecoder *self, const de265_image *pic) {
    GstVideoDecoder *dec = GST_VIDEO_DECODER(self);
    int width = de265_get_image_width(pic, 0);
    int height = de265_get_image_height(pic, 0);
    int depth = de265_get_bits_per_pixel(pic, 0);
    if (width <= 0 || height <= 0 || de265_get_chroma_format(pic) != de265_chroma_420 ||
        (depth != 8 && depth != 10) || de265_get_bits_per_pixel(pic, 1) != depth ||
        de265_get_bits_per_pixel(pic, 2) != depth) {
        // A single frame may reach us only from finish(). A flow return
        // alone cannot report that failure to the application at EOS.
        GST_ELEMENT_ERROR(self, STREAM, FORMAT, ("Unsupported HEVC picture layout"),
                          ("Expected 4:2:0 with equal 8-bit or 10-bit components"));
        return FALSE;
    }
    GstVideoFormat fmt = depth == 8 ? GST_VIDEO_FORMAT_I420 : GST_VIDEO_FORMAT_I420_10LE;
    if (GST_VIDEO_INFO_FORMAT(&self->output) == fmt && self->output.width == width &&
        self->output.height == height)
        return TRUE;
    GstVideoCodecState *state =
        gst_video_decoder_set_output_state(dec, fmt, width, height, self->input);
    if (!state) return FALSE;
    gboolean ok = gst_video_decoder_negotiate(dec);
    if (ok) self->output = state->info;
    gst_video_codec_state_unref(state);
    return ok;
}

static gboolean copy_planes(SdkDecoder *self, const de265_image *pic, GstBuffer *buffer) {
    GstVideoFrame dst;
    // Do not expose allocator contents through row padding or plane gaps.
    gsize size = gst_buffer_get_size(buffer);
    if (gst_buffer_memset(buffer, 0, 0, size) != size ||
        !gst_video_frame_map(&dst, &self->output, buffer, GST_MAP_WRITE))
        return FALSE;
    gboolean ok = TRUE;
    for (guint c = 0; c < 3; ++c) {
        int stride;
        const guint8 *src = de265_get_image_plane(pic, c, &stride);
        int width = GST_VIDEO_FRAME_COMP_WIDTH(&dst, c);
        int height = GST_VIDEO_FRAME_COMP_HEIGHT(&dst, c);
        gsize row = (gsize)width * GST_VIDEO_FRAME_COMP_PSTRIDE(&dst, c);
        int pitch = GST_VIDEO_FRAME_COMP_STRIDE(&dst, c);
        guint8 *out = GST_VIDEO_FRAME_COMP_DATA(&dst, c);
        if (!src || !out || de265_get_image_width(pic, c) != width ||
            de265_get_image_height(pic, c) != height || stride <= 0 || pitch <= 0 ||
            (gsize)stride < row || (gsize)pitch < row) {
            ok = FALSE;
            break;
        }
        for (int y = 0; y < height; ++y)
            memcpy(out + (gsize)y * pitch, src + (gsize)y * stride, row);
    }
    gst_video_frame_unmap(&dst);
    return ok;
}

// GstVideoDecoder keeps the original input timestamps. A unique frame number
// survives B-frame reordering even for missing or duplicate input timestamps.
static GstFlowReturn deliver(SdkDecoder *self, const de265_image *pic) {
    GstVideoDecoder *dec = GST_VIDEO_DECODER(self);
    de265_PTS id = de265_get_image_PTS(pic);
    GstVideoCodecFrame *frame = id < 0 || id > G_MAXUINT32 ? NULL :
        gst_video_decoder_get_frame(dec, (gint)id);
    GstFlowReturn ret = GST_FLOW_ERROR;
    if (frame && self->pending && frame->input_buffer) {
        gsize size = gst_buffer_get_size(frame->input_buffer);
        if (size <= self->bytes) {
            self->pending--;
            self->bytes -= size;
            ret = configure(self, pic) ? gst_video_decoder_allocate_output_frame(dec, frame)
                                       : GST_FLOW_NOT_NEGOTIATED;
            if (ret == GST_FLOW_OK && !copy_planes(self, pic, frame->output_buffer))
                ret = GST_FLOW_ERROR;
        }
    }
    de265_release_next_picture(self->ctx);
    if (ret == GST_FLOW_OK) return gst_video_decoder_finish_frame(dec, frame);
    if (frame) gst_video_decoder_release_frame(dec, frame);
    return ret;
}

static GstFlowReturn pump(SdkDecoder *self) {
    int more;
    unsigned idle = 0;
    do {
        int before = de265_get_number_of_NAL_units_pending(self->ctx);
        gboolean output = FALSE;
        de265_error err = de265_decode(self->ctx, &more);
        const de265_image *pic;
        while ((pic = de265_peek_next_picture(self->ctx))) {
            output = TRUE;
            GstFlowReturn ret = deliver(self, pic);
            if (ret != GST_FLOW_OK) return ret;
        }
        if (err == DE265_ERROR_WAITING_FOR_INPUT_DATA) break;
        if (err == DE265_ERROR_IMAGE_BUFFER_FULL && output && more) continue;
        if (!de265_isOK(err)) {
            GST_ELEMENT_ERROR(self, STREAM, DECODE, ("HEVC decode failed"),
                              ("%s", de265_get_error_text(err)));
            return GST_FLOW_ERROR;
        }
        if (output || de265_get_number_of_NAL_units_pending(self->ctx) < before) {
            idle = 0;
        } else if (more && ++idle > 64) {
            GST_ELEMENT_ERROR(self, STREAM, DECODE, ("No decoder progress"), (NULL));
            return GST_FLOW_ERROR;
        }
    } while (more);
    return GST_FLOW_OK;
}

static GstFlowReturn handle_frame(GstVideoDecoder *dec, GstVideoCodecFrame *frame) {
    SdkDecoder *self = (SdkDecoder *)dec;
    GstMapInfo map;
    const gsize limit = 128u << 20;
    if (!self->ctx || (self->drained && !open_context(self)) || self->pending >= 64 ||
        !frame->input_buffer || gst_buffer_get_size(frame->input_buffer) > limit - self->bytes ||
        !gst_buffer_map(frame->input_buffer, &map, GST_MAP_READ)) {
        gst_video_decoder_release_frame(dec, frame);
        GST_ELEMENT_ERROR(self, STREAM, DECODE, ("Cannot queue HEVC access unit"), (NULL));
        return GST_FLOW_ERROR;
    }
    de265_error err = de265_push_data(self->ctx, map.data, (int)map.size,
                                     frame->system_frame_number, NULL);
    gsize size = map.size;
    gst_buffer_unmap(frame->input_buffer, &map);
    if (!de265_isOK(err)) {
        gst_video_decoder_release_frame(dec, frame);
        GST_ELEMENT_ERROR(self, STREAM, DECODE, ("HEVC input rejected"),
                          ("%s", de265_get_error_text(err)));
        return GST_FLOW_ERROR;
    }
    de265_push_end_of_NAL(self->ctx);
    self->pending++;
    self->bytes += size;
    gst_video_codec_frame_unref(frame);
    return pump(self);
}

static GstFlowReturn drain_pictures(GstVideoDecoder *dec, gboolean eos) {
    SdkDecoder *self = (SdkDecoder *)dec;
    if (!self->ctx || self->drained || !self->pending) return GST_FLOW_OK;
    if (eos) {
        self->drained = TRUE;
        if (de265_flush_data(self->ctx) != DE265_OK) {
            GST_ELEMENT_ERROR(self, STREAM, DECODE, ("HEVC flush failed"), (NULL));
            return GST_FLOW_ERROR;
        }
    } else {
        // A seamless segment may still reference this decoder's DPB.
        de265_push_end_of_frame(self->ctx);
    }
    GstFlowReturn ret = pump(self);
    if (eos && ret != GST_FLOW_OK && ret != GST_FLOW_FLUSHING && ret != GST_FLOW_EOS) {
        GST_ELEMENT_ERROR(self, STREAM, DECODE, ("Could not deliver final HEVC pictures"),
                          ("%s", gst_flow_get_name(ret)));
    }
    if (ret == GST_FLOW_OK && self->pending) {
        // Non-displayed pictures and header-only input can remain unpaired.
        GList *frames = gst_video_decoder_get_frames(dec);
        for (GList *it = frames; it; it = it->next)
            gst_video_decoder_release_frame(dec, it->data);
        g_list_free(frames);
        self->bytes = self->pending = 0;
    }
    return ret;
}

static GstFlowReturn drain(GstVideoDecoder *dec) {
    return drain_pictures(dec, FALSE);
}

static GstFlowReturn finish(GstVideoDecoder *dec) {
    return drain_pictures(dec, TRUE);
}

static void sdk_decoder_class_init(SdkDecoderClass *klass) {
    GstElementClass *element = GST_ELEMENT_CLASS(klass);
    gst_element_class_set_static_metadata(element, "libde265 SDK HEVC decoder",
        "Codec/Decoder/Video", "Decode access units to I420 or I420_10LE", "libde265-rs");
    gst_element_class_add_static_pad_template(element, &sink_template);
    gst_element_class_add_static_pad_template(element, &src_template);
    klass->set_format = set_format;
    klass->stop = stop;
    klass->flush = flush;
    klass->handle_frame = handle_frame;
    klass->finish = finish;
    klass->drain = drain;
}

static void sdk_decoder_init(SdkDecoder *self) {
    gst_video_decoder_set_packetized(GST_VIDEO_DECODER(self), TRUE);
}

static gboolean register_decoder(GstPlugin *plugin) {
    return gst_element_register(plugin, "de265sdkdec", GST_RANK_NONE, sdk_decoder_get_type());
}

GST_PLUGIN_DEFINE(GST_VERSION_MAJOR, GST_VERSION_MINOR, de265sdk, "libde265 SDK decoder",
                  register_decoder, "0.1.2", "LGPL", PACKAGE, "https://github.com/lgdu/libde265-rs")
