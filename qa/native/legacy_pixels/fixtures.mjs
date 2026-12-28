// SPDX-License-Identifier: MPL-2.0
// Synthetic wire inputs and the unmodified v0.3.5 decoders, for test use only.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createDeflate, constants } from 'node:zlib';
import { readFileSync } from 'node:fs';
import { once } from 'node:events';

globalThis.window = globalThis;
const { default: Mvs } = await import('../../../vendor/viewer/ard/decoders/mvs.js');
const { default: Gray } = await import('../../../vendor/viewer/ard/decoders/zlib-16gray.js');
const { default: Half } = await import('../../../vendor/viewer/ard/decoders/zlib-halftone.js');
const { idct8x8 } = await import('../../../vendor/viewer/ard/decoders/mvs-idct.js');

let seed = 0x8527401;
function random(n) {
    seed = (Math.imul(1664525, seed) + 1013904223) >>> 0;
    return Math.floor(seed / 0x100000000 * n);
}
const b = (n, width) => n.toString(2).padStart(width, '0');
const hex = bytes => Buffer.from(bytes).toString('hex');
const marker = '01101101';

function pack(bits) {
    const bytes = new Uint8Array(Math.ceil(bits.length / 8));
    for (let i = 0; i < bits.length; i++) {
        if (bits[i] === '1') bytes[i >> 3] |= 128 >> (i & 7);
        else if (bits[i] !== '0') throw Error('bad synthetic stream');
    }
    return bytes;
}

export function full(header, body, first = 15, second = 25) {
    const h = pack('0' + header + marker);
    const offset = h.length + 6;
    return Buffer.concat([Buffer.from([0,first,second,offset >> 16,offset >> 8,offset]),h,pack(body + marker)]);
}

export function partial(body, cr = 14, cb = 19) {
    return Buffer.concat([Buffer.from([1,cr,cb]),pack(body + marker + '0111011001110011')]);
}

export function run(type, count = 1) {
    if (count === 1) return b(type,3) + '0';
    if (count < 17) return b(type,3) + '1' + b(count-2,4);
    let n = count - 17;
    let bits = b(type,3) + '11111';
    for (let i = 0; i < 2 && n >= 128; i++) {
        bits += b(n & 127 | 128,8);
        n >>= 7;
    }
    return bits + b(n,8);
}

function dc(v) {
    const n = Math.abs(v);
    const sign = v < 0 ? '1' : '0';
    if (n === 0) return '00';
    if (n === 1) return '01' + sign;
    if (n < 4) return '10' + b(n-2,1) + sign;
    if (n < 8) return '110' + b(n-4,2) + sign;
    return '1'.repeat((n+16) >> 3) + '0' + b(n & 7,3) + sign;
}

function rice(pos) {
    const n = random(8);
    const k = pos <= 5 ? (n < 4 ? 2 : 3) : Math.min(3,n+1);
    return '1' + '1'.repeat(n) + '0' + b(random(1 << k),k) + b(random(2),1);
}

function luma() {
    let bits = '';
    let pos = 1;
    while (pos < 64) {
        const choice = random(12);
        if (choice === 0) return bits + '0010';
        if (choice === 1) {
            const ext = random(4);
            pos += 3 + ext;
            bits += '0011' + b(ext,2);
            if (ext === 3) {
                let chunk;
                do {
                    chunk = random(8);
                    bits += b(chunk,3);
                    pos += chunk;
                } while (chunk === 7 && pos < 64);
            }
            continue;
        }
        bits += choice < 5 ? ['000','010','011'][choice - 2] : rice(pos);
        pos++;
    }
    return bits;
}

function delta(prev, width) {
    if (prev !== 0) return b(random(1 << width),width);
    if (width !== 1) return dc(random(355)-177);
    return ['0','10','11'][random(3)];
}

