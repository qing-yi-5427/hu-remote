import { deepStrictEqual, strictEqual } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { chooseVideoCodecs } from '../hp/offer-template.js';

const launcher = new URL('../../studio.js', import.meta.url);
let launchCount = 0;

async function launch(query, actions = []) {
    const element = () => ({
        value: '', append() {}, prepend() {}, setAttribute() {}, addEventListener() {},
        getBoundingClientRect() { return {height:38}; },
        querySelector() { return { remove() {} }; },
    });
    const elements = Object.fromEntries(['start', 'server', 'mode', 'session', 'requester', 'density', 'identity', 'deskLicenseOpen',
        'fixedWindowDimensions', 'fixedWindowSize']
        .map(id => [id, element()]));
    elements.density.value = 'auto';
    let destination;
    const hostEvents = new Map();
    const send = action => {
        actions.push(action);
        if (action.startsWith('fixed-window:') && action !== 'fixed-window:reset') {
            hostEvents.get('deskfixedready')({detail: {applied:true, scale:1.5}});
        }
    };
    const submit = { disabled: true };
    elements.start.querySelector = selector => selector === '.primary' ? submit : null;
    elements.start.requestSubmit = () => {
        strictEqual(submit.disabled, false);
        elements.start.onsubmit({ preventDefault() {} });
    };
    Object.assign(globalThis, {
        MutationObserver: class { observe() {} },
        window: {ipc: {postMessage: send}, addEventListener: (name, callback) => hostEvents.set(name, callback)},
        document: {
            createElement: element, body: element(),
            documentElement: {classList:{contains: () => false}, style:{}}, addEventListener() {},
            getElementById: id => elements[id],
            querySelectorAll: () => [],
        },
        location: {
            pathname: '/fixture/start.html', search: `?start=1&${query}`,
            assign: path => { destination = new URL(path, 'http://localhost/fixture/'); },
        },
    });
    try {
        // Evaluate the actual ESM launcher on each fresh simulated page.
        await import(launcher.href + '?fixture=' + ++launchCount);
        strictEqual(document.documentElement.style.colorScheme, '');
    } finally {
        delete globalThis.MutationObserver;
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.location;
    }
    return destination.searchParams;
}

test('the start button cannot submit a plain HTML form before the launcher is ready', () => {
    const page = readFileSync(new URL('../../start.html', import.meta.url), 'utf8');
    strictEqual(/<button[^>]+class="primary"[^>]*\bdisabled\b/.test(page), true);
});

test('the selected physical keys survive normal, high-performance and SSH startup', async () => {
    for (const layout of ['cmo', 'com', 'mco', 'moc', 'ocm', 'omc']) {
        for (const mode of ['session=share', 'session=highperf', 'session=virtual&ssh=1']) {
            const params = await launch(mode + '&modifierLayout=' + layout);
            strictEqual(params.get('deskModifierLayout'), layout);
        }
    }
    const legacy = await launch('session=highperf&ctrlCommand=0');
    strictEqual(legacy.get('deskModifierLayout'), null);
    strictEqual(legacy.get('deskCtrlCommand'), '0');
});

test('startup passes exact fixed-window pixels after the native host has locked the client area', async () => {
    const actions = [];
    const fixed = await launch('session=highperf&density=fixed-window&contentWidth=1441&contentHeight=2561', actions);
    deepStrictEqual(actions, ['window-state', 'fixed-window:1441x2561:38']);
    strictEqual(fixed.get('deskFixedWidth'), '1441');
    strictEqual(fixed.get('deskFixedHeight'), '2561');
    strictEqual(fixed.get('deskFixedScale'), '1.5');
    strictEqual(fixed.get('ardSessionType'), 'highperf');

    const share = await launch('session=share&density=fixed-window&contentWidth=1441&contentHeight=2561');
    strictEqual(share.get('deskFixedWidth'), null);
});

