// Node 22.15+ can mirror Gradle's asset overlay without a build tree.
import { test } from 'node:test';
import { deepEqual, equal, ok, throws } from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { raster } from '../../vendor/viewer/ard/tests/video-fixture.mjs';
import { VideoSink, nativeOverlayPlacement } from '../../vendor/viewer/ard/hp/video-sink.js';
import { VideoAssembler } from '../../vendor/viewer/ard/hp/rtp-video.js';
import { HpSession } from '../../vendor/viewer/ard/hp/session.js';
import { AudioSink } from '../../vendor/viewer/ard/hp/audio-sink.js';
import { parseDisplayRequest } from '../../vendor/viewer/ard/hp/virtual-display.js';
import { outputCadence, steadyState } from './media/media-metrics.js';

const mediaUrl = new URL('../viewer/media.js', import.meta.url).href;
const bundle = new URL('../../vendor/viewer/', import.meta.url);
registerHooks({
    resolve(specifier, context, next) {
        if (context.parentURL === mediaUrl && specifier.startsWith('./ard/')) {
            return {url:new URL(specifier, bundle).href, shortCircuit:true};
        }
        if (context.parentURL?.startsWith(bundle.href) && specifier === '../../media.js') {
            return {url:mediaUrl, shortCircuit:true};
        }
        return next(specifier, context);
    },
});
const {AndroidAudio, AndroidAvc, AdaptiveQuality, adjustedDisplay, installMedia} = await import(mediaUrl);

// SPS, PPS and slice header from the generated P3 debug stream.
const key = new Uint8Array(Buffer.from(
    '000000010910000000016764002aacb403c0113f2e02d4303405000003000100000300788f1832a0' +
    '0000000168ef0fcb00000165888404afe4ff05e0fa81', 'hex'));

function port(t) {
    const calls = [];
    const native = {
        postMessage(data) {
            const view = new DataView(data);
            const op = view.getInt32(4, true);
            const end = op === 2 ? 16 : op === 9 ? 8 : view.byteLength;
            const words = Array.from({length:end / 4}, (_, i) => view.getInt32(i * 4, true));
            calls.push({words, data:new Uint8Array(data, end)});
        },
    };
    const original = globalThis.window;
    globalThis.window = {Hu:{}, HuMedia:native, ipc:{}, addEventListener(){}, removeEventListener(){}};
    t.after(() => original ? globalThis.window = original : delete globalThis.window);
    return {calls, reply:(...words) => native.onmessage({data:words.join(' ')})};
}

test('Android only reuses an owned buffer with exactly one local header and no trailing data', t => {
    let decoder;
    t.after(() => decoder?.close());
    const {calls} = port(t);
    decoder = new AndroidAvc(() => {}, {width:1920, height:1080, stripes:1}, {}, {}, () => {});
    for (const [prefix, tail, owned] of [[16,0,true], [16,0,false], [0,0,true], [8,0,true], [24,0,true], [16,1,true]]) {
        const storage = new Uint8Array(prefix + key.length + tail).fill(0xab);
        storage.set(key, prefix);
        const before = storage.slice();
        const reuse = owned && prefix === 16 && !tail;
        decoder.submit({data:storage.subarray(prefix, prefix + key.length), key:true, don:2, frame:9}, owned);
        const {words, data} = calls.at(-1);
        equal(data.buffer === storage.buffer, reuse);
        if (!reuse) deepEqual(storage, before);
        deepEqual(words, [decoder.id, 2, decoder.next, 1]);
        deepEqual(data, key);
    }
});

test('H.264 fragments wrap and arrive out of order without copying the final Android access unit', async t => {
    const {calls} = port(t);
    await VideoSink.codecCapabilities({avcOnly:true});
    const {sink} = raster(t, 1920, 1080, 1, {window}, {beforeReveal:() => false});
    sink._watchGpuLayout = () => {};
    sink._gpuAvc = true;
    sink._decoder = sink._configureNative(AndroidAvc);
    const session = Object.assign(Object.create(HpSession.prototype), {
        _sink:sink, state:'streaming', _now:() => 0,
        stats:{pictures:0, keyPictures:0}, _feedback:{acks:false},
    });
    const pictures = [];
    const assembler = new VideoAssembler({codec:'h264', baseSsrc:1, stripes:1,
        onStall() { throw Error('unexpected stall'); },
        onPicture(picture) { pictures.push(picture); session._onPicture(picture); }});
    assembler.avcPrefix = sink.avcPrefix;
    const send = (seq, frame, count, ...payload) => assembler.push({
        ssrc:1, seq, extension:Uint8Array.of(0,0,0,1,0,count,0,frame), payload:Uint8Array.from(payload),
    }, 0);
    try {
        send(0, 1, 2, 0x7c,0x45,0x34,0x56);
        send(65535, 1, 2, 0x7c,0x85,0xb8);
        send(2, 3, 1, 0x41,0x9a,3);
        equal(pictures.length, 1);
        send(1, 2, 1, 0x41,0x9a,2);
        equal(pictures.length, 3);
        equal(new Set(pictures.map(p => p.data.buffer)).size, 3);
        for (const [i, {data, don}] of pictures.entries()) {
            equal(don, i + 1);
            equal(calls[i + 1].data.buffer, data.buffer);
            deepEqual(calls[i + 1].words, [sink._decoder.id, 2, i + 1, i ? 0 : 1]);
            deepEqual([...data], i ? [0,0,0,1,0x41,0x9a,i+1] : [0,0,0,1,0x65,0xb8,0x34,0x56]);
        }
    } finally { sink.close(); }
});

test('P3 video crosses as binary Annex B, correlates tokens and transfers each native surface once', t => {
    const {calls, reply} = port(t);
    const events = [], stats = {};
    const gpu = {width:1920, height:1080, wide:true, stripes:1, presented:(...a) => events.push(a)};
    const frames = [];
    const decoder = new AndroidAvc(frame => frames.push(frame), gpu, {}, stats, reason => events.push(reason));
    t.after(() => decoder.close());
    decoder.submit({don:2 ** 32 + 1, key:true, data:key});
    const id = decoder.id;
    deepEqual(calls[0].words, [id,1,1920,1080,1,3]);
    deepEqual(calls[1].words, [id,2,1,1]);
    deepEqual(calls[1].data, key);
    reply(id,1,1,1,0,0);
    equal(stats.hardware, true);
    equal(stats.lowLatency, true);
    reply(id,2,1,1920,1080);
    equal(frames[0].timestamp, 2 ** 32 + 1);
    ok(decoder.presentGpu([{stripe:0, frame:frames[0]}], 1080));
    frames[0].close();
    deepEqual(calls.at(-1).words, [id,3,1,1080,0,1]);
    reply(id,3,1);
    deepEqual(events, [[1,false]]);
    reply(id,6,30,18234,598);
    equal(stats.surfaceP95Ms, 18.234);
    equal(stats.surfaceHz, 59.8);
    equal(stats.surfaceLong, undefined);
    reply(id,6,40,19234,588,0,39);
    deepEqual([stats.surfaceLong,stats.surfaceIntervals], [0,39]);
    reply(id,6,140,19234,588,4,120);
    deepEqual([stats.surfaceLong,stats.surfaceIntervals], [4,120]);
    for (const [n,total] of [[1,0],[8,7],[1,121],[-1,47],[2.5,55]]) {
        reply(id,6,150,19234,588,n,total);
        deepEqual([stats.surfaceLong,stats.surfaceIntervals], [undefined,undefined]);
    }
    decoder.close();
    reply(id,2,2,1920,1080);
    equal(frames.length, 1);
});

