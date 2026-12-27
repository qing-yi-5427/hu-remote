/*
 * noVNC-ARD: High Performance video, RTP packets → HEVC pictures
 *
 * The server sends one HEVC bitstream over several RTP streams, one for each
 * stripe of the screen (SSRC = base + stripe). Payloads follow RFC 7798 with
 * one difference: a 16-bit decoding order number (DON) follows the payload
 * header of every packet. There is one DON for each picture, counted across
 * all streams, and the header extension gives the picture's packet count.
 *
 * The assembler collects the packets of each picture in any arrival order,
 * rebuilds its NAL units and emits the pictures strictly in DON order,
 * starting at the first key picture. Nothing is retransmitted. A picture that
 * stays missing no longer ends the stream: when emission would stall, the
 * assembler resyncs forward to a complete random-access picture, dropping
 * the gap. If none is buffered, onStall fires and emission stops.
 *
 * Payloads are kept by reference until their picture is emitted or dropped.
 */

import { seqDelta, extendSeq } from './seq.js';
import { parseAvcPayload, avcParameterPacket, avcParameterUnits } from './h264.js';

const MAX_BYTES = 64 * 1024 * 1024;

const MAX_BUFFERED = 512;       // pictures collecting or waiting; more means the stream is lost
const INCOMPLETE_IDLE_MS = 1000;
const AVC_START_REORDER_MS = 40;

const TYPE_AGGREGATION = 48;
const TYPE_FRAGMENT = 49;

function nalType(byte0) {
    return (byte0 >> 1) & 0x3f;
}

// Read first_mb_in_slice and slice_type from the AVC RBSP prefix. The
// slice header can cross an RTP fragment or include an emulation byte.
function avcSliceType(chunks) {
    const prefix = [];
    let header = true;
    let zeros = 0;
    collect: for (const chunk of chunks) {
        for (const byte of chunk) {
            if (header) { header = false; continue; }
            if (zeros === 2 && byte === 3) { zeros = 0; continue; }
            prefix.push(byte);
            if (prefix.length === 9) break collect;
            zeros = byte === 0 ? zeros + 1 : 0;
        }
    }
    let bit = 0;
    const readBit = () => {
        if (bit >= prefix.length * 8) return null;
        const value = (prefix[bit >> 3] >> (7 - (bit & 7))) & 1;
        bit++;
        return value;
    };
    const unsignedGolomb = () => {
        let length = 0;
        let marker;
        while ((marker = readBit()) === 0) {
            if (++length > 31) return null;
        }
        if (marker === null) return null;
        let value = 1;
        for (let i = 0; i < length; i++) {
            const next = readBit();
            if (next === null) return null;
            value = value * 2 + next;
        }
        return value - 1;
    };
    if (unsignedGolomb() === null) return null;
    return unsignedGolomb();
}

// Split one RTP payload. Returns null when it is malformed, otherwise its DON
// and either `units` (whole NAL units, each a list of byte chunks) or
// `fragment` (the payload of one piece of a NAL unit).
function parsePayload(p) {
    if (!(p instanceof Uint8Array) || p.length < 4) return null;
    const type = nalType(p[0]);

    if (type < TYPE_AGGREGATION) {
        // NAL header, DON, rest of the unit
        return { don: (p[2] << 8) | p[3], units: [[p.subarray(0, 2), p.subarray(4)]] };
    }

    if (type === TYPE_AGGREGATION) {
        // payload header, DON, then { size, unit } repeated
        const units = [];
        let o = 4;
        while (o < p.length) {
            if (o + 2 > p.length) return null;
            const size = (p[o] << 8) | p[o + 1];
            o += 2;
            if (size < 2 || o + size > p.length) return null;
            units.push([p.subarray(o, o + size)]);
            o += size;
        }
        if (units.length === 0) return null;
        return { don: (p[2] << 8) | p[3], units };
    }

    if (type === TYPE_FRAGMENT) {
        // payload header, fragment header, DON, fragment data
        if (p.length < 5) return null;
        return { don: (p[3] << 8) | p[4], fragment: p };
    }

    return null;
}

