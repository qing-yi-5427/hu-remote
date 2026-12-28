import { deepStrictEqual, strictEqual } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { parseDisplayRequest, virtualDisplayFor, windowModeChanged } from '../hp/virtual-display.js';

// Exercise the page's actual event handlers and debounce with a synthetic WebView.
const html = readFileSync(new URL('../../ard.html', import.meta.url), 'utf8');
const script = html.slice(html.indexOf('let ardMiniDisplay'), html.indexOf('// ardHpAudio:'));
const normal = { normalWidth: 1102, normalHeight: 664 };

function fixture(t, { fixed = false, remote = false, pendingMini = false } = {}) {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const tick = ms => t.mock.timers.tick(ms);
    const events = {}, requests = [], classes = new Set();
    const window = {
        innerWidth: 1102, innerHeight: 664, devicePixelRatio: 1.5, screen: { width: 2560, height: 1440 },
        addEventListener(name, fn) { events[name] = fn; },
    };
    const document = {
        documentElement: { classList: {
            add: c => classes.add(c), remove: c => classes.delete(c), contains: c => classes.has(c),
        } },
        addEventListener() {},
        getElementById: () => ({ getBoundingClientRect: () => ({
            width: window.innerWidth, height: window.innerHeight - (classes.has('deskFullscreen') ? 0 : 38),
        }) }),
    };
    const rfb = {
        ardHighPerformanceActive: !remote, ardOnVirtualDisplay: () => true,
        _ardHpRequestedDisplay: { width: 1102, height: 626, scale: 2 },
        _screenSize: () => ({ w: window.innerWidth, h: window.innerHeight }),
        _ardHpResize(display) {
            const { pixelWidth, pixelHeight } = virtualDisplayFor(display).modes[0];
            requests.push([pixelWidth, pixelHeight]);
            this._ardHpRequestedDisplay = display;
            return true;
        },
    };
    const UI = { rfb, getSetting: () => remote ? 'remote' : 'scale', applyResizeMode() {} };
    runInNewContext(script, {
        window, document, UI, setTimeout, clearTimeout, parseDisplayRequest, windowModeChanged,
        ardFixedDisplay: fixed && rfb._ardHpRequestedDisplay, ardResizeToWindow: !fixed,
        ardPhysicalWindow: false, ardWindowScale: 2,
    });
    const resize = (width, height, fullscreen = false) => {
        if (fullscreen) classes.add('deskFullscreen');
        else classes.delete('deskFullscreen');
        Object.assign(window, { innerWidth: width, innerHeight: height });
        events.resize();
    };
    const state = (active, dimensions) => events.deskministate({ detail: { active, ...dimensions } });
    state(true); // The button freezes remote resizing before posting the IPC.
    if (!pendingMini) {
        resize(480, 330);
        tick(300);
        deepStrictEqual(requests, []);
    }
    const click = () => events.deskminirestore();
    const reply = (dimensions = normal) => state(false, dimensions);
    const exit = () => { click(); reply(); };
    return { click, reply, exit, state, resize, tick, requests, classes, rfb };
}

test('F11 overtaking mini entry unfreezes remote resizing on the host rejection', t => {
    const { reply, resize, tick, requests, classes } = fixture(t, { pendingMini: true });
    resize(2560, 1440, true);
    tick(300);
    strictEqual(classes.has('deskMini'), true);
    deepStrictEqual(requests, []);
    reply({ normalWidth: 2560, normalHeight: 1440 });
    tick(250);
    strictEqual(classes.has('deskMini'), false);
    deepStrictEqual(requests, [[3840, 2160]]);
    resize(1280, 838);
    tick(250);
    deepStrictEqual(requests, [[3840, 2160], [2560, 1600]]);
});

test('F11 overtaking mini exit keeps the real mini window and its frozen Mac display', t => {
    const { click, state, resize, tick, requests, classes } = fixture(t);
    click();
    resize(2560, 1440, true);
    state(true, normal);
    tick(300);
    resize(480, 330);
    tick(300);
    strictEqual(classes.has('deskMini'), true);
    deepStrictEqual(requests, []);
});

for (const delay of [20, 100, 550]) {
    test('follow fullscreen ' + delay + ' ms after restoring mini without requesting the mini size', t => {
        const { exit, resize, tick, requests } = fixture(t);
        exit();
        resize(1102, 664);
        tick(delay);
        resize(2560, 1440, true);
        tick(250);
        deepStrictEqual(requests, [[3840, 2160]]);
        resize(1102, 664);
        tick(250);
        deepStrictEqual(requests, [[3840, 2160], [2204, 1252]]);
    });
}

test('coalesce maximize and manual resizing during restore, even if bounds arrive before the acknowledgement', t => {
    const { click, reply, resize, tick, requests } = fixture(t);
    click();
    resize(1102, 664);
    reply();
    resize(2560, 1392);
    tick(100);
    resize(1280, 838);
    tick(250);
    deepStrictEqual(requests, [[2560, 1600]]);
});

test('final bounds arriving before the host acknowledgement are not the old mini bounds', t => {
    const { click, reply, resize, tick, requests, classes } = fixture(t);
    click();
    resize(1600, 938);
    reply();
    tick(250);
    strictEqual(classes.has('deskMini'), false);
    deepStrictEqual(requests, [[3200, 1800]]);
});

test('a delayed WebView restore keeps the existing Mac resolution, allowing one CSS pixel of rounding', t => {
    const { exit, resize, tick, requests, classes, rfb } = fixture(t);
    rfb._ardHpRequestedDisplay = { width: 1440, height: 900, scale: 2 };
    exit();
    tick(500);
    strictEqual(classes.has('deskMini'), true);
    resize(1102, 665);
    tick(250);
    strictEqual(classes.has('deskMini'), false);
    deepStrictEqual(requests, []);
    resize(1280, 838);
    tick(250);
    deepStrictEqual(requests, [[2560, 1600]]);
});

test('fullscreen from mini and return to mini keep the original Mac display', t => {
    const { resize, tick, requests, classes } = fixture(t);
    resize(2560, 1440, true);
    tick(300);
    resize(480, 330);
    tick(300);
    strictEqual(classes.has('deskMini'), true);
    deepStrictEqual(requests, []);
});

test('a fixed display stays fixed after a quick fullscreen', t => {
    const { exit, resize, tick, requests, classes } = fixture(t, { fixed: true });
    exit();
    resize(2560, 1440, true);
    tick(250);
    strictEqual(classes.has('deskMini'), false);
    deepStrictEqual(requests, []);
});

test('Android mini without target dimensions retains the original display', t => {
    const { reply, resize, tick, requests, classes } = fixture(t);
    reply({});
    resize(1280, 838);
    tick(250);
    strictEqual(classes.has('deskMini'), false);
    deepStrictEqual(requests, []);
});

test('a quick maximize must not suppress the remote resize in standard mode', t => {
    const { exit, resize, tick, rfb } = fixture(t, { remote: true });
    exit();
    resize(2560, 1392);
    tick(250);
    strictEqual(rfb._ardRestoredScreenSize, null);
});
