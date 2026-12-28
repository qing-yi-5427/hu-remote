import test from 'node:test';
import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import { setImmediate, setTimeout } from 'node:timers/promises';
import { installInput, textCursor } from '../viewer/input.js';

const CMD = 0xffeb;
const screenWidth = 1000, screenHeight = 600;

function fixture(hooks = {}, {width = screenWidth, height = screenHeight, native = false} = {}) {
    const keys = [], moves = [], buttons = [], wheels = [], keyboard = [];
    const messages = [], packets = [];
    const paths = [];
    let cursor;
    globalThis.window = Object.assign(new EventTarget(), {
        innerWidth:screenWidth, innerHeight:screenHeight, devicePixelRatio:3,
        Hu:{keyboard:show => keyboard.push(show), post:(name,data) => messages.push([name,data])},
    });
    globalThis.document = Object.assign(new EventTarget(), {
        hidden:false, body:{appendChild(node){cursor = node;}}, createElement() {
            return {
                style:{}, remove(){}, getContext:() => ({scale(){},stroke(){},fill(){}}),
            };
        },
    });
    const watched = new Map();
    globalThis.MutationObserver = class {
        constructor(callback) { this.callback = callback; }
        observe(target, options) { watched.set(target, {callback:this.callback, ...options}); }
        disconnect() { watched.clear(); }
    };
    globalThis.Path2D = class { constructor(path) { paths.push(path); } };
    const screen = {scrollLeft:0, scrollTop:0, style:{}};
    const display = {scale:.5};
    const canvas = {
        style:{},
        getBoundingClientRect() {
            const offset = Number.parseInt(screen.style.transform?.slice('translateY('.length)) || 0;
            const w = rfb._fbWidth * display.scale, h = rfb._fbHeight * display.scale;
            return {width:w, height:h, left:Math.max(0,(screenWidth-w)/2)-screen.scrollLeft,
                top:Math.max(0,(screenHeight-h)/2)-screen.scrollTop+offset};
        },
    };
    const rfb = Object.assign(new EventTarget(), {
        _rfbAppleARD:true, _ardEncryptionEnabled:true, _ardVirtualMediaPending:false,
        _rfbConnectionState:'connected', _canvas:canvas, _screen:screen, _display:display,
        _fbWidth:width*2, _fbHeight:height*2,
        _ardCurrentCursorId:0, viewOnly:false,
        sendKey(sym, code, down) { keys.push(down ? sym : -sym); },
        _handleMouseMove(x,y) { moves.push([x,y]); },
        _handleMouseButton(x,y,b) { buttons.push([x,y,b]); },
        _handleWheel({clientX,clientY,deltaX,deltaY}) { wheels.push([clientX,clientY,deltaX,deltaY]); },
    });
    Object.defineProperty(rfb, 'scaleViewport', {set(v) {
        display.scale = v ? Math.min(screenWidth / rfb._fbWidth, screenHeight / rfb._fbHeight) : 1;
    }});
    const UI = {connected:true, rfb};
    if (native) {
        rfb._ardCapabilityBitmap = Uint8Array.of(0,0,1);
        rfb._pointerPosition = (x,y) => ({x:x*2,y:y*2});
        let queue = [];
        rfb._sock = {
            sQpushBytes(bytes) { queue.push(Buffer.from(bytes)); },
            flush() { packets.push(Buffer.concat(queue)); queue = []; },
        };
    }
    const refreshCursor = installInput(UI, hooks);
    const mutate = attributeName => {
        const entry = watched.get(canvas);
        if (entry?.attributeFilter.includes(attributeName)) entry.callback([{target:canvas, attributeName}]);
    };
    const input = window.huInput;
    input('start');
    return {input, keys, moves, buttons, wheels, keyboard, UI, rfb, screen, canvas, display, paths, cursor,
        refreshCursor, mutate, watched, messages, packets};
}