// The parts of one picture, ordered by sequence number. A picture is far
// shorter than half the sequence space, so distances from any one of its
// packets order it correctly across the 65535 → 0 wrap.
function inSequenceOrder(parts) {
    const first = parts.keys().next().value;
    let previous = 0;
    for (const seq of parts.keys()) {
        const distance = seqDelta(seq, first);
        if (distance < previous) {
            const ordered = [...parts.keys()].sort((a, b) => seqDelta(a, first) - seqDelta(b, first));
            return ordered.map(key => parts.get(key));
        }
        previous = distance;
    }
    return parts.values();
}

// Join the ordered parts of a picture into Annex B. Returns null when the
// fragments do not form whole NAL units.
function assemble(parts, avc, nativeHevc, avcPrefix = 0) {
    const units = [];
    let open = null;            // fragmented unit being rebuilt: { type, chunks }

    for (const part of parts) {
        const p = part.fragment;
        if (!p) {
            if (open) return null;
            for (const unit of part.units) units.push(unit);
            continue;
        }

        const fu = avc ? p[1] : p[2];
        const type = fu & (avc ? 31 : 63);
        if (fu & 0x80) {
            // Start: the unit's own header is the payload header with the type replaced
            if (open) return null;
            open = { type, chunks: [avc ? Uint8Array.of((p[0] & 0xe0) | type) : Uint8Array.of((p[0] & 0x81) | (type << 1), p[1])] };
        } else if (!open || open.type !== type) {
            return null;
        }
        open.chunks.push(p.subarray(avc ? ((p[0]&31)===29 ? 4 : 2) : 5));
        if (fu & 0x40) {
            units.push(open.chunks);
            open = null;
        }
    }
    if (open || units.length === 0) return null;

    let size = 0;
    let vcl = null;
    let mixedVcl = false;
    let sps = false;
    let pps = false;
    for (const chunks of units) {
        size += 4;
        for (const chunk of chunks) size += chunk.length;
        const type = avc ? chunks[0][0] & 31 : nalType(chunks[0][0]);
        sps ||= avc && type === 7;
        pps ||= avc && type === 8;
        if (avc ? ((type >= 1 && type <= 5) || (type >= 19 && type <= 21)) : type <= 31) {
            vcl ??= type;
            mixedVcl ||= vcl !== type;
        }
        if (size > MAX_BYTES) return null;
    }

    let key = false;
    let randomAccess = false;
    if (!mixedVcl && avc && (vcl === 5 || (vcl === 1 && sps && pps))) {
        // SPS/PPS can accompany a dependent picture. Only genuine intra
        // slices can bootstrap NativeAvc without reference pictures.
        key = units.every(chunks => {
            if ((chunks[0][0] & 31) !== vcl) return true;
            const slice = avcSliceType(chunks);
            return slice === 2 || slice === 7 || (vcl === 5 && (slice === 4 || slice === 9));
        });
        randomAccess = key && vcl === 5;
    } else if (!mixedVcl && !avc && vcl >= 16 && vcl <= 21) {
        key = true;
        // CRA and BLA_W_LP can carry leading RASL pictures. Start those in a
        // fresh decoder, which handles random access and suppresses RASL.
        randomAccess = vcl >= 17 && vcl <= 20;
    }

    // Native sinks may write their local header into this private allocation.
    // Keep AVC whole for WebCodecs ownership transfer on all other routes.
    const prefix = avc ? avcPrefix : nativeHevc ? 8 : 0;
    const data = prefix ? new Uint8Array(new ArrayBuffer(size + prefix), prefix) : new Uint8Array(size);
    let o = 0;
    for (const chunks of units) {
        data[o + 3] = 1;                                // 00 00 00 01
        o += 4;
        for (const chunk of chunks) {
            data.set(chunk, o);
            o += chunk.length;
        }
    }
    return { data, key, randomAccess };
}

