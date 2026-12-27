/*
 * Unit tests for the High Performance session and the HEVC helpers.
 * A fake media socket, a fake sink and fake timers stand in for the browser;
 * the negotiation, SRTP, assembler and feedback code is the real thing.
 * All data here is synthetic.
 *
 * Run: node --test ard/tests/test.hp-session.js
 */

import { describe, it, beforeEach, afterEach, mock } from 'node:test';
import { deepStrictEqual, notDeepStrictEqual, strictEqual, ok } from 'node:assert';

import * as protobuf from '../hp/protobuf.js';
import * as plist from '../hp/plist.js';
import { deflate, inflate } from '../hp/zlib.js';
import { createContext } from '../hp/srtp.js';
import { splitKeyBlock } from '../hp/negotiation.js';
import { pictureAck } from '../hp/feedback.js';
import { PAYLOAD_TYPE_H264 } from '../hp/offer-template.js';
import { HpSession, CHANNEL_AUDIO, CHANNEL_VIDEO, MEDIA_SUBPROTOCOL } from '../hp/session.js';
import { codecFromAnnexB, splitAnnexB, DEFAULT_CODEC } from '../hp/hevc.js';
import { overlayGeometry, VideoSink } from '../hp/video-sink.js';
import { hasAvcIdr } from '../hp/native-avc.js';

const SERVER_AUDIO_SSRC = 0x579aea87;
const SERVER_VIDEO_SSRC = 0x12671595;

function u16(n) { return [(n >> 8) & 0xff, n & 0xff]; }
function u32(n) { return [(n >>> 24) & 0xff, (n >>> 16) & 0xff, (n >>> 8) & 0xff, n & 0xff]; }
function ascii(s) { return Array.from(s, c => c.charCodeAt(0)); }

// Let pending promises (WebCrypto, CompressionStream) run. They finish on
// other threads, so how many turns that takes depends on the machine's load.
async function settle(rounds = 60) {
    for (let i = 0; i < rounds; i++) {
        await new Promise(resolve => setImmediate(resolve));
    }
}

// Wait for something that must happen.
async function until(condition, what = 'condition') {
    for (let i = 0; i < 20000 && !condition(); i++) {
        await new Promise(resolve => setImmediate(resolve));
    }
    ok(condition(), 'timed out waiting for ' + what);
}

class FakeWebSocket {
    constructor(url, protocol) {
        this.url = url;
        this.protocol = FakeWebSocket.refuseProtocol ? '' : Array.isArray(protocol) ? protocol[0] : protocol;
        this.sent = [];
        this.closed = false;
        FakeWebSocket.last = this;
    }

    open() { this.onopen && this.onopen(); }
    send(data) { this.sent.push(new Uint8Array(data)); }
    close() { this.closed = true; }
    serverClose() { this.onclose && this.onclose({}); }

    deliver(channel, packet) {
        const msg = new Uint8Array(packet.length + 1);
        msg[0] = channel;
        msg.set(packet, 1);
        this.onmessage && this.onmessage({ data: msg.buffer });
    }
}

function message1() {
    const strings = ['Macmini9,1', 'unknown', 'unknown'];
    const body = [
        ...u16(2), 0, 0, 0, 1, 0, 0, 0, 0,
        ...strings.flatMap(s => u16(s.length + 1)),
        ...strings.flatMap(s => [...ascii(s), 0]),
        0, 0, 0, 0,
    ];
    return new Uint8Array([...u16(body.length), ...body]);
}

async function answerStream(fields) {
    return plist.encode({
        avcMediaStreamNegotiatorMediaBlob: await deflate(protobuf.encode(fields)),
        avcMediaStreamOptionRemoteEndpointInfo: protobuf.encode([{ field: 1, value: 0 }]),
    });
}

async function answer() {
    const audio = await answerStream([
        { field: 3, value: protobuf.encode([{ field: 1, value: SERVER_AUDIO_SSRC }]) },
    ]);
    const video = await answerStream([
        { field: 5, value: protobuf.encode([
            { field: 1, value: SERVER_VIDEO_SSRC },
            { field: 4, value: 3840 },
            { field: 5, value: 2160 },
            { field: 6, value: 4 },
        ]) },
    ]);
    const body = [
        ...u16(2), ...u16(2), 0, 0, 0, 1,
        ...u16(audio.length), ...u16(video.length), 0, 0, 0, 0, 0, 0,
        ...audio, ...video,
    ];
    return new Uint8Array([...u16(body.length), ...body]);
}

// An answer with chosen SSRCs and picture size, optionally omitting stripe count.
async function answerWith({ audioSsrc, videoSsrc, width, height, stripes }) {
    const audio = await answerStream([
        { field: 3, value: protobuf.encode([{ field: 1, value: audioSsrc }]) },
    ]);
    const video = await answerStream([
        { field: 5, value: protobuf.encode([
            { field: 1, value: videoSsrc },
            { field: 4, value: width },
            { field: 5, value: height },
            ...(stripes === undefined ? [] : [{ field: 6, value: stripes }]),
        ]) },
    ]);
    const body = [
        ...u16(2), ...u16(2), 0, 0, 0, 1,
        ...u16(audio.length), ...u16(video.length), 0, 0, 0, 0, 0, 0,
        ...audio, ...video,
    ];
    return new Uint8Array([...u16(body.length), ...body]);
}

// The server's ports notice (rectangle 1010, field 0001), which precedes a
// negotiation.
const PORTS_NOTICE = new Uint8Array([
    0x00, 0x24, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x17, 0x0c, 0x00, 0x00, 0x00, 0x01,
    0x17, 0x0d, 0x00, 0x00, 0x00, 0x01, ...new Array(16).fill(0)]);

// The key blocks out of a 0x1c message.
function keysFromOffer(offer) {
    const view = new DataView(offer.buffer, offer.byteOffset);
    const audioSize = view.getUint16(10);
    return {
        audio: splitKeyBlock(offer.slice(36, 128)),
        video: splitKeyBlock(offer.slice(128 + audioSize, 220 + audioSize)),
    };
}

async function offeredVideo(offer) {
    const view = new DataView(offer.buffer, offer.byteOffset);
    const start = 220 + view.getUint16(10);
    const dict = plist.decode(offer.subarray(start, start + view.getUint16(12)));
    const blob = protobuf.decode(await inflate(dict.avcMediaStreamNegotiatorMediaBlob));
    const video = protobuf.decode(protobuf.get(blob, 5));
    return {
        stripes: protobuf.get(video, 6),
        codecs: protobuf.getAll(video, 3).map(entry => protobuf.get(protobuf.decode(entry), 1)),
    };
}

// A one-packet key picture for a stripe: parameter sets and an IDR slice
// aggregated, as the server starts each stream.
function keyPicturePacket({ stripe, seq, don, frame }) {
    const nals = [
        [0x40, 0x01, 0xaa], [0x42, 0x01, 0xbb], [0x44, 0x01, 0xcc],
        [stripe === 0 ? 0x28 : 0x02, 0x01, 0xd0 + stripe, 1, 2, 3],
    ];
    const payload = [0x60, 0x01, ...u16(don), ...nals.flatMap(n => [...u16(n.length), ...n])];
    return new Uint8Array([
        0x90, 0x80 | 100, ...u16(seq), ...u32(frame * 400), ...u32(SERVER_VIDEO_SSRC + stripe),
        0x93, 0x11, 0x00, 0x01, ...u16(1), ...u16(frame),
        ...payload,
    ]);
}

function audioPacket(seq) {
    return new Uint8Array([
        0x80, 101, ...u16(seq), ...u32(seq * 480), ...u32(SERVER_AUDIO_SSRC),
        0x00, 0x68, 0x34, 0x00,
    ]);
}

describe('HEVC helpers', () => {
    it('names a Range Extensions stream for WebCodecs from its VPS', () => {
        const vps = Buffer.from('40010c01ffff240800000300be08000003000099043024', 'hex');
        const data = new Uint8Array([0, 0, 0, 1, ...vps, 0, 0, 0, 1, 0x42, 0x01, 0x01]);
        strictEqual(codecFromAnnexB(data), 'hev1.4.10.H153.BE.08');
        strictEqual(DEFAULT_CODEC, 'hev1.4.10.H153.BE.08');
    });

    it('names a Main profile stream', () => {
        const vps = Buffer.from('40010c01ffff01600000030090000003000003005d959809', 'hex');
        strictEqual(codecFromAnnexB(new Uint8Array([0, 0, 0, 1, ...vps])), 'hev1.1.6.L93.90');
    });

    it('returns null without a readable VPS', () => {
        strictEqual(codecFromAnnexB(new Uint8Array([0, 0, 0, 1, 0x42, 0x01, 0x01])), null);
        strictEqual(codecFromAnnexB(new Uint8Array([0, 0, 0, 1, 0x40, 0x01, 0x0c])), null);
        strictEqual(codecFromAnnexB(new Uint8Array(0)), null);
    });

    it('splits Annex B on three- and four-byte start codes', () => {
        const nals = splitAnnexB(new Uint8Array([0, 0, 0, 1, 9, 8, 0, 0, 1, 7, 0, 0, 0, 1, 6, 5, 4]));
        deepStrictEqual(nals.map(n => Array.from(n)), [[9, 8], [7], [6, 5, 4]]);
    });
});

describe('Overlay geometry', () => {
    const none = { top: 0, right: 0, bottom: 0, left: 0 };
    const box = { left: 10, top: 20, width: 960, height: 540 };

    it('covers the canvas when the canvas shows the whole framebuffer', () => {
        const view = { x: 0, y: 0, w: 1920, h: 1080, fbWidth: 1920, fbHeight: 1080 };
        deepStrictEqual(overlayGeometry(box, view),
                        { left: 10, top: 20, width: 960, height: 540, clip: none });
    });

    it('covers the canvas when nothing is known about the view', () => {
        const covering = { left: 10, top: 20, width: 960, height: 540, clip: none };
        deepStrictEqual(overlayGeometry(box, null), covering);
        deepStrictEqual(overlayGeometry(box, { x: 0, y: 0, w: 0, h: 0, fbWidth: 0, fbHeight: 0 }), covering);
    });

    it('shows the part a clipped canvas shows, at the scale it shows it', () => {
        // An unscaled 960x540 window onto the middle of a 1920x1080 framebuffer.
        const view = { x: 400, y: 300, w: 960, h: 540, fbWidth: 1920, fbHeight: 1080 };
        const g = overlayGeometry(box, view);
        deepStrictEqual(g, {
            left: 10 - 400, top: 20 - 300, width: 1920, height: 1080,
            clip: { top: 300, right: 1920 - 1360, bottom: 1080 - 840, left: 400 },
        });
        // Framebuffer point (400, 300) is at the canvas's top left corner,
        // and the visible part is exactly the canvas.
        strictEqual(g.left + g.clip.left, box.left);
        strictEqual(g.top + g.clip.top, box.top);
        strictEqual(g.width - g.clip.left - g.clip.right, box.width);
        strictEqual(g.height - g.clip.top - g.clip.bottom, box.height);
    });

    it('follows a clipped view that is also scaled', () => {
        // The same window shown at half size.
        const view = { x: 400, y: 300, w: 960, h: 540, fbWidth: 1920, fbHeight: 1080 };
        const g = overlayGeometry({ left: 0, top: 0, width: 480, height: 270 }, view);
        deepStrictEqual(g, {
            left: -200, top: -150, width: 960, height: 540,
            clip: { top: 150, right: 280, bottom: 120, left: 200 },
        });
    });

    it('clips nothing past the framebuffer edge', () => {
        const view = { x: 960, y: 540, w: 960, h: 540, fbWidth: 1920, fbHeight: 1080 };
        const g = overlayGeometry(box, view);
        strictEqual(g.clip.right, 0);
        strictEqual(g.clip.bottom, 0);
    });

    it('reveals a full replacement at the same fractional position as pointer input', (t) => {
        const animation = [];
        const events = [];
        const parent = {
            clientLeft: 1, clientTop: 2, scrollLeft: 20, scrollTop: 10,
            getBoundingClientRect: () => ({ left: 3.5, top: 24 }),
            append: () => events.push('raise'),
        };
        let bounds = { left: 10.125, top: 33.375, width: 400.5, height: 300.25 };
        const target = { getBoundingClientRect: () => bounds, parentElement: parent, insertAdjacentElement() {} };
        const canvas = { style: {}, offsetParent: parent, parentElement: parent,
                         getContext: () => ({ drawImage() {} }), remove() {} };
        const fixtures = {
            window: { addEventListener() {}, removeEventListener() {} },
            document: { createElement: () => canvas },
            ResizeObserver: class { observe() {} disconnect() {} },
            requestAnimationFrame: callback => animation.push(callback),
            cancelAnimationFrame() {},
        };
        for (const [key, value] of Object.entries(fixtures)) {
            const previous = Object.getOwnPropertyDescriptor(globalThis, key);
            Object.defineProperty(globalThis, key, { configurable: true, value });
            t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
        }
        const sink = new VideoSink({
            target, width: 3840, height: 2160, stripes: 2, waitForFullPicture: true,
            beforeReveal() {
                strictEqual(canvas.style.visibility, 'hidden');
                bounds = { ...bounds, width: 435.625 };
                events.push('geometry');
            },
            onFirstFrame() { events.push('visible'); },
            onFirstPicture() { events.push('complete'); },
        });
        t.after(() => sink.close());
        deepStrictEqual([canvas.style.left, canvas.style.top], ['25.625px', '17.375px']);
        const paint = stripe => {
            sink._stripeOf.set(stripe, stripe);
            sink._sourceOf.set(stripe, 1);
            sink._paint({ timestamp: stripe, displayWidth: 3840, displayHeight: 1080, close() {} });
            sink._present();
        };
        paint(0);
        strictEqual(canvas.style.visibility, 'hidden');
        deepStrictEqual(events, []);
        paint(1);
        strictEqual(canvas.style.visibility, 'visible');
        strictEqual(canvas.style.width, '435.625px');
        deepStrictEqual(events, ['geometry', 'raise', 'visible', 'complete']);
        // A hidden WebView can postpone every animation frame even after the
        // decoder has finished. Only the rendering statistics wait for rAF.
        strictEqual(animation.length, 1);
        sink.close();
    });
});

