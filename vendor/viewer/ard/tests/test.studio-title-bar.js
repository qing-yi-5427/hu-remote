import { deepStrictEqual, strictEqual } from 'node:assert';
import { test } from 'node:test';
import { bindTitleBar } from '../studio-title-bar.js';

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
            window: { ipc: { postMessage(message) { messages.push(message); } }, addEventListener() {} },
            document: {
                createElement: element, body: element(), documentElement: {},
                getElementById: () => null, querySelectorAll: () => [], addEventListener() {},
            },
            location: new URL(`http://localhost/fixture/${page}`),
        });
        try {
            await import(new URL(`../../studio.js?page=${page}`, import.meta.url));
            const caption = document.body.children[0].children.at(-1);
            strictEqual(caption.className, 'deskCaption');
            const fullscreen = caption.children.find(button => button.id === 'deskFullscreenButton');
            strictEqual(fullscreen['aria-pressed'], 'false');
            fullscreen.onclick();
            deepStrictEqual(messages, ['window-state', 'fullscreen']);
        } finally {
            delete globalThis.window;
            delete globalThis.document;
            delete globalThis.location;
        }
    }
});