export class VideoAssembler {
    // onPicture({ don, stripe, frame, key, data })
    //   don:   DON unwrapped to a growing integer; don & 0xffff is the wire value
    //   data:  the picture's NAL units as Annex B (00 00 00 01 start codes)
    // onStall({ expectedDon, buffered })
    //   expectedDon: the picture that never completed, null if no key picture came
    constructor({ baseSsrc, stripes, onPicture, onStall, onAssemblyProgress, allowResync = true,
                  stallMs = 200, codec = "hevc", nativeHevc = false, preferAvcIdr = false }) {
        this.codec = codec;
        this._preferAvcIdr = preferAvcIdr && stripes > 1;
        this._provisionalDon = null;
        this._nativeHevc = nativeHevc;
        this.avcPrefix = 0; // Room for the native decoder header, set by the local sink.
        this._bytes = 0;
        this._params = new Map();       // stripe and extended RTP sequence → orphan avcC
        this._avcSeq = new Map();       // stripe → highest observed extended RTP sequence
        this._baseSsrc = baseSsrc;
        this._stripes = stripes;
        this._onPicture = onPicture;
        this._onStall = onStall;
        this._onAssemblyProgress = onAssemblyProgress;
        this._allowResync = allowResync;
        this._stallMs = stallMs;

        this._pictures = new Map();     // unwrapped DON → picture collecting or waiting
        this._ref = null;               // first wire DON seen; unwrap reference until the start
        this._first = null;             // DON of the first key picture
        this._next = null;              // next DON to emit; null until the first key picture
        this._stalled = false;
        this._sparseDeferred = false;

        this.stats = {
            packets: 0,         // every push
            ignored: 0,         // foreign SSRC, no extension, older than the start, or after a stall
            malformed: 0,       // unusable payload or header, or a picture that does not fit together
            duplicates: 0,      // packet already held or its picture already emitted
            pictures: 0,        // emitted
            discarded: 0,       // dropped for preceding the first key picture
            skipped: 0,         // dropped by a resync forward past a missing picture
        };
    }

    // A snapshot of where the assembler is, for diagnosing a freeze.
    get diag() {
        return {
            buffered: this._pictures.size, next: this._next,
            stalled: this._stalled, ignored: this.stats.ignored, malformed: this.stats.malformed,
            duplicates: this.stats.duplicates, emitted: this.stats.pictures,
            skipped: this.stats.skipped,
        };
    }

    blocksSparse(frame, includeFuture = false) {
        if (this._stalled) return true;
        if (this._next === null || !this._pictures.size) return false;
        if (includeFuture) {
            this._sparseDeferred = true;
            return true;
        }
        let last = this._next - 1;
        for (const pic of this._pictures.values()) {
            // Decode order can interleave captures. A pending earlier dirty
            // region also prevents a later sparse update from superseding it.
            if (seqDelta(pic.frame, frame) <= 0) {
                this._sparseDeferred = true;
                return true;
            }
            last = Math.max(last, pic.don);
        }
        // A later received DON proves a hole even if no fragment identifies
        // its capture. Every sparse update waits until that hole is located.
        const unknownGap = last - this._next + 1 > this._pictures.size;
        this._sparseDeferred ||= unknownGap;
        return unknownGap;
    }

    // One decrypted RTP packet. The marker bit is not needed: the extension
    // carries the picture's packet count.
    push({ ssrc, seq, extension, payload }, nowMs) {
        this.stats.packets++;
        if (this._stalled) {
            this.stats.ignored++;
            return;
        }
        const next = this._next, buffered = this._pictures.size;
        this._collect(ssrc, seq, extension, payload, nowMs);
        this._checkStall(nowMs);
        if (this._sparseDeferred && !this._stalled && (this._next !== next || this._pictures.size !== buffered)) {
            this._sparseDeferred = false;
            this._onAssemblyProgress?.();
        }
    }

    tick(nowMs) {
        this._checkStall(nowMs);
    }

