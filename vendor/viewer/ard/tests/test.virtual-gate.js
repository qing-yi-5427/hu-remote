/* Feed synthetic ServerInit and Session Select messages to the shipped
 * RFB/Websock state machine. No network, credentials, or Mac is needed. */
import { it } from 'node:test';
import { deepStrictEqual, strictEqual, ok, rejects } from 'node:assert';

Object.assign(globalThis, {
    window: globalThis,
    addEventListener() {},
    MutationObserver: class {},
    document: {
        documentElement: {},
        body: { appendChild(item) { item.parentNode = this; }, removeChild() {} },
        createElement() { return { style: {}, appendChild() {}, offsetWidth: 1 }; },
        getElementById() { return null; },
    },
});
const { default: RFB } = await import('../../noVNC/core/rfb.js');
const { default: Websock } = await import('../../noVNC/core/websock.js');
await import('../ard-patch.js');
const { HpSession } = await import('../hp/session.js');
const { windowModeChanged, parseDisplayRequest } = await import('../hp/virtual-display.js');
const { downloadFile, receiveClipboardImage } = await import('../mirra-transfer.js');

function serverInit(flags = 0, hp = false) {
    const packet = new Uint8Array(47);
    const wire = new DataView(packet.buffer);
    wire.setUint16(0, 1920);
    wire.setUint16(2, 1080);
    wire.setUint32(20, 23);
    wire.setUint32(26, flags);
    packet[33] = hp ? 0x0c : 0;
    packet[46] = 0x41;
    return packet;
}

const sessionInfo = Uint8Array.of(0, 10, 0, 1, 0, 0, 0, 7, 0, 0, 0, 0);
const sessionResult = status => Uint8Array.of(0, 6, 0, 1, 0, 0, 0, status);
const stateChange = status => Uint8Array.of(0x14, 0, 0, 4, 0, 1, 0, status);

function wireClient(t, { configureTimers = true, requireVirtual = true, highPerformance = false, readOnly = false } = {}) {
    if (configureTimers) t.mock.timers.enable({ apis: ['setTimeout'] });
    const sent = [];
    const states = [];
    const channel = {
        send(bytes) { sent.push(Uint8Array.from(bytes)); },
        close() { this.readyState = WebSocket.CLOSED; },
        readyState: WebSocket.OPEN,
        binaryType: '', protocol: '', onmessage: null, onopen: null, onerror: null,
    };
    const rfb = Object.assign(Object.create(RFB.prototype), {
        _sock: new Websock(), _listeners: new Map(), _rfbAppleARD: true,
        _rfbRSAAESAuthenticationState: null,
        _rfbConnectionState: 'connecting', _rfbInitState: 'ServerInitialisation',
        _ardRequireVirtual: requireVirtual, _ardQualityPreset: highPerformance ? 'highperf' : 'millions',
        _ardHpAllowed: highPerformance, _ardHpMediaUrl: highPerformance ? 'ws://127.0.0.1/media' : null,
        _ardControlMode: readOnly ? 0 : 1, _viewOnly: readOnly, _ardVirtualLogin: 0,
        _ardSelectedDisplay: null, _ardPendingMsgType: null, _FBU: { rects: 0 },
        _flushing: false, _canvas: { style: {} },
        _keyboard: { grab() {}, ungrab() {} }, _asyncClipboard: { grab() {}, ungrab() {} },
        _resize(w, h) { this._fbWidth = w; this._fbHeight = h; },
        _disconnect() { this._sock.close(); },
        // Stop at the media transport. The RFB offer and mode messages are
        // real, and frame/failure notifications below enter its real gate.
        _ardHpStart() { this._ardHp ??= { close() {}, holdVirtualPicture() {}, revealVirtualPicture() {} }; },
    });
    rfb._sock.attach(channel);
    rfb._sock.on('message', () => rfb._handleMessage());
    for (const state of ['connect', 'disconnect']) rfb.addEventListener(state, () => states.push(state));
    const receive = bytes => channel.onmessage({ data: bytes.buffer });
    const modes = () => sent.filter(bytes => bytes[0] === 0x0a).map(bytes => bytes[3]);
    return { rfb, sent, states, receive, modes };
}

it('gates input on each fresh virtual layout after simulated interruptions', t => {
    t.mock.timers.enable({apis:['setTimeout']});
    const start = () => {
        const h = wireClient(t, {highPerformance:true,configureTimers:false});
        h.rfb._mirraWindowsViewer = true;
        h.receive(serverInit(0, true));
        h.rfb._ardEncryptionEnabled = true;
        return h;
    };
    const reveal = h => {
        h.rfb._ardApplyDisplayInfo2({version:5, flags:21,width:1920,height:1080,displays:[]},0,0);
        h.rfb._ardFinishedHpReveal();
    };
    let old = start();
    reveal(old);
    for (const outage of [1000,3000,10000]) {
        for (let i=0;i<10;i++) {
            old.rfb._socketClose({code:1006});
            const count = old.sent.length;
            t.mock.timers.tick(outage);
            const h = start();
            const before = h.sent.length;
            h.rfb.sendKey(0x62,'KeyB',true);
            old.rfb.sendKey(0x63,'KeyC',true);
            strictEqual(old.sent.length,count);
            strictEqual(h.sent.length,before);
            reveal(h);
            h.rfb.sendKey(0x61,'KeyA',true);
            deepStrictEqual(h.sent.filter(b=>b[0]===4).map(b=>b.at(-1)),[97]);
            old = h;
        }
    }
});

it('recognizes only the local bridge dial failure before any RFB negotiation', t => {
    const {rfb} = wireClient(t);
    rfb._mirraWindowsViewer = true;
    rfb._rfbInitState = 'ProtocolVersion';
    rfb._socketClose({code:4101,reason:'dial'});
    strictEqual(rfb._huDialFailed, true);
});

it('never treats an authentication or session failure as a dial error', t => {
    const {rfb} = wireClient(t);
    rfb._mirraWindowsViewer = true;
    rfb._socketClose({code:4101,reason:'dial'});
    strictEqual(!!rfb._huDialFailed, false);
});

function clipboardHeader(id, plain, packed) {
    const bytes = new Uint8Array(16);
    const wire = new DataView(bytes.buffer);
    bytes[0] = 0x1f;
    wire.setUint32(4, id);
    wire.setUint32(8, plain);
    wire.setUint32(12, packed);
    return bytes;
}

