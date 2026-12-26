// Android-only WebMessage adapter. The Android app installs HuMedia on its
// private loopback origin. Only compressed video, geometry and PCM sound
// cross the bridge. The decoded video never returns to JavaScript.
import { AvcColor } from './ard/hp/avc-color.js';
import { virtualDisplayFor } from './ard/hp/virtual-display.js';

const sessions = new Map();
const revealed = new Map();
const failed = new WeakSet();
let nextId = 0;
const MAX_PICTURES = 192; // four stripes may arrive while the codec starts
const MAX_UNIT = 8 * 1024 * 1024;
const MAX_QUEUED = 16 * 1024 * 1024;

function p95(ring, count) {
    const values = ring.slice(0, Math.min(count, ring.length)).sort();
    if (!values.length) return undefined;
    return Math.round(1000 * values[Math.ceil(values.length * .95) - 1]) / 1000;
}

function send(id, op, words = [], bytes) {
    const header = 8 + 4 * words.length;
    const buffer = new ArrayBuffer(header + (bytes?.byteLength || 0));
    const data = new DataView(buffer);
    data.setInt32(0, id, true);
    data.setInt32(4, op, true);
    words.forEach((word, i) => data.setInt32(8 + 4 * i, word, true));
    if (bytes) new Uint8Array(buffer, header).set(bytes);
    window.HuMedia.postMessage(buffer);
}

function register(receiver) {
    if (!sessions.size) {
        window.HuMedia.onmessage = ({data}) => {
            if (typeof data !== 'string' || data.length > 200) return;
            const [id, op, ...args] = data.split(' ').map(Number);
            const channel = sessions.get(id);
            if (!channel || !args.every(Number.isFinite)) return;
            channel.receive(op, args);
        };
    }
    const id = ++nextId;
    sessions.set(id, receiver);
    return id;
}

function transparentVideo(target, id, show) {
    if (show) {
        if (revealed.has(id)) return;
        if (!document.getElementById('huNativeStyle')) {
            const style = document.createElement('style');
            style.id = 'huNativeStyle';
            style.textContent =
                'html.huNativeVideo,html.huNativeVideo body,html.huNativeVideo #noVNC_container,' +
                'html.huNativeVideo #noVNC_container>div { background: transparent !important }' +
                'html.huNativeVideo .huNativeTarget { opacity: 0 !important }';
            document.head.append(style);
        }
        target.classList.add('huNativeTarget');
        revealed.set(id, target);
    } else {
        revealed.delete(id);
    }
    document.documentElement.classList.toggle('huNativeVideo', !!revealed.size);
    if (!show && ![...revealed.values()].includes(target)) target.classList.remove('huNativeTarget');
}

export class AndroidAvc {
    static available(target) {
        return typeof globalThis.window?.HuMedia?.postMessage === 'function' && !failed.has(target);
    }

    static disable(target) { failed.add(target); }

    constructor(output, gpu, target, stats, error, referenceOnly) {
        this.target = target;
        this.output = output;
        this.gpu = gpu;
        this.stats = stats;
        this.error = error;
        this.referenceOnly = referenceOnly;
        this.pending = new Map();
        this.arrivals = new Float32Array(120);
        this.completions = new Float32Array(120);
        this.commitStart = new Float64Array(3);
        this.intervals = 0;
        this.bytes = 0;
        this.next = this.sent = this.acked = this.placement = 0;
        this.state = 'configured';
        this.nativePresentation = true;
        this.id = register(this);
    }

    get decodeQueueSize() { return this.pending.size; }
    get processingQueueSize() { return this.pending.size; }
    get presentationBlocked() { return this.sent - this.acked >= 3; }
    get transportStats() {
        const oldest = this.pending.values().next().value;
        return {oldestQueuedAgeMs:oldest ? performance.now() - oldest.at : 0};
    }

    // Drop only display work. All access units still enter MediaCodec in
    // order. The shared scheduler authorizes this only after a newer full
    // capture has reached the decoder.
    omitDisplay(timestamps) {
        const selected = new Set(timestamps);
        const tokens = [];
        for (const [token, frame] of this.pending) {
            if (frame.omit || !selected.has(frame.timestamp)) continue;
            frame.omit = true;
            tokens.push(token);
        }
        if (tokens.length) send(this.id, 13, tokens);
        return new Set(tokens);
    }

