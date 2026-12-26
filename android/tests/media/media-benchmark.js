// Debug APK only. Exercises the production decoder, presentation scheduler,
// AAC-ELD pipeline and output track using generated local data. No Mac, server,
// routing credentials or external assets are used by this page.
import { VideoSink } from './ard/hp/video-sink.js';
import { AudioPipeline } from './ard/hp/audio.js';
import { AndroidAvc } from './media.js';
import { round, steadyState } from './media-metrics.js';

// The normal viewer loads bootstrap.js to expose the application port. This
// isolated page deliberately needs just the final benchmark message.
window.Hu ??= {benchmark:value => window.HuPort.postMessage(JSON.stringify({kind:'benchmark', value}))};
window.ipc ??= {postMessage() {}};
const options = new URLSearchParams(location.search);
const manualWeb = options.get('mode') === 'web';
const size = options.get('size') || '1920x1080';
const supported = ['1920x1080', '2728x1818', '3408x2272'];
const [width, height] = size.split('x').map(Number);
const summary = {
    input: 'libx264 synthetic ' + size + ' 60 Hz, silent AAC-ELD 48 kHz',
    scope: 'local Annex B to presentation, no network or capture',
    nativePort: !!window.HuMedia,
    forcedWeb: manualWeb,
    video: [],
};
const status = document.querySelector('output');
const sleep = ms => new Promise(resolve => setTimeout(resolve, Math.max(0, ms)));

async function fixture(stripes, p3) {
    const name = stripes === 4 ? 'media-stripes' : p3 ? 'media-p3' : 'media-full';
    const suffix = size === '1920x1080' ? '' : '-' + size;
    const response = await fetch(name + suffix + '.bin');
    if (!response.ok) throw new Error('debug fixture missing');
    const buffer = await response.arrayBuffer();
    const view = new DataView(buffer);
    const units = [];
    for (let at = 0; at < buffer.byteLength;) {
        const length = view.getUint32(at);
        if (!length) throw new Error('empty fixture');
        units.push(new Uint8Array(buffer, at + 4, length));
        at += length + 4;
    }
    if (units.length !== 60 * stripes) throw new Error('incomplete fixture');
    return units;
}