it('drains a split oversized pasteboard without losing the next clipboard or input', t => {
    const h = wireClient(t, {requireVirtual:false});
    h.receive(serverInit());
    const text = [];
    h.rfb._writeClipboard = value => text.push(value);
    h.rfb.forceClipboardPaste('next copy');
    const valid = h.sent.at(-1);
    strictEqual(valid[0], 0x1f);
    const packed = 16 * 1024 * 1024 + 1;
    const header = clipboardHeader(42, 512, packed);
    const capacity = h.rfb._sock._rQ.length;
    h.receive(header.slice(0, 6));
    h.receive(header.slice(6));
    const chunk = new Uint8Array(65536).fill(0xff);
    for (let n = 0; n < packed - 1; n += chunk.length) {
        h.receive(chunk);
        strictEqual(h.rfb._sock.rQlen(), 0);
    }
    strictEqual(h.rfb._sock._rQ.length, capacity);
    h.receive(Uint8Array.of(0xff, 7, ...valid));
    deepStrictEqual(text, ['next copy']);
    strictEqual(h.rfb._ardPendingMsgType, null);
    h.rfb.sendKey(0x61, 'KeyA', true);
    strictEqual(h.sent.at(-1)[0], 4);
    deepStrictEqual(h.states, ['connect']);
});

it('rejects just an oversized image request and uses the new pasteboard ID', async t => {
    const h = wireClient(t, {requireVirtual:false});
    h.receive(serverInit());
    const image = receiveClipboardImage(h.rfb);
    h.receive(Uint8Array.of(...clipboardHeader(73, 32 * 1024 * 1024 + 1, 2), 0xff, 0xff, 7));
    await rejects(image, /过大|too large/i);
    h.rfb.requestRemoteClipboard();
    deepStrictEqual([...h.sent.at(-1)], [11,0,0,0,0,0,0,73]);
    deepStrictEqual(h.states, ['connect']);
});

it('never delivers a discarded clipboard from the physical screen during a virtual transition', t => {
    const h = wireClient(t, {highPerformance:true});
    h.receive(serverInit(0, true));
    strictEqual(h.rfb._ardVirtualMediaPending, true);
    h.rfb._ardClipboardSessionId = 5;
    h.rfb._perchClipboardTooLarge = () => { throw new Error('leaked pending clipboard'); };
    h.receive(clipboardHeader(78, 0xffffffff, 4));
    h.receive(Uint8Array.of(0xff, 0xff));
    h.rfb._ardVirtualMediaPending = false;
    h.receive(Uint8Array.of(0xff, 0xff, 7));
    strictEqual(h.rfb._ardClipboardSessionId, 5);
    deepStrictEqual(h.states, ['connect']);
    strictEqual(h.rfb._sock.rQlen(), 0);
});

function resizingClient(t) {
    const h = wireClient(t, {requireVirtual:false, highPerformance:true});
    h.receive(serverInit(0, true));
    const rfb = h.rfb;
    const original = {width:1280, height:720, scale:2};
    rfb._ardHpRequestedDisplay = original;
    rfb._ardHpPresentedSize = {width:2560, height:1440};
    rfb._ardHpPointerBacking = rfb._ardHpPresentedSize;
    rfb._display = {scale:2, _viewportLoc:{x:0, y:0, w:1280, h:720}, width:1280, height:720};
    rfb._resize = function (w, h) {
        this._fbWidth = this._display.width = this._display._viewportLoc.w = w;
        this._fbHeight = this._display.height = this._display._viewportLoc.h = h;
    };
    rfb._resize(1280, 720);
    rfb._updateScale = () => {};
    rfb._mouseButtonMask = 0;
    rfb._mouseMoveTimer = null;
    rfb._ardHp = {state:'streaming', busy:false, reoffering() { return this.busy; }, reoffer() { this.busy = true; }};
    return {...h, original, settle(presented) { rfb._ardHp.busy = false; rfb._ardHpOnResizeDone(presented); }};
}

it('desktop drag coalesces the latest position and preserves button edges ahead of the timer', t => {
    t.mock.timers.enable({apis:['Date','setTimeout'], now:1000});
    const sent = [];
    const rfb = Object.assign(Object.create(RFB.prototype), {
        _mouseMoveInterval:8, _mouseMoveTimer:null, _mouseLastMoveTime:0, _mouseButtonMask:0,
        _sendMouse(x,y,buttons) { sent.push([Date.now()-1000,x,y,buttons]); },
    });
    rfb._handleMouseMove(1,1);
    t.mock.timers.tick(2);
    rfb._handleMouseMove(2,2);
    t.mock.timers.tick(3);
    rfb._handleMouseMove(3,3);
    t.mock.timers.tick(3);
    rfb._handleMouseButton(4,4,1);
    t.mock.timers.tick(1);
    rfb._handleMouseMove(5,5);
    t.mock.timers.tick(1);
    rfb._handleMouseButton(6,6,0);
    t.mock.timers.tick(12);
    deepStrictEqual(sent, [[0,1,1,0],[8,3,3,0],[8,4,4,1],[10,6,6,1],[10,6,6,0]]);
});

it('round-trips a 4K fullscreen virtual mode without confusing Mac points with pixels', t => {
    const {rfb, original, sent, settle} = resizingClient(t);
    const modes = () => sent.filter(bytes => bytes[0] === 0x1d);
    const checkMode = (pixels, points) => {
        const bytes = modes().at(-1);
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        const first = 12 + 156;
        deepStrictEqual([0, 4, 8, 12].map(n => view.getUint32(first + n)), [...pixels, ...points]);
        strictEqual(view.getFloat64(first + 16), 60); // ARD request, independent of Windows Hz
    };
    for (const dpr of [1, 1.25, 1.5, 2]) {
        const width = 3840 / dpr, height = 2160 / dpr;
        const fullscreen = parseDisplayRequest('window@auto', {
            width, height, dpr, screenWidth:width, screenHeight:height,
        });
        const before = modes().length;
        strictEqual(windowModeChanged(original, fullscreen, 24), true);
        strictEqual(rfb._ardHpResize(fullscreen), true);
        checkMode([3840, 2160], dpr === 1 ? [3840, 2160] : [1920, 1080]);
        rfb._ardHpReveal(3840, 2160);
        settle(true);
        strictEqual(rfb._ardHpResize(original), true);
        checkMode([2560, 1440], [1280, 720]);
        rfb._ardHpReveal(2560, 1440);
        settle(true);
        strictEqual(modes().length, before + 2);
        strictEqual(rfb._ardHpRequestedDisplay, original);
    }
});