    submit(picture) {
        const size = picture.data.byteLength;
        if (!size || size > MAX_UNIT) throw new Error('MediaCodec queue limit for one access unit');
        if (this.pending.size >= MAX_PICTURES || this.bytes + size > MAX_QUEUED) {
            throw new Error('MediaCodec queue limit', {cause:'gpu-pressure'});
        }
        if (!this.next) {
            const {width, height, stripes, wide} = this.gpu;
            const p3 = new AvcColor().forPicture(picture.data)?.primaries === 'smpte432';
            const flags = (wide ? 1 : 0) | (p3 ? 2 : 0) | (this.stats.measure ? 4 : 0);
            send(this.id, 1, [width, height, stripes, flags]);
        }
        // Tokens are local to a stream. They survive the Apple DON wrap and
        // allow the Android decoder to return pictures in presentation order.
        const token = ++this.next;
        const at = performance.now();
        const delta = (picture.frame - this.source) & 0xffff;
        if (this.source == null || (delta > 0 && delta < 0x8000)) {
            if (this.source != null) this.arrivals[this.intervals++ % this.arrivals.length] = at - this.previousAt;
            this.source = picture.frame;
            this.previousAt = at;
        }
        this.pending.set(token, {timestamp:picture.don, size, at});
        this.bytes += size;
        send(this.id, 2, [token, picture.key ? 1 : 0], picture.data);
    }

    receive(op, args) {
        if (this.state === 'closed') return;
        const [a, b, c, d] = args;
        if (op === 4) {
            this.gpu.placed(a, !!b);
            return;
        }
        if (op === 6) {
            this.stats.surfaceUpdates = a;
            this.stats.surfaceP95Ms = b / 1000;
            this.stats.surfaceHz = c / 10;
            this.stats.surfaceAt = performance.now();
            const measure = this.stats.measure;
            if (measure && args.length > 3) measure.intervalsUs.push(...args.slice(3, 13));
            return;
        }
        if (this.state !== 'configured') return;
        if (op === 1) {
            this.stats.hardware = !!a;
            this.stats.lowLatency = !!b;
            this.stats.renderer = c ? 'OpenGL ES · TextureView' : args[4] ? 'SurfaceView' : 'TextureView';
            this.stats.outputColor = c ? (d ? 'Display P3' : 'sRGB') : 'Android';
        } else if (op === 2 || op === 13) {
            const meta = this.pending.get(a);
            if (!meta) return this.error('MediaCodec unknown output');
            this.bytes -= meta.size;
            this.pending.delete(a);
            if (meta.omit) {
                // The output may already have crossed the bridge by the time
                // the local catch-up request reaches the decoder.
                if (op === 2) send(this.id, 5, [a]);
                this.referenceOnly(meta.timestamp);
                return;
            }
            if (!(b > 0 && c > 0)) return this.error('MediaCodec invalid output');
            const frame = {
                token: a, timestamp: meta.timestamp, at:meta.at, displayWidth: b, displayHeight: c,
                close: () => {
                    if (frame.token && this.state === 'configured') send(this.id, 5, [frame.token]);
                    frame.token = 0;
                },
            };
            if (this.stats.measure) {
                frame.readyAt = performance.now();
                frame.nativeMs = args.slice(3, 6).map(t => t / 1000);
            }
            this.output(frame);
        } else if (op === 3) {
            if (a !== this.acked + 1 || a > this.sent) return this.error('MediaCodec invalid commit');
            const resume = this.presentationBlocked;
            this.acked = a;
            const now = performance.now();
            const first = this.commitStart[(a - 1) % this.commitStart.length];
            this.completions[(a - 1) % this.completions.length] = now - first;
            if (a % 10 === 0) {
                this.stats.inputP95Ms = p95(this.arrivals, this.intervals);
                this.stats.submitToCommitP95Ms = p95(this.completions, a);
            }
            const measure = this.stats.measure;
            if (measure && measure.waiting.length) {
                const {frames, sent} = measure.waiting.shift();
                measure.commitMs.push(now - first);
                if (measure.pipeline && frames.every(f => f.nativeMs.length === 3) && args.length >= 3) {
                    const ready = frames.map(f => f.readyAt);
                    const earliest = Math.min(...ready), latest = Math.max(...ready);
                    const worst = index => Math.max(...frames.map(f => f.nativeMs[index]));
                    measure.pipeline.push({
                        firstOutput:earliest - first, outputSpread:latest - earliest,
                        scheduling:sent - latest, commitRoundTrip:now - sent,
                        nativeInput:worst(0), nativeCodec:worst(1), nativeStage:worst(2),
                        nativePresentQueue:b / 1000, nativePresent:c / 1000,
                    });
                }
            }
            this.gpu.presented(a, resume);
        } else if (op === 5) {
            // Temporary surface loss, queue pressure and a recoverable codec
            // exception can reuse MediaCodec on the next negotiated stream.
            this.error('MediaCodec failed (' + a + ')', [2,5,15].includes(a));
        }
    }

