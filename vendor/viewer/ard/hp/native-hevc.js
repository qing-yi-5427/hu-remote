/* The packaged viewer's local NVDEC bridge returns planar 8-bit Y, Cb and Cr. */

const MAX_PENDING = 64;
const MAX_PENDING_BYTES = 16 * 1024 * 1024;
const MAX_ACCESS_UNIT = 8 * 1024 * 1024 - 8;
const MAX_PIXELS = 8_388_608;
const HEADER = 16;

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
    #outstanding = new Set();
    #inFlight = new Set();
    #onDrained;
    #fail;
    #ready = false;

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
    get processingQueueSize() { return this.#inFlight.size; }

    constructor(output, skipped, fail) {
        const url = localUrl();
        if (!url) throw new Error('The HEVC bridge is unavailable');
        this.state = 'configured';
        const socket = this.socket = new WebSocket(url);
        socket.binaryType = 'arraybuffer';
        this.#fail = reason => {
            if (this.state === 'closed' || this.state === 'drained') return;
            this.close();
            fail(reason);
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
                    for (const message of this.#queued) socket.send(message);
                    this.#queued.length = 0;
                    return;
                }
                if (data === 'unavailable') throw new Error('The HEVC device is unavailable');
                if (!this.#ready) throw new Error('The HEVC bridge has not initialized');
                if (data === 'drained') {
                    if (this.state !== 'draining' || this.decodeQueueSize) throw new Error('Unexpected HEVC drain response');
                    this.state = 'drained';
                    this.#onDrained.resolve();
                    this.#onDrained = undefined;
                    return;
                }
                if (!(data instanceof ArrayBuffer) || data.byteLength < 8) throw new Error('Invalid HEVC response');
                const view = new DataView(data);
                const timestamp = view.getFloat64(0);
                if (!this.#outstanding.has(timestamp)) throw new Error('Unknown HEVC decode timestamp');
                if (data.byteLength === 9) {
                    if (view.getUint8(8) || !this.#inFlight.delete(timestamp)) throw new Error('Invalid HEVC buffer acknowledgement');
                    return;
                }
                this.#outstanding.delete(timestamp);
                this.#inFlight.delete(timestamp);
                if (data.byteLength === 8) {
                    skipped(timestamp);
                    return;
                }
                if (data.byteLength < HEADER) throw new Error('Incomplete HEVC picture header');
                const width = view.getUint16(8), height = view.getUint16(10);
                const pixels = width * height;
                if (!pixels || pixels > MAX_PIXELS || data.byteLength !== HEADER + 3 * pixels) {
                    throw new Error('Invalid HEVC picture dimensions');
                }
                const frame = new VideoFrame(new Uint8Array(data, HEADER), {
                    format: 'I444', codedWidth: width, codedHeight: height, timestamp, colorSpace: colorSpace(view),
                });
                try { output(frame); }
                catch (error) { frame.close(); throw error; }
            } catch (error) { this.#fail(error.message); }
        };
    }

    #send(message) {
        const socket = this.socket;
        if (socket.readyState === WebSocket.OPEN && this.#ready) socket.send(message);
        else if (socket.readyState === WebSocket.CONNECTING || socket.readyState === WebSocket.OPEN) this.#queued.push(message);
        else throw new Error('The HEVC bridge is closed');
    }

    submit({ don, data }) {
        if (this.state !== 'configured') throw new Error('The HEVC decoder is closed');
        if (!Number.isSafeInteger(don) || don < 0 || this.#outstanding.has(don)) throw new Error('Invalid HEVC decode timestamp');
        if (!(data instanceof Uint8Array) || !data.length || data.byteLength > MAX_ACCESS_UNIT) throw new Error('Invalid HEVC access unit');
        const queuedBytes = this.#queued.reduce((sum, item) => sum + item.byteLength, 0);
        if (this.decodeQueueSize >= MAX_PENDING || queuedBytes + this.socket.bufferedAmount + data.byteLength > MAX_PENDING_BYTES) {
            throw new Error('Too many HEVC pictures waiting to decode');
        }
        const message = new Uint8Array(8 + data.byteLength);
        new DataView(message.buffer).setFloat64(0, don);
        message.set(data, 8);
        this.#outstanding.add(don);
        this.#inFlight.add(don);
        this.#send(message);
    }

    drain() {
        if (this.state !== 'configured') return Promise.reject(new Error('The HEVC decoder is closed'));
        this.state = 'draining';
        return new Promise((resolve, reject) => {
            this.#onDrained = { resolve, reject };
            try { this.#send('drain'); }
            catch (error) { this.#fail(error.message); }
        });
    }

    close() {
        if (this.state === 'closed') return;
        this.state = 'closed';
        this.#onDrained?.reject(new Error('The HEVC bridge closed before drain completed'));
        this.#onDrained = undefined;
        this.#queued.length = 0;
        this.#outstanding.clear();
        this.#inFlight.clear();
        this.socket.onmessage = this.socket.onerror = this.socket.onclose = null;
        this.socket.close();
    }
}
