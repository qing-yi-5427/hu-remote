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
    deepStrictEqual(messages, []);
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

test('oversized automatic replies are quiet and manual reads fail without replacing the clipboard', async context => {
    const messages = [], notices = [];
    const rfb = session([]);
    globalThis.window = Object.assign(new EventTarget(), {
        ipc: { postMessage(message) { messages.push(message); } },
    });
    globalThis.document = { hasFocus: () => true };
    context.after(() => {
        window.dispatchEvent(new Event('pagehide'));
        delete globalThis.window;
        delete globalThis.document;
    });
    const clip = installStudioText({current: () => rfb, sync: () => true, notify: text => notices.push(text)});
    clip.attach(rfb);
    const error = new Error('too large');
    rfb._perchClipboardTooLarge(error, false);
    deepStrictEqual(notices, []);
    const panel = clip.receiveText(rfb, undefined, false);
    rfb._perchClipboardTooLarge(error, false);
    await rejects(panel, /too large/);
    clip.requestRemote();
    rfb._perchClipboardTooLarge(error, false);
    deepStrictEqual(notices, ['too large']);
    const largeText = clip.receiveText(rfb, undefined, true);
    rfb._writeClipboard('x'.repeat(1024 * 1024 + 1));
    await rejects(largeText, /超过|limit|size/i);
    const next = clip.receiveText(rfb, undefined, false);
    rfb._writeClipboard('after');
    deepStrictEqual(await next, {outcome:'panel', text:'after'});
    deepStrictEqual(messages, []);
});

for (const mode of ['pause', 'blur', 'resume', 'switch', 'manual', 'timeout']) {
    test('clipboard in flight: ' + mode, async context => {
        const messages = [], sent = [], keys = [];
        let focused = true, enabled = true, active = session(sent);
        globalThis.window = Object.assign(new EventTarget(), {
            ipc: { postMessage(message) { messages.push(JSON.parse(message.slice('text-clipboard:'.length))); } },
        });
        globalThis.document = { hasFocus: () => focused };
        context.after(() => {
            window.dispatchEvent(new Event('pagehide'));
            delete globalThis.window;
            delete globalThis.document;
        });
        active._keyboard.onkeyevent = (_, code, down) => keys.push([code,down]);
        const clip = installStudioText({ current: () => active, sync: () => enabled, ctrlCommand: true, notify() {} });
        clip.attach(active);
        if (mode === 'timeout') {
            for (const [key, down] of [['ControlLeft',true],['KeyV',true],['KeyV',false],['ControlLeft',false]])
                active._keyboard.onkeyevent(0,key,down);
            await new Promise(resolve => setTimeout(resolve, 540));
            deepStrictEqual(keys, [['MetaLeft',true],['MetaLeft',false]]);
            deepStrictEqual(sent, []);
            return;
        }
        if (mode === 'manual') enabled = false;
        const job = clip.sendLocal(mode === 'manual');
        if (mode === 'pause') enabled = false;
        if (mode === 'blur') focused = false;
        if (mode === 'resume') { enabled = false; clip.invalidate(); enabled = true; }
        if (mode === 'switch') { active = session(sent); clip.attach(active); }
        window.perchDeskClipboardResult({id:messages[0].id,sequence:3,text:'test'});
        await job;
        deepStrictEqual(sent, mode === 'manual' ? ['test'] : []);
    });
}