test('reference-only catch-up crosses a queued output safely, with bounded input', t => {
    const {calls, reply} = port(t);
    const outputs = [], omitted = [];
    const decoder = new AndroidAvc(frame => outputs.push(frame), {width:1920,height:1080,stripes:4}, {}, {},
        error => { throw Error(error); }, timestamp => omitted.push(timestamp));
    t.after(() => decoder.close());
    for (let don = 0; don < 4; don++) decoder.submit({don, key:true, data:key});
    deepEqual([...decoder.omitDisplay([0,2])], [1,3]);
    const id = decoder.id;
    deepEqual(calls.at(-1).words, [id,13,1,3]);
    reply(id,13,1);
    reply(id,2,2,1920,272);
    reply(id,2,3,1920,272);
    deepEqual(calls.at(-1).words, [id,5,3]);
    equal(outputs.length, 1);
    deepEqual(omitted, [0,2]);
    outputs[0].close();
    deepEqual(calls.at(-1).words, [id,5,2]);
    throws(() => decoder.submit({data:new Uint8Array(8 * 1024 * 1024 + 1)}), /queue limit/);
    for (let don = 4; don < 195; don++) decoder.submit({don, data:key});
    throws(() => decoder.submit({don:195, data:key}), /queue limit/);
    decoder.close();
});

for (const [count, age, skip, first] of [
    [4, 220, 0], [5, 79, 0], [5, 80, 1], [6, 90, 1], [7, 199, 1],
    [8, 80, 2], [9, 105, 2], [10, 120, 2], [11, 199, 2],
    [12, 79, 0], [12, 80, 11], [16, 170, 15], [52, 0, 51],
    [6, 210, 0, true],
]) {
    test('single-band catch-up, ' + count + ' pictures at ' + age + ' ms' + (first ? ' before first picture' : ''), async t => {
        const {calls, reply} = port(t);
        await VideoSink.codecCapabilities({avcOnly:true});
        let clock = 0;
        const {sink} = raster(t, 1920, 1080, 1, {window, performance:{now:() => clock}}, {beforeReveal:() => false});
        sink._watchGpuLayout = () => {};
        sink._gpuAvc = true;
        if (!first) {
            sink._fullShown = true;
            sink._firstStripes = new Set([0]);
        }
        sink._decoder = sink._configureNative(AndroidAvc);
        const id = sink._decoder.id;
        // Cross the 16-bit source counter boundary without wrapping the local tokens.
        const base = 65534;
        try {
            for (let don = 1; don <= count; don++) {
                if (don === count) clock = age;
                sink.push({codec:'h264', frame:(base+don)&0xffff, stripe:0, don, data:key, key:don === 1});
                if (don === 1) reply(id,1,1,1,0,0,1,1);
            }
            const messages = op => calls.filter(({words}) => words[1] === op).map(({words}) => words);
            equal(messages(2).length, count);
            deepEqual(messages(13), skip ? [[id,13,...Array.from({length:skip}, (_,i) => i+1)]] : []);
            equal(sink._catchUpSource, skip ? base + skip + 1 : null);
            for (let token = 1; token <= skip; token++) reply(id,13,token);
            equal(sink._decoder.acked, 0);
            for (let token = skip + 1; token <= count; token++) {
                reply(id,2,token,1920,1080);
                const serial = token - skip;
                deepEqual(calls.at(-1).words, [id,3,serial,1080,0,token]);
                if (skip && serial === 1) equal(sink._catchUpSource, base + token);
                reply(id,3,serial);
                equal(sink._catchUpSource, null);
            }
            equal(sink.stats.catchUps || 0, skip ? 1 : 0);
            equal(sink.stats.referenceOnly || 0, skip);
            equal(sink.stats.decoded, count);
            equal(sink.stats.commits, count - skip);
            equal(sink._decoder.decodeQueueSize, 0);
        } finally {
            sink.close();
        }
    });
}

test('long catch-up reclaims only obsolete pictures and waits for a real commit of the newest one', async t => {
    const {calls, reply} = port(t);
    await VideoSink.codecCapabilities({avcOnly:true});
    let clock = 0;
    const {sink} = raster(t, 1920, 1080, 1, {window, performance:{now:() => clock}}, {beforeReveal:() => false});
    sink._watchGpuLayout = () => {};
    sink._gpuAvc = sink._fullShown = true;
    sink._firstStripes = new Set([0]);
    sink._decoder = sink._configureNative(AndroidAvc);
    const id = sink._decoder.id;
    try {
        for (let don = 1; don <= 6; don++) {
            clock = don === 6 ? 200 : 0;
            sink.push({codec:'h264', frame:don, stripe:0, don, data:key, key:don === 1});
            if (don === 1) reply(id,1,1,1,0,0,1,1);
        }
        deepEqual(calls.at(-1).words, [id,13,1,2,3,4,5]);
        // Two notices crossed the omit request, three outputs were retired
        // before being announced. Only the sixth frame owns a display slot.
        reply([`${id} 2 1 1920 1080`, `${id} 2 2 1920 1080`, `${id} 13 3`,
            `${id} 13 4`, `${id} 13 5`, `${id} 2 6 1920 1080`].join('\n'));
        equal(sink.stats.referenceOnly, 5);
        equal(sink.stats.decoded, 6);
        equal(sink._decoder.decodeQueueSize, 0);
        equal(sink._decoder.bytes, 0);
        equal(calls.some(({words}) => words[1] === 5), false);
        deepEqual(calls.at(-1).words, [id,3,1,1080,0,6]);
        equal(sink._decoder.acked, 0);
        equal(sink._catchUpSource, 6);
        reply(id,3,1);
        equal(sink._decoder.acked, 1);
        equal(sink._catchUpSource, null);
    } finally {
        sink.close();
    }
});

// Exercise real bridge batches and the single-stripe sink with a manual clock.
// Observe ownership at the wire: op 3 commits, 5 releases, 13 omits display.
async function androidBatch(t, {peer, stripes = 1} = {}) {
    let token = 0;
    if (!peer) t.after(() => bridge.sinks.forEach(sink => sink.close()));
    const bridge = peer?.bridge ?? {...port(t), clock:0, sinks:[]};
    const {calls, reply} = bridge;
    await VideoSink.codecCapabilities({avcOnly:true});
    const sink = peer ? new VideoSink({target:peer.sink._target, width:1920, height:1080, stripes}) :
        raster(t, 1920, 1080, stripes, {window, performance:{now:() => bridge.clock}}, {beforeReveal:() => false}).sink;
    bridge.sinks.push(sink);
    sink._watchGpuLayout = () => {};
    sink._androidAvc = sink._gpuAvc = sink._fullShown = sink._painted = true;
    sink._firstStripes = new Set(Array.from({length:stripes}, (_, i) => i));
    const decoder = sink._decoder = sink._configureNative(AndroidAvc);
    const id = decoder.id;
    return {
        sink, decoder, bridge,
        push(ms, source, don, stripe = 0) {
            bridge.clock = ms;
            ++token;
            sink.push({codec:'h264', frame:source ?? ((65533 + token) & 0xffff), stripe,
                don:don ?? token, key:token === 1, data:key});
            if (token === 1) {
                reply(id,1,1,1,0,0,1,1,0);
                sink._gpuPlacementId = 1;
                reply(id,4,1,1);
            }
        },
        batch(ms, ...rows) {
            bridge.clock = ms;
            reply(rows.map(row => id + ' ' + (typeof row === 'number' ? '2 ' + row + ' 1920 1080' : row)).join('\n'));
        },
        outputs:() => calls.filter(({words}) => words[0] === id && [3,5,13].includes(words[1]))
            .map(({words}) => words.slice(1)),
    };
}

async function visibleBatch(t, peer) {
    const q = await androidBatch(t, {peer});
    q.push(0);
    q.batch(3, 1, '3 1');
    equal(q.decoder.acked, 1);
    return q;
}