test('native pinch wraps fractional magnification in one complete Apple two-finger series', () => {
    const {input, packets, messages, keys, moves, buttons, wheels, display} = fixture({}, {native:true});
    assert.deepEqual(messages,[['trackpad',{magnify:true}]]);
    input('magnify',1,1.125);
    input('magnify',2,1);
    input('magnify',2,.75);
    input('magnify',4,1);
    input('magnify',4,1);
    input('magnify',2,.2);
    const magnify = (delta,phase) => '1700002000020003' + delta + '03e80258' +
        '000000000000000' + phase + '0000000000000004';
    assert.deepEqual(packets.map(p => p.toString('hex')), [
        '1700000c000100010000000603e80258' + magnify('0000000000000000',1) + magnify('3fc0000000000000',2),
        magnify('bfd0000000000000',2),
        magnify('0000000000000000',4) + '1700000c000100020000000603e80258',
    ]);
    assert.deepEqual([keys,moves,buttons,wheels,display.scale],[[],[],[],[],.5]);
});

test('native zoom pins the remote cursor in backing coordinates until lift', () => {
    const {input, rfb, packets} = fixture({}, {native:true});
    input('move',.25,.75,false);
    rfb._pointerPosition = (x,y) => ({x:x*3+1,y:y*2+2});
    input('magnify',1,1);
    input('move',.4,.1,false);
    input('magnify',2,1.001);
    input('magnify',4,1);
    assert.deepEqual(packets.map(p=>p.length),[52,36,52]);
    for (const [index,offset] of [[0,12],[0,32],[1,16],[2,16],[2,48]]) {
        const p = packets[index];
        assert.deepEqual([p.readUInt16BE(offset),p.readUInt16BE(offset+2)],[751,902]);
    }
    assert.ok(Math.abs(packets[1].readDoubleBE(8) - .001) < 1e-12);
});

test('no native writes without the negotiated command or control of the active encrypted display', () => {
    const plain = fixture();
    assert.deepEqual(plain.messages,[['trackpad',{magnify:false}]]);
    plain.input('magnify',1,1.2);
    const {input, rfb, UI, packets} = fixture({}, {native:true});
    for (const [obj,key,value] of [
        [rfb,'_ardCapabilityBitmap',[0,0,0x80]], [rfb,'_ardHpPendingResize',true],
        [rfb,'_ardEncryptionEnabled',false], [rfb,'viewOnly',true], [rfb,'_ardVirtualMediaPending',true],
        [rfb,'_rfbConnectionState','connecting'], [rfb,'_rfbAppleARD',false],
        [UI,'connected',false], [document,'hidden',true], [UI,'rfb',null],
        [rfb,'_pointerPosition',()=>({x:65536,y:1})],
    ]) {
        const original = obj[key];
        obj[key] = value;
        input('magnify',1,1.15);
        obj[key] = original;
        input('magnify',2,1.15);
        input('magnify',4,1);
    }
    for (const ratio of [0,NaN,Infinity,-1,'2']) input('magnify',1,ratio);
    input('magnify',3,1.1);
    assert.equal(packets.length,0);
});

test('blur, release, resize and hardware interruption cancel the series exactly once', () => {
    for (const stop of ['blur','release','resize','ardhpresized','wheel','button','cancel','pending']) {
        const {input, rfb, packets} = fixture({}, {native:true});
        input('magnify',1,.9);
        if (stop === 'ardhpresized') rfb.dispatchEvent(new Event(stop));
        else if (stop === 'blur' || stop === 'resize') window.dispatchEvent(new Event(stop));
        else if (stop === 'cancel') input('magnify',8,1);
        else if (stop === 'pending') {
            rfb._ardHpPendingResize = true;
            input('magnify',2,1.1);
            rfb._ardHpPendingResize = false;
        } else input(stop,1,1);
        input('magnify',2,1.125);
        input('magnify',4,1);
        input('release');
        assert.deepEqual(packets.map(p=>p.length),[88,52],stop);
        assert.equal(packets[1].readBigUInt64BE(20),8n,stop);
        assert.equal(packets[1].readUInt16BE(42),2,stop);
    }
});

test('a suspended pinch never resumes after view-only or a paste queue', async () => {
    let done;
    const {input,rfb,packets} = fixture({beforePaste:()=>new Promise(r=>{done=r;})}, {native:true});
    input('magnify',1,.98);
    rfb.viewOnly = true;
    input('magnify',2,.99);
    rfb.viewOnly = false;
    input('magnify',2,.97);
    input('keys',[CMD,118,-118,-CMD]);
    input('magnify',1,1.1);
    input('magnify',2,1.15);
    await setImmediate();
    done(true);
    await setImmediate();
    input('magnify',2,1.1);
    input('magnify',4,1);
    assert.equal(packets.length,1);
});

