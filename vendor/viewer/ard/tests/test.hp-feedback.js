/*
 * Unit tests for the high-performance RTCP feedback builders
 *
 * Run: node --test ard/tests/test.hp-feedback.js
 */

import { describe, it } from 'node:test';
import { deepStrictEqual, strictEqual, ok } from 'node:assert';

import { receiverReport, receptionReport, pictureAck, VideoRateFeedback, fullIntraRequest } from '../hp/feedback.js';

// Helper: hex string → Uint8Array
function hex(s) {
    const bytes = s.replace(/\s+/g, '').match(/.{2}/g);
    return new Uint8Array(bytes.map(b => parseInt(b, 16)));
}

// Helper: Uint8Array → hex string (for readable assertion messages)
function toHex(arr) {
    return Array.from(arr).map(b => b.toString(16).padStart(2, '0')).join('');
}

function u16(bytes, offset) {
    return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint16(offset, false);
}

function u32(bytes, offset) {
    return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(offset, false);
}

it('encodes the legacy Full INTRA-frame Request with the requester SSRC', () => {
    deepStrictEqual(fullIntraRequest({ ssrc: 0xa1b2c3d4 }), hex('80 c0 00 01 a1 b2 c3 d4'));
});

// Walk a compound packet, checking each RTCP length field (words − 1)
// against the bytes that are actually there. Returns the packet types.
function packetTypes(bytes) {
    const types = [];
    let offset = 0;
    while (offset < bytes.length) {
        ok(offset + 4 <= bytes.length, 'truncated RTCP header');
        strictEqual(bytes[offset] >> 6, 2, 'RTP version');
        const size = (u16(bytes, offset + 2) + 1) * 4;
        ok(offset + size <= bytes.length, 'RTCP length field runs past the packet');
        types.push(bytes[offset + 1]);
        offset += size;
    }
    strictEqual(offset, bytes.length);
    return types;
}

const SSRC = 0x73fd5806;
const SOURCE = 0x12671595;

// ===================================================================
//  Receiver report
// ===================================================================
describe('receiverReport', () => {
    it('reproduces a report with only a sequence number', () => {
        const out = receiverReport({ ssrc: SSRC, sourceSsrc: SOURCE, highestSeq: 0x6361 });
        strictEqual(toHex(out), toHex(hex(
            '81c90007 73fd5806 12671595 00000000 00006361 00000000 00000000 00000000' +
            '81ca0002 73fd5806 01000000')));
    });

    it('reproduces a report with jitter, LSR and DLSR', () => {
        const out = receiverReport({
            ssrc: SSRC, sourceSsrc: SOURCE, highestSeq: 0x6e9c,
            jitter: 0x667, lsr: 0x01bb8eb5, dlsr: 0x0bf1,
        });
        strictEqual(toHex(out), toHex(hex(
            '81c90007 73fd5806 12671595 00000000 00006e9c 00000667 01bb8eb5 00000bf1' +
            '81ca0002 73fd5806 01000000')));
    });

    it('is a 44-byte Uint8Array', () => {
        const out = receiverReport({ ssrc: 1, sourceSsrc: 2, highestSeq: 3 });
        ok(out instanceof Uint8Array);
        strictEqual(out.length, 44);
    });

    it('is a receiver report followed by an SDES packet', () => {
        const out = receiverReport({ ssrc: 1, sourceSsrc: 2, highestSeq: 3 });
        deepStrictEqual(packetTypes(out), [201, 202]);
        strictEqual(u16(out, 2), 7);
        strictEqual(u16(out, 34), 2);
    });

    it('defaults the optional fields to 0', () => {
        const out = receiverReport({ ssrc: 1, sourceSsrc: 2, highestSeq: 3 });
        deepStrictEqual(out.subarray(12, 16), hex('00000000'));
        deepStrictEqual(out.subarray(20, 32), hex('000000000000000000000000'));
        deepStrictEqual(out, receiverReport({
            ssrc: 1, sourceSsrc: 2, highestSeq: 3,
            jitter: 0, lsr: 0, dlsr: 0, fractionLost: 0, cumulativeLost: 0,
        }));
    });

    it('writes the loss fields', () => {
        const out = receiverReport({
            ssrc: 1, sourceSsrc: 2, highestSeq: 3, fractionLost: 0x40, cumulativeLost: 0x010203,
        });
        deepStrictEqual(out.subarray(12, 16), hex('40010203'));
    });

    it('accepts SSRCs with the top bit set', () => {
        const out = receiverReport({ ssrc: 0xfedcba98, sourceSsrc: 0x80000000, highestSeq: 0xffffffff });
        strictEqual(u32(out, 4), 0xfedcba98);
        strictEqual(u32(out, 8), 0x80000000);
        strictEqual(u32(out, 16), 0xffffffff);
        strictEqual(u32(out, 36), 0xfedcba98);
    });

    it('clamps values to their fields', () => {
        const out = receiverReport({
            ssrc: 2 ** 32 + 5, sourceSsrc: 2 ** 40, highestSeq: 2 ** 33,
            jitter: 2 ** 32, lsr: Infinity, dlsr: 2 ** 53,
            fractionLost: 256, cumulativeLost: 2 ** 24,
        });
        strictEqual(toHex(out), toHex(hex(
            '81c90007 ffffffff ffffffff ffffffff ffffffff ffffffff 00000000 ffffffff' +
            '81ca0002 ffffffff 01000000')));
    });

    it('turns negative and non-finite values into 0', () => {
        const out = receiverReport({
            ssrc: SSRC, sourceSsrc: SOURCE, highestSeq: -1,
            jitter: NaN, lsr: -Infinity, dlsr: -0.5,
            fractionLost: -3, cumulativeLost: NaN,
        });
        deepStrictEqual(out, receiverReport({ ssrc: SSRC, sourceSsrc: SOURCE, highestSeq: 0 }));
    });

    it('floors fractional values', () => {
        const out = receiverReport({
            ssrc: 1.9, sourceSsrc: 2.5, highestSeq: 3.99,
            jitter: 4.7, lsr: 5.1, dlsr: 6.999,
            fractionLost: 7.5, cumulativeLost: 8.5,
        });
        deepStrictEqual(out, receiverReport({
            ssrc: 1, sourceSsrc: 2, highestSeq: 3,
            jitter: 4, lsr: 5, dlsr: 6, fractionLost: 7, cumulativeLost: 8,
        }));
    });
});

