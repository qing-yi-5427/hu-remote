// SPDX-License-Identifier: MPL-2.0
// Based on android/tests/{mac-fixture-client,hp-loopback}.mjs.
// This is a QA client. Only the browser surfaces, transport adapters and
// final presentation are replaced. Login, encryption, media negotiation,
// SRTP, assembly, noVNC input and Studio controls use v0.3.5 directly.
import assert from 'node:assert/strict';
import {createSocket} from 'node:dgram';
import {once} from 'node:events';
import {readFileSync} from 'node:fs';
import {createConnection} from 'node:net';
import {setTimeout as delay} from 'node:timers/promises';

const local = '127.0.0.1';
const trace = JSON.parse(readFileSync(process.env.HU_INPUT_TRACE, 'utf8'));
const [width, height] = trace.size;
const port = Number(process.env.HU_INPUT_PEER);
assert(Number.isInteger(port) && port > 0 && port <= 65535);
const targets = (process.env.HU_INPUT_PORTS || '').split(',').map(Number);

function viewer() {
    return Object.assign(new EventTarget(), {
        location:new URL('http://127.0.0.1/viewer/'), closest:() => true, crypto:globalThis.crypto,
        ipc:{postMessage() { throw Error('unexpected desktop IPC'); }},
    });
}
function makeDocument() { return Object.assign(new EventTarget(), {
    hidden:false, hasFocus:() => true, documentElement:{}, releaseCapture() {},
    body:{appendChild(item) { item.parentNode = this; }, removeChild() {}},
    createElement() { return {style:{}, appendChild() {}, offsetWidth:1, remove() {}}; },
    getElementById() { return null; },
}); }
let document = makeDocument();
Object.assign(globalThis, {
    window:viewer(), document, location: new URL('http://127.0.0.1/viewer/'), addEventListener() {},
    cancelAnimationFrame() {}, MutationObserver:class { observe() {} disconnect() {} },
});
const {default:RFB} = await import('../../../vendor/viewer/noVNC/core/rfb.js');
const {getKeysym} = await import('../../../vendor/viewer/noVNC/core/input/util.js');
const {default:Display} = await import('../../../vendor/viewer/noVNC/core/display.js');
const {default:Websock} = await import('../../../vendor/viewer/noVNC/core/websock.js');
const {default:RawDecoder} = await import('../../../vendor/viewer/noVNC/core/decoders/raw.js');
const {HpSession, MEDIA_SUBPROTOCOL} = await import('../../../vendor/viewer/ard/hp/session.js');
await import('../../../vendor/viewer/ard/ard-patch.js');
const {controls} = await import('../../../vendor/viewer/ard/desk-controls.js');
const {installStudioText} = await import('../../../vendor/viewer/ard/studio-text.js');

// The legacy JS 'ard-media' protocol wraps an encrypted UDP datagram
// with its channel byte. Do not direct any packet to a server-supplied
// address: the fixture's own ports must match the announced pair.
class LocalDatagrams {
    protocol = MEDIA_SUBPROTOCOL;
    channels = [];
    constructor() {
        assert(trace.hp && targets.length === 2 && targets.every(p => Number.isInteger(p) && p >= 1024 && p < 65536));
        for (const ch of [0,1]) {
            const udp = createSocket('udp4');
            udp.on('message', (bytes, info) => {
                if (info.address !== local || info.port !== targets[ch]) return;
                const data = new Uint8Array(1 + bytes.length);
                data[0] = ch;
                data.set(bytes, 1);
                this.onmessage?.({data:data.buffer});
            });
            udp.bind({address:local, port:5900+ch, exclusive:true});
            this.channels.push(udp);
        }
        Promise.all(this.channels.map(sock => once(sock,'listening'))).then(() => {
            this.channels.forEach(udp => udp.setRecvBufferSize(4 << 20));
            this.onopen?.();
        });
    }
    send(bytes) {
        const packet = Buffer.from(bytes);
        if (packet[0] === 2) {
            assert.deepEqual([packet.readUInt16BE(1), packet.readUInt16BE(3)], targets);
        } else {
            const ch = packet[0];
            assert(ch === 0 || ch === 1);
            this.channels[ch].send(packet.subarray(1), targets[ch], local);
        }
    }
    close() {
        this.channels.splice(0).forEach(udp => udp.close());
    }
}

