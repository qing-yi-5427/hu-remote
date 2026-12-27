/*
 * High Performance mode — one session.
 *
 * Ties the pieces together (ARD protocol spec, Section 14):
 *
 *   idle ──Message 1──► offering ──answer──► waiting ──first frame──► streaming
 *     └──────────────── any failure ─────────────────────────────────► failed
 *
 * The RFB layer hands in Message 1 and the answer as they arrive on TCP and
 * sends the offer this session builds. Media travels on a second WebSocket
 * to the relay: each message is one channel byte (0 audio, 1 video) and one
 * UDP datagram.
 */

import { parseMessage1, generateSecrets, buildOffer, parseAnswer, splitKeyBlock, parseStreamPorts } from './negotiation.js';
import { createContext } from './srtp.js';
import { NativeMedia, NATIVE_MEDIA, readPlainRtp } from './native-media.js';
import { VideoAssembler } from './rtp-video.js';
import { receptionReport, pictureAck, VideoRateFeedback, fullIntraRequest } from './feedback.js';
import { Reception } from './seq.js';
import { PAYLOAD_TYPE_HEVC, PAYLOAD_TYPE_H264 } from './offer-template.js';

// WebSocket subprotocol a relay's media endpoint answers to.
export const MEDIA_SUBPROTOCOL = 'ard-media';

export const CHANNEL_AUDIO = 0;
export const CHANNEL_VIDEO = 1;

const MEDIA_CONNECT_MS = 3000;
const MESSAGE1_MS = 5000;
const ENCRYPTION_MS = 5000;
const ANSWER_MS = 5000;
const FIRST_FRAME_MS = 5000;
const AVC_IDR_GRACE_MS = 300;
const REPORT_MS = 1000;
const RATE_CONTROL_MS = 50;

// Nothing can be dropped from the stream without spoiling what follows, so
// a viewer that cannot keep up falls further and further behind. Half a
// second of pictures waiting for the decoder, or this many packets waiting
// to be decrypted, is normal for a moment when a stream starts; lasting
// this long it is a machine that is too slow, and the session ends.
const OVERLOAD_PICTURES = 120;
const OVERLOAD_PACKETS = 2000;
const OVERLOAD_MS = 2000;

// The server sends sound a hundred times a second whether or not there is
// any, so a few seconds without a single packet means it has stopped
// sending, which a server may do without a word on the RFB connection. The
// picture would stay as it was, looking alive.
const MEDIA_SILENCE_MS = 3000;

// The server sends video continuously in High Performance, even an idle
// screen. So this long with no new *completed picture* — whether the packets
// stopped, or they keep coming but the assembler cannot finish a picture
// (a lost stripe), or the decoder is starved — means the picture is frozen.
// Watching finished pictures, not packets, catches a freeze that still has a
// full byte stream (seen at the largest sizes, with sound masking it).
const PICTURE_STALL_MS = 3000;

// Time for a replacement stream to draw a complete picture before recovery.
const RESIZE_PICTURE_MS = 2500;

// When the stream glitches (a lost picture, a silence, a backlog) the viewer
// re-offers on the live connection to restart the media instead of tearing
// the whole session down. Only this many recoveries in this window; beyond
// that the trouble is not passing, and it falls back to Standard.
const RECOVERY_MAX = 3;
const RECOVERY_WINDOW_MS = 30000;
const RECOVERABLE = new Set(['stalled', 'media-stopped', 'overloaded', 'decoder', 'presentation']);

function isRtcp(packet) {
    return packet.length > 1 && packet[1] >= 192 && packet[1] <= 223;
}

// The Mac's video timestamps advance by 400 ticks at 60 Hz. Audio is
// 480 samples per 10 ms. Both clocks restart on a new media offer.
const VIDEO_TICKS_PER_MS = 24;
const AUDIO_TICKS_PER_MS = 48;

export class HpSession {
    /*
     * mediaUrl:        WebSocket URL of the relay's media endpoint
     * sendOffer(bytes): send the 0x1c message on the RFB connection
     * holdOffer:       true if the RFB connection is still to be encrypted. The offer
     *                  carries the media keys, so it waits for releaseOffer().
     * createSink({ width, height, stripes, onFirstFrame, onError }): → { push(picture), close() }
     *                  and optionally `backlog`, the pictures it has not decoded yet
     * createAudio():   optional; resolves to { push(rtp), close() } that plays the sound.
     *                  Without it, or if it fails, audio packets are counted and dropped.
     * onState(state, reason): called on every state change
     * feedback:        { reports, acks, rateControl, fullIntra } — which RTCP to send
     * endpoint:        how the viewer describes itself in the offer
     * requestedStripes: 4 (default), or 1 for a single H.264 stream
     * allowStripeFallback: try the other AVC layout once on a Windows virtual screen
     */
    constructor({ mediaUrl, sendOffer, holdOffer, createSink, createAudio, audioMuted, onState,
                  onResize, geometryAwaitingPicture, feedback, endpoint, videoCodecs = ['hevc'], requestedStripes = 4,
                  allowStripeFallback = false, autoHevcFallback = false, prepareHevc, prepareAvc, captureWithoutCursor, captureOnVirtualDisplay,
                  canWaitForVirtualDisplay, visibility = globalThis.document, WebSocketImpl, now, log, warn }) {
        this._mediaUrl = mediaUrl;
        this._sendOffer = sendOffer;
        this._offerHeld = !!holdOffer;
        this._canWaitForVirtualDisplay = canWaitForVirtualDisplay;
        this._createSink = createSink;
        this._createAudio = createAudio;
        this._audio = null;
        this._audioMuted = !!audioMuted;
        this._onState = onState || (() => {});
        this._onResize = onResize || (() => {});
        this._geometryAwaitingPicture = geometryAwaitingPicture || (() => false);
        this._visibility = visibility;
        this._onVisibilityChange = () => {
            this._resumeVisibleWatchdogs();
            if (!this._visibility?.hidden && this._deferredInitialFailure) {
                const resume = this._deferredInitialFailure;
                this._deferredInitialFailure = null;
                resume();
            }
        };
        this._presentationDeadline = null;
        this._avcIdrDeadline = null;
        this._avcIdrRequested = false;
        this._feedback = Object.assign({ reports: true, acks: true, rateControl: true, fullIntra: true }, feedback);
        this._endpoint = endpoint;
        this._captureWithoutCursor = captureWithoutCursor || (() => false);
        this._captureOnVirtualDisplay = captureOnVirtualDisplay;
        this._requestedStripes = requestedStripes;
        this._allowStripeFallback = allowStripeFallback;
        this._videoCodecs = [...new Set(videoCodecs)].filter(c => c === 'h264' || (c === 'hevc' && requestedStripes !== 1));
        this._autoHevcFallback = autoHevcFallback && this._videoCodecs.length === 1 && this._videoCodecs[0] === 'hevc';
        this._prepareHevc = prepareHevc;
        this._prepareAvc = prepareAvc;
        this._WebSocket = WebSocketImpl || globalThis.WebSocket;
        this._now = now || (() => performance.now());
        this._log = log || (() => {});
        this._warn = warn || this._log;

        this.state = 'idle';
        this.failure = null;
        this.stats = {
            videoPackets: 0, videoBytes: 0, audioPackets: 0, audioBytes: 0, rtcpPackets: 0,
            authFailures: 0, pictures: 0, keyPictures: 0, sent: 0,
        };

        this._ws = null;
        this._wsOpen = false;
        this._nativeMedia = null;
        this._deliverNative = (channel, packet) => this._onNativePacket(channel, packet);
        this._message1 = null;
        this._secrets = null;
        this._answer = null;
        this._ctx = null;           // { audioIn, audioOut, videoIn, videoOut }
        this._assembler = null;
        this._sink = null;
        this._reoffering = false;   // a re-offer is waiting for its answer
        this._answeringReoffer = false;
        this._pendingSecrets = null;
        this._resizeSignalled = false;  // onResize(true) sent, onResize(false) owed
        this._resizeOldSink = null;     // kept alive until the new picture shows
        this._recovering = false;       // the current re-offer is a recovery
        this._startupRetryUsed = false;
        this._avcStartupRestarted = false;
        this._recoveryAt = [];          // recent recovery times, for the cap
        this._relayRetryAt = -Infinity;
        this._reofferGen = 0;           // which re-offer a pending timer belongs to
        this._timers = new Set();
        this._intervals = new Set();
        this._sendChain = [Promise.resolve(), Promise.resolve()];
        this._resetReception();
        this._lastPictureAt = null;              // when a picture last completed
        this._lastMediaAt = null;                // last packet of either stream that verified
        this._decrypting = 0;                    // packets handed to SRTP and not back yet
        this._overloadedSince = null;
        this._pendingOutputSince = null;
        this._lastCommits = null;
    }

