import { test } from 'node:test';
import { deepEqual, equal } from 'node:assert/strict';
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
        _sink:{stats:{decoder:'MediaCodec', surfaceUpdates:20, surfaceAt:0, surfaceHz:58, surfaceP95Ms:24}},
        stats:{pipeline:{ms:500, commits:29, dropped:1, backlog:2},
            network:{video:[{lost:3}]}, videoPackets:400},
    };
    connect(rfb);
    equal(rfb._framebufferUpdate(), true);
    const hp = stats();
    equal('standardUpdates' in hp, false);
    deepEqual([hp.codec,hp.fps,hp.surfaceHz,hp.surfaceP95Ms,hp.drops,hp.backlog,hp.lost,hp.packets],
        ['h264',58,58,24,1,2,3,400]);
    rfb._ardHp = null;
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
    const output = {surfaceUpdates:1, surfaceAt:0, surfaceHz:0, surfaceP95Ms:0};
    rfb._ardHp._sink = {stats:output};
    equal('surfaceP95Ms' in stats(), false);
    output.surfaceUpdates = 10;
    equal(stats().surfaceHz, 0);
    equal(stats().surfaceP95Ms, 0);
    at(1500);
    equal('surfaceHz' in stats() || 'surfaceP95Ms' in stats(), false);
});
