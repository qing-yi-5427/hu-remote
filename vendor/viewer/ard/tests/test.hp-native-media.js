import { test } from 'node:test';
import { deepStrictEqual, strictEqual, throws } from 'node:assert';
import { pictureAck } from '../hp/feedback.js';
import { NativeMedia, readPlainRtp } from '../hp/native-media.js';

const secrets = {
    audioKeys: Uint8Array.from({ length: 92 }, (_, n) => n),
    videoKeys: Uint8Array.from({ length: 92 }, (_, n) => n + 10),
};

function batch(entries) {
    return Uint8Array.from([5, 0, 0, 0, 3, ...entries.flatMap(([epoch, channel, data]) => [0, 0, 0, epoch, channel, 0, data.length, ...data])]);
}

test('native relay waits for acknowledgement and activates queued packets by epoch', async () => {
    const sent = [];
    const receiver = new NativeMedia({ send: bytes => sent.push([...bytes]) });
    const data = [];
    const deliver = (channel, packet) => data.push([channel, ...packet]);
    const ready = receiver.prepare(secrets);
    deepStrictEqual(sent[0], [3, 0, 0, 0, 1, ...secrets.audioKeys.slice(46), ...secrets.videoKeys.slice(46),
        ...secrets.audioKeys.slice(0,46), ...secrets.videoKeys.slice(0,46)]);
    receiver.read(Uint8Array.of(4, 0, 0, 0, 1), deliver);
    await ready;
    receiver.read(batch([[1, 1, [1, 2]], [1, 0, [3]]]), deliver);
    deepStrictEqual(data, []);
    receiver.activate(deliver);
    deepStrictEqual(sent[1], [6, 0, 0, 0, 1]);
    deepStrictEqual(data, [[1, 1, 2], [0, 3]]);
    strictEqual(receiver.rejected, 3);

    const resize = receiver.prepare(secrets);
    receiver.read(Uint8Array.of(4, 0, 0, 0, 2), deliver);
    await resize;
    receiver.read(batch([[1, 1, [4]], [2, 1, [5]]]), deliver);
    deepStrictEqual(data.at(-1), [1, 4]);
    receiver.activate(deliver);
    deepStrictEqual(data.at(-1), [1, 5]);
    receiver.read(batch([[1, 1, [6]]]), deliver);
    deepStrictEqual(data.at(-1), [1, 5]);
});

test('feedback follows the active epoch across a pending resize and is sent in order', async () => {
    const sent = [];
    const media = new NativeMedia({send: bytes => sent.push([...bytes])});
    const report = Uint8Array.of(128,192,0,1,0,0,0,9);
    strictEqual(media.feedback(0, report), false);
    for (const epoch of [1, 2]) {
        const ready = media.prepare(secrets);
        media.read(Uint8Array.of(4, 0, 0, 0, epoch), () => {});
        await ready;
        if (epoch === 2) {
            media.feedback(1, report);
            deepStrictEqual(sent.at(-1), [7,0,0,0,1,1,...report]);
        }
        media.activate(() => {});
        strictEqual(media.feedback(0, report), true);
        deepStrictEqual(sent.at(-2), [6,0,0,0,epoch]);
        deepStrictEqual(sent.at(-1), [7,0,0,0,epoch,0,...report]);
    }
});

async function activeMedia() {
    const sent = [];
    const media = new NativeMedia({ send: b => sent.push([...b]) });
    const ready = media.prepare(secrets);
    media.read(Uint8Array.of(4, 0, 0, 0, 1));
    await ready;
    media.activate();
    sent.length = 0;
    return {media, sent};
}

function ack(don) { return pictureAck({ssrc: 91, don}); }
function entry(don, epoch = 1) { return [7, 0, 0, 0, epoch, 1, ...ack(don)]; }

test('coalesces only picture reports already due in one read and bounds each message', async () => {
    const {media, sent} = await activeMedia();
    const first = Array.from({length: 8}, (_, i) => entry(i));
    const report = (channel, packet) => strictEqual(media.feedback(channel, ack(packet[0])), true);
    media.read(batch(Array.from({length: 9}, (_, i) => [1, 1, [i]])), report);
    deepStrictEqual(sent, [[8, ...first.flat()], entry(8)]);
    media.read(batch([[1, 1, [9]], [1, 1, [10]]]), report);
    deepStrictEqual(sent.at(-1), [8, ...entry(9), ...entry(10)]);
    media.feedback(1, ack(11));
    deepStrictEqual(sent.at(-1), entry(11));
});

