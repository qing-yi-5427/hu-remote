import { test } from 'node:test';
import { deepStrictEqual, strictEqual, throws } from 'node:assert';

import { NativeHevc } from '../hp/native-hevc.js';

function setup(t, webview) {
    const sockets = [];
    class WebSocket {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = WebSocket.CONNECTING;
        bufferedAmount = 0;
        sent = [];
        constructor(url) { this.url = String(url); sockets.push(this); }
        send(message) { this.sent.push(message); }
        close() { this.readyState = 3; }
        open() { this.readyState = WebSocket.OPEN; this.onopen?.(); }
        receive(data) { this.onmessage({ data }); }
    }
    class VideoFrame {
        constructor(data, init) { this.data = data.slice(); Object.assign(this, init); }
        close() { this.closed = true; }
    }
    const env = { WebSocket, VideoFrame, chrome: webview ? { webview } : undefined,
        window: { ipc: {} }, location: new URL('http://127.0.0.1:14001/viewer/start.html') };
    for (const [name, value] of Object.entries(env)) {
        const previous = Object.getOwnPropertyDescriptor(globalThis, name);
        Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
        t.after(() => previous ? Object.defineProperty(globalThis, name, previous) : delete globalThis[name]);
    }
    return sockets;
}

function reply(don, size = 16 + 3 * 5 * 2) {
    const bytes = new ArrayBuffer(size);
    const view = new DataView(bytes);
    view.setFloat64(0, don);
    if (size >= 16) {
        view.setUint16(8, 5); // I444 permits odd vertical/horizontal sample counts.
        view.setUint16(10, 2);
        new Uint8Array(bytes, 12, 4).set([12, 13, 1, 1]);
        new Uint8Array(bytes, 16).fill(193);
    }
    return bytes;
}

test('negotiation can prepare the real decoder before the first AU arrives', async t => {
    const sockets = setup(t);
    const pending = NativeHevc.prepare();
    strictEqual(sockets.length, 1);
    const socket = sockets[0];
    socket.readyState = WebSocket.OPEN;
    socket.onmessage({data:'ready'});
    const prepared = await pending;
    strictEqual(prepared, socket);
    const decoder = new NativeHevc(() => {}, () => {}, () => {}, undefined, prepared);
    try {
        decoder.submit({don: 4, data: Uint8Array.of(0, 0, 1, 0x26, 1)});
        strictEqual(sockets.length, 1);
        strictEqual(socket.sent.length, 1);
        strictEqual(decoder.decodeQueueSize, 1);
    } finally {
        decoder.close();
    }
});

function sharedView() {
    const released = [];
    return { released,
        addEventListener(event, callback) { this.receive = callback; strictEqual(event, 'sharedbufferreceived'); },
        releaseBuffer(buffer) { released.push(buffer); },
        map(generation, buffer, slots = 2, slotBytes = 30) {
            this.receive({ additionalData: { kind: 'hevc-ring', generation, slots, slotBytes }, getBuffer: () => buffer });
        },
    };
}

function descriptor(don, slot, lease) {
    const result = reply(don, 24);
    const view = new DataView(result);
    view.setUint32(16, slot);
    view.setUint32(20, lease);
    return result;
}

test('native HEVC probing requires packaged IPv4 loopback and explicit ready', async t => {
    const sockets = setup(t);
    globalThis.location = new URL('http://192.0.2.2/viewer/start.html');
    strictEqual(await NativeHevc.isSupported(), false);
    strictEqual(sockets.length, 0);
    globalThis.location = new URL('http://127.0.0.1:14001/viewer/start.html');
    const fail = NativeHevc.isSupported();
    sockets[0].receive('unavailable');
    strictEqual(await fail, false);
    const success = NativeHevc.isSupported();
    strictEqual(sockets[1].url, 'ws://127.0.0.1:14001/viewer/hevc?probe');
    sockets[1].receive('ready');
    strictEqual(await success, true);
    strictEqual(sockets[1].readyState, 3);
});