test('a resumed burst cooperates with an older catch-up and never acknowledges its own frames', async t => {
    const {sink, decoder, bridge, push, batch, outputs} = await visibleBatch(t);
    push(16); // Token 2 is still due when the source wraps to zero.
    for (let i = 0; i < 8; ++i) push(126 + i * 3, i, 70000 + i);
    equal(bridge.calls.filter(({words}) => words[1] === 2).length, 10);
    // Existing catch-up retires the old token. Recovery at 4, 6 and 8
    // retains the first and latest new source. Neither can retire the other.
    const requests = [[3,1,1080,0,1],[13,2],[13,4,5],[13,6,7],[13,8,9]];
    deepEqual(outputs(), requests);
    equal(sink.stats.catchUps, 1);
    equal(sink.stats.burstRecoveries, 3);
    equal(sink._catchUpSource, 65536);
    equal(sink.stats.referenceOnly ?? 0, 0);
    // Some ready notices have crossed the omit request. They complete
    // once, without a second op 5 release or a synthetic presentation.
    batch(149, 2, 3, 4, '13 5', '13 6', 7, '13 8', 9);
    batch(150, 10);
    deepEqual(outputs(), [...requests, [3,2,1080,0,3], [3,3,1080,0,10]]);
    deepEqual(sink._gpuAcks.map(a => a.source), [65536,65543]);
    equal(sink.stats.referenceOnly, 7);
    equal(sink.stats.burstReferenceOnly, 6);
    equal(sink.stats.decoded, 10);
    equal(decoder.pending.size, 0);
    equal(decoder.bytes, 0);
    equal(sink._sourceOf.size, 0);
    equal(sink.stats.commits, 1);
    equal(decoder.acked, 1);
    batch(151, '3 2');
    equal(sink._catchUpSource, null);
    equal(sink.stats.commits, 2);
    batch(152, '3 3');
    equal(sink.stats.commits, 3);
    equal(sink._gpuAcks.length, 0);
});

// Drive the real interval sampler without a transport or report timer.
function pipelineSampler(sink) {
    let now = 0;
    const session = Object.assign(Object.create(HpSession.prototype), {
        _sink:sink, _now:() => now, _sampleAt:0, _lastSample:{}, stats:{},
        _feedback:{reports:false}, _audioSeq:{report:() => null}, _videoSeq:[],
        _secrets:{}, _answer:{audio:{}, video:{}},
    });
    return () => {
        now += 1000;
        session._sendReports();
        const report = session.stats.pipeline;
        return ['referenceOnly','burstReferenceOnly'].filter(k => Object.hasOwn(report, k)).map(k => report[k]);
    };
}

test('only actual burst completions count in each reporting interval', async t => {
    const {sink, push, batch} = await visibleBatch(t);
    const sample = pipelineSampler(sink);
    push(16); // The older catch-up request and a new burst pair overlap.
    for (let i = 0; i < 4; i++) push(110 + i);
    equal(sink.stats.burstRecoveries, 1);
    deepEqual(sample(), [0,0]);
    batch(114, '13 2', 3, 4); // Older omission, head, crossed op 2 for the first middle.
    deepEqual(sample(), [2,1]);
    sink.noteInput(); // The next burst is disarmed, the outstanding token still belongs to this one.
    batch(115, '13 5', 6);
    deepEqual(sample(), [1,1]);
    deepEqual(sample(), [0,0]);
    equal(sink.stats.referenceOnly, 3);
    equal(sink.stats.burstReferenceOnly, 2);
});

for (const exit of ['holdPicture','close']) {
    test('an unconfirmed burst token cannot count after ' + exit, async t => {
        const {sink, push, batch} = await visibleBatch(t);
        const sample = pipelineSampler(sink);
        for (let i = 0; i < 4; i++) push(100 + i);
        batch(105, '13 3');
        deepEqual(sample(), [1,1]);
        sink[exit]();
        batch(106, '13 4');
        deepEqual(sample(), [0,0]);
        equal(sink.stats.referenceOnly, 1);
        equal(sink.stats.burstReferenceOnly, 1);
    });
}

test('desktop pipeline reports omit Android reference counters', t => {
    port(t);
    delete window.Hu;
    const sample = pipelineSampler({stats:{referenceOnly:5, burstReferenceOnly:3}});
    deepEqual(sample(), []);
});

for (const [gap, offsets, recover] of [
    [100,[0,1,2],false],
    [79.999,[0,1,2,3],false], [80,[0,12,24,30],true],
    [199.999,[0,1,2,3],true], [200,[0,1,2,3],false],
    [100,[0,12.001,20,30],false], [100,[0,10,20,30.001],false],
]) {
    test('resumed burst timing ' + gap + ' ms then ' + offsets, async t => {
        const {sink, push, outputs} = await visibleBatch(t);
        // Consecutive 16-bit sources 65535, 0, 1, 2. DONs are independent.
        offsets.forEach((ms, i) => push(gap + ms, (65535 + i) & 65535, 42000 + i));
        deepEqual(outputs().slice(1), recover ? [[13,3,4]] : []);
        equal(sink.stats.burstRecoveries ?? 0, Number(recover));
    });
}

test('a ready middle picture protects its pair without blocking the next complete pair', async t => {
    const {sink, push, batch, outputs} = await visibleBatch(t);
    push(110);
    push(111);
    batch(112, 2, 3, '3 2', '3 3');
    push(113);
    push(114);
    deepEqual(outputs().slice(1), [[3,2,1080,0,2],[3,3,1080,0,3]]);
    push(115);
    push(116);
    deepEqual(outputs().at(-1), [13,5,6]);
    batch(117, 4, '13 5', '13 6', 7, '3 4', '3 5');
    equal(sink.stats.referenceOnly, 2);
    equal(sink.stats.commits, 5);
    equal(sink.stats.burstRecoveries, 1);
});

test('one interruption permits at most three pairs even if ten inputs fit the window', async t => {
    const {push, outputs} = await visibleBatch(t);
    for (let i = 0; i < 10; ++i) push(100 + i);
    deepEqual(outputs().slice(1), [[13,3,4],[13,5,6],[13,7,8]]);
});

for (const [reason, interrupt] of [
    ['input', q => q.sink.noteInput()],
    ['hidden document', () => { document.hidden = true; }],
    ['invisible placement', q => q.batch(115, '4 1 0')],
    ['replaced placement', q => { q.sink._gpuPlacementId++; q.batch(115, '4 2 1'); }],
    ['dirty layout', q => { q.sink._gpuLayoutDirty = true; }],
    ['layout transition', q => { q.sink._gpuTransitions = new Set(['moving']); }],
    ['first reveal', q => { q.sink._nativeRevealing = {}; }],
    ['TextureView', q => q.batch(115, '1 1 1 0 0 0 1 0')],
    ['old native ownership', q => q.batch(115, '1 1 1 0 0 1 0 0')],
]) {
    test('resumed burst preserves every output during ' + reason, async t => {
        const q = await visibleBatch(t);
        q.push(110);
        q.push(113);
        interrupt(q);
        q.push(116);
        q.push(119);
        deepEqual(q.outputs().slice(1), []);
        equal(q.decoder.pending.size, 4);
    });
}

for (const [reason, frames, dons] of [
    ['missing source',[10,11,13,14]], ['repeated source',[10,11,11,12]],
    ['older source',[10,11,9,12]], ['duplicate DON',[10,11,12,13],[50,51,51,53]],
]) {
    test('resumed burst stops at ' + reason, async t => {
        const q = await visibleBatch(t);
        frames.forEach((source, i) => q.push(100 + i, source, dons?.[i]));
        deepEqual(q.outputs().slice(1), []);
    });
}

