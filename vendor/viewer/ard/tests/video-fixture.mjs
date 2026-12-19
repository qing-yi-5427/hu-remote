import { VideoSink } from '../hp/video-sink.js';

export function raster(t, width, height, stripes, browser = {}, options = {}) {
    // A 2D context retaining one pixel per row. Its source coordinates use
    // VideoFrame's display size, which may differ from the coded raster.
    const drawnRows = Array(height).fill(null);
    const copies = [];
    let canvasCount = 0;
    function canvas() {
        const rows = canvasCount++ ? Array(height).fill(null) : drawnRows;
        const context = {
            drawImage(frame, ...args) {
                if (!frame.visibleRect) {
                    rows.splice(0, height, ...frame.rows);
                    return;
                }
                const [sx, sy, sw, sh, dx, dy, dw, dh] = args.length === 2 ?
                    [0, 0, frame.displayWidth, frame.displayHeight, ...args, frame.displayWidth, frame.displayHeight] : args;
                copies.push([sy, sw, sh, dx, dy, dw, dh]);
                for (let row = 0; row < dh && dy + row < height; ++row) {
                    const sourceRow = frame.visibleRect.y + Math.floor((sy + (row + 0.5) * sh / dh) * frame.visibleRect.height / frame.displayHeight);
                    rows[dy + row] = frame.rows[sourceRow];
                }
            },
        };
        return { rows, style: {}, getContext: () => context, remove() {}, insertAdjacentElement() {} };
    }
    const target = { offsetLeft: 0, offsetTop: 0, clientWidth: width, clientHeight: height, insertAdjacentElement() {} };
    const fixtures = {
        document: { createElement: canvas },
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
    const sink = new VideoSink({ target, width, height, stripes, ...options });
    sink._decoder = { decode() {}, close() { this.state = 'closed'; } };
    const enqueue = (timestamp, stripe, frame) => sink.push({ don: timestamp, stripe, frame });
    return { sink, drawnRows, copies, enqueue };
}

export function decoded(timestamp, width, start, contentHeight, visibleHeight, options = {}) {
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

export function nativeSparseFixture(t, blocksSparse = () => false, configureTimers = true) {
    if (configureTimers) t.mock.timers.enable({apis:['setTimeout']});
    let clock = 0, don = 0;
    const {sink, enqueue} = raster(t, 4, 8, 4, {performance:{now:() => clock}},
        {waitForFullPicture:true, blocksSparse});
    const batches = [], surface = Array(8).fill(null);
    Object.assign(sink._decoder, {
        nativePresentation:true, holdGpu() {},
        presentGpu(entries) {
            for (const {stripe, frame} of entries) surface.splice(stripe*2, 2, ...frame.rows);
            batches.push({source:sink._pendingSource, stripes:entries.map(entry => entry.stripe), clock});
            return true;
        },
    });
    sink._placeGpu = () => {};
    sink._gpuAcks = [];
    const accept = () => {
        const entry = sink._gpuAcks.shift();
        if (entry) sink._picturePresented(entry.source, entry.fullPicture, entry.stripes, entry.trace);
    };
    const submit = (source, stripe) => {
        const id = don++;
        enqueue(id,stripe,source);
        return () => sink._paint(decoded(id, 4, source*20 + stripe*2, 2, 2));
    };
    const paint = (source, stripe) => submit(source,stripe)();
    const wait = ms => { clock += ms; t.mock.timers.tick(ms); };
    for (let stripe=0; stripe<4; ++stripe) paint(0,stripe);
    accept();
    // The native placement acknowledgement has made the first complete desktop visible.
    sink._nativeRevealing = null;
    sink._confirmFullPicture(true);
    const train = () => {
        for (let source=1; source<=3; ++source) {
            paint(source,3);
            wait(36);
            accept();
        }
    };
    return {sink,batches,surface,accept,paint,submit,wait,train};
}

export function trainFullCaptures(q) {
    for (let source = 1; source <= 6; ++source) {
        for (let stripe = 0; stripe < 4; ++stripe) q.paint(source,stripe);
        q.accept();
        q.wait(16);
    }
}