test('native HEVC tracks buffered DONs and emits exact planar I444 with original CICP tags', async t => {
    const sockets = setup(t);
    const frames = [], skips = [], errors = [];
    const decoder = new NativeHevc(frame => frames.push(frame), don => skips.push(don), error => errors.push(error));
    t.after(() => decoder.close());
    const data = Uint8Array.of(0, 0, 1, 0x26, 1, 224);
    decoder.submit({ don: 13, data });
    decoder.submit({ don: 14, data });
    const socket = sockets[0];
    strictEqual(socket.sent.length, 0);
    socket.open();
    strictEqual(socket.sent.length, 0);
    socket.receive('ready');
    deepStrictEqual([new DataView(socket.sent[0].buffer).getFloat64(0), ...socket.sent[0].subarray(8)], [13, ...data]);
    socket.receive(reply(13, 9));
    strictEqual(decoder.processingQueueSize, 1);
    strictEqual(decoder.decodeQueueSize, 2);
    socket.receive(reply(14));
    const drain = decoder.drain();
    strictEqual(socket.sent.at(-1), 'drain');
    socket.receive(reply(13));
    socket.receive('drained');
    await drain;
    deepStrictEqual([decoder.decodeQueueSize, decoder.processingQueueSize, decoder.state], [0, 0, 'drained']);
    deepStrictEqual(frames.map(frame => [frame.timestamp, frame.format, frame.data.length]), [[14, 'I444', 30], [13, 'I444', 30]]);
    deepStrictEqual(frames[0].colorSpace, { primaries: 'smpte432', transfer: 'iec61966-2-1', matrix: 'bt709', fullRange: true });
    strictEqual(frames[0].data[29], 193);
    deepStrictEqual(skips, []);
    deepStrictEqual(errors, []);
});

test('native HEVC bounds pending work and closes on malformed data', t => {
    const sockets = setup(t);
    const errors = [], skips = [], frames = [];
    const decoder = new NativeHevc(frame => frames.push(frame), don => skips.push(don), reason => errors.push(reason));
    t.after(() => decoder.close());
    sockets[0].open();
    sockets[0].receive('ready');
    const data = Uint8Array.of(0, 0, 1, 0x26);
    for (let don = 0; don < 64; don++) decoder.submit({ don, data });
    throws(() => decoder.submit({ don: 64, data }), /waiting to decode/);
    sockets[0].receive(reply(0, 8));
    deepStrictEqual(skips, [0]);
    sockets[0].receive(reply(1, 16));
    strictEqual(decoder.state, 'closed');
    strictEqual(decoder.decodeQueueSize, 0);
    strictEqual(sockets[0].readyState, 3);
    deepStrictEqual(frames, []);
    strictEqual(errors.length, 1);
});

test('selects a shared slot by generation, copies before ACK and releases only its own mapping', t => {
    const webview = sharedView();
    const sockets = setup(t, webview);
    const data = Uint8Array.of(0, 0, 0, 1, 0x26);
    const frames = [], errors = [];
    const create = () => new NativeHevc(frame => frames.push(frame), () => {}, reason => errors.push(reason));
    const first = create(), second = create();
    t.after(() => { first.close(); second.close(); });
    const [a, b] = sockets;
    const generationA = '1'.repeat(32), generationB = '2'.repeat(32);
    const ringA = new ArrayBuffer(60), ringB = new ArrayBuffer(60);
    strictEqual(a.url, 'ws://127.0.0.1:14001/viewer/hevc?shared=1');
    for (const socket of sockets) { socket.open(); socket.receive('ready'); }

    // Both channels can use binary fallback until their mapping is agreed.
    first.submit({ don: 1, data });
    a.receive(reply(1));
    webview.map(generationB, ringB);
    a.receive('shared:' + generationA);
    strictEqual(a.sent.length, 1);
    b.receive('shared:' + generationB);
    strictEqual(b.sent[0], 'shared-ready:' + generationB);
    webview.map(generationA, ringA);
    strictEqual(a.sent[1], 'shared-ready:' + generationA);

    second.submit({ don: 1, data });
    const pixels = new Uint8Array(ringB, 30);
    pixels.fill(207);
    const send = b.send.bind(b);
    b.send = message => {
        // Reuse the slot immediately on ACK. The emitted frame must retain
        // its synchronous constructor copy irrespective of compositor timing.
        if (message.byteLength === 8) pixels.fill(18);
        send(message);
    };
    b.receive(descriptor(1, 1, 9));
    const ack = b.sent.at(-1);
    deepStrictEqual([...ack], [0, 0, 0, 1, 0, 0, 0, 9]);
    strictEqual(frames.at(-1).data[0], 207);
    strictEqual(pixels[0], 18);
    deepStrictEqual(second.transportStats, {sharedFrames:1, socketFrames:0, sharedSlots:2, sharedSlotBytes:30,
        maxSentUnparsed:1});
    strictEqual(first.transportStats.socketFrames, 1);
    deepStrictEqual(errors, []);
    first.close();
    deepStrictEqual(webview.released, [ringA]);
    second.close();
    deepStrictEqual(webview.released, [ringA, ringB]);
});

