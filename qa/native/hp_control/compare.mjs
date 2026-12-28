// SPDX-License-Identifier: MPL-2.0
// The old viewer is used only as a test oracle. Fixtures are synthetic.
import { mkdtempSync, rmSync, writeFileSync, readFileSync } from 'node:fs';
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

import { buildVirtualDisplayMessage, virtualDisplayFor, DEFAULT_VIRTUAL_DISPLAY, parseDisplayRequest, fixedWindowDisplay, windowModeChanged } from '../../../vendor/viewer/ard/hp/virtual-display.js';

function displayVectors() {
    row('displayDefault', hex(buildVirtualDisplayMessage()), hex(buildVirtualDisplayMessage([DEFAULT_VIRTUAL_DISPLAY,DEFAULT_VIRTUAL_DISPLAY])));
    let previous = null;
    for (const [width,height] of [[1,1],[320,240],[641,479],[1478,480],[1365,767],[1921,1081],[1200,1600],[5120,1080],[7680,4320],[300,5000],[3836,2160],[3837,2160],[3840,2160],[4095,2305],[1920,492],[1303,1735],[99999,1],[1,99999]]) {
        for (const scale of [1,2]) {
            const display = virtualDisplayFor({width,height,scale});
            row('display',width,height,scale,hex(buildVirtualDisplayMessage([display])));
        }
        for (const dpr of [1,1.1,1.125,1.25,1.5,1.75,2,3]) {
            for (const spec of ['window','window@1','WINDOW@2','window@auto','window@logical','fixed','2560X1440@1','1920x1080']) {
                const viewport = {width:width/dpr,height:height/dpr,dpr,screenWidth:3840/dpr,screenHeight:2160/dpr,physical:true};
                const request = spec==='fixed' ? fixedWindowDisplay({width,height}, dpr, {width:viewport.screenWidth,height:viewport.screenHeight})
                    : parseDisplayRequest(spec,viewport);
                const changed = windowModeChanged(previous,request,24);
                previous = request;
                row('size',width,height,dpr,spec,request?.width || 0,request?.height || 0,request?.scale || 0,request?.highDpi ?? '-',!!request?.nativePixels,changed);
            }
        }
    }
}

import { negotiationVectors, verifyOffers } from './negotiation.mjs';

feedbackVectors();
displayVectors();
await negotiationVectors(row,hex);
import { sessionVectors } from './session.mjs';
await sessionVectors(row);

const temp = mkdtempSync(join(tmpdir(),'hu-control-'));
try {
    const file = join(temp,'vectors.tsv');
    const offers = join(temp,'offers.txt');
    writeFileSync(file, rows.join('\n') + '\n');
    console.log('Comparing', rows.length, 'synthetic records against the local v0.3.5 viewer');
    const run = spawnSync('cargo', ['test','--locked','-p','ard-core','hp_control::differential::js_v035','--','--ignored','--exact','--nocapture'], {
        cwd:root, env:{...process.env,HU_CONTROL_VECTORS:file,HU_NATIVE_OFFERS:offers}, encoding:'utf8', stdio:['ignore','pipe','inherit'],
    });
    if (run.error) throw run.error;
    process.stdout.write(run.stdout);
    if (run.status !== 0 || !run.stdout.includes('1 passed')) process.exitCode = 1;
    else await verifyOffers(rows,readFileSync(offers,'utf8'));
} finally {
    rmSync(temp, {recursive:true, force:true});
}
