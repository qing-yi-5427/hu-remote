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

    for (const first of [1, 2]) for (const released of [1, 2])
    for (const both of [false, true]) for (const split of [false, true])
    for (const stale of [false, true]) {
        const shift = (side, down) => ['Shift' + (side === 1 ? 'Left' : 'Right'), 'Shift', down, side];
        const strokes = [shift(first, true), shift(3 - first, true), shift(released, false)];
        if (both) strokes.push(shift(3 - released, false));
        strokes.push(shift(released, true), shift(released, false));
        emit(['doubleShift', first, released, both, split, stale, trace(strokes)]);
    }

    for (const [code, slot, scan, extended] of [
        ['KeyN', 'N', 0x31, false], ['KeyI', 'I', 0x17, false],
        ['Space', 'Space', 0x39, false], ['Enter', 'Enter', 0x1c, false],
        ['ArrowLeft', 'ArrowLeft', 0x4b, true], ['Backspace', 'Backspace', 0x0e, false],
        ['Escape', 'Escape', 0x01, false], ['Digit1', '1', 0x02, false],
    ]) for (const split of [false, true]) {
        const strokes = [[code, 'Process', true], [code, 'Process', false]];
        emit(['imeProcess', slot, scan, extended, split, trace(strokes)]);
    }

    // Dedicated Japanese and Korean keys are absent from egui's logical
    // set. Keep the original physical code on keyup across a layout change.
    for (const [code, key, vk, layout] of [
        ['Convert', 'Convert', 0x1c, 0x0411], ['NonConvert', 'NonConvert', 0x1d, 0x0411],
        ['KanaMode', 'KanaMode', 0x15, 0x0411], ['Lang2', 'KanjiMode', 0x19, 0x0411],
        ['Lang3', 'Katakana', 0xf1, 0x0411], ['Lang1', 'HangulMode', 0x15, 0x0412],
        ['Lang2', 'HanjaMode', 0x19, 0x0412], ['Lang1', 'JunjaMode', 0x17, 0x0412],
    ]) for (const changed of [false, true]) for (const repeat of [false, true])
    for (const split of [false, true]) {
        const other = layout === 0x0411 ? 0x0412 : 0x0411;
        const strokes = [[code, key, true]];
        if (repeat) strokes.push([code, key, true]);
        strokes.push([code, changed ? 'Unidentified' : key, false]);
        emit(['conversion', vk, layout, changed ? other : layout, repeat, split, trace(strokes)]);
    }

    // With no local text egui may emit neither Paste nor a keydown.
    // A Process-down still owns its matching up on the original keyboard.
    for (const side of [1, 2]) for (const ordinaryUp of [false, true])
    for (const split of [0, 1, 2]) {
        const ctrl = side === 1 ? 'ControlLeft' : 'ControlRight';
        const strokes = [
            [ctrl, 'Control', true, side], ['KeyV', 'Process', true],
            ['KeyV', ordinaryUp ? 'v' : 'Process', false], [ctrl, 'Control', false, side],
        ];
        emit(['imeNoPaste', side, ordinaryUp, split, trace(strokes)]);
    }
}