it('fixed windows leave their virtual display alone even if a follow request reaches RFB', t => {
    const {rfb, original, sent} = resizingClient(t);
    rfb._ardHpFixedWindow = true;
    const before = sent.filter(bytes => bytes[0] === 0x1d).length;
    strictEqual(rfb._ardHpResize({width:1520, height:840, scale:2}), false);
    strictEqual(rfb._ardHpRequestedDisplay, original);
    strictEqual(sent.filter(bytes => bytes[0] === 0x1d).length, before);
    strictEqual(rfb._ardHp.busy, false);
});

it('requests a cursorless virtual capture for controllers while respecting read-only and stored remote-cursor choices', t => {
    const {rfb} = wireClient(t, {highPerformance:true});
    strictEqual(rfb._ardHpWantsLocalCursor(),false);
    rfb._ardVirtualDisplayAsked = true;
    strictEqual(rfb._ardHpWantsLocalCursor(),true);
    rfb._ardHpShowLocalCursor = false;
    strictEqual(rfb._ardHpWantsLocalCursor(),false);
    rfb._ardHpShowLocalCursor = true;
    rfb._viewOnly = true;
    strictEqual(rfb._ardHpWantsLocalCursor(),false);
    rfb._ardVirtualMediaPending = true;
    rfb._ardVirtualReadOnly = false;
    strictEqual(rfb._ardHpWantsLocalCursor(),true);
    rfb._ardVirtualReadOnly = true;
    strictEqual(rfb._ardHpWantsLocalCursor(),false);
    rfb._ardVirtualReadOnly = false;
    rfb._ardControlMode = 0;
    strictEqual(rfb._ardHpWantsLocalCursor(),false);
});

it('limits cursor detection to the visible Windows virtual offer and forgets it on replacement or close', async t => {
    const {rfb} = resizingClient(t);
    t.mock.timers.reset();
    t.mock.timers.enable({apis:['setTimeout','Date'],now:1000});
    rfb._mirraWindowsViewer = true;
    rfb._ardVirtualDisplayAsked = true;
    rfb._ardEncryptionEnabled = true;
    rfb._ardCurrentCursorId = 0;
    rfb._cursor = {clear() { rfb._canvas.style.cursor = 'none'; }};
    const reads = [];
    rfb._ardHp.cursorPatch = (x,y) => { reads.push([x,y]); return new Uint8Array(4096); };
    rfb._ardHpPresentCursor(true,true);
    const first = rfb._ardHpCursorOverlay;
    ok(first);
    rfb._sendMouse(422,402,0);
    t.mock.timers.tick(120);
    await Promise.resolve();
    deepStrictEqual(reads, [[400,380]]);
    first.hidden = true;
    rfb._ardRestoreCursor();
    strictEqual(rfb._canvas.style.cursor,'none');
    strictEqual(rfb._ardHpWantsLocalCursor(),true);
    strictEqual(rfb._ardHp.busy,false);
    rfb._ardHpPresentCursor(false,true);
    strictEqual(rfb._ardHpCursorOverlay,null);
    strictEqual(first.closed,true);
    strictEqual(rfb._canvas.style.cursor,'none');
    rfb._ardHpPresentCursor(false,false);
    strictEqual(rfb._ardHpCursorOverlay,null);
    strictEqual(rfb._canvas.style.cursor,'default');
    rfb._ardHpPresentCursor(true,true);
    const second = rfb._ardHpCursorOverlay;
    rfb._sendMouse(540,302,0);
    rfb._ardHpOnState('closed');
    t.mock.timers.tick(500);
    strictEqual(second.closed,true);
    strictEqual(rfb._ardHpCursorOverlay,null);
    strictEqual(rfb._canvas.style.cursor,'default');
    strictEqual(reads.length,1);
});

it('keeps the old cursor policy through media handoff and relies on local movement in cursorless HP', async t => {
    const {rfb,settle} = resizingClient(t);
    const moves = [], images = [];
    rfb._ardCursorVisible = true;
    rfb._cursor = {
        clear() { rfb._canvas.style.cursor = 'none'; images.push('clear'); },
        change(...args) { rfb._canvas.style.cursor = 'shape'; images.push(args[0]); },
        move(...args) { moves.push(args); },
    };
    const shape = Uint8Array.of(9,8,7,255);
    rfb._updateCursor(shape,0,0,1,1);
    rfb._FBU = {encoding:1100, x:900, y:700};
    rfb._handleRect();
    deepStrictEqual(moves,[[900,700]]);

    rfb._ardHpPresentCursor(true,true);
    rfb._handleRect();
    deepStrictEqual(moves,[[900,700]]);
    rfb._ardSetHpLocalCursor(false);
    strictEqual(rfb._ardHp.busy,true);
    strictEqual(rfb._canvas.style.cursor,'shape');

    // Actual picture activation, rather than setting changes, hides both
    // cursor outputs. A new shape is still stored while they are hidden.
    rfb._ardHpPresentCursor(false,true);
    strictEqual(rfb._canvas.style.cursor,'none');
    const updated = Uint8Array.of(6,5,4,255);
    rfb._updateCursor(updated,0,0,1,1);
    rfb._ardRestoreCursor();
    strictEqual(rfb._canvas.style.cursor,'none');
    rfb._handleRect();
    deepStrictEqual(moves,[[900,700]]);

    // Another toggle while negotiation is in progress queues one follow-up
    // only once the currently requested picture has actually shown.
    rfb._ardSetHpLocalCursor(true);
    settle(true);
    await Promise.resolve();
    strictEqual(rfb._ardHp.busy,true);
    rfb._ardHpOnState('closed');
    strictEqual(rfb._canvas.style.cursor,'shape');
    strictEqual(images.at(-1),updated);
});