test('declines invalid shared shapes and terminates instead of acknowledging a stale lease', t => {
    const webview = sharedView();
    const [frames, errors] = [[], []];
    const sockets = setup(t, webview);
    const decoder = new NativeHevc(frame => frames.push(frame), () => {}, reason => errors.push(reason));
    t.after(() => decoder.close());
    const socket = sockets[0], generation = '3'.repeat(32);
    socket.open();
    socket.receive('ready');
    socket.receive('shared:' + generation);
    const invalid = new ArrayBuffer(61);
    webview.map(generation, invalid);
    deepStrictEqual(webview.released, [invalid]);
    deepStrictEqual(socket.sent, []);
    const valid = new ArrayBuffer(60);
    webview.map(generation, valid);
    const data = Uint8Array.of(0, 0, 0, 1, 0x26);
    decoder.submit({ don: 1, data });
    socket.receive(descriptor(1, 0, 2));
    decoder.submit({ don: 2, data });
    const sent = socket.sent.length;
    socket.receive(descriptor(2, 0, 1));
    strictEqual(socket.sent.length, sent);
    strictEqual(decoder.state, 'closed');
    strictEqual(frames.length, 1);
    deepStrictEqual(errors, ['Stale HEVC shared buffer lease']);
    deepStrictEqual(webview.released, [invalid, valid]);
});

test('offers one synchronous plane factory for shared descriptors and owned socket buffers', t => {
    const webview = sharedView();
    const [frames, errors, uploads] = [[], [], []];
    setup(t, webview);
    const decoder = new NativeHevc(frame => frames.push(frame), () => {}, reason => errors.push(reason),
        ({ timestamp, width, height, colorSpace, planes }) => {
            uploads.push({timestamp, width, height, colorSpace, data: planes.map(view => view[0])});
            if (timestamp === 3) return null;
            return {timestamp, format: 'staged-I444', close() {}};
        });
    t.after(() => decoder.close());
    const ws = decoder.socket;
    ws.open();
    ws.receive('ready');
    const data = Uint8Array.of(0, 0, 0, 1, 0x26);
    decoder.submit({ don: 1, data });
    ws.receive(reply(1));
    const generation = 'f'.repeat(32), ring = new ArrayBuffer(60);
    ws.receive('shared:' + generation);
    webview.map(generation, ring);
    const payload = new Uint8Array(ring);
    payload.fill(20, 0, 10);
    payload.fill(30, 10, 20);
    payload.fill(40, 20, 30);
    decoder.submit({ don: 2, data });
    ws.receive(descriptor(2, 0, 2));
    deepStrictEqual([...ws.sent.at(-1)], [0, 0, 0, 0, 0, 0, 0, 2]);
    decoder.submit({ don: 3, data });
    ws.receive(reply(3));
    deepStrictEqual(uploads.map(({timestamp, width, height, data}) => [timestamp, width, height, ...data]), [
        [1, 5, 2, 193, 193, 193], [2, 5, 2, 20, 30, 40], [3, 5, 2, 193, 193, 193],
    ]);
    deepStrictEqual(frames.map(({format}) => format), ['staged-I444', 'staged-I444', 'I444']);
    deepStrictEqual(errors, []);
});

