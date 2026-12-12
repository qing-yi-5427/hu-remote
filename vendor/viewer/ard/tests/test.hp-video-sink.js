import { it } from 'node:test';
import { deepStrictEqual, strictEqual } from 'node:assert';
import { VideoSink, nativeOverlayPlacement } from '../hp/video-sink.js';
import { NativeHevc } from '../hp/native-hevc.js';
import { HevcPlanarRenderer } from '../hp/hevc-planar.js';
import { VideoAssembler } from '../hp/rtp-video.js';
import { avcVideoMode } from '../hp/avc-color-pool.js';

it('maps fractional-DPI clipped video and control holes to the same client pixels', () => {
    const target = {left:8.25, top:16.5, width:80, height:40};
    const view = {x:40, y:10, w:80, h:40, fbWidth:120, fbHeight:80};
    const viewport = {width:100, height:80, dpr:1.5};
    const overlays = [{left:0, top:17.25, right:30.25, bottom:32.25}, {left:90, top:0, right:100, bottom:2}];
    deepStrictEqual(nativeOverlayPlacement(target, view, viewport, overlays), [-48,10,180,120,12,25,120,60,12,25,34,24]);
    strictEqual(nativeOverlayPlacement({...target, left:300}, view, viewport), null);
    strictEqual(nativeOverlayPlacement(target, view, viewport, Array(9).fill(overlays[0])), null);
});

it('does not send zero-device-pixel exclusions at a fractional viewport edge', () => {
    const target = {left:200.4,top:120.4,width:608,height:456};
    const viewport = {width:1120,height:720,dpr:1.5};
    const left = {left:200.125,top:135,right:200.5,bottom:142};
    const top = {left:250,top:120.125,right:255,bottom:120.5};
    deepStrictEqual(nativeOverlayPlacement(target, null, viewport, [left, top]),
        [301,181,912,684,301,181,912,684]);
});

it('preserves a menu’s fractional radius and keeps its rounded mask separate from other exclusions', () => {
    const target = {left:0, top:4, width:200, height:200};
    const viewport = {width:150, height:300, dpr:1.5};
    const ordinary = {left:2, top:5.5, right:20, bottom:7.5};
    const menu = {left:120.25, top:10.75, right:200.5, bottom:180.25, radius:7};
    const placement = nativeOverlayPlacement(target, null, viewport, [ordinary, menu]);
    deepStrictEqual(placement, [0,6,300,300,0,6,225,300,3,8,27,4,46176,4128,76992,69216,2688]);
    const overlaps = Array(8).fill(ordinary);
    strictEqual(nativeOverlayPlacement(target, null, viewport, [...overlaps, menu]).length, 45);
    const offscreen = {...menu, left:180, right:220};
    deepStrictEqual(nativeOverlayPlacement(target, null, viewport, [ordinary, offscreen]), placement.slice(0,12));
});

it('opening and closing the rounded tools menu reclips the live native decoder', t => {
    const calls = [];
    const menu = {id:'deskTools', hidden:true, getBoundingClientRect:() => ({left:410, top:41, right:640, bottom:350})};
    const {sink} = raster(t, 640, 480, 1, {
        window:{innerWidth:640, innerHeight:480, devicePixelRatio:1.5, addEventListener(){}, removeEventListener(){}},
        getComputedStyle: element => ({display:element?.hidden ? 'none' : 'block', visibility:'visible', opacity:'1', borderRadius:'7px'}),
    }, {view:() => ({x:0, y:0, w:640, h:480, fbWidth:640, fbHeight:480, scale:1})});
    document.querySelector = () => null;
    document.querySelectorAll = () => [menu];
    sink._target.getBoundingClientRect = () => ({left:0, top:0, width:640, height:480});
    const decoder = {nativePresentation:true, placeGpu(rect) { calls.push(rect); return calls.length; }, close() {}};
    sink._painted = true;
    sink._decoder = decoder;
    sink._placeGpu();
    menu.hidden = false;
    sink._placeGpu();
    sink._placeGpu();
    menu.hidden = true;
    sink._placeGpu();
    const picture = [0,0,960,720,0,0,960,720];
    deepStrictEqual(calls, [picture, [...picture,157440,15744,245760,134400,2688], picture]);
    strictEqual(sink._decoder, decoder);
    sink.close();
});

it('emits updated device-pixel geometry when only the DPI changes', t => {
    const placements = [], dpiChanges = [];
    const {sink} = raster(t, 640, 480, 1, {
        window:{innerWidth:1120, innerHeight:720, devicePixelRatio:1.5, addEventListener(){}, removeEventListener(){}},
        getComputedStyle: () => ({display:'block', visibility:'visible', opacity:'1'}),
    }, {view:() => ({x:0,y:0,w:640,h:480,fbWidth:640,fbHeight:480,scale:1}),
        onDpiChange:dpr => dpiChanges.push(dpr)});
    document.querySelector = () => null;
    document.querySelectorAll = () => [];
    sink._target.getBoundingClientRect = () => ({left:0,top:0,width:640,height:480});
    sink._painted = true;
    sink._fullShown = true;
    sink._decoder = {nativePresentation:true, placeGpu(rect) { placements.push(rect); return placements.length; },
        holdGpu() {}, close() {}};
    sink._placeGpu();
    window.devicePixelRatio = 1.25;
    // No DOM resize, transition, media or mutation accompanies this DPI change.
    sink._watch();
    sink._watch();
    sink.holdPicture();
    window.devicePixelRatio = 1.75;
    sink._watch();
    deepStrictEqual(placements, [[0,0,960,720,0,0,960,720], [0,0,800,600,0,0,800,600], [0,0,1120,840,0,0,1120,840]]);
    deepStrictEqual(dpiChanges, [1.25, 1.75]);
    sink.close();
});

it('keeps the classic canvas concealed and reveals native media once the real container becomes visible', t => {
    const events = [];
    const sockets = [];
    let routeConfirmed = false;
    const container = {id:'noVNC_container', style:{visibility:'visible'}, append(){}};
    t.mock.timers.enable({apis:['setTimeout']});
    class Socket {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 1;
        sent = [];
        constructor() { sockets.push(this); }
        close() { this.readyState = 3; }
        send(message) { this.sent.push(message); }
        receive(data) { this.onmessage({data}); }
    }
    const {sink} = raster(t, 32, 24, 2, {
        window:{ipc:{},perchDeskNativePresentation:true, innerWidth:32, innerHeight:24, devicePixelRatio:1,
            addEventListener(){}, removeEventListener(){}},
        location:new URL('http://127.0.0.1:8199/viewer/ard.html'), WebSocket:Socket,
        getComputedStyle: element => ({display:'block', visibility:'visible', opacity:'1', ...element.style}),
    }, {waitForFullPicture:true, beforeReveal:()=>routeConfirmed && events.push('input geometry'), onFirstFrame:()=>events.push('visible'),
        onFirstPicture:()=>events.push('complete'), onError:error=>events.push(error)});
    document.hidden = true;
    document.querySelector = () => null;
    document.querySelectorAll = () => [];
    sink._target.getBoundingClientRect = () => ({left:0,top:0,width:32,height:24});
    sink._canvas.parentElement = container;
    sink._target.style = {opacity:'0'};
    sink._watchGpuLayout = () => {};
    sink._decoder = sink._configureNative(NativeHevc);
    const ws = sockets[0];
    ws.receive('ready');
    function deliver(don, frame, stripe) {
        sink.push({don, frame, stripe, data:Uint8Array.of(1)});
        const header = new DataView(new ArrayBuffer(16));
        header.setFloat64(0,don);
        header.setUint16(8,32);
        header.setUint16(10,12);
        new Uint8Array(header.buffer,12).set([12,13,1,1]);
        ws.receive(header.buffer);
    }
    deliver(0,0,0);
    deliver(1,0,1);
    strictEqual(sink.stats.commits, 0);
    deepStrictEqual(events, []);
    ws.receive(Uint8Array.of(255,0).buffer);
    strictEqual(sink.stats.commits, 1);
    strictEqual(sink.waitingForReveal, true);
    strictEqual(sink._gpuPlacementId, undefined);
    deepStrictEqual(events, []);
    routeConfirmed = true;
    sink.revealPendingPicture();
    strictEqual(sink.waitingForReveal, false);
    deepStrictEqual(events, ['input geometry']);
    strictEqual(sink._gpuPlacementId, 1);
    ws.receive(Uint8Array.of(255,2,0).buffer);
    strictEqual(sink._fullShown, false);
    deepStrictEqual(events, ['input geometry']);

    // The opaque native atlas has fewer tokens than this fixture. Each
    // dirty capture should commit and release its token while still hidden.
    for (let source=1; source<=24; source++) {
        deliver(source+1,source,source%2);
        t.mock.timers.tick(40);
        strictEqual(sink._bufferedStripes, 0);
        strictEqual(sink._gpuAcks.length, 1);
        ws.receive(Uint8Array.of(255,0).buffer);
    }
    strictEqual(sink.stats.commits, 25);
    strictEqual(sink._fullShown, false);

    document.hidden = false;
    container.style.visibility = 'hidden';
    sink._placeGpu();
    strictEqual(sink._gpuPlacementId, 1);
    strictEqual(sink.stats.nativeLayout.latest.disposition, 'video container hidden');
    strictEqual(sink.stats.nativeLayout.latest.maskedBy, 'noVNC_container');
    container.style.visibility = 'visible';
    sink._placeGpu();
    strictEqual(sink._gpuPlacementId, 2);
    // A geometrically valid rectangle may still be fully occluded.
    ws.receive(Uint8Array.of(255,2,0).buffer);
    strictEqual(sink._gpuPlacementId, 3);
    document.hidden = true;
    sink._placeGpu();
    strictEqual(sink._gpuPlacementId, 4);
    ws.receive(Uint8Array.of(255,2,1).buffer); // A delayed earlier attachment.
    ws.receive(Uint8Array.of(255,2,0).buffer);
    deepStrictEqual(events, ['input geometry']);

    document.hidden = false;
    sink._placeGpu();
    strictEqual(sink._gpuPlacementId, 5);
    ws.receive(Uint8Array.of(255,2,1).buffer);
    strictEqual(sink.stats.nativeLayout.firstAcknowledgement.visible, false);
    strictEqual(sink.stats.nativeLayout.firstVisibleAcknowledgement.count, 5);
    strictEqual(sink.stats.nativeLayout.initial.disposition, 'document hidden');
    deepStrictEqual(events, ['input geometry','visible','complete']);
    document.hidden = true;
    sink._placeGpu();
    ws.receive(Uint8Array.of(255,2,0).buffer);
    document.hidden = false;
    sink._placeGpu();
    ws.receive(Uint8Array.of(255,2,1).buffer);
    deepStrictEqual(events, ['input geometry','visible','complete']);
    strictEqual(sink._canvas.style.visibility, 'hidden');
    strictEqual(sink._target.style.opacity, '0');
    sink.holdPicture();
    strictEqual(ws.readyState, Socket.OPEN);
    sink.close();
    strictEqual(ws.readyState, 3);
});

