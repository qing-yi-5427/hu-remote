// Exercise the actual debug WebView reader, with synthetic UI and a local
// fetch stub. No generated assets, device, network or credentials.
import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const source = readFileSync(new URL('../app/src/debug/java/top/qyvega/hu/HpLoopback.kt', import.meta.url), 'utf8');
const install = source.split('private const val INSTALL = """')[1].split('"""')[0]
    .replace('import(moduleUrl)', 'Promise.resolve({default:UI})');
const flush = () => new Promise(resolve => setImmediate(resolve));

async function reader(fetch, performance = globalThis.performance) {
    const sink = {_decoder:{}, _fullShown:true, stats:{decoder:'MediaCodec', renderer:'TextureView',
        nativeLayout:{firstVisibleAcknowledgement:true}, commits:42, surfaceUpdates:4}};
    const audio = {stats:{frames:11}, _sink:{running:true, playbackStats:{output:'AudioTrack', underruns:2}}};
    const hp = {_sink:sink, _audio:audio, stats:{}, _ws:{protocol:'ard-media-native-v2'}, state:'streaming'};
    const rfb = {_ardHp:hp};
    const window = {};
    runInNewContext(install, {window, UI:{rfb}, fetch, performance, URL,
        location:{href:'http://127.0.0.1:1/synthetic/ard.html'}});
    await flush();
    return {poll:window.huHpRead, hp, sink, audio, rfb};
}

test('audio errors include a recovered output failure and interrupted batches', async () => {
    const {poll, audio} = await reader(async () => ({ok:true, json:() => ({})}));
    assert.equal(poll().audioErrors, undefined);
    audio._decoder = {stats:{errors:0}};
    assert.equal(poll().audioErrors, 0);
    audio._decoder.stats.errors = 2;
    audio.stats.errors = 4;
    audio._sink.outputFailures = 1;
    assert.equal(poll().audioErrors, 7);
});

test('receive gap counters are optional and finite, even when zero', async () => {
    const values = {audioReceiveGaps:0, videoReceiveGaps:4, audioReceiveGapPeakUs:23600,
        videoReceiveGapPeakUs:106000, audioReceiveGapsBlocked:0, videoReceiveGapsBlocked:1};
    const {poll} = await reader(async () => ({ok:true, json:() => ({...values, privateAddress:'private'})}));
    const first = poll();
    for (const key of Object.keys(values)) assert.ok(!(key in first));
    assert.ok(!('submitGaps' in first) && !('audioDeliveryGaps' in first));
    await flush();
    const next = poll();
    for (const [key, n] of Object.entries(values)) assert.equal(next[key], n);
    assert.ok(!('privateAddress' in next));
    Object.assign(values, {audioReceiveGaps:null, videoReceiveGaps:NaN, audioReceiveGapPeakUs:'1000',
        videoReceiveGapPeakUs:Infinity, audioReceiveGapsBlocked:false, videoReceiveGapsBlocked:undefined});
    await flush();
    const missing = poll(true);
    for (const key of Object.keys(values)) assert.ok(!(key in missing));
});

test('delivery and submission clocks are independent, strictly over 50 ms and transparent', async () => {
    let now = 0;
    const {poll, hp, sink} = await reader(undefined, {now:() => now});
    const packet = new Proxy({}, {get() { throw new Error('payload inspected'); }});
    const failure = new Error('original error');
    const calls = [];
    hp._onNativePacket = function(channel, data, extra) {
        assert.equal(this, hp);
        assert.equal(data, packet);
        if (extra === failure) throw failure;
        calls.push(channel);
        return extra;
    };
    const decoder = sink._decoder;
    decoder.submit = function(data, owned) {
        assert.equal(this, decoder);
        assert.equal(data, packet);
        if (owned === failure) throw failure;
        calls.push('submit');
        return owned;
    };
    assert.equal(poll(true).submitGaps, 0);
    const installed = hp._onNativePacket;
    assert.equal(hp._onNativePacket(0, packet, packet), packet);
    hp._onNativePacket(1, packet);
    assert.equal(decoder.submit(packet, true), true);
    now = 50;
    hp._onNativePacket(0, packet);
    decoder.submit(packet, false);
    const exact = poll(true);
    assert.equal(hp._onNativePacket, installed);
    assert.equal(exact.audioDeliveryGaps, 0);
    assert.equal(exact.audioDeliveryGapPeakUs, 50000);
    assert.equal(exact.submitGaps, 0);
    now = 98.25;
    hp._onNativePacket(1, packet);
    now = 100.125;
    hp._onNativePacket(0, packet);
    now = 101.5;
    decoder.submit(packet);
    const measured = poll(true);
    assert.deepEqual(calls, [0, 1, 'submit', 0, 'submit', 1, 0, 'submit']);
    for (const [name, peak] of [['audioDelivery', 50125], ['videoDelivery', 98250], ['submit', 51500]]) {
        assert.equal(measured[name+'Gaps'], 1);
        assert.equal(measured[name+'GapPeakUs'], peak);
    }
    assert.throws(() => hp._onNativePacket(1, packet, failure), e => e === failure);
    assert.throws(() => decoder.submit(packet, failure), e => e === failure);
});

test('rounding and an unwritable decoder cannot create a long interval', async () => {
    let now = 78.3;
    const {poll, hp, sink} = await reader(undefined, {now:() => now});
    hp._onNativePacket = () => {};
    sink._decoder = Object.freeze({submit:() => 123});
    assert.ok(!('submitGaps' in poll(true)));
    assert.equal(sink._decoder.submit(), 123);
    hp._onNativePacket(1);
    now = 128.3;
    hp._onNativePacket(1);
    assert.equal(poll(true).videoDeliveryGaps, 0);
    now = 178.301;
    hp._onNativePacket(1);
    const measured = poll(true);
    assert.equal(measured.videoDeliveryGaps, 1);
    assert.equal(measured.videoDeliveryGapPeakUs, 50001);
});