test('two sessions sharing a target and local tokens do not share recovery or input state', async t => {
    const first = await visibleBatch(t);
    const second = await visibleBatch(t, first);
    for (const time of [105,108,111,114]) {
        first.push(time);
        second.push(time);
        if (time === 108) first.sink.noteInput();
    }
    deepEqual(first.outputs().slice(1), []);
    deepEqual(second.outputs().slice(1), [[13,3,4]]);
    first.sink.close();
    first.batch(115, '13 3', 4);
    equal(second.decoder.pending.size, 4);
    second.batch(116, 2, '13 3', '13 4', 5, '3 2', '3 3');
    equal(second.sink.stats.commits, 3);
    equal(second.sink.stats.referenceOnly, 2);
});

test('a key edge during the interruption invalidates the preceding input baseline', async t => {
    const q = await visibleBatch(t);
    q.sink.noteInput();
    for (let i = 0; i < 4; ++i) q.push(110 + i);
    deepEqual(q.outputs().slice(1), []);
    equal(q.decoder.pending.size, 4);
});

test('a repeated source after input cannot restore the old gap through the cadence clock', async t => {
    const q = await visibleBatch(t);
    q.sink.noteInput();
    q.push(100, 65534, 2);
    equal(q.decoder.previousAt, 0);
    for (let i = 0; i < 4; i++) q.push(101 + i, (65535 + i) & 65535, i + 3);
    equal(q.decoder.arrivals[0], 101);
    equal(q.decoder.intervals, 4);
    deepEqual(q.outputs().slice(1), []);
    equal(q.decoder.pending.size, 5);
});

for (const outstanding of [1,3]) {
    test('recovery needs a first real ACK and a free commit slot, pending ' + outstanding, async t => {
        const q = outstanding === 1 ? await androidBatch(t) : await visibleBatch(t);
        const acked = q.decoder.acked;
        for (let i = 0; i < outstanding; ++i) {
            q.push(16 * (i + 1));
            q.batch(16 * (i + 1) + 2, acked + i + 1);
        }
        equal(q.decoder.sent - q.decoder.acked, outstanding);
        for (let i = 0; i < 4; ++i) q.push(160 + i);
        equal(q.decoder.pending.size, 4);
        equal(q.outputs().length, acked + outstanding);
    });
}

test('a multi-stripe stream never retracts updates to a single region', async t => {
    const q = await androidBatch(t, {stripes:4});
    for (let i = 0; i < 4; ++i) q.push(i, 10, i + 1, i);
    q.batch(5, ...[1,2,3,4].map(token => '2 ' + token + ' 1920 270'), '3 1');
    equal(q.decoder.acked, 1);
    for (let i = 0; i < 4; ++i) q.push(110 + i, 11 + i);
    deepEqual(q.outputs().slice(1), []);
    equal(q.decoder.pending.size, 4);
});

test('a failed burst omit cannot claim a retirement or a presentation', async t => {
    const q = await visibleBatch(t);
    const errors = [];
    q.sink._onError = (_, kind) => errors.push(kind);
    const post = window.HuMedia.postMessage;
    window.HuMedia.postMessage = bytes => {
        if (new DataView(bytes).getInt32(4, true) === 13) throw Error('bridge lost');
        post(bytes);
    };
    for (let i = 0; i < 4; ++i) q.push(110 + i);
    deepEqual(errors, ['presentation']);
    equal(q.decoder.state, 'held');
    equal(q.decoder.pending.size, 0);
    equal(q.sink.stats.burstRecoveries ?? 0, 0);
    equal(q.sink.stats.referenceOnly ?? 0, 0);
    equal(q.sink.stats.burstReferenceOnly ?? 0, 0);
    equal(q.sink.stats.commits, 1);
    deepEqual(q.outputs().slice(1), []);
});

test('ordinary frames and sparse updates keep all normal commits', async t => {
    const q = await visibleBatch(t);
    const arrivals = [16,32,48,150,152,154,171,188,300,320,336,352,368,384];
    for (const [index, ms] of arrivals.entries()) {
        q.push(ms);
        q.batch(ms + 1, index + 2, '3 ' + (index + 2));
    }
    equal(q.sink.stats.commits, arrivals.length + 1);
    equal(q.sink.stats.dropped, 0);
    equal(q.decoder.pending.size, 0);
    ok(q.outputs().every(([op]) => op === 3));
});

for (const [count, notices, retired] of [
    [4, [1,2,3,4], [[5,1],[5,2],[5,3]]],
    [5, ['13 1',2,3,4,5], [[13,1],[5,2],[5,3],[5,4]]],
]) {
    test('a delayed batch of ' + count + ' pictures leaves the newest one a free commit slot', async t => {
        const {sink, decoder, push, batch, outputs} = await androidBatch(t);
        const last = (count - 2) * 16 + 101;
        for (let i = 0; i < count - 1; i++) push(i * 16);
        push(last);
        // A fifth input has already made token 1 reference-only. Its native
        // omission must not be released twice or mistaken for a presentation.
        const omitted = count === 5 ? 1 : 0;
        batch(last + 5, ...notices);
        deepEqual(outputs(), [...retired, [3,1,1080,0,count]]);
        equal(sink.stats.decoded, count);
        equal(sink.stats.referenceOnly ?? 0, omitted);
        equal(sink.stats.supersededOutputs, 3);
        equal(sink.stats.commits, 0);
        equal(decoder.acked, 0);
        equal(decoder.processingQueueSize, 0);
        if (omitted) equal(sink._catchUpSource, 65535);
        batch(last + 23, '3 1');
        equal(sink.stats.commits, 1);
        equal(sink._catchUpSource, null);
        equal(sink._captures.size, 0);
        equal(sink._gpuAcks.length, 0);
    });
}

test('the newest complete source wins even when tokens and DON go backwards', async t => {
    const {push, batch, outputs} = await androidBatch(t);
    push(0,10);
    push(1,12);
    push(2,11);
    // Token 3 has just reached 100 ms. The final token is even older, but
    // owns the latest capture and must still be submitted without waiting.
    batch(102,1,3,2);
    deepEqual(outputs(), [[5,1],[5,3],[3,1,1080,0,2]]);
});

test('a newer token with an older capture cannot discard the last usable picture', async t => {
    const {sink, push, batch, outputs} = await androidBatch(t);
    push(0,12);
    push(1,11);
    batch(120,1,2);
    deepEqual(outputs(), [[3,1,1080,0,1],[5,2]]);
    equal(sink.stats.supersededOutputs ?? 0, 0);
});

for (const state of ['first reveal', 'hidden', 'stale placement', 'dirty layout', 'transition', 'fresh']) {
    test('delayed output keeps normal ownership during ' + state, async t => {
        const {sink, push, batch, outputs} = await androidBatch(t);
        push(0);
        push(75);
        if (state === 'first reveal') sink._fullShown = false;
        if (state === 'hidden') batch(80,'4 1 0');
        if (state === 'stale placement') sink._gpuPlacementId++;
        if (state === 'dirty layout') sink._gpuLayoutDirty = true;
        if (state === 'transition') sink._gpuTransitions = new Set(['moving']);
        batch(state === 'fresh' ? 99.999 : 120,1,2);
        deepEqual(outputs(), [[3,1,1080,0,1],[3,2,1080,0,2]]);
    });
}

for (const barrier of ['3 1', '4 1 1', '6 10 17000 599', 'invalid']) {
    test('adjacent output lookup stops at native reply ' + barrier, async t => {
        const {push, batch, outputs} = await androidBatch(t);
        push(0);
        batch(2,1);
        push(16);
        push(118);
        batch(122,2,barrier,3);
        deepEqual(outputs(), [[3,1,1080,0,1],[3,2,1080,0,2],[3,3,1080,0,3]]);
    });
}

