import { it } from 'node:test';
import { deepStrictEqual, strictEqual } from 'node:assert';
import { VideoSink } from '../hp/video-sink.js';

function raster(t, width, height, stripes, browser = {}) {
    // A 2D context retaining one pixel per row. Its source coordinates use
    // VideoFrame's display size, which may differ from the coded raster.
    const drawnRows = Array(height).fill(null);
    const copies = [];
    const context = {
        drawImage(frame, ...args) {
            const [sx, sy, sw, sh, dx, dy, dw, dh] = args.length === 2 ?
                [0, 0, frame.displayWidth, frame.displayHeight, ...args, frame.displayWidth, frame.displayHeight] : args;
            copies.push([sy, sw, sh, dx, dy, dw, dh]);
            for (let row = 0; row < dh && dy + row < height; ++row) {
                const sourceRow = frame.visibleRect.y + Math.floor((sy + (row + 0.5) * sh / dh) * frame.visibleRect.height / frame.displayHeight);
                drawnRows[dy + row] = frame.rows[sourceRow];
            }
        },
    };
    const target = { offsetLeft: 0, offsetTop: 0, clientWidth: width, clientHeight: height, insertAdjacentElement() {} };
    const fixtures = {
        document: { createElement: () => ({ style: {}, getContext: () => context, remove() {} }) },
        window: { addEventListener() {}, removeEventListener() {} },
        ResizeObserver: class { observe() {} disconnect() {} },
        EncodedVideoChunk: class { constructor(attrs) { Object.assign(this, attrs); } },
        requestAnimationFrame: () => 1,
        cancelAnimationFrame() {},
        ...browser,
    };
    for (const [key, value] of Object.entries(fixtures)) {
        const previous = Object.getOwnPropertyDescriptor(globalThis, key);
        Object.defineProperty(globalThis, key, { configurable: true, value });
        t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
    }
    const sink = new VideoSink({ target, width, height, stripes });
    sink._decoder = { decode() {}, close() { this.state = 'closed'; } };
    const enqueue = (timestamp, stripe, frame) => sink.push({ don: timestamp, stripe, frame });
    return { sink, drawnRows, copies, enqueue };
}

function decoded(timestamp, width, start, contentHeight, visibleHeight, options = {}) {
    const { cropTop = 0, codedWidth = width, codedHeight = cropTop + visibleHeight, displayHeight = visibleHeight } = options;
    const rows = Array(codedHeight).fill(-1);
    for (let y = 0; y < contentHeight; y++) rows[cropTop + y] = start + y;
    return {
        timestamp, rows, codedWidth, codedHeight, displayWidth: width, displayHeight,
        visibleRect: { x: 0, y: cropTop, width, height: visibleHeight },
        closed: 0,
        close() { this.closed++; },
    };
}

it('preserves individually coded 4K seam rows and clips the final 16 padding rows', (t) => {
    const { sink, drawnRows, copies, enqueue } = raster(t, 3840, 2160, 4);
    try {
        const frames = [
            decoded(1, 3840, 0, 544, 544),
            // Codec crop plus signalled display aspect must not add a row.
            decoded(2, 3840, 544, 544, 544, { cropTop: 8, codedHeight: 560, displayHeight: 545 }),
            decoded(3, 3840, 1088, 544, 544),
            decoded(4, 3840, 1632, 528, 544),
        ];
        for (let i = 0; i < frames.length; ++i) enqueue(frames[i].timestamp, i, 301);
        // Complete the final tile's callback first. It cannot set the stride.
        sink._paint(frames[3]);
        sink._present();
        strictEqual(sink.stats.commits, 0);
        for (const frame of frames.slice(0, 3)) sink._paint(frame);
        strictEqual(sink.stats.commits, 1);
        strictEqual(sink._stripeHeight, 544);
        deepStrictEqual(drawnRows, Array.from({ length: 2160 }, (_, y) => y));
        deepStrictEqual(copies.find(([, , , , top]) => top === 1632), [0, 3840, 528, 0, 1632, 3840, 528]);
        deepStrictEqual(frames.map(f => f.closed), [1, 1, 1, 1]);
    } finally {
        sink.close();
    }
});