    // The picture size and stripe count from the server's answer.
    get video() {
        return this._answer ? this._answer.video : null;
    }

    get audioReady() {
        return !!this._audio;
    }

    // Silence the sound without stopping it.
    setAudioMuted(muted) {
        this._audioMuted = !!muted;
        if (this._audio && this._audio.setMuted) this._audio.setMuted(this._audioMuted);
    }

    // ----- lifecycle -----

    start({ warmLocalHevc = false } = {}) {
        if (this.state !== 'idle' || this._ws || this._torn) return;
        // Studio already knows its requested geometry. Only prepare the
        // local decoder while the Mac creates the virtual display. Media
        // keys and the offer still wait for encryption and Message 1.
        if (warmLocalHevc && this._videoCodecs[0] === 'hevc') {
            this._primingNative = this._prepareNative(true);
        }
        this._visibility?.addEventListener('visibilitychange', this._onVisibilityChange);
        const deadline = this._now() + 2 * MESSAGE1_MS;
        this._openMedia(false);
        if (!this._torn) this._timeout(MESSAGE1_MS, () => {
            if (this._message1) return;
            // The Mac can finish the encrypted login but still be creating
            // its virtual screen. There is no offer to replay at this point.
            // Allow one extra window without disturbing the control stream.
            if (this._wsOpen && !this._offerHeld && this._canWaitForVirtualDisplay?.(this)) {
                this.stats.message1Grace = true;
                const remaining = deadline - this._now();
                if (remaining <= 0) return this._fail('no-message1');
                this._timeout(remaining, () => {
                    if (!this._message1) this._fail('no-message1');
                });
            } else this._fail('no-message1');
        });
    }

    _openMedia(replacing) {
        let ws;
        try {
            const protocols = globalThis.window?.ipc ? [NATIVE_MEDIA, MEDIA_SUBPROTOCOL] : MEDIA_SUBPROTOCOL;
            ws = new this._WebSocket(this._mediaUrl, replacing ? NATIVE_MEDIA : protocols);
        } catch (e) {
            this._fail('media-connect', e.message);
            return;
        }
        ws.binaryType = 'arraybuffer';
        this._ws = ws;
        ws.onopen = () => {
            if (this._ws !== ws) return;
            // A plain TCP proxy accepts any path and would hand us the
            // server's RFB greeting here. Only a relay's media endpoint
            // agrees to the subprotocol.
            if (ws.protocol !== NATIVE_MEDIA && (replacing || ws.protocol !== MEDIA_SUBPROTOCOL)) {
                this._fail('media-connect', 'not a media channel');
                return;
            }
            if (ws.protocol === NATIVE_MEDIA) {
                this._nativeMedia = new NativeMedia(ws);
                this._log('native SRTP enabled');
            }
            this._wsOpen = true;
            this._announceReturnPorts();
            this._log('media channel open');
            if (replacing) this._beginReoffer();
            else this._maybeOffer();
        };
        ws.onmessage = ev => {
            if (this._ws === ws) this._onMedia(ev.data);
        };
        ws.onclose = ({ code } = {}) => {
            if (this._ws !== ws || this._torn) return;
            this._wsOpen = false;
            this._nativeMedia?.releaseShared();
            if ((code === 1006 || code === 1011) && this._recoverNativeRelay()) return;
            this._fail(this.state === 'idle' && !this._message1 ? 'media-connect' : 'media-closed');
        };
        ws.onerror = () => {};   // a close event follows
        this._timeout(MEDIA_CONNECT_MS, () => {
            if (this._ws === ws && !this._wsOpen) this._fail('media-connect', 'timeout');
        });
    }

    // A transport break in the local native bridge can leave the encrypted
    // Mac control session healthy. Reopen only that bridge, once per recovery
    // window. Never reuse its keys, accept a weaker protocol, or expose a
    // partial desktop while waiting for the new stream.
    _recoverNativeRelay() {
        if (!globalThis.window?.ipc || !this._nativeMedia || this._ctx?.native !== this._nativeMedia ||
            this.state !== 'streaming' || this.reoffering() || this._virtualPictureHeld || this._visibility?.hidden) return false;
        const page = window.location;
        if (page?.protocol !== 'http:' || page.hostname !== '127.0.0.1') return false;
        const local = new URL('media', page.href);
        local.protocol = 'ws:';
        if (this._mediaUrl !== local.href) return false;
        const now = this._now();
        this._recoveryAt = this._recoveryAt.filter(t => now - t < RECOVERY_WINDOW_MS);
        if (this._recoveryAt.length >= RECOVERY_MAX || now - this._relayRetryAt < RECOVERY_WINDOW_MS) return false;
        this._relayRetryAt = now;
        this._recoveryAt.push(now);
        this.stats.relayRestarts = (this.stats.relayRestarts || 0) + 1;
        this._overloadedSince = null;
        this._reoffering = this._recovering = this._resizeSignalled = true;
        this._answerExpected = false;
        this._sink?.holdPicture?.();
        this._onResize(true);
        if (!this._torn) this._openMedia(true);
        return true;
    }

    close() {
        if (this.state === 'closed') return;
        this._teardown();
        this._setState('closed');
    }