test('raw signed keysyms bypass desktop remapping and release in reverse order', () => {
    const {input, keys} = fixture();
    input('keys',[0xffe3,0xffe9,0xffe1,0x1004e92]);
    input('release');
    input('release');
    assert.deepEqual(keys,[0xffe3,0xffe9,0xffe1,0x1004e92,-0x1004e92,-0xffe1,-0xffe9,-0xffe3]);
});

test('input is gated on encrypted, connected, controllable and currently bound RFB', () => {
    const {input, keys, moves, buttons, UI, rfb} = fixture();
    const attempt = () => {
        input('keys',[97,-97]);
        input('move',.25,.5,false);
        input('button',1);
    };
    for (const [obj,key,value] of [
        [rfb,'_ardEncryptionEnabled',false], [rfb,'viewOnly',true], [rfb,'_ardVirtualMediaPending',true],
        [rfb,'_rfbConnectionState','connecting'], [rfb,'_rfbAppleARD',false],
        [UI,'connected',false], [document,'hidden',true], [UI,'rfb',null],
    ]) {
        const original = obj[key];
        obj[key] = value;
        attempt();
        obj[key] = original;
    }
    input('keys',[0,-1]);
    input('keys',[2**31]);
    input('move',NaN,0,false);
    input('button',8);
    assert.deepEqual([keys,moves,buttons],[[],[],[]]);
    attempt();
    assert.deepEqual(keys,[97,-97]);
    assert.equal(buttons.length,1);
    window.dispatchEvent(new Event('blur'));
    assert.deepEqual(buttons.at(-1),[250,300,0]);
});

test('a pending clipboard write gates Cmd+V and preserves following key edges', async () => {
    let done;
    const {input, keys} = fixture({beforePaste:() => new Promise(resolve => { done = resolve; })});
    input('keys',[CMD,118]);
    input('keys',[-118,-CMD,120,-120]);
    await setImmediate();
    assert.deepEqual(keys,[CMD]);
    done(true);
    await setImmediate();
    assert.deepEqual(keys,[CMD,118,-118,-CMD,120,-120]);
});

test('a click or drag cannot redirect a pending paste to a different Mac window', async () => {
    let finish;
    const {input, keys, moves, rfb, wheels} = fixture({beforePaste:() => new Promise(resolve => { finish = resolve; })});
    const order = [];
    rfb._handleMouseButton = (x,y,mask) => order.push([x,y,mask,...keys]);
    input('keys',[CMD,118,-118,-CMD]);
    input('move',.25,.5,false);
    input('button',1);
    for (let i = 0; i < 256; i++) input('move',1/1024,0,true);
    input('button',0);
    input('wheel',3.5,-8);
    input('keys',[97,-97]);
    await setImmediate();
    assert.deepEqual(moves,[[250,300]]);
    assert.deepEqual(order,[]);
    assert.deepEqual(wheels,[]);
    finish(true);
    await setImmediate();
    assert.deepEqual(order,[[250,300,1,CMD,118,-118,-CMD],[500,300,0,CMD,118,-118,-CMD]]);
    assert.deepEqual(moves,[[250,300],[500,300]]);
    assert.deepEqual(wheels,[[500,300,3.5,-8]]);
    assert.deepEqual(keys,[CMD,118,-118,-CMD,97,-97]);
});

test('a second pending paste cannot resurrect queued pointer actions after leaving the app', async () => {
    const replies = [];
    const {input, keys, moves, buttons} = fixture({beforePaste:() => new Promise(resolve => replies.push(resolve))});
    input('keys',[CMD,118,-118,118,-118,-CMD]);
    input('button',1);
    input('move',.1,.2,false);
    input('button',0);
    await setImmediate();
    replies[0](true);
    await setImmediate();
    input('move',.5,.8,false);
    assert.deepEqual(moves,[]);
    window.dispatchEvent(new Event('blur'));
    replies[1](true);
    await setImmediate();
    assert.deepEqual(keys,[CMD,118,-118,-CMD]);
    assert.deepEqual([moves,buttons],[[],[]]);
});

test('no clipboard change allows Mac paste, a failed transfer drops only the paste', async () => {
    for (const [beforePaste,success] of [
        [async () => undefined,true], [async () => false,false], [async () => {throw Error('offline');},false],
    ]) {
        const {input, keys} = fixture({beforePaste});
        input('keys',[CMD,118,-118,-CMD,97,-97]);
        await setImmediate();
        assert.deepEqual(keys,success ? [CMD,118,-118,-CMD,97,-97] : [CMD,-CMD,97,-97]);
    }
});