it('discards only the outer padding in measured 528-row and non-macroblock modes', (t) => {
    for (const [width, height, stride, codedWidth] of [[3840, 2104, 528, 3840], [2542, 1310, 336, 2544]]) {
        const { sink, drawnRows, copies, enqueue } = raster(t, width, height, 4);
        try {
            for (let stripe = 0; stripe < 4; ++stripe) {
                const top = stripe * stride;
                enqueue(stripe, stripe, 37);
                sink._paint(decoded(stripe, width, top, Math.min(stride, height - top), stride, { codedWidth }));
            }
            deepStrictEqual(drawnRows, Array.from({ length: height }, (_, y) => y));
            const tail = height - 3 * stride;
            deepStrictEqual(copies.at(-1), [0, width, tail, 0, 3 * stride, width, tail]);
        } finally {
            sink.close();
        }
    }
});

it('can establish the stride after an already-cropped final stripe arrives', (t) => {
    const { sink, drawnRows, enqueue } = raster(t, 4, 11, 2);
    try {
        enqueue(1, 0, 100);
        enqueue(2, 1, 100);
        sink._paint(decoded(2, 4, 6, 5, 5, { codedHeight: 8 }));
        sink._paint(decoded(1, 4, 0, 6, 6));
        deepStrictEqual(drawnRows, Array.from({ length: 11 }, (_, y) => y));
    } finally {
        sink.close();
    }
});

it('does not repaint a stale stripe after a newer capture across the 16-bit wrap', (t) => {
    const { sink, drawnRows, enqueue } = raster(t, 4, 8, 2);
    try {
        const olderTop = decoded(1, 4, 10, 4, 4);
        const newerTop = decoded(2, 4, 30, 4, 4);
        const newerBottom = decoded(3, 4, 34, 4, 4);
        enqueue(1, 0, 0xffff);
        enqueue(2, 0, 0);
        enqueue(3, 1, 0);
        sink._paint(newerTop);
        sink._paint(newerBottom);
        sink._paint(olderTop);
        deepStrictEqual(drawnRows, [30, 31, 32, 33, 34, 35, 36, 37]);
        strictEqual(sink.stats.commits, 1);
        strictEqual(sink.stats.lateStripes, 1);
        strictEqual(olderTop.closed, 1);
    } finally {
        sink.close();
    }
});

it('still selects the native AVC decoder for initial parameter sets without an IDR', (t) => {
    const sent = [];
    class Socket {
        static OPEN = 1;
        readyState = 1;
        send(bytes) { sent.push(bytes); }
        close() {}
    }
    const { sink } = raster(t, 4, 8, 2, {
        window: { ipc: {}, addEventListener() {}, removeEventListener() {} },
        location: { href: 'http://127.0.0.1/viewer/ard.html' },
        WebSocket: Socket,
    });
    try {
        sink._decoder = null;
        const data = Uint8Array.of(0, 0, 0, 1, 0x67, 0x64, 0, 0x33,
                                   0, 0, 0, 1, 0x68, 0xee, 0, 0, 0, 1, 0x41, 0xb8);
        sink.push({ don: 1, stripe: 0, frame: 1, key: true, codec: 'h264', data });
        strictEqual(sink.stats.decoder, 'OpenH264');
        strictEqual(sent.length, 1);
        deepStrictEqual(sent[0].subarray(9), data);
        strictEqual(sink.backlog, 1);
        const accepted = new ArrayBuffer(9);
        new DataView(accepted).setFloat64(0, 1);
        sink._decoder.socket.onmessage({ data: accepted });
        strictEqual(sink.backlog, 0);
        strictEqual(sink._decoder.reorderQueueSize, 1);
        strictEqual(sink._stripeOf.get(1), 0);
        strictEqual(sink.stats.dropped, 0);
        sink.push({ don: 2, stripe: 1, frame: 1, key: true, codec: 'h264', data });
        strictEqual(sink.backlog, 1);
    } finally {
        sink.close();
    }
});