// Invert the JPEG K.5 table only to synthesize each legal codeword.
// The original decoder remains responsible for the expected pixels.
function symbols() {
    const source = readFileSync(new URL('../../../vendor/viewer/ard/decoders/mvs-huffman.js',import.meta.url),'utf8');
    const values = source.split('const AC_LUMINANCE_VALUES = new Uint8Array([')[1].split(']);')[0].trim().split(/,\s*/).map(Number);
    assert.equal(values.length,162);
    const symbols = [];
    let code = 0;
    for (const [i,count] of [0,2,1,3,3,2,4,3,5,5,4,4,0,0,1,125].entries()) {
        for (let j = 0; j < count; ++j) symbols.push({bits:b(code++,i+1),symbol:values[symbols.length]});
        code *= 2;
    }
    return symbols;
}

const codes = symbols();
const eob = codes.find(c => c.symbol === 0).bits;
const zrl = codes.find(c => c.symbol === 240).bits;

function chroma(index, limit, skip) {
    if (!limit) return '';
    let consumed = 0;
    let bits = '';
    while (skip > 0 && consumed < Math.min(limit,64)) {
        bits += zrl;
        consumed += 16;
        skip--;
    }
    if (consumed >= Math.min(limit,64)) return bits;
    const code = codes[index % codes.length];
    bits += code.bits;
    const width = code.symbol & 15;
    if (code.symbol === 0) return bits;
    if (width) bits += b(random(1 << width),width);
    consumed += (code.symbol >> 4) + 1;
    return bits + (consumed < Math.min(limit,64) ? eob : '');
}

function refine(mvs, tile, i, cr, cb) {
    // Only use the full baseline to select valid widths for input bits.
    const threshold = mvs._tileDescThreshold[tile];
    const count = i % 64;
    let bits = '01' + b(count,6);
    let predictor = 1;
    for (let pos = threshold ? 1 : 0; pos <= count; pos++) {
        const width = threshold < 15 ? (pos < threshold ? 3 : 4) : (pos < threshold ? 1 : 3);
        const prev = predictor < 64 ? mvs._tileDescYCoeffs[tile*64 + predictor] : 0;
        bits += delta(prev,width);
        predictor++;
    }
    bits += delta(mvs._tileDescCrDC[tile],1) + chroma(i,cr,0);
    bits += delta(mvs._tileDescCbDC[tile],1) + chroma(i+51,cb,i % 5);
    return bits;
}

export class Viewer {
    constructor(width,height) {
        this.decoders = new Map([[1011,new Mvs()],[1000,new Half()],[1001,new Gray()]]);
        this.resize(width,height);
    }

    resize(width,height) {
        this.width = width;
        this.height = height;
        this.pixels = Buffer.alloc(width*height*4);
        for (let i = 3; i < this.pixels.length; i += 4) this.pixels[i] = 255;
    }

    blitImage(x,y,w,h,arr,offset) {
        for (let row = 0; row < h; row++) {
            const src = offset + row*w*4;
            this.pixels.set(arr.subarray(src,src+w*4),((y+row)*this.width+x)*4);
        }
    }

    digest() {
        // Channel normalization and hashing are outside the timing loop.
        const bgra = Buffer.from(this.pixels);
        for (let i = 0; i < bgra.length; i += 4) {
            const r = bgra[i];
            bgra[i] = bgra[i+2];
            bgra[i+2] = r;
        }
        return createHash('sha256').update(bgra).digest('hex');
    }

    submit(enc,payload,x = 0,y = 0,w = this.width,h = this.height) {
        const sock = {
            rQwait: () => false, rQshift32: () => payload.length,
            rQshiftBytes: n => { assert.equal(n,payload.length); return payload; },
        };
        assert.equal(this.decoders.get(enc).decodeRect(x,y,w,h,sock,this,24),true);
    }
}

export function compressor(flush = constants.Z_SYNC_FLUSH) {
    const z = createDeflate({level: 3});
    const parts = [];
    z.on('data',chunk => parts.push(chunk));
    return {
        async push(bytes) {
            if (!z.write(bytes)) await once(z,'drain');
            await new Promise((resolve,reject) => {
                const error = e => reject(e);
                z.once('error',error);
                z.flush(flush,() => { z.removeListener('error',error); resolve(); });
            });
            return Buffer.concat(parts.splice(0));
        },
        close: () => z.destroy(),
    };
}