for (const next of ['2 2 1936 1080', '2 2 1920 1080 100 300 0']) {
    test('retirement stops on changed dimensions or timing fields in ' + next, async t => {
        const {push, batch, outputs} = await androidBatch(t);
        push(0);
        push(115);
        batch(120,1,next);
        deepEqual(outputs(), [[3,1,1080,0,1],[3,2,1080,0,2]]);
    });
}

test('a mixed stream consumes nothing and separate callbacks never wait for another picture', async t => {
    const {decoder, push, batch, outputs} = await androidBatch(t);
    push(0);
    push(115);
    window.HuMedia.onmessage({data:decoder.id + ' 2 1 1920 1080\n' + (decoder.id+1) + ' 2 2 1920 1080'});
    equal(decoder.processingQueueSize, 2);
    deepEqual(outputs(), []);
    batch(120,1);
    deepEqual(outputs(), [[3,1,1080,0,1]]);
    batch(121,2);
    deepEqual(outputs(), [[3,1,1080,0,1],[3,2,1080,0,2]]);
});

test('a reference-only successor cannot replace the final usable output', async t => {
    const {decoder, sink, push, batch, outputs} = await androidBatch(t);
    push(0);
    push(115);
    decoder.omitDisplay([2]);
    batch(120,1,2);
    deepEqual(outputs(), [[13,2],[3,1,1080,0,1]]);
    equal(sink.stats.referenceOnly, 1);
    equal(sink.stats.burstReferenceOnly ?? 0, 0);
});

test('a pending duplicate on the next source cannot strand a complete picture', async t => {
    const {push, batch, outputs} = await androidBatch(t);
    push(0,22);
    push(105,23);
    push(108,23);
    batch(115,1,2);
    deepEqual(outputs(), [[3,1,1080,0,1]]);
    batch(130,3);
    deepEqual(outputs().at(-1), [3,2,1080,0,3]);
});

test('three pending commits keep both delayed pictures until the matching ACKs', async t => {
    const {decoder, push, batch, outputs} = await androidBatch(t);
    for (let i = 0; i < 3; i++) {
        push(i*16);
        batch(i*16 + 5,i+1);
    }
    push(48);
    push(149);
    batch(154,4,5);
    equal(decoder.presentationBlocked, true);
    equal(outputs().length, 3);
    batch(155,'3 1');
    deepEqual(outputs().at(-1), [3,4,1080,0,4]);
    batch(156,'3 2');
    deepEqual(outputs().at(-1), [3,5,1080,0,5]);
});

test('a failed release stops presentation without a fabricated commit or retirement', async t => {
    const {sink, decoder, push, batch, outputs} = await androidBatch(t);
    const errors = [];
    sink._onError = (_, kind) => errors.push(kind);
    push(0);
    push(115);
    const post = window.HuMedia.postMessage;
    window.HuMedia.postMessage = bytes => {
        if (new DataView(bytes).getInt32(4,true) === 5) throw Error('bridge lost');
        post(bytes);
    };
    batch(120,1,2);
    deepEqual(errors, ['presentation']);
    equal(decoder.state, 'held');
    equal(decoder.pending.size, 0);
    equal(sink.stats.supersededOutputs ?? 0, 0);
    equal(sink.stats.commits, 0);
    deepEqual(outputs(), []);
});

test('reply groups retain stream isolation, validation, order and close semantics', t => {
    const {reply} = port(t);
    const seen = [];
    const gpu = {width:1920, height:1080, stripes:1, presented:n => seen.push(n)};
    const decoder = new AndroidAvc(frame => {
        decoder.presentGpu([{stripe:0, frame}], 1080);
        if (frame.timestamp === 3) decoder.close();
    }, gpu, {}, {}, reason => seen.push(reason));
    t.after(() => decoder.close());
    for (let don = 1; don <= 4; don++) decoder.submit({don, data:key});
    const id = decoder.id;
    const ready = token => `${id} 2 ${token} 1920 1080`;
    reply(Array(9).fill(ready(1)).join('\n'));
    reply(`${ready(1)}\n${id + 1} 3 1`);
    equal(decoder.decodeQueueSize, 4);
    reply([ready(1), ready(2), `${id} 3 2`, `${id} 3 1`, `${id} 3 2`, ready(3), ready(4), `${id} 3 3`].join('\n'));
    deepEqual(seen, ['MediaCodec invalid commit',1,2]);
    equal(decoder.sent, 3);
    equal(decoder.acked, 2);
    equal(decoder.state, 'closed');
});

test('steady-state cadence uses native callback gaps and excludes the warmup and queued tail', t => {
    const {calls,reply} = port(t);
    const measure = {waiting:[], intervalsUs:[], commitMs:[], pipeline:[], audioMs:[30,40,80]};
    const decoder = new AndroidAvc(frame => decoder.presentGpu([{stripe:0,frame}], 1080),
        {width:1920,height:1080,stripes:1,presented(){}}, {}, {measure}, error => { throw Error(error); });
    try {
        decoder.submit({don:1,key:true,data:key});
        equal(calls[0].words.at(-1), 6);
        reply(decoder.id,2,1,1920,1080,950,8600,120);
        reply(decoder.id,3,1,150,900);
        equal(measure.commitMs.length, 1);
        equal(measure.pipeline[0].nativeCodec, 8.6);
        equal(measure.pipeline[0].nativePresent, .9);
        equal(measure.pipeline[0].outputSpread, 0);
        reply(decoder.id,6,10,16667,600,100000,16667,16667,50000);
        deepEqual(measure.intervalsUs, [100000,16667,16667,50000]);
        measure.commitMs.push(8,22);
        const result = steadyState({
            intervals:1, commitSamples:1, source:100, commits:83, dropped:2, referenceOnly:4, audioFrames:300,
            concealed:1, playback:{underruns:1,droppedSamples:480,startupTrimMs:110,clockAdjustedMs:35},
        }, {
            source:105, commits:85, dropped:2, referenceOnly:7, audioFrames:850,
            concealed:1, playback:{underruns:2,droppedSamples:480,startupTrimMs:110,clockAdjustedMs:115},
        }, measure);
        equal(result.skippedCaptures, 3);
        equal(result.cadence.hz, 36);
        equal(result.cadence.over25ms, 1);
        equal(result.cadence.jitterP95Ms, 33.3);
        equal(result.submitToCommitP95Ms, 22);
        equal(result.audio.decodedFrames, 550);
        equal(result.audio.underruns, 1);
        equal(result.audio.startupTrimMs, 0);
        equal(result.audio.clockAdjustedMs, 80);
        equal(result.audio.queuedP50Ms, 40);
        equal(outputCadence([]), undefined);
    } finally {
        decoder.close();
    }
});

test('rolling latency ignores source wrap, excludes warmup and keeps concurrent commits ordered', t => {
    const {reply} = port(t);
    const original = Object.getOwnPropertyDescriptor(globalThis, 'performance');
    let now = 0;
    Object.defineProperty(globalThis, 'performance', {configurable:true, value:{now:() => now}});
    const stats = {};
    const decoder = new AndroidAvc(frame => decoder.presentGpu([{stripe:0,frame}], 1080),
        {width:1920,height:1080,stripes:1,presented(){}}, {}, stats, error => { throw Error(error); });
    try {
        for (let i = 0; i < 150; ++i) {
            now += i < 15 ? 100 : 16;
            decoder.submit({don:i, frame:(65520 + i) & 0xffff, key:!i, data:key});
            reply(decoder.id,2,i + 1,1920,1080);
            if (i % 3 === 2) {
                ok(decoder.presentationBlocked);
                for (let j = i - 1; j <= i + 1; j++) reply(decoder.id,3,j);
                equal(decoder.presentationBlocked, false);
            }
        }
        equal(stats.inputP95Ms, 16);
        equal(stats.submitToCommitP95Ms, 32);
    } finally {
        decoder.close();
        Object.defineProperty(globalThis, 'performance', original);
    }
});