it('falls back to shared HEVC only when a nonempty software cursor becomes visible', t => {
    const errors = [], placements = [];
    const softwareCursor = {width:0, height:0, visibility:'visible'};
    const {sink} = raster(t, 32, 24, 2, {
        window:{innerWidth:32,innerHeight:24,devicePixelRatio:1, addEventListener(){}, removeEventListener(){}},
        getComputedStyle: element => ({visibility:element.visibility ?? 'visible'}),
    }, {onError:(reason,kind)=>errors.push([reason,kind])});
    document.querySelector = selector => selector === '.noVNC_software_cursor' ? softwareCursor : null;
    document.querySelectorAll = () => [];
    sink._target.getBoundingClientRect = () => ({left:0,top:0,width:32,height:24});
    sink._decoder = {nativePresentation:true, placeGpu(rect) { placements.push(rect); return 1; },
        close() { this.state = 'closed'; }};
    sink._painted = true;
    sink._placeGpu();
    softwareCursor.width = softwareCursor.height = 16;
    softwareCursor.visibility = 'hidden';
    sink._placeGpu();
    deepStrictEqual(placements, [[0,0,32,24,0,0,32,24]]);
    deepStrictEqual(errors, []);

    softwareCursor.visibility = 'visible';
    sink._placeGpu();
    deepStrictEqual(errors, [['native HEVC presentation: software cursor requires shared presentation', 'presentation']]);
    strictEqual(sink.holding, true);
    sink.close();
});

