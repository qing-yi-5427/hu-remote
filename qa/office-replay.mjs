// Virtual-clock replay of the real VideoSink. No network, native clipboard or desktop access.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseArgs } from 'node:util';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { execFileSync } from 'node:child_process';

const {values: opts} = parseArgs({options:{
    reference:{type:'boolean'},
    ...Object.fromEntries(['scenario','seed','rounds','out','baseline','trace'].map(k => [k,{type:'string'}])),
}});
assert(['on','off',undefined].includes(opts.trace));
if (opts.reference) {
    assert(opts.trace !== 'on', 'reference sink has no trace');
    // Load the pinned VideoSink only, using the same fixtures and supporting modules.
    // This does not switch branches or modify the checkout.
    const {registerHooks} = await import('node:module');
    assert(registerHooks,'--reference requires Node 22.15+ or 24+');
    const source = execFileSync('git',['show','45bf69ca16ce776126216e37e1fa6541610ba093:vendor/viewer/ard/hp/video-sink.js'],{encoding:'utf8'});
    registerHooks({load(url,context,next) {
        if (url.endsWith('/ard/hp/video-sink.js')) return {format:'module',shortCircuit:true,source};
        return next(url,context);
    }});
}
const {nativeSparseFixture,trainFullCaptures} = await import('../vendor/viewer/ard/tests/video-fixture.mjs');
const seed = Number(opts.seed ?? 2727), rounds = Number(opts.rounds ?? 10);
assert(Number.isSafeInteger(seed) && seed >= 0 && seed <= 0xffffffff);
assert(Number.isSafeInteger(rounds) && rounds >= 1 && rounds <= 1000);
const dir = opts.out ?? 'qa/results/office';
const scenes = ['top','repeat','expand','idle','ack','lower15','lower16','lower17','lower35','lower36','lower37',
                'lower119','lower120','lower121','pending','pendingExpand'];
const selected = opts.scenario ? opts.scenario.split(',') : scenes;
assert(new Set(selected).size === selected.length);
assert(selected.every(s => scenes.includes(s)), 'unknown scenario');
const quantile = (xs,p) => xs.length ? [...xs].sort((a,b)=>a-b)[Math.ceil(p*xs.length)-1] : '';
const metrics = xs => [0.5,0.95,1].map(p => quantile(xs,p));
const key = r => [r.scenario,r.codec,r.seed,r.round].join('/');
const baseline = new Map();
if (opts.baseline) {
    assert(resolve(opts.baseline) !== resolve(dir),'choose separate baseline and output directories');
    for (const line of readFileSync(join(opts.baseline,'samples.jsonl'),'utf8').trim().split('\n')) {
        const r = JSON.parse(line);
        assert(!baseline.has(key(r)));
        baseline.set(key(r),r);
    }
    assert(baseline.size);
}
mkdirSync(dir,{recursive:true});

function replay(t,r) {
    const q = nativeSparseFixture(t);
    try {
        const {sink,wait,paint,accept,batches} = q;
        sink._gpuAvc = r.codec === 'avc';
        if (opts.trace === 'on') sink.enableStripeTrace();
        trainFullCaptures(q);
        const advance = ms => { for (let i=0;i<ms;i++) wait(1); };
        const prior = [6,6,6,6];
        let source = 7;
        const pending = r.scenario.startsWith('pending');
        const warm = pending || ['repeat','expand','ack'].includes(r.scenario);
        if (warm) {
            for (;source<11;source++) {
                paint(source,0);
                paint(source,3);
                advance(36);
                if (source !== 10 || r.scenario !== 'ack') accept();
                prior[0] = prior[3] = source;
            }
        }
        if (r.scenario === 'idle') advance(200);
        advance(r.jitter);
        if (!pending) sink.noteInput();
        const start = performance.now();
        paint(source,0);
        prior[0] = source;
        if (warm) {
            paint(source,3);
            prior[3] = source;
            if (r.scenario === 'ack') { advance(22); accept(); }
        }
        if (pending) { advance(2); sink.noteInput(); }
        const full = r.scenario.startsWith('lower') || r.scenario === 'expand' || r.scenario === 'pendingExpand';
        if (r.scenario === 'expand' || r.scenario === 'pendingExpand') {
            // A disjoint pattern can turn into a scroll. A partial commit
            // before the two interior stripes would briefly mix generations.
            advance(3);
            for (const i of [1,2]) { paint(source,i); prior[i] = source; }
        } else if (full) {
            advance(Number(r.scenario.slice(5)));
            for (let i=1;i<4;i++) { paint(source,i); prior[i] = source; }
        }
        advance(150);
        r.finalWaitMs = batches.at(-1).clock - start;
        const updates = batches.filter(b => b.source === source);
        r.waitMs = updates[0]?.clock - start;
        r.submits = updates.length;
        r.split = full && updates[0]?.stripes.length !== 4;
        while (sink._gpuAcks.length) accept();
        if (sink.stripeSnapshot && opts.trace === 'on') r.diagnostics = sink.stripeSnapshot().recent.filter(x => x.source === source);
        assert(updates.length > 0);
        if (full && (pending || r.scenario === 'expand' || Number(r.scenario.slice(5)) < 120)) assert(!r.split);
        assert.deepEqual(q.surface,prior.flatMap((n,i)=>[20*n+2*i,20*n+2*i+1]));
    } finally { q.sink.close(); }
}

test('office stripe replay', async t => {
    const rows = [], csv = ['scenario,codec,n,failures,splitUpdates,p50Ms,p95Ms,maxMs,baseP50Ms,baseP95Ms,baseMaxMs,fasterPairs,slowerPairs'];
    for (const scenario of selected) for (const codec of ['avc','hevc']) {
        const group = [], before = [], deltas = [];
        for (let round=1;round<=rounds;round++) {
            const jitter = ((Math.imul(seed ^ round, 2654435761) >>> 16) % 5);
            const row = {scenario,codec,seed,round,jitter,reference:!!opts.reference,trace:opts.trace === "on",ok:false};
            rows.push(row);
            await t.test(key(row), sub => {
                if (baseline.size) {
                    const a = baseline.get(key(row));
                    assert(a?.ok && a.jitter === jitter && Number.isFinite(a.waitMs), 'missing/failed baseline');
                    before.push(a.waitMs);
                }
                replay(sub,row);
                if (baseline.size) deltas.push(row.waitMs - before.at(-1));
                group.push(row.waitMs);
                row.ok = true;
            });
        }
        csv.push([scenario,codec,rounds,rounds-group.length,rows.filter(r=>r.scenario===scenario && r.codec===codec && r.split).length,
            ...metrics(group),...metrics(before),deltas.filter(d=>d<0).length,deltas.filter(d=>d>0).length].join(','));
    }
    writeFileSync(join(dir,'samples.jsonl'),rows.map(r=>JSON.stringify(r)).join('\n')+'\n');
    writeFileSync(join(dir,'summary.csv'),csv.join('\n')+'\n');
});