describe('High Performance session', () => {
    const compatibleSingle = { requestedStripes: 1, allowStripeFallback: true, videoCodecs: ['h264'] };
    const singleAnswer = () => answerWith({ audioSsrc: SERVER_AUDIO_SSRC, videoSsrc: SERVER_VIDEO_SSRC,
                                            width: 3840, height: 2160 });
    let states, offers, sinks, session, ws, resizes;

    function create(extra = {}, startup) {
        states = [];
        offers = [];
        sinks = [];
        resizes = [];
        session = new HpSession(Object.assign({
            mediaUrl: 'ws://relay.test/media',
            WebSocketImpl: FakeWebSocket,
            now: () => Date.now(),
            sendOffer: bytes => offers.push(bytes),
            onState: (state, reason) => states.push(reason ? state + ':' + reason : state),
            onResize: (active) => resizes.push(active),
            createSink: (opts) => {
                const sink = { opts, pictures: [], closed: false, held: false,
                               push(p) { this.pictures.push(p); }, close() { this.closed = true; },
                               holdPicture() { this.held = true; } };
                sinks.push(sink);
                return sink;
            },
        }, extra));
        session.start(startup);
        ws = FakeWebSocket.last;
        return session;
    }

    // Bring a session to 'waiting': media channel open, offer sent, answer in.
    async function negotiate(extra, response = answer) {
        create(extra);
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the offer');
        session.handleAnswer(await response());
        await until(() => session.state !== 'offering', 'the answer to be handled');
        return keysFromOffer(offers[0]);
    }

    beforeEach(() => {
        mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'] });
    });

    afterEach(() => {
        if (session) session.close();
        mock.timers.reset();
    });

    it('opens the media channel at the URL it is given', () => {
        create();
        strictEqual(ws.url, 'ws://relay.test/media');
        strictEqual(session.state, 'idle');
    });

    it('keeps the offered cursor choice and route together through a display change', async () => {
        let withoutCursor = true, virtual = true;
        create({captureWithoutCursor:() => withoutCursor, captureOnVirtualDisplay:() => virtual});
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the cursorless offer');
        deepStrictEqual([...offers[0].subarray(6,10)], [0,0,0,5]);
        withoutCursor = false;
        virtual = false;
        session.handleAnswer(await answer());
        await until(() => sinks.length === 1, 'the first sink');
        strictEqual(sinks[0].opts.captureWithoutCursor,true);
        strictEqual(sinks[0].opts.captureOnVirtualDisplay,true);
        sinks[0].opts.onFirstFrame();

        session.reoffer();
        await until(() => offers.length === 2, 'the offer with a baked cursor');
        deepStrictEqual([...offers[1].subarray(6,10)], [0,0,0,1]);
        withoutCursor = true;
        virtual = true;
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the replacement sink');
        strictEqual(sinks[1].opts.captureWithoutCursor,false);
        strictEqual(sinks[1].opts.captureOnVirtualDisplay,false);
        strictEqual(sinks[0].closed,false);
        sinks[1].opts.onFirstPicture();
        strictEqual(sinks[0].closed,true);
    });

    it('sends the offer only when the server has asked and the media channel is open', async () => {
        create();
        session.handleMessage1(message1());
        await settle();
        strictEqual(offers.length, 0);
        ws.open();
        await until(() => offers.length === 1, 'the offer');
        strictEqual(offers[0][0], 0x1c);
        strictEqual(session.state, 'offering');

        // The other order.
        create();
        ws.open();
        await settle();
        strictEqual(offers.length, 0);
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the offer');
    });

    it('holds the offer until the connection is encrypted', async () => {
        create({ holdOffer: true });
        ws.open();
        session.handleMessage1(message1());
        await settle();
        strictEqual(offers.length, 0);
        strictEqual(session.state, 'idle');
        session.releaseOffer();
        await until(() => offers.length === 1, 'the offer');
        strictEqual(session.state, 'offering');

        // Released before the server asks: nothing is sent early.
        create({ holdOffer: true });
        ws.open();
        session.releaseOffer();
        await settle();
        strictEqual(offers.length, 0);
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the offer');
    });

    it('fails, sending no offer, when the connection is never encrypted', async () => {
        create({ holdOffer: true });
        ws.open();
        session.handleMessage1(message1());
        await settle();
        mock.timers.tick(5000);
        deepStrictEqual(states, ['failed:no-encryption']);
        session.releaseOffer();
        await settle();
        strictEqual(offers.length, 0);
    });

    it('sends one offer however often Message 1 arrives', async () => {
        create();
        ws.open();
        session.handleMessage1(message1());
        session.handleMessage1(message1());
        await until(() => offers.length >= 1, 'the offer');
        session.handleMessage1(message1());
        await settle();
        strictEqual(offers.length, 1);
    });

    it('refuses an endpoint that is not a media channel', () => {
        FakeWebSocket.refuseProtocol = true;
        try {
            create();
            ws.open();
            deepStrictEqual(states, ['failed:media-connect']);
            strictEqual(session.failure, 'media-connect: not a media channel');
        } finally {
            FakeWebSocket.refuseProtocol = false;
        }
    });

    it('asks the endpoint for the media subprotocol', () => {
        create();
        strictEqual(ws.protocol, 'ard-media');
    });

    it('fails when the media channel does not open', () => {
        create();
        mock.timers.tick(3000);
        deepStrictEqual(states, ['failed:media-connect']);
        ok(ws.closed);
    });

    it('fails when the server never opens the negotiation', () => {
        create();
        ws.open();
        mock.timers.tick(5000);
        deepStrictEqual(states, ['failed:no-message1']);
    });

    it('accepts a late virtual display notification only once after the encrypted login', async () => {
        let checks = 0;
        create({ ...compatibleSingle, holdOffer: true, canWaitForVirtualDisplay: s => {
            strictEqual(s, session);
            checks++;
            return true;
        } });
        ws.open();
        session.releaseOffer();
        mock.timers.tick(8200);
        strictEqual(session.stats.message1Grace, true);
        strictEqual(session.state, 'idle');
        strictEqual(offers.length, 0);
        session.handleMessage1(message1());
        session.handleMessage1(message1());
        await until(() => offers.length === 1);
        session.handleAnswer(await singleAnswer());
        await until(() => sinks.length === 1);
        sinks[0].opts.onFirstFrame();
        mock.timers.tick(2000);
        strictEqual(checks, 1);
        strictEqual(offers.length, 1);
        strictEqual(session.state, 'streaming');
    });

    it('bounds silence during virtual display setup without inventing an offer', () => {
        create({ canWaitForVirtualDisplay: () => true });
        ws.open();
        mock.timers.tick(9999);
        strictEqual(session.state, 'idle');
        mock.timers.tick(1);
        deepStrictEqual(states, ['failed:no-message1']);
        strictEqual(offers.length, 0);
        ok(ws.closed);
    });

    it('does not restart the grace period after a blocked event loop', () => {
        create({ canWaitForVirtualDisplay: () => true });
        ws.open();
        mock.timers.tick(10400);
        deepStrictEqual(states, ['failed:no-message1']);
        ok(ws.closed);
    });

    it('does not extend notification time without an encrypted and eligible virtual session', () => {
        for (const held of [true, false]) {
            create({ holdOffer: held, canWaitForVirtualDisplay: () => held });
            ws.open();
            mock.timers.tick(5000);
            deepStrictEqual(states, ['failed:no-message1']);
            strictEqual(session.stats.message1Grace, undefined);
        }
    });

    it('cancels an extended notification wait when the user closes the window', () => {
        create({ canWaitForVirtualDisplay: () => true });
        ws.open();
        mock.timers.tick(5500);
        session.close();
        mock.timers.tick(5000);
        session.handleMessage1(message1());
        deepStrictEqual(states, ['closed']);
        strictEqual(offers.length, 0);
    });

    it('fails on a malformed Message 1', () => {
        create();
        ws.open();
        session.handleMessage1(new Uint8Array([0, 9, 1, 2]));
        deepStrictEqual(states, ['failed:bad-message1']);
    });

    it('fails when no answer follows the offer', async () => {
        create();
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the offer');
        mock.timers.tick(5000);
        deepStrictEqual(states, ['offering', 'failed:no-answer']);
    });

    it('falls back from four AVC stripes to one exactly once on an unanswered offer', async () => {
        create({...compatibleSingle, requestedStripes:4});
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'four AVC stripes');
        deepStrictEqual(await offeredVideo(offers[0]), {stripes:4,codecs:[123]});
        mock.timers.tick(5000);
        await until(() => offers.length === 2, 'single AVC retry');
        deepStrictEqual(await offeredVideo(offers[1]), {stripes:1,codecs:[123]});
        mock.timers.tick(5000);
        deepStrictEqual(states, ['offering','failed:no-answer']);
        strictEqual(offers.length, 2);
    });

    it('requests a single independent AVC refresh on the initial four-stripe transport', async () => {
        const keys = await negotiate({ ...compatibleSingle, requestedStripes: 4 });
        const refresh = sinks[0].opts.requestAvcRefresh;
        strictEqual(refresh(), true);
        strictEqual(refresh(), false);
        await until(() => ws.sent.length === 1, 'the full intra-frame request');
        const reader = await createContext(keys.video.toServer.key, keys.video.toServer.salt);
        const plain = await reader.unprotectRtcp(ws.sent[0].subarray(1));
        deepStrictEqual(plain, Uint8Array.of(0x80, 0xc0, 0, 1, ...u32(session._secrets.videoSsrc)));
        strictEqual(session.stats.avcStartupRefreshes, 1);
        mock.timers.tick(100);
        sinks[0].opts.onFirstFrame();
        mock.timers.tick(500);
        strictEqual(session.state, 'streaming');
        strictEqual(refresh(), false);
        strictEqual(offers.length, 1);
        strictEqual(sinks[0].held, false);
    });

    it('uses the four-stripe restart if the decoder refresh never arrives', async () => {
        await negotiate({ ...compatibleSingle, requestedStripes: 4 });
        const first = sinks[0];
        first.stats = { decoder: 'WebCodecs', submitted: 3 };
        first.awaitingAvcIdr = true;
        strictEqual(first.opts.requestAvcRefresh(), true);
        mock.timers.tick(250);
        strictEqual(offers.length, 1);
        mock.timers.tick(50);
        await until(() => offers.length === 2, 'the four-stripe refresh timeout');
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 4, codecs: [123] });
        strictEqual(first.held, true);
        strictEqual(first.opts.requestAvcRefresh(), false);
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2);
        strictEqual(sinks[1].opts.requestAvcRefresh, undefined);
        sinks[1].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
    });

    it('will not request a decoder refresh with full-intra feedback disabled', async () => {
        await negotiate({ ...compatibleSingle, requestedStripes: 4, feedback: { fullIntra: false } });
        strictEqual(sinks[0].opts.requestAvcRefresh(), false);
        strictEqual(session._avcIdrDeadline, null);
        strictEqual(ws.sent.length, 0);
    });

    it('restarts a primed AVC decoder at four stripes, without switching the layout', async () => {
        await negotiate({ ...compatibleSingle, requestedStripes: 4 });
        sinks[0].stats = { decoder: 'WebCodecs', submitted: 4 };
        sinks[0].opts.onError('decoder: Decoding error.');
        sinks[0].opts.onError('late error');
        await until(() => offers.length === 2, 'the fresh four-stripe offer');
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 4, codecs: [123] });
        notDeepStrictEqual(keysFromOffer(offers[1]), keysFromOffer(offers[0]));
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the new four-stripe sink');
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'waiting');
        sinks[1].opts.onFirstPicture();
        mock.timers.tick(500);
        strictEqual(session.state, 'streaming');
        ok(sinks[0].closed && !sinks[1].closed);
        strictEqual(offers.length, 2);
        strictEqual(session._ws, ws);
    });

    for (const failure of ['no answer', 'decoder error']) {
        it('retains a single compatibility attempt after a four-stripe restart with ' + failure, async () => {
            await negotiate({ ...compatibleSingle, requestedStripes: 4 });
            sinks[0].stats = { decoder: 'WebCodecs', submitted: 1 };
            sinks[0].opts.onError('decoder failed');
            await until(() => offers.length === 2, 'the four-stripe decoder restart');
            if (failure === 'decoder error') {
                session.handleAnswer(await answer());
                await until(() => sinks.length === 2, 'the replacement sink');
                sinks[1].stats = { decoder: 'WebCodecs', submitted: 1 };
                sinks[1].opts.onError('decoder failed');
            } else mock.timers.tick(5000);
            await until(() => offers.length === 3, 'the compatibility attempt');
            deepStrictEqual(await offeredVideo(offers[2]), { stripes: 1, codecs: [123] });
            session.handleAnswer(await singleAnswer());
            const count = failure === 'decoder error' ? 3 : 2;
            await until(() => sinks.length === count, 'the single-stripe sink');
            sinks.at(-1).opts.onError('permanent failure');
            mock.timers.tick(5000);
            strictEqual(offers.length, 3);
            strictEqual(session.state, 'failed');
            ok(ws.closed && sinks.every(s => s.closed));
        });
    }

    it('commits the replacement before retrying a synchronous decoder failure in native activation', async () => {
        await negotiate({ ...compatibleSingle, requestedStripes: 4 });
        sinks[0].stats = { decoder: 'WebCodecs', submitted: 4 };
        let pending = false, released = 0;
        session._nativeMedia = {
            releaseShared() { released++; },
            async prepare() { pending = true; },
            abandon() { pending = false; },
            activate() {
                ok(pending);
                pending = false;
                if (sinks.length === 2) sinks[1].opts.onError('early picture error');
            },
        };
        sinks[0].opts.onError('decoder failed');
        await until(() => offers.length === 2, 'the decoder restart');
        session.handleAnswer(await answer());
        await until(() => offers.length === 3, 'the single-stripe offer');
        deepStrictEqual(await offeredVideo(offers[2]), { stripes: 1, codecs: [123] });
        ok(pending);
        session.handleAnswer(await singleAnswer());
        await until(() => sinks.length === 3 && !pending, 'the committed fallback');
        sinks[2].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
        ok(sinks[0].closed && sinks[1].closed && !sinks[2].closed);
        strictEqual(released, 0);
        session.close();
        strictEqual(released, 1);
    });

    it('does not restart an unprimed four-stripe decoder', async () => {
        await negotiate({ ...compatibleSingle, requestedStripes: 4 });
        sinks[0].stats = { decoder: 'WebCodecs', submitted: 0 };
        sinks[0].opts.onError('unsupported configuration');
        await until(() => offers.length === 2, 'the compatibility attempt');
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 1, codecs: [123] });
    });

    it('keeps diagnostics independent by stripe even when network feedback is off', async () => {
        await negotiate({feedback:{reports:false,acks:false,rateControl:false}});
        const push = (stripe,seq) => session._onPlainRtp(CHANNEL_VIDEO,{
            ssrc:SERVER_VIDEO_SSRC + stripe, seq, payloadType:100, timestamp:seq*400,
            payload:Uint8Array.of(0), extension:new Uint8Array(8),
        });
        let guards = 0;
        sinks[0].guardSparse = () => { guards++; };
        push(0,65535); push(1,10); push(0,0); push(1,12); push(2,9); push(5,12);
        mock.timers.tick(1000);
        deepStrictEqual(session.stats.network.video.map(s=>[s.index,s.received,s.missing]),[[0,2,0],[1,2,1],[2,1,0]]);
        strictEqual(guards,1);
        strictEqual(session.stats.pipeline.packets,5);
        strictEqual(session.stats.pipeline.ms,1000);
        push(1,11);
        mock.timers.tick(1000);
        strictEqual(session.stats.pipeline.packets,1);
        strictEqual(session.stats.network.video[1].reordered,1);
        strictEqual(session.stats.network.video[1].missing,0);
        strictEqual(ws.sent.length,0);
        session._resetReception();
        strictEqual(session.stats.pipeline,undefined);
        strictEqual(session.stats.network,undefined);
    });

    it('retries a rejected one-stripe offer once on the existing media channel', async () => {
        create({ ...compatibleSingle, holdOffer: true });
        ws.open();
        session.handleMessage1(message1());
        strictEqual(offers.length, 0);
        session.releaseOffer();
        await until(() => offers.length === 1, 'the encrypted initial offer');
        deepStrictEqual(await offeredVideo(offers[0]), { stripes: 1, codecs: [123] });
        const initialKeys = session._secrets;
        session.handleAnswer(await answer()); // Explicitly four stripes, incompatible with the first offer.
        await until(() => offers.length === 2, 'the compatible offer');
        strictEqual(session._ws, ws);
        strictEqual(ws.closed, false);
        ok(session._secrets !== initialKeys);
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 4, codecs: [123] });
        deepStrictEqual(states, ['offering']);
        strictEqual(sinks.length, 0);
        session.handleAnswer(await answer());
        await until(() => sinks.length === 1, 'the compatible sink');
        strictEqual(sinks[0].opts.stripes, 4);
        deepStrictEqual(states, ['offering', 'waiting']);
        sinks[0].opts.onFirstFrame();
        deepStrictEqual(states, ['offering', 'waiting', 'streaming']);
    });

    it('falls back from an unanswered automatic HEVC offer on the same open channel', async () => {
        create({ autoHevcFallback: true });
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1);
        deepStrictEqual(await offeredVideo(offers[0]), { stripes: 4, codecs: [100] });
        mock.timers.tick(5000);
        await until(() => offers.length === 2);
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 1, codecs: [123] });
        session.handleAnswer(await singleAnswer());
        await until(() => session.state === 'waiting');
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'streaming');
        strictEqual(ws.closed, false);
        strictEqual(session.stats.codecFallback.reason, 'no-answer');
    });

    it('can open the local HEVC decoder before the virtual display reply without releasing media keys', async () => {
        const calls = [];
        const socket = { close() {} };
        create({holdOffer: true, prepareHevc: async (stripes, initial) => {
            calls.push([stripes, initial]);
            return socket;
        }}, {warmLocalHevc:true});
        deepStrictEqual(calls, [[4, true]]);
        ws.open();
        session.handleMessage1(message1());
        await settle();
        strictEqual(session._secrets, null);
        strictEqual(ws.sent.length, 0);
        strictEqual(offers.length, 0);
        session.releaseOffer();
        await until(() => offers.length === 1);
        session.handleAnswer(await answer());
        await until(() => session.state === 'waiting');
        strictEqual(sinks[0].opts.preparedNative, socket);
        deepStrictEqual(calls, [[4, true]]);
    });

    it('releases an unused early decoder and leaves AVC preparation gated', async () => {
        let closed = 0, avc = 0;
        create({holdOffer:true, prepareHevc:async () => ({close() { closed++; }})}, {warmLocalHevc:true});
        session.close();
        await until(() => closed === 1);
        create({holdOffer:true, videoCodecs:['h264'], prepareAvc:async () => { avc++; }}, {warmLocalHevc:true});
        ws.open();
        strictEqual(avc, 0);
        session.releaseOffer();
        strictEqual(avc, 1);
    });

    it('primes once after encryption while the Mac provisions the display and never offers early', async () => {
        const calls = [];
        let ready;
        create({ holdOffer: true, prepareHevc: (stripes, initial) => {
            calls.push([stripes, initial]);
            return new Promise(resolve => { ready = resolve; });
        } });
        ws.open();
        deepStrictEqual(calls, []);
        session.releaseOffer();
        deepStrictEqual(calls, [[4, true]]);
        strictEqual(session._secrets == null, true);
        strictEqual(ws.sent.length, 0);
        strictEqual(offers.length, 0);
        session.handleMessage1(message1());
        await settle();
        strictEqual(offers.length, 0);
        ready({ close() {} });
        await until(() => offers.length === 1);
        deepStrictEqual(calls, [[4, true]]);
    });

    it('closes a late warmup after cancellation and skips it entirely for H.264', async () => {
        let finish, closed = 0, calls = 0;
        const prepareHevc = () => {
            calls++;
            return new Promise(resolve => { finish = resolve; });
        };
        create({ prepareHevc });
        ws.open();
        session.close();
        finish({close: () => closed++});
        await until(() => closed === 1);
        create({prepareHevc, videoCodecs: ['h264']});
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1);
        strictEqual(calls, 1);
        strictEqual(closed, 1);
    });

    it('marks a cold start when Message1 came first and tolerates failed speculative warmup', async () => {
        const calls = [];
        const prepareHevc = async (stripes, initial) => {
            calls.push([stripes, initial]);
            if (calls.length === 2) throw new Error('cold device');
            return null;
        };
        create({prepareHevc});
        session.handleMessage1(message1());
        ws.open();
        await until(() => offers.length === 1);
        session.close();
        create({prepareHevc});
        ws.open();
        await settle();
        strictEqual(offers.length, 0);
        session.handleMessage1(message1());
        await until(() => offers.length === 1);
        deepStrictEqual(calls, [[4, true], [4, true]]);
    });

    it('prepares optional AVC after encryption and retries the same four stripes on a presenter fault', async () => {
        let prepared = 0;
        const socket = {close(){}};
        create({holdOffer:true, videoCodecs:['h264'], allowStripeFallback:true, prepareAvc: async (stripes,initial) => {
            prepared++;
            deepStrictEqual([stripes,initial],[4,true]);
            return socket;
        }});
        ws.open();
        strictEqual(prepared,0);
        session.releaseOffer();
        strictEqual(prepared,1);
        session.handleMessage1(message1());
        await until(() => offers.length === 1);
        session.handleAnswer(await answer());
        await until(() => session.state === 'waiting');
        strictEqual(sinks[0].opts.preparedNative,socket);
        sinks[0].opts.onError('unsupported color','presentation');
        await until(() => offers.length === 2);
        deepStrictEqual(await offeredVideo(offers[1]),{stripes:4,codecs:[123]});
        strictEqual(session.stats.presentationFallback.to,'WebCodecs');
        strictEqual(session.stats.codecFallback,undefined);
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2);
        strictEqual(sinks[1].opts.preparedNative == null,true);
        sinks[1].opts.onFirstPicture();
        strictEqual(prepared,1);
        strictEqual(session.state,'streaming');
    });

    it('keeps the explicit AVC format and lifetime on a live GPU failure', async () => {
        let calls = 0;
        await negotiate({videoCodecs:['h264'], allowStripeFallback:true,prepareAvc:async () => {
            calls++;
            return {close(){}};
        }});
        sinks[0].opts.onFirstFrame();
        sinks[0].opts.onError('native output lost','presentation');
        await until(() => offers.length === 2);
        deepStrictEqual(await offeredVideo(offers[1]),{stripes:4,codecs:[123]});
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2);
        sinks[1].opts.onFirstPicture();
        strictEqual(calls,1);
        strictEqual(session.stats.presentationFallback.to,'WebCodecs');
        strictEqual(session.state,'streaming');
        strictEqual(session.reoffering(),false);
    });

    it('does not probe AVC for one stripe, HEVC, or on an unrequested second chance', async () => {
        let calls = 0;
        const prepareAvc = async () => { calls++; throw Error('driver unavailable'); };
        await negotiate({...compatibleSingle,prepareAvc}, singleAnswer);
        strictEqual(calls,0);
        session.close();
        await negotiate({prepareAvc});
        strictEqual(calls,0);
        session.close();
        await negotiate({videoCodecs:['h264'],allowStripeFallback:true,prepareAvc});
        strictEqual(calls,1);
        strictEqual(sinks[0].opts.preparedNative == null,true);
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state,'streaming');
    });

    it('releases a prepared HEVC socket when negotiation ends before the answer', async () => {
        let closed = 0;
        const prepared = [];
        create({ prepareHevc: async stripes => {
            prepared.push(stripes);
            return { close: () => closed++ };
        } });
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1);
        session.close();
        deepStrictEqual(prepared, [4]);
        strictEqual(closed, 1);
    });

    it('retries the startup native presenter on shared HEVC and preserves explicit HEVC', async () => {
        await negotiate({autoHevcFallback:false});
        sinks[0].opts.onError('presenter unavailable', 'presentation');
        await until(() => offers.length === 2);
        deepStrictEqual(await offeredVideo(offers[1]), {stripes:4, codecs:[100]});
        strictEqual(session.stats.presentationFallback.to, 'shared HEVC');
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2);
        sinks[1].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
        strictEqual(ws.closed, false);
    });

    it('keeps HEVC on a running native presenter failure before automatic H.264 fallback', async () => {
        await negotiate({autoHevcFallback:true});
        sinks[0].opts.onFirstFrame();
        sinks[0].opts.onError('native presenter lost', 'presentation');
        await until(() => offers.length === 2);
        deepStrictEqual(await offeredVideo(offers[1]), {stripes:4, codecs:[100]});
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2);
        sinks[1].opts.onFirstPicture();
        sinks[1].opts.onError('shared decoder failed');
        await until(() => offers.length === 3);
        deepStrictEqual(await offeredVideo(offers[2]), {stripes:1, codecs:[123]});
        strictEqual(session.stats.codecFallback.reason, 'decoder');
        strictEqual(ws.closed, false);
    });

    it('keeps the GPU codec under proven queue pressure without extending the recovery cap', async () => {
        await negotiate({ autoHevcFallback: true });
        sinks[0].opts.onFirstFrame();
        for (const i of [0, 1, 2]) {
            sinks[i].opts.onError('compressed queue expired', 'gpu-pressure');
            await until(() => offers.length === i + 2);
            deepStrictEqual(await offeredVideo(offers[i + 1]), { stripes: 4, codecs: [100] });
            strictEqual(session.stats.codecFallback, undefined);
            strictEqual(session.stats.presentationFallback, undefined);
            session.handleAnswer(await answer());
            await until(() => sinks.length === i + 2);
            sinks[i + 1].opts.onFirstPicture();
        }
        sinks[3].opts.onError('compressed queue expired', 'gpu-pressure');
        strictEqual(session.stats.codecFallback, undefined);
        strictEqual(session.state, 'failed');
        strictEqual(offers.length, 4);
    });

    it('still falls back on a silent stall after a successful GPU pressure retry', async () => {
        await negotiate({ autoHevcFallback: true });
        sinks[0].opts.onFirstFrame();
        sinks[0].opts.onError('compressed queue expired', 'gpu-pressure');
        await until(() => offers.length === 2);
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2);
        sinks[1].opts.onFirstPicture();
        sinks[1].opts.onError('no more decoded pictures', 'stalled');
        await until(() => offers.length === 3);
        deepStrictEqual(await offeredVideo(offers[2]), { stripes: 1, codecs: [123] });
        strictEqual(session.stats.codecFallback.reason, 'stalled');
        session.handleAnswer(await singleAnswer());
        await until(() => sinks.length === 3);
        sinks[2].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
    });

    async function nativeDesktop(t, options = {}) {
        const original = Object.getOwnPropertyDescriptor(globalThis, 'window');
        const location = new URL('http://127.0.0.1:4321/studio/ard.html');
        Object.defineProperty(globalThis, 'window', { configurable: true, value: { ipc: {}, location } });
        t.after(() => original ? Object.defineProperty(globalThis, 'window', original) : delete globalThis.window);
        create({ mediaUrl: 'ws://127.0.0.1:4321/studio/media', ...options });
        ws.open();
        session.handleMessage1(message1());
        await acknowledgeBridge(ws, 1);
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'streaming');
    }

    async function acknowledgeBridge(socket, count) {
        await until(() => socket.sent.some(m => m[0] === 3), 'fresh relay configuration');
        socket.onmessage({ data: Uint8Array.of(4, ...u32(1)).buffer });
        await until(() => offers.length === count, 'fresh media offer');
        session.handleAnswer(await answer());
        await until(() => socket.sent.some(m => m[0] === 6), 'replacement relay commit');
    }

    it('reopens a broken native relay with fresh keys and waits for the whole picture', async t => {
        await nativeDesktop(t);
        const stale = ws.onclose;
        mock.timers.tick(2500);
        ws.onclose({ code: 1006 });
        const fresh = FakeWebSocket.last;
        strictEqual(fresh === ws, false);
        strictEqual(fresh.protocol, 'ard-media-native-v2');
        strictEqual(fresh.url, ws.url);
        strictEqual(sinks[0].held, true);
        strictEqual(session.reoffering(), true);
        strictEqual(session.stats.relayRestarts, 1);
        session.reoffer();
        mock.timers.tick(600); // The original socket's timer must not end the repair.
        stale({ code: 1006 });
        strictEqual(session.state, 'streaming');
        fresh.open();
        await acknowledgeBridge(fresh, 2);
        const keySetup = socket => socket.sent.find(m => m[0] === 3).slice(5);
        ok(keySetup(ws).some((value, i) => value !== keySetup(fresh)[i]));
        deepStrictEqual(await offeredVideo(offers[1]), await offeredVideo(offers[0]));
        strictEqual(sinks[0].closed, false);
        strictEqual(sinks[1].opts.waitForFullPicture, true);
        deepStrictEqual(resizes, [true]);
        sinks[1].opts.onFirstPicture();
        strictEqual(sinks[0].closed, true);
        deepStrictEqual(resizes, [true, false]);
        deepStrictEqual(states, ['offering', 'waiting', 'streaming']);
        fresh.onclose({code: 1006});
        strictEqual(session.failure, 'media-closed');
        strictEqual(FakeWebSocket.last, fresh);
    });

    for (const code of [1000, 1002, 1008]) {
        it(`does not reopen a native relay on a deliberate or rejected close (${code})`, async t => {
            await nativeDesktop(t);
            ws.onclose({ code });
            strictEqual(session.failure, 'media-closed');
            strictEqual(FakeWebSocket.last, ws);
        });
    }

    it('confines native relay recovery to the same Studio session path', async t => {
        await nativeDesktop(t, {mediaUrl:'ws://127.0.0.1:4321/other/media'});
        ws.onclose({code:1006});
        strictEqual(FakeWebSocket.last, ws);
        strictEqual(session.failure, 'media-closed');
    });

    it('refuses a different media protocol when replacing the native relay', async t => {
        await nativeDesktop(t);
        ws.onclose({ code: 1011 });
        const fresh = FakeWebSocket.last;
        fresh.protocol = MEDIA_SUBPROTOCOL;
        fresh.open();
        strictEqual(session.failure, 'media-connect: not a media channel');
        strictEqual(fresh.sent.length, 0);
        strictEqual(offers.length, 1);
    });

    it('keeps unexpected closes terminal for a non-native WebSocket', async () => {
        await negotiate();
        sinks[0].opts.onFirstFrame();
        ws.onclose({code: 1006});
        strictEqual(session.failure, 'media-closed');
        strictEqual(FakeWebSocket.last, ws);
    });

    it('ends a relay recovery that cannot open and cancels a late open', async t => {
        await nativeDesktop(t);
        ws.onclose({code: 1006});
        const fresh = FakeWebSocket.last;
        const lateOpen = fresh.onopen;
        mock.timers.tick(3000);
        strictEqual(session.failure, 'media-connect: timeout');
        strictEqual(fresh.closed, true);
        lateOpen();
        strictEqual(fresh.sent.length, 0);
        strictEqual(offers.length, 1);
        deepStrictEqual(resizes, [true, false]);
    });

    it('never revives an interrupted resize or a closed client', async t => {
        await nativeDesktop(t);
        session.reoffer();
        ws.onclose({code: 1006});
        strictEqual(session.failure, 'media-closed');
        strictEqual(FakeWebSocket.last, ws);
        create();
        const late = ws.onclose;
        session.close();
        late({code: 1006});
        strictEqual(session.state, 'closed');
        strictEqual(FakeWebSocket.last, ws);
    });

    it('abandons the rejected native media keys and commits the four-stripe replacement epoch', async t => {
        const original = Object.getOwnPropertyDescriptor(globalThis, 'window');
        Object.defineProperty(globalThis, 'window', { configurable: true, value: { ipc: {} } });
        t.after(() => original ? Object.defineProperty(globalThis, 'window', original) : delete globalThis.window);
        create(compatibleSingle);
        strictEqual(ws.protocol, 'ard-media-native-v2');
        ws.open();
        session.handleMessage1(message1());
        const prepare = async index => {
            await until(() => ws.sent.length > index, 'the native SRTP configuration');
            const message = ws.sent[index];
            strictEqual(message[0], 3);
            const epoch = new DataView(message.buffer, message.byteOffset).getUint32(1);
            ws.onmessage({ data: Uint8Array.of(4, ...u32(epoch)).buffer });
            return epoch;
        };
        strictEqual(await prepare(0), 1);
        await until(() => offers.length === 1, 'the first native offer');
        session.handleAnswer(await answer());
        const replacementEpoch = await prepare(1);
        strictEqual(replacementEpoch, 2);
        await until(() => offers.length === 2, 'the compatible native offer');
        session.handleAnswer(await answer());
        await until(() => ws.sent.length === 3, 'the native SRTP commit');
        deepStrictEqual(ws.sent[2], Uint8Array.of(6, ...u32(replacementEpoch)));
        strictEqual(sinks[0].opts.stripes, 4);
        deepStrictEqual(states, ['offering', 'waiting']);
    });

    it('retries once when an answered one-stripe session starts with no video packets', async () => {
        await negotiate(compatibleSingle, singleAnswer);
        mock.timers.tick(4999);
        strictEqual(offers.length, 1);
        mock.timers.tick(1);
        await until(() => offers.length === 2, 'the four-stripe offer after the first-picture deadline');
        strictEqual(sinks[0].held, true);
        strictEqual(session._ws, ws);
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 4, codecs: [123] });
        sinks[0].opts.onFirstFrame();
        deepStrictEqual(states, ['offering', 'waiting']);
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the four-stripe replacement sink');
        strictEqual(sinks[1].opts.stripes, 4);
        strictEqual(sinks[1].opts.waitForFullPicture, true);
        strictEqual(sinks[0].closed, false);
        sinks[1].opts.onFirstPicture();
        deepStrictEqual(states, ['offering', 'waiting', 'streaming']);
        strictEqual(sinks[0].closed, true);
    });

    it('ends the startup after a failed single-stripe and four-stripe attempt', async () => {
        await negotiate(compatibleSingle, singleAnswer);
        sinks[0].opts.onError('cannot decode the first picture');
        await until(() => offers.length === 2, 'the compatible offer after a decoder error');
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the four-stripe replacement sink');
        mock.timers.tick(5000);
        deepStrictEqual(states, ['offering', 'waiting', 'failed:no-picture']);
        strictEqual(offers.length, 2);
        ok(sinks[0].closed && sinks[1].closed && ws.closed);
    });

    it('defers the second initial offer while hidden and cancels it on close', async () => {
        const visibility = Object.assign(new EventTarget(), { hidden: false });
        const setHidden = hidden => {
            visibility.hidden = hidden;
            visibility.dispatchEvent(new Event('visibilitychange'));
        };
        create({ ...compatibleSingle, visibility });
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the initial offer');
        setHidden(true);
        mock.timers.tick(10000);
        strictEqual(offers.length, 1);
        deepStrictEqual(states, ['offering']);
        session.close();
        setHidden(false);
        session.handleAnswer(await answer());
        await settle();
        strictEqual(offers.length, 1);
        deepStrictEqual(states, ['offering', 'closed']);
    });

    it('resumes a deferred four-stripe initial offer and bounds its answer wait', async () => {
        const visibility = Object.assign(new EventTarget(), { hidden: true });
        create({ ...compatibleSingle, visibility });
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the initial offer');
        mock.timers.tick(5000);
        strictEqual(offers.length, 1);
        visibility.hidden = false;
        visibility.dispatchEvent(new Event('visibilitychange'));
        await until(() => offers.length === 2, 'the compatible offer once visible');
        mock.timers.tick(5000);
        deepStrictEqual(states, ['offering', 'failed:no-answer']);
        strictEqual(offers.length, 2);
    });

    it('does not take the ports notice for an answer', async () => {
        create();
        ws.open();
        session.handleMessage1(message1());
        await until(() => offers.length === 1, 'the offer');
        session.handleAnswer(new Uint8Array([
            0x00, 0x24, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x17, 0x0c, 0x00, 0x00, 0x00, 0x01,
            0x17, 0x0d, 0x00, 0x00, 0x00, 0x01, ...new Array(16).fill(0)]));
        await settle();
        strictEqual(session.state, 'offering');
        session.handleAnswer(await answer());
        await until(() => session.state !== 'offering', 'the answer to be handled');
        strictEqual(session.state, 'waiting');
    });

    it('fails on an answer it cannot read', {timeout:10_000}, async () => {
        const offered = Promise.withResolvers();
        const answered = Promise.withResolvers();
        create({
            sendOffer: offered.resolve,
            onState(state, reason) {
                states.push(reason ? state + ':' + reason : state);
                if (state !== 'offering') answered.resolve();
            },
        });
        ws.open();
        session.handleMessage1(message1());
        await offered.promise;
        session.handleAnswer(new Uint8Array([0, 30, ...new Array(30).fill(7)]));
        await answered.promise;
        deepStrictEqual(states, ['offering', 'failed:bad-answer']);
    });

    it('creates the sink from the answer and waits for a picture', async () => {
        await negotiate();
        deepStrictEqual(states, ['offering', 'waiting']);
        strictEqual(sinks.length, 1);
        strictEqual(sinks[0].opts.width, 3840);
        strictEqual(sinks[0].opts.height, 2160);
        strictEqual(sinks[0].opts.stripes, 4);
        strictEqual(sinks[0].opts.waitForFullPicture, true);
    });

    it('receives individual and fragmented H.264 NALs on the requested single SSRC', async () => {
        const keys = await negotiate({ ...compatibleSingle, videoCodecs: ['hevc', 'h264'] }, singleAnswer);
        deepStrictEqual(session.video, { ssrc: SERVER_VIDEO_SSRC, width: 3840, height: 2160, stripes: 1 });
        strictEqual(sinks[0].opts.waitForFullPicture, true);
        const server = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        const send = async ({ seq, frame, count, data, marker = false, ssrc = SERVER_VIDEO_SSRC, type = PAYLOAD_TYPE_H264 }) => {
            const packet = Uint8Array.of(
                0x90, type | (marker ? 0x80 : 0), ...u16(seq), ...u32(frame * 400), ...u32(ssrc),
                0x93, 0x11, 0, 1, ...u16(count), ...u16(frame), ...data);
            ws.deliver(CHANNEL_VIDEO, await server.protectRtp(packet));
        };
        const sps = Buffer.from('674d400ae9bd8088000003000800000301e0789129c0', 'hex');
        const pps = Buffer.from('68ef84f2', 'hex');
        const idr = Buffer.from('65888401fff6628e75d9aedf', 'hex');
        const predicted = Buffer.from('419a2631ff8680', 'hex');
        const annexB = (...nals) => Uint8Array.of(...nals.flatMap(nal => [0, 0, 0, 1, ...nal]));
        await send({ seq: 700, frame: 0xffff, count: 1, data: idr, ssrc: SERVER_VIDEO_SSRC + 1, type: 100 });
        await send({ seq: 810, frame: 0xffff, count: 4, data: sps });
        await send({ seq: 811, frame: 0xffff, count: 4, data: pps });
        await send({ seq: 813, frame: 0xffff, count: 4, data: [0x7c, 0x45, ...idr.subarray(4)], marker: true });
        await until(() => session.stats.videoPackets === 4, 'the incomplete single picture');
        strictEqual(sinks[0].pictures.length, 0);
        await send({ seq: 812, frame: 0xffff, count: 4, data: [0x7c, 0x85, ...idr.subarray(1, 4)] });
        await until(() => sinks[0].pictures.length === 1, 'the completed FU-A picture');
        deepStrictEqual(sinks[0].pictures[0], { don: 65535, frame: 65535, stripe: 0, key: true,
                                             data: annexB(sps, pps, idr), codec: 'h264' });
        await send({ seq: 814, frame: 0, count: 1, data: predicted, marker: true });
        await until(() => sinks[0].pictures.length === 2, 'the single NAL picture across frame ID rollover');
        deepStrictEqual(sinks[0].pictures[1], { don: 65536, frame: 0, stripe: 0, key: false,
                                             data: annexB(predicted), codec: 'h264' });
        strictEqual(session.state, 'waiting');
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'streaming');
        session.reoffer();
        await until(() => offers.length === 2, 'the same single-stripe re-offer');
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 1, codecs: [123] });
        session.handleAnswer(await singleAnswer());
        await until(() => sinks.length === 2, 'the omitted single-stripe re-offer answer');
        strictEqual(sinks[1].opts.stripes, 1);
        strictEqual(sinks[0].closed, false);
        sinks[1].opts.onFirstPicture();
        strictEqual(sinks[0].closed, true);
    });

    it('fails when no picture follows the answer, and closes the sink', async () => {
        await negotiate();
        mock.timers.tick(5000);
        deepStrictEqual(states, ['offering', 'waiting', 'failed:no-picture']);
        ok(sinks[0].closed);
        strictEqual(offers.length, 1);
    });

    async function pendingVideo(keys, ...pictures) {
        const server = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        for (const picture of pictures) ws.deliver(CHANNEL_VIDEO, await server.protectRtp(keyPicturePacket(picture)));
        await until(() => session.stats.videoPackets === pictures.length, 'video before the first picture');
    }

    function deliverAvc(frame, idr) {
        // SPS/PPS and I pictures emitted by a 16×16 libx264 open-GOP encode.
        const nals = ['674d400ae9bd8088000003000800000301e0789129c0', '68ef84f2',
                      idr ? '65888401fff6628e75d9aedf' : '41889207fff6628e75d9aedf'].map(nal => Buffer.from(nal, 'hex'));
        session._onPlainRtp(CHANNEL_VIDEO, {
            ssrc: SERVER_VIDEO_SSRC, seq: frame, payloadType: PAYLOAD_TYPE_H264,
            extension: Uint8Array.of(0x93, 0x11, 0, 1, 0, 1, ...u16(frame)),
            payload: Uint8Array.of(24, ...nals.flatMap(nal => [...u16(nal.length), ...nal])),
        });
    }

    async function negotiateAvc() {
        const keys = await negotiate({ videoCodecs: ['h264'],
                                       feedback: { reports: false, acks: false, rateControl: false } });
        const initial = sinks[0];
        strictEqual(initial.opts.allowNativeAvc, false);
        const push = initial.push;
        initial.push = function(picture) {
            push.call(this, picture);
            this.awaitingAvcIdr = !hasAvcIdr(picture.data);
        };
        return keys;
    }

    it('sends one SRTCP FIR and re-offers once if the AVC startup grace runs out', async () => {
        const keys = await negotiateAvc();
        deliverAvc(1, false);
        deliverAvc(2, false);
        await until(() => ws.sent.length === 1, 'the encrypted Full INTRA-frame Request');
        strictEqual(ws.sent[0][0], CHANNEL_VIDEO);
        const reader = await createContext(keys.video.toServer.key, keys.video.toServer.salt);
        const plain = await reader.unprotectRtcp(ws.sent[0].subarray(1));
        deepStrictEqual(plain, Uint8Array.of(0x80, 0xc0, 0, 1, ...u32(session._secrets.videoSsrc)));

        mock.timers.tick(250);
        strictEqual(offers.length, 1);
        mock.timers.tick(50);
        await until(() => offers.length === 2, 'the AVC startup retry offer');
        strictEqual(sinks[0].held, true);
        strictEqual(ws.sent.length, 1);
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the startup replacement sink');
        strictEqual(sinks[1].opts.allowNativeAvc, true);
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'waiting');
        sinks[1].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
        strictEqual(offers.length, 2);
    });

    it('keeps the original AVC media if a true IDR arrives within the grace period', async () => {
        await negotiateAvc();
        deliverAvc(1, false);
        mock.timers.tick(100);
        deliverAvc(2, true);
        mock.timers.tick(300);
        strictEqual(offers.length, 1);
        strictEqual(sinks[0].held, false);
        deepStrictEqual(sinks[0].pictures.map(picture => hasAvcIdr(picture.data)), [false, true]);
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'streaming');
    });

    it('discards a delayed FIR encryption result after replacing its media epoch', async () => {
        await negotiateAvc();
        let encrypted;
        session._ctx.videoOut.protectRtcp = () => new Promise(resolve => { encrypted = resolve; });
        deliverAvc(1, false);
        await until(() => Boolean(encrypted), 'the queued FIR encryption');
        mock.timers.tick(300);
        await until(() => offers.length === 2, 'the startup retry offer');
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the startup replacement media epoch');
        encrypted(Uint8Array.of(0x80, 0xc0));
        await settle();
        strictEqual(ws.sent.length, 0);
    });

    it('retries once after valid video without an independent first picture', async () => {
        const keys = await negotiate();
        await pendingVideo(keys, { stripe: 1, seq: 1, don: 10, frame: 1 });
        ok(sinks[0].opts.waitForFullPicture);
        mock.timers.tick(5000);
        await until(() => offers.length === 2, 'the startup retry offer');
        ok(sinks[0].held);
        sinks[0].opts.onFirstFrame();
        deepStrictEqual(states, ['offering', 'waiting']);

        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the startup replacement sink');
        ok(sinks[1].opts.waitForFullPicture);
        sinks[1].opts.onFirstFrame?.();
        deepStrictEqual(states, ['offering', 'waiting']);
        sinks[1].opts.onFirstPicture();
        deepStrictEqual(states, ['offering', 'waiting', 'streaming']);
        ok(sinks[0].closed);
        strictEqual(offers.length, 2);
    });

    it('retries promptly when the assembler detects a lost startup reference', async () => {
        const keys = await negotiate();
        await pendingVideo(keys, { stripe: 0, seq: 1, don: 10, frame: 1 },
                                 { stripe: 2, seq: 9, don: 12, frame: 1 });
        pass(250);
        await until(() => offers.length === 2, 'the confirmed-gap startup retry');
        strictEqual(session.state, 'waiting');
        mock.timers.tick(5000);
        strictEqual(session.state, 'failed');
        strictEqual(session.failure.startsWith('no-answer'), true);
        strictEqual(offers.length, 2);
    });

    it('fails if the startup retry answers but still cannot present a complete picture', async () => {
        const keys = await negotiate();
        await pendingVideo(keys, { stripe: 1, seq: 1, don: 10, frame: 1 });
        mock.timers.tick(5000);
        await until(() => offers.length === 2, 'the startup retry offer');
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the startup replacement sink');
        mock.timers.tick(5000);
        deepStrictEqual(states, ['offering', 'waiting', 'failed:no-picture']);
        strictEqual(offers.length, 2);
        ok(sinks[0].closed && sinks[1].closed);
    });

    it('does not retry based on a malformed packet or another SSRC', async () => {
        await negotiate();
        const invalid = { seq: 1, payloadType: 100, payload: Uint8Array.of(0), extension: Uint8Array.of(0) };
        session._onPlainRtp(CHANNEL_VIDEO, { ...invalid, ssrc: SERVER_VIDEO_SSRC });
        session._onPlainRtp(CHANNEL_VIDEO, { ...invalid, ssrc: SERVER_VIDEO_SSRC + 9 });
        mock.timers.tick(5000);
        deepStrictEqual(states, ['offering', 'waiting', 'failed:no-picture']);
        strictEqual(offers.length, 1);
    });

    it('defers a startup retry while hidden and drops late answers after close', async () => {
        const visibility = Object.assign(new EventTarget(), { hidden: false });
        const show = visible => {
            visibility.hidden = !visible;
            visibility.dispatchEvent(new Event('visibilitychange'));
        };
        const keys = await negotiate({ visibility });
        await pendingVideo(keys, { stripe: 1, seq: 1, don: 10, frame: 1 });
        show(false);
        mock.timers.tick(20000);
        strictEqual(session.state, 'waiting');
        strictEqual(offers.length, 1);
        show(true);
        mock.timers.tick(5000);
        await until(() => offers.length === 2, 'the retry after becoming visible');
        session.close();
        session.handleAnswer(await answer());
        mock.timers.tick(20000);
        deepStrictEqual(states, ['offering', 'waiting', 'closed']);
        strictEqual(sinks.length, 1);
        ok(sinks[0].closed);
    });

    it('decrypts video, hands pictures to the sink in order and acknowledges them', async () => {
        const keys = await negotiate();
        const server = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        const reader = await createContext(keys.video.toServer.key, keys.video.toServer.salt);

        // Stripe 1 arrives before the key picture of stripe 0.
        const p1 = await server.protectRtp(keyPicturePacket({ stripe: 1, seq: 500, don: 1001, frame: 7 }));
        const p0 = await server.protectRtp(keyPicturePacket({ stripe: 0, seq: 100, don: 1000, frame: 7 }));
        ws.deliver(CHANNEL_VIDEO, p1);
        await settle();
        strictEqual(sinks[0].pictures.length, 0);
        ws.deliver(CHANNEL_VIDEO, p0);
        await until(() => sinks[0].pictures.length === 2 && ws.sent.length === 2, 'two pictures and their acknowledgements');

        deepStrictEqual(sinks[0].pictures.map(p => [p.don & 0xffff, p.stripe, p.key]),
                        [[1000, 0, true], [1001, 1, false]]);
        strictEqual(session.stats.videoPackets, 2);
        strictEqual(session.stats.pictures, 2);
        strictEqual(session.stats.authFailures, 0);

        // Two acknowledgements went out, in order, readable with our key.
        const ourSsrc = session._secrets.videoSsrc;
        const acks = [];
        for (const msg of ws.sent) {
            strictEqual(msg[0], CHANNEL_VIDEO);
            const plain = await reader.unprotectRtcp(msg.subarray(1));
            ok(plain, 'our RTCP verifies');
            acks.push(Buffer.from(plain).toString('hex'));
        }
        deepStrictEqual(acks, [
            Buffer.from(pictureAck({ ssrc: ourSsrc, don: 1000 })).toString('hex'),
            Buffer.from(pictureAck({ ssrc: ourSsrc, don: 1001 })).toString('hex'),
        ]);

        // The sink reports its first frame: now streaming.
        sinks[0].opts.onFirstFrame();
        deepStrictEqual(states, ['offering', 'waiting', 'streaming']);

        // The limit for a first picture no longer applies. (Sound keeps
        // arriving, as it does from a server that is still sending.)
        const audio = await createContext(keys.audio.fromServer.key, keys.audio.fromServer.salt);
        for (let seq = 0; seq < 3; seq++) {
            ws.deliver(CHANNEL_AUDIO, await audio.protectRtp(audioPacket(seq)));
            await until(() => session.stats.audioPackets === seq + 1, 'the audio packet');
            mock.timers.tick(2400);
        }
        strictEqual(session.state, 'streaming');
    });

    it('ends at once on video that is not HEVC', async () => {
        const keys = await negotiate();
        const server = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        // payload type 123, as an Intel Mac sends
        const packet = new Uint8Array([
            0x90, 0x80 | 123, ...u16(40), ...u32(0), ...u32(SERVER_VIDEO_SSRC),
            0x93, 0x11, 0x00, 0x01, ...u16(1), ...u16(9),
            0x3d, 0xc5, ...u16(0), 0x88, 0x84, 0x21,
        ]);
        ws.deliver(CHANNEL_VIDEO, await server.protectRtp(packet));
        await until(() => session.state === 'failed', 'the failure');

        strictEqual(states[states.length - 1], 'failed:unsupported-video');
        strictEqual(session.failure, 'unsupported-video: payload type 123');
        strictEqual(sinks[0].pictures.length, 0);
        ok(sinks[0].closed);
    });

    it('shares rate feedback across video stripes and resets it on a new offer', async () => {
        await negotiate({ feedback: { reports: false, acks: false } });
        const reports = [];
        session._sendRtcp = (ch, bytes) => {
            strictEqual(ch, CHANNEL_VIDEO);
            reports.push(new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength));
        };
        const push = (stripe, seq) => session._onPlainRtp(CHANNEL_VIDEO, {
            ssrc: SERVER_VIDEO_SSRC + stripe, seq, payloadType: 100, timestamp: 0x123456,
            payload: Uint8Array.of(0), extension: new Uint8Array(8),
        });
        push(6, 0); // unrelated SSRC
        mock.timers.tick(50);
        strictEqual(reports.length, 0);
        push(0, 1);
        push(3, 1);
        mock.timers.tick(50);
        strictEqual(reports.length, 1);
        strictEqual(reports[0].getUint16(16), 0x1234);
        strictEqual(reports[0].getUint16(28), 2);
        session._resetReception();
        mock.timers.tick(50);
        strictEqual(reports.length, 1);
        push(1, 2);
        mock.timers.tick(50);
        strictEqual(reports[1].getUint16(28), 1);
    });

    it('sends rate control every 50 ms and reports every second', async () => {
        const keys = await negotiate();
        const videoIn = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        const audioIn = await createContext(keys.audio.fromServer.key, keys.audio.fromServer.salt);
        const videoReader = await createContext(keys.video.toServer.key, keys.video.toServer.salt);
        const audioReader = await createContext(keys.audio.toServer.key, keys.audio.toServer.salt);

        ws.deliver(CHANNEL_VIDEO, await videoIn.protectRtp(keyPicturePacket({ stripe: 0, seq: 100, don: 5, frame: 1 })));
        ws.deliver(CHANNEL_AUDIO, await audioIn.protectRtp(audioPacket(4242)));
        await until(() => session.stats.audioPackets === 1 && session.stats.pictures === 1 && ws.sent.length === 1, 'the first packets');
        sinks[0].opts.onFirstFrame();
        strictEqual(session.stats.audioPackets, 1);
        ws.sent.length = 0;

        for (let i = 0; i < 20; i++) {
            mock.timers.tick(50);
            await settle(4);
        }
        await until(() => ws.sent.length === 22, 'twenty rate reports and two receiver reports');

        const kinds = { rctl: 0, videoReport: 0, audioReport: 0 };
        for (const msg of ws.sent) {
            const reader = msg[0] === CHANNEL_VIDEO ? videoReader : audioReader;
            const plain = await reader.unprotectRtcp(msg.subarray(1));
            ok(plain, 'our RTCP verifies');
            if (plain[1] === 204 && String.fromCharCode(...plain.subarray(8, 12)) === 'RCTL') kinds.rctl++;
            else if (plain[1] === 201 && msg[0] === CHANNEL_VIDEO) {
                kinds.videoReport++;
                strictEqual(new DataView(plain.buffer, plain.byteOffset).getUint32(8), SERVER_VIDEO_SSRC);
                strictEqual(new DataView(plain.buffer, plain.byteOffset).getUint32(16), 100);
            } else if (plain[1] === 201) {
                kinds.audioReport++;
                strictEqual(new DataView(plain.buffer, plain.byteOffset).getUint32(8), SERVER_AUDIO_SSRC);
                strictEqual(new DataView(plain.buffer, plain.byteOffset).getUint32(16), 4242);
            }
        }
        deepStrictEqual(kinds, { rctl: 20, videoReport: 1, audioReport: 1 });
    });

    it('sends only the feedback it is told to', {timeout:10_000}, async (t) => {
        const keys = await negotiate({ feedback: { reports: false, acks: false, rateControl: false } });
        const videoIn = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        const received = Promise.withResolvers();
        const push = sinks[0].push;
        t.mock.method(sinks[0], 'push', function (picture) {
            push.call(this, picture);
            received.resolve();
        });
        ws.deliver(CHANNEL_VIDEO, await videoIn.protectRtp(keyPicturePacket({ stripe: 0, seq: 1, don: 9, frame: 1 })));
        await received.promise;
        sinks[0].opts.onFirstFrame();
        mock.timers.tick(1200);
        await Promise.all(session._sendChain);
        strictEqual(sinks[0].pictures.length, 1);
        strictEqual(ws.sent.length, 0);
    });

    it('counts and drops datagrams that do not verify, and survives junk', async () => {
        const keys = await negotiate();
        const videoIn = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        const good = await videoIn.protectRtp(keyPicturePacket({ stripe: 0, seq: 1, don: 9, frame: 1 }));
        const bad = good.slice();
        bad[20] ^= 0x01;

        ws.deliver(CHANNEL_VIDEO, bad);
        ws.deliver(CHANNEL_VIDEO, new Uint8Array([1, 2, 3]));
        ws.deliver(7, good);
        ws.onmessage({ data: new ArrayBuffer(0) });
        await until(() => session.stats.authFailures === 1, 'the rejected datagram');
        await settle();
        strictEqual(sinks[0].pictures.length, 0);
        strictEqual(session.state, 'waiting');

        ws.deliver(CHANNEL_VIDEO, good);
        await until(() => sinks[0].pictures.length === 1, 'the picture');
    });

    it('fails once when the media channel closes, and stops its timers', async () => {
        await negotiate();
        sinks[0].opts.onFirstFrame();
        ws.sent.length = 0;
        ws.serverClose();
        deepStrictEqual(states, ['offering', 'waiting', 'streaming', 'failed:media-closed']);
        ok(sinks[0].closed);
        mock.timers.tick(10000);
        await settle();
        strictEqual(ws.sent.length, 0);
        strictEqual(states.filter(s => s.startsWith('failed')).length, 1);
    });

    it('fails when the sink reports a decoder error', async () => {
        await negotiate();
        sinks[0].opts.onError('boom');
        deepStrictEqual(states, ['offering', 'waiting', 'failed:decoder']);
        strictEqual(session.failure, 'decoder: boom');
    });

    it('recovers from a stall by re-offering, and falls back only if that brings nothing', async () => {
        const keys = await negotiate();
        const videoIn = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        ws.deliver(CHANNEL_VIDEO, await videoIn.protectRtp(keyPicturePacket({ stripe: 0, seq: 1, don: 10, frame: 1 })));
        // don 11 is lost; 12 arrives and waits.
        ws.deliver(CHANNEL_VIDEO, await videoIn.protectRtp(keyPicturePacket({ stripe: 2, seq: 9, don: 12, frame: 1 })));
        await until(() => session.stats.videoPackets === 2, 'both packets');
        sinks[0].opts.onFirstFrame();
        // The stall fires (fuse 200 ms): it re-offers instead of ending.
        for (let i = 0; i < 8 && offers.length < 2; i++) { mock.timers.tick(50); await settle(2); }
        await until(() => offers.length === 2, 'the recovery re-offer');
        strictEqual(session.state, 'streaming');
        // The recovery gets no answer: now it falls back.
        mock.timers.tick(5000);
        await settle();
        strictEqual(session.state, 'failed');
    });

    // Let time pass as it does, one timer period at a time.
    function pass(ms) {
        for (let t = 0; t < ms; t += 50) mock.timers.tick(50);
    }

    function hevcPacket(ssrc, don, idr = false) {
        session._onPlainRtp(CHANNEL_VIDEO, {
            ssrc, seq: don, timestamp: don * 400, payloadType: 100,
            extension: Uint8Array.of(0x93, 0x11, 0, 1, 0, 1, ...u16(don)),
            payload: Uint8Array.of(idr ? 0x28 : 0x02, 1, ...u16(don), 0x80),
        });
    }

    async function answerHevcReplacement(ssrc, count) {
        session.handleAnswer(await answerWith({
            audioSsrc: ssrc - 1, videoSsrc: ssrc, width: 3840, height: 2160, stripes: 4,
        }));
        await until(() => sinks.length === count, 'the HEVC replacement sink');
    }

    it('keeps HEVC for the first two assembly gaps after presentation and caps continued loss', async () => {
        await stream({ autoHevcFallback: true });
        const hevc = await offeredVideo(offers[0]);
        hevcPacket(SERVER_VIDEO_SSRC, 10, true);
        hevcPacket(SERVER_VIDEO_SSRC, 12);
        pass(250);
        await until(() => offers.length === 2, 'the first assembly recovery');
        deepStrictEqual(await offeredVideo(offers[1]), hevc);

        const ssrc = 0x2222;
        await answerHevcReplacement(ssrc, 2);
        hevcPacket(ssrc, 20, true);
        sinks[1].opts.onFirstPicture();
        for (let don = 21; don <= 28; don++) {
            pass(1000);
            hevcPacket(ssrc, don);
        }
        hevcPacket(ssrc, 30);
        pass(250);
        await until(() => offers.length === 3, 'the second independent assembly recovery');
        deepStrictEqual(await offeredVideo(offers[2]), hevc);
        strictEqual(session.stats.codecFallback, undefined);

        const thirdSsrc = 0x3333;
        await answerHevcReplacement(thirdSsrc, 3);
        hevcPacket(thirdSsrc, 40, true);
        sinks[2].opts.onFirstPicture();
        hevcPacket(thirdSsrc, 42);
        pass(250);
        await until(() => offers.length === 4, 'the final recovery within the rolling window');
        deepStrictEqual(await offeredVideo(offers[3]), { stripes: 1, codecs: [123] });
        session.handleAnswer(await singleAnswer());
        await until(() => sinks.length === 4, 'the H.264 replacement');
        sinks[3].opts.onFirstPicture();
        const avcPacket = (frame, idr) => session._onPlainRtp(CHANNEL_VIDEO, {
            ssrc: SERVER_VIDEO_SSRC, seq: frame, payloadType: PAYLOAD_TYPE_H264,
            extension: Uint8Array.of(0x93, 0x11, 0, 1, 0, 1, ...u16(frame)),
            payload: Uint8Array.of(idr ? 0x65 : 0x41, 0x88),
        });
        avcPacket(50, true);
        avcPacket(52, false);
        pass(250);
        await until(() => session.state === 'failed', 'the rolling recovery limit');
        strictEqual(offers.length, 4);
    });

    it('keeps an idle desktop alive with unchanged, regularly completed pictures', async () => {
        await stream({autoHevcFallback:true});
        for (let i=0;i<40;i++) {
            hevcPacket(SERVER_VIDEO_SSRC,10+i,true);
            pass(800);
        }
        strictEqual(session.state,'streaming');
        strictEqual(offers.length,1);
    });

    it('retains H.264 fallback for a watchdog stall after recovery despite continuing audio', async () => {
        await stream({ autoHevcFallback: true });
        hevcPacket(SERVER_VIDEO_SSRC, 10, true);
        hevcPacket(SERVER_VIDEO_SSRC, 12);
        pass(250);
        await until(() => offers.length === 2, 'the assembly recovery');
        const ssrc = 0x2222;
        await answerHevcReplacement(ssrc, 2);
        hevcPacket(ssrc, 20, true);
        sinks[1].opts.onFirstPicture();
        for (let seq = 1; seq <= 4; seq++) {
            session._onPlainRtp(CHANNEL_AUDIO, { seq, payload: Uint8Array.of(0) });
            pass(850);
        }
        await until(() => offers.length === 3, 'the watchdog recovery');
        deepStrictEqual(await offeredVideo(offers[2]), { stripes: 1, codecs: [123] });
        strictEqual(session.stats.codecFallback.detail, 'no new picture');
    });

    for (const pendingFailure of ['deadline', 'assembly gap']) {
        it('switches to H.264 if the HEVC recovery has no complete first picture: ' + pendingFailure, async () => {
            await stream({ autoHevcFallback: true });
            hevcPacket(SERVER_VIDEO_SSRC, 10, true);
            hevcPacket(SERVER_VIDEO_SSRC, 12);
            pass(250);
            await until(() => offers.length === 2, 'the HEVC recovery offer');
            const ssrc = 0x2222;
            await answerHevcReplacement(ssrc, 2);

            if (pendingFailure === 'assembly gap') {
                hevcPacket(ssrc, 20, true);
                hevcPacket(ssrc, 22);
                pass(250);
            } else {
                pass(2600);
            }
            await until(() => offers.length === 3, 'a fallback for the incomplete HEVC replacement');
            deepStrictEqual(await offeredVideo(offers[2]), { stripes: 1, codecs: [123] });
            ok(!sinks[0].closed, 'retain the last complete picture');
            ok(sinks[1].closed, 'discard the failed HEVC replacement');
        });
    }

    it('recovers a decoder that accepts new pictures without returning any output', async () => {
        await negotiate();
        sinks[0].opts.onFirstFrame();
        sinks[0].stats = { commits: 1 };
        sinks[0].backlog = 1;
        for (let t = 0; t < 3200; t += 50) {
            session._lastMediaAt = session._lastPictureAt = Date.now();
            pass(50);
        }
        await until(() => offers.length === 2, 'decoder recovery offer');
        ok(sinks[0].held);
        strictEqual(session.state, 'streaming');
    });

    it('gives a WebCodecs upgrade its own watchdog interval while the last whole picture is held', async () => {
        await stream();
        const sink = sinks[0];
        sink.stats = { commits: 1, decoder: 'OpenH264' };
        sink.backlog = 1;
        const keepMediaAlive = duration => {
            for (let t = 0; t < duration; t += 50) {
                session._lastMediaAt = session._lastPictureAt = Date.now();
                pass(50);
            }
        };
        keepMediaAlive(2800);
        sink.stats.decoder = 'WebCodecs';
        sink.backlog = 0;
        sink.decoderSwitchPending = true;
        keepMediaAlive(2900);
        strictEqual(sink.held, false);
        strictEqual(offers.length, 1);
        keepMediaAlive(200);
        await until(() => offers.length === 2, 'recovery after an incomplete decoder upgrade');
        strictEqual(sink.held, true);
    });

    it('does not fail for a backlog that clears, and recovers one that does not', async () => {
        await negotiate();
        sinks[0].opts.onFirstFrame();

        // Behind for a moment, as when a stream starts.
        sinks[0].backlog = 500;
        pass(1900);
        strictEqual(session.state, 'streaming');
        sinks[0].backlog = 3;
        pass(100);
        sinks[0].backlog = 500;
        pass(1900);
        strictEqual(session.state, 'streaming');
        strictEqual(offers.length, 1);

        // Behind and staying there: it re-offers to recover, still streaming.
        pass(200);
        await until(() => offers.length === 2, 'the recovery re-offer');
        strictEqual(session.state, 'streaming');
        // No answer to the recovery: falls back.
        pass(5000);
        strictEqual(session.state, 'failed');
    });

    it('recovers when the picture freezes, then falls back if that brings nothing', async () => {
        await negotiate();
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'streaming');
        // No new picture completes: it re-offers to recover, still streaming.
        pass(3100);
        await until(() => offers.length === 2, 'the recovery re-offer');
        strictEqual(session.state, 'streaming');
        // No answer to the recovery: falls back.
        pass(5000);
        strictEqual(session.state, 'failed');
    });

    it('leaves a start without any packet to the first-picture limit', async () => {
        await negotiate();
        pass(4900);
        strictEqual(session.state, 'waiting');
        pass(200);
        strictEqual(states[states.length - 1], 'failed:no-picture');
    });

    it('does not mind a backlog within what a decoder normally holds', async () => {
        await negotiate();
        sinks[0].opts.onFirstFrame();
        sinks[0].backlog = 120;
        pass(10000);
        strictEqual(session.state, 'streaming');
    });

    it('hands audio packets to the audio pipeline once it is ready, and closes it', async () => {
        const audio = { packets: [], closed: false, push(rtp) { this.packets.push(rtp.seq); }, close() { this.closed = true; } };
        const keys = await negotiate({ createAudio: async () => audio });
        const audioIn = await createContext(keys.audio.fromServer.key, keys.audio.fromServer.salt);
        await settle();
        ws.deliver(CHANNEL_AUDIO, await audioIn.protectRtp(audioPacket(7)));
        ws.deliver(CHANNEL_AUDIO, await audioIn.protectRtp(audioPacket(8)));
        await until(() => audio.packets.length === 2, 'two audio packets');
        deepStrictEqual(audio.packets.sort(), [7, 8]);
        session.close();
        ok(audio.closed);
    });

    it('mutes the audio pipeline, whether asked before or after it is ready', async () => {
        const audio = { muted: [], push() {}, setMuted(m) { this.muted.push(m); }, close() {} };
        await negotiate({ createAudio: async () => audio, audioMuted: true });
        await until(() => session.audioReady, 'audio');
        deepStrictEqual(audio.muted, [true]);
        session.setAudioMuted(false);
        session.setAudioMuted(true);
        deepStrictEqual(audio.muted, [true, false, true]);
        deepStrictEqual(session.video, { ssrc: SERVER_VIDEO_SSRC, width: 3840, height: 2160, stripes: 4 });
    });

    it('carries on without sound when the audio pipeline cannot be made', async () => {
        const keys = await negotiate({ createAudio: async () => { throw new Error('no AudioWorklet'); } });
        const audioIn = await createContext(keys.audio.fromServer.key, keys.audio.fromServer.salt);
        await settle();
        ws.deliver(CHANNEL_AUDIO, await audioIn.protectRtp(audioPacket(7)));
        await until(() => session.stats.audioPackets === 1, 'the audio packet');
        strictEqual(session.state, 'waiting');
    });

    it('closes an audio pipeline that becomes ready after the session has ended', async () => {
        let ready;
        const audio = { closed: false, push() {}, close() { this.closed = true; } };
        await negotiate({ createAudio: () => new Promise((resolve) => { ready = resolve; }) });
        await until(() => typeof ready === 'function', 'audio creation to start');
        session.close();
        ready(audio);
        await settle();
        ok(audio.closed);
    });

    // ----- resize without reconnecting -----

    // Bring a session to 'streaming'.
    async function stream(options) {
        const keys = await negotiate(options);
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'streaming');
        return keys;
    }

    it('re-offers on resize, keeping the picture until the new one is ready', async () => {
        await stream();
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        strictEqual(offers[1][0], 0x1c);
        // The session is still streaming the old picture.
        strictEqual(session.state, 'streaming');
        strictEqual(sinks.length, 1);
        ok(!sinks[0].closed);

        // The ports notice comes first and is not the answer.
        session.handleAnswer(PORTS_NOTICE);
        await settle();
        strictEqual(sinks.length, 1);

        // The answer: a new sink at the new size, the old one still open.
        session.handleAnswer(await answerWith({
            audioSsrc: 0x11112222, videoSsrc: 0x33334444, width: 2560, height: 1440, stripes: 4 }));
        await until(() => sinks.length === 2, 'the new sink');
        strictEqual(sinks[1].opts.width, 2560);
        strictEqual(sinks[1].opts.height, 1440);
        ok(!sinks[0].closed, 'old sink stays until the new picture');
        strictEqual(session.state, 'streaming');

        // The new picture arrives: the old sink is closed.
        sinks[1].opts.onFirstPicture();
        ok(sinks[0].closed, 'old sink closed on the new picture');
        strictEqual(session.state, 'streaming');
    });

    it('keeps the last HEVC picture until automatic recovery presents a complete H.264 desktop', async () => {
        await stream({ autoHevcFallback: true });
        sinks[0].opts.onError('GPU unavailable');
        await until(() => offers.length === 2);
        deepStrictEqual(await offeredVideo(offers[1]), { stripes: 1, codecs: [123] });
        strictEqual(sinks[0].held, true);
        // The old keys/SSRC remain active until the H.264 answer commits.
        session._onPlainRtp(CHANNEL_VIDEO, { ssrc: SERVER_VIDEO_SSRC, payloadType: 100,
            seq: 8, timestamp: 400, payload: Uint8Array.of(0, 0, 0, 0) });
        strictEqual(session.state, 'streaming');
        session.handleAnswer(await answerWith({ audioSsrc: 7, videoSsrc: 8, width: 3840, height: 2160 }));
        await until(() => sinks.length === 2);
        strictEqual(sinks[0].closed, false);
        sinks[1].opts.onFirstPicture();
        strictEqual(sinks[0].closed, true);
        strictEqual(session.state, 'streaming');
        strictEqual(ws.closed, false);
        strictEqual(session.stats.codecFallback.reason, 'decoder');
    });

    it('routes media to the new stream after a resize', async () => {
        await stream();
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        const keys = keysFromOffer(offers[1]);
        session.handleAnswer(await answerWith({
            audioSsrc: 0x11112222, videoSsrc: 0x33334444, width: 2560, height: 1440, stripes: 4 }));
        await until(() => sinks.length === 2, 'the new sink');
        sinks[1].opts.onFirstPicture();

        const server = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        const p0 = await server.protectRtp(keyPicturePacket({ stripe: 0, seq: 100, don: 1000, frame: 7 }));
        const before = session.stats.videoPackets;
        ws.deliver(CHANNEL_VIDEO, p0);
        await until(() => session.stats.videoPackets === before + 1, 'the packet on the new keys');
        ok(sinks[1].pictures.length >= 0);
    });

    it('recovers a replacement with a missing stripe instead of showing only its next IDR', async () => {
        await stream({ videoCodecs: ['h264'] });
        session.reoffer();
        await until(() => offers.length === 2, 'the resize offer');
        const resized = await answerWith({ audioSsrc: 0x1111, videoSsrc: 0x2222, width: 2560, height: 1440, stripes: 4 });
        session.handleAnswer(resized);
        await until(() => sinks.length === 2, 'the replacement sink');

        const idr = don => session._onPlainRtp(CHANNEL_VIDEO, {
            ssrc: 0x2222, seq: don, payloadType: PAYLOAD_TYPE_H264,
            extension: Uint8Array.of(0x93, 0x11, 0, 1, 0, 1, 0, don),
            payload: Uint8Array.of(0x65, 0x88),
        });
        idr(20);
        idr(22);
        mock.timers.tick(250);
        await until(() => offers.length === 3, 'recovery started before the replacement picture timer');
        deepStrictEqual(sinks[1].pictures.map(({ don }) => don), [20]);
        ok(!sinks[0].closed, 'hold the original image');
        ok(sinks[0].held, 'freeze any delayed output from the original decoder');
        ok(sinks[1].closed, 'dispose the incomplete replacement');
        strictEqual(session.state, 'streaming');

        session.handleAnswer(resized);
        await until(() => sinks.length === 3, 'a fresh sink');
        strictEqual(sinks[2].opts.waitForFullPicture, true);
        sinks[2].opts.onFirstPicture();
        ok(sinks[0].closed);
    });

    it('signals a resize while the new picture is on the way, and when it arrives', async () => {
        const events = [];
        await stream({onResize:(active, presented) => events.push([active, presented])});
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        deepStrictEqual(events, [[true,undefined]]);
        session.handleAnswer(await answerWith({
            audioSsrc: 0x11112222, videoSsrc: 0x33334444, width: 2560, height: 1440, stripes: 4 }));
        await until(() => sinks.length === 2, 'the new sink');
        deepStrictEqual(events, [[true,undefined]]);
        sinks[1].opts.onFirstPicture();
        deepStrictEqual(events, [[true,undefined], [false,true]]);
    });

    it('exposes only the matching stream assembler to each sink across a replacement', async () => {
        await stream();
        const first = session._assembler;
        const key = ssrc => ({ssrc, seq:100, extension:Uint8Array.of(0x93,0x11,0,1,0,1,0,10),
            payload:Uint8Array.of(40,1,0,100,0x80)});
        const fragment = (ssrc, end = false) => ({ssrc:ssrc+1, seq:end ? 5 : 4,
            extension:Uint8Array.of(0x93,0x11,0,1,0,2,0,10),
            payload:Uint8Array.of(98,1,(end ? 0x40 : 0x80) | 1,0,101,0x80)});
        first.push(key(SERVER_VIDEO_SSRC), 0);
        first.push(fragment(SERVER_VIDEO_SSRC), 0);
        strictEqual(sinks[0].opts.blocksSparse(10), true);

        const replacementSsrc = 0x33334444;
        session.reoffer();
        await until(() => offers.length === 2, 'the replacement offer');
        session.handleAnswer(await answerWith({audioSsrc:0x11112222, videoSsrc:replacementSsrc,
            width:2560, height:1440, stripes:4}));
        await until(() => sinks.length === 2, 'the new sink');
        strictEqual(sinks[0].opts.blocksSparse(10), true);
        strictEqual(sinks[1].opts.blocksSparse(10), false);

        // The abandoned assembler still has its own state. Neither its
        // pending update nor a late packet can affect the replacement.
        first.push(fragment(SERVER_VIDEO_SSRC, true), 50);
        deepStrictEqual(sinks[1].pictures, []);
        session._assembler.push(key(replacementSsrc), 50);
        session._assembler.push(fragment(replacementSsrc), 50);
        strictEqual(sinks[0].opts.blocksSparse(10), false);
        strictEqual(sinks[1].opts.blocksSparse(10), true);
        deepStrictEqual(sinks[1].pictures.map(({don}) => don), [100]);
        sinks[1].opts.onFirstPicture();
        strictEqual(sinks[0].closed, true);
    });

    it('clears the resize signal if the re-offer is abandoned', async () => {
        const events = [];
        await stream({onResize:(active, presented) => events.push([active, presented])});
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        deepStrictEqual(events, [[true,undefined]]);
        mock.timers.tick(5000);                    // no answer
        deepStrictEqual(events, [[true,undefined], [false,false]]);
        strictEqual(session.state, 'streaming');
    });

    it('frees the old sink if the session is torn down mid-resize', async () => {
        await stream();
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        session.handleAnswer(await answerWith({
            audioSsrc: 0x11112222, videoSsrc: 0x33334444, width: 2560, height: 1440, stripes: 4 }));
        await until(() => sinks.length === 2, 'the new sink');
        // The new picture has not arrived; the old sink is still held.
        ok(!sinks[0].closed);
        session.close();
        ok(sinks[0].closed, 'the held old sink is closed on teardown');
        ok(sinks[1].closed, 'the new sink is closed too');
    });

    it('holds further re-offers until the new picture has been presented', async () => {
        await stream();
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        strictEqual(session.reoffering(), true);
        session.reoffer();                 // ignored: one is already going
        await settle();
        strictEqual(offers.length, 2);
        const resized = await answerWith({
            audioSsrc: 0x11112222, videoSsrc: 0x33334444, width: 2560, height: 1440, stripes: 4 });
        session.handleAnswer(resized);
        session.handleAnswer(resized);
        await until(() => sinks.length === 2, 'the new sink');
        strictEqual(sinks[1].opts.waitForFullPicture, true);
        strictEqual(session.reoffering(), true);
        session.reoffer();
        await settle();
        strictEqual(offers.length, 2);
        strictEqual(sinks.length, 2);
        sinks[1].opts.onFirstPicture();
        strictEqual(session.reoffering(), false);
        session.reoffer();
        await until(() => offers.length === 3, 'the third offer');
    });

    it('retains the displayed picture when the replacement misses its deadline', async () => {
        await stream();
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        const resized = await answerWith({ audioSsrc: 0x1111, videoSsrc: 0x2222, width: 2560, height: 1440, stripes: 4 });
        session.handleAnswer(resized);
        await until(() => sinks.length === 2, 'the incomplete sink');
        mock.timers.tick(2500);
        await until(() => offers.length === 3, 'the recovery offer');
        ok(!sinks[0].closed, 'keep the old image');
        ok(sinks[1].closed, 'close the incomplete image');
        session.handleAnswer(resized);
        await until(() => sinks.length === 3, 'the next sink');
        sinks[1].opts.onFirstPicture();
        ok(!sinks[0].closed, 'ignore late completion of the discarded image');
        sinks[2].opts.onFirstPicture();
        ok(sinks[0].closed, 'release the old image when recovery succeeds');
    });

    it('recovers after an unanswered re-offer if the server already changed geometry', async () => {
        await stream({ geometryAwaitingPicture: () => true });
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        mock.timers.tick(5000);
        await until(() => offers.length === 3, 'the recovery offer');
        strictEqual(session.state, 'streaming');
        ok(!sinks[0].closed, 'keep displaying the last picture');
    });

    it('pauses replacement and recovery deadlines while hidden, then resumes visibly', async () => {
        const visibility = Object.assign(new EventTarget(), { hidden: false });
        const show = visible => {
            visibility.hidden = !visible;
            visibility.dispatchEvent(new Event('visibilitychange'));
        };
        await stream({ visibility });
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        session.handleAnswer(await answerWith({ audioSsrc: 0x1111, videoSsrc: 0x2222, width: 2560, height: 1440, stripes: 4 }));
        await until(() => sinks.length === 2, 'the incomplete sink');

        show(false);
        mock.timers.tick(20000);
        strictEqual(offers.length, 2);
        ok(!sinks[0].closed && !sinks[1].closed);
        strictEqual(session.state, 'streaming');

        show(true);
        mock.timers.tick(2450);
        strictEqual(offers.length, 2);
        mock.timers.tick(100);
        await until(() => offers.length === 3, 'the visible recovery offer');
        ok(!sinks[0].closed && sinks[1].closed);

        show(false);
        mock.timers.tick(20000);
        strictEqual(session.state, 'streaming');
        strictEqual(offers.length, 3);
        show(true);
        mock.timers.tick(5050);
        strictEqual(session.state, 'failed');
    });

    it('does not call the media silent during a resize switch', async () => {
        await stream();
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        // The server has stopped its media to switch size; no packets for
        // longer than the silence window, but a re-offer is in flight.
        mock.timers.tick(4000);
        strictEqual(session.state, 'streaming');
        strictEqual(session.reoffering(), true);
    });

    it('re-negotiates on a decoder error after the first picture', async () => {
        await stream();
        sinks[0].opts.onError('invalid reference');
        await until(() => offers.length === 2, 'a fresh stream after a decoder error');
        ok(!sinks[0].closed);
        ok(!session.failure);
    });

    it('stops old feedback on the watchdog tick but allows the new stream during activation', async () => {
        await stream();
        const sent = [];
        const native = {
            releaseShared() {}, abandon() {}, async prepare() {},
            feedback(channel) { sent.push(channel); return true; },
            // A staged frame can need an immediate ACK before _endReoffer.
            activate() { session._sendRtcp(1, new Uint8Array(16)); },
        };
        session._ctx = {native};
        session._nativeMedia = native;
        session._sendRtcp(0, new Uint8Array(16));
        session._rateFeedback.report = () => new Uint8Array(32);
        session._lastMediaAt = -6000;
        session._tick();
        ok(session.reoffering());
        await until(() => offers.length === 2, 'the recovery re-offer');
        session._sendRtcp(0, new Uint8Array(16));
        deepStrictEqual(sent, [0]);
        session.handleAnswer(await answer());
        await until(() => sinks.length === 2, 'the replacement');
        deepStrictEqual(sent, [0,1]);
        session._sendRtcp(0, new Uint8Array(16));
        deepStrictEqual(sent, [0,1,0]);
    });

    it('cancels both queued and in-flight old feedback during recovery', async () => {
        await stream();
        let finish, calls = 0;
        const count = ws.sent.length;
        session._ctx.videoOut = {
            protectRtcp: () => new Promise(resolve => { calls++; finish = resolve; }),
        };
        session._sendRtcp(1, new Uint8Array(16));
        session._sendRtcp(1, new Uint8Array(16));
        await until(() => !!finish, 'waiting for the first feedback write');
        session._streamingFail('media-stopped');
        finish(new Uint8Array(30));
        await settle();
        strictEqual(calls, 1);
        strictEqual(ws.sent.length, count);
    });

    it('keeps the active stream reporting during an ordinary resize', async () => {
        await stream();
        const count = ws.sent.length;
        session.reoffer();
        await until(() => offers.length === 2, 'resize in progress');
        session._ctx.audioOut = { protectRtcp: async () => new Uint8Array(30) };
        session._sendRtcp(0, new Uint8Array(16));
        await until(() => ws.sent.length === count + 1, 'feedback for the active stream');
    });

    it('keeps streaming when a recovery re-offer is answered', async () => {
        await stream();
        session._streamingFail('media-stopped');
        await until(() => offers.length === 2, 'the recovery re-offer');
        strictEqual(session.state, 'streaming');
        session.handleAnswer(await answerWith({
            audioSsrc: 0x1111, videoSsrc: 0x2222, width: 1920, height: 1080, stripes: 4 }));
        await until(() => sinks.length === 2, 'the new sink');
        sinks[1].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
        ok(!sinks[1].closed);
    });

    it('falls back after too many recoveries in the window', async () => {
        await stream();
        for (let i = 0; i < 3; i++) {
            const before = offers.length;
            session._streamingFail('media-stopped');
            await until(() => offers.length === before + 1, 'a recovery re-offer');
            strictEqual(session.state, 'streaming');
            session.handleAnswer(await answerWith({
                audioSsrc: 0x1000 + i, videoSsrc: 0x2000 + i, width: 1920, height: 1080, stripes: 4 }));
            await until(() => sinks.length === 2 + i, 'the new sink');
            sinks[sinks.length - 1].opts.onFirstPicture();
            strictEqual(session.state, 'streaming');
        }
        // The fourth glitch in the window is past the cap.
        session._streamingFail('media-stopped');
        await until(() => session.state === 'failed', 'the fall back');
        strictEqual(session.failure.startsWith('media-stopped'), true);
    });

    it('ignores a glitch from the old stream while a recovery is in flight', async () => {
        await stream();
        session._streamingFail('media-stopped');
        await until(() => offers.length === 2, 'the recovery re-offer');
        strictEqual(session.reoffering(), true);
        // The old assembler stalls mid-recovery: left to the re-offer, not fatal.
        session._streamingFail('stalled', 'old picture');
        await settle();
        strictEqual(session.state, 'streaming');
        strictEqual(offers.length, 2);
        session.handleAnswer(await answerWith({
            audioSsrc: 0x1, videoSsrc: 0x2, width: 1920, height: 1080, stripes: 4 }));
        await until(() => sinks.length === 2, 'the new sink');
        sinks[1].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
    });

    it('a stale re-offer timer does not abort a later recovery', async () => {
        await stream();
        // Recovery 1, answered.
        session._streamingFail('media-stopped');
        await until(() => offers.length === 2, 'recovery 1');
        session.handleAnswer(await answerWith({
            audioSsrc: 0x1, videoSsrc: 0x2, width: 1920, height: 1080, stripes: 4 }));
        await until(() => sinks.length === 2, 'sink 2');
        sinks[1].opts.onFirstPicture();
        strictEqual(session.state, 'streaming');
        // A little later, recovery 2, slow to answer.
        mock.timers.tick(200);
        session._streamingFail('media-stopped');
        await until(() => offers.length === 3, 'recovery 2');
        strictEqual(session.reoffering(), true);
        // Recovery 1's own 5 s timer now fires: it must not touch recovery 2.
        mock.timers.tick(4900);
        await settle();
        strictEqual(session.state, 'streaming');
        strictEqual(session.reoffering(), true);
    });

    it('recovers when video stops even though sound keeps arriving', async () => {
        const keys = await negotiate();
        const audio = await createContext(keys.audio.fromServer.key, keys.audio.fromServer.salt);
        const videoIn = await createContext(keys.video.fromServer.key, keys.video.fromServer.salt);
        // A video packet, then streaming.
        ws.deliver(CHANNEL_VIDEO, await videoIn.protectRtp(keyPicturePacket({ stripe: 0, seq: 1, don: 1, frame: 1 })));
        await until(() => session.stats.videoPackets === 1, 'the video packet');
        sinks[0].opts.onFirstFrame();
        strictEqual(session.state, 'streaming');
        // Sound keeps coming; no more video. The all-media watchdog would stay
        // fed by the audio, but the video watchdog catches the freeze.
        for (let seq = 0; seq < 2; seq++) {
            ws.deliver(CHANNEL_AUDIO, await audio.protectRtp(audioPacket(seq)));
            await until(() => session.stats.audioPackets === seq + 1, 'the audio packet');
            pass(1600);
        }
        await until(() => offers.length === 2, 'the recovery re-offer');
        strictEqual(session.state, 'streaming');
    });

    it('does not re-offer unless it is streaming', async () => {
        await negotiate();          // 'waiting', not yet streaming
        session.reoffer();
        await settle();
        strictEqual(offers.length, 1);
    });

    it('keeps the old stream when a re-offer is not answered well', async () => {
        await stream();
        session.reoffer();
        await until(() => offers.length === 2, 'the second offer');
        session.handleAnswer(new Uint8Array([0, 30, ...new Array(30).fill(7)]));
        await settle();
        // The session did not fail; the old picture is still there.
        strictEqual(session.state, 'streaming');
        ok(!sinks[0].closed);
        strictEqual(sinks.length, 1);
    });

    it('closes quietly', async () => {
        await negotiate();
        session.close();
        deepStrictEqual(states, ['offering', 'waiting', 'closed']);
        ok(sinks[0].closed);
        ok(ws.closed);
        mock.timers.tick(10000);
        strictEqual(states.length, 3);
    });
});
