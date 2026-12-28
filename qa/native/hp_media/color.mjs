// Compare active SPS/PPS tracking with the v0.3.5 implementation. Keep the
// generated corpus separate from the original unmodified regression tests.
import { AvcColor } from '../../../vendor/viewer/ard/hp/avc-color.js';
import { appendFileSync } from 'node:fs';
import assert from 'node:assert/strict';

const ids = new Map();
const tags = { bt709: 1, bt470bg: 5, smpte170m: 6, bt2020: 9, smpte432: 12,
    linear: 8, 'iec61966-2-1': 13, pq: 16, hlg: 18, rgb: 0, 'bt2020-ncl': 9 };
const read = AvcColor.prototype.metadataForPicture;
AvcColor.prototype.metadataForPicture = function(bytes) {
    if (!ids.has(this)) ids.set(this, ids.size);
    const result = read.call(this, bytes);
    const c = result?.colorSpace;
    const fields = c ? [+c.fullRange, tags[c.primaries], tags[c.transfer], tags[c.matrix]] : [];
    appendFileSync(process.argv[2], [ids.get(this), Buffer.from(bytes).toString('hex') || '-',
        result ? +result.canReleaseFirst : '-', ...fields].join(' ') + '\n');
    return result;
};

// 96x64 black libx264 test pattern, High profile, full-range
// colorprim=smpte432:transfer=iec61966-2-1:colormatrix=bt709:fullrange=on.
const key = Buffer.from('000000016764000aacb20c4d80b70c0d0140000003004000000ca3c48992' +
    '0000000168ebc3cb22c000000001658884', 'hex');
const state = new AvcColor();
assert.equal(state.forPicture(key).primaries, 'smpte432');
assert.equal(state.forPicture(key.subarray(-7)).primaries, 'smpte432');
for (let i = 0; i <= key.length; i++) {
    new AvcColor().forPicture(key.subarray(0, i));
    for (let j = 0; j < 8; j++) {
        const damaged = Buffer.from(key);
        if (i < damaged.length) damaged[i] ^= (1 << j);
        new AvcColor().forPicture(damaged);
    }
}
await import('../../../vendor/viewer/ard/tests/test.hp-avc-color.js');
