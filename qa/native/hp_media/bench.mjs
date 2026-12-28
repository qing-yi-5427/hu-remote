// Time only VideoAssembler + callback, excluding I/O, hash and RTP parsing.
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { VideoAssembler } from '../../../vendor/viewer/ard/hp/rtp-video.js';

const [, , codec, path, repeats] = process.argv;
const bytes = new Uint8Array(readFileSync(path));
const words = new DataView(bytes.buffer);
const groups = Array.from({ length: 60 }, () => []);
for (let i = 0; i < bytes.length;) {
    const end = i + 13 + words.getUint16(i + 11);
    groups[words.getUint16(i + 9)].push({
        ssrc: 100 + bytes[i], seq: words.getUint16(i + 1),
        extension: bytes.subarray(i + 3, i + 11), payload: bytes.subarray(i + 13, end)
    });
    i = end;
}
const nanos = [], hash = createHash('sha256');
for (let run = -4; run < Number(repeats); run++) {
    let count = 0;
    const asm = new VideoAssembler({
        baseSsrc: 100, stripes: 4, codec,
        allowResync: false, nativeHevc: true, preferAvcIdr: true,
        onPicture(pic) {
            if (run === -4) hash.update(pic.data);
            count++;
        },
        onStall() { throw new Error('unexpected stall'); }
    });
    for (let i = 0; i < groups.length; i++) {
        const now = 1000 * i / 60;
        const packets = groups[i];
        const t = process.hrtime.bigint();
        for (const packet of packets) asm.push(packet, now);
        const elapsed = process.hrtime.bigint() - t;
        if (run >= 0) nanos.push(Number(elapsed));
    }
    if (count !== 240 || asm.stats.malformed) throw new Error('bad fixture ' + count);
}
console.log(hash.digest('hex'), ...nanos);
