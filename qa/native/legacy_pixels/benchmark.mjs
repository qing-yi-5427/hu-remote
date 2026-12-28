// SPDX-License-Identifier: MPL-2.0
// CPU decode into owned memory. No real RFB server, GPU, or presentation.
import { performance } from 'node:perf_hooks';
import { constants } from 'node:zlib';
import { cpus, arch, release } from 'node:os';
import assert from 'node:assert/strict';
import { Viewer, compressor, full, partial, run } from './fixtures.mjs';

const width = 3840;
const height = 2160;
const tiles = (width/8)*(height/8);
const warmup = 10;
const samples = 120;

function measure(row, label, encoding, initial, repeated) {
    const v = new Viewer(width,height);
    v.submit(encoding,initial);
    const elapsed = [];
    for (let i = 0; i < warmup+samples; i++) {
        const start = performance.now();
        v.submit(encoding,repeated);
        const dt = performance.now()-start;
        if (i >= warmup) elapsed.push(dt);
    }
    elapsed.sort((a,b) => a-b);
    const ms = q => elapsed[Math.ceil(samples*q/100)-1].toFixed(3);
    console.log('JS',label,width+'x'+height,repeated.length,'bytes',samples,'samples p50',ms(50),'p95',ms(95),'p99',ms(99),'ms');
    row(label,encoding,width,height,initial.toString('hex'),repeated.toString('hex'),warmup,samples,v.digest());
}

function textured() {
    // Every block is new. Vary DPCM, thresholds and both spatial axes so
    // the flat and repeated-row special cases cannot cover this workload.
    const blocks = [];
    for (let i = 0; i < tiles; i++) {
        const chroma = i % 8 === 0 ? '010011' : i % 8 === 4 ? '011010' : '0000';
        const luma = i % 20 < 10 ? '010' : '011';
        let ac = '';
        for (let k = 1; k <= (i % 9 ? 8 : 17); k++) {
            const v = ((i * 17 + k * 13) ^ (i >> (k % 11))) % 5;
            ac += v < 3 && k > 2 ? '000' : v & 1 ? '010' : '011';
        }
        blocks.push((i % 2 ? '000' : '001') + chroma + luma + ac + '0010');
    }
    return full(run(5,tiles),blocks.join(''));
}

export async function benchmark(row) {
    console.log('Synthetic, CPU only, v0.3.5 vs Rust,',process.version,arch(),release(),cpus()[0].model);
    const oldWarn = console.warn;
    console.warn = (...args) => { throw Error('Invalid benchmark stream ' + args.join(' ')); };
    try {
        for (const [label,encoding,n] of [['Halftone',1000,8],['Grays',1001,2]]) {
            const data = Buffer.alloc(width*height/n);
            const stride = width/n;
            for (let i = 0; i < data.length; i++) {
                const x = i%stride, y = Math.floor(i/stride);
                data[i] = ((x>>2)+(y>>3)+((x%9)<4 && (y%29)<13 ? x*9+137 : 0)) & 255;
            }
            // Full flush after each rectangle lets us repeat exactly the
            // same bytes inside the still-open session, including its dictionary.
            const stream = compressor(constants.Z_FULL_FLUSH);
            try {
                const initial = await stream.push(data);
                const repeated = await stream.push(data);
                assert.deepEqual(repeated,await stream.push(data));
                measure(row,label,encoding,initial,repeated);
            } finally {
                stream.close();
            }
        }
        const dct = '000' + '00' + '00' + '00' + '010' + '0010';
        const dense = full(run(5,tiles), dct.repeat(tiles));
        measure(row,'MVS-AC',1011,dense,dense);
        const varied = textured();
        measure(row,'MVS-2D',1011,varied,varied);
        const repeated = full(run(5,tiles), (dct+'1'.repeat(31)).repeat(tiles/32));
        measure(row,'MVS-repeat',1011,repeated,repeated);
        const delta = '01' + '000001' + '1' + '10' + '1010' + '0' + '1010';
        const sparse = partial((delta + '00'.repeat(31)).repeat(tiles/32));
        measure(row,'MVS-1-in-32',1011,dense,sparse);
    } finally {
        console.warn = oldWarn;
    }
}