// ===================================================================
//  Picture acknowledgement
// ===================================================================
describe('pictureAck', () => {
    it('reproduces an acknowledgement', () => {
        const out = pictureAck({ ssrc: SSRC, don: 0x3196 });
        strictEqual(toHex(out), toHex(hex('80cc0003 73fd5806 00000005 00003196')));
    });

    it('is a single 16-byte APP packet', () => {
        const out = pictureAck({ ssrc: 1, don: 2 });
        ok(out instanceof Uint8Array);
        strictEqual(out.length, 16);
        deepStrictEqual(packetTypes(out), [204]);
        strictEqual(u16(out, 2), 3);
    });

    it('accepts an SSRC with the top bit set', () => {
        const out = pictureAck({ ssrc: 0x80000001, don: 0xffff });
        strictEqual(toHex(out), toHex(hex('80cc0003 80000001 00000005 0000ffff')));
    });

    it('writes the decoding order number as a u32', () => {
        strictEqual(u32(pictureAck({ ssrc: 1, don: 0x12345678 }), 12), 0x12345678);
        strictEqual(u32(pictureAck({ ssrc: 1, don: 2 ** 32 }), 12), 0xffffffff);
    });

    it('clamps and floors', () => {
        strictEqual(u32(pictureAck({ ssrc: 1, don: -1 }), 12), 0);
        strictEqual(u32(pictureAck({ ssrc: 1, don: NaN }), 12), 0);
        strictEqual(u32(pictureAck({ ssrc: 1, don: 7.9 }), 12), 7);
        strictEqual(u32(pictureAck({ ssrc: -1, don: 0 }), 4), 0);
        strictEqual(u32(pictureAck({ ssrc: 2 ** 32, don: 0 }), 4), 0xffffffff);
    });
});

