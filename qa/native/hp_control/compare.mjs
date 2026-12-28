// SPDX-License-Identifier: MPL-2.0
// The old viewer is used only as a test oracle. Fixtures are synthetic.
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { Reception } from '../../../vendor/viewer/ard/hp/seq.js';
import { VideoRateFeedback, pictureAck, receptionReport, fullIntraRequest } from '../../../vendor/viewer/ard/hp/feedback.js';
import { offersHighPerformance } from '../../../vendor/viewer/ard/hp/capability.js';
import { chooseVideoCodecs } from '../../../vendor/viewer/ard/hp/offer-template.js';

const root = fileURLToPath(new URL('../../../', import.meta.url));
const rows = [];
const row = (...values) => rows.push(values.join('\t'));
const hex = bytes => Buffer.from(bytes).toString('hex');
function feedbackVectors() {
    for (let i = 0; i < 256; i++) row('hp', i, offersHighPerformance(Uint8Array.of(1,2,3,i)));
    for (const available of [[], ['h264'], ['hevc'], ['hevc','h264']]) {
        for (const preferred of [false, true]) {
            for (const choice of ['auto', 'h264', 'hevc']) {
                row('codec', available.join(','), choice, preferred, chooseVideoCodecs(available, choice, preferred)[0] || '-');
            }
        }
    }
    for (const ssrc of [0, 1, 0x73fd5806, 0x80000001, 0xffffffff]) {
        for (const don of [0, 1, 2, 33000, 65535]) row('ack', ssrc, don, hex(pictureAck({ssrc,don})), hex(fullIntraRequest({ssrc})));
    }
    const reporter = 0x12345678;
    const sources = [0xfffffffe, 0xffffffff, 0, 1];
    const streams = sources.map(() => new Reception(24));
    const rate = new VideoRateFeedback();
    for (let n = 0; n < 16600; n++) {
        const index = n % 4, stream = streams[index];
        const seq = (65520 + Math.floor(n / 4) - (n % 113 === 0 ? 1 : n % 97 === 0 ? 3 : n % 509 === 0 ? 2050 : 0)) & 0xffff;
        const timestamp = (0xffff0000 + 400 * Math.floor(n / 20) - (n % 53 === 0 ? 400 : 0)) >>> 0;
        const now = n * 5 / 6 + (n % 13) / 8 + (n >= 8000 ? 90000 : 0);
        rate.receive(timestamp, now);
        row('rtp', index, seq, timestamp, now, stream.update({seq,timestamp}, now));
        if (n % 211 === 0) {
            const middle = (0x12345678 + n) >>> 0;
            stream.senderReport = {middle, at: now};
            row('sr', index, middle, now);
        }
        if (n % 61 === 0) row('rate', reporter, now + 1, hex(rate.report(reporter, now + 1)));
        if (n < 4 || n % 127 === 0) {
            const blocks = streams.map((rx, idx) => {
                const report = rx.report(now + 3);
                return report && {...report, sourceSsrc:sources[idx]};
            }).filter(Boolean);
            row('rr', reporter, now+3, hex(receptionReport(reporter, blocks)));
        }
    }
}

feedbackVectors();

const temp = mkdtempSync(join(tmpdir(),'hu-control-'));
try {
    const file = join(temp,'vectors.tsv');
    writeFileSync(file, rows.join('\n') + '\n');
    console.log('Comparing', rows.length, 'synthetic records against the local v0.3.5 viewer');
    const run = spawnSync('cargo', ['test','--locked','-p','ard-core','hp_control::differential::js_v035','--','--ignored','--exact','--nocapture'], {
        cwd:root, env:{...process.env,HU_CONTROL_VECTORS:file}, encoding:'utf8', stdio:['ignore','pipe','inherit'],
    });
    if (run.error) throw run.error;
    process.stdout.write(run.stdout);
    if (run.status !== 0 || !run.stdout.includes('1 passed')) process.exitCode = 1;
} finally {
    rmSync(temp, {recursive:true, force:true});
}
