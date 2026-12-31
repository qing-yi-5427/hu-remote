// Generated diagnostics only. No recording, file input or output device.
import { strict as assert } from 'node:assert';
import { writeFile } from 'node:fs/promises';
import { AacEldDecoder } from '../../../vendor/viewer/ard/hp/audio-decoder.js';

// One +/-1 spectral coefficient at the upper edge of a chosen scale
// factor band. Use AAC-ELD stereo, no prediction, no SBR, no TNS and
// separate L/R signals. ZERO_HCB skips all preceding bands.
const bits = (n, count) => n.toString(2).padStart(count, '0');
function zero(count) {
    if (count === 0) return '';
    const length = count >= 31 ? '11111' + bits(count - 31, 5) : bits(count, 5);
    return '0000' + length;
}
function pulse(band, width, left, right) {
    function channel(sign) {
        const gain = bits(188, 8);
        if (sign === 0) return gain + zero(band + 1) + '0';
        // ONE_HCB, one scale band, scale delta zero. Signed quad
        // (0,0,0,+1) or (0,0,0,-1) ends the selected band.
        const quad = sign > 0 ? '10100' : '10010';
        return gain + zero(band) + '00010000100' + '0'.repeat(width / 4 - 1) + quad;
    }
    const stream = bits(band + 1, 6) + '00' + channel(left) + channel(right);
    const data = stream.padEnd(Math.ceil(stream.length / 8) * 8, '0');
    return Buffer.from(data.match(/.{8}/g).map(x => parseInt(x, 2)));
}

const silence = Buffer.from([0, 0x68, 0x34, 0]);
const file = [Buffer.from('HUE1')];
const decoder = await AacEldDecoder.create();
try {
    for (const [band, width] of [[0, 4], [3, 4], [18, 8], [34, 48]]) {
        for (const [l, r] of [[1, 0], [0, -1], [1, 1], [-1, 1]]) {
            const units = [pulse(band, width, l, r), silence, silence, silence, silence];
            const output = await decoder.decode(units);
            assert.equal(output.length, units.length);
            for (const [index, { left, right }] of output.entries()) {
                const frame = units[index];
                assert.equal(left.length, 480);
                assert.equal(right.length, 480);
                const packed = Buffer.alloc(480 * 8);
                for (let i = 0; i < 480; i++) {
                    assert(Math.abs(left[i]) <= 1 && Math.abs(right[i]) <= 1);
                    if (!l || index === 4) assert(left[i] === 0);
                    if (!r || index === 4) assert(right[i] === 0);
                    if (l && r) assert(left[i] * l === right[i] * r);
                    packed.writeFloatLE(left[i], i * 8);
                    packed.writeFloatLE(right[i], i * 8 + 4);
                }
                if (index === 0) {
                    if (l) assert(left.some(x => Math.abs(x) > 0.05));
                    if (r) assert(right.some(x => Math.abs(x) > 0.05));
                }
                file.push(Buffer.from([frame.length]), frame, packed);
            }
        }
    }
    assert.deepEqual(decoder.stats, { frames: 80, errors: 0 });
} finally {
    decoder.close();
}
await writeFile(process.argv[2], Buffer.concat(file), { flag: 'wx' });