it('changes cursor ownership only when a picture with the new display layout is visible', async t => {
    const {rfb,settle} = resizingClient(t);
    const moves = [];
    rfb._cursor = {
        clear() { rfb._canvas.style.cursor = 'none'; },
        change() { rfb._canvas.style.cursor = 'shape'; },
        move(x,y) { moves.push([x,y]); },
    };
    const layout = (flags) => rfb._ardApplyDisplayInfo2({version:5,flags,width:1280,height:720,displays:[]},0,0);
    rfb._updateCursor(Uint8Array.of(9,8,7,255),0,0,1,1);
    layout(5);
    rfb._ardHpPresentCursor(false,true);
    strictEqual(rfb._canvas.style.cursor,'none');

    layout(4);
    // The server has moved to a physical display. The visible old virtual
    // picture still contains a pointer of its own.
    rfb._ardRestoreCursor();
    strictEqual(rfb._canvas.style.cursor,'none');
    // The answer belongs to an offer made on the earlier virtual route.
    rfb._ardHpPresentCursor(false,true);
    strictEqual(rfb._canvas.style.cursor,'none');
    // A separately negotiated physical picture restores its local cursor.
    rfb._ardHpPresentCursor(false,false);
    strictEqual(rfb._canvas.style.cursor,'shape');
    settle(true);
    await Promise.resolve();
    strictEqual(rfb._ardHp.busy,false);

    layout(5);
    rfb._FBU = {encoding:1100,x:500,y:400};
    rfb._handleRect();
    deepStrictEqual(moves,[[500,400]]);
    rfb._ardHpPresentCursor(true,true);
    layout(4);
    rfb._handleRect();
    deepStrictEqual(moves,[[500,400]]);
    rfb._ardHpPresentCursor(false,false);
    rfb._handleRect();
    deepStrictEqual(moves,[[500,400],[500,400]]);
    settle(true);
    await Promise.resolve();
    strictEqual(rfb._ardHp.busy,false);
});

it('removes a predefined system cursor when the fallback layer takes a new bitmap', t => {
    const {rfb} = resizingClient(t);
    const shape = Uint8Array.of(9,8,7,255);
    const bitmaps = [];
    rfb._cursor = {
        clear() { rfb._canvas.style.cursor = 'none'; },
        change(rgba) { bitmaps.push(rgba); }, // Software layer leaves CSS alone.
    };
    rfb._ardCurrentCursorId = 1;
    rfb._refreshCursor();
    strictEqual(rfb._canvas.style.cursor,'text');
    rfb._updateCursor(shape,0,0,1,1);
    strictEqual(rfb._canvas.style.cursor,'none');
    deepStrictEqual(bitmaps,[shape]);
});

it('keeps a visible local shape on the original display and after an observe cursor is hidden and restored', t => {
    const {rfb} = wireClient(t, {requireVirtual:false});
    rfb._rfbConnectionState = 'connected';
    const images = [];
    rfb._cursor = {clear() { images.push('clear'); }, change(rgba) { images.push(rgba); }};
    rfb._ardHpCursorCaptureWithout = false;
    const image = Uint8Array.of(2,3,4,255);
    rfb._updateCursor(image,0,0,1,1);
    rfb._ardCursorVisible = false;
    rfb._ardSetEmptyCursor();
    rfb._ardCursorVisible = true;
    rfb._ardRestoreCursor();
    deepStrictEqual(images,[image,'clear',image]);
});

it('refreshes the displayed fit and schedules viewport follow once per DPI change across sinks', t => {
    const {rfb} = resizingClient(t);
    const events = [];
    const original = window.dispatchEvent;
    window.dispatchEvent = event => events.push(event.type);
    t.after(() => { if (original) window.dispatchEvent = original; else delete window.dispatchEvent; });
    rfb._updateScale = () => events.push('fit');
    for (const dpr of [1.25, 1.25, 1.75, 1.75, 1.5]) rfb._ardHpDpiChanged(dpr);
    deepStrictEqual(events, ['fit','ardviewportdpi','fit','ardviewportdpi','fit','ardviewportdpi']);
});

it('keeps old-picture pointer and wheel locked until the new native surface is visible', t => {
    const {rfb, sent, settle} = resizingClient(t);
    const pointer = () => sent.filter(bytes => bytes[0] === 0x05);
    strictEqual(rfb._ardHpResize({width:1520, height:840, scale:2}), true);
    rfb._ardHpPendingResize.reportedSize = {width:3040,height:1680};
    rfb._ardHpReveal(3040, 1680); // commit ACK, before the placement ACK.
    strictEqual(rfb._fbWidth, 1520);
    strictEqual(rfb._ardHpResizeGeometryChanged(), true);

    rfb._mouseLastMoveTime = Date.now();
    rfb._handleMouseMove(44, 55);
    ok(rfb._mouseMoveTimer !== null);
    const writes = sent.length;
    rfb._handleWheel({stopPropagation(){},preventDefault(){}});
    rfb._sendMouse(20, 30, 0);
    strictEqual(sent.length, writes);

    settle(true);
    strictEqual(rfb._ardHpPendingResize, null);
    strictEqual(rfb._mouseMoveTimer, null);
    t.mock.timers.tick(25);
    strictEqual(pointer().length, 0);
    rfb._sendMouse(160, 100, 0);
    deepStrictEqual([...pointer().at(-1)], [5,0,0,160,0,100]);
});

it('does not unblock input on a failed placement after the new geometry has been prepared', t => {
    const {rfb, sent, settle} = resizingClient(t);
    strictEqual(rfb._ardHpResize({width:1520, height:840, scale:2}), true);
    rfb._ardHpReveal(3040, 1680);
    settle(false);
    const writes = sent.length;
    rfb._sendMouse(20, 30, 0);
    strictEqual(sent.length, writes);
    strictEqual(rfb._ardHpResizeGeometryChanged(), true);
    rfb._ardHpReveal(3040, 1680);
    settle(true);
    strictEqual(rfb._ardHpPendingResize, null);
});

it('keeps the guard when the media answer changed size before any picture or DisplayInfo2', t => {
    const {rfb, sent, settle} = resizingClient(t);
    strictEqual(rfb._ardHpResize({width:1520, height:840, scale:2}), true);
    rfb._ardHp.video = {width:3040, height:1680};
    settle(false);
    const writes = sent.length;
    rfb._sendMouse(20, 30, 0);
    strictEqual(sent.length, writes);
    strictEqual(rfb._ardHpResizeGeometryChanged(), true);
    rfb._ardHpReveal(3040, 1680);
    settle(true);
    strictEqual(rfb._ardHpPendingResize, null);
});