function raster(t, width, height, stripes, browser = {}, options = {}) {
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

// Unmodified SPS/PPS and I pictures from a 16×16 libx264 open-GOP encode.
const AVC_PARAMS = '00000001674d400ae9bd8088000003000800000301e0789129c00000000168ef84f2';
const NON_IDR = '0000000141889207fff6628e75d9aedf';
const IDR = '0000000165888401fff6628e75d9aedf';
const PREDICTED = '00000001419a2631ff8680';

const AVC_709 = {primaries:'bt709',transfer:'iec61966-2-1',matrix:'bt709',fullRange:true};
const AVC_P3 = {...AVC_709,primaries:'smpte432'};
const AVC_RGB = {...AVC_709,matrix:'rgb'};

function avcPlaybackFixture(t, extraBrowser = {}) {
    const writes = [], video = new EventTarget();
    const lifecycle = {paused:0,stopped:0,removed:0};
    let resume, advances = 15, time = 0;
    Object.assign(video, {style:{}, readyState:0, videoWidth:16, videoHeight:12,
        play:()=>new Promise(resolve => { resume = resolve; }), pause() { lifecycle.paused++; },
        remove() { lifecycle.removed++; }});
    const writer = {
        write: frame => new Promise(resolve => writes.push({don:frame.originalTimestamp, timestamp:frame.timestamp, resolve})),
        abort: Promise.resolve.bind(Promise), releaseLock() {},
    };
    class Track extends EventTarget {
        writable = {getWriter:()=>writer};
        stop() { lifecycle.stopped++; }
    }
    const {browser, web} = decoderBrowser();
    const {sink, drawnRows} = raster(t, 16, 12, 1, {
        ...browser,
        MediaStreamTrackGenerator:Track, MediaStream:class {},
        VideoFrame: class { constructor(frame, {timestamp}) { Object.assign(this, frame, {originalTimestamp:frame.timestamp, timestamp}); } },
        performance:{now:()=>{ time += advances; return time; }},
        ...extraBrowser,
    });
    const create = document.createElement;
    document.createElement = tag => tag === 'video' ? video : create(tag);
    sink._decoder = null;
    const display = (timestamp, colorSpace = AVC_709) => {
        const frame = decoded(timestamp, 16, timestamp * 20, 12, 12, {codedHeight:16});
        frame.colorSpace = colorSpace;
        frame.clone = function () { return {...this, closed:0}; };
        const data = Buffer.from(timestamp ? PREDICTED : AVC_PARAMS + IDR, 'hex');
        sink.push({don:timestamp, frame:timestamp, stripe:0, codec:'h264', key:timestamp === 0, data});
        web[0].callbacks.output(frame);
        strictEqual(frame.closed, 1);
    };
    const settled = () => new Promise(resolve => setImmediate(resolve));
    return {sink, drawnRows, web, video, writes, lifecycle, display, settled,
        advanceBy:delay => { advances = delay; }, play:() => { video.readyState = 2; resume(); }};
}

it('keeps the Canvas until slow one-stripe AVC can play, then presents the newest whole frame and restores Canvas if playback fails', async t => {
    const {sink, drawnRows, web, video, writes, lifecycle, display, settled, advanceBy, play} = avcPlaybackFixture(t);
    advanceBy(7);
    for (let id=0; id<8; ++id) display(id);
    strictEqual(sink._videoPresenter, undefined);
    advanceBy(15);
    for (let id=8; id<14; ++id) display(id);
    // Several outputs can share one performance clock tick.
    advanceBy(0);
    display(14);
    strictEqual(sink.stats.renderer, 'Canvas 2D');
    const presenter = sink._videoPresenter;
    strictEqual(presenter.video, video);
    strictEqual(drawnRows[0], 14*20);
    strictEqual(sink._canvas.style.visibility, 'visible');
    strictEqual(video.style.visibility, 'hidden');
    strictEqual(video.style.width, sink._canvas.style.width);
    deepStrictEqual(writes.map(entry=>entry.don),[14]);
    strictEqual(writes[0].timestamp > 1000, true);

    display(15);
    const superseded = presenter._latest.frame;
    display(16);
    strictEqual(superseded.closed, 1);
    // A stream that stops at the handoff still shows its latest frame on Canvas.
    strictEqual(drawnRows[0], 16*20);
    writes[0].resolve();
    await settled();
    deepStrictEqual(writes.map(entry=>entry.don),[14,16]);
    strictEqual(writes[1].timestamp, writes[0].timestamp + 1);
    strictEqual(sink.stats.commits, 17);
    play();
    await settled();
    strictEqual(sink._canvas.style.visibility, 'visible');
    strictEqual(video.style.visibility, 'hidden');
    writes[1].resolve();
    await settled();
    strictEqual(sink._canvas.style.visibility, 'hidden');
    strictEqual(video.style.visibility, 'visible');
    strictEqual(sink.stats.renderer, 'Video compositor');
    strictEqual(sink.stats.commits, 17);
    strictEqual(sink._latestStripeDon[0],16);
    strictEqual(sink.backlog,0);

    display(17);
    strictEqual(drawnRows[0],16*20);
    video.dispatchEvent(new Event('error'));
    strictEqual(sink._canvas.style.visibility, 'visible');
    strictEqual(sink.stats.renderer, 'Canvas 2D');
    strictEqual(drawnRows[0],17*20);
    deepStrictEqual(lifecycle,{paused:1,stopped:1,removed:1});
    writes[2].resolve();
    await settled();
    strictEqual(sink.stats.commits,18);
    display(18);
    strictEqual(drawnRows[0],18*20);
    strictEqual(web[0].chunks.length,19);
    strictEqual(sink._videoPresenter,null);
    sink.close();
});

it('holds the same playing AVC surface until retirement and drops any queued presentation', async t => {
    const {sink, drawnRows, video, writes, lifecycle, display, settled, play} = avcPlaybackFixture(t);
    for (let id=0; id<7; ++id) display(id);
    play();
    writes[0].resolve();
    await settled();
    const presenter = sink._videoPresenter;
    const stream = video.srcObject;
    strictEqual(video.style.visibility,'visible');
    display(7);
    display(8);
    const pending = presenter._latest.frame;
    const commits = sink.stats.commits;

    sink.holdPicture();
    sink.holdPicture();
    strictEqual(sink._videoPresenter,presenter);
    strictEqual(video.srcObject,stream);
    strictEqual(video.style.visibility,'visible');
    strictEqual(sink._canvas.style.visibility,'hidden');
    strictEqual(drawnRows[0],6*20);
    strictEqual(pending.closed,1);
    deepStrictEqual(lifecycle,{paused:0,stopped:0,removed:0});
    writes[1].resolve();
    display(9); // A late decoder callback must not arrive at the held track.
    await settled();
    deepStrictEqual(writes.map(entry=>entry.don),[6,7]);
    strictEqual(sink.stats.commits,commits);

    sink.close();
    strictEqual(video.srcObject,null);
    deepStrictEqual(lifecycle,{paused:1,stopped:1,removed:1});
});

function avcWorkersFixture(t, failAfter = Infinity) {
    const workers = [];
    class Worker {
        constructor(url) {
            strictEqual(url.pathname.endsWith('/avc-color-worker.js'),true);
            if (workers.length === failAfter) throw Error('could not start worker');
            workers.push(this);
        }
        postMessage({frame,sequence}, transfer) {
            deepStrictEqual(transfer,[frame]);
            this.job = {frame,sequence};
        }
        finish(job = this.job) {
            job.frame.close();
            const frame = {...job.frame,colorSpace:AVC_RGB,closed:0};
            this.onmessage({data:{frame,sequence:job.sequence}});
            return frame;
        }
        terminate() { this.terminated = true; }
    }
    return {...avcPlaybackFixture(t,{Worker,OffscreenCanvas:class {}}),workers};
}

it('converts only tagged P3 SDR to sRGB and rejects gamut changes or unrecognized colors', t => {
    const {sink} = avcWorkersFixture(t);
    strictEqual(avcVideoMode(AVC_P3,'srgb'),'p3-srgb');
    strictEqual(avcVideoMode(AVC_P3,'display-p3'),null);
    strictEqual(avcVideoMode({...AVC_P3,fullRange:false},'srgb'),null);
    strictEqual(avcVideoMode({...AVC_P3,transfer:'pq'},'srgb'),null);
    strictEqual(avcVideoMode(AVC_709,'srgb'),'bt709');
    strictEqual(avcVideoMode({...AVC_709,transfer:'bt709',fullRange:false},'srgb'),'bt709');
    strictEqual(avcVideoMode(null,'srgb'),null);
    sink.close();
});

it('uses a bounded P3 worker pool, preserves handoff order, and keeps the converted static tail', async t => {
    const {sink,drawnRows,video,writes,display,settled,play,workers} = avcWorkersFixture(t);
    for (let id=0; id<10; ++id) display(id,AVC_P3);
    const presenter = sink._videoPresenter;
    strictEqual(presenter.mode,'p3-srgb');
    strictEqual(workers.length,3);
    deepStrictEqual(workers.map(w=>w.job.frame.timestamp),[6,7,8]);
    const superseded = presenter._conversion._pending.frame;
    display(10,AVC_P3);
    strictEqual(superseded.closed,1);
    strictEqual(drawnRows[0],10*20);

    play();
    workers[1].finish(); // source 7 completes before 6, and starts latest pending 10
    strictEqual(workers[1].job.frame.timestamp,10);
    writes[0].resolve();
    await settled();
    strictEqual(video.style.visibility,'hidden');
    strictEqual(workers[0].finish().closed,1);
    display(11,AVC_P3);
    strictEqual(drawnRows[0],10*20);
    strictEqual(workers[0].job.frame.timestamp,11);
    workers[0].finish();
    writes[1].resolve();
    await settled();
    deepStrictEqual(writes.map(entry=>entry.don),[7,11]);
    strictEqual(video.style.visibility,'visible');
    deepStrictEqual(presenter._trackInput.frame.colorSpace,AVC_RGB);
    strictEqual(presenter._published.source,11);
    strictEqual(workers[1].finish().closed,1);
    const stale = workers[2].job;
    sink.holdPicture();
    strictEqual(sink._videoPresenter,presenter);
    strictEqual(workers.every(worker=>worker.terminated),true);
    strictEqual(workers[2].finish(stale).closed,1);
    strictEqual(video.style.visibility,'visible');
    strictEqual(sink._canvas.style.visibility,'hidden');
    sink.close();
});

it('returns failed AVC color conversion to the newest original Canvas frame', async t => {
    const {sink,drawnRows,video,writes,display,settled,play,workers} = avcWorkersFixture(t);
    for (let id=0; id<7; ++id) display(id,AVC_P3);
    play();
    workers[0].finish();
    writes[0].resolve();
    await settled();
    strictEqual(video.style.visibility,'visible');
    display(7,AVC_P3);
    workers[0].onerror({});
    strictEqual(sink._videoPresenter,null);
    strictEqual(sink._canvas.style.visibility,'visible');
    strictEqual(drawnRows[0],7*20);
    strictEqual(workers.every(worker=>worker.terminated),true);
    display(8,AVC_709);
    strictEqual(drawnRows[0],8*20);
    strictEqual(sink._videoPresenter,null);
    sink.close();
});

it('retires AVC conversion when a later frame has different color metadata', async t => {
    const {sink,drawnRows,video,writes,display,settled,play,workers} = avcWorkersFixture(t);
    for (let id=0; id<8; ++id) display(id,AVC_P3);
    play();
    workers[1].finish();
    writes[0].resolve();
    await settled();
    strictEqual(video.style.visibility,'visible');
    const late = workers[0].job;

    display(8,{...AVC_709,primaries:'bt2020'});
    strictEqual(sink._videoPresenter,null);
    strictEqual(sink._canvas.style.visibility,'visible');
    strictEqual(drawnRows[0],8*20);
    strictEqual(workers.every(worker=>worker.terminated),true);
    strictEqual(workers[0].finish(late).closed,1);
    strictEqual(writes.length,1);
    sink.close();
});

it('disposes a partly started AVC worker pool and keeps the Canvas current', t => {
    const {sink,drawnRows,display,workers,lifecycle} = avcWorkersFixture(t,1);
    for (let id=0; id<8; ++id) display(id,AVC_P3);
    strictEqual(sink._videoPresenter,undefined);
    strictEqual(sink._canvas.style.visibility,'visible');
    strictEqual(drawnRows[0],7*20);
    strictEqual(workers.length,1);
    strictEqual(workers[0].terminated,true);
    deepStrictEqual(lifecycle,{paused:1,stopped:0,removed:1});
    sink.close();
});

function decoderBrowser() {
    const web = [], native = [];
    class VideoDecoder {
        constructor(callbacks) { this.callbacks = callbacks; this.chunks = []; web.push(this); }
        configure() { this.state = 'configured'; }
        decode(chunk) { this.chunks.push(chunk); }
        close() { this.state = 'closed'; }
    }
    class Socket {
        static OPEN = 1;
        readyState = 1;
        send(data) { native.push(data); }
        close() { this.closed = true; }
    }
    const browser = {
        window: { ipc: {}, addEventListener() {}, removeEventListener() {} },
        location: { href: 'http://127.0.0.1/viewer/ard.html' },
        WebSocket: Socket, VideoDecoder,
    };
    return { browser, web, native };
}

it('decodes one H.264 stripe as the entire 4K desktop without stripe padding', (t) => {
    const { browser, web } = decoderBrowser();
    const { sink, drawnRows, copies } = raster(t, 3840, 2160, 1, browser, { waitForFullPicture: true });
    try {
        sink._decoder = null;
        sink.push({ don: 25, frame: 25, stripe: 0, codec: 'h264', key: true,
                    data: Uint8Array.from(Buffer.from(AVC_PARAMS + IDR, 'hex')) });
        strictEqual(sink.stats.decoder, 'WebCodecs');
        strictEqual(web[0].chunks.length, 1);
        strictEqual(sink._canvas.style.visibility, 'hidden');
        const fullRaster = decoded(25, 3840, 0, 2160, 2160);
        web[0].callbacks.output(fullRaster);
        deepStrictEqual(drawnRows, Array.from({ length: 2160 }, (_, row) => row));
        deepStrictEqual(copies, [[0, 3840, 2160, 0, 0, 3840, 2160]]);
        strictEqual(sink._canvas.style.visibility, 'visible');
        strictEqual(fullRaster.closed, 1);
    } finally { sink.close(); }
});

it('presents owned GPU stripes together and holds the last picture when staging cannot commit', t => {
    const failures = [];
    const { sink, enqueue } = raster(t, 4, 4, 2, {}, { onError: reason => failures.push(reason) });
    const batches = [];
    let accept = true;
    sink._planar = {
        render(entries, stride) {
            strictEqual(stride, 2);
            batches.push(entries.map(({stripe, frame}) => [stripe, frame.timestamp]));
            return accept;
        },
        close() {},
    };
    try {
        for (let don = 0; don < 4; don++) enqueue(don, don % 2, don >> 1);
        const pictures = Array.from({length: 4}, (_, don) => decoded(don, 4, 0, 2, 2));
        sink._paint(pictures[0]);
        sink._paint(pictures[2]);
        deepStrictEqual(batches, []);
        sink._paint(pictures[1]);
        deepStrictEqual(batches, [[[0, 0], [1, 1]]]);
        strictEqual(sink.stats.commits, 1);
        accept = false;
        sink._paint(pictures[3]);
        strictEqual(sink.stats.commits, 1);
        strictEqual(sink.holding, true);
        strictEqual(failures.length, 1);
        deepStrictEqual(pictures.map(frame => frame.closed), [1, 1, 1, 1]);
    } finally {
        sink.close();
    }
});

it('catches up only to a complete newer desktop and preserves the old picture until both stripes arrive', t => {
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2);
    const marked = [];
    const delayed = {processingQueueSize: 30, transportStats: {oldestQueuedAgeMs: 125},
        omitDisplay(dons) { marked.push(...dons); return new Set(dons); }};
    const stripe = (don, y) => decoded(don, 4, y, 2, 2);
    try {
        enqueue(0, 0, 0); enqueue(1, 1, 0);
        sink._paint(stripe(0, 0)); sink._paint(stripe(1, 2));
        enqueue(2, 0, 1); enqueue(3, 1, 1);
        enqueue(4, 0, 2);
        sink._catchUpHevc(delayed, 2);
        deepStrictEqual(marked, []);
        enqueue(5, 1, 2);
        delayed.transportStats.oldestQueuedAgeMs = 12;
        sink._catchUpHevc(delayed, 2);
        deepStrictEqual(marked, []);
        delayed.transportStats.oldestQueuedAgeMs = 125;
        sink._catchUpHevc(delayed, 2);
        deepStrictEqual(marked, [2, 3]);
        // An already sent obsolete stripe may still deliver its pixels.
        const old = stripe(2, 10);
        sink._paint(old);
        strictEqual(old.closed, 1);
        sink._paint(stripe(4, 20));
        deepStrictEqual(drawnRows, [0, 1, 2, 3]);
        sink._paint(stripe(5, 22));
        deepStrictEqual(drawnRows, [20, 21, 22, 23]);
        strictEqual(sink.stats.commits, 2);
        strictEqual(sink._catchUpSource, null);
    } finally { sink.close(); }
});

function nativeQueue(t) {
    t.mock.timers.enable({apis:['setTimeout']});
    let now = 0, socket;
    class Socket {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 1;
        bufferedAmount = 0;
        sent = [];
        constructor() { socket = this; }
        close() { this.readyState = 3; }
        send(data) { this.sent.push(data); }
        receive(data) { this.onmessage({data}); }
    }
    const errors = [];
    const {sink} = raster(t, 32, 24, 2, {
        performance:{now:() => now}, location:new URL('http://127.0.0.1/viewer/ard.html'), WebSocket:Socket,
        window:{ipc:{}, perchDeskNativePresentation:true, addEventListener(){}, removeEventListener(){}},
    }, {waitForFullPicture:true, onError:(error, stage) => errors.push([error, stage])});
    sink._watchGpuLayout = () => {};
    sink._placeGpu = () => {};
    sink._decoder = sink._configureNative(NativeHevc);
    const ack = () => socket.receive(Uint8Array.of(255, 0).buffer);
    const submit = (don, frame, stripe) => sink.push({don, frame, stripe, data:Uint8Array.of(1)});
    const output = (don) => {
        const header = new DataView(new ArrayBuffer(16));
        header.setFloat64(0, don);
        header.setUint16(8, 32);
        header.setUint16(10, 12);
        new Uint8Array(header.buffer, 12).set([12, 13, 1, 1]);
        socket.receive(header.buffer);
    };
    const receipt = (don, kind) => {
        const reply = new DataView(new ArrayBuffer(9));
        reply.setFloat64(0, don);
        reply.setUint8(8, kind);
        socket.receive(reply.buffer);
    };
    return {sink, socket, ack, submit, output, receipt, errors,
        advance(ms) { now += ms; t.mock.timers.tick(ms); }};
}

