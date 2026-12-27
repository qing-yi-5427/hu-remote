import { test } from 'node:test';
import { deepEqual, equal, throws } from 'node:assert/strict';
import { registerHooks } from 'node:module';

// Mirror the Android asset overlay and use the production noVNC parser.
const android = new URL('../viewer/', import.meta.url);
const shared = new URL('../../vendor/viewer/', import.meta.url);
registerHooks({
    resolve(specifier, context, next) {
        if (context.parentURL?.startsWith(android.href) && specifier.startsWith('./ard/')) {
            return {url:new URL(specifier, shared).href, shortCircuit:true};
        }
        return next(specifier, context);
    },
});
Object.assign(globalThis, {
    window:globalThis, location:{search:''}, addEventListener() {}, MutationObserver:class {},
    document:{
        documentElement:{}, addEventListener() {}, getElementById() { return null; },
        body:{appendChild(node) { node.parentNode = this; }, removeChild() {}},
        createElement() { return {style:{}, appendChild() {}, offsetWidth:1}; },
    },
});
const {install} = await import('../viewer/android.js');
const {default:RFB} = await import('../../vendor/viewer/noVNC/core/rfb.js');
const {default:Websock} = await import('../../vendor/viewer/noVNC/core/websock.js');
const {default:RawDecoder} = await import('../../vendor/viewer/noVNC/core/decoders/raw.js');

function viewer(t) {
    let time = 0, latest;
    t.mock.method(performance, 'now', () => time);
    window.Hu = {post(kind, value) { if (kind === 'stats') latest = value; }};
    const ui = {connect(rfb) { this.rfb = rfb; }};
    install(ui, false, {});
    return {
        connect:ui.connect,
        at(ms) { time = ms; },
        stats() { window.huCommand('stats'); return latest; },
    };
}

function standard() {
    return Object.assign(new EventTarget(), {
        _rfbConnectionState:'connected', _framebufferUpdate() { return true; },
    });
}

test('only a complete framebuffer update counts, regardless of fragments, rectangles or repaints', t => {
    const {connect, stats} = viewer(t);
    const sock = new Websock();
    sock.init();
    let writes = 0;
    const rfb = Object.assign(Object.create(RFB.prototype), {
        _listeners:new Map(), _rfbConnectionState:'connected', _ardEncryptionEnabled:true,
        _fbWidth:960, _fbHeight:600, _fbDepth:24, _enabledContinuousUpdates:true,
        _FBU:{rects:0, encoding:null}, _decoders:{0:new RawDecoder()}, _sock:sock,
        _display:{pending:() => false, flip() {}, blitImage() { writes++; }},
    });
    sock.on('message', () => rfb._handleMessage());
    const feed = bytes => sock._recvMessage({data:Uint8Array.from(bytes)});
    const rect = [0,0,0,0,0,1,0,1,0,0,0,0, 1,2,3,255];
    connect(rfb);
    feed([0,0]);
    feed([0,2,...rect,...rect.slice(0,15)]);
    equal(writes, 1);
    equal(stats().standardUpdates, 0);
    feed([255]);
    equal(writes, 2);
    rfb._display.flip();
    deepEqual(stats(), {width:960, height:600, codec:'standard', encrypted:true,
        audio:false, reduced:false, standardUpdates:1});
    rfb.dispatchEvent(new Event('disconnect'));
    equal(Object.hasOwn(rfb, '_framebufferUpdate'), false);
});

test('the trailing second counts bursts at fractional boundaries and expires during idle', t => {
    const {connect, at, stats} = viewer(t);
    const rfb = standard();
    connect(rfb);
    at(.125);
    for (let i = 0; i < 100; i++) rfb._framebufferUpdate();
    at(500);
    for (let i = 0; i < 25; i++) rfb._framebufferUpdate();
    at(1000);
    equal(stats().standardUpdates, 125);
    at(1000.125);
    for (let i = 0; i < 600; i++) rfb._framebufferUpdate();
    equal(stats().standardUpdates, 625);
    at(1500);
    equal(stats().standardUpdates, 600);
    at(5000);
    equal(stats().standardUpdates, 0);
});