async function trial(stripes, p3, sound) {
    const units = await fixture(stripes, p3);
    const target = document.createElement('canvas');
    target.id = 'target';
    target.width = width;
    target.height = height;
    target.style.width = 'min(100vw,' + (100 * width / height) + 'vh)';
    target.style.height = 'min(100vh,' + (100 * height / width) + 'vw)';
    document.querySelector('main').append(target);
    if (manualWeb) AndroidAvc.disable(target);
    const results = {stripes, sourceColor:p3 ? 'P3' : 'BT.709'};
    const started = performance.now();
    const sink = new VideoSink({
        target, width, height, stripes, waitForFullPicture:true,
        view:() => ({x:0, y:0, w:width, h:height, fbWidth:width, fbHeight:height}),
        onFirstFrame:() => { results.firstFrameMs = round(performance.now() - started); },
        onError:(reason, kind) => { results.failure = String(reason).slice(0, 130); results.kind = kind; },
    });
    try {
        const measure = {intervalsUs:[], commitMs:[], waiting:[], pipeline:[], audioMs:[], workerMs:[], corrections:0};
        sink.stats.measure = measure;
        const snap = () => ({
            at:performance.now(), submitted:sink.stats.submitted, decoded:sink.stats.decoded,
            commits:sink.stats.commits, refreshes:sink.stats.paintedRefreshes, updates:sink.stats.surfaceUpdates,
            source:sink._lastPresentedCapture, intervals:measure.intervalsUs.length, commitSamples:measure.commitMs.length,
            dropped:sink.stats.dropped, referenceOnly:sink.stats.referenceOnly || 0,
            playback:sound?._sink.playbackStats, audioFrames:sound?.stats.frames, concealed:sound?.stats.concealed,
        });
        let frame = 0, due = started, maxQueue = 0, pressure = 0;
        let sample, previousAudio;
        while (!results.failure) {
            const now = performance.now();
            if (now - started > 10000) break;
            if (!sample && results.firstFrameMs != null && now - started >= 1700) sample = snap();
            if (sample && now - sample.at >= 5500) break;
            if (sample && sound) {
                const report = sound._sink.playbackStats;
                if (report && report !== previousAudio) {
                    measure.audioMs.push(report.queuedMs);
                    if (report.workerMs != null) measure.workerMs.push(report.workerMs);
                    if (report.correcting) measure.corrections++;
                    previousAudio = report;
                }
            }
            maxQueue = Math.max(maxQueue, sink.backlog);
            if (sink.backlog >= 12 * stripes) {
                pressure++;
                await sleep(5);
                continue;
            }
            if (now + .25 < due) {
                await sleep(due - now);
                continue;
            }
            for (let stripe = 0; stripe < stripes; stripe++) {
                const don = frame * stripes + stripe;
                const i = don % units.length;
                sink.push({codec:'h264', frame:frame & 0xffff, stripe, don, data:units[i], key:i === 0});
            }
            if (++frame % 30 === 1) status.textContent =
                stripes + ' × H.264 · ' + (sink.stats.decoder || '…') + ' · ' + sink.stats.commits + ' commits';
            // Allow small bursts without feeding several seconds at once
            // after an overloaded decoder or a slow platform initialization.
            due = Math.max(now - 50, due) + 1000 / 60;
        }
        const end = snap();
        const s = sink.stats;
        Object.assign(results, {
            decoder:s.decoder, hardware:s.hardware, lowLatency:s.lowLatency, renderer:s.renderer,
            color:s.outputColor, crop:s.stripeSizes, decoded:end.decoded, submitted:end.submitted,
            commits:end.commits, nativeOutputCallbacks:end.updates, dropped:s.dropped,
            catchUps:s.catchUps || 0, referenceOnly:s.referenceOnly || 0,
            outputP95Ms:s.surfaceP95Ms, recentOutputHz:s.surfaceHz,
            maxQueue, remaining:sink.backlog, pressureWaits:pressure,
            refreshP95Ms:s.surfaceP95Ms || sink.recentInterval?.(),
        });
        if (sample && end.at - sample.at > 0) {
            const rate = key => round((end[key] - sample[key]) * 1000 / (end.at - sample.at));
            results.sampleMs = round(end.at - sample.at);
            results.inputHz = round(rate('submitted') / stripes);
            results.decodedUnitsPerSecond = rate('decoded');
            results.commitHz = rate('commits');
            results.steady = steadyState(sample, end, measure);
            if (sample.updates != null) {
                const observed = results.steady.cadence?.hz ?? rate('updates');
                if (s.renderer === 'SurfaceView') results.renderCallbackHz = observed;
                else results.textureUpdateHz = observed;
            }
            else results.rafRefreshHz = rate('refreshes');
        }
        if (!results.failure && results.firstFrameMs == null) results.failure = 'no first frame';
        if (!results.failure && !sample) results.failure = 'no steady-state sample';
        return results;
    } finally {
        sink.close();
        target.remove();
    }
}

async function run() {
    if (!supported.includes(size)) throw new Error('unknown fixture size');
    summary.codecs = (await VideoSink.codecCapabilities({avcOnly:true})).codecs;
    let sound, timer;
    try {
        sound = await AudioPipeline.create();
        let seq = 0;
        const start = performance.now();
        timer = setInterval(() => {
            const stop = Math.min(seq + 10, Math.round((performance.now() - start) / 10));
            while (seq < stop) {
                sound.push({seq:seq & 0xffff, timestamp:seq * 480, payload:new Uint8Array([0, 0x68, 0x34, 0])});
                ++seq;
            }
        }, 10);
    } catch (_) { summary.audio = {failure:'AudioPipeline unavailable'}; }
    try {
        for (const [stripes, p3] of [[1,false], [1,true], [4,true]]) {
            if (summary.video.length) {
                sound?.resetStream();
                await sleep(150);
            }
            summary.video.push(await trial(stripes, p3, sound));
        }
    } finally {
        clearInterval(timer);
        if (sound) {
            summary.audio = {
                decoded:sound.stats.frames, concealed:sound.stats.concealed,
                playing:sound._sink.running, playback:sound._sink.playbackStats,
            };
            sound.close();
        }
    }
}

run().catch(() => { summary.error = 'benchmark failed, check debug fixtures and feature support'; }).finally(() => {
    status.textContent = JSON.stringify(summary);
    window.Hu.benchmark(JSON.stringify(summary));
});
