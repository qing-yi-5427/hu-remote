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

function reply(don, size = 16 + 3 * 5 * 2, ack = 0) {
    const bytes = new ArrayBuffer(size);
    const view = new DataView(bytes);
    view.setFloat64(0, don);
    if (size === 9) view.setUint8(8, ack);
    if (size >= 16) {
        view.setUint16(8, 5); // I444 permits odd vertical/horizontal sample counts.
        view.setUint16(10, 2);
        new Uint8Array(bytes, 12, 4).set([12, 13, 1, 1]);
        new Uint8Array(bytes, 16).fill(193);
    }
    return bytes;
}

test('only an owned Annex B buffer with exact headroom can carry an in-place DON', t => {
    setup(t);
    const decoder = new NativeHevc(() => {}, () => {}, () => {});
    t.after(() => decoder.close());
    const ws = decoder.socket;
    ws.open();
    ws.receive('ready');
    let don = 1;
    for (const [owned, offset, excess, reuse] of [[true,8,0,true], [false,8,0,false], [true,4,0,false], [true,8,3,false]]) {
        const input = new Uint8Array(offset + 3 + excess).fill(25);
        const data = input.subarray(offset, offset + 3);
        decoder.submit({don, data}, owned);
        const message = ws.sent.at(-1);
        strictEqual(message.buffer === data.buffer, reuse);
        strictEqual(new DataView(message.buffer).getFloat64(0), don++);
        deepStrictEqual([...message.subarray(8)], [25,25,25]);
        if (!reuse) strictEqual(input.every(x => x === 25), true);
        ws.receive(reply(don - 1, 8));
    }
});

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

test('only cold start can wait for a late GPU and it still has a hard deadline', async t => {
    const sockets = setup(t);
    window.perchDeskNativePresentation = true;
    t.mock.timers.enable({apis:['setTimeout']});
    const options = {width:3840, height:2160, stripes:4};
    const cold = NativeHevc.prepare(options, true);
    const replacement = NativeHevc.prepare(options, false);
    const stalled = NativeHevc.prepare(options, true);
    for (const socket of sockets) socket.open();
    t.mock.timers.tick(4200);
    strictEqual(await replacement, null);
    strictEqual(sockets[1].readyState, 3);
    t.mock.timers.tick(1200);
    sockets[0].receive('ready');
    strictEqual(await cold, sockets[0]);
    sockets[0].close();
    t.mock.timers.tick(2600);
    strictEqual(await stalled, null);
    strictEqual(sockets[2].readyState, 3);
});

test('the GPU surface budget counts in-flight pictures and staging, even after parser ACKs', async t => {
    setup(t);
    window.perchDeskNativePresentation = true;
    const frames = [], errors = [];
    const decoder = new NativeHevc(f => frames.push(f), () => {}, err => errors.push(err),
        undefined, undefined, undefined, {width:3840, height:2160, stripes:4});
    t.after(() => decoder.close());
    const ws = decoder.socket;
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 18; don++) decoder.submit({don, data:Uint8Array.of(1)});
    for (let don = 0; don < 12; don++) ws.receive(reply(don, 9));
    strictEqual(ws.sent.length, 12);
    for (let don = 0; don < 12; don++) ws.receive(reply(don, 16));
    strictEqual(ws.sent.length, 12);
    strictEqual(decoder.transportStats.gpuHeld, 12);
    strictEqual(decoder.transportStats.queuedPictures, 6);
    strictEqual(decoder.presentGpu(frames.slice(0,4).map((frame,stripe)=>({frame,stripe})),544), true);
    frames[0].close();
    strictEqual(decoder.transportStats.gpuHeld, 8);
    await Promise.resolve();
    strictEqual(ws.sent[12][0],255);
    strictEqual(ws.sent[12][1],0);
    strictEqual(ws.sent.length,17);
    for (let don = 12; don < 16; don++) ws.receive(reply(don, 16));
    strictEqual(decoder.transportStats.queuedPictures, 2);
    frames[4].close();
    frames[4].close();
    await Promise.resolve();
    strictEqual(ws.sent[17][1],1);
    strictEqual(decoder.transportStats.queuedPictures,1);
    strictEqual(new DataView(ws.sent.at(-1).buffer).getFloat64(0),16);
    ws.receive(reply(16,8));
    strictEqual(new DataView(ws.sent.at(-1).buffer).getFloat64(0),17);
    ws.receive(reply(17,16));
    for (const frame of frames) frame.close();
    strictEqual(decoder.transportStats.gpuHeld,0);
    deepStrictEqual(errors,[]);
});

