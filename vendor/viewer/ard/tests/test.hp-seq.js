/*
 * Unit tests for 16-bit counters that wrap.
 *
 * Run: node --test ard/tests/test.hp-seq.js
 */

import { describe, it } from 'node:test';
import { strictEqual } from 'node:assert';

import { seqDelta, extendSeq, Reception } from '../hp/seq.js';

describe('Wrapping counters', () => {
    it('measures the shorter way round', () => {
        strictEqual(seqDelta(5, 5), 0);
        strictEqual(seqDelta(6, 5), 1);
        strictEqual(seqDelta(5, 6), -1);
        strictEqual(seqDelta(0, 65535), 1);
        strictEqual(seqDelta(65535, 0), -1);
        strictEqual(seqDelta(3, 65530), 9);
        strictEqual(seqDelta(65530, 3), -9);
        strictEqual(seqDelta(32767, 0), 32767);
        strictEqual(seqDelta(0, 32768), -32768);
    });

    it('takes extended values on either side', () => {
        strictEqual(seqDelta(2, 65536 * 7 + 65535), 3);
        strictEqual(seqDelta(65536 * 7 + 2, 65535), 3);
        strictEqual(seqDelta(65535, -1), 0);
        strictEqual(seqDelta(0, -3), 3);
    });

    it('extends a value to the one nearest the reference', () => {
        strictEqual(extendSeq(100, 101), 101);
        strictEqual(extendSeq(100, 99), 99);
        strictEqual(extendSeq(65535, 0), 65536);
        strictEqual(extendSeq(65536, 65535), 65535);
        strictEqual(extendSeq(65536 * 3 + 10, 12), 65536 * 3 + 12);
        strictEqual(extendSeq(65536 * 3 + 10, 65530), 65536 * 3 - 6);
    });

    it('works past 32 bits, where bit operations would not', () => {
        const far = 2 ** 40 + 65535;
        strictEqual(extendSeq(far, 1), 2 ** 40 + 65537);
        strictEqual(extendSeq(far, 65534), 2 ** 40 + 65534);
    });

    it('goes below zero for a value before the first one seen', () => {
        strictEqual(extendSeq(2, 65535), -1);
    });
});

describe('RTP receiver statistics', () => {
    it('unwraps both clocks and credits a late packet only once', () => {
        const stream = new Reception(24);
        strictEqual(stream.report(0), null);
        strictEqual(stream.update({seq:65534, timestamp:0xffffff00}, 0), false);
        strictEqual(stream.update({seq:0, timestamp:224}, 20), true);
        const first = stream.report(20);
        strictEqual(first.highestSeq, 65536);
        strictEqual(first.fractionLost, 85);
        strictEqual(first.cumulativeLost, 1);
        strictEqual(first.jitter, 0);
        strictEqual(stream.update({seq:65535, timestamp:0xffffff00}, 30), true);
        stream.update({seq:65535, timestamp:0xffffff00}, 31);
        const next = stream.report(50);
        strictEqual(next.stats.reordered, 1);
        strictEqual(next.stats.duplicates, 1);
        strictEqual(next.stats.received, 1);
        strictEqual(next.jitter, 45);
        strictEqual(next.cumulativeLost, 0);
        strictEqual(next.fractionLost, 0);
    });

    it('bounds history and excludes packets preceding the first observation', () => {
        const stream = new Reception(48);
        for (let n = 5; n < 70005; ++n) stream.update({seq:n & 65535, timestamp:n*480}, n*10);
        stream.update({seq:500}, 700050);
        stream.update({seq:70004 & 65535}, 700051);
        const report = stream.report(700060);
        strictEqual(report.cumulativeLost, 0);
        strictEqual(report.highestSeq, 70004);
        strictEqual(report.stats.received, 70000);
        strictEqual(report.stats.duplicates, 1);
        strictEqual(report.stats.expired, 1);
        strictEqual(report.stats.jitterMs, 0);
    });
});
