import { deepStrictEqual, strictEqual } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { nativeOverlayPlacement } from '../hp/video-sink.js';
import { bindFullscreenReveal, bindTitleBar } from '../studio-title-bar.js';

function classes() {
    const tokens = new Set();
    return {add: token => tokens.add(token), remove: token => tokens.delete(token), contains: token => tokens.has(token)};
}

function fixture() {
    const output = [];
    const capture = [];
    const bar = {
        setPointerCapture(id) { capture.push(id); },
        releasePointerCapture(id) { capture.push(-id); },
    };
    bindTitleBar(bar, action => output.push(action));
    const send = (type, changes = {}) => bar[`on${type}`]({
        pointerType: 'mouse', pointerId: 7, button: 0, buttons: 1,
        clientX: 100, clientY: 20, target: { closest: () => null }, ...changes,
    });
    return { send, output, capture };
}

test('still primary presses and minor jitter leave both clicks for maximize', () => {
    const { send, output } = fixture();
    for (let i = 0; i < 2; i++) {
        send('pointerdown');
        send('pointermove', { clientX: 102 });
        send('pointerup');
    }
    deepStrictEqual(output, []);
    send('dblclick');
    deepStrictEqual(output, ['maximize']);
});

test('movement hands off to native drag once after releasing capture', () => {
    const { send, output, capture } = fixture();
    send('pointerdown');
    send('pointermove', { clientY: 25 });
    send('pointermove', { clientY: 37 });
    deepStrictEqual(capture, [7, -7]);
    deepStrictEqual(output, ['drag']);
});

test('caption controls, other mouse buttons, and canceled presses do not drag or maximize', () => {
    const { send, output } = fixture();
    const target = { closest: () => ({}) };
    send('pointerdown', { target });
    send('pointermove', { clientX: 116 });
    send('dblclick', { target });
    send('pointerdown', { button: 2 });
    send('pointermove', { clientX: 116 });
    send('dblclick', { button: 2 });
    send('pointerdown');
    send('pointercancel');
    send('pointermove', { clientX: 116 });
    deepStrictEqual(output, []);
});

test('the startup and active pages both wire the caption button to native fullscreen', async () => {
    for (const page of ['start.html', 'ard.html']) {
        const messages = [];
        const element = () => ({
            children: [],
            append(...children) { this.children.push(...children); },
            prepend(...children) { this.children.unshift(...children); },
            setAttribute(name, value) { this[name] = value; },
        });
        Object.assign(globalThis, {
            MutationObserver: class { observe() {} },
            window: { perchDeskColorScheme: 'dark', ipc: { postMessage(message) { messages.push(message); } }, addEventListener() {} },
            document: {
                createElement: element, body: element(), documentElement: {classList:classes(), style:{}},
                getElementById: () => null, querySelectorAll: () => [], addEventListener() {},
            },
            location: new URL(`http://localhost/fixture/${page}`),
        });
        try {
            await import(new URL(`../../studio.js?page=${page}`, import.meta.url));
            strictEqual(document.documentElement.style.colorScheme, 'dark');
            const caption = document.body.children[0].children.at(-1);
            strictEqual(caption.className, 'deskCaption');
            const border = document.body.children.find(el => el.id === 'deskResize');
            strictEqual(border['aria-hidden'], 'true');
            const directions = ['nw', 'n', 'ne', 'w', 'e', 'sw', 's', 'se'];
            deepStrictEqual(border.children.map(grip => grip.className), directions);
            for (const grip of border.children) {
                grip.onpointerdown({ button: 2 });
                grip.onpointerdown({ button: 0, isPrimary: false });
                document.pointerLockElement = {};
                grip.onpointerdown({ button: 0 });
                document.pointerLockElement = null;
                const calls = [];
                grip.onpointerdown({ button: 0, preventDefault: () => calls.push('prevent'),
                    stopPropagation: () => calls.push('stop') });
                deepStrictEqual(calls, ['prevent', 'stop']);
            }
            deepStrictEqual(messages.splice(1), directions.map(edge => 'resize:' + edge));
            const fullscreen = caption.children.find(button => button.id === 'deskFullscreenButton');
            strictEqual(fullscreen['aria-pressed'], 'false');
            fullscreen.onclick();
            deepStrictEqual(messages, ['window-state', 'fullscreen']);
            if (page === 'ard.html') {
                const actions = document.body.children[0].children.at(-2);
                const mini = actions.children.find(button => button['aria-pressed'] === 'false');
                mini.getAttribute = name => mini[name];
                mini.setAttribute('aria-pressed', 'true');
                window.dispatchEvent = e => messages.push(e.type);
                mini.onclick();
                deepStrictEqual(messages.slice(2), ['deskminirestore', 'mini']);
            }
        } finally {
            delete globalThis.MutationObserver;
            delete globalThis.window;
            delete globalThis.document;
            delete globalThis.location;
        }
    }
});