it('allows one more request when the replacement presents the exact old size', t => {
    const {rfb, original, settle} = resizingClient(t);
    const request = {width:1520, height:840, scale:2};
    strictEqual(rfb._ardHpResize(request), true);
    rfb._ardHpReveal(2560, 1440);
    settle(true);
    strictEqual(rfb._ardHpRequestedDisplay, original);
    strictEqual(rfb._ardHpResize(request), true);
    rfb._ardHpReveal(2560, 1440);
    settle(true);
    strictEqual(rfb._ardHpRequestedDisplay, request);
});

it('retries a rejected viewport once and can still reach the latest window size', t => {
    const {rfb, sent, original, settle} = resizingClient(t);
    const rejected = {width:1520, height:840, scale:2};
    const latest = {width:1660, height:920, scale:2};
    let view = rejected;
    const follow = () => windowModeChanged(rfb._ardHpRequestedDisplay, view, 24) && rfb._ardHpResize(view);
    rfb.addEventListener('ardhpresized', () => setTimeout(follow, 250));
    const requests = () => sent.filter(bytes => bytes[0] === 0x1d).length;
    const initial = requests();
    strictEqual(follow(), true);
    settle(false);
    strictEqual(rfb._ardHpRequestedDisplay, original);
    t.mock.timers.tick(250);
    strictEqual(requests(), initial + 2);
    settle(false);
    t.mock.timers.tick(250);
    strictEqual(requests(), initial + 2);

    view = original;
    strictEqual(follow(), true);
    view = latest;
    strictEqual(follow(), false);
    rfb._ardHpReveal(2560, 1440);
    settle(true);
    t.mock.timers.tick(250);
    strictEqual(rfb._ardHpRequestedDisplay, latest);
    rfb._ardHpReveal(3320, 1840);
    settle(true);
    t.mock.timers.tick(250);
    strictEqual(rfb._fbWidth, 1660);
    strictEqual(requests(), initial + 4);
});

it('refuses Standard before sending any framebuffer or control setup, without a virtual grant', t => {
    const h = wireClient(t);
    h.receive(serverInit());
    deepStrictEqual(h.sent, []);
    deepStrictEqual(h.states, ['disconnect']);
    strictEqual(h.rfb._ardVirtualRejected, true);
});

it('still opens an explicitly shared real screen', t => {
    const h = wireClient(t, { requireVirtual: false });
    h.receive(serverInit());
    deepStrictEqual(h.states, ['connect']);
    deepStrictEqual(h.modes(), [1]);
    ok(h.sent.some(bytes => bytes[0] === 0x03), 'requests the framebuffer');
});

it('does not treat ordinary RFB as a virtual route', t => {
    const vnc = wireClient(t);
    vnc.rfb._rfbAppleARD = false;
    vnc.receive(serverInit());
    deepStrictEqual(vnc.sent, []);
    deepStrictEqual(vnc.states, ['disconnect']);

});

it('does not treat an HP request without a virtual display as a virtual route', t => {
    const hp = wireClient(t, { highPerformance: true });
    hp.rfb._ardHpVirtualDisplay = false;
    hp.receive(serverInit(0, true));
    deepStrictEqual(hp.sent, []);
    deepStrictEqual(hp.states, ['disconnect']);
});

for (const [windows, virtual, codec, count] of [
    [true, true, 'h264', 1], [true, true, 'hevc', 4],
    [false, true, 'h264', 4], [true, false, 'h264', 4],
]) {
    it(`uses ${count} stripes for ${windows ? 'Windows' : 'standalone'} ${virtual ? 'virtual' : 'shared'} ${codec}`, t => {
        t.mock.method(HpSession.prototype, 'start', () => {});
        const h = wireClient(t, { requireVirtual: virtual, highPerformance: true });
        delete h.rfb._ardHpStart;
        h.rfb._mirraWindowsViewer = windows;
        h.rfb._ardHpVirtualDisplay = virtual;
        h.rfb._ardVideoCodecs = [codec];
        h.rfb._ardHpAudio = false;
        h.receive(serverInit(0, true));
        const session = h.rfb._ardHp;
        strictEqual(session._requestedStripes, count);
        strictEqual(session._allowStripeFallback, count === 1);
        strictEqual(session._offerHeld, windows);
        strictEqual(!!h.rfb._ardHpSingleStripeStartup, false);
        session.state = 'offering';
        session._sendOffer(Uint8Array.of(0x1c));
        strictEqual(!!h.rfb._ardHpSingleStripeStartup, count === 1);
    });
}

it('extends a virtual HP startup only while the same encrypted route is gated', t => {
    t.mock.method(HpSession.prototype, 'start', () => {});
    const h = wireClient(t, { highPerformance: true });
    const r = h.rfb;
    delete r._ardHpStart;
    r._mirraWindowsViewer = true;
    r._ardVideoCodecs = ['h264'];
    h.receive(serverInit(0, true));
    const hp = r._ardHp;
    const eligible = () => hp._canWaitForVirtualDisplay(hp);
    strictEqual(!!eligible(), false);
    r._ardEncryptionEnabled = true;
    strictEqual(eligible(), true);
    strictEqual(hp._canWaitForVirtualDisplay({}), false);
    for (const [key, value] of [
        ['_ardReportedVirtual', false], ['_ardRequireVirtual', false], ['_mirraWindowsViewer', false],
        ['_rfbConnectionState', 'disconnecting'], ['_ardVirtualDisplayAsked', false],
        ['_ardVirtualRejected', true], ['_viewOnly', false], ['_ardHpAllowed', false],
    ]) {
        const original = r[key];
        r[key] = value;
        strictEqual(!!eligible(), false, key);
        r[key] = original;
    }
    const writes = h.sent.length;
    hp.stats.message1Grace = true;
    r._ardHpOnState('failed', 'no-message1');
    strictEqual(r._ardHpStartupTimeout, true);
    strictEqual(r._ardVirtualRejected, true);
    strictEqual(h.sent.length, writes);
    deepStrictEqual(h.states, ['connect', 'disconnect']);
});