test('blur or disconnect cancels pending clipboard tasks and stale key-up events', async () => {
    for (const disconnect of [false,true]) {
        let done;
        const {input, keys, rfb} = fixture({beforePaste:() => new Promise(resolve => { done = resolve; })});
        input('keys',[CMD,118,-118,-CMD]);
        await setImmediate();
        if (disconnect) rfb.dispatchEvent(new Event('disconnect'));
        else window.dispatchEvent(new Event('blur'));
        done(true);
        await setImmediate();
        input('keys',[-118,-CMD]);
        assert.deepEqual(keys,[CMD,-CMD]);
    }
});

test('blur between native Cmd and C/X batches cannot type a stray letter on the Mac',()=>{
    for (const key of [99,120]) {
        const rejected=[];
        const {input,keys}=fixture({beforeCopy:(rfb,id,matched=true)=>rejected.push([id,matched])});
        const id=Date.now();
        input('keys',[CMD]);
        window.dispatchEvent(new Event('blur'));
        input('keys',[key,-key],id);
        assert.deepEqual(rejected,[[id,false]]);
        assert.deepEqual(keys,[CMD,-CMD]);
        input('keys',[key,-key]);
        assert.deepEqual(keys,[CMD,-CMD,key,-key]);
    }
});

test('only the matching Cmd+C/X key-down can carry a foreground registration',async()=>{
    const ids=[], rejected=[];
    const {input}=fixture({beforeCopy:(rfb,id,matched=true)=>(matched?ids:rejected).push(id),beforePaste:async()=>true});
    const now=Date.now();
    input('keys',[99,-99],now);
    input('keys',[CMD,0xffe1,99,-99,-0xffe1,-CMD],now+1);
    input('keys',[CMD,99,99,-99,120,-120,-CMD],now+2);
    input('keys',[CMD]);
    input('keys',[120],now+3);
    input('keys',[-120,-CMD]);
    assert.deepEqual(ids,[now+2,undefined,now+3]);
    input('keys',[CMD,118,-118,99,-99,-CMD],now+4);
    input('keys',[CMD,120,-120,-CMD],now+5);
    await setImmediate();
    assert.deepEqual(ids.slice(3),[now+4,now+5]);
    document.hidden=true;
    input('keys',[CMD,99,-99,-CMD],now+6);
    assert.deepEqual(rejected,[now,now+1,now+6]);
});

test('a queued copy keeps its own registration through a paste without lending it to adjacent batches',async()=>{
    let done;
    const calls=[];
    const {input,keys}=fixture({
        beforePaste:()=>new Promise(resolve=>{done=resolve;}),
        beforeCopy:(rfb,id,matched=true)=>calls.push([id,matched,keys.length]),
    });
    const id=Date.now();
    input('keys',[CMD,118,-118,-CMD]);
    input('keys',[99,-99],id); // Cmd was released, so this grant cannot match.
    input('keys',[CMD,99,-99,-CMD]);
    input('keys',[CMD,120,-120,-CMD],id+1);
    await setImmediate();
    assert.deepEqual(calls,[]);
    done(true);
    await setImmediate();
    assert.deepEqual(calls,[[id,false,4],[undefined,true,5],[id+1,true,9]]);
    assert.deepEqual(keys,[CMD,118,-118,-CMD,CMD,99,-99,-CMD,CMD,120,-120,-CMD]);
});

test('two pending pastes preserve copy registration and pointer ordering on success or rejection',async()=>{
    const replies=[], calls=[];
    const {input,keys,rfb}=fixture({
        beforePaste:()=>new Promise(resolve=>replies.push(resolve)),
        beforeCopy:(rfb,id,matched=true)=>calls.push([id,matched,...keys]),
    });
    rfb._handleMouseButton=()=>calls.push(['click',...keys]);
    const id=Date.now();
    input('keys',[CMD,118,-118,118,-118,99,-99,-CMD],id);
    input('button',1);
    input('button',0);
    await setImmediate();
    replies[0](true);
    await setImmediate();
    assert.deepEqual(calls,[]);
    replies[1](false);
    await setImmediate();
    input('release'); // Cancel the click's deferred IME check.
    assert.deepEqual(calls,[
        [id,true,CMD,118,-118],
        ['click',CMD,118,-118,99,-99,-CMD],
        ['click',CMD,118,-118,99,-99,-CMD],
    ]);
});

