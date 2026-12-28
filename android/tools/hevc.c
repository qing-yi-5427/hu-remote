/* SPDX-License-Identifier: LGPL-2.1-or-later
 * Android compatibility decoder for ARD's 8-bit, planar 4:4:4 HEVC stripes.
 * Part of the replaceable library. No GLES, JNI or session dependency.
 */
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavutil/buffer.h>
#include <libavutil/mem.h>

#if defined(_WIN32)
#define API __declspec(dllexport)
#else
#define API __attribute__((visibility("default")))
#endif
enum { MAX_UNIT = 16 * 1024 * 1024 };

typedef struct HuHevc {
    AVCodecContext *ctx;
    AVFrame *frame;
    int max_width, max_height;
} HuHevc;

typedef struct HuPlanes {
    const uint8_t *data[3];
    int stride[3];
    int width, height;
    int primaries, transfer, matrix, full_range;
} HuPlanes;

API void hu_hevc_close_v1(HuHevc *d)
{
    if (!d)
        return;
    av_frame_free(&d->frame);
    avcodec_free_context(&d->ctx);
    av_free(d);
}

API HuHevc *hu_hevc_open_v1(int max_width, int max_height)
{
    if (max_width < 16 || max_width > 7744 || max_height < 1 || max_height > 1144 ||
        (uint64_t)max_width * max_height > 3000000)
        return NULL;
    const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_HEVC);
    if (!codec)
        return NULL;
    HuHevc *d = av_mallocz(sizeof(*d));
    if (!d)
        return NULL;
    d->max_width = max_width;
    d->max_height = max_height;
    d->ctx = avcodec_alloc_context3(codec);
    d->frame = av_frame_alloc();
    if (!d->ctx || !d->frame)
        goto fail;
    AVCodecContext *ctx = d->ctx;
    ctx->max_pixels = (int64_t)(max_width + 128) * (max_height + 128);
    ctx->thread_count = 4;
    ctx->thread_type = FF_THREAD_SLICE;
    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    ctx->log_level_offset = AV_LOG_MAX_OFFSET;
    if (avcodec_open2(ctx, codec, NULL) < 0)
        goto fail;
    return d;
fail:
    hu_hevc_close_v1(d);
    return NULL;
}

/* One Annex B access unit, followed by AV_INPUT_BUFFER_PADDING_SIZE writable
 * bytes. Input remains owned by the caller. The returned planes belong to the
 * decoder and expire on its next call. Result is an output token, 0 for a
 * buffered picture, or -1 on failure. Never convert I444 to a 4:2:0 raster. */
API int hu_hevc_decode_v1(HuHevc *d, uint8_t *data, size_t size, size_t capacity,
                          int token, HuPlanes *out)
{
    if (!d || !data || !out || !size || size > MAX_UNIT || token <= 0 ||
        capacity < size + AV_INPUT_BUFFER_PADDING_SIZE)
        return -1;
    memset(data + size, 0, AV_INPUT_BUFFER_PADDING_SIZE);
    AVPacket packet = { .data = data, .size = (int)size, .pts = token, .dts = token, .pos = -1 };
    AVFrame *frame = d->frame;
    av_frame_unref(frame);
    if (avcodec_send_packet(d->ctx, &packet) < 0)
        return -1;
    int status = avcodec_receive_frame(d->ctx, frame);
    if (status == AVERROR(EAGAIN))
        return 0;
    if (status < 0 || frame->pts <= 0 || frame->pts > token ||
        (frame->flags & (AV_FRAME_FLAG_CORRUPT | AV_FRAME_FLAG_INTERLACED)) ||
        frame->width <= 0 || frame->width > d->max_width ||
        frame->height <= 0 || frame->height > d->max_height ||
        (frame->format != AV_PIX_FMT_YUV444P && frame->format != AV_PIX_FMT_YUVJ444P &&
         frame->format != AV_PIX_FMT_GBRP))
        return -1;
    for (int i = 0; i < 3; ++i) {
        const AVBufferRef *buffer = av_frame_get_plane_buffer(frame, i);
        const int stride = frame->linesize[i];
        if (!buffer || stride < frame->width || stride > 16384 || !frame->data[i])
            return -1;
        uintptr_t offset = (uintptr_t)frame->data[i] - (uintptr_t)buffer->data;
        if (offset > buffer->size ||
            (size_t)(frame->height - 1) * stride + frame->width > buffer->size - offset)
            return -1;
        out->data[i] = frame->data[i];
        out->stride[i] = stride;
    }
    out->width = frame->width;
    out->height = frame->height;
    out->primaries = frame->color_primaries;
    out->transfer = frame->color_trc;
    out->matrix = frame->format == AV_PIX_FMT_GBRP ? AVCOL_SPC_RGB : frame->colorspace;
    out->full_range = frame->color_range == AVCOL_RANGE_JPEG || frame->format == AV_PIX_FMT_YUVJ444P ||
        (frame->format == AV_PIX_FMT_GBRP && frame->color_range != AVCOL_RANGE_MPEG);
    return (int)frame->pts;
}

#if defined(__ANDROID__)
/* Transfer the current frame's buffer references, never its pixels, to
 * the Android renderer. A detached frame is immutable, device-independent
 * and valid until hu_hevc_release_v1, including after decoder shutdown. */
API AVFrame *hu_hevc_detach_v1(HuHevc *d)
{
    if (!d || !d->frame || !d->frame->data[0])
        return NULL;
    AVFrame *held = av_frame_alloc();
    if (held)
        av_frame_move_ref(held, d->frame);
    return held;
}

API void hu_hevc_release_v1(AVFrame *held)
{
    av_frame_free(&held);
}
#endif