    presentGpu(entries, rowHeight) {
        if (this.state !== 'configured' || this.presentationBlocked || !rowHeight) return false;
        const words = [++this.sent, rowHeight];
        const measure = this.stats.measure;
        if (measure) {
            const frames = entries.map(entry => entry.frame);
            measure.waiting.push({frames, sent:performance.now()});
        }
        let first = Infinity;
        for (const {stripe, frame} of entries) {
            first = Math.min(first, frame.at);
            words.push(stripe, frame.token);
            frame.token = 0; // commit takes ownership of the native slot
        }
        this.commitStart[(this.sent - 1) % this.commitStart.length] = first;
        send(this.id, 3, words);
        return true;
    }

    placeGpu(rect) {
        if (this.state === 'closed') return 0;
        if (rect) transparentVideo(this.target, this.id, true);
        send(this.id, 4, [++this.placement, ...(rect || [])]);
        return this.placement;
    }

    // The native surface is composed under the web cursor. Avoid reading the
    // protected desktop back into JS for optional duplicate-cursor sampling.
    cursorPatch() { return null; }

    holdGpu() {
        if (this.state !== 'configured') return;
        this.state = 'held';
        this.pending.clear();
        send(this.id, 6);
    }

    close() {
        if (this.state === 'closed') return;
        this.state = 'closed';
        this.pending.clear();
        sessions.delete(this.id);
        if (revealed.has(this.id)) transparentVideo(this.target, this.id, false);
        send(this.id, 7);
    }
}

// Reuse the tested AAC-ELD decoder, which also works on devices whose system
// AAC codec only handles LC. AudioTrack remains independent of WebView's
// rendering lifecycle when the session is kept alive in the background.
export class AndroidAudio {
    static create() {
        return new Promise((resolve, reject) => {
            const audio = new AndroidAudio();
            audio.ready = () => resolve(audio);
            audio.failure = () => { audio.close(); reject(new Error('AudioTrack unavailable')); };
            audio.timer = setTimeout(audio.failure, 1800);
            try { send(audio.id, 8); } catch { audio.failure(); }
        });
    }

    constructor() {
        this.id = register(this);
        this.active = false;
    }

    get running() { return !this.closed && !this.muted && (this.worklet?.running ?? this.active); }
    get playbackStats() { return this.worklet?.playbackStats ?? this.report; }

    receive(op, [a, b, c, d, playing, workerMs, correcting, trimmed = 0, shortened = 0]) {
        if (op === 8 && this.ready) {
            clearTimeout(this.timer);
            this.ready();
            this.ready = this.failure = null;
        } else if (op === 9) {
            this.active = !!playing;
            this.report = {queuedMs:a, targetMs:b, underruns:c, droppedSamples:d, workerMs,
                startupTrimMs:Math.round(trimmed / 48), clockAdjustedMs:Math.round(shortened / 48),
                correcting:!!correcting, output:'AudioTrack'};
        } else if (op === 5) {
            if (this.failure) this.failure();
            else this.recover();
        }
    }

    releaseTrack() {
        if (!sessions.delete(this.id)) return;
        this.active = false;
        this.report = undefined;
        try { send(this.id, 12); } catch { /* The viewer is closing. */ }
    }

    async recover() {
        // The native track already attempted a route restart. Keep the
        // session's decoder and move output to Web Audio only once.
        this.releaseTrack();
        try {
            const {AudioSink} = await import('./ard/hp/audio-sink.js');
            if (this.closed || !AudioSink.isSupported()) return;
            const sink = await AudioSink.create();
            if (this.closed) return sink.close();
            sink.setMuted(!!this.muted);
            this.worklet = sink;
        } catch { /* A device can lose both outputs without losing video. */ }
    }

    push(left, right) {
        if (this.closed || left.length !== 480 || right.length !== 480) return;
        if (this.worklet) return this.worklet.push(left, right);
        if (this.muted || !sessions.has(this.id)) return;
        const buffer = new ArrayBuffer(8 + left.length * 4);
        const out = new DataView(buffer);
        out.setInt32(0, this.id, true);
        out.setInt32(4, 9, true);
        const sample = n => Math.max(-32768, Math.min(32767, Math.round(n * 32768)));
        for (let i = 0; i < left.length; ++i) {
            out.setInt16(8 + 4 * i, sample(left[i]), true);
            out.setInt16(10 + 4 * i, sample(right[i]), true);
        }
        window.HuMedia.postMessage(buffer);
    }