    _teardown() {
        this._primingNative?.then(socket => socket?.close());
        this._primingNative = null;
        this._takePreparedNative()?.close();
        this._visibility?.removeEventListener('visibilitychange', this._onVisibilityChange);
        this._presentationDeadline = null;
        this._avcIdrDeadline = null;
        for (const t of this._timers) clearTimeout(t);
        for (const t of this._intervals) clearInterval(t);
        this._timers.clear();
        this._intervals.clear();
        if (this._sink) {
            this._sink.close();
            this._sink = null;
        }
        if (this._resizeOldSink) {
            this._resizeOldSink.close();
            this._resizeOldSink = null;
        }
        if (this._audio) {
            this._audio.close();
            this._audio = null;
        }
        this._torn = true;
        this._deferredInitialFailure = null;
        this._reoffering = false;
        this._pendingSecrets = null;
        this._nativeMedia?.abandon();
        this._nativeMedia?.releaseShared();
        this._nativeMedia = null;
        this._resizeDone();
        if (this._ws) {
            const ws = this._ws;
            this._ws = null;
            ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null;
            try { ws.close(); } catch (e) { /* already closed */ }
        }
        this._wsOpen = false;
    }

    _fail(reason, detail) {
        if (this.state === 'failed' || this.state === 'closed') return;
        this.failure = detail ? reason + ': ' + detail : reason;
        this._log('failed: ' + this.failure + ' ' + JSON.stringify(this.stats));
        this._teardown();
        this._setState('failed', reason);
    }

    _setState(state, reason) {
        if (this.state === state) return;
        this.state = state;
        this._onState(state, reason);
    }

    _timeout(ms, fn) {
        const t = setTimeout(() => {
            this._timers.delete(t);
            fn();
        }, ms);
        this._timers.add(t);
        return t;
    }

    _interval(ms, fn) {
        const t = setInterval(fn, ms);
        this._intervals.add(t);
        return t;
    }

    _watchPresentation(duration, onElapsed) {
        this._presentationDeadline = { duration, at: this._now() + duration, onElapsed };
    }

    _resumeVisibleWatchdogs() {
        if (this._visibility?.hidden) return;
        const now = this._now();
        const deadline = this._presentationDeadline;
        if (deadline) deadline.at = now + deadline.duration;
        if (this._avcIdrDeadline !== null) {
            this._avcIdrDeadline = now + AVC_IDR_GRACE_MS;
            this._requestAvcIdr();
        }
        if (this._lastMediaAt !== null) this._lastMediaAt = now;
        if (this._lastPictureAt !== null) this._lastPictureAt = now;
        this._overloadedSince = null;
        this._pendingOutputSince = null;
    }

    // ----- negotiation -----

    // The payload of the rectangle with encoding 1110.
    handleMessage1(payload) {
        if (this.state !== 'idle' || this._message1) return;
        try {
            this._message1 = parseMessage1(payload);
        } catch (e) {
            this._fail('bad-message1', e.message);
            return;
        }
        this._log('server offers High Performance (' + this._message1.model + ')');
        if (this._offerHeld) {
            this._timeout(ENCRYPTION_MS, () => {
                if (this._offerHeld) this._fail('no-encryption');
            });
        }
        this._maybeOffer();
    }

    // The RFB connection is encrypted now: the offer may be sent on it.
    releaseOffer() {
        if (!this._offerHeld) return;
        this._offerHeld = false;
        this._maybeOffer();
    }

    // The offer goes out once the server has asked and the media channel is
    // up: the server starts sending as soon as it has answered. It holds
    // the keys of the media, so it also waits for a connection that is
    // about to be encrypted.
    _maybeOffer() {
        if (this.state !== 'idle' || !this._wsOpen || this._offerHeld) return;
        if (!this._message1) {
            // Prime any remaining local decoder once encryption is active.
            // The sink checks the final geometry and color space before reuse.
            this._primingNative ??= this._prepareNative(true);
            return;
        }
        this._setState('offering');
        this._sendInitialOffer();
    }

    _sendInitialOffer() {
        const secrets = this._secrets = generateSecrets();
        this._answerExpected = false;
        this._prepareOffer(secrets).then((offer) => {
            const send = () => {
                if (this.state !== 'offering' || this._secrets !== secrets) return;
                if (this._allowStripeFallback && this._startupRetryUsed && this._visibility?.hidden) {
                    this._deferredInitialFailure = send;
                    return;
                }
                this._answerExpected = true;
                this._sendOffer(offer);
                this._timeout(ANSWER_MS, () => this._initialAnswerFailed(secrets, 'no-answer'));
            };
            send();
        }, error => {
            if (this.state === 'offering' && this._secrets === secrets) this._fail('offer', error.message);
        });
    }

    _initialAnswerFailed(secrets, reason, detail) {
        if (this.state !== 'offering' || this._secrets !== secrets) return;
        if ((this._allowStripeFallback || this._autoHevcFallback) && this._visibility?.hidden) {
            this._deferredInitialFailure = () => this._initialAnswerFailed(secrets, reason, detail);
            return;
        }
        if (!this._switchAutoHevc(reason)) {
            if (!this._canRetryStripes()) {
                this._fail(reason, detail);
                return;
            }
            this._retryStripeCount();
        }
        this._answering = false;
        this._early = null;
        this._nativeMedia?.abandon();
        this._sendInitialOffer();
    }

    _prepareNative(initial) {
        const prepare = this._videoCodecs[0] === 'hevc' ? this._prepareHevc :
            this._videoCodecs[0] === 'h264' && this._requestedStripes === 4 ? this._prepareAvc : null;
        return prepare?.(this._requestedStripes, initial)?.catch(() => null);
    }

    async _prepareOffer(secrets) {
        this._takePreparedNative()?.close();
        secrets.captureOnVirtualDisplay = this._captureOnVirtualDisplay?.();
        secrets.captureWithoutCursor = this._captureWithoutCursor();
        const primed = this._primingNative;
        this._primingNative = null;
        const [offer] = await Promise.all([
            buildOffer(secrets, {
                endpoint: this._endpoint, videoCodecs: this._videoCodecs, requestedStripes: this._requestedStripes,
                captureWithoutCursor: secrets.captureWithoutCursor,
            }),
            this._nativeMedia?.prepare(secrets),
            (primed ?? this._prepareNative(this.state === 'offering'))?.then(socket => {
                if (!this._torn && (secrets === this._secrets || secrets === this._pendingSecrets)) {
                    this._preparedNative = socket;
                } else socket?.close();
            }),
        ]);
        return offer;
    }

    _takePreparedNative() {
        const socket = this._preparedNative;
        this._preparedNative = null;
        return socket;
    }