test('the existing startup options preserve their wire values and fixed window appears only in setup', async () => {
    const choices = [
        ['auto', 'window@auto', '0'],
        ['logical', 'window@logical', '0'],
        ['physical', 'window', '1'],
        ['retina', 'window@2', '0'],
        ['4k', '3840x2160@1', '0'],
    ];
    const defaultLaunch = await launch('session=highperf');
    strictEqual(defaultLaunch.get('ardResolution'), 'window@auto');
    for (const [value, resolution, pixels] of choices) {
        const result = await launch(`session=highperf&density=${value}`);
        strictEqual(result.get('ardResolution'), resolution);
        strictEqual(result.get('deskPhysical'), pixels);
    }
    const optionValues = (page, id) => {
        const html = readFileSync(new URL(`../../${page}.html`, import.meta.url), 'utf8');
        const select = html.match(new RegExp(`<select id="${id}"[^>]*>([\\s\\S]*?)</select>`))[1];
        return [...select.matchAll(/<option value="([^"]+)" data-studio-text="[^"]+" data-studio-description="[^"]+">/g)]
            .map(match => match[1]);
    };
    deepStrictEqual(optionValues('start', 'density'), [...choices.map(([value]) => value), 'fixed-window']);
    deepStrictEqual(optionValues('ard', 'noVNC_ard_type_scale'), ['auto', 'logical', '1', '2']);
});

test('standard sharing preserves local default and requests reduced color when configured', async () => {
    const local = await launch('session=share');
    strictEqual(local.get('ardQuality'), null);
    const remote = await launch('session=share&reducedColor=1');
    strictEqual(remote.get('ardQuality'), 'thousands');
    strictEqual(remote.get('ardSessionType'), 'share');
    strictEqual((await launch('session=virtual&reducedColor=1')).get('ardQuality'), 'thousands');
});

test('reduced standard fallback permits direct high performance but SSH selects standard', async () => {
    const direct = await launch('session=highperf&reducedColor=1');
    strictEqual(direct.get('ardSessionType'), 'highperf');
    strictEqual(direct.get('ardQuality'), 'thousands');
    strictEqual(direct.get('ardAllowHighPerf'), null);
    const tunnel = await launch('session=highperf&ssh=1');
    strictEqual(tunnel.get('ardSessionType'), 'virtual');
    strictEqual(tunnel.get('ardQuality'), 'thousands');
    strictEqual(tunnel.get('ardAllowHighPerf'), 'false');
});

test('Studio carries an explicit codec only for direct High Performance', async () => {
    strictEqual((await launch('session=highperf&codec=hevc')).get('ardVideoCodec'), 'hevc');
    strictEqual((await launch('session=highperf&codec=h264')).get('ardVideoCodec'), 'h264');
    for (const query of ['session=highperf', 'session=highperf&codec=auto',
                         'session=highperf&codec=unsupported', 'session=share&codec=hevc',
                         'session=highperf&ssh=1&codec=hevc']) {
        strictEqual((await launch(query)).get('ardVideoCodec'), null);
    }
});

test('Auto offers one codec and explicit HEVC never falls back to H.264', () => {
    deepStrictEqual(chooseVideoCodecs(['h264', 'hevc'], 'auto'), ['h264']);
    deepStrictEqual(chooseVideoCodecs(['h264', 'hevc'], 'auto', true), ['hevc']);
    deepStrictEqual(chooseVideoCodecs(['h264'], 'auto', true), ['h264']);
    deepStrictEqual(chooseVideoCodecs(['h264', 'hevc'], 'h264', true), ['h264']);
    deepStrictEqual(chooseVideoCodecs(['hevc'], 'auto'), ['hevc']);
    deepStrictEqual(chooseVideoCodecs(['h264', 'hevc'], 'hevc'), ['hevc']);
    deepStrictEqual(chooseVideoCodecs(['h264'], 'hevc'), []);
    deepStrictEqual(chooseVideoCodecs([], 'auto'), []);
});