it('disconnects after failed startup compatibility without requesting Standard pixels', t => {
    const h = wireClient(t, { highPerformance: true });
    h.receive(serverInit(0x04, true));
    h.receive(sessionInfo);
    h.receive(sessionResult(0));
    strictEqual(h.rfb._ardVirtualLoginGranted, true);
    h.rfb._ardHpSingleStripeStartup = true;
    const writes = h.sent.length;
    h.rfb._ardHpOnState('failed', 'no-picture');
    deepStrictEqual(h.states, ['connect', 'disconnect']);
    strictEqual(h.sent.length, writes);
    strictEqual(h.rfb._ardVirtualRejected, true);
});

it('sends and waits for cmd2 Grant before accepting Standard virtual login', t => {
    const h = wireClient(t);
    h.receive(serverInit(0x04));
    h.receive(sessionInfo);
    strictEqual(h.sent.length, 1);
    strictEqual(h.sent[0][8], 2);
    deepStrictEqual(h.states, []);
    h.receive(sessionResult(2));
    strictEqual(h.sent.length, 1);
    h.receive(sessionResult(4));
    deepStrictEqual(h.states, ['connect']);
    deepStrictEqual(h.modes(), [1]);
    strictEqual(h.rfb._ardVirtualLoginGranted, true);
});

it('closes on a declined cmd2 instead of selecting the console', t => {
    const h = wireClient(t);
    h.receive(serverInit(0x04));
    h.receive(sessionInfo);
    h.receive(sessionResult(1));
    strictEqual(h.sent.length, 1);
    strictEqual(h.sent[0][8], 2);
    deepStrictEqual(h.states, ['disconnect']);
    strictEqual(h.rfb._ardVirtualRejected, true);
});

it('keeps entry available in a confirmed virtual login during display metadata changes', t => {
    const h = wireClient(t);
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0x04));
    h.receive(sessionInfo);
    h.receive(sessionResult(0));
    h.rfb._ardEncryptionEnabled = true;
    h.rfb._ardApplyDisplayInfo2({version:5,flags:4,width:1920,height:1080,displays:[]},0,0);
    h.rfb.sendKey(0x61, 'KeyA', true);
    deepStrictEqual(h.states, ['connect']);
    strictEqual(h.sent.at(-1)[0], 4);
});

it('keeps Standard fallback on a granted virtual login', t => {
    const h = wireClient(t, { highPerformance: true });
    h.receive(serverInit(0x04, true));
    h.receive(sessionInfo);
    h.receive(sessionResult(0));
    h.rfb._ardHpOnState('failed', 'no-message1');
    deepStrictEqual(h.states, ['connect']);
    deepStrictEqual(h.modes(), [1]);
    strictEqual(h.rfb._ardVirtualLoginGranted, true);
});

it('does not request Standard pixels for an explicit High Performance codec', t => {
    const h = wireClient(t, { highPerformance: true });
    h.rfb._ardRequireHighPerf = true;
    h.receive(serverInit(0x04, true));
    h.receive(sessionInfo);
    h.receive(sessionResult(0));
    strictEqual(h.rfb._ardVirtualLoginGranted, true);
    const writes = h.sent.length;
    let failed = false;
    h.rfb.addEventListener('ardhpstate', ({ detail }) => {
        failed = detail.state === 'failed' && detail.reason === 'no-message1';
    });
    h.rfb._ardHpOnState('failed', 'no-message1');
    strictEqual(failed, true);
    strictEqual(h.sent.length, writes);
});

it('allows a high-performance request but never falls back without a virtual grant', async t => {
    const h = wireClient(t, { highPerformance: true });
    h.receive(serverInit(0, true));
    ok(h.sent.some(bytes => bytes[0] === 0x1d));
    deepStrictEqual(h.modes(), [0]);
    strictEqual(h.rfb._canvas.style.opacity, '0');
    strictEqual(h.rfb.viewOnly, true);
    const writes = h.sent.length;
    h.rfb.enableClipboardSync(true);
    h.rfb.requestRemoteClipboard();
    h.receive(Uint8Array.of(0x14, 0, 4, 0, 0, 0, 2));
    h.rfb.forceClipboardPaste('synthetic');
    h.rfb.sendKey(97, 'KeyA', true);
    h.rfb.ardCurtainLock();
    await rejects(receiveClipboardImage(h.rfb));
    await rejects(downloadFile(h.rfb, '/synthetic/file.txt'));
    h.rfb._ardHpOnState('failed', 'no-message1');
    strictEqual(h.sent.length, writes);
    deepStrictEqual(h.states, ['connect', 'disconnect']);
    strictEqual(h.rfb._ardVirtualRejected, true);
});

it('keeps the physical transition surface protected even if a UI toggle changes viewOnly', async t => {
    const h = wireClient(t, { highPerformance: true });
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    h.rfb._ardEncryptionEnabled = true;
    const before = h.sent.length;
    h.rfb.ardControlMode = 2;
    h.rfb.viewOnly = false; // A stale UI write cannot grant routing permission.
    h.rfb.sendKey(0x61, 'KeyA', true);
    h.rfb._sendMouse(12, 34, 1);
    h.rfb._handleWheel({stopPropagation(){},preventDefault(){}});
    h.rfb.requestRemoteClipboard();
    await rejects(downloadFile(h.rfb, '/synthetic/file.txt'));
    strictEqual(h.sent.length, before);
    h.rfb._ardApplyDisplayInfo2({version:5,flags:21,width:1920,height:1080,displays:[]},0,0);
    h.rfb._ardFinishedHpReveal();
    h.rfb.sendKey(0x61, 'KeyA', true);
    deepStrictEqual(h.modes(), [0, 2]);
    strictEqual(h.sent.at(-1)[0], 4);
});

for (const readOnly of [true, false]) {
    it(`restores ${readOnly ? 'observation' : 'control'} only when encrypted HP starts`, t => {
        const h = wireClient(t, { highPerformance: true, readOnly });
        h.receive(serverInit(0, true));
        h.rfb._ardHpOnState('streaming');
        strictEqual(h.rfb.viewOnly, true);
        deepStrictEqual(h.modes(), [0]);
        h.rfb._ardEncryptionEnabled = true;
        h.rfb._ardApplyDisplayInfo2({version:5,flags:21,width:1920,height:1080,displays:[]},0,0);
        h.rfb._ardFinishedHpReveal();
        strictEqual(h.rfb.viewOnly, readOnly);
        deepStrictEqual(h.modes(), readOnly ? [0] : [0, 1]);
        strictEqual(h.rfb._canvas.style.opacity, '0');
    });
}

