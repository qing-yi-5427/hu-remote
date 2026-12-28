// Legacy WebAssembly is a test oracle only. No output device is opened.
import { strict as assert } from 'node:assert';
import { AacEldDecoder } from '../../../vendor/viewer/ard/hp/audio-decoder.js';

const decoder = await AacEldDecoder.create();
const silence = new Uint8Array([0, 0x68, 0x34, 0]);
const junk = Uint8Array.from({ length: 300 }, (_, i) => (i * 37 + 11) & 255);
function check(frames) {
    assert.equal(frames.length, 1);
    const { left, right } = frames[0];
    assert.equal(left.length, 480);
    assert.equal(right.length, 480);
    assert(left.every(x => x === 0) && right.every(x => x === 0));
}
try {
    for (let i = 0; i < 10; i++) check(await decoder.decode([silence]));
    assert.equal((await decoder.decode([junk])).length, 0);
    for (let i = 0; i < 2; i++) check(await decoder.decode([silence]));
    const durations = [];
    for (let i = 0; i < 4352; i++) {
        const t = process.hrtime.bigint();
        const frames = await decoder.decode([silence]);
        const ns = process.hrtime.bigint() - t;
        check(frames);
        if (i >= 256) durations.push(Number(ns) / 1000);
    }
    durations.sort((a,b) => a-b);
    const p = q => durations[Math.ceil(durations.length * q) - 1].toFixed(2);
    console.log('Legacy WASM 4096 silent frames p50=%s p95=%s p99=%s us', p(.50), p(.95), p(.99));
} finally {
    decoder.close();
}
