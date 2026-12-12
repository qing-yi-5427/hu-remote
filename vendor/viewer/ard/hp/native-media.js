// Desktop local relay media framing. All datagrams passed to the viewer by
// this path have already passed SRTP authentication and replay checks.
export const NATIVE_MEDIA = 'ard-media-native-v2';
const CONFIGURE = 3;
const READY = 4;
const BATCH = 5;
const COMMIT = 6;
const FEEDBACK = 7;
const INITIAL_BUFFER = 8 * 1024 * 1024;

export class NativeMedia {
    constructor(socket) {
        this._socket = socket;
        this._active = 0;
        this._next = 0;
        this._staged = null;
        this.rejected = 0;
    }

    prepare(secrets) {
        if (this._staged) throw new Error('Media key exchange already pending');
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
        const call = new Uint8Array(6 + plain.length);
        call[0] = FEEDBACK;
        new DataView(call.buffer).setUint32(1, this._active);
        call[5] = channel;
        call.set(plain, 6);
        this._socket.send(call);
        return true;
    }

    activate(deliver) {
        const staged = this._staged;
        if (!staged?.ready) throw new Error('Desktop media relay has no negotiated stream');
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

    read(data, deliver) {
        const bytes = new Uint8Array(data);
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
