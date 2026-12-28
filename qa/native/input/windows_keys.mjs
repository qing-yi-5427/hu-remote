// SPDX-License-Identifier: MPL-2.0
// Drive the v0.3.5 DOM handlers, ARD normalization and RFB packet writer
// without attaching a keyboard listener or opening a socket.
import assert from 'node:assert/strict';
import Keyboard from '../../../vendor/viewer/noVNC/core/input/keyboard.js';
import RFB from '../../../vendor/viewer/noVNC/core/rfb.js';

function trace(edges) {
    const keyboard = new Keyboard(null);
    const keys = [];
    const packet = [];
    const rfb = {
        _mirraWindowsViewer: true,
        _rfbAppleARD: true,
        _ardEncryptionEnabled: true,
        _rfbConnectionState: 'connected',
        _viewOnly: false,
        _sock: {
            sQpush8: value => packet.push(value),
            sQpush16: value => packet.push(value),
            sQpush32: value => packet.push(value),
            flush() {
                const [tag, down, padding, symbol] = packet.splice(0);
                assert.equal(tag, 4);
                assert.equal(padding, 0);
                keys.push([symbol, Boolean(down)]);
            },
        },
    };
    keyboard.onkeyevent = (symbol, code, down) => RFB.prototype.sendKey.call(rfb, symbol, code, down);
    let stamp = 0;
    for (const [code, key, down, location = 0] of edges) {
        const event = {
            code, key, location, timeStamp: ++stamp,
            getModifierState: () => false,
            preventDefault() {}, stopPropagation() {},
        };
        if (down) keyboard._handleKeyDown(event);
        else keyboard._handleKeyUp(event);
    }
    assert.equal(packet.length, 0);
    return keys;
}

export function windowsKeyboard(row) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    Object.defineProperty(globalThis, 'navigator', {
        configurable: true,
        value: {platform: 'Win32', userAgent: 'Windows'},
    });
    try {
        vectors(fields => row(...fields));
    } finally {
        if (previous) Object.defineProperty(globalThis, 'navigator', previous);
        else delete globalThis.navigator;
    }
}

function vectors(emit) {
    for (const [dead, base, text] of [
        ['Quote', 'E', 'é'], ['Backquote', 'A', 'à'], ['BracketLeft', 'U', 'ü'],
        ['Equal', 'N', 'ñ'], ['Digit6', 'O', 'ô'], ['Quote', 'Space', "'"],
        ['Semicolon', 'C', 'č'], ['Minus', 'G', 'ğ'], ['Digit5', 'Y', 'ý'],
    ]) for (const order of ['batch', 'repaint', 'translate', 'held']) {
        const code = base === 'Space' ? 'Space' : 'Key' + base;
        const end = [dead, 'Dead', false];
        const strokes = [[dead, 'Dead', true]];
        if (order !== 'held') strokes.push(end);
        strokes.push([code, text, true], [code, base.toLowerCase(), false]);
        if (order === 'held') strokes.push(end);
        emit(['deadKey', dead, base, text, order, trace(strokes)]);
    }
}