it('pauses native input at the commit limit and resumes buffered complete pictures in order', t => {
    const {sink, socket, ack, submit, output, errors, advance} = nativeQueue(t);
    try {
        socket.receive('ready');
        // Two descriptors for the next capture are already in flight
        // when commit 16 uses the final credit.
        for (let source = 0; source < 16; source++) {
            const don = source * 2;
            submit(don, source, 0); submit(don + 1, source, 1);
            if (source === 15) { submit(32, 16, 0); submit(33, 16, 1); }
            output(don); output(don + 1);
        }
        strictEqual(sink._decoder.presentationBlocked, true);
        output(32); output(33);
        submit(34, 17, 0); submit(35, 17, 1);
        strictEqual(sink._decoder.transportStats.queuedPictures, 2);
        strictEqual(sink._bufferedStripes, 2);
        advance(50);
        ack();
        strictEqual(sink._gpuAcks.at(-1).source, 16);
        strictEqual(sink._bufferedStripes, 0);
        strictEqual(sink._decoder.transportStats.queuedPictures, 2);
        ack();
        strictEqual(sink._decoder.transportStats.queuedPictures, 0);
        output(34); output(35);
        while (sink._gpuAcks.length) ack();
        strictEqual(sink.stats.commits, 18);
        deepStrictEqual(errors, []);
    } finally { sink.close(); }
});

for (const hitCap of [false, true]) {
    it('holds a proven GPU surface and identifies queue pressure on ' + (hitCap ? 'FIFO overflow' : 'expiry'), t => {
        const {sink, socket, ack, submit, output, errors, advance} = nativeQueue(t);
        try {
            socket.receive('ready');
            submit(0, 0, 0); submit(1, 0, 1);
            output(0); output(1); ack();
            sink._fullShown = true;
            const decoder = sink._decoder;
            for (let i = 2; i < 10; i++) submit(i, i >> 1, i % 2);
            advance(305);
            strictEqual(sink.holding, false);
            if (hitCap) {
                for (let i = 10; i <= 86; i++) submit(i, i >> 1, i % 2);
            } else {
                advance(44);
                strictEqual(sink.holding, false);
                advance(1);
            }
            strictEqual(sink.holding, true);
            strictEqual(sink._heldGpu, decoder);
            strictEqual(decoder.transportStats.queuedPictures, 0);
            strictEqual(decoder.state, 'configured');
            strictEqual(errors.length, 1);
            strictEqual(errors[0][1], 'gpu-pressure');
            strictEqual(decoder.transportStats.lastOverload.limit, hitCap ? 'compressed queue count' : 'compressed queue age');
        } finally { sink.close(); }
        strictEqual(socket.readyState, 3);
    });
}

it('flushes the last dirty HEVC stripe when the native catch-up picture is acknowledged', t => {
    const {sink, socket, ack, submit, output, receipt, errors, advance} = nativeQueue(t);
    try {
        socket.receive('ready');
        submit(0, 0, 0); submit(1, 0, 1);
        output(0); output(1); ack();
        strictEqual(sink.stats.commits, 1);

        // A short native processing pause queues twelve captures. We have
        // one whole new capture to catch up to, then one isolated dirty row.
        const before = socket.sent.length;
        for (let source = 1; source <= 12; source++) {
            submit(2 * source, source, 0);
            submit(2 * source + 1, source, 1);
        }
        advance(125);
        submit(26, 13, 0); submit(27, 13, 1);
        strictEqual(sink.stats.catchUps, 1);
        submit(28, 14, 1);
        for (let i = before; i < socket.sent.length; i++) {
            const packet = socket.sent[i];
            if (packet.byteLength !== 9) continue;
            const wire = new DataView(packet.buffer).getFloat64(0);
            if (wire < 0) receipt(-wire - 1, 1);
            else if (wire < 26) output(wire);
            else receipt(wire, 0);
        }
        // A reordered native output arrives before the whole catch-up
        // capture, and all paint timers run before the delayed commit ACK.
        output(28); output(26); output(27);
        advance(40);
        deepStrictEqual(sink._gpuAcks.map(({source,stripes}) => [source,stripes]), [[13,[0,1]]]);
        strictEqual(sink._bufferedStripes, 1);
        ack();
        deepStrictEqual(sink._gpuAcks.map(({source,stripes}) => [source,stripes]), [[14,[1]]]);
        strictEqual(sink._bufferedStripes, 0);
        ack();
        strictEqual(sink.stats.commits, 3);
        deepStrictEqual(errors, []);
    } finally { sink.close(); }
});

function avcPush(sink, don, stripe, frame, data, key = true) {
    sink.push({ don, stripe, frame, key, data: Buffer.from(data, 'hex'), codec: 'h264' });
}

it('uses a warmed AVC GPU socket only at the negotiated size and leaves HEVC fallback independent', t => {
    const {browser, web, native} = decoderBrowser();
    browser.location = new URL(browser.location.href);
    browser.window.perchDeskNativePresentation = true;
    const errors = [];
    for (const match of [true,false]) {
        const socket = new browser.WebSocket();
        socket.url = 'ws://127.0.0.1/viewer/avc-gpu?gpu=1&width=' + (match ? 16 : 32) + '&height=64&stripes=4';
        socket.bufferedAmount = 0;
        const {sink} = raster(t,16,64,4,browser,{preparedNative:socket,allowNativeAvc:false,
            onError:(reason,kind) => errors.push([reason,kind])});
        try {
            sink._decoder = null;
            sink._watchGpuLayout = () => {};
            avcPush(sink, 1, 0, 100, AVC_PARAMS + IDR);
            if (match) {
                strictEqual(sink.stats.renderer,'D3D11 NV12');
                strictEqual(sink.stats.decoder,'NVDEC');
                strictEqual(web.length,0);
                strictEqual(native.length,1);
                socket.onclose({code:1011,reason:'unsupported native video CICP'});
                strictEqual(sink.holding,true);
                strictEqual(errors.length,1);
                strictEqual(errors[0][1],'presentation');
                strictEqual(VideoSink.nativePresentationAllowed(sink._target),true);
            } else {
                strictEqual(socket.closed,true);
                strictEqual(sink.stats.decoder,'WebCodecs');
                strictEqual(web[0].chunks.length,1);
                strictEqual(native.length,1);
            }
        } finally { sink.close(); }
    }
});

it('recovers from a rejected opening group only at a complete independent AVC picture', t => {
    const { browser, web, native } = decoderBrowser();
    const errors = [];
    let refreshes = 0;
    const { sink, drawnRows } = raster(t, 16, 64, 4, browser, {
        waitForFullPicture: true,
        allowNativeAvc: false,
        requestAvcRefresh: () => { refreshes++; return true; },
        onError: reason => errors.push(reason),
    });
    try {
        sink._decoder = null;
        avcPush(sink, 1, 0, 100, AVC_PARAMS + IDR);
        avcPush(sink, 2, 1, 100, AVC_PARAMS + NON_IDR);
        web[0].callbacks.error(new Error('rejected opening group'));
        strictEqual(refreshes, 1);
        strictEqual(sink.awaitingAvcIdr, true);
        strictEqual(sink.holding, false);
        strictEqual(web[0].state, 'closed');
        strictEqual(sink.backlog, 0);
        const stale = decoded(1, 16, 0, 16, 16);
        web[0].callbacks.output(stale);
        strictEqual(stale.closed, 1);
        avcPush(sink, 3, 2, 100, PREDICTED, false);
        avcPush(sink, 4, 3, 100, AVC_PARAMS + NON_IDR);
        avcPush(sink, 5, 0, 101, IDR);
        strictEqual(web.length, 1);
        strictEqual(native.length, 0);
        strictEqual(sink.awaitingAvcIdr, true);
        for (let stripe = 0; stripe < 4; stripe++) {
            strictEqual(sink.stats.commits, 0);
            avcPush(sink, 6 + stripe, stripe, 102, AVC_PARAMS + (stripe ? NON_IDR : IDR));
            web[1].callbacks.output(decoded(6 + stripe, 16, stripe * 16, 16, 16));
        }
        deepStrictEqual(drawnRows, Array.from({length:64}, (_, i) => i));
        strictEqual(sink.awaitingAvcIdr, false);
        strictEqual(sink.stats.commits, 1);
        deepStrictEqual(errors, []);
        web[1].callbacks.error(new Error('later decoder failure'));
        strictEqual(refreshes, 1);
        strictEqual(errors.length, 1);
        strictEqual(sink.holding, true);
    } finally { sink.close(); }
});

it('does not loop if a refreshed AVC decoder also rejects its opening picture', t => {
    const { browser, web } = decoderBrowser();
    let refreshes = 0, failures = 0;
    const { sink } = raster(t, 16, 64, 4, browser, {
        allowNativeAvc: false,
        requestAvcRefresh: () => { refreshes++; return true; },
        onError: () => failures++,
    });
    try {
        sink._decoder = null;
        for (let i = 0; i < 2; ++i) {
            avcPush(sink, i, 0, i, AVC_PARAMS + IDR);
            web[i].callbacks.error(new Error('decode error'));
        }
        strictEqual(refreshes, 1);
        strictEqual(failures, 1);
        strictEqual(sink.holding, true);
    } finally { sink.close(); }
});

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

it('waits for an independent AVC picture before creating a decoder during first startup', (t) => {
    const { browser, web, native } = decoderBrowser();
    const { sink } = raster(t, 4, 8, 2, browser, { allowNativeAvc: false, waitForFullPicture: true });
    try {
        sink._decoder = null;
        avcPush(sink, 1, 0, 1, AVC_PARAMS + NON_IDR);
        strictEqual(sink.awaitingAvcIdr, true);
        strictEqual(sink.stats.submitted, 0);
        strictEqual(native.length + web.length, 0);
        avcPush(sink, 2, 1, 1, IDR);
        strictEqual(sink.awaitingAvcIdr, true, 'a new decoder does not yet have the parameter sets');
        avcPush(sink, 3, 0, 2, AVC_PARAMS + IDR);
        strictEqual(sink.awaitingAvcIdr, false);
        strictEqual(sink.stats.decoder, 'WebCodecs');
        deepStrictEqual(web[0].chunks.map(({ timestamp, type }) => [timestamp, type]), [[3, 'key']]);
    } finally {
        sink.close();
    }
});