test('AudioTrack packet is 10 ms stereo PCM, clamped and muted locally', async t => {
    const {calls, reply} = port(t);
    const ready = AndroidAudio.create();
    const id = calls[0].words[0];
    reply(id,8);
    const audio = await ready;
    t.after(() => audio.close());
    audio.push(new Float32Array(480).fill(2), new Float32Array(480).fill(-1));
    const pcm = calls.at(-1);
    deepEqual(pcm.words, [id,9]);
    equal(pcm.data.byteLength, 1920);
    deepEqual([...pcm.data.slice(0,4)], [255,127,0,128]);
    reply(id,9,50,60,1,0,1);
    equal(audio.running, true);
    equal(audio.playbackStats.underruns, 1);
    equal(audio.playbackStats.startupTrimMs, 0);
    reply(id,9,110,60,1,0,1,50,1,5280,3600);
    deepEqual(audio.playbackStats, {queuedMs:110, targetMs:60, underruns:1, droppedSamples:0,
        workerMs:50, correcting:true, startupTrimMs:110, clockAdjustedMs:75, output:'AudioTrack'});
    audio.setMuted(true);
    audio.push(new Float32Array(480), new Float32Array(480));
    equal(audio.running, false);
    deepEqual(calls.at(-1).words, [id,10,1]);
    audio.resetStream();
    deepEqual(calls.at(-1).words, [id,11]);
    audio.close();
    equal(calls.filter(({words}) => words[1] === 12).length, 1);
});

test('loss of the output track after startup preserves mute and routes future PCM to a worklet', async t => {
    const {calls,reply} = port(t);
    const events = [];
    const created = Promise.withResolvers();
    t.mock.method(AudioSink, 'isSupported', () => true);
    t.mock.method(AudioSink, 'create', async () => ({
        running:true,
        setMuted:value => { events.push(value); created.resolve(); },
        resetStream:() => events.push('reset'),
        push:left => events.push(left.length),
        close:() => events.push('closed'),
    }));
    const ready = AndroidAudio.create();
    const id = calls[0].words[0];
    reply(id,8);
    const audio = await ready;
    try {
        audio.setMuted(true);
        reply(id,5,20);
        await created.promise;
        equal(audio.running, false);
        audio.setMuted(false);
        equal(audio.running, true);
        audio.resetStream();
        audio.push(new Float32Array(480), new Float32Array(480));
    } finally {
        audio.close();
    }
    deepEqual(events, [true,false,'reset',480,'closed']);
    equal(calls.filter(({words}) => words[1] === 12).length, 1);
});

for (const [cause, failedOp] of [['PCM', 9], ['mute', 10], ['flush', 11], ['rejected PCM', 9]]) {
    test(cause + ' send failure opens one replacement and never replays old sound', async t => {
        const {calls, reply} = port(t);
        const ready = AndroidAudio.create();
        const id = calls[0].words[0];
        reply(id, 8);
        const audio = await ready;
        t.after(() => audio.close());
        const opened = Promise.withResolvers(), pending = Promise.withResolvers();
        const ops = [], events = [];
        t.mock.method(AudioSink, 'isSupported', () => true);
        const create = t.mock.method(AudioSink, 'create', () => { opened.resolve(); return pending.promise; });
        window.HuMedia.postMessage = data => {
            const op = new DataView(data).getInt32(4, true);
            ops.push(op);
            if (op === 9 && cause === 'rejected PCM') return Promise.reject(new Error('lost port'));
            throw new Error('lost port'); // Even closing the detached track can fail.
        };
        const pcm = new Float32Array(480);
        if (failedOp === 9) audio.push(pcm, pcm);
        if (cause === 'rejected PCM') audio.push(pcm, pcm); // Both fail after this turn.
        if (failedOp === 10) audio.setMuted(true);
        if (failedOp === 11) audio.resetStream();
        await opened.promise;
        reply(id, 5, 20); // A late native error must not start a second recovery.
        equal(audio.outputFailures, 1);
        audio.push(pcm, pcm);
        audio.resetStream();
        audio.setMuted(true);
        pending.resolve({
            setMuted:m => events.push(m),
            push:left => events.push(left[0]),
            close:() => events.push('close'),
        });
        await new Promise(resolve => setImmediate(resolve));
        audio.setMuted(false);
        audio.push(new Float32Array(480).fill(1), pcm);
        audio.close();
        equal(create.mock.callCount(), 1);
        deepEqual(ops, cause === 'rejected PCM' ? [9, 9, 12] : [failedOp, 12]);
        deepEqual(events, [true, false, 1, 'close']);
    });
}

test('closing during audio recovery disposes the late worklet without starting playback', async t => {
    const {calls, reply} = port(t);
    const opened = Promise.withResolvers(), pending = Promise.withResolvers();
    t.mock.method(AudioSink, 'isSupported', () => true);
    t.mock.method(AudioSink, 'create', () => { opened.resolve(); return pending.promise; });
    const ready = AndroidAudio.create();
    const id = calls[0].words[0];
    reply(id, 8);
    const audio = await ready;
    reply(id, 5, 20);
    await opened.promise;
    audio.close();
    const events = [];
    pending.resolve({setMuted:() => events.push('start'), close:() => events.push('close')});
    await new Promise(resolve => setImmediate(resolve));
    audio.close();
    deepEqual(events, ['close']);
    equal(audio.worklet, undefined);
    equal(calls.filter(({words}) => words[1] === 12).length, 1);
});

test('Android requests WebCodecs dimensions when native playback has failed', async t => {
    const {calls} = port(t);
    let config;
    const win = window;
    const {sink} = raster(t, 1920, 1080, 4, {window:win,
        VideoDecoder:class {
            static isConfigSupported() { return {supported:true}; }
            configure(data) { config = data; }
            decode(){}
            close(){}
        }});
    await VideoSink.codecCapabilities({avcOnly:true});
    sink._decoder = null;
    sink._androidAvc = false;
    sink.push({codec:'h264', stripe:0, don:0, frame:1, key:true, data:key});
    equal(config.codedWidth, 1920);
    equal(config.codedHeight, 272);
    equal(config.optimizeForLatency, true);
    equal(calls.length, 0);
    sink.close();
});

test('native reveal needs permission, correct placement and the current visible ACK', async t => {
    const {calls, reply} = port(t);
    const win = Object.assign(window, {innerWidth:960, innerHeight:540, devicePixelRatio:2});
    const visible = new Set();
    const events = [];
    const errors = [];
    let approved = false;
    let box = {left:0, top:0, width:960, height:540};
    const browser = {
        window:win,
        MutationObserver: class { observe() {} disconnect() {} },
        document:{
            createElement:() => ({style:{}, remove(){}}), addEventListener(){},
            documentElement:{classList:{toggle(){}}}, getElementById:() => ({}),
        },
    };
    const target = {
        classList:{add:name => visible.add(name), remove:name => visible.delete(name)},
        getBoundingClientRect:() => box, insertAdjacentElement(){},
    };
    const {codecs} = await VideoSink.codecCapabilities({avcOnly:true});
    deepEqual(codecs, ['h264']);
    const {sink} = raster(t, 1920, 1080, 1, browser, {
        target, beforeReveal:() => approved, waitForFullPicture:true,
        onFirstFrame:() => events.push('visible'), onFirstPicture:() => events.push('whole'),
        onError:(...e) => errors.push(e),
    });
    sink._decoder = null;
    try {
        sink.push({codec:'h264', stripe:0, don:12, frame:1, key:true, data:key});
        const id = calls[0].words[0];
        reply(id,1,1,1,0,0,1);
        equal(sink.stats.renderer, 'SurfaceView');
        reply(id,2,1,1920,1080);
        reply(id,3,1);
        equal(sink.waitingForReveal, true);
        equal(visible.size, 0);
        equal(calls.filter(({words}) => words[1] === 4).length, 0);
        approved = true;
        sink.revealPendingPicture();
        ok(visible.has('huNativeTarget'));
        deepEqual(calls.at(-1).words, [id,4,1,0,0,1920,1080,0,0,1920,1080]);
        box = {left:-100, top:-50, width:1920, height:1080};
        sink._align();
        deepEqual(calls.at(-1).words, [id,4,2,-200,-100,3840,2160,0,0,1920,1080]);
        reply(id,4,1,1);
        deepEqual(events, []);
        reply(id,4,2,1);
        deepEqual(events, ['visible','whole']);
        document.hidden = true;
        sink._align();
        deepEqual(calls.at(-1).words, [id,4,3]);
        document.hidden = false;
        sink._align();
        equal(calls.at(-1).words[2], 4);
        reply(id,5,10);
        equal(errors[0][1], 'presentation');
        equal(AndroidAvc.available(target), false);
        ok(AndroidAvc.available({}));
    } finally {
        sink.close();
    }
    equal(visible.size, 0);
});