test('a bounded history omits overflowing windows and resumes with surviving updates', t => {
    const {connect, at, stats} = viewer(t);
    const rfb = standard();
    connect(rfb);
    for (let i = 0; i < 4096; i++) rfb._framebufferUpdate();
    equal(stats().standardUpdates, 4096);
    at(100);
    rfb._framebufferUpdate();
    at(300);
    for (let i = 0; i < 4096; i++) rfb._framebufferUpdate();
    at(1000);
    equal('standardUpdates' in stats(), false);
    at(1100);
    equal(stats().standardUpdates, 4096);
    at(1300);
    equal(stats().standardUpdates, 0);
    rfb._framebufferUpdate();
    equal(stats().standardUpdates, 1);
});

test('replacement, late disconnect and unavailable parsers do not expose stale counts', t => {
    const {connect, stats} = viewer(t);
    const first = standard(), next = standard();
    const original = first._framebufferUpdate;
    connect(first);
    connect(first);
    first._framebufferUpdate();
    equal(stats().standardUpdates, 1);
    connect(next);
    equal(first._framebufferUpdate, original);
    first.dispatchEvent(new Event('disconnect'));
    equal(stats().standardUpdates, 0);
    next._framebufferUpdate();
    equal(stats().standardUpdates, 1);
    next.dispatchEvent(new Event('disconnect'));
    equal('standardUpdates' in stats(), false);
    connect(Object.assign(new EventTarget(), {_rfbConnectionState:'connected'}));
    equal('standardUpdates' in stats(), false);
    const locked = standard();
    Object.defineProperty(locked, '_framebufferUpdate', {writable:false});
    connect(locked);
    equal(locked._framebufferUpdate(), true);
    equal('standardUpdates' in stats(), false);
});

test('high performance reports its own metrics and excludes control-channel updates', t => {
    const {connect, stats} = viewer(t);
    const rfb = standard();
    rfb._ardHp = {
        video:{width:1920, height:1080, codec:'h264'},
        _sink:{stats:{decoder:'MediaCodec', surfaceUpdates:20, surfaceAt:0, surfaceHz:58, surfaceP95Ms:24,
            surfaceLong:2, surfaceIntervals:19}},
        stats:{authFailures:7, pipeline:{ms:500, commits:29, dropped:1, backlog:2},
            network:{video:[{lost:3}]}, videoPackets:400},
    };
    connect(rfb);
    equal(rfb._framebufferUpdate(), true);
    const hp = stats();
    equal('standardUpdates' in hp, false);
    deepEqual([hp.codec,hp.fps,hp.surfaceHz,hp.surfaceP95Ms,hp.drops,hp.backlog,hp.lost,hp.packets],
        ['h264',58,58,24,1,2,3,400]);
    deepEqual([hp.mediaRejected,hp.surfaceLong,hp.surfaceIntervals], [7,2,19]);
    rfb._ardHp.stats.authFailures = 0;
    equal(stats().mediaRejected, 0);
    rfb._ardHp = null;
    equal('mediaRejected' in stats() || 'surfaceIntervals' in stats(), false);
    equal(stats().standardUpdates, 0);
});

test('negotiating HP and stale callback samples never masquerade as measured zeros', t => {
    const {connect, at, stats} = viewer(t);
    const rfb = standard();
    rfb._ardHp = {};
    connect(rfb);
    equal(stats().codec, 'unknown');
    equal('standardUpdates' in stats(), false);
    equal('surfaceHz' in stats(), false);
    equal('mediaRejected' in stats(), false);
    const output = {surfaceUpdates:1, surfaceAt:0, surfaceHz:0, surfaceP95Ms:0};
    rfb._ardHp._sink = {stats:output};
    equal('surfaceP95Ms' in stats(), false);
    output.surfaceUpdates = 10;
    equal(stats().surfaceHz, 0);
    equal(stats().surfaceP95Ms, 0);
    output.surfaceLong = 0;
    output.surfaceIntervals = 9;
    equal(stats().surfaceLong, 0);
    at(1500);
    equal('surfaceLong' in stats() || 'surfaceIntervals' in stats(), false);
    equal('surfaceHz' in stats() || 'surfaceP95Ms' in stats(), false);
});

const {profile} = await import('./media/standard-profile.js');