test('reports staging errors separately and never ACKs an unconsumed shared slot', t => {
    const webview = sharedView();
    setup(t, webview);
    const errors = [];
    const decoder = new NativeHevc(() => {}, () => {}, (...error) => errors.push(error), () => {
        throw new Error('texture upload failed');
    });
    t.after(() => decoder.close());
    const ws = decoder.socket, generation = 'a'.repeat(32);
    ws.open();
    ws.receive('ready');
    ws.receive('shared:' + generation);
    const ring = new ArrayBuffer(60);
    webview.map(generation, ring);
    decoder.submit({don: 11, data: Uint8Array.of(0, 0, 1, 0x26)});
    const sent = ws.sent.length;
    ws.receive(descriptor(11, 0, 1));
    deepStrictEqual(errors, [['texture upload failed', 'staging']]);
    strictEqual(ws.sent.length, sent);
    deepStrictEqual(webview.released, [ring]);
    strictEqual(decoder.transportStats.sharedSlots, 2);
});

test('keeps four unparsed access units at most and puts lease ACK before FIFO refill and drain', async t => {
    const webview = sharedView();
    setup(t, webview);
    const output = [], errors = [];
    const decoder = new NativeHevc(frame => output.push(frame.timestamp), () => {}, reason => errors.push(reason));
    t.after(() => decoder.close());
    const ws = decoder.socket, generation = 'b'.repeat(32);
    ws.open();
    ws.receive('ready');
    ws.receive('shared:' + generation);
    webview.map(generation, new ArrayBuffer(60));
    const data = Uint8Array.of(0, 0, 1, 0x26);
    for (let don = 0; don < 7; don++) decoder.submit({don, data});
    const drain = decoder.drain();
    const sent = () => ws.sent.map(message => {
        if (typeof message === 'string') return message;
        if (message.byteLength === 8) return 'slot-ack';
        return new DataView(message.buffer).getFloat64(0);
    });
    const shared = 'shared-ready:' + generation;
    deepStrictEqual(sent(), [shared, 0, 1, 2, 3]);
    strictEqual(decoder.processingQueueSize, 7);
    ws.receive(reply(0, 9));  // Parsed but still waiting for display order.
    deepStrictEqual(sent(), [shared, 0, 1, 2, 3, 4]);
    strictEqual(decoder.processingQueueSize, 6);
    ws.receive(descriptor(1, 0, 1));
    deepStrictEqual(sent(), [shared, 0, 1, 2, 3, 4, 'slot-ack', 5]);
    ws.receive(reply(2));
    deepStrictEqual(sent(), [shared, 0, 1, 2, 3, 4, 'slot-ack', 5, 6, 'drain']);
    for (const don of [0, 3, 4, 5, 6]) ws.receive(reply(don));
    ws.receive('drained');
    await drain;
    deepStrictEqual(output, [1, 2, 0, 3, 4, 5, 6]);
    strictEqual(decoder.processingQueueSize, 0);
    strictEqual(decoder.transportStats.maxSentUnparsed, 4);
    deepStrictEqual(errors, []);
});

test('cannot gain submission credit from an acknowledgement for an unsent DON', t => {
    setup(t);
    const errors = [];
    const decoder = new NativeHevc(() => {}, () => {}, reason => errors.push(reason));
    t.after(() => decoder.close());
    const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 5; don++) decoder.submit({don, data});
    strictEqual(ws.sent.length, 4);
    ws.receive(reply(4, 9));
    strictEqual(decoder.state, 'closed');
    strictEqual(ws.sent.length, 4);
    deepStrictEqual(errors, ['Unknown HEVC decode timestamp']);
});

test('accepts a long parsed-only sequence while keeping all outstanding DONs bounded', async t => {
    setup(t);
    const skipped = [], errors = [];
    const decoder = new NativeHevc(() => {}, don => skipped.push(don), reason => errors.push(reason));
    t.after(() => decoder.close());
    const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 64; don++) {
        decoder.submit({don, data});
        ws.receive(reply(don, 9));
        strictEqual(decoder.processingQueueSize, 0);
    }
    strictEqual(decoder.decodeQueueSize, 64);
    throws(() => decoder.submit({don:64, data}), /waiting to decode/);
    const drained = decoder.drain();
    strictEqual(ws.sent.at(-1), 'drain');
    for (let don = 0; don < 64; don++) ws.receive(reply(don, 8));
    ws.receive('drained');
    await drained;
    strictEqual(decoder.decodeQueueSize, 0);
    deepStrictEqual(skipped, Array.from({length:64}, (_,don) => don));
    deepStrictEqual(errors, []);
});
