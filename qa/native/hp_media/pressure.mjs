// Compare the original queue pressure decision with the native desktop
// FIFO projection. No sockets, timers, driver calls or decoded input.
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { it } from 'node:test';
import { nativeSparseFixture } from '../../../vendor/viewer/ard/tests/video-fixture.mjs';

const lines = [];
for (const codec of ['avc','hevc']) {
    for (const sparse of [0,1]) {
        for (const n of [20,23,24,25,28,48,51,52,53,60,80]) {
            for (const age of [0,109,110,150]) {
                it(`${codec} sparse=${sparse} waiting=${n} age=${age}`, t => {
                    const q = nativeSparseFixture(t, () => false, false);
                    q.sink._gpuAvc = codec === 'avc';
                    try {
                        for (let i=0; i<n; ++i) {
                            const frame = sparse && i<4 ? i+1 : 1+3*sparse+Math.floor(i/4);
                            q.submit(frame, i%4);
                        }
                        const decoder = {
                            processingQueueSize: n,
                            transportStats: {oldestQueuedAgeMs:age},
                            omitDisplay(dons) {
                                this.marked = dons;
                                return new Set(dons);
                            },
                        };
                        assert.equal(q.sink._sourceOf.size, n);
                        q.sink._catchUpHevc(decoder, q.sink._latestSource);
                        const omitted = decoder.marked ?? [];
                        assert.equal(q.sink.stats.catchUps || 0, Number(omitted.length > 0));
                        lines.push([codec,sparse,n,age,...omitted].join(' '));
                    } finally {
                        q.sink.close();
                    }
                });
            }
        }
    }
}
it('writes the ordered pressure decisions', () => {
    assert.equal(lines.length, 176);
    writeFileSync(process.argv[2], lines.join('\n')+'\n');
});