    // The payload of the rectangle with encoding 1010.
    handleAnswer(payload) {
        // The same rectangle brings the server's ports before a negotiation.
        // Usually that is before the offer; a server slow to make its
        // display sent it after, and it was taken for an answer.
        const ports = parseStreamPorts(payload);
        if (ports) {
            this._returnPorts = ports;
            this._announceReturnPorts();
            this._log('server ports: audio ' + ports.audioPort + ', video ' + ports.videoPort);
            return;
        }
        // A re-offer sent during a session (a resize): swap the stream in
        // without disturbing the picture on screen. Its failure is not the
        // session's; the old stream stays.
        if (this._reoffering) {
            if (!this._answerExpected || this._answeringReoffer) return;
            this._answeringReoffer = true;
            const gen = this._reofferGen;
            this._swapMedia(payload, gen).catch((e) => {
                if (!this._reoffering || this._reofferGen !== gen) return;
                const detail = e && e.message ? e.message : String(e);
                this._log('re-offer answer failed: ' + detail);
                this._rejectReoffer('bad-answer', detail);
            });
            return;
        }
        if (this.state !== 'offering' || !this._answerExpected || this._answering) return;
        this._answering = true;
        const secrets = this._secrets;
        this._startMedia(payload, secrets).catch(e => this._initialAnswerFailed(secrets, 'bad-answer', e.message));
    }

    // A replacement local relay also needs the server's announced ports.
    _announceReturnPorts() {
        if (!globalThis.window?.ipc || !this._wsOpen || !this._returnPorts) return;
        const {audioPort,videoPort}=this._returnPorts;
        this._ws.send(Uint8Array.of(2,audioPort>>8,audioPort&255,videoPort>>8,videoPort&255));
    }

    // Ask the server for a new picture size on the open connection: send a
    // fresh offer. The RFB layer has already sent the new VirtualDisplay
    // (0x1d). The picture on screen stays until the new one is ready.
    reoffer() {
        if (this.state !== 'streaming' || this.reoffering()) return;
        this._beginReoffer();
    }

    revealVirtualPicture() {
        this._sink?.revealPendingPicture?.();
    }

    ownsSink(sink) { return this._sink === sink; }

    cursorPatch(x, y) {
        if (this.state !== 'streaming' || this.reoffering()) return null;
        return this._sink?.cursorPatch?.(x, y);
    }

    holdVirtualPicture() {
        this._virtualPictureHeld = true;
        this._sink?.holdPicture?.();
        this._resizeOldSink?.holdPicture?.();
    }

    restartVirtualPicture() {
        if (this._reoffering || (this.state !== 'streaming' && this.state !== 'waiting')) return false;
        if (this._resizeOldSink && this._sink !== this._resizeOldSink) {
            this._sink?.close();
            this._sink = this._resizeOldSink;
            this._resizeOldSink = null;
        }
        this._virtualPictureHeld = false;
        this._presentationDeadline = null;
        this._recovering = true;
        this._beginReoffer();
        return true;
    }

    _beginReoffer() {
        const startup = this.state === 'waiting';
        this._reoffering = true;
        this._answerExpected = false;
        const gen = ++this._reofferGen;
        // The switch gap is not silence and not a freeze.
        this._lastMediaAt = this._now();
        this._lastPictureAt = this._now();
        if (!this._resizeSignalled) { this._resizeSignalled = true; this._onResize(true); }
        this._pendingSecrets = generateSecrets();
        if (startup) this._watchPresentation(ANSWER_MS, () => this._rejectReoffer('offer', 'startup offer did not finish preparing'));
        this._prepareOffer(this._pendingSecrets).then((offer) => {
            const send = () => {
                if (this._reofferGen !== gen || !this._reoffering) return;
                if (startup && this._visibility?.hidden) {
                    this._watchPresentation(0, send);
                    return;
                }
                this._answerExpected = true;
                this._sendOffer(offer);
                this._watchPresentation(ANSWER_MS, () => {
                    if (this._reofferGen !== gen || !this._reoffering) return;
                    this._log((this._recovering ? 'recovery' : 'resize') + ': no answer');
                    this._rejectReoffer(startup ? 'no-answer' : 'media-stopped', 're-offer got no answer');
                });
            };
            send();
        }, (e) => {
            if (!this._reoffering || this._reofferGen !== gen) return;
            this._log('re-offer failed: ' + e.message);
            this._rejectReoffer('offer', e.message);
        });
    }

    _canRetryStripes() {
        return this._allowStripeFallback && this._videoCodecs[0] === 'h264' && !this._startupRetryUsed;
    }

    _switchAutoHevc(reason, detail) {
        if (!this._autoHevcFallback) return false;
        this._autoHevcFallback = false;
        this._videoCodecs = ['h264'];
        this._requestedStripes = 1;
        this._allowStripeFallback = true;
        this.stats.codecFallback = { from: 'hevc', to: 'h264', reason, detail };
        this._log('auto: switching to single-picture H.264 on this virtual display (' + reason + ')');
        return true;
    }

    _retryStripeCount() {
        this._requestedStripes = this._requestedStripes === 1 ? 4 : 1;
        this._startupRetryUsed = true;
        this._log('startup: retrying H.264 with ' + this._requestedStripes + ' stripe(s)');
    }

    _retryPresentation(reason, detail) {
        if (reason !== 'presentation' || this.stats.presentationFallback) return false;
        if (this._videoCodecs[0] === 'h264' && globalThis.window?.HuMedia) {
            // Android disables its failed MediaCodec path for this target.
            // Keep the same desktop geometry on the WebCodecs recovery.
            this.stats.presentationFallback = {from:'MediaCodec', to:'WebCodecs', detail};
        } else if (this._videoCodecs[0] === 'h264' && this._prepareAvc && this._requestedStripes === 4) {
            // One native failure disables only this session's AVC presenter.
            // Keep the same full-resolution four-stripe offer for WebCodecs.
            this._prepareAvc = null;
            this.stats.presentationFallback = {from:'D3D11', to:'WebCodecs', detail};
        } else if (this._videoCodecs[0] === 'hevc') {
            this.stats.presentationFallback = {from:'D3D11', to:'shared HEVC', detail};
        } else return false;
        this._presentationFallbackPending = true;
        this._log('retrying presentation on the same virtual display with ' + this.stats.presentationFallback.to);
        return true;
    }

    _retryFirstPicture(reason, detail) {
        if (this.state !== 'waiting' || this.reoffering()) return false;
        const shared = this._retryPresentation(reason, detail);
        if (!shared) {
            if (this._startupRetryUsed) return false;
            if (this._autoHevcFallback) this._switchAutoHevc('no-picture');
            else if (this._canRetryStripes()) {
                // WebCodecs can reject the first decoded group even after a
                // complete IDR was submitted. Request one fresh reference
                // chain at the negotiated geometry before changing layouts.
                const sink = this._sink?.stats;
                if (!this._avcStartupRestarted && reason === 'decoder' && this._requestedStripes === 4 &&
                    this.video?.stripes === 4 && sink?.decoder === 'WebCodecs' && sink.submitted > 0) {
                    this._avcStartupRestarted = true;
                    this._log('startup: restarting the four-stripe H.264 decoder');
                } else this._retryStripeCount();
            } else {
                const { packets, ignored, malformed, duplicates } = this._assembler.stats;
                if (packets <= ignored + malformed + duplicates) return false;
                this._startupRetryUsed = true;
                this._log('startup: retrying media before showing a picture');
            }
        }
        this._avcIdrDeadline = null;
        this._recovering = true;
        this._sink?.holdPicture?.();
        this._beginReoffer();
        return true;
    }