test('closing a GPU sink cancels a deferred resume without sending another stripe', async t => {
    setup(t);
    window.perchDeskNativePresentation = true;
    const frames = [], errors = [];
    const decoder = new NativeHevc(f => frames.push(f), () => {}, err => errors.push(err),
        undefined, undefined, undefined, {width:3840, height:2160, stripes:1});
    const ws = decoder.socket;
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 6; don++) decoder.submit({don, data:Uint8Array.of(1)});
    for (let don = 0; don < 3; don++) ws.receive(reply(don,16));
    strictEqual(decoder.transportStats.queuedPictures,3);
    frames[0].close();
    decoder.close();
    await Promise.resolve();
    strictEqual(ws.sent.length,4);
    strictEqual(decoder.transportStats.gpuHeld,0);
    deepStrictEqual(errors,[]);
});

test('AVC prepares an independent GPU endpoint, never shared HEVC, with a short timeout', async t => {
    const sockets = setup(t);
    window.perchDeskNativePresentation = true;
    t.mock.timers.enable({apis:['setTimeout']});
    const options = {width:3840, height:2160, stripes:4, avc:true, wide:true};
    for (const change of [{stripes:1}, {width:3839}, {height:2159}]) {
        strictEqual(await NativeHevc.prepare({...options, ...change}, true), null);
    }
    strictEqual(sockets.length,0);
    const cold = NativeHevc.prepare(options,true);
    const running = NativeHevc.prepare(options);
    for (const socket of sockets) socket.open();
    strictEqual(sockets[0].url,'ws://127.0.0.1:14001/viewer/avc-gpu?gpu=1&width=3840&height=2160&stripes=4&wide=1');
    t.mock.timers.tick(500);
    strictEqual(await running,null);
    strictEqual(sockets[1].readyState,3);
    strictEqual(sockets[0].readyState,1);
    t.mock.timers.tick(250);
    strictEqual(await cold,null);
    strictEqual(sockets[0].readyState,3);
    throws(() => new NativeHevc(()=>{},()=>{},()=>{},undefined,null,undefined,options), /initialized native/);
    strictEqual(sockets.length,2);
});

test('AVC requires an exact warmed socket for the monitor, codec and negotiated geometry', async t => {
    const sockets = setup(t);
    window.perchDeskNativePresentation = true;
    const options = {width:3840,height:2160,stripes:4,avc:true,wide:true};
    const pending = NativeHevc.prepare(options,true);
    const socket = sockets[0];
    socket.open();
    socket.receive('ready');
    strictEqual(await pending,socket);
    strictEqual(NativeHevc.matchesAvc(socket, options),true);
    for (const change of [{wide:false},{height:2158},{stripes:1}]) {
        strictEqual(NativeHevc.matchesAvc(socket,{...options,...change}),false);
    }
    const hevc = {readyState:1,url:socket.url.replace('avc-gpu','hevc')};
    strictEqual(NativeHevc.matchesAvc(hevc,options),false);
    const d = new NativeHevc(()=>{},()=>{},()=>{},undefined,socket,undefined,options);
    t.after(()=>d.close());
    d.submit({don:7,data:Uint8Array.of(2)});
    strictEqual(socket.sent.length,1);
    d.close();
    strictEqual(NativeHevc.matchesAvc(socket,options),false);
});

test('automatic native presentation checks the monitor gamut when preparing the stream', t => {
    setup(t);
    window.perchDeskNativePresentation = true;
    window.perchDeskNativeWideOnly = true;
    let wide = false;
    window.matchMedia = () => ({matches:wide});
    strictEqual(NativeHevc.nativePresentationEnabled(), false);
    wide = true;
    strictEqual(NativeHevc.nativePresentationEnabled(), true);
});

