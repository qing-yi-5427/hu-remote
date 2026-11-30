import { test } from 'node:test';
import { deepStrictEqual, strictEqual } from 'node:assert';

import { systemImages } from '../studio-images.js';

const png = new Blob([Buffer.from('89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000a49444154789c636000000002000148afa4710000000049454e44ae426082', 'hex')], { type: 'image/png' });

function mockSession(payloads) {
    return {
        _rfbAppleARD: true,
        _rfbConnectionState: 'connected',
        _viewOnly: false,
        _sock: { sQpushBytes: data => payloads.push(data), flush() {} },
    };
}

test('retries the same local bitmap after contention and drops its echo', async (context) => {
    let now = 0;
    context.mock.method(performance, 'now', () => now);
    const payloads = [];
    const calls = [];
    const session = mockSession(payloads);
    let failFirst = true;
    context.mock.method(globalThis, 'fetch', (_, options) => {
        if (options.body) {
            calls.push(['write', options.headers['X-Perch-Clipboard-Sequence']]);
            return new Response(null, { status: 204 });
        }
        calls.push(options.headers['X-Perch-Clipboard-Sequence']);
        if (failFirst) {
            failFirst = false;
            return new Response(null, { status: 503 });
        }
        return new Response(png);
    });

    const images = systemImages(rfb => rfb === session);
    images.observe(session, 11, 11);
    strictEqual(await images.send(session, 11), false);
    images.observe(session, 12, 12);
    strictEqual(await images.send(session, 12), false);
    strictEqual(await images.send(session, 12), false);
    now = 751;
    strictEqual(await images.send(session, 12), true);
    strictEqual(await images.send(session, 12), false);
    await images.receive(session, png);
    strictEqual(payloads.length, 1);
    strictEqual(payloads[0][0], 31);
    deepStrictEqual(calls, ['12', '12']);
    const remote = new Blob([Uint8Array.of(1, 2, 3)]);
    await images.receive(session, remote);
    await images.receive(session, remote);
    deepStrictEqual(calls, ['12', '12', ['write', '12']]);
});

test('an unsent Windows copy blocks stale inbound and outbound image activity', async (context) => {
    let finishRead;
    const reads = [];
    const payloads = [];
    const session = mockSession(payloads);
    context.mock.method(globalThis, 'fetch', (_, options) => {
        if (options.body) throw new Error('The pending Windows image must not be overwritten');
        reads.push(options.headers['X-Perch-Clipboard-Sequence']);
        return new Promise(resolve => { finishRead = resolve; });
    });
    const images = systemImages(() => true);
    images.observe(session, 11, null);
    images.observe(session, 12, 12);
    const reading = images.send(session, 12);
    images.observe(session, 13, 13);
    strictEqual(await images.receive(session, png), false);
    finishRead(new Response(png));
    strictEqual(await reading, false);
    strictEqual(payloads.length, 0);
    deepStrictEqual(reads, ['12']);
});

test('an incoming image can retry contention and uses the last observed Windows sequence', async (context) => {
    const session = mockSession([]);
    let attempted = 0;
    context.mock.method(globalThis, 'fetch', (_, options) => {
        strictEqual(options.headers['X-Perch-Clipboard-Sequence'], '29');
        attempted++;
        return new Response(null, { status: attempted === 1 ? 503 : 204 });
    });
    const images = systemImages(() => true);
    strictEqual(await images.receive(session, png), false);
    images.observe(session, 29, null);
    strictEqual(await images.receive(session, png), false);
    strictEqual(await images.receive(session, png), true);
    strictEqual(await images.receive(session, png), true);
    strictEqual(attempted, 2);
});
