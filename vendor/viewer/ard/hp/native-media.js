// Desktop local relay media framing. All datagrams passed to the viewer by
// this path have already passed SRTP authentication and replay checks.
export const NATIVE_MEDIA = 'ard-media-native-v2';
const CONFIGURE = 3;
const READY = 4;
const BATCH = 5;
const COMMIT = 6;
const FEEDBACK = 7;
const PICTURE_ACKS = 8;
const ACK_BYTES = 6 + 16;
const MAX_ACKS = 8;
const INITIAL_BUFFER = 8 * 1024 * 1024;

const SHARED_BATCH = 9;
const RELEASE = 10;
// One descriptor covers consecutive pages, with no wrap at the end.
const SLOT_BYTES = 4096;
const SLOTS = 2048;
const RELEASE_COUNT = 8;

// A descriptor replaces only the local WebSocket payload, after the relay
// has authenticated the packets. Never retain a view of a recycled slot.
class SharedBatches {
    static open(socket, generation) {
        const page = globalThis.location, webview = globalThis.chrome?.webview;
        if (!/^[0-9a-f]{32}$/.test(generation) || !globalThis.window?.ipc ||
            page?.protocol !== 'http:' || page.hostname !== '127.0.0.1' ||
            typeof webview?.addEventListener !== 'function' || typeof webview.removeEventListener !== 'function' ||
            typeof webview.releaseBuffer !== 'function') return null;
        const url = new URL('media', page.href);
        url.protocol = 'ws:';
        if (socket.url !== url.href) return null;
        const receiver = new SharedBatches();
        receiver.webview = webview;
        receiver.socket = socket;
        receiver.receive = event => {
            const meta = event.additionalData;
            if (meta?.kind !== 'media-ring' || meta.generation !== generation || !receiver.receive) return;
            receiver.detach();
            try {
                const buffer = event.getBuffer();
                if (!(buffer instanceof ArrayBuffer)) return;
                receiver.buffer = buffer;
                if (meta.slots !== SLOTS || meta.slotBytes !== SLOT_BYTES || buffer.byteLength !== SLOTS * SLOT_BYTES) {
                    receiver.close();
                    return;
                }
                receiver.leases = new Uint32Array(SLOTS);
                receiver.release = new DataView(new ArrayBuffer(1 + RELEASE_COUNT * 8));
                receiver.release.setUint8(0, RELEASE);
                receiver.used = 0;
                socket.send('media-ready:' + generation);
            } catch (_) { receiver.close(); }
        };
        try {
            webview.addEventListener('sharedbufferreceived', receiver.receive);
            socket.send('media-open:' + generation);
            return receiver;
        } catch (_) {
            receiver.close();
            return null;
        }
    }

    copy(bytes) {
        if (!this.buffer || bytes.length !== 13) return null;
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        const slot = view.getUint32(1), lease = view.getUint32(5), length = view.getUint32(9);
        if (slot >= SLOTS || !lease || length < 5 || length > 65_536 ||
            length > (SLOTS - slot) * SLOT_BYTES) return null;
        const previous = this.leases[slot];
        if (previous && ((lease - previous - 1) >>> 0) >= 0x7fffffff) return null;
        const data = new Uint8Array(this.buffer, slot * SLOT_BYTES, length).slice();
        this.leases[slot] = lease;
        this.release.setUint32(1 + this.used * 8, slot);
        this.release.setUint32(5 + this.used * 8, lease);
        if (++this.used === RELEASE_COUNT) {
            this.used = 0;
            try { this.socket.send(this.release.buffer); }
            catch (_) { /* The local socket owns recovery. */ }
        }
        return data[0] === BATCH ? data : null;
    }

    detach() {
        if (!this.receive) return;
        const listener = this.receive;
        this.receive = null;
        try { this.webview.removeEventListener('sharedbufferreceived', listener); }
        catch (_) { /* A closing page may have released the listener. */ }
    }

    close() {
        this.detach();
        if (!this.buffer) return;
        try { this.webview.releaseBuffer(this.buffer); }
        catch (_) { /* Already released by the closing document. */ }
        this.buffer = null;
    }
}

export class NativeMedia {
    constructor(socket) {
        this._socket = socket;
        this._active = 0;
        this._reading = 0;
        this._ackCount = 0;
        this._next = 0;
        this._staged = null;
        this.rejected = 0;
    }

