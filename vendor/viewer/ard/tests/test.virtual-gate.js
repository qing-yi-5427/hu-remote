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

function wireClient(t, { requireVirtual = true, highPerformance = false, readOnly = false } = {}) {
    t.mock.timers.enable({ apis: ['setTimeout'] });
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
        _ardHpStart() { this._ardHp ??= { close() {} }; },
    });
    rfb._sock.attach(channel);
    rfb._sock.on('message', () => rfb._handleMessage());
    for (const state of ['connect', 'disconnect']) rfb.addEventListener(state, () => states.push(state));
    const receive = bytes => channel.onmessage({ data: bytes.buffer });
    const modes = () => sent.filter(bytes => bytes[0] === 0x0a).map(bytes => bytes[3]);
    return { rfb, sent, states, receive, modes };
}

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

for (const readOnly of [true, false]) {
    it(`restores ${readOnly ? 'observation' : 'control'} only when encrypted HP starts`, t => {
        const h = wireClient(t, { highPerformance: true, readOnly });
        h.receive(serverInit(0, true));
        h.rfb._ardHpOnState('streaming');
        strictEqual(h.rfb.viewOnly, true);
        deepStrictEqual(h.modes(), [0]);
        h.rfb._ardEncryptionEnabled = true;
        h.rfb._ardHpOnState('streaming');
        strictEqual(h.rfb.viewOnly, readOnly);
        deepStrictEqual(h.modes(), readOnly ? [0] : [0, 1]);
        strictEqual(h.rfb._canvas.style.opacity, '0');
    });
}