test('queued copy registrations are canceled on release, disconnect, hidden state or input overflow',async()=>{
    for (const action of ['blur','disconnect','hidden','overflow']) {
        let done;
        const calls=[];
        const {input,keys,rfb}=fixture({
            beforePaste:()=>new Promise(resolve=>{done=resolve;}),
            beforeCopy:(rfb,id,matched=true)=>calls.push([id,matched]),
        });
        const id=Date.now();
        input('keys',[CMD,118,-118,99,-99,-CMD],id);
        input('keys',[CMD,120,-120,-CMD],id+1);
        await setImmediate();
        assert.deepEqual(calls,[],action);
        if (action==='blur') window.dispatchEvent(new Event('blur'));
        if (action==='disconnect') rfb.dispatchEvent(new Event('disconnect'));
        if (action==='hidden') document.hidden=true;
        if (action==='overflow') for (let i=0;i<4;i++) input('keys',Array(1024).fill(97));
        done(true);
        await setImmediate();
        assert.deepEqual(calls,[[id,false],[id+1,false]],action);
        assert.deepEqual(keys,[CMD,-CMD],action);
    }
});

test('copy and cut are observed once per release even with Cmd released first', () => {
    let requests = 0;
    const {input} = fixture({afterCopy:() => { requests++; }});
    input('keys',[CMD,99,-CMD,-99]);
    input('keys',[CMD,120,-120,-CMD]);
    input('keys',[0xffe3,99,-99,-0xffe3]);
    input('keys',[CMD,0xffe9,99,-99,-0xffe9,-CMD]);
    input('keys',[CMD,0xffe1,99,-99,-0xffe1,-CMD]);
    assert.equal(requests,2);
});

test('Cmd+C/X arms observation before key-down even on blur before release, without rearming on repeat', () => {
    const order = [];
    const {input, rfb} = fixture({
        beforeCopy:bound => { assert.equal(bound,rfb); order.push('before'); },
        afterCopy:bound => { assert.equal(bound,rfb); order.push('after'); },
    });
    rfb.sendKey = (key,code,down) => order.push(down ? key : -key);
    input('keys',[CMD,99,99]);
    assert.deepEqual(order,[CMD,'before',99,99]);
    window.dispatchEvent(new Event('blur'));
    input('keys',[-99,-CMD]);
    assert.deepEqual(order,[CMD,'before',99,99,-99,-CMD]);
    order.length = 0;
    input('keys',[CMD+1,120,120,-120,-(CMD+1)]);
    assert.deepEqual(order,[CMD+1,'before',120,120,-120,'after',-(CMD+1)]);
});

test('canvas-relative absolute and captured motion preserve letterboxing and DPR', () => {
    const {input, moves, buttons, wheels} = fixture({}, {width:800,height:500});
    input('move',.25,.5,false);
    input('button',4);
    input('button',0);
    input('move',.05,.1,true);
    input('wheel',11.25,-22.5);
    assert.deepEqual(moves,[[150,250],[200,310]]);
    assert.deepEqual(buttons,[[150,250,4],[150,250,0]]);
    assert.deepEqual(wheels,[[300,360,11.25,-22.5]]);
    input('move',0,0,false);
    input('button',1);
    input('button',0);
    assert.equal(buttons.length,2);
});

test('local overlay uses each predefined ARD cursor and preserves resize and hand hotspots', () => {
    const {input, rfb, paths, cursor} = fixture();
    for (let id = 0; id <= 11; id++) {
        rfb._ardCurrentCursorId = id;
        input('move',.5,.5,false);
        if (id === 5) assert.equal(cursor.style.transform,'translate3d(491px,297px,0)');
        if (id >= 9) assert.equal(cursor.style.transform,'translate3d(488px,288px,0)');
    }
    assert.equal(new Set(paths).size,12);
    rfb._ardCursorVisible = false;
    input('move',.5,.5,false);
    assert.equal(cursor.hidden,true);
});

