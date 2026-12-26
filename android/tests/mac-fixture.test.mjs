// Exercise the same ARD negotiation, video decoder, pasteboard and file-transfer
// code as the viewer against an isolated local peer. No display, account or adb.
import { test } from 'node:test';
import { deepStrictEqual, equal, ok } from 'node:assert/strict';
import { once } from 'node:events';
import { createConnection } from 'node:net';
import { createInterface } from 'node:readline';
import { spawn } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

Object.assign(globalThis, {
    window: globalThis, addEventListener() {}, MutationObserver: class {},
    document: {
        documentElement: {}, body: { appendChild(el) { el.parentNode = this; }, removeChild() {} },
        createElement() { return { style: {}, appendChild() {}, offsetWidth: 1 }; },
        getElementById() { return null; },
    },
});
const { default: RFB } = await import('../../vendor/viewer/noVNC/core/rfb.js');
const { default: Websock } = await import('../../vendor/viewer/noVNC/core/websock.js');
const { default: RawDecoder } = await import('../../vendor/viewer/noVNC/core/decoders/raw.js');
await import('../../vendor/viewer/ard/ard-patch.js');
const { uploadFile, downloadFile, sendClipboardImage, receiveClipboardImage } =
    await import('../../vendor/viewer/ard/mirra-transfer.js');

async function until(predicate) {
    for (let i = 0; i < 500; i++) {
        if (predicate()) return;
        await sleep(10);
    }
    throw new Error('Timed out waiting for synthetic ARD response');
}

for (const scenario of ['shared', 'virtual', 'reject-host', 'reject-login']) {
    const virtual = scenario === 'virtual';
    const reject = scenario.startsWith('reject-');
    const title = scenario === 'reject-host' ? 'changed host identity stops ARD before account login' :
        scenario === 'reject-login' ? 'wrong ARD credentials stop the session before client init' :
        'encrypted ' + scenario + ' screen, input and round trips';
    test(title, { timeout: 15000 }, async t => {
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
            const stats = JSON.parse((await lines.next()).value);
            equal(stats.authenticated, false);
            equal(stats.encrypted, false);
            equal(stats.frames, 0);
            equal(stats.keys, 0);
            if (scenario === 'reject-host') {
                equal(rfb._ardHostError, 'fixture key changed');
                equal(stats.error, undefined);
                equal(stats.closed, true);
                equal(failure, undefined);
            } else {
                equal(failure, 1);
                equal(stats.error, 'wrong-test-account');
            }
            if (proc.exitCode === null) await once(proc, 'exit');
            equal(proc.exitCode, 0);
            return;
        }
        await until(() => colors.size === 4);
        equal(rfb._ardEncryptionEnabled, true);
        equal(rfb._ardVirtualLoginGranted, virtual);
        deepStrictEqual([...colors.values()], [
            [239, 76, 89], [40, 184, 134], [64, 130, 234], [249, 192, 63],
        ]);
        rfb.sendKey(0xffe7, 'MetaLeft', true);
        rfb.sendKey(99, 'KeyC');
        rfb.sendKey(0xffe7, 'MetaLeft', false);
        rfb._sendMouse(300, 100, 4);
        rfb._sendMouse(300, 100, 0);
        rfb.enableClipboardSync(true);
        await until(() => clipboard.length > 0);
        equal(clipboard[0], 'Hu·回环 📋');
        rfb.forceClipboardPaste('Hu→Mac');
        rfb.requestRemoteClipboard();
        await until(() => clipboard.length > 1);
        equal(clipboard[1], 'Hu→Mac');
        const image = await receiveClipboardImage(rfb);
        equal(image.type, 'image/png');
        equal(image.size, 74);
        await sendClipboardImage(rfb, image);
        let echoed;
        rfb._perchAcceptImage = () => true;
        rfb._perchRemoteImage = blob => { echoed = blob; };
        rfb.requestRemoteClipboard();
        await until(() => !!echoed);
        equal(echoed.type, 'image/png');
        deepStrictEqual(await echoed.arrayBuffer(), await image.arrayBuffer());
        const dir = '/Users/fixture/Downloads/';
        // Finder receives Option-Command-C, even with clipboard sync disabled.
        if (virtual) rfb.enableClipboardSync(false);
        let selection;
        rfb._mirraFinderSelection = text => {
            selection = text;
            delete rfb._mirraFinderSelection;
            return true;
        };
        rfb.sendKey(0xffe9, 'AltLeft', true);
        rfb.sendKey(0xffeb, 'MetaLeft', true);
        rfb.sendKey(99, 'KeyC');
        rfb.sendKey(0xffeb, 'MetaLeft', false);
        rfb.sendKey(0xffe9, 'AltLeft', false);
        if (virtual) rfb.requestRemoteClipboard();
        await until(() => !!selection);
        equal(selection, dir + 'hu-loopback.txt');
        equal(clipboard.length, 2);
        const canned = await downloadFile(rfb, selection);
        equal(await canned.blob.text(), 'Hu Android file round-trip\n');
        const bytes = Uint8Array.from({ length: 67384 }, (_, i) => i & 255);
        const file = new File([bytes], '往返.bin');
        equal(await uploadFile(rfb, file, dir), file.name);
        const result = await downloadFile(rfb, dir + file.name);
        deepStrictEqual(new Uint8Array(await result.blob.arrayBuffer()), bytes);

        // Prevent a delayed full update on this synthetic socket.
        rfb._rfbConnectionState = 'disconnected';
        socket.end();
        const stats = JSON.parse((await lines.next()).value);
        equal(stats.error, undefined);
        equal(stats.closed, true);
        deepStrictEqual(stats.chords, { 'cmd+c': 2, 'opt+c': 1 });
        equal(stats.finderCopies, 1);
        equal(stats.held, 0);
        equal(stats.right, 1);
        equal(stats.buttons, 0);
        equal(stats.matchingText, 1);
        equal(stats.imageToMac, 1);
        equal(stats.imageFromMac, 1);
        equal(stats.downloads.at(-1).echoed, true);
        equal(stats.uploads[0].bytes, bytes.length);
        if (proc.exitCode === null) await once(proc, 'exit');
        equal(proc.exitCode, 0);
    });
}