for (const wasVisible of [false, true]) {
    it('upgrades native AVC atomically when an independent WebCodecs picture follows ' +
       (wasVisible ? 'visible native output' : 'a partial native startup'), (t) => {
        t.mock.timers.enable({ apis: ['setTimeout'] });
        const { browser, web, native } = decoderBrowser();
        const { sink, drawnRows } = raster(t, 4, 8, 2, browser, { waitForFullPicture: true });
        try {
            sink._decoder = null;
            avcPush(sink, 1, 0, 1, AVC_PARAMS + NON_IDR);
            const old = sink._decoder;
            const lateReply = old.socket.onmessage;
            sink._paint(decoded(1, 4, 10, 4, 4));
            if (wasVisible) {
                avcPush(sink, 2, 1, 1, PREDICTED, false);
                sink._paint(decoded(2, 4, 14, 4, 4));
            } else t.mock.timers.tick(60);
            const previous = drawnRows.slice();
            const expectedVisibility = wasVisible ? 'visible' : 'hidden';
            strictEqual(sink._canvas.style.visibility, expectedVisibility);
            avcPush(sink, 3, 0, 2, IDR);
            strictEqual(sink._decoder, old);

            avcPush(sink, 4, 0, 3, AVC_PARAMS + IDR);
            strictEqual(sink.stats.decoder, 'WebCodecs');
            strictEqual(old.socket.closed, true);
            strictEqual(native.at(-1).length, 9 + IDR.length / 2);
            const late = new ArrayBuffer(9);
            new DataView(late).setFloat64(0, 3);
            lateReply({ data: late });
            strictEqual(sink.holding, false);
            deepStrictEqual(web[0].chunks.map(({ timestamp, type }) => [timestamp, type]), [[4, 'key']]);
            web[0].callbacks.output(decoded(4, 4, 30, 5, 5));
            t.mock.timers.tick(60);
            strictEqual(sink._canvas.style.visibility, expectedVisibility);
            if (wasVisible) deepStrictEqual(drawnRows, previous);

            avcPush(sink, 5, 1, 4, PREDICTED, false);
            web[0].callbacks.output(decoded(5, 4, 35, 3, 3));
            t.mock.timers.tick(60);
            strictEqual(sink._canvas.style.visibility, 'visible');
            strictEqual(sink.decoderSwitchPending, false);
            deepStrictEqual(drawnRows, [30, 31, 32, 33, 34, 35, 36, 37]);
        } finally {
            sink.close();
        }
    });
}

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

function nativeSparseFixture(t, blocksSparse = () => false, configureTimers = true) {
    if (configureTimers) t.mock.timers.enable({apis:['setTimeout']});
    let clock = 0, don = 0;
    const {sink, enqueue} = raster(t, 4, 8, 4, {performance:{now:() => clock}},
        {waitForFullPicture:true, blocksSparse});
    const batches = [];
    Object.assign(sink._decoder, {
        nativePresentation:true, holdGpu() {},
        presentGpu(entries) {
            batches.push({source:sink._pendingSource, stripes:entries.map(entry => entry.stripe), clock});
            return true;
        },
    });
    sink._placeGpu = () => {};
    sink._gpuAcks = [];
    const accept = () => {
        const entry = sink._gpuAcks.shift();
        if (entry) sink._picturePresented(entry.source, entry.fullPicture, entry.stripes);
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
    return {sink,batches,accept,paint,submit,wait,train};
}

it('only expedites recent consecutive native single-stripe captures, including the final isolated tail', t => {
    const q = nativeSparseFixture(t);
    try {
        q.train();
        q.paint(4,3);
        q.wait(7);
        deepStrictEqual(q.batches.map(entry => entry.source), [0,1,2,3]);
        q.wait(1);
        deepStrictEqual(q.batches.at(-1), {source:4,stripes:[3],clock:116});
        q.accept();
        q.paint(5,2);
        q.wait(8);
        strictEqual(q.batches.at(-1).source, 4);
        q.wait(28);
        deepStrictEqual(q.batches.at(-1).stripes, [2]);
        q.accept();

        q.wait(150);
        q.paint(6,2);
        q.wait(8);
        strictEqual(q.batches.at(-1).source, 5);
        q.wait(4);
        strictEqual(q.batches.at(-1).source, 6);
    } finally { q.sink.close(); }
});

it('prepares the short timer when a 33ms cadence delivers the next capture before the previous ACK', t => {
    const q = nativeSparseFixture(t);
    try {
        for (let source=1; source<=4; ++source) {
            q.paint(source,3);
            q.accept();
            q.wait(33);
        }
        strictEqual(q.sink._sparseRun.source, 3);
        strictEqual(q.sink._sparseRun.count, 3);
        q.paint(5,3);
        strictEqual(q.batches.at(-1).source, 4);
        q.accept();
        q.wait(7);
        strictEqual(q.batches.at(-1).source, 4);
        q.wait(1);
        deepStrictEqual(q.batches.at(-1), {source:5,stripes:[3],clock:140});
    } finally { q.sink.close(); }
});

for (const blocked of [false, true]) {
    it(`rechecks an expired short wait at the native ACK (unfinished assembly: ${blocked})`, t => {
        let now = 0, don = 0, waiting = false;
        const sockets = [], commits = [], errors = [];
        t.mock.timers.enable({apis:['setTimeout']});
        class Socket {
            static OPEN = 1;
            static CONNECTING = 0;
            readyState = 1;
            constructor() { sockets.push(this); }
            close() { this.readyState = 3; }
            receive(data) { this.onmessage({data}); }
            send(message) {
                const bytes = message instanceof ArrayBuffer ? new Uint8Array(message) : message;
                if (bytes[0] === 255 && bytes[1] === 0) commits.push(now);
            }
        }
        const {sink} = raster(t, 32, 48, 4, {
            performance:{now:() => now},
            window:{ipc:{}, perchDeskNativePresentation:true, innerWidth:32, innerHeight:48, devicePixelRatio:1,
                addEventListener(){}, removeEventListener(){}},
            location:new URL('http://127.0.0.1:8199/viewer/ard.html'), WebSocket:Socket,
            getComputedStyle:element => ({display:'block', visibility:'visible', opacity:'1', ...element.style}),
        }, {waitForFullPicture:true, blocksSparse:source => waiting && source === 6,
            onError:reason => errors.push(reason)});
        document.hidden = false;
        document.querySelector = () => null;
        document.querySelectorAll = () => [];
        sink._target.getBoundingClientRect = () => ({left:0, top:0, width:32, height:48});
        sink._watchGpuLayout = () => {};
        sink._decoder = sink._configureNative(NativeHevc);
        const ws = sockets[0];
        const wait = ms => { now += ms; t.mock.timers.tick(ms); };
        const ack = () => ws.receive(Uint8Array.of(255, 0).buffer);
        const paint = (source, stripe) => {
            const id = don++;
            sink.push({don:id, frame:source, stripe, data:Uint8Array.of(1)});
            const header = new DataView(new ArrayBuffer(16));
            header.setFloat64(0, id);
            header.setUint16(8, 32);
            header.setUint16(10, 12);
            new Uint8Array(header.buffer, 12).set([12, 13, 1, 1]);
            ws.receive(header.buffer);
        };
        try {
            ws.receive('ready');
            for (let source = 0; source < 2; ++source) {
                for (let stripe = 0; stripe < 3; ++stripe) {
                    paint(source, stripe);
                    wait(4);
                }
                strictEqual(commits.length, source);
                paint(source, 3);
                strictEqual(commits.at(-1), now);
                ack();
                if (source === 0) ws.receive(Uint8Array.of(255, 2, 1).buffer);
            }
            strictEqual(sink._fullShown, true);
            for (let source = 2; source <= 4; ++source) {
                paint(source, 3);
                wait(36);
                ack();
            }
            strictEqual(sink._sparseRun.count, 3);
            paint(5, 3);
            wait(8);
            const previous = now;
            strictEqual(commits.at(-1), previous);
            wait(7);
            waiting = blocked;
            paint(6, 3);
            const tail = now;
            wait(8);
            strictEqual(commits.at(-1), previous);
            wait(2);
            ack();
            strictEqual(commits.at(-1), blocked ? previous : tail + 10);
            const count = commits.length;
            wait(26);
            strictEqual(commits.length, count);
            if (blocked) {
                waiting = false;
                sink.assemblyProgress();
                strictEqual(commits.at(-1), tail + 36);
            }
            deepStrictEqual(errors, []);
        } finally { sink.close(); }
    });
}

it('a trained stripe waits for a new region and for reordered full-capture output', t => {
    const q = nativeSparseFixture(t);
    try {
        q.train();
        q.paint(4,3);
        q.wait(4);
        q.paint(4,0);
        q.wait(4);
        strictEqual(q.batches.at(-1).source, 3);
        q.wait(4);
        deepStrictEqual(q.batches.at(-1), {source:4,stripes:[3,0],clock:120});
        q.accept();
        deepStrictEqual(q.sink._sparseRun, null);
        for (let source=5; source<=7; ++source) {
            q.paint(source,3);
            q.wait(36);
            q.accept();
        }
        const output = [0,1,2,3].map(stripe => q.submit(8,stripe));
        output[3]();
        q.wait(37);
        output[1](); output[0]();
        strictEqual(q.batches.at(-1).source, 7);
        output[2]();
        deepStrictEqual(q.batches.filter(entry => entry.source === 8).map(entry => entry.stripes), [[3,1,0,2]]);
    } finally { q.sink.close(); }
});

it('a trained capture cannot bypass an assembler gap, and a held session cancels the fast timer', t => {
    let debt = null;
    const checks = [];
    const q = nativeSparseFixture(t, (source, strict = false) => {
        checks.push([source,strict]);
        return debt === 'gap' || (strict && debt === 'future');
    });
    try {
        q.train();
        q.paint(4,3);
        debt = 'future';
        q.wait(8);
        strictEqual(q.batches.at(-1).source, 3);
        deepStrictEqual(checks.at(-1), [4,true]);
        q.wait(4);
        strictEqual(q.batches.at(-1).source, 4);
        deepStrictEqual(checks.at(-1), [4,false]);
        q.accept();

        // A proven missing DON must block even the original sparse deadline.
        q.paint(5,3);
        debt = 'gap';
        q.wait(40);
        strictEqual(q.batches.at(-1).source, 4);
        q.sink.holdPicture();
        debt = null;
        q.sink.assemblyProgress();
        q.wait(100);
        strictEqual(q.batches.at(-1).source, 4);
        strictEqual(q.sink._sparseRun, null);
        strictEqual(q.sink._captures.size, 0);
    } finally { q.sink.close(); }
});

it('a later submitted stripe preserves the normal deadline until its decoder output arrives', t => {
    const q = nativeSparseFixture(t);
    try {
        q.train();
        q.paint(4,3);
        const laterOutput = q.submit(5,0);
        q.wait(8);
        strictEqual(q.batches.at(-1).source, 3);
        q.wait(4);
        deepStrictEqual(q.batches.at(-1), {source:4,stripes:[3],clock:120});
        q.accept();
        laterOutput();
        q.wait(36);
        deepStrictEqual(q.batches.at(-1).stripes, [0]);
    } finally { q.sink.close(); }
});

it('a replacement starts untrained and cannot pick up the held session’s pending timer', t => {
    const old = nativeSparseFixture(t);
    old.train();
    old.paint(4,3);
    old.sink.holdPicture();
    const replacement = nativeSparseFixture(t, undefined, false);
    try {
        replacement.paint(1,3);
        replacement.wait(8);
        strictEqual(old.batches.at(-1).source, 3);
        strictEqual(replacement.batches.at(-1).source, 0);
        replacement.wait(28);
        strictEqual(replacement.batches.at(-1).source, 1);
    } finally {
        replacement.sink.close();
        old.sink.close();
    }
});

it('a late second submission of one capture cannot count toward the same-stripe run', t => {
    const q = nativeSparseFixture(t);
    try {
        q.train();
        q.paint(4,3); q.wait(8); q.accept();
        q.paint(4,0); q.wait(36); q.accept();
        strictEqual(q.sink._sparseRun, null);
        q.paint(5,0); q.wait(36); q.accept();
        q.paint(6,0); q.wait(36); q.accept();
        q.paint(7,0); q.wait(8);
        strictEqual(q.batches.at(-1).source, 6);
        q.wait(4); q.accept();
        strictEqual(q.batches.at(-1).source, 7);
    } finally { q.sink.close(); }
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

for (const missing of ['one fragment', 'one whole access unit']) {
    it(`keeps the last desktop when a four-stripe capture loses ${missing} before decode`, (t) => {
        t.mock.timers.enable({ apis: ['setTimeout'] });
        const baseSsrc = 0x5a000010;
        let now = 0;
        const { sink, drawnRows } = raster(t, 4, 8, 4, { performance: { now: () => now } },
            { blocksSparse: frame => assembler.blocksSparse(frame), waitForFullPicture: true });
        const stalls = [], outputs = [];
        const assembler = new VideoAssembler({ baseSsrc, stripes:4, allowResync:false,
            onPicture(picture) {
                sink.push(picture);
                const frame = decoded(picture.don, 4, (picture.frame - 7391) * 20 + picture.stripe * 2, 2, 2);
                outputs.push(frame);
                sink._paint(frame);
            },
            onStall(gap) { stalls.push(gap); sink.holdPicture(); },
            onAssemblyProgress: () => sink.assemblyProgress(),
        });
        const advance = ms => { now += ms; t.mock.timers.tick(ms); };
        function rtp(don, stripe, frame, fragment) {
            const nal = don === 3823 ? 20 : 1;
            const donBytes = [(don >> 8) & 255, don & 255];
            const payload = fragment === undefined ? [nal << 1, 1, ...donBytes, 0xab] :
                [49 << 1, 1, nal | fragment, ...donBytes, 0xab];
            assembler.push({ssrc:baseSsrc + stripe, seq:fragment === 0x40 ? 1 : 0,
                extension:Uint8Array.of(0x93,0x11,0,1,0,fragment === undefined ? 1 : 2,frame >> 8,frame & 255),
                payload:Uint8Array.from(payload)}, now);
        }
        try {
            // Complete base, then a genuine isolated update after idle.
            for (let stripe = 0; stripe < 4; stripe++) rtp(3823 + stripe, stripe, 7391);
            strictEqual(sink._fullShown, true);
            advance(100);
            rtp(3827, 0, 7392);
            advance(15);
            const last = [20, 21, 2, 3, 4, 5, 6, 7];
            deepStrictEqual(drawnRows, last);
            strictEqual(sink.stats.commits, 2);

            // Apple capture 7393 has decoded its first two stripes. Stripe
            // 2 was seen in the assembler, or only proved by the later DON.
            rtp(3828, 0, 7393);
            rtp(3829, 1, 7393);
            if (missing === 'one fragment') rtp(3830, 2, 7393, 0x80);
            else rtp(3831, 3, 7393);
            advance(40);
            deepStrictEqual(drawnRows, last);
            strictEqual(sink.stats.commits, 2);

            if (missing === 'one fragment') {
                advance(1001);
                assembler.tick(now);
                deepStrictEqual(stalls, [{expectedDon:3830, buffered:1}]);
                deepStrictEqual(drawnRows, last);
                strictEqual(outputs.every(frame => frame.closed === 1), true);
            } else {
                // Reordering, rather than permanent loss. All four update
                // immediately on receipt of the missing DON.
                rtp(3830, 2, 7393);
                deepStrictEqual(drawnRows, [40, 41, 42, 43, 44, 45, 46, 47]);
                strictEqual(sink.stats.commits, 3);
                deepStrictEqual(stalls, []);
            }
        } finally { sink.close(); }
    });
}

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
    const { sink, drawnRows, enqueue } = raster(t, 4, 4, 2, {}, { blocksSparse: () => true });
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
        sink._paint(frames[1]);
        deepStrictEqual(drawnRows, [10, 11, 2, 3]);
        sink._paint(frames[0]);
        strictEqual(frames[0].closed, 1);
        deepStrictEqual(drawnRows, [10, 11, 2, 3]);
        strictEqual(sink.stats.commits, 1);
        deepStrictEqual(frames.map(frame => frame.closed), [1, 1, 1]);
    } finally { sink.close(); }
});