// ===================================================================
//  Rate control report
// ===================================================================
describe('VideoRateFeedback', () => {
    it('waits for a valid packet and echoes its middle timestamp bits', () => {
        const leg = new VideoRateFeedback();
        for (const invalid of [-1, NaN, Infinity, 2 ** 32, 1.5]) leg.receive(invalid, 0);
        leg.receive(400, NaN);
        strictEqual(leg.report(SSRC, 1), null);
        leg.receive(0xab1234ef, 997.1);
        const out = leg.report(SSRC, 1000);
        deepStrictEqual(packetTypes(out), [204]);
        deepStrictEqual(out, hex(
            '80cc0007 73fd5806 5243544c 85000004 1234 00000000 0002 0400 0000 0001 ea60'));
    });

    it('counts fragments, sampling queue growth once per newer timestamp', () => {
        const leg = new VideoRateFeedback();
        leg.receive(0, 0);
        leg.receive(2400, 200);
        leg.receive(2400, 220);
        leg.receive(2000, 235);
        const out = leg.report(0xdeadbeef, 250);
        strictEqual(u32(out, 4), 0xdeadbeef);
        strictEqual(u16(out, 16), 2000 >>> 8);
        strictEqual(u16(out, 22), 15);
        strictEqual(u16(out, 26), 81);
        strictEqual(u16(out, 28), 4);
        leg.receive(4800, 250);
        ok(u16(leg.report(SSRC, 250), 26) > 81);
    });

    it('wraps the 12-bit count without setting loss or delay bits', () => {
        const leg = new VideoRateFeedback();
        for (let i = 0; i < 65537; i++) {
            leg.receive(i * 24, i);
            if (i === 4094) strictEqual(u16(leg.report(SSRC, i), 28), 4095);
        }
        strictEqual(u32(leg.report(SSRC, 65536), 26), 1);
    });

    it('handles RTP and receiver clock wrap independently', () => {
        const leg = new VideoRateFeedback();
        leg.receive(0xfffffff0, 63990);
        leg.receive(224, 64000);
        const out = leg.report(SSRC, 64000);
        strictEqual(u16(out, 24), 0);
        strictEqual(u16(out, 26), 0);
        leg.receive(464, 64110);
        strictEqual(u16(leg.report(SSRC, 64110), 26), 81);
    });

    it('bounds hold time and restarts the estimate after a discontinuity', () => {
        const leg = new VideoRateFeedback();
        leg.receive(1, 0);
        leg.receive(241, 110);
        strictEqual(u16(leg.report(SSRC, 80000), 22), 65535);
        leg.receive(481, 80000);
        strictEqual(u16(leg.report(SSRC, 80000), 26), 0);
        strictEqual(u16(leg.report(SSRC, 80000), 28), 3);
        strictEqual(leg.report(SSRC, NaN), null);
    });

    it('saturates the delay field without pushing bits into the loss field', () => {
        const leg = new VideoRateFeedback();
        leg.receive(0, 0);
        for (let k = 1; k <= 20; k++) leg.receive(240 * k, 10000 + 10 * k);
        const out = leg.report(SSRC, 10210);
        strictEqual(u16(out, 26), 65535);
        strictEqual(u16(out, 28), 21);
        strictEqual(u16(out, 30), 60000);
    });

    it('tracks a declining baseline without negative delay', () => {
        const leg = new VideoRateFeedback();
        leg.receive(100, 0);
        leg.receive(2500, 40);
        strictEqual(u16(leg.report(SSRC, 70), 26), 0);
    });
});

it('sends separate substream statistics under a single receiver SSRC and SDES', () => {
    const blocks = [0, 1, 2, 3].map(i => ({sourceSsrc:SOURCE+i, highestSeq:70000+i, jitter:i+2,
        fractionLost:2*i, cumulativeLost:i, lsr:i+100, dlsr:123+i}));
    const report = receptionReport(SSRC, blocks);
    deepStrictEqual(packetTypes(report), [201, 202]);
    strictEqual(report.length, 116);
    strictEqual(report[0], 0x84);
    strictEqual(u32(report,4), SSRC);
    for (const [i, block] of blocks.entries()) {
        const single = receiverReport({ssrc:SSRC, ...block});
        deepStrictEqual(report.subarray(8+24*i,32+24*i), single.subarray(8,32));
    }
    deepStrictEqual(receptionReport(SSRC, blocks.slice(0,1)), receiverReport({ssrc:SSRC,...blocks[0]}));
});
