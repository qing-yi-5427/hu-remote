/*
 * High Performance mode — counters that wrap at 16 bits.
 *
 * RTP sequence numbers and the decoding order numbers of the video
 * (ARD protocol spec, Section 14.10) are sent as 16 bits and start again
 * at 0 after 65535. Two values are compared by the shorter way round.
 *
 * SRTP has its own, slightly different rule for the same counter (the
 * rollover counter of RFC 3711, which never goes below 0); srtp.js follows
 * the RFC's wording and does not use this.
 */

const MOD = 0x10000;
const HALF = 0x8000;

// How far `to` is ahead of `from`, from -32768 to 32767. Either may be a
// 16-bit value or an already extended one.
export function seqDelta(to, from) {
    return ((to - from) % MOD + MOD + HALF) % MOD - HALF;
}

// The value nearest `reference` that the 16-bit `seq` can stand for.
// `reference` is an extended value: any integer.
export function extendSeq(reference, seq) {
    return reference + seqDelta(seq, reference);
}

// Each stripe has its own RTP sequence and clock. The media authentication
// replay window is smaller than this ring. Do not allocate per packet.
const HISTORY = 2048;
export class Reception {
    constructor(ticksPerMs) {
        this._rate = ticksPerMs;
        this._seen = new Float64Array(HISTORY).fill(-1);
        this.highest = null;
        this._received = this._priorReceived = this._priorExpected = 0;
        this._jitter = this._reordered = this._duplicates = this._expired = 0;
    }

    // True on a gap or reordering. Repaired holes reduce cumulative loss,
    // even if the original gap appeared in an earlier receiver report.
    update({seq, timestamp}, now) {
        if (this.highest === null) this.highest = this._base = seq;
        const n = extendSeq(this.highest, seq);
        if (n < this._base || n <= this.highest - HISTORY) {
            this._expired++;
            return true;
        }
        const slot = n & (HISTORY - 1);
        if (this._seen[slot] === n) {
            this._duplicates++;
            return false;
        }
        this._seen[slot] = n;
        this._received++;
        const gap = n - this.highest;
        if (gap < 0) this._reordered++;
        else this.highest = n;
        if (Number.isInteger(timestamp)) {
            if (this._timestamp !== undefined) {
                const delta = (timestamp - this._timestamp) | 0;
                const deviation = Math.abs((now - this._arrival) * this._rate - delta);
                this._jitter += (deviation - this._jitter) / 16;
            }
            this._timestamp = timestamp;
            this._arrival = now;
        }
        return gap < 0 || gap > 1;
    }

    report(now) {
        if (this.highest === null) return null;
        const expected = this.highest - this._base + 1;
        const interval = expected - this._priorExpected;
        const received = this._received - this._priorReceived;
        this._priorExpected = expected;
        this._priorReceived = this._received;
        const lost = Math.max(0, interval - received);
        const sr = this.senderReport;
        return {
            highestSeq: this.highest >>> 0,
            cumulativeLost: Math.min(0x7fffff, expected - this._received),
            fractionLost: interval ? Math.min(255, Math.floor(256 * lost / interval)) : 0,
            jitter: Math.round(this._jitter),
            lsr: sr?.middle ?? 0,
            dlsr: sr ? Math.round((now - sr.at) * 65.536) : 0,
            stats: {
                received, lost, missing: expected - this._received,
                reordered: this._reordered, duplicates: this._duplicates, expired: this._expired,
                jitterMs: Math.round(this._jitter * 100 / this._rate) / 100,
            },
        };
    }
}