    _collect(ssrc, seq, extension, payload, nowMs) {
        const stats = this.stats;

        const stripe = (ssrc - this._baseSsrc) >>> 0;
        if (!Number.isInteger(ssrc) || ssrc<0 || ssrc>0xffffffff || stripe >= this._stripes ||
            !(extension instanceof Uint8Array) || extension.length !== 8) {
            stats.ignored++;
            return;
        }
        const count = (extension[4] << 8) | extension[5];
        const frame = (extension[6] << 8) | extension[7];

        const avc = this.codec === 'h264';
        if (!(payload instanceof Uint8Array) || !payload.length || payload.length>65535 || !count || count>8192 || !Number.isInteger(seq) || seq<0 || seq>65535) { stats.malformed++; return; }
        const isParameterPacket = avc && avcParameterPacket(payload);
        const part = isParameterPacket ? avcParameterUnits(payload) : avc ? parseAvcPayload(payload) : parsePayload(payload);
        if (!part) {
            stats.malformed++;
            return;
        }
        part.bytes = payload.length;
        if (avc) {
            const reference = this._avcSeq.get(stripe) ?? seq;
            seq = extendSeq(reference, seq);
            this._avcSeq.set(stripe, Math.max(reference, seq));
        }
        if (isParameterPacket) {
            // The next RTP packet identifies the picture. The avcC envelope
            // can declare a different count from that picture.
            for (const pic of this._pictures.values()) {
                if (!pic.data && pic.stripe === stripe && pic.parts.has(seq + 1) && pic.parts.size < pic.count) {
                    this._add(pic, seq, part, nowMs);
                    return;
                }
            }
            if (this._params.size>=64) this._params.delete(this._params.keys().next().value);
            this._params.set(stripe + ':' + seq, part);
            return;
        }

        const don = this._unwrap(part.don ?? frame);
        if (this._next !== null && don < this._next) {
            // Everything from the start up to _next has been emitted whole
            if (don >= this._first) stats.duplicates++;
            else stats.ignored++;
            return;
        }

        let pic = this._pictures.get(don);
        if (!pic) {
            pic = { don, stripe, frame, count, parts: new Map(), bytes:0, data: null, key: false, doneAt: 0, lastPartAt:nowMs };
            if (this.traceStripes) pic.firstAt = nowMs;
            this._pictures.set(don, pic);
        } else if (pic.stripe !== stripe || pic.count !== count) {
            stats.malformed++;
            return;
        }
        if (avc && this._params.size) {
            const previous = seq - 1;
            const key = stripe + ':' + previous;
            const params = this._params.get(key);
            if (params) {
                this._params.delete(key);
                // Reserve one slot for the actual part before inserting avcC.
                if (!pic.data && !pic.parts.has(seq) && pic.parts.size + 1 < pic.count) {
                    this._add(pic, previous, params, nowMs);
                }
            }
        }
        this._add(pic,seq,part,nowMs);
    }

    _add(pic,seq,part,nowMs) {
        const stats=this.stats;
        if (pic.data || pic.parts.has(seq)) {
            stats.duplicates++;
            return;
        }
        if (pic.parts.size >= pic.count) {
            stats.malformed++;
            return;
        }
        if (this._bytes + part.bytes > MAX_BYTES) {
            this._stalled=true; this._pictures.clear(); this._params.clear(); this._bytes=0;
            this._onStall({expectedDon:this._next, buffered:0}); return;
        }
        pic.bytes+=part.bytes; this._bytes+=part.bytes; pic.lastPartAt=nowMs;
        pic.parts.set(seq, part);
        if (pic.parts.size < pic.count) return;

        const built = assemble(inSequenceOrder(pic.parts), this.codec === 'h264', this._nativeHevc, this.avcPrefix);
        if (!built) {
            // Stays incomplete; emission stops at it like at a missing picture
            stats.malformed++;
            return;
        }
        this._bytes += built.data.length-pic.bytes; pic.bytes=built.data.length; pic.parts.clear();
        pic.data = built.data;
        pic.key = built.key;
        pic.randomAccess = built.randomAccess;
        pic.doneAt = nowMs;

        if (this._next === null && pic.key) {
            // Other stripes can complete before the first stripe's IDR.
            // Starting on their non-IDR intra slice would discard that
            // partially assembled IDR and ignore its remaining packets.
            // Wait at most one short reorder interval, never renewed by
            // later stripes. A complete IDR always starts immediately.
            if (this._preferAvcIdr && this.codec === 'h264' && !pic.randomAccess && pic.stripe !== 0) {
                if (this._provisionalDon === null) {
                    this._provisionalDon = pic.don;
                    this._provisionalUntil = nowMs + AVC_START_REORDER_MS;
                } else {
                    this._provisionalDon = Math.min(this._provisionalDon, pic.don);
                }
                return;
            }
            this._start(pic);
        }
        this._emit();
    }

