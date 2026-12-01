import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { extendSeq } from '../vendor/viewer/ard/hp/seq.js';
import { traceOfficeSink } from './hp_office_stage_trace.js';

class Sink {
    _stripes = 4;
    _latestSource = 65534;
    _sourceOf = new Map();
    _stripeOf = new Map();

    push({frame, stripe, don}) {
        const source = extendSeq(this._latestSource, frame);
        this._latestSource = Math.max(this._latestSource, source);
        this._sourceOf.set(don, source);
        this._stripeOf.set(don, stripe);
        return source;
    }

    _paint({timestamp}) {
        this._sourceOf.delete(timestamp);
        this._stripeOf.delete(timestamp);
        return timestamp;
    }

    _picturePresented(source) {
        return source;
    }
}

class MediaSession {
    video = {ssrc:0xffff_fffe};

    constructor(sink) { this._sink = sink; }
    _onPlainRtp(_channel, packet) { return packet; }
    _sendRtcp(channel) { return channel; }
}

function videoRtp(frame, stripe, timestamp) {
    return {ssrc:(0xffff_fffe + stripe) >>> 0, payloadType:100, timestamp,
        extension:Uint8Array.of(0x93, 0x11, 0, 1, 0, 4, frame >> 8, frame & 255),
        get payload() { throw new Error('unexpected RTP payload read'); }};
}

function rtcp(type, name = 0) {
    return Uint8Array.of(0x80, type, 0, 2, 8, 23, 5, 19,
        name >>> 24, name >>> 16, name >>> 8, name);
}

test('records ordered normalized input, decoded DON and a sparse ACK without inspecting media', () => {
    const sink = new Sink();
    const paint = sink._paint;
    Object.defineProperty(sink, '_paint', {value:paint, enumerable:true, configurable:true, writable:true});
    const trace = traceOfficeSink(sink, () => true, extendSeq);
    assert.throws(() => traceOfficeSink(sink, () => true, extendSeq), /already active/);
    assert.equal(sink.push({frame:0, stripe:1, don:11, get data() { throw new Error('unexpected media read'); }}), 65536);
    assert.equal(sink.push({frame:0, stripe:3, don:12}), 65536);
    assert.equal(sink._paint({timestamp:12, get data() { throw new Error('unexpected frame read'); }}), 12);
    assert.equal(sink._paint({timestamp:11}), 11);
    assert.equal(sink._picturePresented(65536, true, [3,1]), 65536);
    const result = trace.finish();
    assert.deepEqual(result.input.map(row => row.slice(0,3)), [[65536,1,11],[65536,3,12]]);
    assert.deepEqual(result.decoded.map(row => row.slice(0,3)), [[65536,3,12],[65536,1,11]]);
    assert.deepEqual(result.presented.map(row => row.slice(0,2)), [[65536,[1,3]]]);
    assert.ok(result.input[1][3] <= result.decoded[0][3]);
    assert.ok(result.decoded[1][3] <= result.presented[0][2]);
    assert.equal(result.stopReason, 'finished');
    assert.deepEqual(result.invalid, {input:0, decoded:0, presented:0});
    assert.ok(!Object.hasOwn(sink, 'push'));
    assert.ok(!Object.hasOwn(sink, '_picturePresented'));
    assert.deepEqual(Object.getOwnPropertyDescriptor(sink, '_paint'),
        {value:paint, enumerable:true, configurable:true, writable:true});
    assert.equal(trace.finish(), result);
});

test('wire timing is opt-in and returns only bounded pages of RTP and RTCP metadata', () => {
    const sink = new Sink(), session = new MediaSession(sink);
    const defaultTrace = traceOfficeSink(sink, () => true, extendSeq, {session});
    assert.equal(session._onPlainRtp, MediaSession.prototype._onPlainRtp);
    assert.equal(defaultTrace.finish().wireTiming, undefined);
    assert.throws(() => defaultTrace.wirePage('rtp', 0, 1), /wire trace page/);
    assert.throws(() => traceOfficeSink(sink, () => true, extendSeq, {wireTiming:true}), /current media session/);

    const trace = traceOfficeSink(sink, () => true, extendSeq, {wireTiming:true, session});
    assert.throws(() => trace.wirePage('rtp', 0, 1), /wire trace page/);
    const incoming = videoRtp(0, 3, 0xffff_fff0);
    assert.equal(session._onPlainRtp(1, incoming), incoming);
    session._onPlainRtp(0, videoRtp(1, 2, 5));
    session._onPlainRtp(1, {ssrc:5, payloadType:100});
    session._onPlainRtp(1, videoRtp(1, 3, 5));
    session._onPlainRtp(1, incoming); // Older fragments arrive after another capture.
    session._onPlainRtp(1, videoRtp(0, 2, 0xffff_fff0));
    session._onPlainRtp(1, videoRtp(0, 3, 0)); // Same source/stripe, distinct RTP timestamp.
    session._onPlainRtp(1, videoRtp(0, 3, -1));

    assert.equal(session._sendRtcp(0, rtcp(201)), 0);
    assert.equal(session._sendRtcp(1, rtcp(201)), 1);
    session._sendRtcp(1, rtcp(204, 5));
    session._sendRtcp(1, rtcp(204, 0x5243544c));
    session._sendRtcp(1, rtcp(204, 0x12345678));
    session._sendRtcp(1, rtcp(192));
    session._sendRtcp(1, Uint8Array.of(0x80, 204, 0, 2));

    const result = trace.finish();
    assert.equal(result.stopReason, 'finished');
    assert.deepEqual(result.wireTiming, {rtpRows:4, rtcpRows:6, maxPageRows:2000, maxRowsPerKind:24000,
        invalid:{rtp:1, rtcp:1}, truncated:{rtp:false, rtcp:false}});
    const rtp = [...trace.wirePage('rtp', 0, 2), ...trace.wirePage('rtp', 2, 2)];
    assert.deepEqual(rtp.map(row => row.slice(0,3)), [[65536,3,0xffff_fff0],[65537,3,5],[65536,2,0xffff_fff0],[65536,3,0]]);
    const feedback = trace.wirePage('rtcp', 0, 6);
    assert.deepEqual(feedback.map(row => row.slice(0,3)), [[0,201,0],[1,201,0],[1,204,5],
        [1,204,0x5243544c],[1,204,0],[1,192,0]]);
    assert.ok(result.startedAtMs <= rtp[0][3]);
    assert.ok(rtp.at(-1)[3] <= feedback[0][3]);
    assert.ok(feedback.at(-1)[3] <= result.endedAtMs);
    assert.throws(() => trace.wirePage('rtcp', 5, 2), /wire trace page/);
    assert.throws(() => trace.wirePage('invalid', 0, 1), /wire trace page/);
    assert.equal(session._onPlainRtp, MediaSession.prototype._onPlainRtp);
    assert.equal(session._sendRtcp, MediaSession.prototype._sendRtcp);
});

