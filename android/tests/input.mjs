import test from 'node:test';
import assert from 'node:assert/strict';
import { setImmediate, setTimeout } from 'node:timers/promises';
import { installInput, textCursor } from '../viewer/input.js';

const CMD = 0xffeb;
const screenWidth = 1000, screenHeight = 600;

function fixture(hooks = {}, {width = screenWidth, height = screenHeight} = {}) {
    const keys = [], moves = [], buttons = [], wheels = [], keyboard = [];
    const paths = [];
    let cursor;
    globalThis.window = Object.assign(new EventTarget(), {
        innerWidth:screenWidth, innerHeight:screenHeight, devicePixelRatio:3,
        Hu:{keyboard:show => keyboard.push(show)},
    });
    globalThis.document = Object.assign(new EventTarget(), {
        hidden:false, body:{appendChild(node){cursor = node;}}, createElement() {
            return {
                style:{}, remove(){}, getContext:() => ({scale(){},stroke(){},fill(){}}),
            };
        },
    });
    globalThis.MutationObserver = class { observe(){} disconnect(){} };
    globalThis.Path2D = class { constructor(path) { paths.push(path); } };
    const screen = {scrollLeft:0, scrollTop:0, style:{}};
    const display = {scale:.5};
    const canvas = {
        style:{},
        getBoundingClientRect() {
            const offset = Number.parseInt(screen.style.transform?.slice('translateY('.length)) || 0;
            const w = width * 2 * display.scale, h = height * 2 * display.scale;
            return {width:w, height:h, left:Math.max(0,(screenWidth-w)/2)-screen.scrollLeft,
                top:Math.max(0,(screenHeight-h)/2)-screen.scrollTop+offset};
        },
    };
    const rfb = Object.assign(new EventTarget(), {
        _rfbAppleARD:true, _ardEncryptionEnabled:true, _ardVirtualMediaPending:false,
        _rfbConnectionState:'connected', _canvas:canvas, _screen:screen, _display:display,
        _ardCurrentCursorId:0, viewOnly:false,
        sendKey(sym, code, down) { keys.push(down ? sym : -sym); },
        _handleMouseMove(x,y) { moves.push([x,y]); },
        _handleMouseButton(x,y,b) { buttons.push([x,y,b]); },
        _handleWheel({clientX,clientY,deltaX,deltaY}) { wheels.push([clientX,clientY,deltaX,deltaY]); },
    });
    Object.defineProperty(rfb, 'scaleViewport', {set(v) {display.scale = v ? .5 : 1;}});
    const UI = {connected:true, rfb};
    installInput(UI, hooks);
    const input = window.huInput;
    input('start');
    return {input, keys, moves, buttons, wheels, keyboard, UI, rfb, screen, canvas, display, paths, cursor};
}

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