function motion(t) {
    const {connect, stats} = viewer(t);
    const original = globalThis.ImageData;
    globalThis.ImageData = class {
        constructor(data, width, height) { Object.assign(this, {data, width, height}); }
    };
    t.after(() => {
        if (original) globalThis.ImageData = original;
        else delete globalThis.ImageData;
    });
    const sock = new Websock(), raw = new RawDecoder();
    sock.init();
    const display = {pending:() => false, flip() {}, blitImage() {}, blitCompleteRaw:() => true};
    const rfb = Object.assign(Object.create(RFB.prototype), {
        _listeners:new Map(), _rfbConnectionState:'connected', _ardEncryptionEnabled:true, _rfbAppleARD:true,
        _fbWidth:960, _fbHeight:600, _fbDepth:24, _enabledContinuousUpdates:true,
        _FBU:{rects:0, encoding:null}, _decoders:{0:raw}, _sock:sock, _display:display,
    });
    sock.on('message', () => rfb._handleMessage());
    connect(rfb);
    const packet = Buffer.alloc(16 + 256 * 192 * 4);
    [1, 352, 204, 256, 192].forEach((v, i) => packet.writeUInt16BE(v, 2 + i*2));
    return {rfb, raw, display, stats, packet, feed:(data = packet) => sock._recvMessage({data})};
}

for (const variant of ['A', 'B']) test('WebView profile ' + variant + ' times completed motion tiles only', t => {
    const {rfb, raw, display, stats, packet, feed} = motion(t);
    const {blitComplete} = raw, {flip} = display;
    let tick = 0;
    const timer = profile(rfb, variant, () => tick++);
    feed(); // warmup
    timer.start();
    feed(packet.subarray(0, 850));
    tick += 120;
    feed(packet.subarray(850));
    tick += 20;
    feed();
    tick += 45;
    feed();
    tick += 46;
    feed();
    const mixed = Buffer.concat([packet, packet.subarray(4)]);
    mixed.writeUInt16BE(2, 2);
    feed(mixed);
    const report = timer.stop();
    equal(report.variant, variant);
    equal(report.frames, 4);
    equal(report.direct, variant === 'B' ? 4 : 0);
    equal(report.overflow, false);
    for (const key of ['decode', 'blit', 'flip']) equal(report[key].p99, 1);
    equal(report.submit.max, 4);
    equal(report.beforeDecode.n, 3);
    deepEqual(report.updateGap, {n:3, p50:50, p95:51, p99:51, max:51, ge25:3, over50:1});
    equal(stats().standardUpdates, 6);
    equal(display.flip, flip);
    equal(raw.blitComplete, blitComplete);
    equal(Object.hasOwn(raw, 'decodeRect'), false);
    throws(() => timer.stop());
});

test('WebView profiler rejects other paths and restores on disconnect', t => {
    const {rfb, raw, display} = motion(t);
    const {blitComplete} = raw, {flip} = display;
    throws(() => profile(rfb, 'C'));
    window.Hu.nativeRaw = true;
    throws(() => profile(rfb, 'A'));
    window.Hu.nativeRaw = false;
    rfb._ardHp = {};
    throws(() => profile(rfb, 'B'));
    rfb._ardHp = null;
    const timer = profile(rfb, 'A');
    timer.start();
    rfb.dispatchEvent(new Event('disconnect'));
    equal(raw.blitComplete, blitComplete);
    equal(display.flip, flip);
    throws(() => timer.stop());
});

test('WebView profile includes the nine fixture cells and skips unrelated coordinates', t => {
    const {rfb, packet, feed} = motion(t);
    let tick = 0;
    const timer = profile(rfb, 'B', () => tick++);
    timer.start();
    for (const x of [32, 352, 672, 673]) {
        for (const y of [4, 204, 404, 405]) {
            packet.writeUInt16BE(x, 4);
            packet.writeUInt16BE(y, 6);
            feed();
        }
    }
    const report = timer.stop();
    equal(report.frames, 9);
    equal(report.direct, 9);
});

test('WebView profile caps samples and counts only confirmed front writes', () => {
    const display = {pending:() => false, flip() {}, blitImage() {}, blitCompleteRaw:() => false};
    const raw = {blitComplete() {}, decodeRect() { display.blitCompleteRaw(); return true; }};
    const rfb = Object.assign(new EventTarget(), {
        _rfbConnectionState:'connected', _rfbAppleARD:true, _ardEncryptionEnabled:true,
        _fbWidth:960, _fbHeight:600, _fbDepth:24, _FBU:{totalRects:1}, _decoders:{0:raw}, _display:display,
    });
    const timer = profile(rfb, 'B', () => 0);
    timer.start();
    for (let i = 0; i <= 10000; i++) {
        raw.decodeRect(352, 204, 256, 192);
        display.flip();
    }
    const report = timer.stop();
    equal(report.overflow, true);
    equal(report.frames, 10000);
    equal(report.updateGap.n, 9999);
    equal(report.direct, 0);
});