test('preserves report and epoch order, even if a commit occurs during delivery', async () => {
    const {media, sent} = await activeMedia();
    const ready = media.prepare(secrets);
    media.read(Uint8Array.of(4, 0, 0, 0, 2));
    await ready;
    sent.length = 0;
    const other = Uint8Array.of(128, 192, 0, 1, 0, 0, 0, 9);
    media.read(batch([[1, 1, [1]], [2, 1, [2]]]), (_, packet) => {
        if (packet[0] === 1) {
            media.feedback(1, ack(1));
            media.feedback(0, other);
            media.feedback(1, ack(2));
            media.feedback(1, ack(3));
            media.activate();
        } else media.feedback(1, ack(4));
    });
    deepStrictEqual(sent, [entry(1), [7, 0, 0, 0, 1, 0, ...other],
        [8, ...entry(2), ...entry(3)], [6, 0, 0, 0, 2], entry(4, 2)]);
});

test('flushes completed feedback before returning from truncated or throwing delivery', async () => {
    const {media, sent} = await activeMedia();
    const bytes = batch([[1, 1, [1]], [1, 1, [2]]]);
    media.read(bytes.subarray(0, -1), () => media.feedback(1, ack(1)));
    throws(() => media.read(bytes, () => {
        media.feedback(1, ack(2));
        throw new Error('consumer');
    }), /consumer/);
    media.feedback(1, ack(3));
    deepStrictEqual(sent, [entry(1), entry(2), entry(3)]);
});

function mappedViewer(t) {
    const listeners = new Set(), released = [];
    const webview = {
        addEventListener: (_, listener) => listeners.add(listener),
        removeEventListener: (_, listener) => listeners.delete(listener),
        releaseBuffer: data => released.push(data),
    };
    const location = new URL('http://127.0.0.1:14001/viewer/ard.html');
    for (const [name, value] of Object.entries({location, window: {ipc:{}}, chrome: {webview}})) {
        const previous = Object.getOwnPropertyDescriptor(globalThis, name);
        Object.defineProperty(globalThis, name, { configurable:true, value });
        t.after(() => previous ? Object.defineProperty(globalThis, name, previous) : delete globalThis[name]);
    }
    function post(generation, buffer, extra = {}) {
        const additionalData = {kind:'media-ring', generation, slots:2048, slotBytes:4096, ...extra};
        for (const fn of listeners) fn({additionalData, getBuffer: () => buffer});
    }
    return {listeners, released, post};
}

function descriptor(slot, lease, length) {
    const data = new Uint8Array(13), view = new DataView(data.buffer);
    data[0] = 9;
    view.setUint32(1, slot);
    view.setUint32(5, lease);
    view.setUint32(9, length);
    return data;
}

test('copies shared packets before releasing leased slots and keeps socket delivery ordered', async t => {
    const {listeners, post, released} = mappedViewer(t);
    const {media, sent} = await activeMedia();
    const generation = 'ab'.repeat(16), buffer = new ArrayBuffer(2048 * 4096);
    media._socket.url = 'ws://127.0.0.1:14001/viewer/media';
    media._socket.send = data => sent.push(typeof data === 'string' ? data : new Uint8Array(data).slice());
    media.read('media-ring:' + generation);
    strictEqual(sent[0], 'media-open:' + generation);
    post('ba'.repeat(16), buffer);
    post(generation, buffer, {kind:'hevc-ring'});
    strictEqual(listeners.size, 1);
    post(generation, buffer);
    strictEqual(listeners.size, 0);
    strictEqual(sent[1], 'media-ready:' + generation);
    const received = [];
    function deliver(channel, data) { received.push(data); }
    for (const i of [1, 2, 3, 4, 5, 6, 7, 8]) {
        const inline = batch([[1, 1, [i]]]);
        const slot = new Uint8Array(buffer, (128-i) * 4096, inline.length);
        slot.set(inline);
        media.read(descriptor(128-i, 100+i, inline.length), deliver);
        slot.fill(0);
        if (i === 2) media.read(batch([[1, 1, [9]]]), deliver);
        strictEqual(sent.length, i === 8 ? 3 : 2);
    }
    deepStrictEqual(received.map(v => [...v]), [[1], [2], [9], [3], [4], [5], [6], [7], [8]]);
    deepStrictEqual([...sent[2]], [10, ...[1,2,3,4,5,6,7,8].flatMap(i => [0,0,0,128-i, 0,0,0,100+i])]);
    strictEqual(media.rejected, 3);
    media.releaseShared();
    media.releaseShared();
    deepStrictEqual(released, [buffer]);
    media.read(descriptor(0, 108, 13), deliver);
    strictEqual(received.length, 9);
});

