// SPDX-License-Identifier: MPL-2.0
// Replay the old ARD offer policy, overlay monitor and GPU readback timer.
// Both the WebSocket and the luma surface are in-memory test doubles.
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const rows = [];
const row = (...fields) => rows.push(fields.join('\t'));
Object.assign(globalThis,{
    window:globalThis, ipc:{}, perchDeskNativePresentation:true,
    location:new URL('http://127.0.0.1:14001/viewer/start.html'),
    addEventListener() {}, MutationObserver:class {},
    document:{
        hidden:false,documentElement:{},
        body: { appendChild(item) {item.parentNode = this;}, removeChild() {} },
        createElement() {return {style:{}, appendChild() {}, offsetWidth:1};},
        getElementById() {return null;},
    },
});
const { default:RFB } = await import('../../../vendor/viewer/noVNC/core/rfb.js');
await import('../../../vendor/viewer/ard/ard-patch.js');
const { NativeHevc } = await import('../../../vendor/viewer/ard/hp/native-hevc.js');

function policy() {
    const bool = [false,true];
    for (const request of bool) for (const report of [undefined,...bool])
    for (const shown of [-1,0,1,2,3]) for (const enabled of bool)
    for (const observed of bool) for (const pending of bool) for (const allowed of bool) {
        const rfb = Object.assign(Object.create(RFB.prototype),{
            _ardVirtualDisplayAsked:request,_ardCursorVirtualDisplay:report,
            _ardHpShowLocalCursor:enabled,_ardVirtualMediaPending:pending,
            _ardVirtualReadOnly:observed,_viewOnly:pending || observed,
            _ardControlMode:+allowed,_rfbAppleARD:true,
            _ardHpCursorCaptureWithout:shown < 0 ? undefined : !!(shown & 1),
            _ardHpCursorVirtual:shown >= 0 && !!(shown & 2),
        });
        let reoffers = 0, moved = 0;
        rfb._ardHpCursorChoicePending = true;
        rfb._ardHp = {state:'streaming',reoffering:()=>false,reoffer:()=>reoffers++};
        rfb._ardSyncHpCursorOffer();
        rfb._FBU = {encoding:1100,x:120,y:320};
        rfb._cursor = {move:()=>moved++};
        rfb._handleRect();
        const hidden = bool.map(value => {
            rfb._ardHpCursorOverlay = {hidden:value};
            return +!!rfb._ardHideLocalCursorInHp();
        });
        row('policy',+request,report === undefined ? -1 : +report,shown,+enabled,+observed,+allowed,
            +!!rfb._ardHpWantsLocalCursor(),+!!rfb._ardHpCursorOfferIsVirtual(),reoffers,moved,...hidden);
    }
}

// NativeHevc schedules its own initial read, one optional retry and a
// deadline. Order timeouts exactly, and drain nested promise continuations.
let now = 1000, next = 1, scene;
const timers = new Map();
const realClock = { now:Date.now, setTimeout, clearTimeout };
Date.now = () => now;
globalThis.setTimeout = (callback,ms) => {
    const id = next++;
    timers.set(id,{at:now+ms,callback});
    return id;
};
globalThis.clearTimeout = id => timers.delete(id);
function first() {
    let nearest = null;
    for (const [id,t] of timers) if (!nearest || t.at < nearest.at) nearest = {id,...t};
    return nearest;
}
const deadline = () => first()?.at ?? '-';
async function drain() { for (let i = 0; i < 5; i++) await Promise.resolve(); }

const pointer = [
    'W','WW','WBW','WBBW','WBBBW','WBBBBW','WBBBBBW','WBBBBBBW',
    'WBBBBBBBW','WBBBBBBBBW','WBBBBBBBBBW','WBBBBBBBBBBW',
    'WBBBBBWWWWWW','WBBWBBBW','WBWWBBBW','WW  WBBBW',
    'W   WBBBW','     WBBBW','     WBBBW','      WWW',
];
function patch(x,y) {
    const here = x === scene.x && y === scene.y;
    const bg = scene.flat ?? (x < 175 ? 239 : 26);
    const image = new Uint8Array(4096).fill(bg);
    if (scene.type === 'text') {
        if (here) for (let i = 0; i < image.length; i += 9) image[i] = 0;
    } else if (scene.type === 'hover') {
        if (here) for (let row = 20; row < 45; row++) image.fill(12,row*64+20,row*64+42);
    } else if (scene.type === 'fixed' || scene.type === 'arrow' && here) {
        const scale = scene.scale;
        const shift = scene.shift ?? (x < 175 ? 0 : 1);
        pointer.forEach((line,row) => [...line].forEach((v,col) => {
            if (v === ' ') return;
            for (let dy=0;dy<scale;dy++) for (let dx=0;dx<scale;dx++) {
                const i = (21+row*scale+dy)*64+21+shift+col*scale+dx;
                image[i] = (v === 'B' ? 20 : 215) + i%19;
            }
        }));
    }
    return image;
}
let copy, map;
globalThis.WebSocket = class MockGPU {
    static OPEN = 1;
    static CONNECTING = 0;
    readyState = 1;
    bufferedAmount = 0;
    constructor(url) { this.url = String(url); }
    close() { this.readyState = 3; }
    receive(data) { this.onmessage({data}); }
    send(bytes) {
        if (bytes[0] !== 255) throw Error('unexpected GPU control');
        if (bytes[1] === 2) return;
        if (bytes[1] === 3) {
            assert.equal(copy,'-');
            const x = bytes[2]*256+bytes[3], y = bytes[4]*256+bytes[5];
            copy = x+','+y;
            this.image = patch(x+22,y+22);
        } else if (bytes[1] === 4) {
            assert.equal(map,'-');
            if (scene.busy > 0) {
                scene.busy--;
                map = 'busy';
                this.receive(Uint8Array.of(255,3).buffer);
            } else {
                map = Buffer.from(this.image).toString('hex');
                const response = new Uint8Array(4098);
                response.set([255,3]);
                response.set(this.image,2);
                this.receive(response.buffer);
            }
        } else throw Error('unknown GPU request');
    }
};