    // Wire DON → the integer nearest the reference that is congruent to it
    _unwrap(don16) {
        if (this._ref === null) this._ref = don16;
        const ref = this._next === null ? this._ref : this._next;
        return extendSeq(ref, don16);
    }

    // Emission begins at the first complete key picture
    _start(key) {
        this._provisionalDon = null;
        const start = key.don;
        // Only when the key picture precedes the first packet seen across a
        // wrap: move up whole cycles so emitted numbers are never negative
        const shift = start < 0 ? Math.ceil(-start / 0x10000) * 0x10000 : 0;

        const kept = new Map();
        for (const pic of this._pictures.values()) {
            if (pic.don < start) {
                this._bytes-=pic.bytes;
                this.stats.discarded++;
                continue;
            }
            pic.don += shift;
            kept.set(pic.don, pic);
        }
        this._pictures = kept;
        this._first = this._next = start + shift;
    }

    _emit() {
        if (this._next === null) return;
        for (;;) {
            const pic = this._pictures.get(this._next);
            if (!pic || pic.data === null) return;
            this._bytes-=pic.bytes;
            this._pictures.delete(pic.don);
            this._next++;
            this.stats.pictures++;
            this._onPicture({
                don: pic.don, stripe: pic.stripe, frame: pic.frame, key: pic.key, data: pic.data,
                ...(this.traceStripes ? {firstAt:pic.firstAt} : {}),
                ...(this.codec==='h264' ? {codec:'h264'} : {}),
            });
        }
    }

    _checkStall(nowMs) {
        if (this._stalled) return;

        let stall = this._pictures.size > MAX_BUFFERED;
        if (!stall && this._provisionalDon !== null && nowMs >= this._provisionalUntil) {
            this._start(this._pictures.get(this._provisionalDon));
            this._emit();
        }
        if (!stall && this._next !== null) {
            // Complete pictures here are waiting for an earlier DON.
            // An incomplete picture can also be the last update on a static
            // desktop. Give both codecs time to receive its remaining parts.
            for (const pic of this._pictures.values()) {
                const stalled = pic.data === null
                    ? nowMs - pic.lastPartAt > INCOMPLETE_IDLE_MS
                    : nowMs - pic.doneAt > this._stallMs;
                if (stalled) {
                    stall = true;
                    break;
                }
            }
        }
        if (!stall) return;

        // Resume only when the next decode no longer needs the missing
        // reference. Otherwise let the session negotiate a fresh stream.
        if (this._allowResync && this._next !== null && this._resyncToRandomAccess()) return;

        this._stalled = true;
        const buffered = this._pictures.size;
        this._pictures.clear(); this._params.clear(); this._bytes=0;
        this._onStall({ expectedDon: this._next, buffered });
    }

    // Restart at an AVC IDR or HEVC IRAP, discarding the stuck gap before it.
    // Returns true when it resynced, false when no such picture is buffered.
    _resyncToRandomAccess() {
        let keyDon = null;
        for (const pic of this._pictures.values()) {
            if (pic.data !== null && pic.randomAccess && pic.don > this._next &&
                (keyDon === null || pic.don < keyDon)) {
                keyDon = pic.don;
            }
        }
        if (keyDon === null) return false;

        for (const don of this._pictures.keys()) {
            if (don < keyDon) {
                this._bytes-=this._pictures.get(don).bytes;
                this._pictures.delete(don);
                this.stats.skipped++;
            }
        }
        this._next = keyDon;
        this._emit();
        return true;
    }
}
