import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { independentHevc } from './hp_office_au_probe.js';

function accessUnit(...types) {
    return Uint8Array.from(types.flatMap((type, index) => [
        ...Array(index % 2 ? 3 : 2).fill(0), 1, type << 1, 1, 0x80,
    ]));
}

test('starts only with a homogeneous independent HEVC picture and complete parameters', () => {
    assert.equal(independentHevc(accessUnit(32, 33, 34, 19, 19)), true);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 17)), true);
    assert.equal(independentHevc(accessUnit(32, 33, 19)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 21)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 1)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34, 19, 1)), false);
    assert.equal(independentHevc(accessUnit(32, 33, 34)), false);
});

const browserProbe = readFileSync(new URL('./hp_office_au_probe.js', import.meta.url), 'utf8')
    .replaceAll('export ', '')
    .replace("import('./noVNC/app/ui.js')", 'stubUi')
    .replace("import('./ard/hp/video-sink.js')", 'stubSink')
    .replace("import('./ard/hp/seq.js')", 'stubSeq') + '\ninstallOfficeAuProbe';

function browserFixture() {
    class VideoSink {
        _fullShown = true;
        _decoder = {nativePresentation:true};
        push(picture) { return picture.don; }
    }
    const original = new VideoSink();
    const savedPush = VideoSink.prototype.push;
    let offers = 0, clock = 0;
    const timers = new Map();
    const session = {_sink:original, _reofferGen:3, state:'streaming',
        video:{codec:'hevc', stripes:4, width:3840, height:2160},
        reoffering:() => false, reoffer() { this._beginReoffer(); }};
    const existingBegin = () => { offers++; return ++session._reofferGen; };
    session._beginReoffer = existingBegin;
    const window = {};
    const rfb = {_ardHp:session, viewOnly:true, _ardEncryptionEnabled:true,
        ardOnVirtualDisplay:() => true, _ardDisplays:[{id:2}]};
    const ui = {connected:true, rfb};
    const install = runInNewContext(browserProbe, {window, Uint8Array, URLSearchParams,
        stubUi:{default:ui}, stubSink:{VideoSink}, stubSeq:{extendSeq:(_, frame) => frame},
        location:{search:'?deskClipboard=0'},
        document:{visibilityState:'visible'}, performance:{now:() => clock},
        setTimeout(fn, delay) { timers.set(fn, clock + delay); return fn; },
        clearTimeout(fn) { timers.delete(fn); }});
    return {arm: waitForAutomatic => install({nonce:'a12bc456', display:2, seconds:2, waitForAutomatic}),
        original, session, rfb, window, offers:() => offers,
        replace:() => (session._sink = new VideoSink()),
        restored:() => session._beginReoffer === existingBegin && VideoSink.prototype.push === savedPush,
        time(ms) {
            clock += ms;
            for (const [fn, at] of timers) {
                if (at <= clock) { timers.delete(fn); fn(); }
            }
        }};
}

function picture(don, independent) {
    return {data:independent ? accessUnit(32, 33, 34, 19) : accessUnit(1),
        don, stripe:don % 4, frame:100, key:independent};
}

test('passive arm waits for the next automatic generation and a new independent AU', async () => {
    const f = browserFixture();
    const handle = await f.arm(true);
    assert.equal(f.offers(), 0);
    assert.equal(f.original.push(picture(1, true)), 1);
    assert.equal(handle.state().count, 0);
    f.time(4_900);
    f.session._recovering = true;
    assert.equal(f.session._beginReoffer(), 4);
    f.session._recovering = false;
    f.time(300);
    f.original.push(picture(2, true));
    const replacement = f.replace();
    replacement.push(picture(3, false));
    assert.equal(handle.state().count, 0);
    replacement.push(picture(4, true));
    replacement.push(picture(5, false));
    assert.equal(handle.state().ready, true);
    f.time(2_000);
    const sample = handle.finish('a12bc456');
    assert.equal(sample.stopReason, 'completed');
    assert.equal(sample.startMs, 5_200);
    assert.equal(sample.rows.length, 2);
    assert.equal(sample.rows[0][2], 4);
    assert.equal(f.restored(), true);
    handle.discard();
    assert.equal(f.window.qaOfficeAuProbe, undefined);
});

test('arming expires or rejects an unrelated reoffer and restores the old hooks', async () => {
    const expired = browserFixture();
    const timeout = await expired.arm(true);
    expired.time(5_000);
    assert.equal(timeout.state().stopReason, 'no-automatic-reoffer');
    assert.equal(expired.restored(), true);

    const resize = browserFixture();
    const passive = await resize.arm(true);
    resize.session.reoffer();
    resize.replace().push(picture(1, true));
    assert.equal(passive.finish('a12bc456').stopReason, 'stream-changed');
    assert.equal(passive.state().count, 0);
    assert.equal(resize.offers(), 1);
    assert.equal(resize.restored(), true);

    const missing = browserFixture();
    const waiting = await missing.arm(true);
    missing.session._recovering = true;
    missing.session.reoffer();
    missing.replace().push(picture(1, false));
    missing.time(10_000);
    assert.equal(waiting.state().stopReason, 'no-independent-picture');
    assert.equal(missing.restored(), true);
});

test('the original active arm still requests a new stream and stops exporting if its display changes', async () => {
    const f = browserFixture();
    const handle = await f.arm(false);
    assert.equal(f.offers(), 1);
    f.replace().push(picture(1, true));
    assert.equal(handle.state().count, 1);
    f.time(2_000);
    f.rfb._ardSelectedDisplay = 3;
    const sample = handle.finish('a12bc456');
    assert.equal(sample.stopReason, 'stream-changed');
    assert.equal(sample.size, 0);
    assert.equal(f.restored(), true);
});