const width = 1280, height = 720;
async function scenario(name,run) {
    now = 1000;
    timers.clear();
    scene = {x:0,y:0,scale:1,type:'arrow',busy:0};
    document.hidden = false;
    row('new',name,width,height);
    const decoder = new NativeHevc(()=>{},()=>{},reason=>{throw Error(reason);},()=>{},null,undefined,
        {width,height,stripes:1});
    decoder.socket.receive('ready');
    decoder.placeGpu([0,0,width,height,0,0,width,height]);
    decoder.socket.receive(Uint8Array.of(255,2,1).buffer);
    const rfb = Object.assign(Object.create(RFB.prototype),{
        _mirraWindowsViewer:true,_rfbConnectionState:'connected',_ardCursorVisible:true,
        _refreshCursor() {},
        _ardHp:{cursorPatch(x,y) {
            if (x < 0 || y < 0 || x+64 > width || y+64 > height) return null;
            return decoder.cursorPatch(x,y);
        }},
    });
    rfb._ardHpPresentCursor(true,true);
    const monitor = rfb._ardHpCursorOverlay;
    assert.ok(monitor);
    const move = (x,drag = false,y = 130) => {
        scene.x = x; scene.y = y;
        monitor.move(x,y,drag);
        row('move',now,x,y,+drag,+monitor.hidden,deadline());
    };
    const wait = async ms => {
        const end = now+ms;
        for (let t = first(); t && t.at <= end; t = first()) {
            now = t.at;
            timers.delete(t.id);
            copy = map = '-';
            t.callback();
            await drain();
            row('poll',now,+!document.hidden,copy,map,+monitor.hidden,deadline());
        }
        now = end;
    };
    await run(move,wait);
    monitor.close();
    decoder.close();
    await drain();
    row('reset');
    assert.equal(monitor.hidden,false);
}

async function scenarios() {
    for (const scale of [1,2]) await scenario('move-'+scale,async (move,wait) => {
        scene.scale = scale;
        move(100); await wait(175); move(260); await wait(175); move(400); await wait(170);
        scene.type = 'off'; await wait(4800);
    });
    await scenario('non-pointer',async (move,wait) => {
        scene.flat = 211;
        for (const [i,type] of ['fixed','fixed','hover','hover','text','text','off'].entries()) {
            scene.type = type;
            move(100*(i+1)); await wait(170);
        }
    });
    await scenario('tiny-expiry',async (move,wait) => {
        move(100); await wait(170); move(115); await wait(4500); move(260); await wait(300);
    });
    for (const dragging of [false,true]) await scenario('drag-'+dragging,async (move,wait) => {
        move(100); await wait(170); move(260); await wait(170);
        for (let x=300; x<860; x++) { move(x,dragging); await wait(10); }
        move(860); await wait(250);
        scene.type = 'off'; await wait(650);
    });
    await scenario('busy-and-lost',async (move,wait) => {
        scene.busy = 1;
        move(100); await wait(170); move(260); await wait(170);
        scene.busy = 2; await wait(540);
        move(110); await wait(170); move(280); await wait(170);
        document.hidden = true; await wait(560);
    });
    await scenario('boundary',async (move,wait) => {
        for (const [x,y] of [[21,22],[22,22],[1238,678],[1239,678],[100,679],[65535,65535]]) {
            move(x,false,y); await wait(165);
        }
    });
    await scenario('stale',async (move,wait) => {
        move(110); await wait(120); move(340); await wait(3); move(110);
        await wait(280); move(340); await wait(135); move(520); await wait(350);
        move(720); await wait(120);
    });
    await scenario('backgrounds',async (move,wait) => {
        for (let i=0; i<192; i++) {
            scene.shift = i%7-3;
            scene.flat = (i*47)%256;
            scene.type = i%8 === 2 ? 'hover' : i%17 === 6 ? 'text' : 'arrow';
            move(80+(i*227)%1120,false,120+(i*53)%400);
            await wait(170);
        }
    });
}

try {
    policy();
    await scenarios();
} finally {
    Date.now = realClock.now;
    globalThis.setTimeout = realClock.setTimeout;
    globalThis.clearTimeout = realClock.clearTimeout;
}

const root = fileURLToPath(new URL('../../../',import.meta.url));
const temp = mkdtempSync(join(tmpdir(),'hu-cursor-'));
try {
    const file = join(temp,'vectors.tsv');
    writeFileSync(file,rows.join('\n')+'\n');
    const run = spawnSync('cargo',['test','--locked','-p','ard-core','hp_cursor::differential::js_v035',
        '--','--ignored','--exact','--nocapture'],{
        cwd:root,env:{...process.env,HU_CURSOR_VECTORS:file},encoding:'utf8',stdio:['ignore','pipe','inherit'],
    });
    if (run.error) throw run.error;
    process.stdout.write(run.stdout);
    if (run.status !== 0 || !run.stdout.includes('1 passed')) process.exitCode = 1;
} finally {
    rmSync(temp,{recursive:true,force:true});
}