export async function vectors(row) {
    const oldWarn = console.warn;
    console.warn = (...args) => { throw Error('Invalid reference fixture ' + args.join(' ')); };
    let viewer;
    function reset(w,h) {
        viewer = new Viewer(w,h);
        row('new',w,h);
    }
    function draw(payload,x = 0,y = 0,w = viewer.width,h = viewer.height,enc = 1011) {
        viewer.submit(enc,payload,x,y,w,h);
        row('draw',enc,x,y,w,h,hex(payload),viewer.digest());
    }
    try {
        reset(38,25);
        const colors = b(129,8)+b(14,6)+b(43,6);
        const bitmap = '10101010' + b(0x55aa0001,32);
        const single = run(0) + run(3) + run(4,2);
        const palette = run(4,2) + run(1,2);
        const bottom = run(2,4);
        draw(full(single+palette+bottom,bitmap + '00' + colors + '01' +
            '10' + colors + '0'.repeat(20) + bitmap + '11' + bitmap),3,1,30,23);
        draw(partial('00'.repeat(6)+'10'.repeat(6)),3,1,30,23);
        draw(full(run(4,2),'11' + bitmap + '01'),4,4,16,8);
        draw(full(run(0,4)+run(1,4),''),6,9,32,16);
        draw(full(run(2,4),''),6,17,32,8);
        draw(full(run(0,20),''),0,0,38,25);

        reset(16,8);
        const mvs = viewer.decoders.get(1011);
        for (let i = 0; i < 768; i++) {
            const first = [0,1,2,6,9,14,15,17,25,63,64,255][i % 12];
            const second = random(256);
            if (i % 19 === 5) draw(Uint8Array.from([2,...Array.from({length:128},() => random(256))]),0,0,0,0);
            const dct = '000'+dc(random(97)-48)+dc(random(97)-48)+dc(random(513)-256)+luma();
            const other = i % 3 === 0 ? '1' : '011'+dc(random(51)-25)+luma();
            draw(full(run(5,2),dct+other,first,second));
            const cr = i < codes.length ? 64 : [0,1,14,19,63,64,255][i % 7];
            const cb = [64,19,0,63,255][i % 5];
            draw(partial(refine(mvs,0,i,cr,cb) + refine(mvs,1,i+39,cr,cb),cr,cb));
            draw(partial('110' + b(i*2+1,16) + '111'));
            if (i % 7 === 0) {
                row('release');
                draw(full(run(6)+run(7),b(i*2+1,16)));
                draw(partial('00' + refine(mvs,1,i+49,cr,cb),cr,cb));
                draw(partial('0000'));
            }
        }
        viewer.resize(19,9);
        row('resize',19,9);
        draw(full(run(6)+run(7,5),b(1,16)));

        reset(71,21);
        const streams = [compressor(),compressor()];
        try {
            for (let n = 0; n < 130; n++) {
                const w = n % 65 + 1, h = n % 15 + 1;
                for (let kind = 0; kind < 2; kind++) {
                    const bytes = Buffer.alloc(Math.ceil(w/(kind ? 2 : 8))*h);
                    for (let i = 0; i < bytes.length; i++) bytes[i] = (i*13 + n) % 256;
                    draw(await streams[kind].push(bytes),2,3,w,h,1000+kind);
                }
                if (n % 9 === 0) row('release');
            }
        } finally {
            streams.forEach(s => s.close());
        }

        for (let i = 0; i < 2048; i++) {
            const block = new Int32Array(64);
            const samples = new Uint8Array(64);
            for (let j = 0; j < 64; j++) {
                if (random(4) === 0 || i % 4 === 2) continue;
                block[j] = (random(i % 3 ? 255 : 65536) - (i % 3 ? 127 : 32768))*random(256);
            }
            block[0] = random(65000)-32500;
            idct8x8(block,samples);
            row('idct',block.join(','),hex(samples));
        }
    } finally {
        console.warn = oldWarn;
    }
}