test('GPU preparation is reused only for the same negotiated size and color space', async t => {
    const sockets = setup(t);
    window.perchDeskNativePresentation = true;
    const options = {width:3840, height:2160, stripes:4, wide:true};
    async function prepare() {
        const waiting = NativeHevc.prepare(options);
        sockets.at(-1).open();
        sockets.at(-1).receive('ready');
        return waiting;
    }
    const preopened = await prepare();
    const match = new NativeHevc(() => {}, () => {}, () => {}, undefined, preopened, undefined, options);
    t.after(() => match.close());
    match.submit({don:0,data:Uint8Array.of(1)});
    strictEqual(preopened.url.endsWith('&wide=1'), true);
    strictEqual(match.socket, preopened);
    strictEqual(preopened.sent.length, 1);

    const stale = await prepare();
    const changed = new NativeHevc(() => {}, () => {}, () => {}, undefined, stale, undefined, {...options,wide:false});
    t.after(() => changed.close());
    strictEqual(stale.readyState, 3);
    strictEqual(changed.socket.url.endsWith('stripes=4'), true);
    changed.submit({don:0,data:Uint8Array.of(1)});
    strictEqual(changed.socket.sent.length, 0);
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

test('a busy driver may finish its probe late but a stuck probe still expires', async t => {
    const sockets = setup(t);
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const slow = NativeHevc.isSupported();
    t.mock.timers.tick(7200);
    sockets[0].receive('ready');
    strictEqual(await slow, true);
    const hung = NativeHevc.isSupported();
    t.mock.timers.tick(8000);
    strictEqual(await hung, false);
    strictEqual(sockets[1].readyState, 3);
    strictEqual(sockets[1].onmessage, null);
});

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

test('local cursor readback is bounded, nonblocking and separate from presentation', async t => {
    setup(t, sharedView());
    t.mock.timers.enable({apis:['setTimeout']});
    window.perchDeskNativePresentation = true;
    const errors = [];
    const decoder = new NativeHevc(() => {}, () => {}, err => errors.push(err), () => {}, null, undefined,
        {width:3840,height:2160,stripes:4});
    t.after(() => decoder.close());
    const ws = decoder.socket;
    ws.open();
    ws.receive('ready');
    strictEqual(decoder.cursorPatch(13, 24), null);
    decoder.placeGpu([0,0,3840,2160,0,0,3840,2160]);
    ws.receive(Uint8Array.of(255,2,1).buffer);
    strictEqual(decoder.cursorPatch(-1,0), null);
    const pending = decoder.cursorPatch(1234, 544);
    strictEqual(decoder.cursorPatch(10,20), null);
    deepStrictEqual([...ws.sent.at(-1)], [255,3,4,210,2,32]);
    t.mock.timers.tick(16);
    deepStrictEqual([...ws.sent.at(-1)], [255,4]);
    ws.receive(Uint8Array.of(255,3).buffer);
    const count = ws.sent.length;
    t.mock.timers.tick(12);
    strictEqual(ws.sent.length, count + 1);
    deepStrictEqual([...ws.sent.at(-1)], [255,4]);
    const data = new Uint8Array(4098).fill(99);
    data.set([255,3]);
    ws.receive(data.buffer);
    const patch = await pending;
    strictEqual(patch.length, 4096);
    strictEqual(patch[0], 99);
    const busy = decoder.cursorPatch(40,40);
    t.mock.timers.tick(16);
    ws.receive(Uint8Array.of(255,3).buffer);
    t.mock.timers.tick(12);
    ws.receive(Uint8Array.of(255,3).buffer);
    strictEqual(await busy, null);
    const slow = decoder.cursorPatch(20,20);
    t.mock.timers.tick(310);
    strictEqual(await slow,null);
    strictEqual(decoder.cursorPatch(3,4),null);
    ws.receive(data.buffer);
    const stale = decoder.cursorPatch(20,20);
    decoder.close();
    strictEqual(await stale, null);
    deepStrictEqual(errors, []);
});

test('native GPU endpoint uses opaque stripe tokens, ordered commit, placement and release', t => {
    const webview = sharedView();
    setup(t, webview);
    window.perchDeskNativePresentation = true;
    const frames = [], commits = [], placements = [], errors = [];
    const decoder = new NativeHevc(frame => frames.push(frame), () => {}, error => errors.push(error),
        () => { throw Error('native output must not upload planes'); }, null, undefined,
        {width:3840, height:2160, stripes:4, presented:i => commits.push(i), placed:(i, visible) => placements.push([i, visible])});
    t.after(() => decoder.close());
    const ws = decoder.socket;
    strictEqual(ws.url, 'ws://127.0.0.1:14001/viewer/hevc?gpu=1&width=3840&height=2160&stripes=4');
    ws.open();
    ws.receive('ready');
    decoder.submit({don:42, data:Uint8Array.of(1)});
    ws.receive(reply(42, 16));
    strictEqual(frames[0].native, true);
    strictEqual(frames[0].timestamp, 42);
    strictEqual(decoder.presentGpu([{stripe:2, frame:frames[0]}], 544), true);
    const commit = ws.sent.at(-1), view = new DataView(commit.buffer);
    deepStrictEqual([...commit.subarray(0, 6)], [255, 0, 1, 2, 32, 2]);
    strictEqual(view.getFloat64(6), 42);
    ws.receive(Uint8Array.of(255, 0).buffer);
    deepStrictEqual(commits, [1]);
    strictEqual(decoder.placeGpu([-2, 0, 80, 90, 0, 1, 30, 40, 4, 6, 8, 10]), 1);
    const place = ws.sent.at(-1), geometry = new DataView(place.buffer);
    strictEqual(place.byteLength, 50);
    strictEqual(geometry.getInt32(2), -2);
    strictEqual(geometry.getInt32(46), 10);
    ws.receive(Uint8Array.of(255, 2, 1).buffer);
    strictEqual(decoder.placeGpu(null), 2);
    ws.receive(Uint8Array.of(255, 2, 0).buffer);
    deepStrictEqual(placements, [[1, true], [2, false]]);
    strictEqual(decoder.transportStats.gpuVisiblePlacements, 1);
    strictEqual(decoder.transportStats.gpuVisible, false);
    const beforeClose = ws.sent.length;
    frames[0].close();
    frames[0].close();
    strictEqual(ws.sent.length, beforeClose);
    decoder.submit({don:43, data:Uint8Array.of(2)});
    ws.receive(reply(43, 16));
    const beforeDiscard = ws.sent.length;
    frames[1].close();
    frames[1].close();
    strictEqual(ws.sent.length, beforeDiscard + 1);
    const release = ws.sent.at(-1);
    deepStrictEqual([...release.subarray(0, 2)], [255, 1]);
    strictEqual(new DataView(release.buffer).getFloat64(2), 43);
    strictEqual(decoder.presentGpu([{stripe:2, frame:frames[0]}], 544), false);
    strictEqual(decoder.transportStats.gpuStages, 2);
    strictEqual(decoder.transportStats.gpuPresented, 1);
    ws.receive(Uint8Array.of(255, 2, 1).buffer);
    deepStrictEqual(errors, ['Unexpected native HEVC presentation acknowledgement']);
});

test('a cold native queue expiry asks for a same-codec presentation retry', t => {
    setup(t);
    window.perchDeskNativePresentation = true;
    let now = 10;
    t.mock.method(performance, 'now', () => now);
    t.mock.timers.enable({apis:['setTimeout']});
    const errors = [];
    const decoder = new NativeHevc(() => {}, () => {}, (error,kind) => errors.push([error,kind]),
        undefined, undefined, undefined, {width:3840,height:2160,stripes:4});
    t.after(() => decoder.close());
    decoder.submit({don:0,data:Uint8Array.of(1)});
    now += 350;
    t.mock.timers.tick(350);
    strictEqual(decoder.state, 'closed');
    strictEqual(errors.length, 1);
    strictEqual(errors[0][1], 'presentation');
    strictEqual(decoder.transportStats.lastOverload.limit, 'compressed queue age');
});

test('rejects old or invalid native placement replies before publishing visibility', t => {
    setup(t);
    window.perchDeskNativePresentation = true;
    for (const ack of [[255, 2], [255, 2, 2]]) {
        const errors = [], visibility = [];
        const decoder = new NativeHevc(() => {}, () => {}, error => errors.push(error),
            undefined, undefined, undefined, {width:3840,height:2160,stripes:4,placed:(_, visible) => visibility.push(visible)});
        const ws = decoder.socket;
        ws.open();
        ws.receive('ready');
        strictEqual(decoder.placeGpu([0,0,3840,2160,0,0,3840,2160]), 1);
        ws.receive(Uint8Array.from(ack).buffer);
        deepStrictEqual(errors, ['Unexpected native HEVC presentation acknowledgement']);
        deepStrictEqual(visibility, []);
        strictEqual(decoder.transportStats.gpuVisible, null);
    }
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
    for (let don = 0; don < 84; don++) decoder.submit({ don, data });
    throws(() => decoder.submit({ don: 84, data }), /compressed queue count/);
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
    const {sharedFrames, socketFrames, sharedSlots, sharedSlotBytes, maxSentUnparsed} = second.transportStats;
    deepStrictEqual({sharedFrames, socketFrames, sharedSlots, sharedSlotBytes, maxSentUnparsed},
        {sharedFrames:1, socketFrames:0, sharedSlots:2, sharedSlotBytes:30, maxSentUnparsed:1});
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

test('omits only queued displays while completing original DONs and preserving decoder credit', async t => {
    setup(t);
    const output = [], omitted = [], skipped = [], errors = [];
    const decoder = new NativeHevc(frame => { output.push(frame.timestamp); frame.close(); },
        don => skipped.push(don), error => errors.push(error), undefined, undefined, don => omitted.push(don));
    t.after(() => decoder.close());
    const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
    const wireDon = () => ws.sent.map(message => typeof message === 'string' ? message : new DataView(message.buffer).getFloat64(0));
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 8; don++) decoder.submit({don, data});
    deepStrictEqual(decoder.omitDisplay([0, 4, 5, 6, 99]), new Set([4, 5, 6]));
    deepStrictEqual(decoder.omitDisplay([4, 6]), new Set());
    const drained = decoder.drain();
    deepStrictEqual(wireDon(), [0, 1, 2, 3]);

    ws.receive(reply(0));
    deepStrictEqual(wireDon(), [0, 1, 2, 3, -5]);
    ws.receive(reply(4, 9, 1));
    deepStrictEqual(wireDon(), [0, 1, 2, 3, -5, -6]);
    ws.receive(reply(5, 9));
    ws.receive(reply(5, 9, 1));
    deepStrictEqual(wireDon(), [0, 1, 2, 3, -5, -6, -7]);
    ws.receive(reply(6, 8));
    deepStrictEqual(wireDon(), [0, 1, 2, 3, -5, -6, -7, 7, 'drain']);
    for (const don of [1, 2, 3, 7]) ws.receive(reply(don));
    ws.receive('drained');
    await drained;

    deepStrictEqual(output, [0, 1, 2, 3, 7]);
    deepStrictEqual(omitted, [4, 5]);
    deepStrictEqual(skipped, [6]);
    strictEqual(decoder.transportStats.referenceOnlyFrames, 2);
    strictEqual(decoder.transportStats.maxSentUnparsed, 4);
    strictEqual(decoder.processingQueueSize, 0);
    deepStrictEqual(errors, []);
});

test('rejects a reference-only completion for ordinary, duplicated or unsent input', t => {
    setup(t);
    const cases = [
        {expected:'Invalid HEVC buffer acknowledgement', input:5, marked:false, twice:false},
        {expected:'Unknown HEVC decode timestamp', input:5, marked:true, twice:true},
        {expected:'Unknown HEVC decode timestamp', input:6, marked:true, twice:false},
    ];
    for (const {expected, input, marked, twice} of cases) {
        const errors = [];
        const decoder = new NativeHevc(() => {}, () => {}, error => errors.push(error));
        const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
        ws.open();
        ws.receive('ready');
        for (let don = 1; don <= 6; don++) decoder.submit({don, data});
        if (marked) decoder.omitDisplay([5, 6]);
        ws.receive(reply(1));
        if (twice) ws.receive(reply(input, 9, 1));
        ws.receive(reply(input, 9, 1));
        deepStrictEqual(errors, [expected]);
        strictEqual(decoder.state, 'closed');
    }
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

test('drains a steady-session compressed burst across decoder socket turns in FIFO order', t => {
    setup(t);
    let now = 20;
    t.mock.method(performance, 'now', () => now);
    const output = [], errors = [];
    const decoder = new NativeHevc(frame => { output.push(frame.timestamp); frame.close(); }, () => {}, error => errors.push(error));
    t.after(() => decoder.close());
    const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
    ws.open();
    ws.receive('ready');
    decoder.submit({don:0, data});
    ws.receive(reply(0));

    now += 10_000;
    for (let don = 1; don <= 84; don++) decoder.submit({don, data});
    strictEqual(ws.sent.length, 5);
    now += 120;
    for (let don = 1; don <= 84; don++) ws.receive(reply(don));

    deepStrictEqual(output, Array.from({length:85}, (_,don) => don));
    deepStrictEqual(ws.sent.map(message => new DataView(message.buffer).getFloat64(0)), output);
    strictEqual(decoder.transportStats.maxQueuedPictures, 80);
    strictEqual(decoder.transportStats.maxQueuedAgeMs, 120);
    strictEqual(decoder.transportStats.maxSentUnparsed, 4);
    strictEqual(decoder.decodeQueueSize, 0);
    deepStrictEqual(errors, []);
});

test('parse acknowledgements cannot consume the compressed allowance as native decoder memory', t => {
    setup(t);
    const errors = [];
    const decoder = new NativeHevc(frame => frame.close(), () => {}, error => errors.push(error));
    t.after(() => decoder.close());
    const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 84; don++) decoder.submit({don, data});
    for (let don = 0; don < 64; don++) ws.receive(reply(don, 9));
    strictEqual(ws.sent.length, 64);
    strictEqual(decoder.transportStats.sentPendingPictures, 64);
    strictEqual(decoder.transportStats.queuedPictures, 20);
    throws(() => decoder.submit({don:84, data}), /decoder output limit/);
    ws.receive(reply(0));
    strictEqual(ws.sent.length, 65);
    strictEqual(decoder.transportStats.sentPendingPictures, 64);
    strictEqual(decoder.transportStats.queuedPictures, 19);
    deepStrictEqual(errors, []);
});

test('HEVC byte cap counts compressed messages queued in both JS and the WebSocket', t => {
    setup(t);
    const decoder = new NativeHevc(() => {}, () => {}, () => {});
    t.after(() => decoder.close());
    const data = new Uint8Array(7 * 1024 * 1024);
    decoder.submit({don:0, data});
    decoder.socket.bufferedAmount = 3 * 1024 * 1024;
    throws(() => decoder.submit({don:1, data}), /compressed queue bytes/);
    const {lastOverload, maxQueuedBytes} = decoder.transportStats;
    strictEqual(maxQueuedBytes, data.byteLength + 8);
    strictEqual(lastOverload.queuedBytes, data.byteLength + 8);
    strictEqual(lastOverload.socketBufferedBytes, 3 * 1024 * 1024);
});

test('expired compressed input triggers recovery even if the native decoder sends no more messages', t => {
    setup(t);
    let now = 10;
    t.mock.method(performance, 'now', () => now);
    t.mock.timers.enable({apis:['setTimeout']});
    const errors = [];
    const decoder = new NativeHevc(() => {}, () => {}, error => errors.push(error));
    t.after(() => decoder.close());
    const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 8; don++) decoder.submit({don, data});
    now += 219;
    t.mock.timers.tick(219);
    strictEqual(decoder.state, 'configured');
    now++;
    t.mock.timers.tick(1);
    strictEqual(decoder.state, 'closed');
    deepStrictEqual(decoder.transportStats.lastOverload, {limit:'no input progress', oldestQueuedAgeMs:220,
        queuedPictures:4, queuedBytes:48, socketBufferedBytes:0, sentPendingPictures:4, sentUnparsed:4});
    strictEqual(errors.length, 1);
});

test('occasional decode replies cannot extend the oldest compressed picture age limit', t => {
    setup(t);
    let now = 10;
    t.mock.method(performance, 'now', () => now);
    const decoder = new NativeHevc(frame => frame.close(), () => {}, () => {});
    t.after(() => decoder.close());
    const ws = decoder.socket, data = Uint8Array.of(0, 0, 1, 0x26);
    ws.open();
    ws.receive('ready');
    for (let don = 0; don < 8; don++) decoder.submit({don, data});
    now += 175;
    ws.receive(reply(0));
    strictEqual(decoder.state, 'configured');
    now += 175;
    ws.receive(reply(1));
    strictEqual(decoder.state, 'closed');
    strictEqual(decoder.transportStats.lastOverload.limit, 'compressed queue age');
    strictEqual(decoder.transportStats.lastOverload.oldestQueuedAgeMs, 350);
});
