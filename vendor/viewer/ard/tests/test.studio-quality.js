import { strictEqual } from 'node:assert';
import { test } from 'node:test';

const launcher = new URL('../../studio.js', import.meta.url);
let launchCount = 0;

async function launch(query) {
    const element = () => ({
        value: '', append() {}, prepend() {}, setAttribute() {}, addEventListener() {},
        querySelector() { return { remove() {} }; },
    });
    const elements = Object.fromEntries(['start', 'server', 'mode', 'session', 'requester', 'density', 'identity', 'deskLicenseOpen']
        .map(id => [id, element()]));
    elements.density.value = 'physical';
    let destination;
    elements.start.requestSubmit = () => elements.start.onsubmit({ preventDefault() {} });
    Object.assign(globalThis, {
        window: {},
        document: {
            createElement: element, body: element(),
            documentElement: {},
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
    } finally {
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.location;
    }
    return destination.searchParams;
}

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
