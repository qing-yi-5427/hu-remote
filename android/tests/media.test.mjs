// Node 22.15+ can mirror Gradle's asset overlay without a build tree.
import { test } from 'node:test';
import { deepEqual, equal, ok, throws } from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { raster } from '../../vendor/viewer/ard/tests/video-fixture.mjs';
import { VideoSink, nativeOverlayPlacement } from '../../vendor/viewer/ard/hp/video-sink.js';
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

test('four-band catch-up ignores bursts, smooths sustained pressure and keeps sparse updates intact', async t => {
    const {calls} = port(t);
    await VideoSink.codecCapabilities({avcOnly:true});
    let clock = 0;
    const {sink} = raster(t, 1920, 1080, 4, {window, performance:{now:() => clock}});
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
    } finally {
        sink.close();
    }
});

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