test('wire hooks follow the session lease and restore only their own methods', () => {
    const sink = new Sink(), replacement = new Sink(), session = new MediaSession(sink);
    const old = session._onPlainRtp;
    Object.defineProperty(session, '_onPlainRtp', {value:old, enumerable:true, configurable:true});
    const trace = traceOfficeSink(sink, () => session._sink === sink, extendSeq, {wireTiming:true, session});
    session._onPlainRtp(1, videoRtp(0, 0, 123));
    session._sink = replacement;
    assert.throws(() => traceOfficeSink(replacement, () => true, extendSeq, {wireTiming:true, session}), /already active/);
    const later = () => 'later';
    session._sendRtcp = later;
    const triggering = videoRtp(0, 0, 123); // Even an identical fragment must release old hooks.
    assert.equal(session._onPlainRtp(1, triggering), triggering);
    const result = trace.finish();
    assert.equal(result.stopReason, 'session-changed');
    assert.equal(result.wireTiming.rtpRows, 1);
    assert.deepEqual(Object.getOwnPropertyDescriptor(session, '_onPlainRtp'),
        {value:old, enumerable:true, configurable:true, writable:false});
    assert.equal(session._sendRtcp, later);
    const next = traceOfficeSink(replacement, () => true, extendSeq, {wireTiming:true, session});
    assert.equal(next.finish().wireTiming.rtpRows, 0);
});

test('a saturated wire diagnostic leaves the primary stage trace active', () => {
    const sink = new Sink(), session = new MediaSession(sink);
    const trace = traceOfficeSink(sink, () => true, extendSeq, {wireTiming:true, session});
    const feedback = rtcp(204, 5);
    for (let i = 0; i <= 24_000; i++) session._sendRtcp(1, feedback);
    sink.push({frame:0, stripe:1, don:123});
    const result = trace.finish();
    assert.equal(result.stopReason, 'finished');
    assert.equal(result.input.length, 1);
    assert.equal(result.wireTiming.rtcpRows, 24_000);
    assert.equal(result.wireTiming.truncated.rtcp, true);
    assert.throws(() => trace.wirePage('rtcp', 0, 2_001), /wire trace page/);
    assert.equal(trace.wirePage('rtcp', 22_000, 2_000).length, 2_000);
});

test('stops on a change of attached sink while forwarding the triggering call', () => {
    const sink = new Sink();
    let current = true;
    const trace = traceOfficeSink(sink, () => current, extendSeq);
    sink.push({frame:10, stripe:0, don:3});
    current = false;
    assert.equal(sink._paint({timestamp:3}), 3);
    const result = trace.finish();
    assert.equal(result.stopReason, 'session-changed');
    assert.equal(result.input.length, 1);
    assert.equal(result.decoded.length, 0);
    assert.equal(sink._paint, Sink.prototype._paint);
});

test('auto-unloads at the deadline and leaves a later replacement method intact', t => {
    const sink = new Sink();
    let now = 100;
    t.mock.method(performance, 'now', () => now);
    t.mock.timers.enable({apis:['setTimeout']});
    const trace = traceOfficeSink(sink, () => true, extendSeq, {durationMs:5});
    const later = () => 'later';
    sink.push = later;
    now += 4;
    t.mock.timers.tick(4);
    assert.notEqual(sink._paint, Sink.prototype._paint);
    now++;
    t.mock.timers.tick(1);
    assert.equal(sink._paint, Sink.prototype._paint);
    const result = trace.finish();
    assert.equal(result.stopReason, 'deadline');
    assert.equal(result.endedAtMs, result.deadlineMs);
    assert.equal(sink.push, later);
    assert.throws(() => traceOfficeSink(sink, () => true, extendSeq, {durationMs:75_001}), /duration/);
});

test('records invalid metadata numerically and stops recording at the capacity', () => {
    const sink = new Sink();
    const trace = traceOfficeSink(sink, () => true, extendSeq, {durationMs:75_000});
    sink._paint({timestamp:123});
    sink._picturePresented(65535, true, [2,2]);
    for (let don = 0; don <= 24_000; don++) sink.push({frame:65535, stripe:3, don});
    const result = trace.finish();
    assert.equal(result.stopReason, 'capacity');
    assert.deepEqual(result.invalid, {input:0, decoded:1, presented:1});
    assert.equal(result.input.length, 24_000);
    assert.deepEqual(result.input.at(-1).slice(0,3), [65535,3,23999]);
    assert.ok(JSON.stringify(result).length < 16_000_000);
    assert.equal(sink.push, Sink.prototype.push);
});
