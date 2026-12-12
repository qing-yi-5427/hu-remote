import assert from 'node:assert/strict';
import { test } from 'node:test';
import { AvcColor } from '../hp/avc-color.js';
import { NativeAvc } from '../hp/native-avc.js';

// SPS/PPS and slice prefixes from libx264 96x64 fixtures. The slice ID selects the PPS.
const full = ['6742c00ada189a6e02020280000003008000001907891350', '68ce019f20', '658884'];
const limited = ['6742c00a5686269a83030320000003002000000641e244d4', '6848e019f2', '658841'];
const untagged = ['6742c00ada189a1000000300100000030320f1226a', '68ce019f20', '658884'];
const rangeOnly = ['6742c00a25a189a6c800000300080000030190789135', '68210e019f20', '658820'];
const limitedOnly = ['6742c00a2da189b01408000003000800000301e0789135', '68294e04f2', '658828'];
const partial = ['6742c00a25a189b016e04040c8000003000800000301e0789135', '68210e04f2', '658820'];
const pq = ['6742c00a25a189a6e122012800000300080000030190789135', '68210e019f20', '658820'];
const annex = (...units) => Uint8Array.from(Buffer.from(units.map(unit => `000001${unit}`).join(''), 'hex'));
const rgb709 = { fullRange: true, primaries: 'bt709', transfer: 'bt709', matrix: 'bt709' };
const rgb601 = { fullRange: false, primaries: 'smpte170m', transfer: 'smpte170m', matrix: 'smpte170m' };

test('restricts first-picture release to low-delay SPS with implicit picture order', () => {
    const parameters = new AvcColor();
    // 96×64 Baseline SPS, one reference frame, no cropping or VUI.
    const implicit = '6742c00ada1899'; // pic_order_cnt_type 2
    const explicit = '6742c00af43132'; // pic_order_cnt_type 0
    assert.equal(parameters.metadataForPicture(annex(implicit, full[1], full[2])).canReleaseFirst, true);
    assert.equal(parameters.metadataForPicture(annex(explicit, full[1], full[2])).canReleaseFirst, false);
});

test('uses the active PPS and SPS rather than merely the latest color declaration', () => {
    const color = new AvcColor();
    assert.deepEqual(color.forPicture(annex(...full)), rgb709);
    assert.deepEqual(color.forPicture(annex(...limited)), rgb601);
    assert.deepEqual(color.forPicture(annex(full[2])), rgb709);
    assert.deepEqual(color.forPicture(annex(limited[2])), rgb601);
    // Updating the same parameter set removes old fields if the replacement has no VUI color signal.
    assert.equal(color.forPicture(annex(...untagged)), undefined);
    assert.deepEqual(color.forPicture(annex(limited[2])), rgb601);
});

test('keeps explicit range and maps distinct standardized color fields', () => {
    const color = new AvcColor();
    assert.deepEqual(color.forPicture(annex(...rangeOnly)), {
        fullRange: true, primaries: 'bt709', transfer: 'iec61966-2-1', matrix: 'smpte170m',
    });
    assert.equal(color.forPicture(annex(...limitedOnly)), undefined);
    assert.deepEqual(color.forPicture(annex(...partial)), { ...rgb709, matrix: 'smpte170m' });
    assert.deepEqual(color.forPicture(annex(...pq)), {
        fullRange: true, primaries: 'bt2020', transfer: 'pq', matrix: 'bt2020-ncl',
    });
    assert.equal(new AvcColor().forPicture(annex(...untagged)), undefined);
});

test('an incomplete replacement or unknown PPS never publishes stale metadata', () => {
    const color = new AvcColor();
    assert.equal(color.forPicture(annex(full[2])), undefined);
    assert.deepEqual(color.forPicture(annex(...full)), rgb709);
    assert.equal(color.forPicture(annex('6742c00a80', full[2])), undefined);
    assert.equal(color.forPicture(annex(full[2])), undefined);
    assert.deepEqual(color.forPicture(annex(...full)), rgb709);
    assert.equal(color.forPicture(annex('6880', full[2])), undefined);
});

test('native relay keeps each pending color until that DON is returned or skipped', async context => {
    const sent = [];
    class TestSocket {
        static CONNECTING = 0;
        static OPEN = 1;
        readyState = TestSocket.CONNECTING;

        send(data) { sent.push(data); }
        close() {}
    }
    class TestVideoFrame {
        constructor(_data, init) { this.init = init; }
    }
    const replacements = {
        WebSocket: TestSocket, VideoFrame: TestVideoFrame, location: { href: 'http://127.0.0.1/' },
    };
    for (const [name, value] of Object.entries(replacements)) {
        const original = Object.getOwnPropertyDescriptor(globalThis, name);
        context.after(() => {
            if (original) Object.defineProperty(globalThis, name, original);
            else delete globalThis[name];
        });
        Object.defineProperty(globalThis, name, { configurable: true, value });
    }

    const frames = [], skips = [], errors = [];
    const decoder = new NativeAvc(frame => frames.push(frame.init), don => skips.push(don), reason => errors.push(reason));
    context.after(() => decoder.close());
    decoder.submit({ don: 100, data: annex(...full) });
    decoder.submit({ don: 101, data: annex(...limited) });
    decoder.submit({ don: 102, data: annex(...untagged) });
    const socket = decoder.socket;
    socket.readyState = TestSocket.OPEN;
    socket.onopen();
    assert.deepEqual(sent.map(data => new DataView(data.buffer).getFloat64(0)), [100, 101, 102]);
    assert.deepEqual(sent.map(data => data.subarray(9)), [annex(...full), annex(...limited), annex(...untagged)]);
    assert.equal(decoder.decodeQueueSize, 3);
    assert.equal(decoder.processingQueueSize, 3);
    assert.equal(decoder.reorderQueueSize, 0);
    assert.deepEqual(skips, []);

    function reply(don, length) {
        const data = new ArrayBuffer(length);
        const header = new DataView(data);
        header.setFloat64(0, don);
        if (length === 18) { // Header and 2×2 I420 (six bytes).
            header.setUint16(8, 2);
            header.setUint16(10, 2);
        }
        socket.onmessage({ data });
    }
    reply(100, 9); // Accepted for later display, not skipped.
    assert.equal(decoder.decodeQueueSize, 3);
    assert.equal(decoder.processingQueueSize, 2);
    assert.equal(decoder.reorderQueueSize, 1);
    assert.deepEqual(skips, []);
    assert.deepEqual(frames, []);
    reply(101, 18);
    assert.equal(decoder.decodeQueueSize, 2);
    const drained = decoder.drain();
    assert.equal(sent.at(-1), 'drain');
    reply(102, 8);
    reply(100, 18);
    assert.equal(decoder.decodeQueueSize, 0);
    assert.equal(decoder.processingQueueSize, 0);
    assert.equal(decoder.reorderQueueSize, 0);
    assert.equal(decoder.state, 'draining');
    socket.onmessage({ data: 'drained' });
    await drained;
    assert.deepEqual(skips, [102]);
    assert.deepEqual(errors, []);
    assert.deepEqual(frames.map(({ timestamp, colorSpace }) => [timestamp, colorSpace]), [
        [101, rgb601], [100, rgb709],
    ]);
});
