// Android-only WebMessage adapter. The Android app installs HuMedia on its
// private loopback origin. HP sends compressed video, geometry and PCM.
// A standard desktop can send bounded opaque patches, never decoded HP frames.
import { AvcColor } from './ard/hp/avc-color.js';
import { virtualDisplayFor } from './ard/hp/virtual-display.js';

const sessions = new Map();
const revealed = new Map();
const failed = new WeakSet();
const textureRetry = new WeakMap();
let nextId = 0;
const MAX_PICTURES = 192; // four stripes may arrive while the codec starts
const MAX_UNIT = 8 * 1024 * 1024;
const MAX_QUEUED = 16 * 1024 * 1024;
const MAX_REPLY = 200;
const MAX_REPLIES = 8; // VideoReplies groups only already waiting callbacks

function p95(ring, count) {
    const values = ring.slice(0, Math.min(count, ring.length)).sort();
    if (!values.length) return undefined;
    return Math.round(1000 * values[Math.ceil(values.length * .95) - 1]) / 1000;
}

function send(id, op, words = [], bytes, owned = false) {
    const header = 8 + 4 * words.length;
    // Only a private Annex B allocation from the assembler may be prefixed.
    // Never overwrite a caller's packet or send unused trailing bytes.
    const reuse = owned === true && op === 2 && bytes instanceof Uint8Array &&
        bytes.buffer instanceof ArrayBuffer && bytes.byteOffset === header &&
        header + bytes.byteLength === bytes.buffer.byteLength;
    const buffer = reuse ? bytes.buffer : new ArrayBuffer(header + (bytes?.byteLength || 0));
    const data = new DataView(buffer);
    data.setInt32(0, id, true);
    data.setInt32(4, op, true);
    words.forEach((word, i) => data.setInt32(8 + 4 * i, word, true));
    if (bytes && !reuse) new Uint8Array(buffer, header).set(bytes);
    window.HuMedia.postMessage(buffer);
}

function deliver(line, next) {
    if (line.length > MAX_REPLY) return;
    const [id, op, ...args] = line.split(' ').map(Number);
    const channel = sessions.get(id);
    if (!channel || !args.every(Number.isFinite)) return;
    if (next && op === 2 && channel instanceof AndroidAvc) channel.receive(op, args, next);
    else channel.receive(op, args);
}

function receive({data}) {
    if (typeof data !== 'string' || data.length > MAX_REPLIES * (MAX_REPLY + 1) - 1) return;
    if (!data.includes('\n')) return deliver(data);
    const lines = data.split('\n');
    const prefix = data.slice(0, data.indexOf(' ') + 1);
    if (lines.length > MAX_REPLIES || !prefix || lines.some(line => !line.startsWith(prefix))) return;
    // Each item has the same validation and ownership transfer as a single
    // reply. The previous callback may have closed or replaced this stream.
    for (let i = 0; i < lines.length; i++) deliver(lines[i], lines[i + 1]);
}