    setMuted(muted) {
        if (this.closed || !!this.muted === !!muted) return;
        this.muted = !!muted;
        if (muted) this.active = false;
        if (this.worklet) this.worklet.setMuted(this.muted);
        else if (sessions.has(this.id)) send(this.id, 10, [muted ? 1 : 0]);
    }

    resetStream() {
        if (this.closed) return;
        if (this.worklet) this.worklet.resetStream();
        else if (sessions.has(this.id)) send(this.id, 11);
    }

    close() {
        if (this.closed) return;
        this.closed = true;
        clearTimeout(this.timer);
        this.releaseTrack();
        this.worklet?.close();
    }
}

// Foreground control loop. Ignore quiet desktops, short bursts and inactive
// or stale reports. After a downshift require a long healthy run to go back.
export class AdaptiveQuality {
    level = 0;
    bad = 0;
    good = 0;
    last = -Infinity;

    next(hp, now) {
        const report = hp?.stats?.pipeline;
        if (!report || report === this.sample) return this.level;
        this.sample = report;
        if (now - this.sampleAt > 2500) this.bad = this.good = 0;
        this.sampleAt = now;
        const {submitted, decoded, backlog, referenceOnly = 0, ms} = report;
        const stripes = hp.video?.stripes || 1;
        if (!(ms >= 500 && ms <= 2000 && submitted >= 12 * ms / 1000)) {
            this.bad = this.good = 0;
            return this.level;
        }
        const video = hp.stats.network?.video || [];
        const received = video.reduce((n, stream) => n + stream.received, 0);
        const lost = video.reduce((n, stream) => n + stream.lost, 0);
        const pressure = backlog >= 5 * stripes || (backlog >= 2 * stripes && decoded < submitted * .85) ||
            (referenceOnly >= 2 * stripes && referenceOnly > submitted * .15);
        const loss = received + lost >= 80 && lost / (received + lost) >= .025;
        this.bad = pressure || loss ? this.bad + 1 : 0;
        this.good = !this.bad && backlog <= stripes && !lost && !referenceOnly ? this.good + 1 : 0;
        if (this.level < 2 && this.bad >= 3 && now - this.last >= 8000) return this.level + 1;
        if (this.level && this.good >= 30 && now - this.last >= 30000) return this.level - 1;
        return this.level;
    }

    apply(level, now) {
        this.level = level;
        this.last = now;
        this.bad = this.good = 0;
    }
}

export function adjustedDisplay(display, level) {
    if (!display || !level) return display;
    const mode = virtualDisplayFor(display).modes[0];
    // Preserve layout at the first step on Retina. On a 1x monitor, shrink
    // both sides proportionally. Mac-side limits still apply to every mode.
    const scale = display.scale > 1 ? (level === 1 ? 1 : .8) : level === 1 ? .8 : .65;
    return {width:Math.round(mode.width * scale), height:Math.round(mode.height * scale), scale:1};
}

export function installMedia(UI) {
    const requested = new URLSearchParams(location.search).get('ardResolution');
    if (requested?.toLowerCase() !== 'window@auto') return;
    let session;
    const control = new AdaptiveQuality();
    let original;
    window.huAutoDisplay = display => {
        original = display;
        return adjustedDisplay(display, control.level);
    };
    const timer = setInterval(() => {
        const rfb = UI.rfb;
        const hp = rfb?._ardHp;
        if (!hp || !original || document.hidden || hp.state !== 'streaming' || hp.reoffering() ||
            document.documentElement.classList.contains('deskMini') || !rfb.ardOnVirtualDisplay()) return;
        if (session !== hp) {
            session = hp;
            control.bad = control.good = 0;
        }
        const now = performance.now();
        const level = control.next(hp, now);
        if (level === control.level) return;
        const display = adjustedDisplay(original, level);
        const current = hp.video;
        const mode = virtualDisplayFor(display).modes[0];
        if (current.width === mode.pixelWidth && current.height === mode.pixelHeight) return;
        if (rfb._ardHpResize(display)) {
            control.apply(level, now);
            hp.stats.adaptiveLevel = level;
        }
    }, 1000);
    window.addEventListener('pagehide', () => clearInterval(timer), {once:true});
}