    _startupVideoFailed(reason, detail) {
        if (this.state === 'streaming' && (this._autoHevcFallback || reason === 'presentation')) {
            this._streamingFail(reason === 'presentation' ? reason : 'decoder', detail);
            return;
        }
        if ((reason === 'presentation' || this._autoHevcFallback || this._canRetryStripes()) && this.state === 'waiting') {
            if (this.reoffering()) return;
            if (this._visibility?.hidden) {
                this._watchPresentation(0, () => this._startupVideoFailed(reason, detail));
                return;
            }
            if (this._retryFirstPicture(reason, detail)) return;
        }
        this._fail(reason, detail);
    }

    _requestAvcIdr() {
        if (!this._feedback.fullIntra || this._avcIdrRequested || this._visibility?.hidden || !this._wsOpen || !this._ctx) return false;
        this._avcIdrRequested = true;
        this._sendRtcp(CHANNEL_VIDEO, fullIntraRequest({ ssrc: this._secrets.videoSsrc }));
        return true;
    }

    _firstPicturePresented(sink) {
        if (this.state !== 'waiting' || this._sink !== sink || this.reoffering()) return;
        this._presentationDeadline = null;
        this._avcIdrDeadline = null;
        this._lastPictureAt = this._now();
        this._presentationFallbackPending = false;
        this._setState('streaming');
    }

    _rejectReoffer(reason, detail) {
        if (this._visibility?.hidden) {
            this._watchPresentation(0, () => this._rejectReoffer(reason, detail));
            return;
        }
        const recovery = this._recovering;
        const shared = this._presentationFallbackPending;
        this._presentationFallbackPending = false;
        this._takePreparedNative()?.close();
        this._presentationDeadline = null;
        this._endReoffer();
        this._resizeDone();
        if (this._virtualPictureHeld) return;
        if (recovery && this.state === 'waiting' &&
            ((shared && (this._autoHevcFallback || this._canRetryStripes())) ||
             (this._avcStartupRestarted && this._canRetryStripes())) &&
            this._retryFirstPicture()) return;
        if (recovery && shared && this._autoHevcFallback && this.state === 'streaming') this._streamingFail('decoder', detail);
        else if (recovery) this._fail(reason, detail);
        else if (this._sink?.holding || this._geometryAwaitingPicture()) this._streamingFail('stalled', detail);
        else this._resumeVisibleWatchdogs();
    }

    // A glitch while streaming: re-offer to restart the media on the open
    // connection rather than end High Performance, up to the cap. The old
    // picture stays until the new stream has one.
    // Where the video pipeline is, for diagnosing why it stopped.
    _diagLine() {
        const a = (this._assembler && this._assembler.diag) || {};
        const ss = (this._sink && this._sink.stats) || {};
        const backlog = (this._sink && this._sink.backlog) || 0;
        return 'decrypting=' + this._decrypting + ' authFail=' + this.stats.authFailures +
            ' vpkts=' + this.stats.videoPackets + ' pics=' + this.stats.pictures +
            ' | asm buffered=' + a.buffered + ' next=' + a.next +
            ' stalled=' + a.stalled + ' ignored=' + a.ignored + ' malformed=' + a.malformed +
            ' dup=' + a.duplicates + ' emitted=' + a.emitted + ' skipped=' + a.skipped +
            ' | sink submitted=' + ss.submitted + ' decoded=' + ss.decoded +
            ' dropped=' + ss.dropped + ' backlog=' + backlog;
    }

    _streamingFail(reason, detail, shownStreamAssemblyGap = false) {
        const gpuPressure = reason === 'gpu-pressure';
        if (gpuPressure) reason = 'stalled';
        // A re-offer (resize or an earlier recovery) is already in flight and
        // will replace the stream; a glitch from the old one meanwhile — the
        // old assembler stalling, say — is its to resolve, not a reason to end,
        // and not worth warning about.
        if (this._visibility?.hidden || this.reoffering() || this._virtualPictureHeld) return;
        if (reason === 'stalled' && this._retryFirstPicture()) return;
        // Log the pipeline state at the moment of trouble, to show the stage.
        this._warn('glitch ' + reason + (detail ? ' (' + detail + ')' : '') + ' — ' + this._diagLine());
        const now = this._now();
        this._recoveryAt = this._recoveryAt.filter(t => now - t < RECOVERY_WINDOW_MS);
        const attempts = this._recoveryAt.length;
        if (RECOVERABLE.has(reason) && this.state === 'streaming' &&
            attempts < RECOVERY_MAX) {
            // A confirmed GPU queue limit after a visible picture is not a
            // decoder failure. Keep 4:4:4 on every bounded pressure retry.
            // An assembly gap reserves the final attempt for compatibility.
            // Actual presentation errors and silent stalls keep their policy.
            const keepCodec = gpuPressure || (shownStreamAssemblyGap && attempts < RECOVERY_MAX - 1);
            const repeatedStall = reason === 'stalled' && attempts > 0 && !keepCodec;
            const shared = this._retryPresentation(reason, detail);
            if (!shared && (reason === 'decoder' || reason === 'presentation' || reason === 'overloaded' || repeatedStall) &&
                this._switchAutoHevc(reason, detail)) this._sink?.holdPicture?.();
            this._recoveryAt.push(now);
            this._warn('recovering from ' + reason + (detail ? ' (' + detail + ')' : '') +
                       ', attempt ' + this._recoveryAt.length + ' of ' + RECOVERY_MAX);
            this._recovering = true;
            this._overloadedSince = null;   // give the fresh stream a clean slate
            this.reoffer();
            return;
        }
        this._fail(reason, detail);
    }

    // A new offer must wait for both the answer and its first whole picture.
    reoffering() {
        return this._resizeSignalled;
    }

    _endReoffer() {
        this._reoffering = false;
        this._answeringReoffer = false;
        this._recovering = false;
        this._pendingSecrets = null;
        this._nativeMedia?.abandon();
    }

    // The resize is over, by a new picture or by giving up.
    _resizeDone(presented = false) {
        if (this._resizeSignalled) { this._resizeSignalled = false; this._onResize(false, presented); }
    }

    async _streamContexts(secrets) {
        if (this._nativeMedia) return { native: this._nativeMedia };
        const audio = splitKeyBlock(secrets.audioKeys);
        const video = splitKeyBlock(secrets.videoKeys);
        const open = ({ key, salt }) => createContext(key, salt);
        const [audioIn, audioOut, videoIn, videoOut] = await Promise.all([
            open(audio.fromServer),
            open(audio.toServer),
            open(video.fromServer),
            open(video.toServer),
        ]);
        return { audioIn, audioOut, videoIn, videoOut };
    }