const bounds = {left:0, top:0, width, height, right:width, bottom:height};
let pixels = 0;
const display = Object.assign(Object.create(Display.prototype), {
    _scale:1, pending:() => false, flip() {}, blitImage() { pixels++; },
});
const rfb = Object.assign(Object.create(RFB.prototype), {
    _sock:new Websock(), _listeners:new Map(), _rfbConnectionState:'connecting',
    _rfbInitState:'ProtocolVersion', _rfbRSAAESAuthenticationState:null,
    _rfbCredentials:{username:'fixture', password:'fixture-pass'},
    _ardVerifyHost: async der => assert(der.length > 200),
    _ardVirtualLogin:trace.virtualLogin ? 2 : 0, _mirraWindowsViewer:true, _ardRequireVirtual:trace.virtualLogin,
    _ardRequireHighPerf:trace.hp, _ardQualityPreset:trace.hp ? 'highperf' : undefined,
    _ardHpAllowed:trace.hp, _ardHpMediaUrl:trace.hp ? 'ws://127.0.0.1/media' : null,
    _ardHpDisplay:trace.hp ? {width:width / 2, height:height / 2, scale:2} : null,
    _ardVideoCodecs:['h264'], _ardHpAudio:false, _flushing:false,
    _canvas:{style:{}, getBoundingClientRect:() => bounds, setCapture() {}}, _viewOnly:false,
    _keyboard:{grab() {}, ungrab() {}}, _asyncClipboard:{grab() {}, ungrab() {}},
    _remoteCapsLock:null, _remoteNumLock:null,
    _mouseMoveTimer:null, _mouseMoveInterval:0, _mouseLastMoveTime:0, _mouseButtonMask:0,
    _resize(w,h) {
        this._fbWidth = display._fbWidth = w;
        this._fbHeight = display._fbHeight = h;
        display._viewportLoc = {x:0,y:0,w,h};
    },
    _updateScale() {}, _disconnect() { this._sock.close(); },
    _writeClipboard() {}, _display:display,
    _decoders:{0:new RawDecoder()}, _FBU:{rects:0, encoding:null},
});

let mediaFailure;
const start = HpSession.prototype.start;
HpSession.prototype.start = function(options) {
    this._WebSocket = LocalDatagrams;
    // A headless output needs no browser-side decoder preparation.
    this._prepareAvc = this._prepareHevc = undefined;
    const onState = this._onState;
    this._onState = (state, reason) => {
        if (state === 'failed') mediaFailure = {
            reason, packets:this.stats.videoPackets, pictures:this.stats.pictures,
            keys:this.stats.keyPictures, rejected:this.stats.authFailures,
        };
        return onState(state,reason);
    };
    this._createSink = opts => {
        let ready = false, frame;
        const received = new Set();
        return {
            close() {}, stats:{}, backlog:0,
            push(picture) {
                assert.equal(picture.codec, 'h264');
                if (ready) return;
                if (picture.frame !== frame) {
                    frame = picture.frame;
                    received.clear();
                }
                // The four bands are consecutive access units from one
                // H.264 encoder. Only band zero is an IDR in this fixture.
                if (!received.size && (!picture.key || picture.stripe !== 0)) return;
                assert.equal(picture.stripe, received.size);
                received.add(picture.stripe);
                if (received.size !== opts.stripes) return;
                if (trace.mediaOnly) {
                    assert(rfb.viewOnly && rfb._ardVirtualMediaPending, 'input not gated');
                    rfb.sendKey(97, 'KeyA', true);
                    rfb.sendKey(97, 'KeyA', false);
                    rfb._sendMouse(2,3,1);
                    rfb._sendMouse(2,3,0);
                }
                if (rfb._ardBeforeHpReveal(opts.width, opts.height)) {
                    ready = true;
                    rfb._ardFinishedHpReveal();
                    opts.onFirstFrame();
                }
            },
        };
    };
    return start.call(this, options);
};

const echo = trace.echo ? (await import('./echo.mjs')).bindEcho(rfb,trace.echo) : null;
const socket = createConnection({host:local, port});
socket.setNoDelay(true);
const channel = {
    send(bytes) { socket.write(Buffer.from(bytes)); },
    close() { socket.end(); this.readyState = WebSocket.CLOSED; },
    readyState:WebSocket.OPEN, binaryType:'', protocol:'',
    get bufferedAmount() { return socket.writableLength; },
    onmessage:null, onopen:null, onerror:null, onclose:null,
};
rfb._sock.attach(channel);
rfb._sock.on('message', () => rfb._handleMessage());
socket.on('data', bytes => channel.onmessage({data:Uint8Array.from(bytes).buffer}));

async function ready() {
    for (let i=0; i<1000; i++) {
        if (trace.hp ? rfb._ardHp?.state === 'streaming' : pixels >= 4) break;
        if (socket.destroyed || mediaFailure || rfb._ardHp?.state === 'failed') break;
        await delay(10);
    }
    assert(rfb._ardEncryptionEnabled && rfb._ardHostVerified, `full session encryption: ${rfb._rfbInitState}, ${rfb._rfbConnectionState}`);
    if (trace.hp) {
        assert.equal(rfb._ardHp?.state, 'streaming', JSON.stringify(mediaFailure) || 'no media');
        assert(rfb._ardReportedVirtual && rfb._ardVirtualDisplayAsked && !rfb._ardVirtualMediaPending);
        assert.deepEqual(rfb._ardHpPointerBacking, {width,height});
    } else {
        assert(pixels >= 4 && !rfb._ardHp, 'initial RFB image');
    }
    assert(!rfb.viewOnly);
}