    prepare(secrets) {
        if (this._staged) throw new Error('Media key exchange already pending');
        this._flushAcks();
        const epoch = ++this._next;
        const call = new Uint8Array(189);
        const view = new DataView(call.buffer);
        call[0] = CONFIGURE;
        view.setUint32(1, epoch);
        call.set(secrets.audioKeys.subarray(46, 92), 5);
        call.set(secrets.videoKeys.subarray(46, 92), 51);
        call.set(secrets.audioKeys.subarray(0, 46), 97);
        call.set(secrets.videoKeys.subarray(0, 46), 143);
        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                this._staged = null;
                reject(new Error('Desktop media relay did not acknowledge session keys'));
            }, 2000);
            this._staged = { epoch, ready: false, packets: [], size: 0, timer, resolve, reject };
            try { this._socket.send(call); }
            catch (error) { this.abandon(error); }
            finally { call.fill(0); }
        });
    }

    // Same ordered loopback socket as the epoch switch. The native relay
    // authenticates and encrypts the report before sending it to the Mac.
    feedback(channel, plain) {
        if (!this._active) return false;
        // Each picture still has its own authenticated RTCP datagram. Join
        // only the local writes already due in this synchronous callback.
        if (this._reading && channel === 1 && plain.length === 16 &&
            plain[0] === 0x80 && plain[1] === 204 && !plain[2] && plain[3] === 3 &&
            !plain[8] && !plain[9] && !plain[10] && plain[11] === 5) {
            if (!this._acks) {
                this._acks = new Uint8Array(1 + MAX_ACKS * ACK_BYTES);
                this._acks[0] = PICTURE_ACKS;
                this._ackView = new DataView(this._acks.buffer);
            }
            const offset = 1 + this._ackCount * ACK_BYTES;
            this._acks[offset] = FEEDBACK;
            this._ackView.setUint32(offset + 1, this._active);
            this._acks[offset + 5] = channel;
            this._acks.set(plain, offset + 6);
            if (++this._ackCount === MAX_ACKS) this._flushAcks();
            return true;
        }
        this._flushAcks();
        const call = new Uint8Array(6 + plain.length);
        call[0] = FEEDBACK;
        new DataView(call.buffer).setUint32(1, this._active);
        call[5] = channel;
        call.set(plain, 6);
        this._socket.send(call);
        return true;
    }

    _flushAcks() {
        const count = this._ackCount;
        if (!count) return;
        this._ackCount = 0;
        // send() copies synchronously. A single report keeps its old shape.
        this._socket.send(this._acks.subarray(count === 1 ? 1 : 0, 1 + count * ACK_BYTES));
    }

    activate(deliver) {
        const staged = this._staged;
        if (!staged?.ready) throw new Error('Desktop media relay has no negotiated stream');
        this._flushAcks();
        const call = new Uint8Array(5);
        call[0] = COMMIT;
        new DataView(call.buffer).setUint32(1, staged.epoch);
        this._socket.send(call);
        this._active = staged.epoch;
        this._staged = null;
        for (const [channel, packet] of staged.packets) deliver(channel, packet);
    }

    abandon(error = new Error('Desktop media negotiation cancelled')) {
        const staged = this._staged;
        this._staged = null;
        if (!staged) return;
        clearTimeout(staged.timer);
        if (!staged.ready) staged.reject(error);
    }

    releaseShared() {
        this._shared?.close();
        this._shared = null;
    }

    read(data, deliver) {
        if (typeof data === 'string') {
            if (!this._shared && data.startsWith('media-ring:')) {
                this._shared = SharedBatches.open(this._socket, data.slice(11));
            }
            return;
        }
        let bytes = new Uint8Array(data);
        if (bytes[0] === SHARED_BATCH) {
            bytes = this._shared?.copy(bytes);
            if (!bytes) return;
        }
        if (bytes.length < 5 || bytes.length > 65_536) return;
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        if (bytes[0] === READY && bytes.length === 5) {
            const staged = this._staged;
            if (staged && view.getUint32(1) === staged.epoch && !staged.ready) {
                clearTimeout(staged.timer);
                staged.ready = true;
                staged.resolve();
            }
            return;
        }
        if (bytes[0] !== BATCH) return;
        this.rejected = view.getUint32(1);
        this._reading++;
        try {
            this._deliverBatch(bytes, view, deliver);
        } finally {
            if (--this._reading === 0) {
                try { this._flushAcks(); }
                catch (_) { /* The socket close handler owns recovery. */ }
            }
        }
    }

    _deliverBatch(bytes, view, deliver) {
        for (let cursor = 5; cursor < bytes.length;) {
            if (cursor + 7 > bytes.length) return;
            const epoch = view.getUint32(cursor);
            const channel = bytes[cursor + 4];
            const end = cursor + 7 + view.getUint16(cursor + 5);
            if (end > bytes.length || channel > 1) return;
            const packet = bytes.subarray(cursor + 7, end);
            if (epoch === this._active) {
                deliver(channel, packet);
            } else if (this._staged?.epoch === epoch && this._staged.size + packet.length <= INITIAL_BUFFER) {
                this._staged.packets.push([channel, packet]);
                this._staged.size += packet.length;
            }
            cursor = end;
        }
    }
}

export function readPlainRtp(packet) {
    if (packet.length < 12 || packet[0] >> 6 !== 2) return null;
    const view = new DataView(packet.buffer, packet.byteOffset, packet.byteLength);
    const header = 12 + 4 * (packet[0] & 15);
    let payload = header;
    if (packet[0] & 16) {
        if (header + 4 > packet.length) return null;
        payload += 4 + 4 * view.getUint16(header + 2);
    }
    const padded = (packet[0] & 32) !== 0;
    const padding = padded ? packet[packet.length - 1] : 0;
    const end = packet.length - padding;
    if ((padded && !padding) || payload > end) return null;
    return {
        seq: view.getUint16(2),
        timestamp: view.getUint32(4),
        ssrc: view.getUint32(8),
        marker: Boolean(packet[1] & 128),
        payloadType: packet[1] & 127,
        header: packet.subarray(0, header),
        extension: packet.subarray(header, payload),
        payload: packet.subarray(payload, end),
    };
}