it('adds native HEVC only after the probe and waits for one complete first capture', async t => {
    const sockets = [];
    class WebSocket {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 1;
        bounded = [];
        bufferedAmount = 0;
        constructor(url) {
            sockets.push(this);
            if (url.search === '?probe') setImmediate(() => this.onmessage?.({data: 'ready'}));
        }
        send(data) { this.bounded.push(data); }
        close() { this.readyState = 3; }
    }
    class VideoDecoder {
        static async isConfigSupported({codec}) { return {supported: codec.startsWith('avc1.')}; }
        constructor({error}) { this.error = error; this.state = 'configured'; }
        configure() {}
        decode() {}
        close() { this.state = 'closed'; }
    }
    class VideoFrame {
        constructor(bytes, {format, codedWidth, codedHeight, timestamp}) {
            Object.assign(this, decoded(timestamp, codedWidth, 0, codedHeight, codedHeight));
            this.format = format;
            this.rows = Array.from({length: codedHeight}, (_, y) => bytes[y * codedWidth]);
        }
    }
    const { sink, drawnRows } = raster(t, 4, 8, 4, {
        window: { ipc: {}, addEventListener() {}, removeEventListener() {} }, WebSocket, VideoDecoder, VideoFrame,
        location: new URL('http://127.0.0.1/ard.html'),
    });
    const errors = [];
    sink._onError = error => errors.push(error);
    let firstPictureRows;
    sink._onFirstPicture = () => { firstPictureRows = drawnRows.slice(); };
    const data = Uint8Array.of(0, 0, 1, 0x26, 1, 65);
    const enqueue = (don, stripe, frame) => sink.push({don, stripe, frame, key: don === 0, data});
    const output = (don, value) => {
        const bytes = new ArrayBuffer(40);
        const view = new DataView(bytes);
        view.setFloat64(0, don);
        view.setUint16(8, 4);
        view.setUint16(10, 2);
        new Uint8Array(bytes, 12, 4).fill(1);
        new Uint8Array(bytes, 16).fill(value);
        sockets[1].onmessage({data:bytes});
    };
    try {
        deepStrictEqual(await VideoSink.supportedCodecs({allowNativeHevc:false}), ['h264']);
        deepStrictEqual(await VideoSink.supportedCodecs(), ['h264', 'hevc']);
        t.mock.timers.enable({ apis: ['setTimeout'] });
        sink._decoder = null;
        enqueue(0, 0, 1);
        strictEqual(sink.stats.decoder, 'NVDEC');
        sockets[1].onmessage({data:'ready'});
        output(0, 10);
        t.mock.timers.tick(80);
        strictEqual(sink.stats.commits, 0);
        strictEqual(sink._canvas.style.visibility, 'hidden');

        for (let stripe = 0; stripe < 4; stripe++) enqueue(stripe + 1, stripe, 2);
        enqueue(5, 1, 3);
        const parsed = new DataView(new ArrayBuffer(9));
        parsed.setFloat64(0, 1);
        sockets[1].onmessage({data:parsed.buffer});
        output(5, 31);
        for (const stripe of [3, 1, 0]) output(stripe + 1, 20 + stripe);
        t.mock.timers.tick(80);
        strictEqual(sink.stats.commits, 0);
        output(3, 22);
        deepStrictEqual(firstPictureRows, [20, 20, 21, 21, 22, 22, 23, 23]);
        strictEqual(sink.stats.commits, 2);
        deepStrictEqual(drawnRows, [20, 20, 31, 31, 22, 22, 23, 23]);

        enqueue(6, 1, 4);
        output(6, 41);
        t.mock.timers.tick(40);
        strictEqual(sink.stats.commits, 3);
        deepStrictEqual(drawnRows, [20, 20, 41, 41, 22, 22, 23, 23]);
        deepStrictEqual(errors, []);

        sockets[1].onclose({code:1011, reason:'invalid NVDEC geometry'});
        deepStrictEqual(errors, ['NVDEC: invalid NVDEC geometry']);
        const options = {target: sink._target, width:4, height:8, stripes:4, onError:error => errors.push(error)};
        const fallback = new VideoSink(options);
        const next = new VideoSink(options);
        const firstPicture = {don:0, stripe:0, frame:1, key:true, data};
        try {
            fallback.push(firstPicture);
            strictEqual(fallback.stats.decoder, 'WebCodecs');
            fallback._decoder.error(new Error('Unsupported configuration'));
            deepStrictEqual(errors, [
                'NVDEC: invalid NVDEC geometry',
                'NVDEC: invalid NVDEC geometry (WebCodecs fallback: decoder: Unsupported configuration)',
            ]);
            next.push(firstPicture);
            strictEqual(next.stats.decoder, 'NVDEC');
        } finally {
            fallback.close();
            next.close();
        }
    } finally {
        sink.close();
        await VideoSink.supportedCodecs({allowNativeHevc:false});
    }
});