    _createAssembler(video, getSink, onStall = (reason, assemblyGap) => {
        if (this.reoffering()) return;
        this._sink?.holdPicture?.();
        this._streamingFail('stalled', reason, assemblyGap);
    }) {
        return new VideoAssembler({
            baseSsrc: video.ssrc,
            nativeHevc: !!this._nativeMedia,
            // Initial WebCodecs startup needs the IDR. A replacement
            // already has the native non-IDR startup path available.
            preferAvcIdr: this.state === 'offering',
            stripes: video.stripes,
            onPicture: picture => {
                if (this._sink === getSink()) this._onPicture(picture);
            },
            onAssemblyProgress: () => {
                const sink = getSink();
                if (this._sink === sink) sink.assemblyProgress?.();
            },
            onStall: ({expectedDon, buffered}) => {
                if (this._sink === getSink()) {
                    this.stats.assemblyStalls = (this.stats.assemblyStalls || 0) + 1;
                    onStall('waiting for picture ' + expectedDon, expectedDon !== null && buffered > 0);
                }
            },
            // A random-access picture resets the decoder. With stripes it
            // does not guarantee repainting the screen region we missed.
            allowResync: video.stripes === 1,
        });
    }

    // The server's answer to a resize re-offer: build the new stream and put
    // it in place. The old sink stays until the new one has a picture.
    async _swapMedia(payload, gen) {
        const state = this.state;
        const startup = state === 'waiting';
        const secrets = this._pendingSecrets;
        const answer = await parseAnswer(payload, { requestedStripes: this._requestedStripes });
        const ctx = await this._streamContexts(secrets);
        if (!this._reoffering || this._reofferGen !== gen || this.state !== state) return;

        const oldSink = this._resizeOldSink || this._sink;
        let settled = false;
        const finish = () => {
            if (settled) return false;
            settled = true;
            this._presentationDeadline = null;
            return true;
        };
        const showNew = () => {
            if (!finish()) return;
            this._presentationFallbackPending = false;
            if (oldSink && oldSink !== sink) oldSink.close();
            this._resizeOldSink = null;
            this._resizeDone(true);
            if (startup) this._firstPicturePresented(sink);
        };
        const recover = (reason, kind = 'stalled', assemblyGap = false) => {
            if (this._sink !== sink) return;
            if (this._virtualPictureHeld) return;
            if (this._visibility?.hidden) {
                this._watchPresentation(0, () => recover(reason, kind, assemblyGap));
                return;
            }
            const beforeFirstPicture = finish();
            if (beforeFirstPicture) {
                sink.close();
                this._sink = null;
                this._resizeDone();
            }
            // Keep the last complete image while the normal recovery budget
            // handles a failed decoder or a replacement that never paints.
            if (startup && this.state === 'waiting') this._startupVideoFailed(kind === 'presentation' ? kind : 'no-picture', reason);
            else this._streamingFail(kind, reason, assemblyGap && !beforeFirstPicture);
        };
        // The native relay can deliver early packets synchronously during
        // activation. Let the stream finish committing before recovery.
        const assembler = this._createAssembler(answer.video, () => sink, (reason, assemblyGap) => queueMicrotask(() => {
            if (this._sink !== sink || (settled && this.reoffering())) return;
            (this._resizeOldSink || sink).holdPicture?.();
            recover(reason, 'stalled', assemblyGap);
        }));
        const sink = this._createSink({
            preparedNative: this._takePreparedNative(),
            width: answer.video.width,
            height: answer.video.height,
            stripes: answer.video.stripes,
            captureWithoutCursor: secrets.captureWithoutCursor,
            captureOnVirtualDisplay: secrets.captureOnVirtualDisplay,
            waitForFullPicture: true,
            blocksSparse: (frame, includeFuture) => assembler.blocksSparse(frame, includeFuture),
            allowNativeAvc: true,
            onFirstPicture: showNew,
            onError: (reason, kind = 'decoder') => {
                // An early packet may fail synchronously in activate(). Do
                // not let _endReoffer abandon the next attempt's fresh keys.
                if (this._reoffering && this._reofferGen === gen) queueMicrotask(() => recover(reason, kind));
                else recover(reason, kind);
            },
        });
        // From here the new keys, streams and sink are the session's.
        this._secrets = secrets;
        this._ctx = ctx;
        this._answer = answer;
        this._acceptedVideoCodecs = this._videoCodecs;
        assembler.traceStripes = !!sink.stripeTrace;
        assembler.avcPrefix = sink.avcPrefix || 0;
        this._assembler = assembler;
        this._sink = sink;
        // The old sink is kept until the new picture shows; hold it where
        // teardown can find it, so a close() in that window frees it too.
        this._resizeOldSink = (oldSink && oldSink !== sink) ? oldSink : null;
        this._resetReception();
        // The new stream starts now: give the silence watchdogs a fresh
        // window so the gap of the mode switch does not trip them.
        this._lastMediaAt = this._now();
        this._lastPictureAt = this._now();
        // The audio stream restarts with a new SSRC and sequence; let its
        // reorder take the new numbers, or every packet reads as late.
        if (this._audio && this._audio.resetStream) this._audio.resetStream();
        this._watchPresentation(startup ? FIRST_FRAME_MS : RESIZE_PICTURE_MS, () => {
            if (sink.waitingForReveal || this._virtualPictureHeld) return;
            if (!sink.nativePresentationTimeout?.()) recover('replacement picture not ready');
        });
        this._nativeMedia?.activate(this._deliverNative);
        this._endReoffer();
        this._log('resized to ' + answer.video.width + 'x' + answer.video.height +
                  ', ' + answer.video.stripes + ' stripes');
    }

