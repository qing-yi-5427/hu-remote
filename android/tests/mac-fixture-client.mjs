// An encrypted ARD client connected only to an ephemeral loopback peer.
import { equal, ok } from 'node:assert/strict';
import { once } from 'node:events';
import { createConnection } from 'node:net';
import { createInterface } from 'node:readline';
import { spawn } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

Object.assign(globalThis, {
    window: globalThis, addEventListener() {},
    MutationObserver: class { observe() {} disconnect() {} },
    document: {
        addEventListener() {},
        documentElement: {}, body: { appendChild(el) { el.parentNode = this; }, removeChild() {} },
        createElement() { return { style: {}, appendChild() {}, remove() {}, offsetWidth: 1 }; },
        getElementById() { return null; },
    },
});
const { default: RFB } = await import('../../vendor/viewer/noVNC/core/rfb.js');
const { default: Websock } = await import('../../vendor/viewer/noVNC/core/websock.js');
const { default: RawDecoder } = await import('../../vendor/viewer/noVNC/core/decoders/raw.js');
await import('../../vendor/viewer/ard/ard-patch.js');

export async function until(predicate) {
    for (let i = 0; i < 500; i++) {
        if (predicate()) return;
        await sleep(10);
    }
    throw new Error('Timed out waiting for synthetic ARD response');
}

export async function openPeer(t, scenario) {
    const virtual = scenario === 'virtual';
    const reject = scenario.startsWith('reject-');
    const proc = spawn(process.env.HU_PYTHON || 'python', [
        '-B', fileURLToPath(new URL('mac_fixture.py', import.meta.url)), '--once', '--ephemeral',
    ], { windowsHide: true, stdio: ['ignore', 'pipe', 'inherit'] });
    t.after(() => proc.kill());
    const lines = createInterface({ input: proc.stdout })[Symbol.asyncIterator]();
    const ready = JSON.parse((await lines.next()).value);
    ok(ready.ready);
    const socket = createConnection({ host: '127.0.0.1', port: ready.port });
    t.after(() => socket.destroy());
    socket.setNoDelay(true);
    const channel = {
        send(bytes) { socket.write(Buffer.from(bytes)); },
        close() { socket.end(); this.readyState = WebSocket.CLOSED; },
        readyState: WebSocket.OPEN,
        binaryType: '', protocol: '', onmessage: null, onopen: null, onerror: null, onclose: null,
    };
    const colors = new Map(), clipboard = [];
    const rfb = Object.assign(Object.create(RFB.prototype), {
        _sock: new Websock(), _listeners: new Map(), _rfbConnectionState: 'connecting',
        _rfbInitState: 'ProtocolVersion', _rfbRSAAESAuthenticationState: null,
        _rfbCredentials: { username: 'fixture', password: scenario === 'reject-login' ? 'wrong' : 'fixture-pass' },
        _ardVerifyHost: async der => {
            ok(der.length > 200);
            if (scenario === 'reject-host') throw Error('fixture key changed');
        },
        _ardVirtualLogin: virtual ? 2 : 0, _mirraWindowsViewer: true, _ardRequireVirtual: virtual,
        _flushing: false, _canvas: { style: {} }, _viewOnly: false,
        _keyboard: { grab() {} }, _asyncClipboard: { grab() {} },
        _resize(w, h) { this._fbWidth = w; this._fbHeight = h; },
        _disconnect() { this._sock.close(); },
        _writeClipboard(text) { clipboard.push(text); },
        _decoders: { 0: new RawDecoder() }, _FBU: { rects: 0, encoding: null },
        _display: {
            pending() { return false; }, flip() {},
            absX(x) { return x; }, absY(y) { return y; },
            blitImage(x, y, w, h, bytes) {
                if (w === 480 && (y === 0 || y === 300)) {
                    colors.set(x + ',' + y, Array.from(bytes.slice(0, 3)));
                }
            },
        },
    });
    rfb._sock.attach(channel);
    let failure;
    rfb.addEventListener('securityfailure', e => { failure = e.detail.status; });
    rfb._sock.on('message', () => rfb._handleMessage());
    socket.on('data', bytes => channel.onmessage({ data: Uint8Array.from(bytes).buffer }));
    if (reject) {
        await until(() => !!rfb._ardHostError || !!failure);
    } else {
        await until(() => colors.size === 4);
        equal(rfb._ardEncryptionEnabled, true);
        equal(rfb._ardVirtualLoginGranted, virtual);
    }
    async function finish() {
        if (!reject) {
            // Prevent a delayed full update on this synthetic socket.
            rfb._rfbConnectionState = 'disconnected';
            socket.end();
        }
        const stats = JSON.parse((await lines.next()).value);
        if (proc.exitCode === null) await once(proc, 'exit');
        equal(proc.exitCode, 0);
        return stats;
    }
    return { rfb, colors, clipboard, failure, finish };
}