for (const [failedOp, shown] of [[1,false], [2,false], [2,true]]) {
    test(`bridge loss on op ${failedOp} ${shown ? 'after reveal' : 'at startup'} preserves the original error through teardown`, async t => {
        const {reply} = port(t);
        await VideoSink.codecCapabilities({avcOnly:true});
        const errors = [], ops = [];
        const {sink} = raster(t, 1920, 1080, 1, {window}, {onError:(...args) => errors.push(args)});
        sink._watchGpuLayout = () => {};
        sink._gpuAvc = true;
        sink._fullShown = shown;
        const decoder = sink._decoder = sink._configureNative(AndroidAvc);
        window.HuMedia.postMessage = buffer => {
            const op = new DataView(buffer).getInt32(4, true);
            ops.push(op);
            if (op === failedOp || op === 6 || op === 7) throw Error('lost bridge on op ' + op);
        };
        try {
            sink.push({codec:'h264', stripe:0, don:1, frame:1, key:true, data:key});
            deepEqual(errors, [['native AVC presentation: decode: lost bridge on op ' + failedOp, 'presentation']]);
            equal(AndroidAvc.available(sink._target), false);
            equal(decoder.pending.size, 0);
            equal(decoder.state, shown ? 'held' : 'closed');
        } finally { sink.close(); }
        equal(decoder.state, 'closed');
        sink.close();
        reply(decoder.id, 5, 2);
        equal(errors.length, 1);
        deepEqual(ops, shown ? [1,2,6,7] : failedOp === 1 ? [1,7] : [1,2,7]);
    });
}

test('a previously healthy Android stream retries hardware after transient surface or codec loss', async t => {
    const {reply} = port(t);
    await VideoSink.codecCapabilities({avcOnly:true});
    const errors = [];
    const {sink} = raster(t, 1920, 1080, 1, {window}, {onError:(...args) => errors.push(args)});
    sink._watchGpuLayout = () => {};
    sink._gpuAvc = sink._fullShown = true;
    sink._decoder = sink._configureNative(AndroidAvc);
    try {
        reply(sink._decoder.id,5,2);
        equal(errors.length, 1);
        equal(errors[0][1], 'gpu-pressure');
        equal(AndroidAvc.available(sink._target), true);
    } finally {
        sink.close();
    }
});

async function replacement(t) {
    const {calls, reply} = port(t);
    await VideoSink.codecCapabilities({avcOnly:true});
    const {sink:old} = raster(t, 1920, 1080, 1, {window});
    const target = old._target;
    target.classList = {add(){}, remove(){}};
    Object.assign(document, {getElementById:() => ({}), documentElement:{classList:{toggle(){}}}});
    const errors = [], sinks = [old];
    function start(sink) {
        sink._watchGpuLayout = () => {};
        sink._decoder = null;
        sink.push({codec:'h264', stripe:0, don:1, frame:1, key:true, data:key});
        const id = sink._decoder.id;
        const flags = calls.find(({words}) => words[0] === id && words[1] === 1).words[5];
        return {sink, id, flags};
    }
    const prior = start(old);
    reply(prior.id,1,1,1,0,0,1,1,0);
    old._decoder.placeGpu([0,0,1920,1080,0,0,1920,1080]);
    old._fullShown = true;
    old.holdPicture();
    return {target, old, reply, errors,
        open(width = 1920) {
            const sink = new VideoSink({target, width, height:1080, stripes:1,
                onError:(_reason, kind) => errors.push(kind)});
            sinks.push(sink);
            return start(sink);
        },
        close() { for (const sink of sinks.reverse()) sink.close(); },
    };
}

for (const cause of ['surface loss', 'timeout']) {
    test('an overlapping SurfaceView gets one TextureView retry before first reveal on ' + cause, async t => {
        const ctx = await replacement(t);
        try {
            const first = ctx.open();
            equal(first.flags & 8, 0);
            ctx.reply(first.id,1,0,1,0,0,1,1,1);
            if (cause === 'timeout') equal(first.sink.nativePresentationTimeout(), true);
            else ctx.reply(first.id,5,2);
            ctx.reply(first.id,5,2); // late notice from the same failed layer
            deepEqual(ctx.errors, ['gpu-pressure']);
            ok(AndroidAvc.available(ctx.target));
            const retry = ctx.open();
            equal(retry.flags, first.flags | 8);
            ctx.reply(retry.id,1,1,1,0,0,0,1,0);
            equal(retry.sink.stats.renderer, 'TextureView');
            if (cause === 'timeout') equal(retry.sink.nativePresentationTimeout(), true);
            else ctx.reply(retry.id,5,2);
            deepEqual(ctx.errors, ['gpu-pressure', 'presentation']);
            equal(AndroidAvc.available(ctx.target), false);
        } finally { ctx.close(); }
    });
}

test('ordinary startup, legacy replies and unrelated failures bypass the overlap retry', async t => {
    for (const [name, ack, code] of [
        ['ordinary direct', [1,1,0,0,1,1,0], 2],
        ['legacy direct', [1,1,0,0,1,1], 2],
        ['no startup reply', null, 2],
        ['queue overflow', [1,1,0,0,1,1,1], 5],
        ['codec error', [1,1,0,0,1,1,1], 15],
    ]) await t.test(name, async t => {
        const ctx = await replacement(t);
        try {
            const first = ctx.open();
            if (ack) ctx.reply(first.id,1,...ack);
            ctx.reply(first.id,5,code);
            deepEqual(ctx.errors, ['presentation']);
            equal(AndroidAvc.available(ctx.target), false);
        } finally { ctx.close(); }
    });
});

test('a closed predecessor, resize or previously shown stream cannot force texture output', async t => {
    for (const name of ['closed', 'resize', 'shown']) await t.test(name, async t => {
        const ctx = await replacement(t);
        try {
            const first = ctx.open();
            ctx.reply(first.id,1,1,1,0,0,1,1,1);
            if (name === 'shown') first.sink._fullShown = true;
            ctx.reply(first.id,5,2);
            deepEqual(ctx.errors, ['gpu-pressure']);
            if (name === 'closed') ctx.old.close();
            const next = ctx.open(name === 'resize' ? 1280 : 1920);
            equal(next.flags & 8, 0);
        } finally { ctx.close(); }
    });
});

