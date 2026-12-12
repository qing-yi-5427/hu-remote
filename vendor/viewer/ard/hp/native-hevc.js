/* The packaged viewer's local NVDEC bridge returns planar 8-bit Y, Cb and Cr. */

const MAX_SENT_PENDING = 64;
const MAX_UNPARSED = 4;
// A local relay task can deliver several completed access units together.
// Absorb short compressed-input bursts without growing the native decoder.
const MAX_QUEUED = 80;
const MAX_QUEUED_BYTES = 16 * 1024 * 1024;
const MAX_QUEUE_AGE_MS = 350;
const MAX_QUEUE_NO_PROGRESS_MS = 220;
const MAX_ACCESS_UNIT = 8 * 1024 * 1024 - 8;
const MAX_PIXELS = 8_388_608;
const HEADER = 16;
const DESCRIPTOR = 24;
const GPU_CONTROL = 0xff;
const GPU_COMMIT = 0;
const GPU_RELEASE = 1;
const GPU_PLACE = 2;
const MAX_UNACKNOWLEDGED_PRESENTS = 16;
const MAX_RING_BYTES = 64 * 1024 * 1024;
const RING_GENERATION = /^[0-9a-f]{32}$/;
const sharedBrokers = new WeakMap();

const PRIMARIES = { 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020', 12: 'smpte432' };
const TRANSFER = { 1: 'bt709', 6: 'smpte170m', 8: 'linear', 13: 'iec61966-2-1', 16: 'pq', 18: 'hlg' };
const MATRIX = { 0: 'rgb', 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020-ncl' };

function localUrl(probe = false) {
    if (!globalThis.window?.ipc || globalThis.location?.protocol !== 'http:' ||
        location.hostname !== '127.0.0.1' || typeof WebSocket === 'undefined') return null;
    const url = new URL('hevc', location.href);
    url.protocol = 'ws:';
    if (probe) url.search = '?probe';
    return url;
}

// WebView2 can report sRGB at document creation, before the window is on its monitor.
function nativeDisplayAllowed() {
    const view = globalThis.window;
    return view?.perchDeskNativePresentation === true && (!view.perchDeskNativeWideOnly ||
        view.matchMedia?.('(color-gamut: p3)').matches === true);
}

function nativePresentationUrl(options) {
    const { width, height, stripes, wide } = options;
    if (!nativeDisplayAllowed() ||
        ![width, height, stripes].every(Number.isInteger) || width < 1 || height < 1 ||
        width > 65535 || height > 65535 || width * height > MAX_PIXELS || stripes < 1 || stripes > 4) return null;
    const url = localUrl();
    if (url) {
        url.search = new URLSearchParams({gpu:1, width, height, stripes});
        if (wide) url.searchParams.set('wide', '1');
    }
    return url;
}

function sharedWebview() {
    const webview = globalThis.chrome?.webview;
    if (typeof webview?.addEventListener !== 'function' || typeof webview.releaseBuffer !== 'function') return null;
    return webview;
}

// A mapping event can beat its WebSocket announcement. Use one listener per
// document so that an old decoder and its replacement cannot map or release
// each other's buffer while a video mode is changing.
function sharedBroker() {
    const webview = sharedWebview();
    if (!webview) return null;
    if (sharedBrokers.has(webview)) return sharedBrokers.get(webview);
    const unclaimed = new Map();
    const receivers = new Map();
    const release = buffer => {
        try { webview.releaseBuffer(buffer); }
        catch (_) { /* A closing WebView may already have released its mapping. */ }
    };
    function discard(generation) {
        const entry = unclaimed.get(generation);
        if (!entry) return;
        unclaimed.delete(generation);
        clearTimeout(entry.timer);
        release(entry.ring.buffer);
    }
    webview.addEventListener('sharedbufferreceived', event => {
        const meta = event.additionalData;
        if (meta?.kind !== 'hevc-ring' || typeof meta.generation !== 'string' || !RING_GENERATION.test(meta.generation)) return;
        const { generation, slots, slotBytes } = meta;
        let buffer;
        try { buffer = event.getBuffer(); }
        catch (_) { return; }
        if (!(buffer instanceof ArrayBuffer)) return;
        if (!Number.isInteger(slots) || slots < 2 || slots > 8 ||
            !Number.isInteger(slotBytes) || slotBytes < 3 || slotBytes > MAX_PIXELS * 3 ||
            slotBytes % 3 !== 0 || buffer.byteLength !== slots * slotBytes || buffer.byteLength > MAX_RING_BYTES) {
            release(buffer);
            return;
        }
        const ring = { buffer, slots, slotBytes };
        const receiver = receivers.get(generation);
        if (receiver) {
            receivers.delete(generation);
            receiver(ring);
            return;
        }
        discard(generation);
        if (unclaimed.size >= 4) discard(unclaimed.keys().next().value);
        unclaimed.set(generation, { ring, timer: setTimeout(() => discard(generation), 3000) });
    });
    const broker = {
        claim(generation, receive) {
            const entry = unclaimed.get(generation);
            if (entry) {
                unclaimed.delete(generation);
                clearTimeout(entry.timer);
                receive(entry.ring);
            } else {
                receivers.set(generation, receive);
            }
            return () => {
                if (receivers.get(generation) === receive) receivers.delete(generation);
            };
        },
        release,
    };
    sharedBrokers.set(webview, broker);
    return broker;
}

function component(tags, value) {
    if (value === 2) return undefined;  // CICP unspecified.
    if (Object.hasOwn(tags, value)) return tags[value];
    throw new Error('The HEVC color tag cannot be represented in this viewer');
}

function colorSpace(view) {
    const range = view.getUint8(15);
    if (range > 1) throw new Error('Invalid HEVC video range');
    return {
        primaries: component(PRIMARIES, view.getUint8(12)),
        transfer: component(TRANSFER, view.getUint8(13)),
        matrix: component(MATRIX, view.getUint8(14)),
        fullRange: range === 1,
    };
}

export class NativeHevc {
    #queued = [];
    #queuedBytes = 0;
    #maxQueued = 0;
    #maxQueuedBytes = 0;
    #maxQueueAge = 0;
    #lastQueueProgress = 0;
    #queueTimer;
    #queueTimerAt = Infinity;
    #lastOverload;
    #outstanding = new Map();
    #displayOmitted = new Set();
    #unparsed = 0;
    #maxUnparsed = 0;
    #onDrained;
    #sentDrain = false;
    #fail;
    #ready = false;
    #broker;
    #cancelShared;
    #generation;
    #ring;
    #ringShape;
    #sharedFrames = 0;
    #socketFrames = 0;
    #referenceOnlyFrames = 0;
    #gpu;
    #gpuStages = 0;
    #gpuCommits = 0;
    #gpuPresented = 0;
    #gpuPlacements = 0;
    #gpuPlaced = 0;
    #gpuVisiblePlacements = 0;
    #gpuVisible = null;
    #gpuFrames = new WeakSet();

    static supportsSharedBuffers() { return !!localUrl() && !!sharedWebview(); }
    static nativePresentationEnabled() { return nativeDisplayAllowed() && !!localUrl(); }

    // Opening CUDA and its parser takes time even before the first video
    // packet. Do that while the virtual screen is negotiating its mode.
    static async prepare(gpuOptions = null) {
        const url = gpuOptions ? nativePresentationUrl(gpuOptions) : localUrl();
        if (!url) return null;
        if (!gpuOptions && sharedWebview()) url.search = '?shared=1';
        let socket;
        try { socket = new WebSocket(url); } catch (_) { return null; }
        return await new Promise(resolve => {
            const finish = ok => {
                clearTimeout(timer);
                socket.onmessage = socket.onerror = socket.onclose = null;
                if (!ok) socket.close();
                resolve(ok ? socket : null);
            };
            const timer = setTimeout(() => finish(false), gpuOptions ? 3000 : 1200);
            socket.onmessage = ({data}) => finish(data === 'ready');
            socket.onerror = socket.onclose = () => finish(false);
        });
    }

    static async isSupported() {
        const url = localUrl(true);
        if (!url || typeof VideoFrame === 'undefined') return false;
        try {
            const frame = new VideoFrame(new Uint8Array(12), { format: 'I444', codedWidth: 2, codedHeight: 2, timestamp: 0 });
            const i444 = frame.format === 'I444';
            frame.close();
            if (!i444) return false;
            const socket = new WebSocket(url);
            return await new Promise(resolve => {
                const timer = setTimeout(() => finish(false), 1600);
                function finish(supported) {
                    clearTimeout(timer);
                    socket.onmessage = socket.onerror = socket.onclose = null;
                    socket.close();
                    resolve(supported);
                }
                socket.onmessage = ({ data }) => finish(data === 'ready');
                socket.onerror = socket.onclose = () => finish(false);
            });
        } catch (_) {
            return false;
        }
    }

    get decodeQueueSize() { return this.#outstanding.size; }
    get processingQueueSize() { return this.#queued.length + this.#unparsed; }
    get nativePresentation() { return !!this.#gpu; }
    get #sentPending() { return this.#outstanding.size - this.#queued.length; }
    get transportStats() {
        return { sharedFrames: this.#sharedFrames, socketFrames: this.#socketFrames,
            referenceOnlyFrames: this.#referenceOnlyFrames,
            gpuStages: this.#gpuStages, gpuCommits: this.#gpuCommits, gpuPresented: this.#gpuPresented, gpuPlaced: this.#gpuPlaced,
            gpuVisiblePlacements: this.#gpuVisiblePlacements, gpuVisible: this.#gpuVisible,
            sharedSlots: this.#ringShape?.slots ?? 0, sharedSlotBytes: this.#ringShape?.slotBytes ?? 0,
            maxSentUnparsed: this.#maxUnparsed, sentPendingPictures: this.#sentPending,
            queuedPictures: this.#queued.length, queuedBytes: this.#queuedBytes,
            oldestQueuedAgeMs: this.#queueAge(performance.now()),
            maxQueuedPictures: this.#maxQueued, maxQueuedBytes: this.#maxQueuedBytes,
            maxQueuedAgeMs: this.#maxQueueAge, lastOverload: this.#lastOverload ?? null };
    }

    constructor(output, skipped, fail, consumePlanes, preparedSocket, referenceOnly, gpuOptions) {
        const gpuUrl = gpuOptions ? nativePresentationUrl(gpuOptions) : null;
        const url = gpuUrl || localUrl();
        if (!url) throw new Error('The HEVC bridge is unavailable');
        if (gpuUrl) {
            this.#gpu = gpuOptions;
        } else {
            this.#broker = sharedBroker();
            if (this.#broker) url.search = '?shared=1';
        }
        this.state = 'configured';
        const warm = Boolean(preparedSocket && preparedSocket.readyState === WebSocket.OPEN && preparedSocket.url === url.href);
        if (preparedSocket && !warm) preparedSocket.close();
        this.#ready = warm;
        const socket = this.socket = warm ? preparedSocket : new WebSocket(url);
        socket.binaryType = 'arraybuffer';
        this.#fail = (reason, source = this.#gpu ? 'presentation' : 'decoder') => {
            if (this.state === 'closed' || this.state === 'drained') return;
            this.close();
            fail(reason, source);
        };
        socket.onclose = ({ code, reason }) => {
            // A normal WebSocket error is followed by a close event. Keep the
            // backend's specific internal-close reason when it supplied one.
            const detail = code === 1011 ? String(reason ?? '').replace(/[\u0000-\u001f\u007f]/g, '').trim() : '';
            this.#fail(detail ? 'NVDEC: ' + detail : 'The HEVC bridge closed before completing decode');
        };
        socket.onmessage = ({ data }) => {
            try {
                if (data === 'ready' && !this.#ready) {
                    this.#ready = true;
                    this.#lastQueueProgress = performance.now();
                    this.#pump();
                    return;
                }
                if (data === 'unavailable') throw new Error('The HEVC device is unavailable');
                if (!this.#ready) throw new Error('The HEVC bridge has not initialized');
                if (this.#gpu && data instanceof ArrayBuffer && (data.byteLength === 2 || data.byteLength === 3)) {
                    const ack = new Uint8Array(data);
                    if (ack.length === 2 && ack[0] === GPU_CONTROL && ack[1] === GPU_COMMIT && this.#gpuPresented < this.#gpuCommits) {
                        this.#gpuPresented++;
                        this.#gpu.presented?.(this.#gpuPresented);
                        return;
                    }
                    if (ack.length === 3 && ack[0] === GPU_CONTROL && ack[1] === GPU_PLACE && ack[2] <= 1 &&
                        this.#gpuPlaced < this.#gpuPlacements) {
                        this.#gpuPlaced++;
                        this.#gpuVisible = ack[2] === 1;
                        if (this.#gpuVisible) this.#gpuVisiblePlacements++;
                        this.#gpu.placed?.(this.#gpuPlaced, this.#gpuVisible);
                        return;
                    }
                    throw new Error('Unexpected native HEVC presentation acknowledgement');
                }
                if (typeof data === 'string' && data.startsWith('shared:')) {
                    this.#openShared(data.slice(7));
                    return;
                }
                if (data === 'drained') {
                    if (!this.#sentDrain || this.state !== 'draining' || this.decodeQueueSize) {
                        throw new Error('Unexpected HEVC drain response');
                    }
                    this.state = 'drained';
                    this.#onDrained.resolve();
                    this.#onDrained = undefined;
                    return;
                }
                if (!(data instanceof ArrayBuffer) || data.byteLength < 8) throw new Error('Invalid HEVC response');
                const view = new DataView(data);
                const timestamp = view.getFloat64(0);
                const status = this.#outstanding.get(timestamp);
                if (status !== 'sent' && status !== 'parsed') throw new Error('Unknown HEVC decode timestamp');
                if (data.byteLength === 9) {
                    const kind = view.getUint8(8);
                    if (kind === 0 && status === 'sent') {
                        this.#unparsed--;
                        this.#outstanding.set(timestamp, 'parsed');
                        this.#pump();
                        return;
                    }
                    if (kind === 1 && this.#displayOmitted.delete(timestamp)) {
                        this.#outstanding.delete(timestamp);
                        if (status === 'sent') this.#unparsed--;
                        this.#referenceOnlyFrames++;
                        this.#pump();
                        referenceOnly?.(timestamp);
                        return;
                    }
                    throw new Error('Invalid HEVC buffer acknowledgement');
                }
                if (data.byteLength === 8) {
                    this.#displayOmitted.delete(timestamp);
                    this.#outstanding.delete(timestamp);
                    if (status === 'sent') this.#unparsed--;
                    this.#pump();
                    skipped(timestamp);
                    return;
                }
                if (this.#displayOmitted.has(timestamp)) throw new Error('Unexpected HEVC picture for reference-only input');
                if (data.byteLength < HEADER) throw new Error('Incomplete HEVC picture header');
                const width = view.getUint16(8), height = view.getUint16(10);
                const pixels = width * height;
                if (!pixels || pixels > MAX_PIXELS) {
                    throw new Error('Invalid HEVC picture dimensions');
                }
                if (this.#gpu) {
                    if (data.byteLength !== HEADER) throw new Error('Invalid native HEVC stripe descriptor');
                    const frame = this.#gpuFrame(timestamp, width, height, colorSpace(view));
                    try {
                        this.#outstanding.delete(timestamp);
                        if (status === 'sent') this.#unparsed--;
                        this.#gpuStages++;
                        this.#pump();
                        output(frame);
                    } catch (error) { frame.close(); throw error; }
                    return;
                }
                const shared = data.byteLength === DESCRIPTOR;
                const bytes = shared ? this.#sharedPicture(view, 3 * pixels) : new Uint8Array(data, HEADER);
                if (bytes.byteLength !== 3 * pixels) throw new Error('Invalid HEVC picture dimensions');
                const colors = colorSpace(view);
                // Both paths offer the same short-lived plane views. A custom
                // uploader owns only the returned stripe, never those views.
                let staged;
                try {
                    staged = consumePlanes?.({ timestamp, width, height, colorSpace: colors, planes: [
                        bytes.subarray(0, pixels), bytes.subarray(pixels, 2 * pixels), bytes.subarray(2 * pixels),
                    ] });
                    if (staged != null && (typeof staged.close !== 'function' || staged.timestamp !== timestamp)) {
                        if (typeof staged.close === 'function') staged.close();
                        throw new Error('The HEVC renderer did not synchronously stage the requested stripe');
                    }
                } catch (error) {
                    this.#fail(String(error?.message ?? error), 'staging');
                    return;
                }
                const frame = staged ?? new VideoFrame(bytes, {
                    format: 'I444', codedWidth: width, codedHeight: height, timestamp, colorSpace: colors,
                });
                try {
                    // The upload or VideoFrame constructor has consumed the
                    // planes synchronously. Rendering may happen after ACK.
                    if (shared) {
                        socket.send(new Uint8Array(data, HEADER, 8));
                        this.#sharedFrames++;
                    } else {
                        this.#socketFrames++;
                    }
                    this.#outstanding.delete(timestamp);
                    if (status === 'sent') this.#unparsed--;
                    this.#pump();
                    output(frame);
                }
                catch (error) { frame.close(); throw error; }
            } catch (error) { this.#fail(error.message); }
        };
    }

    #gpuFrame(timestamp, width, height, colors) {
        const frame = Object.freeze({ timestamp, displayWidth: width, displayHeight: height, native: true,
            colorSpace: colors, visibleRect: Object.freeze({x:0, y:0, width, height}), close: () => {
                if (!this.#gpuFrames.delete(frame) || this.state === 'closed') return;
                const bytes = new Uint8Array(10);
                bytes.set([GPU_CONTROL, GPU_RELEASE]);
                new DataView(bytes.buffer).setFloat64(2, timestamp);
                try { this.socket.send(bytes); }
                catch (error) { this.#fail(error.message, 'presentation'); }
            } });
        this.#gpuFrames.add(frame);
        return frame;
    }

    presentGpu(stripes, stride) {
        if (!this.#gpu || !this.#ready || this.state === 'closed' || !stripes.length ||
            stripes.length > this.#gpu.stripes || !Number.isInteger(stride) || stride < 1 || stride > 65535 ||
            this.#gpuCommits - this.#gpuPresented >= MAX_UNACKNOWLEDGED_PRESENTS) return false;
        const bytes = new Uint8Array(5 + stripes.length * 9);
        bytes.set([GPU_CONTROL, GPU_COMMIT, stripes.length]);
        const view = new DataView(bytes.buffer);
        view.setUint16(3, stride);
        let offset = 5;
        for (const { stripe, frame } of stripes) {
            if (!Number.isInteger(stripe) || stripe < 0 || stripe >= this.#gpu.stripes || !this.#gpuFrames.has(frame)) return false;
            view.setUint8(offset, stripe);
            view.setFloat64(offset + 1, frame.timestamp);
            offset += 9;
        }
        this.socket.send(bytes);
        // Commit transfers ownership to the presenter's active layer set.
        // Only abandoned (never committed) frames need a release command.
        for (const {frame} of stripes) this.#gpuFrames.delete(frame);
        this.#gpuCommits++;
        return true;
    }

    placeGpu(rect) {
        if (!this.#gpu || !this.#ready || this.state === 'closed' ||
            (rect && (rect.length < 8 || rect.length > 45 ||
                (rect.length % 4 === 0 ? rect.length > 40 : rect.length < 13 || rect.length % 4 !== 1) ||
                !rect.every(value => Number.isInteger(value) && value >= -2147483648 && value <= 2147483647)))) return false;
        const bytes = new Uint8Array(2 + (rect?.length ?? 0) * 4);
        bytes.set([GPU_CONTROL, GPU_PLACE]);
        const view = new DataView(bytes.buffer);
        rect?.forEach((coordinate, index) => view.setInt32(2 + 4 * index, coordinate));
        try { this.socket.send(bytes); }
        catch (error) { this.#fail(error.message, 'presentation'); return false; }
        return ++this.#gpuPlacements;
    }

    holdGpu() {
        for (const {don} of this.#queued) {
            this.#outstanding.delete(don);
            this.#displayOmitted.delete(don);
        }
        this.#queued.length = 0;
        this.#queuedBytes = 0;
        this.#watchQueue(performance.now(), Infinity);
    }

    #openShared(generation) {
        if (!this.#broker || this.#generation || !RING_GENERATION.test(generation)) throw new Error('Invalid HEVC shared buffer generation');
        this.#generation = generation;
        this.#cancelShared = this.#broker.claim(generation, ring => {
            this.#ring = { ...ring, leases: new Array(ring.slots) };
            this.#ringShape = { slots: ring.slots, slotBytes: ring.slotBytes };
            try { this.socket.send('shared-ready:' + generation); }
            catch (error) { this.#fail(error.message); }
        });
    }

    #sharedPicture(view, byteLength) {
        const ring = this.#ring;
        const slot = view.getUint32(16), lease = view.getUint32(20);
        if (!ring || slot >= ring.slots || !lease || ring.slotBytes !== byteLength) throw new Error('Invalid HEVC shared buffer slot');
        const before = ring.leases[slot];
        if (before !== undefined && ((lease - before - 1) >>> 0) >= 0x7fffffff) throw new Error('Stale HEVC shared buffer lease');
        ring.leases[slot] = lease;
        return new Uint8Array(ring.buffer, slot * ring.slotBytes, ring.slotBytes);
    }

    #queueAge(now) {
        return this.#queued.length ? Math.round(now - this.#queued[0].enqueuedAt) : 0;
    }

    #overload(limit, now) {
        const oldestQueuedAgeMs = this.#queueAge(now);
        this.#lastOverload = { limit, oldestQueuedAgeMs, queuedPictures: this.#queued.length,
            queuedBytes: this.#queuedBytes, socketBufferedBytes: this.socket.bufferedAmount,
            sentPendingPictures: this.#sentPending, sentUnparsed: this.#unparsed };
        const detail = `${this.#queued.length} queued, ${this.#queuedBytes} queued bytes, ` +
            `oldest ${oldestQueuedAgeMs} ms, ${this.#sentPending} sent, ${this.#unparsed} unparsed`;
        return new Error(`Too many HEVC pictures waiting to decode (${limit}: ${detail})`);
    }

    #checkQueue(now) {
        const head = this.#queued[0];
        if (!head) return Infinity;
        this.#maxQueueAge = Math.max(this.#maxQueueAge, this.#queueAge(now));
        const ageDeadline = head.enqueuedAt + MAX_QUEUE_AGE_MS;
        const progressDeadline = this.#ready ?
            Math.max(head.enqueuedAt, this.#lastQueueProgress) + MAX_QUEUE_NO_PROGRESS_MS : Infinity;
        if (now >= ageDeadline) throw this.#overload('compressed queue age', now);
        if (now >= progressDeadline) throw this.#overload('no input progress', now);
        return Math.min(ageDeadline, progressDeadline);
    }

    #watchQueue(now, deadline) {
        if (deadline === this.#queueTimerAt || (deadline > this.#queueTimerAt && deadline !== Infinity)) return;
        clearTimeout(this.#queueTimer);
        this.#queueTimerAt = deadline;
        if (deadline === Infinity) return;
        this.#queueTimer = setTimeout(() => {
            this.#queueTimerAt = Infinity;
            try { this.#pump(); }
            catch (error) { this.#fail(error.message); }
        }, Math.max(1, Math.ceil(deadline - now)));
    }

    #pump(now = performance.now()) {
        const socket = this.socket;
        if (socket.readyState !== WebSocket.OPEN && socket.readyState !== WebSocket.CONNECTING) {
            throw new Error('The HEVC bridge is closed');
        }
        this.#checkQueue(now);
        if (this.#ready) {
            // Keep FIFO order and give slot ACKs room on the same socket.
            while (this.#unparsed < MAX_UNPARSED && this.#sentPending < MAX_SENT_PENDING && this.#queued.length) {
                const { don, message } = this.#queued.shift();
                this.#queuedBytes -= message.byteLength;
                this.#outstanding.set(don, 'sent');
                this.#unparsed++;
                this.#maxUnparsed = Math.max(this.#unparsed, this.#maxUnparsed);
                this.#lastQueueProgress = now;
                socket.send(message);
            }
            if (this.state === 'draining' && !this.#queued.length && !this.#sentDrain) {
                socket.send('drain');
                this.#sentDrain = true;
            }
        }
        this.#maxQueued = Math.max(this.#maxQueued, this.#queued.length);
        this.#maxQueuedBytes = Math.max(this.#maxQueuedBytes, this.#queuedBytes);
        this.#watchQueue(now, this.#checkQueue(now));
    }

    submit({ don, data }) {
        if (this.state !== 'configured') throw new Error('The HEVC decoder is closed');
        if (!Number.isSafeInteger(don) || don < 0 || this.#outstanding.has(don)) throw new Error('Invalid HEVC decode timestamp');
        if (!(data instanceof Uint8Array) || !data.length || data.byteLength > MAX_ACCESS_UNIT) throw new Error('Invalid HEVC access unit');
        const now = performance.now();
        const length = 8 + data.byteLength;
        if (this.#sentPending >= MAX_SENT_PENDING && !this.#unparsed) throw this.#overload('decoder output limit', now);
        if (this.#queued.length >= MAX_QUEUED) throw this.#overload('compressed queue count', now);
        if (this.#queuedBytes + this.socket.bufferedAmount + length > MAX_QUEUED_BYTES) {
            throw this.#overload('compressed queue bytes', now);
        }
        const message = new Uint8Array(length);
        new DataView(message.buffer).setFloat64(0, don);
        message.set(data, 8);
        this.#outstanding.set(don, 'queued');
        this.#queued.push({ don, message, enqueuedAt: now });
        this.#queuedBytes += message.byteLength;
        this.#pump(now);
    }

    // The desktop decoder keeps the prediction chain intact but omits pixel
    // transfer for these inputs. Only the compressed FIFO is mutable here.
    omitDisplay(dons) {
        const requested = new Set(dons), marked = new Set();
        for (const { don, message } of this.#queued) {
            if (!requested.has(don) || this.#displayOmitted.has(don)) continue;
            new DataView(message.buffer).setFloat64(0, -(don + 1));
            this.#displayOmitted.add(don);
            marked.add(don);
        }
        return marked;
    }

    drain() {
        if (this.state !== 'configured') return Promise.reject(new Error('The HEVC decoder is closed'));
        this.state = 'draining';
        return new Promise((resolve, reject) => {
            this.#onDrained = { resolve, reject };
            try { this.#pump(); }
            catch (error) { this.#fail(error.message); }
        });
    }

    close() {
        if (this.state === 'closed') return;
        this.state = 'closed';
        clearTimeout(this.#queueTimer);
        this.#onDrained?.reject(new Error('The HEVC bridge closed before drain completed'));
        this.#onDrained = undefined;
        this.#queued.length = 0;
        this.#queuedBytes = 0;
        this.#outstanding.clear();
        this.#displayOmitted.clear();
        this.#unparsed = 0;
        this.#cancelShared?.();
        if (this.#ring) this.#broker.release(this.#ring.buffer);
        this.#ring = undefined;
        this.socket.onmessage = this.socket.onerror = this.socket.onclose = null;
        this.socket.close();
    }
}