it('holds a decoded first picture until delayed authenticated virtual layout arrives', async t => {
    const h = wireClient(t, {highPerformance:true});
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    h.rfb._ardEncryptionEnabled = true;
    const seen = [];
    h.rfb._ardHpReveal = (...size) => seen.push(size);
    h.rfb.addEventListener('ardhpreveal', () => seen.push('clear progress'));
    h.rfb._ardHp.revealVirtualPicture = () => {
        if (h.rfb._ardBeforeHpReveal(1920, 1080)) {
            // Placement runs synchronously before the native visibility ack.
            deepStrictEqual(seen, [[1920, 1080], 'clear progress']);
            h.rfb._ardFinishedHpReveal();
        }
    };
    strictEqual(h.rfb._ardBeforeHpReveal(1920, 1080), false);
    strictEqual(h.rfb.viewOnly, true);
    deepStrictEqual(seen, []);
    h.rfb._ardApplyDisplayInfo2({version:5,flags:21,width:1920,height:1080,displays:[]},0,0);
    await Promise.resolve();
    deepStrictEqual(seen, [[1920, 1080], 'clear progress']);
    strictEqual(h.rfb.viewOnly, false);
    strictEqual(h.rfb._ardVirtualRoute, null);
});

it('does not reveal a staged raster whose extent contradicts delayed virtual layout', async t => {
    const h = wireClient(t, {highPerformance:true});
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    h.rfb._ardEncryptionEnabled = true;
    const resumed = [];
    h.rfb._ardHpReveal = () => resumed.push('visible');
    Object.assign(h.rfb._ardHp, {
        revealVirtualPicture:()=>h.rfb._ardBeforeHpReveal(1920, 1080),
        holdVirtualPicture:()=>resumed.push('hold'),
        restartVirtualPicture:()=>{resumed.push('restart'); return true;},
    });
    strictEqual(h.rfb._ardBeforeHpReveal(1920, 1080), false);
    h.rfb._ardApplyDisplayInfo2({version:5,flags:21,width:3840,height:2160,displays:[]},0,0);
    await Promise.resolve();
    await Promise.resolve();
    deepStrictEqual(resumed, ['hold', 'restart']);
    strictEqual(h.rfb.viewOnly, true);
    strictEqual(h.rfb._ardBeforeHpReveal(3840, 2160), true);
    h.rfb._ardFinishedHpReveal();
    deepStrictEqual(resumed, ['hold', 'restart', 'visible']);
    strictEqual(h.rfb.viewOnly, false);
});

it('admits an encrypted HP image after a genuine virtual login on servers with no v5 metadata', t => {
    const h = wireClient(t, {highPerformance:true});
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0x04, true));
    h.receive(sessionInfo);
    h.receive(sessionResult(0));
    h.rfb._ardEncryptionEnabled = true;
    h.rfb._ardHpReveal = () => {};
    strictEqual(h.rfb._ardBeforeHpReveal(1920, 1080), true);
    strictEqual(h.rfb.viewOnly, false);
});

it('waits through a physical layout and makes one fresh virtual offer before restoring control', async t => {
    const h = wireClient(t, {highPerformance:true});
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    h.rfb._ardEncryptionEnabled = true;
    h.rfb._ardHpReveal = () => {};
    const observed = [];
    Object.assign(h.rfb._ardHp, {
        holdVirtualPicture:()=>observed.push('hold'),
        restartVirtualPicture:()=>{observed.push('restart'); return true;},
        revealVirtualPicture:()=>{},
    });
    const layout = flags => h.rfb._ardApplyDisplayInfo2({version:5, flags, width:1920, height:1080, displays:[]},0,0);
    layout(21);
    h.rfb._ardFinishedHpReveal();
    h.rfb._ardHpOnState('streaming');
    layout(4);
    strictEqual(h.rfb.viewOnly, true);
    h.rfb.sendKey(0x61, 'KeyA', true);
    deepStrictEqual(h.modes(), [0, 1, 0]);
    await Promise.resolve();
    deepStrictEqual(observed, ['hold']);
    layout(21);
    layout(21);
    await Promise.resolve();
    deepStrictEqual(observed, ['hold', 'restart']);
    strictEqual(h.rfb.viewOnly, true);
    strictEqual(h.rfb._ardBeforeHpReveal(1920, 1080), true);
    h.rfb._ardFinishedHpReveal();
    strictEqual(h.rfb.viewOnly, false);
    deepStrictEqual(h.modes(), [0, 1, 0, 1]);
});

it('compacts only the idle hidden RFB canvases and restores the correct viewport on media close', t => {
    const h = wireClient(t, {highPerformance:true});
    const {rfb} = h;
    rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    rfb._ardEncryptionEnabled = true;
    rfb._ardApplyDisplayInfo2({version:5, flags:21, width:3840, height:2160, displays:[]}, 0, 0);
    const canvas = rfb._canvas, back = {width:3840, height:2160};
    let pending = true;
    const display = rfb._display = {_backbuffer:back, width:3840, height:2160, scale:0.5,
        _viewportLoc:{x:0, y:0, w:2560, h:1440}, pending:() => pending};
    const dims = () => [canvas.width, canvas.height, back.width, back.height];
    Object.assign(canvas, {width:2560,height:1440});
    Object.assign(canvas.style, {width:'1280px',height:'720px'});
    rfb._ardHpOnState('waiting');
    rfb._ardFinishedHpReveal();
    deepStrictEqual(dims(), [2560,1440,3840,2160]);
    pending = false;
    canvas.style.opacity = '1';
    rfb._ardFinishedHpReveal();
    deepStrictEqual(dims(), [2560,1440,3840,2160]);
    canvas.style.opacity = '0';
    rfb._ardFinishedHpReveal();
    deepStrictEqual(dims(), [1,1,1,1]);
    deepStrictEqual([canvas.style.width,canvas.style.height], ['1280px','720px']);
    deepStrictEqual([display.width,display.height,display.scale], [3840,2160,0.5]);
    display.width = back.width = 3200;
    display.height = back.height = 1800;
    rfb._ardFinishedHpReveal();
    deepStrictEqual(dims(), [1,1,1,1]);
    rfb._ardHpOnState('closed');
    deepStrictEqual(dims(), [2560,1440,3200,1800]);
});