it('retains the displayed picture and discards delayed output after decoder failure', (t) => {
    const { sink, drawnRows, enqueue } = raster(t, 2, 4, 2);
    try {
        for (let stripe = 0; stripe < 2; ++stripe) {
            enqueue(stripe, stripe, 10);
            sink._paint(decoded(stripe, 2, stripe * 2, 2, 2));
        }
        const before = drawnRows.slice();
        enqueue(2, 0, 11);
        const pending = decoded(2, 2, 32, 2, 2);
        sink._paint(pending);
        enqueue(3, 1, 11);
        sink._decoderFailed('corrupt reference');
        const late = decoded(3, 2, 34, 2, 2);
        sink._paint(late);
        deepStrictEqual(drawnRows, before);
        strictEqual(pending.closed, 1);
        strictEqual(late.closed, 1);
    } finally {
        sink.close();
    }
});

it('rejects a short interior stripe before it can leave old desktop rows on screen', (t) => {
    const { sink, drawnRows, enqueue } = raster(t, 4, 12, 3);
    try {
        for (let stripe = 0; stripe < 3; ++stripe) {
            enqueue(stripe, stripe, 10);
            sink._paint(decoded(stripe, 4, stripe * 4, 4, 4));
        }
        const before = drawnRows.slice();
        const frames = [
            decoded(3, 4, 20, 4, 4),
            decoded(4, 4, 24, 2, 2),
            decoded(5, 4, 28, 4, 4),
        ];
        for (let stripe = 0; stripe < 3; ++stripe) {
            enqueue(3 + stripe, stripe, 11);
            sink._paint(frames[stripe]);
        }
        strictEqual(sink.holding, true);
        deepStrictEqual(drawnRows, before);
        deepStrictEqual(frames.map(frame => frame.closed), [1, 1, 1]);
    } finally { sink.close(); }
});

it('counts pictures accepted by WebCodecs until the decoded output arrives', (t) => {
    const { sink, enqueue } = raster(t, 4, 4, 1);
    try {
        sink._decoder.decodeQueueSize = 0;
        enqueue(1, 0, 1);
        strictEqual(sink.backlog, 1);
        sink._paint(decoded(1, 4, 0, 4, 4));
        strictEqual(sink.backlog, 0);
    } finally { sink.close(); }
});

it('presents a single dirty region promptly after idle and keeps continuous bursts grouped', (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    let now = 0;
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2, { performance: { now: () => now } });
    const paint = (don, stripe, capture, firstRow) => {
        enqueue(don, stripe, capture);
        sink._paint(decoded(don, 4, firstRow, 2, 2));
    };
    try {
        paint(0, 0, 0, 0);
        paint(1, 1, 0, 2);
        now = 100;
        paint(2, 0, 1, 20);
        t.mock.timers.tick(15);
        deepStrictEqual(drawnRows, [20, 21, 2, 3]);
        now += 16;
        paint(3, 0, 2, 30);
        t.mock.timers.tick(15);
        deepStrictEqual(drawnRows, [20, 21, 2, 3]);
        paint(4, 1, 2, 32);
        deepStrictEqual(drawnRows, [30, 31, 32, 33]);
    } finally { sink.close(); }
});

it('holds a partially decoded capture across the timer if another submitted stripe is outstanding', (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2);
    try {
        enqueue(0, 0, 0);
        enqueue(1, 1, 0);
        sink._paint(decoded(0, 4, 0, 2, 2));
        sink._paint(decoded(1, 4, 2, 2, 2));
        enqueue(2, 0, 1);
        enqueue(3, 1, 1);
        sink._paint(decoded(2, 4, 20, 2, 2));
        t.mock.timers.tick(80);
        deepStrictEqual(drawnRows, [0, 1, 2, 3]);
        sink._paint(decoded(3, 4, 22, 2, 2));
        deepStrictEqual(drawnRows, [20, 21, 22, 23]);
    } finally { sink.close(); }
});