test('uses exactly the leased pages of a multi-page batch at the mapping boundary', async t => {
    const {post} = mappedViewer(t);
    const {media} = await activeMedia();
    const generation = '9'.repeat(32), buffer = new ArrayBuffer(2048 * 4096);
    media._socket.url = 'ws://127.0.0.1:14001/viewer/media';
    media.read('media-ring:' + generation);
    post(generation, buffer);
    const data = new Uint8Array(buffer, buffer.byteLength - 65536);
    data.set([5, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0xff, 0xf4]);
    data[12] = 57;
    data[data.length - 1] = 68;
    const frames = [];
    const deliver = (channel, bytes) => frames.push(bytes);
    // A descriptor starting one page too late must not be read or ACKed.
    media.read(descriptor(2033, 4, 65536), deliver);
    media.read(descriptor(2047, 5, 4097), deliver);
    media.read(descriptor(2032, 6, 65536), deliver);
    data.fill(0);
    strictEqual(frames.length, 1);
    strictEqual(frames[0].length, 65524);
    strictEqual(frames[0][0], 57);
    strictEqual(frames[0].at(-1), 68);
    media.releaseShared();
});

test('rejects stale descriptors and never aliases pending media from another epoch', async t => {
    const {post} = mappedViewer(t);
    const {media} = await activeMedia();
    media._socket.url = 'ws://127.0.0.1:14001/viewer/media';
    const generation = '1'.repeat(32), buffer = new ArrayBuffer(2048 * 4096);
    media.read('media-ring:' + generation);
    post(generation, buffer);
    const ready = media.prepare(secrets);
    media.read(Uint8Array.of(4, 0, 0, 0, 2));
    await ready;
    const p = batch([[1, 1, [91]], [2, 0, [87]]]);
    new Uint8Array(buffer).set(p);
    const received = [];
    const deliver = (channel, data) => received.push([channel, ...data]);
    for (const d of [descriptor(0, 9, p.length), descriptor(0, 9, p.length), descriptor(0, 8, p.length),
        descriptor(2048, 11, p.length), descriptor(0, 0, p.length), descriptor(0, 11, 65537), descriptor(0, 11, 3),
        descriptor(0, 11, p.length).subarray(0,12)]) media.read(d, deliver);
    deepStrictEqual(received, [[1,91]]);
    new Uint8Array(buffer).fill(0);
    media.activate(deliver);
    deepStrictEqual(received, [[1,91], [0,87]]);
    media.releaseShared();
});

test('limits mapping to the same local socket and releases a malformed or cancelled offer', async t => {
    const {listeners, post, released} = mappedViewer(t);
    const {media, sent} = await activeMedia();
    const id = 'c'.repeat(32);
    media._socket.url = 'ws://127.0.0.1:14002/viewer/media';
    media.read('media-ring:' + id);
    media._socket.url = 'ws://127.0.0.1:14001/viewer/media';
    media.read('media-ring:invalid');
    strictEqual(sent.length, 0);
    media.read('media-ring:' + id);
    const small = new ArrayBuffer(128);
    post(id, small);
    deepStrictEqual(released, [small]);
    strictEqual(sent.length, 1);
    const data = [];
    media.read(batch([[1, 1, [22]]]), (channel, packet) => data.push(packet[0]));
    deepStrictEqual(data, [22]);
    media.releaseShared();
    media.read('media-ring:' + id);
    strictEqual(listeners.size, 1);
    media.releaseShared();
    strictEqual(listeners.size, 0);
});

test('plain RTP retains extension metadata and excludes padding', () => {
    const rtp = Uint8Array.of(0xb0, 0xe0, 0, 7, 0, 0, 0, 1, 0, 0, 0, 9,
                             0xab, 0xcd, 0, 1, 8, 7, 6, 5, 2, 3, 0, 2);
    const result = readPlainRtp(rtp);
    strictEqual(result.seq, 7);
    strictEqual(result.ssrc, 9);
    strictEqual(result.payloadType, 96);
    strictEqual(result.marker, true);
    deepStrictEqual([...result.extension], [0xab, 0xcd, 0, 1, 8, 7, 6, 5]);
    deepStrictEqual([...result.payload], [2, 3]);
    rtp[15] = 99;
    strictEqual(readPlainRtp(rtp), null);
});
