import {test} from 'node:test';
import {deepStrictEqual, strictEqual} from 'node:assert/strict';
import {CursorOverlay} from '../hp/cursor-overlay.js';

// A small outlined pointer on an otherwise unrelated background. These
// are only decoder fixtures, not a template available to the detector.
const rows = [
    'W','WW','WBW','WBBW','WBBBW','WBBBBW','WBBBBBW','WBBBBBBW',
    'WBBBBBBBW','WBBBBBBBBW','WBBBBBBBBBW','WBBBBBBBBBBW',
    'WBBBBBWWWWWW','WBBWBBBW','WBWWBBBW','WW  WBBBW',
    'W   WBBBW','     WBBBW','     WBBBW','      WWW',
];

function patch(bg, arrow, offset = 0, scale = 1) {
    const data = new Uint8Array(4096).fill(bg);
    if (arrow) rows.forEach((line, y) => [...line].forEach((pixel, x) => {
        if (pixel === ' ') return;
        for (let dy = 0; dy < scale; dy++) for (let dx = 0; dx < scale; dx++) {
            const i = (21 + y * scale + dy) * 64 + 21 + offset + x * scale + dx;
            data[i] = (pixel === 'B' ? 20 : 215) + i % 19;
        }
    }));
    return data;
}

function fixture(t, custom) {
    t.mock.timers.enable({apis:['setTimeout','Date'], now:1000});
    const changes = [], samples = [];
    const state = {x:0, overlay:true, scale:1};
    const monitor = new CursorOverlay((x,y) => {
        samples.push([x,y]);
        if (custom) return custom(x + 22, state);
        return patch(x < 150 ? 239 : 26, state.overlay && x + 22 === state.x,
            x < 150 ? 0 : 1, state.scale);
    }, () => changes.push(monitor.hidden));
    t.after(() => monitor.close());
    async function tick(ms) {
        t.mock.timers.tick(ms);
        await Promise.resolve();
        await Promise.resolve();
    }
    function move(x, drag = false) {
        state.x = x;
        monitor.move(x, 130, drag);
    }
    return {monitor, changes, samples, state, tick, move};
}

for (const scale of [1, 2]) {
    test('hides only after an overlay moves, then restores even at rest, scale ' + scale, async t => {
        const {move,tick,state,samples,changes,monitor} = fixture(t);
        state.scale = scale;
        move(100);
        await tick(120);
        deepStrictEqual(changes, []);
        move(260);
        await tick(120);
        deepStrictEqual(samples, [[78,108],[238,108],[78,108]]);
        deepStrictEqual(changes, [true]);
        move(400);
        await tick(120);
        strictEqual(monitor.hidden, true);
        state.overlay = false;
        await tick(460);
        strictEqual(monitor.hidden, true);
        await tick(120);
        deepStrictEqual(changes, [true,false]);
        await tick(4100);
        strictEqual(monitor.previous, null);
    });
}

test('moving away from stationary arrow icons, a hover fill or scrolling text never hides the cursor', async t => {
    const {move,tick,changes} = fixture(t, (x, state) => {
        if (x <= 200) return patch(211, true);
        if (x === 300) return patch(211, state.x === x);
        if (x === 400) return patch(24, false);
        const p = patch(195, false);
        if (state.x === x) {
            if (x === 500) for (let i=20; i<45; i++) p.fill(12, i*64+20, i*64+42);
            else for (let i = 0; i < p.length; i += 9) p[i] = 0;
        }
        return p;
    });
    for (let x = 100; x <= 800; x += 100) {
        move(x);
        await tick(125);
    }
    deepStrictEqual(changes, []);
});

test('a single hit, tiny movements, and a later unrelated position cannot establish a duplicate', async t => {
    const {tick,move,changes,samples} = fixture(t);
    move(100);
    await tick(120);
    move(115);
    await tick(120);
    await tick(4100);
    move(400);
    await tick(120);
    deepStrictEqual(changes, []);
    deepStrictEqual(samples.map(s => s[0]), [78,93,378]);
});

test('continuous motion does not sample on each input or hide indefinitely', async t => {
    const {tick,move,changes,samples} = fixture(t);
    move(100);
    await tick(120);
    move(260);
    await tick(120);
    const count = samples.length;
    for (let x = 300; x < 620; x++) {
        move(x);
        await tick(10);
    }
    strictEqual(samples.length, count);
    deepStrictEqual(changes,[true,false]);
});

test('a long drag keeps one pointer through release, then checks the resting picture', async t => {
    const {tick,move,state,changes,samples} = fixture(t);
    move(100);
    await tick(120);
    move(260);
    await tick(120);
    const count = samples.length;
    for (let x = 300; x < 900; x++) {
        move(x,true);
        await tick(10);
    }
    strictEqual(samples.length, count);
    move(900);
    await tick(260);
    deepStrictEqual(changes,[true]);
    state.overlay = false;
    await tick(460);
    await tick(120);
    deepStrictEqual(changes,[true,false]);
});

test('unsupported, busy or failed sampling restores the local pointer', async t => {
    let failed = false;
    const {tick,move,changes} = fixture(t, (x, s) => {
        if (failed) throw Error('lost surface');
        return patch(125, x === s.x);
    });
    move(100);
    await tick(120);
    move(220);
    await tick(120);
    failed = true;
    await tick(460);
    deepStrictEqual(changes,[true,false]);
});

test('late samples cannot hide a new session or follow a pointer that already moved on', async t => {
    let finish;
    const {tick,move,changes,monitor} = fixture(t, x =>
        x === 100 && !finish ? new Promise(resolve => { finish = resolve; }) : patch(186, true));
    move(100);
    await tick(120);
    move(200);
    finish(patch(186, true));
    await tick(120);
    strictEqual(monitor.previous, undefined);
    monitor.close();
    await tick(5000);
    deepStrictEqual(changes, []);
});