it('qualifies Windows hardware HEVC for Auto with one native probe and a tiny planar canvas', async t => {
    let capable = true, platform = 'Windows', textureLimit = 8192, layers = 256, rawHevc = false;
    let created = 0, released = 0;
    const gl = {
        MAX_TEXTURE_SIZE: 1, MAX_ARRAY_TEXTURE_LAYERS: 2,
        getParameter(key) { return key === 1 ? textureLimit : layers; },
        getExtension() { return { loseContext() { released++; } }; },
    };
    const env = {
        navigator: {get userAgentData() { return {platform}; }},
        location: new URL('http://127.0.0.1:53200/session/ard.html'),
        window: {ipc:{}, matchMedia:() => ({matches:true})},
        chrome: {webview:{addEventListener() {},releaseBuffer() {}}},
        document: {createElement() {
            created++;
            return {width:0, height:0, getContext(kind, options) {
                strictEqual(kind, 'webgl2');
                strictEqual(options.failIfMajorPerformanceCaveat, true);
                deepStrictEqual([this.width, this.height], [16,16]);
                return gl;
            }};
        }},
        VideoDecoder: class {
            static async isConfigSupported({codec}) { return {supported: codec.startsWith('avc1.') || rawHevc}; }
        },
    };
    for (const [key, value] of Object.entries(env)) {
        const before = Object.getOwnPropertyDescriptor(globalThis,key);
        Object.defineProperty(globalThis,key,{configurable:true,value});
        t.after(() => before ? Object.defineProperty(globalThis,key,before) : delete globalThis[key]);
    }
    const hardware = t.mock.method(NativeHevc, 'isSupported', async () => capable);
    const planar = t.mock.method(HevcPlanarRenderer, 'create', (_canvas, options) => {
        deepStrictEqual(options, {width:16,height:16,stripes:4,colorSpace:'display-p3'});
        return {close() {}};
    });
    try {
        deepStrictEqual(await VideoSink.codecCapabilities(), {codecs:['h264','hevc'],preferNativeHevc:true});
        strictEqual(hardware.mock.callCount(),1);
        strictEqual(planar.mock.callCount(),1);
        strictEqual(released,1);
        // Ordinary browser can retain its own HEVC without becoming preferred.
        capable=false;
        rawHevc=true;
        deepStrictEqual(await VideoSink.codecCapabilities(), {codecs:['h264','hevc'],preferNativeHevc:false});
        capable=true;
        platform='macOS';
        deepStrictEqual(await VideoSink.codecCapabilities(), {codecs:['h264','hevc'],preferNativeHevc:false});
        platform='Windows';
        env.chrome.webview.releaseBuffer=undefined;
        deepStrictEqual(await VideoSink.codecCapabilities(), {codecs:['h264','hevc'],preferNativeHevc:false});
        strictEqual(created,1);
        env.chrome.webview.releaseBuffer=()=>{};
        textureLimit=2048;
        strictEqual((await VideoSink.codecCapabilities()).preferNativeHevc,false);
        textureLimit=8192;
        layers=4;
        strictEqual((await VideoSink.codecCapabilities()).preferNativeHevc,false);
        strictEqual(planar.mock.callCount(),1);
        strictEqual(released,3);
        strictEqual(hardware.mock.callCount(),6);
    } finally { await VideoSink.supportedCodecs({allowNativeHevc:false}); }
});

it('an explicit AVC session never waits for HEVC or repeats a successful hardware probe', async t => {
    const probes = [];
    let support = 'yes';
    const decoder = {
        async isConfigSupported({codec, hardwareAcceleration}) {
            probes.push([codec.startsWith('avc1.'), hardwareAcceleration]);
            if (support === 'reject' && hardwareAcceleration === 'prefer-hardware') throw new Error();
            return {supported: support === 'yes' || hardwareAcceleration === 'no-preference'};
        },
    };
    const old = Object.getOwnPropertyDescriptor(globalThis, 'VideoDecoder');
    Object.defineProperty(globalThis, 'VideoDecoder', {configurable:true, value:decoder});
    t.after(() => old ? Object.defineProperty(globalThis, 'VideoDecoder', old) : delete globalThis.VideoDecoder);
    const result = {codecs:['h264'], preferNativeHevc:false};
    deepStrictEqual(await VideoSink.codecCapabilities({avcOnly:true}), result);
    deepStrictEqual(probes.splice(0), [[true,'prefer-hardware']]);
    for (support of ['no','reject']) {
        deepStrictEqual(await VideoSink.codecCapabilities({avcOnly:true}), result);
        deepStrictEqual(probes.splice(0), [[true,'prefer-hardware'],[true,'no-preference']]);
    }
});

function trainFullCaptures(q) {
    for (let source = 1; source <= 6; ++source) {
        for (let stripe = 0; stripe < 4; ++stripe) q.paint(source,stripe);
        q.accept();
        q.wait(16);
    }
}

it('keeps a native AVC desktop intact when the final stripe starts after the adaptive deadline', t => {
    const q = nativeSparseFixture(t);
    try {
        q.sink._gpuAvc = true;
        for (let source = 1; source <= 6; ++source) {
            for (let stripe = 0; stripe < 4; ++stripe) {
                q.paint(source, stripe);
                q.wait(4);
            }
            q.accept();
        }
        // Measured on a 4K Mac. The first three stripes finished in 8 ms.
        // The fourth did not reach the assembler until after the 19 ms probe.
        q.sink.noteInput();
        q.paint(7, 0);
        q.wait(4);
        q.paint(7, 1);
        q.wait(4);
        q.paint(7, 2);
        q.wait(11);
        strictEqual(q.batches.at(-1).source, 6);
        q.wait(2);
        q.paint(7, 3);
        const last = q.batches.filter(entry => entry.source === 7);
        strictEqual(last.length, 1);
        deepStrictEqual(last[0].stripes, [0, 1, 2, 3]);
        q.accept();
        // An idle gap alone is not sufficient evidence for a partial update.
        q.wait(80);
        q.paint(8, 0);
        q.wait(13);
        strictEqual(q.batches.at(-1).source, 7);
        for (const stripe of [1, 2, 3]) q.paint(8, stripe);
        deepStrictEqual(q.batches.at(-1).stripes, [0, 1, 2, 3]);
    } finally { q.sink.close(); }
});

it('still presents a genuine native AVC tail and expedites its repeated regions', t => {
    const q = nativeSparseFixture(t);
    try {
        q.sink._gpuAvc = true;
        trainFullCaptures(q);
        q.paint(7, 0);
        q.paint(7, 3);
        q.wait(35);
        strictEqual(q.batches.at(-1).source, 6);
        q.wait(1);
        deepStrictEqual(q.batches.at(-1).stripes, [0, 3]);
        q.accept();
        for (const source of [8, 9]) {
            q.paint(source, 0);
            q.paint(source, 3);
            q.wait(16);
            strictEqual(q.batches.at(-1).source, source);
            q.accept();
        }
        q.sink.noteInput();
        q.paint(10, 0);
        q.paint(10, 3);
        q.wait(4);
        strictEqual(q.batches.at(-1).source, 10);
        strictEqual(q.sink.stats.inputWaits, 1);
    } finally { q.sink.close(); }
});

for (const avc of [false, true]) {
    it(`does not mix two scrolling desktops when a native ${avc ? 'AVC' : 'HEVC'} tail pauses on the wire`, t => {
        const q = nativeSparseFixture(t);
        try {
            q.sink._gpuAvc = avc;
            trainFullCaptures(q);
            for (const prefix of [1, 2, 3]) {
                const source = 6 + prefix;
                q.sink.noteInput();
                for (let i = 0; i < prefix; ++i) q.paint(source, i);
                q.wait(24);
                q.wait(62);
                strictEqual(q.batches.at(-1).source, source - 1);
                for (let i = prefix; i < 4; ++i) q.paint(source, i);
                deepStrictEqual(q.batches.at(-1).stripes, [0, 1, 2, 3]);
                strictEqual(q.batches.at(-1).source, source);
                q.accept();
                q.wait(4);
            }
        } finally { q.sink.close(); }
    });
}

it('bounds a lone top region and wakes it immediately on a later capture', t => {
    const q = nativeSparseFixture(t);
    try {
        trainFullCaptures(q);
        q.paint(7, 0);
        q.wait(42);
        strictEqual(q.batches.at(-1).source, 6);
        q.paint(8, 0);
        strictEqual(q.batches.at(-1).source, 7);
        q.accept();
        for (let i = 1; i < 4; ++i) q.paint(8, i);
        q.accept();
        q.paint(9, 0);
        q.paint(9, 1);
        q.wait(119);
        strictEqual(q.batches.at(-1).source, 8);
        q.wait(1);
        strictEqual(q.batches.at(-1).source, 9);
        deepStrictEqual(q.batches.at(-1).stripes, [0, 1]);
    } finally { q.sink.close(); }
});

for (const gap of [21, 86]) {
    it(`keeps both disjoint regions together across a ${gap} ms delay`, t => {
        const q = nativeSparseFixture(t);
        try {
            trainFullCaptures(q);
            for (const source of [7, 8, 9]) {
                q.paint(source, 0);
                q.paint(source, 2);
                q.wait(16);
                q.accept();
            }
            q.sink.noteInput();
            q.paint(10, 0);
            q.wait(6);
            q.wait(11);
            strictEqual(q.batches.at(-1).source, 9);
            q.wait(gap - 17);
            strictEqual(q.batches.at(-1).source, 9);
            q.paint(10, 2);
            q.wait(Math.max(0, 36 - gap));
            strictEqual(q.batches.at(-1).source, 10);
            deepStrictEqual(q.batches.at(-1).stripes, [0, 2]);
        } finally { q.sink.close(); }
    });
}

it('does not extend a new region or reset the tail deadline as each stripe arrives', t => {
    const q = nativeSparseFixture(t);
    try {
        trainFullCaptures(q);
        q.paint(7, 0);
        q.wait(41);
        q.paint(7, 1);
        q.wait(43);
        q.paint(7, 2);
        q.wait(35);
        strictEqual(q.batches.at(-1).source, 6);
        q.wait(1);
        deepStrictEqual(q.batches.at(-1).stripes, [0, 1, 2]);
        q.accept();
        for (const source of [8, 9]) {
            q.paint(source, 0);
            q.paint(source, 2);
            q.wait(36);
            q.accept();
        }
        q.paint(10, 1);
        q.wait(36);
        strictEqual(q.batches.at(-1).source, 10);
        deepStrictEqual(q.batches.at(-1).stripes, [1]);
    } finally { q.sink.close(); }
});