test('observe mode immediately hides a stationary local cursor until control returns', () => {
    const {input, rfb, cursor, moves, refreshCursor, mutate} = fixture();
    input('move',.75,.25,false);
    assert.equal(cursor.hidden,false);
    input('release');
    rfb.viewOnly = true;
    refreshCursor();
    assert.equal(cursor.hidden,true);
    rfb._ardCurrentCursorId = 1;
    mutate('style');
    assert.equal(cursor.hidden,true);
    rfb.viewOnly = false;
    refreshCursor();
    assert.equal(cursor.hidden,false);
    assert.equal(cursor.style.transform,'translate3d(738px,138px,0)');
    assert.deepEqual(moves,[[750,150]]);
});

test('zoom holds the pinch focal point, clamps to 6× and resets on rotation', () => {
    const {input, display, screen, moves} = fixture();
    let updates = 0;
    window.addEventListener('huviewport', () => updates++);
    input('pinch',.25,.5,.25,.5,2);
    assert.equal(display.scale,1);
    assert.equal(screen.scrollLeft,250);
    assert.equal(screen.scrollTop,300);
    input('move',.25,.5,false);
    assert.deepEqual(moves.at(-1),[500,600]);
    input('pinch',.25,.5,.25,.5,25);
    assert.equal(display.scale,3);
    window.dispatchEvent(new Event('resize'));
    assert.equal(display.scale,.5);
    assert.equal(screen.scrollTop,0);
    assert.equal(screen.scrollLeft,0);
    assert.equal(updates,3);
});

test('captured pad zoom follows the current Mac cursor and ignores invalid scale', () => {
    const {input, display, screen, moves, keys} = fixture();
    input('move',.75,.25,false);
    for (const invalid of [NaN, 0, Infinity, -1]) input('zoomAtPointer',invalid);
    assert.equal(display.scale,.5);
    input('zoomAtPointer',2);
    assert.equal(display.scale,1);
    assert.equal(screen.scrollLeft,750);
    assert.equal(screen.scrollTop,150);
    input('move',.75,.25,false);
    assert.deepEqual(moves.at(-1),[1500,300]);
    input('zoomAtPointer',.5);
    assert.equal(display.scale,.5);
    assert.equal(screen.scrollLeft,0);
    assert.equal(screen.scrollTop,0);
    assert.deepEqual(keys,[]);
});

for (const timing of ['before','after']) {
    test('standard display change resets pinch only on real resize, display info ' + timing + ' resize', async () => {
        const {input, rfb, display, screen, moves} = fixture();
        input('move',.75,.25,false);
        input('zoomAtPointer',3);
        const announce = () => rfb.dispatchEvent(new Event('arddisplayinfo'));
        announce();
        if (timing === 'before') {
            // The legacy handler calls _resize even for the same dimensions.
            display.scale = 1;
            screen.scrollLeft = 1000; // browser clamps to the temporarily narrower canvas
        }
        await Promise.resolve();
        assert.equal(display.scale,1.5);
        assert.equal(screen.scrollLeft,1500);
        assert.equal(screen.scrollTop,300);

        // DisplayInfo emits before _resize, DisplayInfo2 afterwards. With
        // scaleViewport off, noVNC sets scale to 1 on a server resize.
        if (timing === 'before') announce();
        rfb._fbWidth = 4000;
        rfb._fbHeight = 1600;
        display.scale = 1;
        if (timing === 'after') announce();
        await Promise.resolve();
        assert.equal(display.scale,.25);
        assert.equal(screen.scrollLeft,0);
        assert.equal(screen.scrollTop,0);
        input('zoomAtPointer',2);
        assert.equal(display.scale,.5);
        assert.equal(screen.scrollLeft,750);
        assert.equal(screen.scrollTop,0);
        input('move',.75,1/3,false);
        assert.deepEqual(moves.at(-1),[1500,200]);
        announce();
        await Promise.resolve();
        assert.equal(display.scale,.5);
    });
}

test('DesktopSize without ARD display info resets real changes and retains the pointer hotspot', () => {
    const {input, rfb, display, screen, moves, cursor, watched, mutate} = fixture();
    input('move',.75,.25,false);
    input('zoomAtPointer',3);
    mutate('width'); // same framebuffer, no reset
    assert.equal(display.scale,1.5);
    assert.equal(screen.scrollLeft,1500);
    // Standard -223 changes the canvas before forcing scale=1 on an unscaled viewport.
    rfb._fbWidth = 4000;
    rfb._fbHeight = 1600;
    display.scale = 1;
    mutate('height');
    assert.equal(display.scale,.25);
    assert.equal(screen.scrollLeft,0);
    assert.equal(screen.scrollTop,0);
    assert.equal(cursor.style.transform,'translate3d(748px,198px,0)');
    input('zoomAtPointer',2);
    assert.equal(display.scale,.5);
    assert.equal(screen.scrollLeft,750);
    assert.deepEqual(moves,[[750,150]]);
    rfb.dispatchEvent(new Event('disconnect'));
    assert.equal(watched.size,0);
});

