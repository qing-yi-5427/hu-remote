import { test } from 'node:test';
import { deepStrictEqual, rejects, strictEqual } from 'node:assert';
import { installStudioText } from '../studio-text.js';

function session(sent) {
    return Object.assign(new EventTarget(), {
        _rfbAppleARD: true,
        _ardEncryptionEnabled: true,
        _rfbConnectionState: 'connected',
        _asyncClipboard: {},
        _keyboard: { onkeyevent() {} },
        requestRemoteClipboard() {},
        forceClipboardPaste(text) { sent.push(text); },
    });
}

test('manual panel text bypasses Windows and only a matching failed write exposes fallback text', async context => {
    const messages = [], sent = [];
    const host = Object.assign(new EventTarget(), {
        ipc: { postMessage(message) { messages.push(JSON.parse(message.slice('text-clipboard:'.length))); } },
    });
    let active = session(sent);
    globalThis.window = host;
    globalThis.document = { hasFocus: () => false };
    context.after(() => {
        host.dispatchEvent(new Event('pagehide'));
        delete globalThis.window;
        delete globalThis.document;
    });
    const clipboard = installStudioText({ current: () => active, sync: () => true, notify() {} });
    clipboard.attach(active);
    const marker = '剪贴板 🪺\r\nå';
    const readPanel = clipboard.receiveText(active, new AbortController().signal, false);
    active._writeClipboard(marker);
    deepStrictEqual(await readPanel, { outcome: 'panel', text: marker });
    deepStrictEqual(messages, []);
    strictEqual(clipboard.sendText(marker), true);
    deepStrictEqual(sent, [marker]);

    active._writeClipboard('background');
    strictEqual(messages.at(-1).requestId, undefined);
    const readWindows = clipboard.receiveText(active, new AbortController().signal, true);
    active._writeClipboard(marker);
    const id = messages.at(-1).requestId;
    host.perchDeskClipboardWriteStatus('busy', false);
    host.perchDeskClipboardWriteStatus('busy', true, id);
    deepStrictEqual(await readWindows, { outcome: 'busy', text: marker });
    const written = clipboard.receiveText(active, new AbortController().signal, true);
    active._writeClipboard(marker);
    host.perchDeskClipboardWriteStatus('written', true, messages.at(-1).requestId);
    deepStrictEqual(await written, { outcome: 'written', text: null });

    const abort = new AbortController();
    const closing = clipboard.receiveText(active, abort.signal, true);
    active._writeClipboard(marker);
    const staleId = messages.at(-1).requestId;
    abort.abort();
    await rejects(closing, { name: 'AbortError' });
    const oldSession = active;
    const switching = clipboard.receiveText(active, new AbortController().signal, false);
    active = session(sent);
    clipboard.attach(active);
    await rejects(switching, { name: 'AbortError' });
    host.perchDeskClipboardWriteStatus('busy', true, staleId);
    oldSession._writeClipboard('from the closed session');
    strictEqual(messages.at(-1).requestId, staleId);
});
