// Deterministic stereo test vectors for the original v0.3.5 PCM buffer.
// No decoder, AudioContext, device, or real session data.
import { PcmRing } from '../../../vendor/viewer/ard/hp/pcm-ring.js';

const ring = new PcmRing({maxTarget: 4800});
const chunks = [];
let offset = 0;

function record(op, left, right) {
    const n = left?.length ?? 0;
    const data = Buffer.alloc(32 + 8 * n);
    const {written, played, underruns, dropped} = ring.stats;
    const fields = [op, n, ring.length, ring.target, written, played, underruns, dropped];
    fields.forEach((value, i) => data.writeUInt32LE(value, i * 4));
    for (let i = 0; i < n; ++i) {
        data.writeFloatLE(left[i], 32 + 8 * i);
        data.writeFloatLE(right[i], 36 + 8 * i);
    }
    chunks.push(data);
}

function write(n) {
    const left = new Float32Array(n);
    const right = new Float32Array(n);
    for (let i = 0; i < n; ++i, ++offset) {
        left[i] = ((offset * 31147 & 65535) - 32768) / 32768;
        right[i] = offset % 211 === 0 ? -0 : ((offset * 65521 & 65535) - 32768) / 32768;
    }
    ring.write(left, right);
    record(1, left, right);
}

function read(n) {
    const left = new Float32Array(n).fill(NaN);
    const right = new Float32Array(n).fill(NaN);
    record(ring.read(left, right) ? 2 : 3, left, right);
}

function reset() {
    ring.reset();
    record(0);
}

// The worklet and device can request different sized blocks. Include
// non-integral mixer periods and an in-order burst after a network gap.
for (const periods of [[128], [480], [479,480,480,481], [480,960,128]]) {
    reset();
    let due = 0, next = 0;
    for (let i = 0; i < 144; ++i) {
        const phase = (i + 20) % 53;
        if (phase >= 7) write(phase === 7 ? 8 * 480 : 480);
        due += 480;
        while (due >= periods[next]) {
            const size = periods[next];
            read(size);
            due -= size;
            next = (next + 1) % periods.length;
        }
    }
    read(8192);
    read(480);
}

// Force exact reserve crossings, a reset with queued samples, writes
// outside the normal AAC unit size and overflow at both limit and capacity.
reset();
write(2879);
read(128);
write(1);
read(2880);
read(1);
write(3839);
read(480);
write(1);
read(3840);
read(1);
write(4800);
read(480);
reset();
for (const n of [0,480,11520,1,24000,24001,48000]) {
    write(n);
    read(128);
}
read(24000);
process.stdout.write(Buffer.concat(chunks));