test('display info waits for HP presentation and never resizes after disconnect', async () => {
    const {input, rfb, display, screen, mutate} = fixture();
    input('zoomAtPointer',3);
    rfb._ardHp = {};
    rfb._fbWidth = 4000;
    mutate('width');
    rfb.dispatchEvent(new Event('arddisplayinfo'));
    await Promise.resolve();
    assert.equal(display.scale,1.5);
    rfb.dispatchEvent(new Event('ardhpresized'));
    assert.equal(display.scale,.25);
    assert.equal(screen.scrollLeft,0);
    rfb._ardHp = null;
    input('zoomAtPointer',2);
    rfb._fbHeight = 3200;
    rfb.dispatchEvent(new Event('arddisplayinfo'));
    rfb.dispatchEvent(new Event('disconnect'));
    await Promise.resolve();
    assert.equal(display.scale,.5);
    for (const event of ['arddisplayinfo','ardhpresized']) {
        assert.equal(getEventListeners(rfb,event).length,0);
    }
});

test('a short Mac desktop is centered in the space above the phone keyboard', () => {
    const {input, display, screen, canvas, moves} = fixture({}, {width:1000, height:220});
    input('inset',.5);
    assert.equal(screen.style.transform,'translateY(-150px)');
    assert.equal(canvas.getBoundingClientRect().top,40);
    input('move',.5,.25,false);
    assert.deepEqual(moves.at(-1), [500,110]);
    input('inset',.5);
    assert.equal(canvas.getBoundingClientRect().top,40);
    input('inset',0);
    assert.equal(canvas.getBoundingClientRect().top,190);
    assert.equal(display.scale,.5);
});

test('a tall Mac desktop uses the letterbox space before obscuring its bottom edge', () => {
    const {input, canvas} = fixture({}, {width:1000, height:470});
    input('inset',.5);
    assert.equal(canvas.getBoundingClientRect().top,0);
    input('move',0,.9,true);
    const box = canvas.getBoundingClientRect();
    assert.equal(box.top + box.height,300);
    input('inset',0);
    assert.equal(canvas.getBoundingClientRect().top,65);
});

test('keyboard occlusion locally pans the pointer into view without resizing the desktop', () => {
    const {input, display, screen, moves} = fixture();
    input('move',.4,.9,false);
    input('inset',.5);
    assert.equal(screen.style.transform,'translateY(-288px)');
    input('move',.4,.42,false);
    assert.deepEqual(moves.at(-1),[400,540]);
    input('inset',0);
    assert.equal(screen.style.transform,'');
    assert.equal(display.scale,.5);
});

test('IME requests require a click and a text cursor, hover never opens the keyboard', async () => {
    const {input, keyboard, rfb} = fixture();
    rfb._ardCurrentCursorId = 1;
    input('move',.3,.3,false);
    await setTimeout(205);
    assert.deepEqual(keyboard,[]);
    input('button',1);
    input('button',0);
    await setTimeout(205);
    rfb._ardCurrentCursorId = 0;
    input('button',1);
    input('button',0);
    await setTimeout(205);
    assert.deepEqual(keyboard,[true,false]);
});

test('custom I-beam recognition rejects a solid block and off-center hotspots', () => {
    const bitmap = {w:12,h:20,hotx:6,hoty:10,rgbaPixels:new Uint8Array(12*20*4)};
    const rfb = {_ardCurrentCursorId:1500,_cursorImage:bitmap};
    for (let y = 0; y < bitmap.h; y++) {
        for (let x = 0; x < bitmap.w; x++) {
            if (y < 2 || y >= 18 || (x >= 5 && x <= 6)) bitmap.rgbaPixels[(y * 12 + x) * 4 + 3] = 255;
        }
    }
    assert.equal(textCursor(rfb),true);
    bitmap.hotx = 0;
    assert.equal(textCursor(rfb),false);
    bitmap.hotx = 6;
    bitmap.rgbaPixels.fill(255);
    assert.equal(textCursor(rfb),false);
});