    async _startMedia(payload, secrets = this._secrets) {
        const answer = await parseAnswer(payload, { requestedStripes: this._requestedStripes });
        if (this.state !== 'offering' || this._secrets !== secrets) return;
        const ctx = await this._streamContexts(secrets);
        if (this.state !== 'offering' || this._secrets !== secrets) return;

        this._answer = answer;
        this._ctx = ctx;
        this._acceptedVideoCodecs = this._videoCodecs;
        const assembler = this._createAssembler(answer.video, () => sink);
        const sink = this._createSink({
            preparedNative: this._takePreparedNative(),
            width: answer.video.width,
            height: answer.video.height,
            stripes: answer.video.stripes,
            captureWithoutCursor: secrets.captureWithoutCursor,
            captureOnVirtualDisplay: secrets.captureOnVirtualDisplay,
            waitForFullPicture: true,
            blocksSparse: (frame, includeFuture) => assembler.blocksSparse(frame, includeFuture),
            allowNativeAvc: false,
            requestAvcRefresh: () => {
                // Only the initial four-stripe desktop can refresh in place.
                // A replacement has its own completion and recovery deadlines.
                if (this._sink !== sink || this.state !== 'waiting' || this.reoffering() ||
                    !this._canRetryStripes() || this.video?.stripes !== 4 || !this._requestAvcIdr()) return false;
                this.stats.avcStartupRefreshes = 1;
                this._avcIdrDeadline = this._now() + AVC_IDR_GRACE_MS;
                return true;
            },
            onFirstFrame: () => this._firstPicturePresented(sink),
            onError: (reason, kind = 'decoder') => {
                if (this._sink !== sink || this.reoffering()) return;
                if (this.state !== 'streaming') {
                    this._startupVideoFailed(kind, reason);
                } else if (this._visibility?.hidden) {
                    this._watchPresentation(0, () => this._streamingFail(kind, reason));
                } else {
                    this._streamingFail(kind, reason);
                }
            },
        });
        assembler.traceStripes = !!sink.stripeTrace;
        assembler.avcPrefix = sink.avcPrefix || 0;
        this._assembler = assembler;
        this._sink = sink;
        this._log('answer: ' + answer.video.width + 'x' + answer.video.height +
                  ', ' + answer.video.stripes + ' stripes');
        this._watchPresentation(FIRST_FRAME_MS, () => {
            if (sink.waitingForReveal || this._virtualPictureHeld) return;
            if (this.state === 'waiting' && !sink.nativePresentationTimeout?.() && !this._retryFirstPicture()) this._fail('no-picture');
        });
        this._setState('waiting');

        // Sound is a bonus: the picture does not wait for it, and its
        // failure is not the session's.
        if (this._createAudio) {
            Promise.resolve().then(() => this._createAudio()).then((audio) => {
                if (this._torn) audio.close();
                else {
                    this._audio = audio;
                    if (audio.setMuted) audio.setMuted(this._audioMuted);
                    this._log('audio ready');
                }
            }, e => this._log('no audio: ' + (e && e.message ? e.message : e)));
        }

        // Datagrams that arrived while the keys were being derived.
        this._nativeMedia?.activate(this._deliverNative);
        const early = this._early || [];
        this._early = null;
        for (const data of early) this._onMedia(data);

        this._interval(RATE_CONTROL_MS, () => this._tick());
        this._interval(REPORT_MS, () => this._sendReports());
    }

    // ----- media in -----

    _onMedia(data) {
        if (this.state === 'failed' || this.state === 'closed') return;
        if (this._nativeMedia) {
            const media = this._nativeMedia;
            media.read(data, this._deliverNative);
            this.stats.authFailures = Math.max(this.stats.authFailures, media.rejected);
            return;
        }
        if (!this._ctx) {
            // The server may start before our keys are ready.
            if (this.state === 'offering') {
                (this._early = this._early || []).push(data);
                if (this._early.length > 4096) this._early.shift();
            }
            return;
        }
        const bytes = new Uint8Array(data);
        if (bytes.length < 13) return;
        const channel = bytes[0];
        const packet = bytes.subarray(1);
        if (channel !== CHANNEL_AUDIO && channel !== CHANNEL_VIDEO) return;
        const now = this._now();
        const ctx = channel === CHANNEL_VIDEO ? this._ctx.videoIn : this._ctx.audioIn;

        if (isRtcp(packet)) {
            ctx.unprotectRtcp(packet).then((plain) => {
                if (!plain) { this.stats.authFailures++; return; }
                this._onPlainRtcp(channel, plain, now);
            }, () => { this.stats.authFailures++; });
            return;
        }

        this._decrypting++;
        ctx.unprotectRtp(packet).then((rtp) => {
            this._decrypting--;
            if (!rtp) { this.stats.authFailures++; return; }
            if (ctx !== (channel === CHANNEL_VIDEO ? this._ctx.videoIn : this._ctx.audioIn)) return;
            this._onPlainRtp(channel, rtp);
        }, () => {
            this._decrypting--;
            this.stats.authFailures++;
        });
    }

    _onNativePacket(channel, packet) {
        if (!this._ctx || this.state === 'failed' || this.state === 'closed') return;
        if (isRtcp(packet)) {
            this._onPlainRtcp(channel, packet, this._now());
        } else {
            const rtp = readPlainRtp(packet);
            if (rtp) this._onPlainRtp(channel, rtp);
        }
    }

    _resetReception() {
        this._rateFeedback = new VideoRateFeedback();
        this._audioSeq = new Reception(AUDIO_TICKS_PER_MS);
        this._videoSeq = [];
        this._sampleAt = this._now();
        this._lastSample = {};
        this.stats.network = this.stats.pipeline = undefined;
    }

    _stripeReception(index) {
        return this._videoSeq[index] ??= new Reception(VIDEO_TICKS_PER_MS);
    }

    _onPlainRtcp(channel, plain, now) {
        this.stats.rtcpPackets++;
        // Sender report: remember its NTP time for our next report.
        if (plain[1] === 200 && plain.length >= 16) {
            const middle = ((plain[10] << 24) | (plain[11] << 16) | (plain[12] << 8) | plain[13]) >>> 0;
            const ssrc = new DataView(plain.buffer, plain.byteOffset).getUint32(4);
            if (channel === CHANNEL_AUDIO) {
                if (ssrc === this._answer.audio.ssrc) this._audioSeq.senderReport = {middle, at:now};
            } else {
                const index = (ssrc - this.video.ssrc) >>> 0;
                if (index < this.video.stripes) this._stripeReception(index).senderReport = {middle, at:now};
            }
        }
    }

    _onPlainRtp(channel, rtp) {
        if (this.state === 'failed' || this.state === 'closed') return;
        const now = this._now();
        this._lastMediaAt = now;
        if (channel === CHANNEL_AUDIO) {
            this.stats.audioPackets++;
            this.stats.audioBytes += rtp.payload.length;
            if (rtp.ssrc === this._answer.audio.ssrc) this._audioSeq.update(rtp, now);
            if (this._audio) this._audio.push(rtp);
            return;
        }
        const expectedSsrc = ((rtp.ssrc - this.video.ssrc) >>> 0) < this.video.stripes;
        const codec = rtp.payloadType === PAYLOAD_TYPE_HEVC ? 'hevc' : rtp.payloadType === PAYLOAD_TYPE_H264 ? 'h264' : null;
        if (expectedSsrc && (!this._acceptedVideoCodecs.includes(codec) || (this.video.codec && this.video.codec !== codec))) {
            if (this.state === 'waiting' && this.reoffering()) return;
            this._startupVideoFailed('unsupported-video', 'payload type ' + rtp.payloadType);
            return;
        }
        this.stats.videoPackets++;
        this.stats.videoBytes += rtp.payload.length;
        if (!expectedSsrc) return;
        this.video.codec = codec;
        this._assembler.codec = codec;
        if (this._feedback.rateControl) this._rateFeedback.receive(rtp.timestamp, now);
        const stream = this._stripeReception((rtp.ssrc - this.video.ssrc) >>> 0);
        if (stream.update(rtp, now)) this._sink?.guardSparse?.();
        this._assembler.push(rtp, now);
    }

    noteInput() {
        if (this.state === 'streaming' && !this.reoffering()) this._sink?.noteInput?.();
    }