function register(receiver) {
    if (!sessions.size) window.HuMedia.onmessage = receive;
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

// The visible canvas and the cursor remain owned by the viewer. A dedicated
// stream id prevents a late swap from revealing a previous desktop.
export function desktopChannel(target, receive) {
    const id = register({receive});
    return {
        open(box) { send(id, 14, [target.width, target.height, ...box]); },
        patch(token, x, y, image) {
            send(id, 15, [token, x, y, image.width, image.height], image.data);
        },
        show() { transparentVideo(target, id, true); },
        close() {
            if (!sessions.delete(id)) return;
            if (revealed.has(id)) transparentVideo(target, id, false);
            send(id, 16);
        },
    };
}

export class AndroidAvc {
    static get packetPrefix() { return 16; } // stream, op, token and key flag

    static available(target) {
        return typeof globalThis.window?.HuMedia?.postMessage === 'function' && !failed.has(target);
    }

    static disable(target) {
        textureRetry.delete(target);
        failed.add(target);
    }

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

    // Scope the one-shot fallback to a live predecessor on the same canvas.
    // Neither a new session nor a size change may inherit it.
    retryWithTexture() {
        if (!this.overlapDirect || this.state !== 'configured' || this.stats.nativeLayout?.firstVisibleAcknowledgement ||
            textureRetry.has(this.target)) return false;
        for (const [id, target] of revealed) {
            if (id === this.id || target !== this.target) continue;
            this.overlapDirect = false;
            textureRetry.set(target, {id, width:this.gpu.width, height:this.gpu.height});
            return true;
        }
        return false;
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
    omitDisplay(timestamps, burst = false) {
        const selected = new Set(timestamps);
        const tokens = [];
        for (const [token, frame] of this.pending) {
            if (frame.omit || !selected.has(frame.timestamp)) continue;
            frame.omit = true;
            if (burst) frame.burst = true;
            tokens.push(token);
        }
        if (tokens.length) send(this.id, 13, tokens);
        return new Set(tokens);
    }

    resetRecovery() {
        this.recoveryAt = undefined;
        this.recoveryBurst = null;
    }

    // A short downstream outage can be followed by several complete desktop
    // frames in one refresh. Keep the first response and the newest picture.
    // Feed every access unit to the codec so AVC references stay intact.
    recoverBurst(source, don, now) {
        const gap = now - this.recoveryAt;
        this.recoveryAt = now;
        const start = gap >= 80 && gap < 200;
        const burst = this.recoveryBurst;
        if (!start && !burst) return;
        this.recoveryBurst = null;
        if (!this.nativeReclaims || !this.acked || this.presentationBlocked ||
            this.stats.renderer !== 'SurfaceView') return;
        const placement = this.gpu.recoveryPlacement?.(source, don, start ? source : burst.source);
        if (placement == null) return;
        if (start) {
            this.recoveryBurst = {start:now, source, placement, dons:[don]};
            return;
        }
        // Bound the whole burst, never a sliding window. The source number is
        // extended by the assembler's consumer, unlike decoder tokens or DONs.
        if (burst.placement !== placement || source !== burst.source + burst.dons.length ||
            gap < 0 || gap > 12 || now - burst.start > 30 || burst.dons.includes(don)) return;
        const count = burst.dons.push(don);
        if (count < 8) this.recoveryBurst = burst;
        if (count < 4 || count % 2) return;

        // At pictures 4, 6 and 8 reclaim only the two preceding, still
        // outstanding outputs. Never touch an acknowledged or ambiguous pair.
        const left = burst.dons[count - 3], right = burst.dons[count - 2];
        let a = 0, b = 0;
        for (const frame of this.pending.values()) {
            if (frame.timestamp !== left && frame.timestamp !== right) continue;
            if (frame.omit) return;
            if (frame.timestamp === left) a++;
            else b++;
        }
        if (a === 1 && b === 1 && this.omitDisplay([left, right], true).size) {
            this.stats.burstRecoveries = (this.stats.burstRecoveries || 0) + 1;
        }
    }

    submit(picture, owned = false) {
        const size = picture.data.byteLength;
        if (!size || size > MAX_UNIT) throw new Error('MediaCodec queue limit for one access unit');
        if (this.pending.size >= MAX_PICTURES || this.bytes + size > MAX_QUEUED) {
            throw new Error('MediaCodec queue limit', {cause:'gpu-pressure'});
        }
        if (!this.next) {
            const {width, height, stripes, wide} = this.gpu;
            const p3 = new AvcColor().forPicture(picture.data)?.primaries === 'smpte432';
            const retry = textureRetry.get(this.target);
            textureRetry.delete(this.target);
            this.forceTexture = !!retry && revealed.get(retry.id) === this.target && stripes === 1 &&
                retry.width === width && retry.height === height;
            const flags = (wide ? 1 : 0) | (p3 ? 2 : 0) | (this.stats.measure ? 4 : 0) | (this.forceTexture ? 8 : 0);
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
        send(this.id, 2, [token, picture.key ? 1 : 0], picture.data, owned);
        // Every submission advances recovery time. Only a newer desktop
        // advances previousAt and the source cadence above.
        return at;
    }

    receive(op, args, next) {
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
            // Debug samples carry individual intervals. Production sends
            // only two aggregate counts, absent on the first callback.
            const long = d, total = args[4];
            const valid = !measure && args.length === 5 && Number.isInteger(long) && Number.isInteger(total) &&
                total > 0 && total <= 120 && long >= 0 && long <= total;
            this.stats.surfaceLong = valid ? long : undefined;
            this.stats.surfaceIntervals = valid ? total : undefined;
            return;
        }
        if (this.state !== 'configured') return;
        if (op === 1) {
            this.stats.hardware = !!a;
            this.stats.lowLatency = !!b;
            this.stats.renderer = c ? 'OpenGL ES · TextureView' : args[4] ? 'SurfaceView' : 'TextureView';
            this.stats.outputColor = c ? (d ? 'Display P3' : 'sRGB') : 'Android';
            this.nativeReclaims = args[5] === 1;
            this.overlapDirect = !this.forceTexture && this.gpu.stripes === 1 && c === 0 && args[4] === 1 && args[6] === 1;
        } else if (op === 2 || op === 13) {
            const meta = this.pending.get(a);
            if (!meta) return this.error('MediaCodec unknown output');
            this.bytes -= meta.size;
            this.pending.delete(a);
            if (meta.omit) {
                // The output may already have crossed the bridge by the time
                // the local catch-up request reaches the decoder.
                if (op === 2 && !this.nativeReclaims) send(this.id, 5, [a]);
                // A pair can complete on opposite sides of a sample boundary.
                this.referenceOnly(meta.timestamp, meta.burst === true);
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
            // Only consider the immediately adjacent ready notice. A commit,
            // placement, startup, error, omitted picture or format change ends
            // the run. No timer, extra turn or advance consumption of replies.
            if (next && next.length <= MAX_REPLY && this.gpu.stripes === 1 && !this.presentationBlocked &&
                b === this.gpu.width && c === this.gpu.height && performance.now() - meta.at >= 100) {
                const row = next.split(' ').map(Number);
                if (args.length === (this.stats.measure ? 6 : 3) && args.every(Number.isSafeInteger) &&
                    row.length === args.length + 2 && /^\d+(?: \d+)+$/.test(next) &&
                    row.every(Number.isSafeInteger) && row[0] === this.id && row[1] === 2 &&
                    row[3] === b && row[4] === c) {
                    const ready = this.pending.get(row[2]);
                    if (ready && !ready.omit) frame.nextReadyDon = ready.timestamp;
                }
            }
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
            this.error('MediaCodec failed (' + a + ')', [2,5,15].includes(a), a === 2);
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
        try { send(this.id, 6); } catch { /* Preserve the original failure if the bridge is gone. */ }
    }

    close() {
        if (this.state === 'closed') return;
        this.state = 'closed';
        this.pending.clear();
        sessions.delete(this.id);
        if (textureRetry.get(this.target)?.id === this.id) textureRetry.delete(this.target);
        if (revealed.has(this.id)) transparentVideo(this.target, this.id, false);
        try { send(this.id, 7); } catch { /* Local teardown is already complete. */ }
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
        if (!sessions.delete(this.id)) return false;
        this.active = false;
        this.report = undefined;
        try { send(this.id, 12); } catch { /* The viewer is closing. */ }
        return true;
    }

    async recover() {
        // A send failure can race an AudioTrack error or close. Only the
        // caller that detached the track may open a replacement.
        if (!this.releaseTrack()) return;
        this.outputFailures = 1;
        let sink;
        try {
            const {AudioSink} = await import('./ard/hp/audio-sink.js');
            if (this.closed || !AudioSink.isSupported()) return;
            sink = await AudioSink.create();
            if (this.closed) return;
            sink.setMuted(!!this.muted);
            this.worklet = sink;
        } catch { /* A device can lose both outputs without losing video. */ }
        finally {
            if (sink && sink !== this.worklet) {
                try { sink.close(); } catch { /* The new output never became active. */ }
            }
        }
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
        // Never retry a block that might already be playing. Keep decoding
        // while a replacement output opens, without buffering stale audio.
        try {
            const sent = window.HuMedia.postMessage(buffer);
            if (sent?.catch) sent.catch(() => this.recover());
        } catch { this.recover(); }
    }

    control(op, words) {
        if (!sessions.has(this.id)) return;
        try { send(this.id, op, words); } catch { this.recover(); }
    }

    setMuted(muted) {
        if (this.closed || !!this.muted === !!muted) return;
        this.muted = !!muted;
        if (muted) this.active = false;
        if (this.worklet) this.worklet.setMuted(this.muted);
        else this.control(10, [muted ? 1 : 0]);
    }

    resetStream() {
        if (this.closed) return;
        if (this.worklet) this.worklet.resetStream();
        else this.control(11);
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
        // Count only confirmed burst omissions in this exact interval.
        // Missing or inconsistent telemetry must not mask decoder pressure.
        const burst = report.burstReferenceOnly;
        const ordinary = stripes === 1 && Number.isSafeInteger(burst) && burst > 0 &&
            burst <= referenceOnly && burst <= decoded ? referenceOnly - burst : referenceOnly;
        const pressure = backlog >= 5 * stripes || (backlog >= 2 * stripes && decoded < submitted * .85) ||
            (ordinary >= 2 * stripes && ordinary > submitted * .15);
        const loss = received + lost >= 80 && lost / (received + lost) >= .025;
        this.bad = pressure || loss ? this.bad + 1 : 0;
        this.good = !this.bad && backlog <= stripes && !lost && !ordinary ? this.good + 1 : 0;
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
