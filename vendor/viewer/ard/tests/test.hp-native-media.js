import { test } from 'node:test';
import { deepStrictEqual, strictEqual } from 'node:assert';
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
    deepStrictEqual(sent[0], [3, 0, 0, 0, 1, ...secrets.audioKeys.slice(46), ...secrets.videoKeys.slice(46)]);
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