it('releases delivered keys and the drag at its last wire position before pausing control', async t => {
    const h = wireClient(t, {highPerformance:true});
    const {rfb, sent} = h;
    rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    rfb._ardEncryptionEnabled = true;
    rfb._ardHpReveal = () => {};
    const layout = flags => rfb._ardApplyDisplayInfo2({version:5, flags, width:1920, height:1080, displays:[]},0,0);
    layout(21);
    rfb._ardFinishedHpReveal();
    rfb._ardHpOnState('streaming');
    rfb._pointerPosition = (x, y) => ({x:x + 100, y:y + 200});
    rfb._keyboard.ungrab = () => rfb.sendKey(0xffe1, 'ShiftLeft', false);
    rfb.sendKey(0xffe1, 'ShiftLeft', true);
    rfb._handleMouseButton(2, 3, 1);
    rfb._mouseMoveTimer = setTimeout(() => rfb._sendMouse(4, 5, 1), 20);
    const start = sent.length;
    layout(4);
    rfb.sendKey(0x61, 'KeyA', true);
    rfb._handleMouseButton(6, 7, 0);
    layout(4);
    t.mock.timers.tick(20);
    deepStrictEqual(sent.slice(start).filter(bytes => bytes[0] === 4 || bytes[0] === 5).map(bytes => [...bytes]),
        [[4,0,0,0,0,0,0xff,0xe1], [5,0,0,102,0,203]]);
    await Promise.resolve();
});

it('ends a virtual connection if the first media raster has no ownership proof by the deadline', t => {
    const h = wireClient(t, {highPerformance:true});
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    h.rfb._ardEncryptionEnabled = true;
    strictEqual(h.rfb._ardBeforeHpReveal(1920, 1080), false);
    t.mock.timers.tick(7000);
    deepStrictEqual(h.states, ['connect', 'disconnect']);
    strictEqual(h.rfb._ardVirtualRejected, true);
    deepStrictEqual(h.modes(), [0]);
});

it('marks explicit remote end for established HP virtual video even during a re-offer', t => {
    const h = wireClient(t, { highPerformance: true, readOnly: true });
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    h.rfb._ardEncryptionEnabled = true;
    h.rfb._ardApplyDisplayInfo2({version:5, flags:21, width:1920, height:1080, displays:[]}, 0, 0);
    h.rfb._ardHpOnState('streaming');
    h.rfb._ardHpOnState('waiting');
    h.rfb._ardApplyDisplayInfo2({version:5, flags:4, width:1600, height:900, displays:[]}, 0, 0);
    h.receive(stateChange(5));
    h.receive(stateChange(6));
    strictEqual(h.rfb._rfbConnectionState, 'connected');
    strictEqual(h.rfb._ardRemoteVirtualEnd, undefined);
    const close = stateChange(1);
    h.receive(close.slice(0, 5));
    strictEqual(h.rfb._rfbConnectionState, 'connected');
    h.receive(close.slice(5));
    t.mock.timers.runAll();
    deepStrictEqual(h.states, ['connect', 'disconnect']);
    strictEqual(h.rfb._ardRemoteVirtualEnd, true);
});

it('does not mark remote end for an unestablished HP virtual request', t => {
    const h = wireClient(t, { highPerformance: true, readOnly: true });
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit(0, true));
    h.rfb._ardEncryptionEnabled = true;
    h.rfb._ardHpOnState('waiting');
    h.receive(stateChange(5));
    t.mock.timers.tick(500);
    strictEqual(h.rfb._rfbConnectionState, 'connected');
    h.receive(stateChange(1));
    strictEqual(h.rfb._ardRemoteVirtualEnd, undefined);
});

it('does not mark remote end for the original screen', t => {
    const h = wireClient(t, { requireVirtual: false, readOnly: true });
    h.rfb._mirraWindowsViewer = true;
    h.receive(serverInit());
    h.rfb._ardEncryptionEnabled = true;
    h.receive(stateChange(5));
    t.mock.timers.tick(500);
    strictEqual(h.rfb._rfbConnectionState, 'connected');
    h.receive(stateChange(1));
    strictEqual(h.rfb._ardRemoteVirtualEnd, undefined);
});

for (const action of ['wake', 'disconnect', 'stay asleep']) {
    it(`handles display sleep on the current virtual session when it will ${action}`, t => {
        const h = wireClient(t, { highPerformance: true, readOnly: true });
        h.rfb._mirraWindowsViewer = true;
        h.receive(serverInit(0, true));
        h.rfb._ardEncryptionEnabled = true;
        h.rfb._ardHpOnState('streaming');
        h.rfb._ardHp.state = 'streaming';
        h.receive(stateChange(5));
        t.mock.timers.tick(500);
        strictEqual(h.rfb._rfbConnectionState, 'connected');
        h.rfb._ardApplyDisplayInfo2({version:5, flags:21, width:1920, height:1080, displays:[]}, 0, 0);
        h.receive(stateChange(5));
        t.mock.timers.tick(499);
        strictEqual(h.rfb._rfbConnectionState, 'connected');
        if (action === 'wake') h.receive(stateChange(6));
        if (action === 'disconnect') h.rfb.disconnect();
        t.mock.timers.tick(1);
        strictEqual(h.rfb._ardDisplaySleepTimer, null);
        strictEqual(h.rfb._ardRemoteVirtualEnd, action === 'stay asleep' ? true : undefined);
        strictEqual(h.rfb._rfbConnectionState, action === 'wake' ? 'connected' : 'disconnecting');
    });
}

for (const [width,height,scale,stripes] of [[3840,2160,1,4],[1920,1080,2,4],[2560,1440,1,1]]) {
    it('selects the initial Windows AVC layout from backing pixels at '+width+'x'+height+'@'+scale, t => {
        t.mock.method(HpSession.prototype, 'start', () => {});
        const h = wireClient(t, {highPerformance:true});
        delete h.rfb._ardHpStart;
        Object.assign(h.rfb, {_mirraWindowsViewer:true, _ardHpVirtualDisplay:true,
            _ardHpDisplay:{width,height,scale}, _ardVideoCodecs:['h264'], _ardHpAudio:false});
        h.receive(serverInit(0,true));
        strictEqual(h.rfb._ardHp._requestedStripes,stripes);
        strictEqual(h.rfb._ardHp._allowStripeFallback,true);
    });
}
