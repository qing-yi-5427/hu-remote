// Run the unmodified v0.3.5 tests and record packet inputs, callbacks, counters
// and time boundaries. The Rust oracle test replays these operations without
// Node in the application or any real credentials, media or network traffic.
import { openSync, writeSync, closeSync } from 'node:fs';
import { VideoAssembler } from '../../../vendor/viewer/ard/hp/rtp-video.js';
import { AudioReorder } from '../../../vendor/viewer/ard/hp/rtp-audio.js';

const fd = openSync(process.argv[2], 'w');
const ids = new Map();
let batch = '';
function record(...fields) {
    batch += fields.join(' ') + '\n';
    if (batch.length >= 65536) flush();
}
function flush() {
    if (batch.length) writeSync(fd, batch);
    batch = '';
}
const hex = data => data?.length ? Buffer.from(data).toString('hex') : '-';
function videoId(asm) {
    if (ids.has(asm)) return ids.get(asm);
    const id = ids.size;
    ids.set(asm, id);
    record('video', id, asm.codec, asm._baseSsrc, asm._stripes,
        +asm._allowResync, +asm._preferAvcIdr, asm._stallMs);
    const picture = asm._onPicture, stall = asm._onStall;
    asm._onPicture = p => {
        record('picture', id, p.don, p.stripe, p.frame, +p.key, hex(p.data), p.firstAt ?? '-');
        picture(p);
    };
    asm._onStall = s => {
        record('stall', id, s.expectedDon ?? '-', s.buffered);
        stall(s);
    };
    return id;
}
const { push, tick, blocksSparse } = VideoAssembler.prototype;
VideoAssembler.prototype.push = function(p, now) {
    const id = videoId(this);
    // JS-only negative/undefined/out-of-range fields cannot occur at the
    // fixed-width wire boundary. Record and disclose exclusions explicitly.
    if (!Number.isInteger(p.seq) || p.seq < 0 || p.seq > 65535 ||
        !Number.isInteger(p.ssrc) || !p.payload || !p.extension) {
        record('nonwire', id, !Number.isInteger(p.ssrc) || !p.extension ? 'ignored' : 'malformed');
    } else {
        record('push', id, now, p.ssrc, p.seq, hex(p.extension), hex(p.payload));
    }
    push.call(this, p, now);
};
VideoAssembler.prototype.tick = function(now) {
    record('tick', videoId(this), now);
    tick.call(this, now);
};
VideoAssembler.prototype.blocksSparse = function(frame, future = false) {
    const answer = blocksSparse.call(this, frame, future);
    record('blocks', videoId(this), frame, +future, +answer);
    return answer;
};
const audioPush = AudioReorder.prototype.push, reset = AudioReorder.prototype.reset;
AudioReorder.prototype.push = function(p) {
    if (!ids.has(this)) {
        const id = ids.size;
        ids.set(this, id);
        record('audio', id, this._depth);
        const frame = this._onFrame;
        this._onFrame = f => {
            record('frame', id, f.seq, f.timestamp, f.lost, hex(f.data));
            frame(f);
        };
    }
    record('audio_push', ids.get(this), p.seq, p.timestamp, hex(p.payload));
    audioPush.call(this, p);
};
AudioReorder.prototype.reset = function() {
    if (ids.has(this)) record('reset', ids.get(this));
    reset.call(this);
};

process.once('exit', () => {
    for (const [obj, id] of ids) {
        const s = obj.stats;
        if (obj instanceof VideoAssembler) {
            record('video_stats', id, s.packets, s.ignored, s.malformed,
                s.duplicates, s.pictures, s.discarded, s.skipped, obj.diag.buffered);
        } else {
            record('audio_stats', id, s.packets, s.late, s.duplicates, s.lost);
        }
    }
    flush();
    closeSync(fd);
});
await import('../../../vendor/viewer/ard/tests/test.hp-rtp-video.js');
await import('../../../vendor/viewer/ard/tests/test.hp-audio.js');
