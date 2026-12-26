import { deepStrictEqual, strictEqual, ok } from 'node:assert';
import { test } from 'node:test';
import { fixedWindowCss, parseFixedWindow } from '../studio-fixed-window.js';
import { fixedWindowDisplay, virtualDisplayFor } from '../hp/virtual-display.js';

test('accepts pasted Windows dimensions across supported separators and orientations', () => {
    for (const value of ['2560*1440', '2560x1440', ' 2560 × 1440 ', '2560X1440']) {
        deepStrictEqual(parseFixedWindow(value), {width:2560, height:1440});
    }
    deepStrictEqual(parseFixedWindow('5120×1440'), {width:5120, height:1440});
    deepStrictEqual(parseFixedWindow('1441×2561'), {width:1441, height:2561});
    deepStrictEqual(parseFixedWindow('16384×16384'), {width:16384, height:16384});
    for (const value of ['639x480', '640x479', '16385x480', '640x16385', '1e3x1024', '640 480', '640*480px']) {
        strictEqual(parseFixedWindow(value), null);
    }
});

test('fixed CSS dimensions and caption boundary keep exact client pixels across DPR changes', () => {
    for (const size of [parseFixedWindow('2560×1440'), parseFixedWindow('5120×1440'), parseFixedWindow('1441×2561')]) {
        for (const dpr of [1, 1.25, 1.5, 1.75, 2]) {
            const css = fixedWindowCss(size, 38, dpr);
            strictEqual(Math.round(parseFloat(css['--desk-fixed-width']) * dpr), size.width);
            strictEqual(Math.round(parseFloat(css['--desk-fixed-height']) * dpr), size.height);
            strictEqual(Math.round(parseFloat(css['--desk-fixed-top']) * dpr), Math.round(38 * dpr));
        }
    }
});

test('a resized or maximized local viewport scales a fixed display without cropping it', () => {
    const size = Object.freeze(parseFixedWindow('2560×1440'));
    const original = fixedWindowCss(size, 38, 1.5);
    deepStrictEqual(fixedWindowCss(size, 38, 1.5, {width:1707, height:998}), original);
    for (const viewport of [{width:840,height:575}, {width:1707,height:720}, {width:2560,height:1440}]) {
        const css = fixedWindowCss(size, 38, 1.5, viewport);
        strictEqual(css['--desk-fixed-width'], '100%');
        strictEqual(css['--desk-fixed-height'], 'calc(100% - var(--desk-fixed-top))');
        strictEqual(css['--desk-fixed-top'], original['--desk-fixed-top']);
    }
    deepStrictEqual(fixedWindowCss(size, 38, 1.5, {width:1707, height:998}), original);
});

test('screen-size and encoder limits affect only the selected Mac desktop', () => {
    for (const [text, expected] of [
        ['5120×1440', [4096,1152,2]], ['1440×2560', [1296,2304,1]],
        ['16384×480', [4096,480,1]], ['640×16384', [800,2304,1]],
    ]) {
        const size = parseFixedWindow(text);
        const display = fixedWindowDisplay(size, 1.5, {width:1920, height:1080});
        const mode = virtualDisplayFor(display).modes[0];
        deepStrictEqual([mode.pixelWidth, mode.pixelHeight, display.scale], expected);
        ok(mode.pixelWidth * mode.pixelHeight <= 3840 * 2160);
        const css = fixedWindowCss(size, 38, 1.5);
        strictEqual(Math.round(parseFloat(css['--desk-fixed-width']) * 1.5), size.width);
        strictEqual(Math.round(parseFloat(css['--desk-fixed-height']) * 1.5), size.height);
    }
});

test('a nearby exact Retina aspect covers all pixels of a 2560×1440 window at 150% DPI', () => {
    const size = parseFixedWindow('2560×1440');
    const display = fixedWindowDisplay(size, 1.5, {width:2560, height:1440});
    const {width, height, pixelWidth, pixelHeight} = virtualDisplayFor(display).modes[0];
    deepStrictEqual([width, height, pixelWidth, pixelHeight], [1696, 954, 3392, 1908]);
    strictEqual(pixelWidth * size.height, pixelHeight * size.width);
});
