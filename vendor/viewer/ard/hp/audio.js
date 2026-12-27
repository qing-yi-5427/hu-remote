/*
 * High Performance mode — sound: decrypted RTP packets in, sound out.
 *
 *   packets → AudioReorder → AacEldDecoder → AudioSink
 */

import { AudioReorder, AUDIO_FRAME_SAMPLES } from './rtp-audio.js';

// Never fill more than this many missing frames with silence at once.
const MAX_CONCEALED_FRAMES = 50;

export class AudioPipeline {
    /*
     * The decoder and the sink are created here unless given (tests give
     * their own). Rejects if either cannot be created, for instance when
     * the browser has no AudioWorklet.
     */
    static async create({ createDecoder, createSink } = {}) {
        if (!createDecoder) {
            const m = await import('./audio-decoder.js');
            createDecoder = () => m.AacEldDecoder.create();
        }
        if (!createSink) {
            createSink = async () => {
                if (globalThis.window?.HuMedia) {
                    try { return await (await import('../../media.js')).AndroidAudio.create(); }
                    catch { /* Fall back to the worklet if AudioTrack cannot be opened. */ }
                }
                const m = await import('./audio-sink.js');
                if (!m.AudioSink.isSupported()) throw new Error('no AudioWorklet');
                return m.AudioSink.create();
            };
        }
        const decoder = await createDecoder();
        let sink;
        try {
            sink = await createSink();
        } catch (e) {
            decoder.close();
            throw e;
        }
        return new AudioPipeline(decoder, sink);
    }

    constructor(decoder, sink) {
        this._decoder = decoder;
        this._sink = sink;
        this._queue = [];
        this._busy = false;
        this._closed = false;
        this.stats = { frames: 0, concealed: 0, errors: 0 };
        this._reorder = new AudioReorder({ onFrame: f => this._onFrame(f) });
        this._epoch = 0;
    }

    get reorderStats() {
        return this._reorder.stats;
    }

    // One decrypted RTP packet: { seq, timestamp, payload }.
    push(rtp) {
        if (this._closed) return;
        this._reorder.push(rtp);
    }

    _onFrame(frame) {
        this._queue.push(frame);
        if (!this._busy) this._run();
    }

    // The audio stream restarted on a resize: drop what was queued from the
    // old one and let the reorder take the new sequence as its baseline.
    resetStream() {
        if (this._closed) return;
        this._reorder.reset();
        this._queue = [];
        this._epoch++;   // discard a batch already in the decoder
        this._sink.resetStream?.();
    }

    // Decode what has queued up, one batch at a time, strictly in order.
    async _run() {
        this._busy = true;
        try {
            while (this._queue.length && !this._closed) {
                const batch = this._queue;
                this._queue = [];
                const epoch = this._epoch;
                let decoded;
                try {
                    decoded = await this._decoder.decode(batch.map(f => f.data));
                } catch {
                    // The next batch may already belong to a restarted stream.
                    if (!this._closed && epoch === this._epoch) this.stats.errors++;
                    continue;
                }
                if (this._closed || epoch !== this._epoch) continue;

                // Silence precedes the decoded frames. Real-time sinks normally
                // accept a block synchronously, with no yield between blocks.
                const lost = Math.min(batch.reduce((n, f) => n + f.lost, 0), MAX_CONCEALED_FRAMES);
                for (let i = -lost; i < decoded.length; i++) {
                    if (this._closed || epoch !== this._epoch) break;
                    try {
                        const sent = i < 0 ?
                            this._sink.push(new Float32Array(AUDIO_FRAME_SAMPLES), new Float32Array(AUDIO_FRAME_SAMPLES)) :
                            this._sink.push(decoded[i].left, decoded[i].right);
                        if (sent?.then) {
                            await sent;
                            if (this._closed || epoch !== this._epoch) break;
                        }
                        if (i < 0) this.stats.concealed++;
                        else this.stats.frames++;
                    } catch {
                        // A transfer may have succeeded before the error.
                        // Never replay it or abandon the remaining audio.
                        if (!this._closed && epoch === this._epoch) this.stats.errors++;
                    }
                }
            }
        } finally {
            this._busy = false;
        }
    }

    setMuted(muted) {
        if (!this._closed && this._sink.setMuted) this._sink.setMuted(!!muted);
    }

    close() {
        if (this._closed) return;
        this._closed = true;
        this._queue = [];
        this._reorder.reset();
        this._decoder.close();
        this._sink.close();
    }
}