function barrier() {
    return new Promise((resolve,reject) => {
        const limit = setTimeout(() => reject(Error('missing synthetic peer ACK')),3000);
        rfb._writeClipboard = () => { clearTimeout(limit); resolve(); };
        rfb.requestRemoteClipboard();
    });
}

const timings = [];
async function testScene(scene) {
    const [x,y,w,h] = scene.crop;
    // macOS and noVNC may represent a 2x HP virtual screen in points
    // before receiving the full backing extent. Keep the test in points
    // so that the old backing-pixel conversion is actually exercised.
    const ratio = trace.hp ? 2 : 1;
    display._fbWidth = width / ratio;
    display._fbHeight = height / ratio;
    display._viewportLoc = {x:x/ratio,y:y/ratio,w:w/ratio,h:h/ratio};
    display._scale = scene.scale * ratio;
    bounds.width = bounds.right = w * scene.scale;
    bounds.height = bounds.bottom = h * scene.scale;
    globalThis.window = viewer();
    document = globalThis.document = makeDocument();
    window.devicePixelRatio = scene.dpi;
    window.macdeskSettings = {
        capsLockPassthrough:!!scene.passthrough,
        keyboardPointer:!!scene.keyboard,
    };
    document.pointerLockElement = scene.locked ? rfb._canvas : null;
    rfb._keyboard.onkeyevent = rfb._handleKeyEvent.bind(rfb);
    installStudioText({current:() => rfb, sync:() => false, modifierLayout:scene.layout || 'mco', notify() {}}).attach(rfb);
    controls({rfb, connected:true});
    const emit = (type,fields) => window.dispatchEvent(Object.assign(new Event(type), fields));
    let buttons = 0, caps = false;
    function send([kind,a,b,c,d,e]) {
        if (kind === 'move' || kind === 'down' || kind === 'up') {
            if (kind === 'down') buttons |= a;
            if (kind === 'up') buttons &= ~a;
            const type = 'mouse'+kind;
            if (scene.locked) {
                emit(type, {buttons});
            } else {
                rfb._handleMouse({type, buttons, clientX:kind === 'move' ? a : b,
                    clientY:kind === 'move' ? b : c, stopPropagation() {}, preventDefault() {}});
            }
        } else if (kind === 'relative') {
            emit('mousemove', {buttons, movementX:a, movementY:b});
        } else if (kind === 'unlock') {
            document.pointerLockElement = null;
            document.dispatchEvent(new Event('pointerlockchange'));
        } else if (kind === 'arrow') {
            emit(b ? 'keydown' : 'keyup', {key:a, repeat:!!c});
        } else if (kind === 'wheel') {
            rfb._handleWheel({deltaX:a,deltaY:b,deltaMode:c,clientX:d,clientY:e,stopPropagation() {},preventDefault() {}});
        } else if (kind === 'altgr') {
            rfb._keyboard.onkeyevent(0xfe03, 'AltRight', a, null, caps);
        } else if (kind === 'location') {
            const location = a.startsWith('Numpad') ? 3 : 0;
            const keysym = getKeysym({code:a, key:b, location});
            assert.ok(Number.isInteger(keysym), a);
            rfb._keyboard.onkeyevent(keysym, a, d, null, caps);
        } else if (kind === 'key') {
            if (a === 'CapsLock' && d && !e) caps = !caps;
            rfb._keyboard.onkeyevent(c, a, d, null, caps);
        } else {
            throw Error(kind);
        }
    }
    try {
        for (const row of scene.rows) {
            if (row[0] === 'arrow' && row[4]) await delay(row[4]);
            const started = process.hrtime.bigint();
            if (row[0] === 'burst') row.slice(1).forEach(send);
            else send(row);
            await barrier();
            timings.push(Number(process.hrtime.bigint() - started));
        }
        assert.equal(rfb._mouseButtonMask,0);
    } finally {
        window.dispatchEvent(new Event('pagehide'));
    }
}

try {
    await ready();
    await barrier();
    if (echo) await echo();
    else if (trace.files) {
        const {run} = await import('../exchange_windows/limits.mjs');
        await run(rfb,trace.files);
        await barrier();
    } else {
        for (const scene of trace.scenes) await testScene(scene);
        console.log("INPUT_NS=" + JSON.stringify(timings));
    }
    if (trace.hp) {
        assert.equal(rfb._ardHp.state, 'streaming');
        assert.equal(rfb._ardHp.stats.authFailures, 0);
    }
} finally {
    rfb._ardHp?.close();
    rfb._rfbConnectionState = 'disconnected';
    socket.end();
}
