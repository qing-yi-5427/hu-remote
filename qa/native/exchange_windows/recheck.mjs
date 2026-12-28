// SPDX-License-Identifier: MPL-2.0
// Exercise the actual v0.3.5 clipboard handler with synthetic event sources.
// No Windows IPC, live socket or operating-system clipboard.
import assert from 'node:assert/strict';
import {mock} from 'node:test';
import {installStudioText} from '../../../vendor/viewer/ard/studio-text.js';

export function copyRechecks() {
    const rows = [];
    let now = 0;
    const advance = (ms) => {
        now += ms;
        mock.timers.tick(ms);
    };
    mock.timers.enable({apis: ['setTimeout', 'setInterval']});
    mock.method(performance, 'now', () => now);
    try {
        for (const previous of ['none', 'automatic', 'copy'])
        for (const payload of previous === 'none' ? ['none'] : ['text', 'image', 'large'])
        for (const cut of [false, true])
        for (const blur of [false, true])
        for (const delay of [0, 159, 160, 161, 1299, 1300, 1799, 1800]) {
            let focused = true;
            let pulls = 0;
            const writes = [];
            globalThis.window = Object.assign(new EventTarget(), {
                ipc: {postMessage(raw) {
                    assert.ok(raw.startsWith('text-clipboard:'));
                    const m = JSON.parse(raw.slice('text-clipboard:'.length));
                    if (m.kind === 'write') writes.push(m.text);
                }},
            });
            globalThis.document = {hasFocus: () => focused};
            const rfb = Object.assign(new EventTarget(), {
                _rfbAppleARD: true,
                _ardEncryptionEnabled: true,
                _rfbConnectionState: 'connected',
                _asyncClipboard: {},
                _keyboard: {onkeyevent() {}},
                requestRemoteClipboard() {pulls++;},
            });
            const clip = installStudioText({
                current: () => rfb,
                sync: () => true,
                toMac: false,
                notify: () => assert.fail('unexpected status'),
            });
            clip.attach(rfb);
            const press = () => {
                const key = rfb._keyboard.onkeyevent;
                key(0xffe3, 'ControlLeft', true);
                key(cut ? 120 : 99, cut ? 'KeyX' : 'KeyC', true);
                key(cut ? 120 : 99, cut ? 'KeyX' : 'KeyC', false);
                key(0xffe3, 'ControlLeft', false);
            };
            const change = () => {
                assert.equal(rfb._perchRemoteChanged(), true);
                rfb.requestRemoteClipboard();
            };
            if (previous === 'copy') press();
            if (previous !== 'none') change();
            press();
            change();
            if (blur) {
                focused = false;
                window.dispatchEvent(new Event('blur'));
            }
            if (payload === 'text') rfb._writeClipboard('ambiguous');
            if (payload === 'image') assert.equal(rfb._perchAcceptImage(), false);
            if (payload === 'large') rfb._perchClipboardTooLarge(new Error('large'), false);
            advance(Math.min(delay, 160));
            advance(Math.max(delay - 160, 0));
            rfb._writeClipboard('verified');
            if (pulls > 2) rfb._writeClipboard('late duplicate');
            advance(161);
            rows.push({previous, payload, blur, cut, delay, pulls, writes});
            window.dispatchEvent(new Event('pagehide'));
        }
    } finally {
        mock.reset();
        delete globalThis.window;
        delete globalThis.document;
    }
    assert.equal(rows.length, 224);
    return rows;
}