it('keeps both captures intact when WebCodecs outputs their stripes interleaved', (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2);
    const frames = Array.from({ length: 6 }, (_, don) => {
        enqueue(don, don % 2, Math.floor(don / 2));
        return decoded(don, 4, Math.floor(don / 2) * 20 + don % 2 * 2, 2, 2);
    });
    try {
        sink._paint(frames[0]);
        sink._paint(frames[1]);
        sink._paint(frames[2]);
        sink._paint(frames[4]);
        t.mock.timers.tick(80);
        deepStrictEqual(drawnRows, [0, 1, 2, 3]);
        strictEqual(sink.stats.commits, 1);
        sink._paint(frames[3]);
        deepStrictEqual(drawnRows, [20, 21, 22, 23]);
        sink._paint(frames[5]);
        deepStrictEqual(drawnRows, [40, 41, 42, 43]);
        strictEqual(sink.stats.commits, 3);
        deepStrictEqual(frames.map(frame => frame.closed), [1, 1, 1, 1, 1, 1]);
    } finally { sink.close(); }
});

it('closes a partial capture once a newer complete desktop supersedes it', (t) => {
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2);
    const frames = Array.from({ length: 4 }, (_, don) => {
        enqueue(don, don % 2, Math.floor(don / 2));
        return decoded(don, 4, Math.floor(don / 2) * 20 + don % 2 * 2, 2, 2);
    });
    try {
        sink._paint(frames[0]);
        sink._paint(frames[3]);
        sink._paint(frames[2]);
        deepStrictEqual(drawnRows, [20, 21, 22, 23]);
        deepStrictEqual(frames.map(frame => frame.closed), [1, 0, 1, 1]);
        sink._paint(frames[1]);
        deepStrictEqual(drawnRows, [20, 21, 22, 23]);
        strictEqual(sink.stats.commits, 1);
        strictEqual(frames[1].closed, 1);
    } finally { sink.close(); }
});

it('waits for older dirty regions before a sparse capture and clears the wait on hold', (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2);
    const frames = Array.from({ length: 5 }, (_, don) => {
        const stripe = don % 2;
        const capture = Math.floor(don / 2);
        enqueue(don, stripe, capture);
        return decoded(don, 4, capture * 20 + stripe * 2, 2, 2);
    });
    try {
        sink._paint(frames[0]);
        sink._paint(frames[1]);
        sink._paint(frames[2]);
        sink._paint(frames[4]);
        t.mock.timers.tick(80);
        deepStrictEqual(drawnRows, [0, 1, 2, 3]);
        sink.holdPicture();
        sink._paint(frames[3]);
        t.mock.timers.tick(80);
        deepStrictEqual(drawnRows, [0, 1, 2, 3]);
        deepStrictEqual(frames.map(frame => frame.closed), [1, 1, 1, 1, 1]);
    } finally { sink.close(); }
});

it('allows a sparse capture to replace an older reordered output only for the same region', (t) => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2);
    try {
        enqueue(0, 0, 0);
        enqueue(1, 1, 0);
        sink._paint(decoded(0, 4, 0, 2, 2));
        sink._paint(decoded(1, 4, 2, 2, 2));
        enqueue(2, 0, 1);
        enqueue(3, 0, 2);
        sink._paint(decoded(3, 4, 40, 2, 2));
        t.mock.timers.tick(80);
        deepStrictEqual(drawnRows, [40, 41, 2, 3]);
        const reordered = decoded(2, 4, 20, 2, 2);
        sink._paint(reordered);
        strictEqual(reordered.closed, 1);
        strictEqual(sink.stats.commits, 2);
        deepStrictEqual(drawnRows, [40, 41, 2, 3]);
    } finally { sink.close(); }
});

it('keeps the highest decoded DON when two outputs update the same stripe in one capture', (t) => {
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2);
    try {
        enqueue(0, 0, 1);
        enqueue(1, 1, 1);
        enqueue(2, 0, 1);
        const frames = [decoded(0, 4, 0, 2, 2), decoded(1, 4, 2, 2, 2), decoded(2, 4, 10, 2, 2)];
        sink._paint(frames[2]);
        sink._paint(frames[0]);
        strictEqual(frames[0].closed, 1);
        sink._paint(frames[1]);
        deepStrictEqual(drawnRows, [10, 11, 2, 3]);
        strictEqual(sink.stats.commits, 1);
        deepStrictEqual(frames.map(frame => frame.closed), [1, 1, 1]);
    } finally { sink.close(); }
});
