/* The packaged viewer's local NVDEC bridge returns planar 8-bit Y, Cb and Cr. */

const MAX_PENDING = 64;
const MAX_UNPARSED = 4;
const MAX_PENDING_BYTES = 16 * 1024 * 1024;
const MAX_ACCESS_UNIT = 8 * 1024 * 1024 - 8;
const MAX_PIXELS = 8_388_608;
const HEADER = 16;
const DESCRIPTOR = 24;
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
    #outstanding = new Map();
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

    static supportsSharedBuffers() { return !!localUrl() && !!sharedWebview(); }

    // Opening CUDA and its parser takes time even before the first video
    // packet. Do that while the virtual screen is negotiating its mode.
    static async prepare() {
        const url = localUrl();
        if (!url) return null;
        if (sharedWebview()) url.search = '?shared=1';
        let socket;
        try { socket = new WebSocket(url); } catch (_) { return null; }
        return await new Promise(resolve => {
            const finish = ok => {
                clearTimeout(timer);
                socket.onmessage = socket.onerror = socket.onclose = null;
                if (!ok) socket.close();
                resolve(ok ? socket : null);
            };
            const timer = setTimeout(() => finish(false), 1200);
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
    get transportStats() {
        return { sharedFrames: this.#sharedFrames, socketFrames: this.#socketFrames,
            sharedSlots: this.#ringShape?.slots ?? 0, sharedSlotBytes: this.#ringShape?.slotBytes ?? 0,
            maxSentUnparsed: this.#maxUnparsed };
    }

    constructor(output, skipped, fail, consumePlanes, preparedSocket) {
        const url = localUrl();
        if (!url) throw new Error('The HEVC bridge is unavailable');
        this.#broker = sharedBroker();
        if (this.#broker) url.search = '?shared=1';
        this.state = 'configured';
        const warm = Boolean(preparedSocket && preparedSocket.readyState === WebSocket.OPEN);
        if (preparedSocket && !warm) preparedSocket.close();
        this.#ready = warm;
        const socket = this.socket = warm ? preparedSocket : new WebSocket(url);
        socket.binaryType = 'arraybuffer';
        this.#fail = (reason, source = 'decoder') => {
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
                    this.#pump();
                    return;
                }
                if (data === 'unavailable') throw new Error('The HEVC device is unavailable');
                if (!this.#ready) throw new Error('The HEVC bridge has not initialized');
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
                    if (view.getUint8(8) || status !== 'sent') throw new Error('Invalid HEVC buffer acknowledgement');
                    this.#unparsed--;
                    this.#outstanding.set(timestamp, 'parsed');
                    this.#pump();
                    return;
                }
                if (data.byteLength === 8) {
                    this.#outstanding.delete(timestamp);
                    if (status === 'sent') this.#unparsed--;
                    this.#pump();
                    skipped(timestamp);
                    return;
                }
                if (data.byteLength < HEADER) throw new Error('Incomplete HEVC picture header');
                const width = view.getUint16(8), height = view.getUint16(10);
                const pixels = width * height;
                if (!pixels || pixels > MAX_PIXELS) {
                    throw new Error('Invalid HEVC picture dimensions');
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

    #pump() {
        const socket = this.socket;
        if (socket.readyState !== WebSocket.OPEN && socket.readyState !== WebSocket.CONNECTING) {
            throw new Error('The HEVC bridge is closed');
        }
        if (!this.#ready) return;
        // Media stays FIFO. Bound sent-but-unparsed input independently of
        // the existing total cap so incoming slot ACKs can reach the relay.
        while (this.#unparsed < MAX_UNPARSED && this.#queued.length) {
            const { don, message } = this.#queued.shift();
            this.#queuedBytes -= message.byteLength;
            this.#outstanding.set(don, 'sent');
            this.#unparsed++;
            this.#maxUnparsed = Math.max(this.#unparsed, this.#maxUnparsed);
            socket.send(message);
        }
        if (this.state === 'draining' && !this.#queued.length && !this.#sentDrain) {
            socket.send('drain');
            this.#sentDrain = true;
        }
    }

    submit({ don, data }) {
        if (this.state !== 'configured') throw new Error('The HEVC decoder is closed');
        if (!Number.isSafeInteger(don) || don < 0 || this.#outstanding.has(don)) throw new Error('Invalid HEVC decode timestamp');
        if (!(data instanceof Uint8Array) || !data.length || data.byteLength > MAX_ACCESS_UNIT) throw new Error('Invalid HEVC access unit');
        const length = 8 + data.byteLength;
        if (this.#queuedBytes + this.socket.bufferedAmount + length > MAX_PENDING_BYTES ||
            this.decodeQueueSize >= MAX_PENDING) {
            throw new Error('Too many HEVC pictures waiting to decode');
        }
        const message = new Uint8Array(length);
        new DataView(message.buffer).setFloat64(0, don);
        message.set(data, 8);
        this.#outstanding.set(don, 'queued');
        this.#queued.push({ don, message });
        this.#queuedBytes += message.byteLength;
        this.#pump();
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
        this.#onDrained?.reject(new Error('The HEVC bridge closed before drain completed'));
        this.#onDrained = undefined;
        this.#queued.length = 0;
        this.#queuedBytes = 0;
        this.#outstanding.clear();
        this.#unparsed = 0;
        this.#cancelShared?.();
        if (this.#ring) this.#broker.release(this.#ring.buffer);
        this.#ring = undefined;
        this.socket.onmessage = this.socket.onerror = this.socket.onclose = null;
        this.socket.close();
    }
}