test('new offers, connections and sinks cannot inherit an elapsed interval', async () => {
    let now = 0;
    const {poll, hp, sink, rfb} = await reader(undefined, {now:() => now});
    hp._onNativePacket = () => {};
    hp._reofferGen = 0;
    sink._decoder.submit = () => {};
    const emit = h => {
        h._onNativePacket(0);
        h._onNativePacket(1);
        h._sink._decoder.submit();
    };
    poll(true);
    emit(hp);
    for (const change of [() => hp._reofferGen++, () => { hp._ws = {...hp._ws}; },
        () => { hp._sink = {...sink}; hp._audio = {...hp._audio}; }]) {
        now += 1000;
        change();
        emit(hp);
    }
    const fresh = poll(true);
    for (const key of ['audioDeliveryGaps','videoDeliveryGaps','submitGaps']) assert.equal(fresh[key], 0);
    const replacement = rfb._ardHp = {...hp, _ws:{...hp._ws}, _onNativePacket() {},
        _sink:{...sink, _decoder:{submit() {}}}};
    now += 1000;
    poll(true);
    emit(replacement);
    now += 30;
    emit(hp);
    now += 30;
    emit(replacement);
    const current = poll(true);
    for (const key of ['audioDeliveryGaps','videoDeliveryGaps','submitGaps']) assert.equal(current[key], 1);
});

test('relay responses are consumed once while playback and generation checks stay live', async () => {
    const pending = Promise.withResolvers();
    let count = 0;
    const {poll, sink, audio} = await reader(async () => ({
        ok:true, json:() => ++count === 1 ? {rejected:0, commits:3, videoBatches:12, singleVideoBatches:0} : pending.promise,
    }));
    assert.equal(poll().rejected, undefined);
    await flush();
    const sample = poll();
    assert.equal(sample.rejected, 0);
    assert.equal(sample.commits, 42);
    assert.equal(sample.relayCommits, 3);
    assert.equal(sample.videoBatches, 12);
    assert.equal(sample.singleVideoBatches, 0);
    assert.equal(sample.audioBatches, undefined);
    sink._decoder = {};
    audio._sink = {...audio._sink};
    sink.stats.commits++;
    for (let i = 0; i < 8; i++) {
        const next = poll();
        assert.equal(next.rejected, undefined);
        assert.equal(next.commits, 43);
        assert.equal(next.videoChanges, 1);
        assert.equal(next.audioChanges, 1);
        assert.equal(next.sinkGeneration, 1);
    }
    await flush();
    assert.equal(count, 2);
    pending.resolve({rejected:5, audioRejected:2, videoRejected:3, rejectedOtherPort:1,
        audioBatches:41, configurations:2, commits:4});
    await flush();
    const end = poll();
    assert.equal(end.rejected, end.audioRejected + end.videoRejected);
    assert.equal(end.rejectedOtherPort, 1);
    assert.equal(end.configurations, 2);
    assert.equal(end.audioBatches, 41);
    assert.equal(end.relayCommits, 4);
});

test('placeholder renderer is omitted and a failed request never looks like zero errors', async () => {
    const {poll, sink, hp} = await reader(async () => ({ok:false}));
    const sample = poll();
    assert.equal(sample.renderer, undefined);
    assert.equal(sample.sampleVisible, false);
    sink.stats.hardware = false;
    assert.equal(poll().renderer, 'TextureView');
    assert.equal(poll().sampleVisible, true);
    hp._sink = {...sink};
    assert.equal(poll().sinkGeneration, 2);
    await flush();
    assert.equal(poll().stage, 'stats-failed');
});

test('the final relay sample covers the picture endpoint, including late rejections', async () => {
    const pending = Promise.withResolvers();
    let calls = 0;
    const {poll, sink} = await reader(async () => {
        const n = ++calls;
        return {ok:true, json:() => n === 1 ? {rejected:0, errors:0} : pending.promise};
    });
    poll();
    await flush();
    const endpoint = poll();
    assert.equal(endpoint.rejected, 0);
    assert.equal(calls, 1); // The next POST is started after the synchronous sample.
    await flush();
    sink.stats.commits += 8;
    for (let i = 0; i < 4; i++) assert.equal(poll(true).rejected, undefined);
    assert.equal(calls, 2);
    pending.resolve({rejected:3, errors:1, audioRejected:2, videoRejected:1, rejectedOtherPort:2});
    await flush();
    const tail = poll(true);
    assert.equal(tail.relaySample, endpoint.relaySample + 1);
    assert.ok(tail.relayRequestedAt >= endpoint.at);
    assert.equal(tail.rejected, 3);
    assert.equal(tail.relayErrors, 1);
    assert.equal(tail.rejectedOtherPort, 2);
    assert.equal(tail.rejected, tail.audioRejected + tail.videoRejected);
    assert.equal(endpoint.commits, 42);
    assert.equal(poll(true).rejected, undefined);
    await flush();
    assert.equal(calls, 2);
});

test('a failed trailing request cannot reuse a clean relay sample', async () => {
    let calls = 0;
    const {poll} = await reader(async () => ({ok:++calls === 1, json:() => ({rejected:0, errors:0})}));
    poll();
    await flush();
    assert.equal(poll().rejected, 0);
    await flush();
    assert.equal(poll(true).stage, 'stats-failed');
    assert.equal(calls, 2);
});
