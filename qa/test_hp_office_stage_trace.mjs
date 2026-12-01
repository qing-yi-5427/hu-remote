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

test('auto-unloads at the deadline and leaves a later replacement method intact', async () => {
    const sink = new Sink();
    const trace = traceOfficeSink(sink, () => true, extendSeq, {durationMs:5});
    const later = () => 'later';
    sink.push = later;
    await new Promise(resolve => setTimeout(resolve, 15));
    const result = trace.finish();
    assert.equal(result.stopReason, 'deadline');
    assert.equal(result.endedAtMs, result.deadlineMs);
    assert.equal(sink.push, later);
    assert.equal(sink._paint, Sink.prototype._paint);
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