    _onPicture(picture) {
        this.stats.pictures++;
        this._lastPictureAt = this._now();
        if (picture.key) this.stats.keyPictures++;
        if (this._sink) this._sink.push(picture, true);
        if (this.state === 'waiting' && !this._startupRetryUsed && !this.reoffering()) {
            // Give the same stream a chance to deliver an independent AVC
            // picture before spending a startup re-offer.
            if (this._sink?.awaitingAvcIdr) {
                this._avcIdrDeadline ??= this._lastPictureAt + AVC_IDR_GRACE_MS;
                this._requestAvcIdr();
            } else this._avcIdrDeadline = null;
        }
        if (this._feedback.acks) {
            this._sendRtcp(CHANNEL_VIDEO, pictureAck({
                ssrc: this._secrets.videoSsrc,
                don: picture.don & 0xffff,
            }));
        }
    }

    // ----- media out -----

    // A watchdog can start recovery on the same tick as a rate report.
    // Retire the old sender immediately, including writes already queued on
    // its promise chain. Ordinary resizing keeps its active stream. During
    // activation a staged picture can need an ACK before _endReoffer().
    _feedbackActive(media) {
        return !!media && this._ctx === media && (!this._reoffering || !this._recovering ||
            this._secrets === this._pendingSecrets);
    }

    // Packets on one channel are protected and sent strictly in order, so
    // the SRTCP index on the wire never goes backwards.
    _sendRtcp(channel, plain) {
        const media = this._ctx;
        if (!this._feedbackActive(media)) return;
        if (media.native) {
            if (media.native !== this._nativeMedia || !this._wsOpen) return;
            try {
                if (media.native.feedback(channel, plain)) this.stats.sent++;
            } catch {
                // The existing socket close handler owns teardown or retry.
            }
            return;
        }
        const ctx = channel === CHANNEL_VIDEO ? media.videoOut : media.audioOut;
        this._sendChain[channel] = this._sendChain[channel].then(async () => {
            if (!this._feedbackActive(media) || !this._ws || !this._wsOpen) return;
            const packet = await ctx.protectRtcp(plain);
            if (!this._feedbackActive(media) || !this._ws || !this._wsOpen) return;
            const msg = new Uint8Array(packet.length + 1);
            msg[0] = channel;
            msg.set(packet, 1);
            this._ws.send(msg);
            this.stats.sent++;
        }).catch(() => {});
    }

    // End the session when the machine has been behind for too long.
    _checkLoad(now) {
        if (this.reoffering()) {
            this._overloadedSince = null;
            this._pendingOutputSince = null;
            return;
        }
        const backlog = (this._sink && this._sink.backlog) || 0;
        const commits = this._sink?.stats?.commits;
        const decoder = this._sink?.stats?.decoder;
        if (this.state === 'streaming' && (backlog || this._sink?.decoderSwitchPending) && commits !== undefined) {
            if (this._pendingOutputSince === null || commits !== this._lastCommits || decoder !== this._lastDecoder) {
                this._pendingOutputSince = now;
            } else if (now - this._pendingOutputSince >= PICTURE_STALL_MS) {
                this._sink.holdPicture?.();
                this._streamingFail('decoder', 'decoded picture has stopped updating');
                return;
            }
        } else {
            this._pendingOutputSince = null;
        }
        this._lastCommits = commits;
        this._lastDecoder = decoder;
        if (backlog <= OVERLOAD_PICTURES && this._decrypting <= OVERLOAD_PACKETS) {
            this._overloadedSince = null;
        } else if (this._overloadedSince === null) {
            this._overloadedSince = now;
        } else if (now - this._overloadedSince >= OVERLOAD_MS) {
            this._streamingFail('overloaded', backlog + ' pictures and ' + this._decrypting + ' packets behind');
        }
    }

    _tick() {
        const now = this._now();
        if (!this._visibility?.hidden) this._checkWatchdogs(now);
        if (!this._feedback.rateControl || this.state === 'failed') return;
        const report = this._rateFeedback.report(this._secrets.videoSsrc, now);
        if (report) this._sendRtcp(CHANNEL_VIDEO, report);
    }

    _checkWatchdogs(now) {
        const deadline = this._presentationDeadline;
        if (deadline && now >= deadline.at) {
            this._presentationDeadline = null;
            deadline.onElapsed();
            return;
        }
        if (this._avcIdrDeadline !== null && now >= this._avcIdrDeadline) {
            this._avcIdrDeadline = null;
            const reason = this.stats.avcStartupRefreshes ? 'decoder' : undefined;
            if (this._sink?.awaitingAvcIdr && this._retryFirstPicture(reason)) return;
        }
        if (this._virtualPictureHeld || this._sink?.waitingForReveal) return;
        if (this._assembler) this._assembler.tick(now);
        this._checkLoad(now);
        // A re-offer allows the server to stop media while changing modes.
        if (this.state !== 'streaming' || this.reoffering()) return;
        if (this._lastMediaAt !== null && now - this._lastMediaAt > MEDIA_SILENCE_MS) {
            this._streamingFail('media-stopped');
        } else if (this._lastPictureAt !== null && now - this._lastPictureAt > PICTURE_STALL_MS) {
            this._streamingFail('stalled', 'no new picture');
        }
    }

    _sendReports() {
        const now = this._now();
        const sample = (channel, ssrc, base, streams) => {
            const blocks = [], stats = [];
            streams.forEach((stream, index) => {
                const report = stream.report(now);
                if (!report) return;
                stats.push({index, ...report.stats});
                blocks.push({...report, sourceSsrc: (base + index) >>> 0});
            });
            if (this._feedback.reports && blocks.length) this._sendRtcp(channel, receptionReport(ssrc, blocks));
            return stats;
        };
        this.stats.network = {
            audio: sample(CHANNEL_AUDIO, this._secrets.audioSsrc, this._answer.audio.ssrc, [this._audioSeq])[0],
            video: sample(CHANNEL_VIDEO, this._secrets.videoSsrc, this._answer.video.ssrc, this._videoSeq),
        };
        // One bounded interval snapshot per stream generation. A picture is
        // one coded stripe, whereas a commit updates the whole presentation.
        const a = this._assembler?.stats, s = this._sink?.stats;
        const counters = {
            packets:a?.packets, malformed:a?.malformed, assembled:a?.pictures, beforeKey:a?.discarded,
            resyncDrops:a?.skipped, waitingForIdr:s?.waitingForIdr, submitted:s?.submitted,
            decoded:s?.decoded, dropped:s?.dropped, commits:s?.commits,
        };
        if (globalThis.window?.Hu) {
            counters.referenceOnly = s?.referenceOnly;
            counters.burstReferenceOnly = s?.burstReferenceOnly;
        }
        const interval = {ms:Math.round(now - this._sampleAt), buffered:this._assembler?.diag.buffered,
            backlog:this._sink?.backlog || 0, awaitingIdr:!!this._sink?.awaitingAvcIdr};
        for (const [key, total] of Object.entries(counters)) {
            interval[key] = (total ?? 0) - (this._lastSample[key] ?? 0);
        }
        if (this._sink?.stripeTrace) {
            interval.stripes = this._sink.stripeSnapshot();
            this.stats.network.videoGeneration = interval.stripes.generation;
        }
        this.stats.pipeline = interval;
        this._sampleAt = now;
        this._lastSample = counters;
    }
}
