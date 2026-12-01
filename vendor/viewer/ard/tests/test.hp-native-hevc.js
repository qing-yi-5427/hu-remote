import { test } from 'node:test';
import { deepStrictEqual, strictEqual, throws } from 'node:assert';

import { NativeHevc } from '../hp/native-hevc.js';

function setup(t) {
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
        constructor(data, init) { this.data = data; Object.assign(this, init); }
        close() { this.closed = true; }
    }
    const env = { WebSocket, VideoFrame, window: { ipc: {} }, location: new URL('http://127.0.0.1:14001/viewer/start.html') };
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