it('recognizes a recurring 10 Hz pattern but does not delay the first input after a pause', t => {
    const q = nativeSparseFixture(t);
    try {
        trainFullCaptures(q);
        for (const source of [7, 8, 9]) {
            q.paint(source, 0);
            q.paint(source, 2);
            q.wait(16);
            q.accept();
            q.wait(84);
        }
        q.sink.noteInput();
        q.paint(10, 0);
        q.wait(24);
        strictEqual(q.batches.at(-1).source, 9);
        q.paint(10, 2);
        deepStrictEqual(q.batches.at(-1).stripes, [0, 2]);
        strictEqual(q.batches.at(-1).source, 10);
        q.accept();
        q.wait(250);
        q.sink.noteInput();
        q.paint(11, 0);
        q.wait(12);
        strictEqual(q.batches.at(-1).source, 11);
    } finally { q.sink.close(); }
});

it('shortens a stable native multi-region tail after checking all submitted stripes', t => {
    const q = nativeSparseFixture(t);
    try {
        trainFullCaptures(q);
        q.paint(7,2);
        q.wait(5);
        q.paint(7,3);
        q.wait(10);
        strictEqual(q.batches.at(-1).source, 6);
        q.wait(1);
        deepStrictEqual(q.batches.at(-1).stripes,[2,3]);
        strictEqual(q.sink.stats.adaptiveWaits,1);
        q.accept();
        q.wait(50);
        q.paint(8,0);
        q.wait(8);
        strictEqual(q.batches.at(-1).source, 8);
    } finally { q.sink.close(); }
});

it('reserves the next check before the previous ACK but never overtakes it', t => {
    const q = nativeSparseFixture(t);
    try {
        trainFullCaptures(q);
        q.paint(7,0);
        q.wait(9);
        q.paint(8,1);
        strictEqual(q.batches.at(-1).source,7);
        q.wait(16);
        strictEqual(q.batches.at(-1).source,7);
        q.accept();
        q.wait(20);
        strictEqual(q.batches.at(-1).source,8);
        q.accept();
        q.paint(9,2);
        q.wait(5);
        q.paint(10,1);
        q.accept();
        q.wait(16);
        strictEqual(q.batches.at(-1).source,10);
    } finally { q.sink.close(); }
});

it('reverts to the original deadline on assembler debt, packet gaps or a late stripe', t => {
    let future = true;
    const q = nativeSparseFixture(t, (_, strict) => future && strict);
    try {
        trainFullCaptures(q);
        q.paint(7,0);
        q.wait(16);
        strictEqual(q.batches.at(-1).source,6);
        future = false;
        q.wait(20);
        q.accept();
        q.wait(10);
        q.paint(8,0);
        q.sink.guardSparse();
        q.wait(8);
        strictEqual(q.batches.at(-1).source,7);
        q.wait(4);
        q.accept();
        q.paint(9,2);
        q.wait(15);
        q.paint(9,3);
        q.wait(1);
        strictEqual(q.batches.at(-1).source,8);
        q.wait(20);
        deepStrictEqual(q.batches.at(-1).stripes,[2,3]);
    } finally { q.sink.close(); }
});

it('input accelerates a repeated partial capture without showing an incomplete region', t => {
    const q = nativeSparseFixture(t);
    try {
        trainFullCaptures(q);
        for (const source of [7,8]) {
            q.paint(source,0);
            q.paint(source,3);
            q.wait(16);
            q.accept();
        }
        q.sink.noteInput();
        q.paint(9,0);
        q.wait(7);
        strictEqual(q.batches.at(-1).source,8);
        q.paint(9,3);
        q.wait(9);
        q.accept();
        deepStrictEqual(q.batches.at(-1).stripes,[0,3]);
        q.paint(10,0);
        q.paint(10,3);
        q.wait(12);
        strictEqual(q.batches.at(-1).source,10);
        strictEqual(q.sink.stats.inputWaits,1);
        q.accept();
        q.wait(150);
        q.paint(11,0);
        q.paint(11,3);
        q.wait(6);
        strictEqual(q.batches.at(-1).source,10);
        q.wait(2);
        strictEqual(q.batches.at(-1).source,11);
    } finally { q.sink.close(); }
});

it('can present a trained multi-stripe input sooner only after all expected regions arrive', t => {
    const q = nativeSparseFixture(t, () => false);
    try {
        trainFullCaptures(q);
        for (const source of [7,8,9]) {
            q.paint(source,0);
            q.paint(source,3);
            q.wait(16);
            q.accept();
        }
        q.sink.noteInput();
        q.paint(10,0);
        q.paint(10,3);
        q.wait(3);
        strictEqual(q.batches.at(-1).source,9);
        q.wait(1);
        strictEqual(q.batches.at(-1).source,10);
        q.accept();
        q.paint(11,0);
        q.wait(5);
        strictEqual(q.batches.at(-1).source,10);
        q.paint(11,2);
        q.paint(11,3);
        q.wait(11);
        deepStrictEqual(q.batches.at(-1).stripes,[0,2,3]);
        strictEqual(q.sink.stats.inputWaits,1);
    } finally { q.sink.close(); }
});

it('a gap or a new input cannot override sparse assembly and presentation barriers', t => {
    let debt = false;
    const q = nativeSparseFixture(t, () => debt);
    try {
        trainFullCaptures(q);
        for (const source of [7,8]) {
            q.paint(source,1);
            q.paint(source,3);
            q.wait(16);
            q.accept();
        }
        debt = true;
        q.sink.noteInput();
        q.paint(9,1);
        q.paint(9,3);
        q.wait(6);
        strictEqual(q.batches.at(-1).source,8);
        debt = false;
        q.sink.guardSparse();
        q.sink.noteInput();
        q.wait(10);
        strictEqual(q.batches.at(-1).source,8);
        q.wait(20);
        strictEqual(q.batches.at(-1).source,9);
        strictEqual(q.sink.stats.inputWaits,undefined);
    } finally { q.sink.close(); }
});

it('expedites repeated AVC canvas updates only with an empty decoder queue', t => {
    t.mock.timers.enable({apis:['setTimeout']});
    let clock = 0, don = 0;
    const {sink, enqueue, drawnRows} = raster(t,4,8,4,{performance:{now:() => clock}},
        {waitForFullPicture:true, blocksSparse:() => false});
    sink._avcWebCodecs = true;
    const wait = ms => { clock += ms; t.mock.timers.tick(ms); };
    const paint = (source, stripe) => {
        enqueue(++don,stripe,source);
        sink._paint(decoded(don,4,source*20 + stripe*2,2,2));
    };
    try {
        for (let source = 0; source <= 6; ++source) {
            for (let stripe = 0; stripe < 4; ++stripe) paint(source,stripe);
            wait(16);
        }
        for (const source of [7,8]) {
            paint(source,0);
            paint(source,3);
            wait(36);
        }
        sink.noteInput();
        paint(9,0);
        paint(9,3);
        wait(6);
        deepStrictEqual(drawnRows,[180,181,122,123,124,125,186,187]);
        strictEqual(sink.stats.inputWaits,1);
        sink._decoder.decodeQueueSize = 1;
        paint(10,0);
        paint(10,3);
        wait(6);
        strictEqual(drawnRows[0],180);
        sink._decoder.decodeQueueSize = 0;
        wait(30);
        strictEqual(drawnRows[0],200);
        strictEqual(sink.stats.inputWaits,1);
    } finally { sink.close(); }
});

it('WebCodecs may take only an explicitly owned full AVC buffer', t => {
    const {sink} = raster(t,4,8,4);
    const sent = [];
    sink._decoder.decode = chunk => sent.push(chunk);
    try {
        const data = Uint8Array.of(0,0,0,1,1,7);
        sink.push({don:1, stripe:0, frame:1, codec:'h264', data});
        sink.push({don:2, stripe:1, frame:1, codec:'h264', data:data.subarray(1)}, true);
        sink.push({don:3, stripe:2, frame:1, codec:'h264', data}, true);
        strictEqual(sent[0].transfer,undefined);
        strictEqual(sent[1].transfer,undefined);
        deepStrictEqual(sent[2].transfer,[data.buffer]);
    } finally { sink.close(); }
});

for (const native of [true, false]) {
    it('wakes a fitted ' + (native ? 'native' : 'AVC') + ' picture immediately on the next commit', t => {
        t.mock.timers.enable({apis:['setTimeout']});
        let callbacks = 0;
        const {sink} = raster(t,4,8,1,{requestAnimationFrame:() => ++callbacks},
            {view:() => ({x:0,y:0,w:4,h:8,fbWidth:4,fbHeight:8,scale:1})});
        sink._avcWebCodecs = !native;
        sink._decoder = {nativePresentation:native, holdGpu(){}, close(){}};
        sink._fullShown = sink._painted = true;
        sink._watch();
        t.mock.timers.tick(100);
        strictEqual(callbacks,1);
        sink._picturePresented(0,true,native ? [0] : undefined);
        strictEqual(callbacks,2);
        sink._watch();
        strictEqual(sink.stats.paintedRefreshes,1);
        sink.close();
        t.mock.timers.tick(200);
        strictEqual(callbacks,2);
    });
}

it('keeps the AVC frame clock active between outputs and releases it only at idle', t => {
    t.mock.timers.enable({apis:['setTimeout']});
    let callbacks = 0;
    const {sink} = raster(t,4,8,4,{requestAnimationFrame:() => ++callbacks},
        {view:() => ({x:0,y:0,w:4,h:8,fbWidth:4,fbHeight:8,scale:1})});
    sink._avcWebCodecs = sink._fullShown = sink._painted = true;
    sink._decoder = {decodeQueueSize:0, close(){}};
    sink._lastOutputAt = performance.now();
    sink._watch();
    strictEqual(callbacks,2);
    sink._lastOutputAt -= 121;
    sink._decoder.decodeQueueSize = 2;
    sink._watch();
    strictEqual(callbacks,3);
    sink._decoder.decodeQueueSize = 0;
    sink._watch();
    t.mock.timers.tick(119);
    strictEqual(callbacks,3);
    t.mock.timers.tick(1);
    strictEqual(callbacks,4);
    sink.close();
});

it('allocates canvas output only when used and releases it after a held picture closes', t => {
    const {sink,enqueue} = raster(t,4,8,1);
    strictEqual(sink._ctx,null);
    enqueue(0,0,0);
    sink._paint(decoded(0,4,0,8,8));
    strictEqual(!!sink._ctx,true);
    sink.holdPicture();
    deepStrictEqual([sink._canvas.width,sink._canvas.height],[4,8]);
    sink.close();
    deepStrictEqual([sink._canvas.width,sink._canvas.height],[0,0]);
    strictEqual(sink._ctx,null);
});