test('four-band catch-up ignores bursts, smooths sustained pressure and keeps sparse updates intact', async t => {
    const {calls, reply} = port(t);
    await VideoSink.codecCapabilities({avcOnly:true});
    let clock = 0;
    const {sink} = raster(t, 1920, 1080, 4, {window, performance:{now:() => clock}}, {beforeReveal:() => false});
    sink._watchGpuLayout = () => {};
    sink._gpuAvc = sink._fullShown = true;
    sink._firstStripes = new Set([0,1,2,3]);
    sink._decoder = sink._configureNative(AndroidAvc);
    const id = sink._decoder.id;
    const omissions = () => calls.filter(({words}) => words[1] === 13).map(({words}) => words);
    let don = 0;
    const submit = (frame, stripe) => sink.push({codec:'h264', frame, stripe, don:++don, data:key, key:don === 1});
    try {
        for (let source = 1; source <= 5; source++) {
            for (let stripe = 0; stripe < 4; stripe++) submit(source, stripe);
        }
        reply(id,1,1,1,1,0,0,1);
        deepEqual(omissions(), []);
        clock = 79;
        submit(6,0);
        deepEqual(omissions(), []);
        clock = 81;
        submit(6,1);
        // Only the first full capture is obsolete. Capture 2 is known to
        // replace all four bands even though the newest capture is sparse.
        deepEqual(omissions(), [[id,13,1,2,3,4]]);
        equal(sink._catchUpSource, 2);
        submit(6,2);
        submit(6,3);
        equal(omissions().length, 1);
        equal(sink.stats.submitted, 24);
        const ready = token => `${id} 2 ${token} 1920 272`;
        reply([ready(1), ready(2), `${id} 13 3`, `${id} 13 4`, ready(5), ready(6), ready(7)].join('\n'));
        equal(sink.stats.referenceOnly, 4);
        equal(sink._decoder.sent, 0);
        reply(ready(8));
        deepEqual(calls.at(-1).words, [id,3,1,272,0,5,1,6,2,7,3,8]);
        equal(sink._catchUpSource, 2);
        reply(id,3,1);
        equal(sink._catchUpSource, null);
    } finally {
        sink.close();
    }
});

function burstSample(quality, second, changes = {}, lost = 0, stripes = 1) {
    const pipeline = {ms:1000, submitted:30, decoded:30, backlog:0, referenceOnly:6, burstReferenceOnly:6, ...changes};
    const network = {video:[{received:100 - lost, lost}]};
    return quality.next({video:{stripes}, stats:{network, pipeline}}, second * 1000);
}

test('confirmed burst omissions alone permit a healthy interval for both quality directions', () => {
    const quality = new AdaptiveQuality();
    for (let i = 1; i <= 4; ++i) equal(burstSample(quality, i), 0);
    quality.apply(1, 4000);
    for (let i = 5; i < 34; ++i) equal(burstSample(quality, i), 1);
    equal(burstSample(quality, 34), 0);
});

test('one ordinary omission still restarts the 30-interval recovery streak', () => {
    const quality = new AdaptiveQuality();
    quality.apply(1, 0);
    for (let i = 1; i < 50; ++i) equal(burstSample(quality, i, i === 20 ? {burstReferenceOnly:5} : {}), 1);
    equal(burstSample(quality, 50), 0);
});

for (const [cause, changes, lost, stripes] of [
    ['requests with no confirmed count', {burstReferenceOnly:undefined, burstRecoveries:3}],
    ['five ordinary and one confirmed omission', {burstReferenceOnly:1}],
    ['more burst completions than total omissions', {burstReferenceOnly:7}],
    ['more burst completions than decoded frames', {decoded:5}],
    ['a fractional count', {burstReferenceOnly:2.5}],
    ['a slow decoder', {backlog:2, decoded:25}],
    ['a full backlog', {backlog:5}],
    ['packet loss', {}, 3],
    ['a striped stream', {referenceOnly:8, burstReferenceOnly:8}, 0, 4],
]) {
    test('burst accounting retains downshift pressure from ' + cause, () => {
        const quality = new AdaptiveQuality();
        for (let i = 1; i <= 3; ++i) equal(burstSample(quality, i, changes, lost, stripes), i === 3 ? 1 : 0);
    });
}

test('automatic quality ignores idle and duplicate reports and restores only after sustained recovery', () => {
    const quality = new AdaptiveQuality();
    const hp = {video:{stripes:4}, stats:{network:{video:[{received:950, lost:50}]}}};
    const sample = (second, submitted = 240, backlog = 0) => {
        hp.stats.pipeline = {ms:1000, submitted, decoded:submitted, backlog};
        return quality.next(hp, 1000 * second);
    };
    equal(sample(1), 0);
    equal(quality.next(hp, 2000), 0);
    equal(sample(2, 0), 0);
    equal(sample(3), 0);
    equal(sample(4), 0);
    equal(sample(5), 1);
    quality.apply(1, 5000);
    hp.stats.network.video[0].lost = 0;
    for (let i = 6; i <= 34; ++i) equal(sample(i), 1);
    equal(sample(35), 0);
    quality.apply(0, 35000);
    for (let i = 36; i <= 42; ++i) equal(sample(i, 240, 24), 0);
    equal(sample(43, 240, 24), 1);
    deepEqual(adjustedDisplay({width:1440,height:900,scale:2}, 1), {width:1440,height:900,scale:1});
    deepEqual(adjustedDisplay({width:1440,height:900,scale:1}, 1), {width:1152,height:720,scale:1});
});

test('automatic resolution respects manual modes, picture in picture, hidden tabs and reoffers', t => {
    const originals = new Map();
    const local = (key, value) => {
        originals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
        Object.defineProperty(globalThis, key, {value, configurable:true});
    };
    t.after(() => {
        for (const [key, descriptor] of originals) {
            if (descriptor) Object.defineProperty(globalThis, key, descriptor);
            else delete globalThis[key];
        }
    });
    let timer, mini = false, reoffering = false, clock = 0;
    const resizes = [];
    const hp = {video:{stripes:4,width:2880,height:1800}, stats:{}, state:'streaming', reoffering:() => reoffering};
    const UI = {rfb:{_ardHp:hp, ardOnVirtualDisplay:() => true,
        _ardHpResize:display => { resizes.push(display); return true; }}};
    local('window', {Hu:{}, addEventListener(){}});
    local('document', {documentElement:{classList:{contains:() => mini}}});
    local('location', {search:'?ardResolution=window%402'});
    local('setInterval', callback => { timer = callback; });
    local('performance', {now:() => clock});
    installMedia(UI);
    equal(timer, undefined);
    location.search = '?ardResolution=window%40auto';
    installMedia(UI);
    const request = () => parseDisplayRequest('window@auto', {width:1440,height:900,dpr:2});
    equal(request().scale, 2);
    const tick = () => {
        clock += 1000;
        hp.stats.pipeline = {ms:1000, submitted:240, decoded:240, backlog:0, referenceOnly:60};
        timer();
    };
    tick(); tick();
    document.hidden = true;
    tick(); tick(); tick();
    document.hidden = false;
    mini = true;
    tick(); tick(); tick();
    mini = false;
    reoffering = true;
    tick(); tick(); tick();
    reoffering = false;
    tick(); tick();
    deepEqual(resizes, []);
    tick();
    deepEqual(resizes, [{width:1440,height:900,scale:1}]);
    equal(request().scale, 1);
    equal(hp.stats.adaptiveLevel, 1);
});

test('native placement clips negative offsets at a zoomed, high-DPI viewport', () => {
    const rect = nativeOverlayPlacement({left:-300,top:-240,width:1800,height:1200}, null,
        {width:1000,height:700,dpr:2.5});
    deepEqual(rect, [-750,-600,4500,3000,0,0,2500,1750]);
    const request = parseDisplayRequest('window@auto', {width:1080,height:720,dpr:2.5});
    equal(request.scale, 2);
});
