import { test } from 'node:test';
import { deepEqual, equal } from 'node:assert/strict';
import RawDecoder from '../../vendor/viewer/noVNC/core/decoders/raw.js';

function rectangle(width, height, depth, limit) {
    const decoder = new RawDecoder();
    if (limit !== undefined) decoder.maxBlitPixels = limit;
    const output = [];
    const byteLength = width * height * (depth === 8 ? 1 : 4);
    const source = Uint8Array.from({length:byteLength + 9}, (_,i) => (i * 53) % 256);
    let read = 7;
    const sock = {
        rQwait: (_,size) => available - read < size,
        rQshiftBytes(size) {
            const view = source.subarray(read, read + size);
            read += size;
            return view;
        },
    };
    const display = {
        blitImage(x,y,w,h,data) {
            equal(x,12);
            equal(y,34 + output.reduce((n,item) => n + item.h, 0));
            equal(w,width);
            equal(data.length,width*h*4);
            for (let i = 3; i < data.length; i += 4) equal(data[i],255);
            output.push({h, data:data.slice()});
        },
    };
    let available = 7;
    const decode = () => decoder.decodeRect(12,34,width,height,sock,display,depth);
    equal(decode(),false);
    while (available + 16787 < byteLength + 7) {
        available += 16787;
        equal(decode(),false);
    }
    available = byteLength + 6;
    equal(decode(),false);
    available = source.length;
    equal(decode(),true);
    equal(read,byteLength + 7);
    return output;
}

test('Android uploads a fragmented RAW desktop patch in one canvas call', () => {
    const single = rectangle(256,192,24);
    const batched = rectangle(256,192,24,65536);
    equal(single.length,192);
    equal(batched.length,1);
    deepEqual(batched[0].data, new Uint8Array(Buffer.concat(single.map(v => v.data))));
});

for (const depth of [8, 24]) {
    test('RAW stripes at depth ' + depth + ' consume only their own rectangle', () => {
        const single = rectangle(960,600,depth);
        const batched = rectangle(960,600,depth,65536);
        deepEqual(batched.map(x => x.h),[68,68,68,68,68,68,68,68,56]);
        const concat = items => Buffer.concat(items.map(x => x.data));
        deepEqual(concat(batched),concat(single));
    });
}
