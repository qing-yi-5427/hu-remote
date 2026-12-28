/* SPDX-License-Identifier: LGPL-2.1-or-later
 * Hu Remote AAC-ELD decode adapter. This file belongs to the replaceable DLL.
 * ABI v1 uses the C calling convention. The caller provides all sample memory.
 */
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <math.h>
#include <libavcodec/avcodec.h>
#include <libavutil/buffer.h>
#include <libavutil/mem.h>

#if defined(_WIN32)
#define API __declspec(dllexport)
#else
#define API __attribute__((visibility("default")))
#endif
enum { RATE = 48000, CHANNELS = 2, SAMPLES = 480, MAX_UNIT = 65535 };

typedef struct Decoder {
    AVCodecContext *ctx;
    AVPacket *packet;
    AVFrame *frame;
} Decoder;

API void hu_aac_close_v1(Decoder *d)
{
    if (!d)
        return;
    av_packet_free(&d->packet);
    av_frame_free(&d->frame);
    avcodec_free_context(&d->ctx);
    av_free(d);
}

API Decoder *hu_aac_open_v1(const uint8_t *config, size_t len)
{
    const uint8_t expected[] = { 0xf8, 0xe6, 0x50, 0x00 };
    if (!config || len != sizeof(expected) || memcmp(config, expected, len))
        return NULL;
    const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_AAC);
    if (!codec)
        return NULL;
    Decoder *d = av_mallocz(sizeof(*d));
    if (!d)
        return NULL;
    d->ctx = avcodec_alloc_context3(codec);
    d->packet = av_packet_alloc();
    d->frame = av_frame_alloc();
    if (!d->ctx || !d->packet || !d->frame)
        goto fail;
    AVCodecContext *ctx = d->ctx;
    ctx->extradata = av_mallocz(len + AV_INPUT_BUFFER_PADDING_SIZE);
    if (!ctx->extradata)
        goto fail;
    memcpy(ctx->extradata, config, len);
    ctx->extradata_size = (int)len;
    ctx->sample_rate = RATE;
    ctx->sample_fmt = AV_SAMPLE_FMT_FLTP;
    ctx->thread_count = 1;
    ctx->log_level_offset = AV_LOG_MAX_OFFSET;
    av_channel_layout_default(&ctx->ch_layout, CHANNELS);
    if (avcodec_open2(ctx, codec, NULL) < 0)
        goto fail;
    return d;
fail:
    hu_aac_close_v1(d);
    return NULL;
}

/* Return frame count per channel or -1. No user buffers survive this call.
 * Input is one raw access unit. Output capacity is measured in stereo pairs.
 */
API int hu_aac_decode_v1(Decoder *d, const uint8_t *unit, size_t len,
                         float *out, size_t frames)
{
    if (!d || !unit || !out || !len || len > MAX_UNIT || frames < SAMPLES)
        return -1;

    AVPacket *pkt = d->packet;
    AVFrame *frame = d->frame;
    av_frame_unref(frame);
    if (!pkt->buf || !av_buffer_is_writable(pkt->buf)) {
        av_packet_unref(pkt);
        if (av_new_packet(pkt, MAX_UNIT) < 0)
            return -1;
    }
    memcpy(pkt->data, unit, len);
    memset(pkt->data + len, 0, AV_INPUT_BUFFER_PADDING_SIZE);
    pkt->size = (int)len;
    if (avcodec_send_packet(d->ctx, pkt) < 0 ||
        avcodec_receive_frame(d->ctx, frame) < 0 ||
        frame->format != AV_SAMPLE_FMT_FLTP || frame->sample_rate != RATE ||
        frame->ch_layout.nb_channels != CHANNELS || frame->nb_samples != SAMPLES ||
        !frame->data[0] || !frame->data[1] || (frame->flags & AV_FRAME_FLAG_CORRUPT)) {
        avcodec_flush_buffers(d->ctx);
        return -1;
    }
    const float *l = (const float *)frame->data[0];
    const float *r = (const float *)frame->data[1];
    for (int i = 0; i < SAMPLES; ++i) {
        out[2*i]     = isfinite(l[i]) ? l[i] : 0;
        out[2*i + 1] = isfinite(r[i]) ? r[i] : 0;
    }
    return SAMPLES;
}