function fullscreenFixture(t) {
    t.mock.timers.enable({apis:['setTimeout']});
    let now = 0;
    t.mock.method(performance, 'now', () => now);
    const seen = new Map(), root = {classList:classes()}, bar = {classList:classes(), offsetHeight:38};
    let onClassChange;
    const listen = (name, handler, options) => {
        if (name.startsWith('pointer') && name !== 'pointerlockchange') deepStrictEqual(options, {capture:true, passive:true});
        seen.set(name, handler);
    };
    Object.assign(globalThis, {
        document: {documentElement:root, addEventListener:listen},
        window: {addEventListener:listen},
        MutationObserver: class { constructor(handler) { onClassChange = handler; } observe() {} },
    });
    t.after(() => {
        delete globalThis.document;
        delete globalThis.window;
        delete globalThis.MutationObserver;
    });
    bindFullscreenReveal(bar);
    return {
        full(value) { root.classList[value ? 'add' : 'remove']('deskFullscreen'); onClassChange(); },
        shown: () => bar.classList.contains('deskBarRevealed'),
        tick(ms) { now += ms; t.mock.timers.tick(ms); },
        send(name, input = {}) {
            seen.get(name)({clientX:300, clientY:0.5, pointerType:'mouse', pointerId:1, button:0, buttons:0, ...input});
        },
    };
}

test('fullscreen edge dwell can reveal anywhere without intercepting a quick click or drag', t => {
    const {full, shown, tick, send} = fullscreenFixture(t);
    full(true);
    send('pointermove', {clientX:1});
    tick(349);
    strictEqual(shown(), false);
    send('pointerdown', {clientX:1, buttons:1});
    send('pointerup', {clientX:1});
    tick(350);
    strictEqual(shown(), false);
    send('pointermove', {clientX:1100, buttons:1});
    tick(350);
    strictEqual(shown(), false);
    send('pointermove', {clientX:1100});
    tick(350);
    strictEqual(shown(), true);
    send('pointermove', {clientY:60});
    strictEqual(shown(), false);
});

test('stationary hover survives fullscreen entry and is canceled by leaving or exiting', t => {
    const {full, shown, tick, send} = fullscreenFixture(t);
    send('pointermove');
    full(true);
    tick(350);
    strictEqual(shown(), true);
    full(false);
    strictEqual(shown(), false);
    full(true);
    send('pointerout', {relatedTarget:null});
    tick(350);
    strictEqual(shown(), false);
    send('pointermove');
    send('pointermove', {clientY:5});
    tick(350);
    strictEqual(shown(), false);
});

test('touch taps stay remote; deliberate touch holds and pen hover can reveal the bar', t => {
    const {full, shown, tick, send} = fullscreenFixture(t);
    const touch = {pointerType:'touch'};
    full(true);
    send('pointerdown', touch);
    tick(200);
    send('pointerup', touch);
    strictEqual(shown(), false);
    send('pointerdown', touch);
    tick(400);
    send('pointerup', touch);
    strictEqual(shown(), true);
    send('pointerdown', {...touch, clientY:70});
    strictEqual(shown(), false);
    send('pointermove', {pointerType:'pen'});
    tick(350);
    strictEqual(shown(), true);
});

test('hidden fullscreen chrome does not reserve the first native video row', () => {
    const css = readFileSync(new URL('../../studio.css', import.meta.url), 'utf8');
    const [, hidden] = css.match(/^\.deskFullscreen #deskBar \{([^}]+)\}/m);
    strictEqual(hidden.includes('transform:translateY(-100%)'), true);
    strictEqual(hidden.includes('pointer-events:none'), true);
    const image = {left:0, top:0, width:1280, height:720};
    const viewport = {width:1280, height:720, dpr:1.5};
    deepStrictEqual(nativeOverlayPlacement(image, null, viewport, [{left:0, top:-38, right:1280, bottom:0}]),
        [0,0,1920,1080,0,0,1920,1080]);
});

test('the normal Studio viewport starts below the title bar and keeps the first remote row', () => {
    const css = readFileSync(new URL('../../studio.css', import.meta.url), 'utf8');
    const [, toolbar] = css.match(/^#deskBar \{([^}]+)\}/m);
    const [, viewport] = css.match(/^#noVNC_container \{([^}]+)\}/m);
    const [, height] = toolbar.match(/height:(\d+)px/);
    const [, top] = viewport.match(/top:(\d+)px/);
    strictEqual(viewport.includes('position:absolute'), true);
    strictEqual(top, height);
    strictEqual(viewport.includes(`height:calc(100% - ${height}px)`), true);

    const target = {left:0, top:Number(top), width:1120, height:720 - Number(top)};
    const host = {width:1120, height:720, dpr:1.5};
    const title = {left:0, right:1120, top:0, bottom:Number(height)};
    deepStrictEqual(nativeOverlayPlacement(target, null, host, [title]),
        [0,57,1680,1023,0,57,1680,1023]);
});
