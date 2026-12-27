import { test } from 'node:test';
import { deepEqual, equal, notEqual } from 'node:assert/strict';
import { registerHooks } from 'node:module';

// Resolve shared modules just as the Android viewer bundle does.
// This test never opens a socket. The parser receives plaintext RFB updates.
const android = new URL('../viewer/', import.meta.url);
const shared = new URL('../../vendor/viewer/', import.meta.url);
registerHooks({
    resolve(specifier, context, next) {
        if (context.parentURL?.startsWith(android.href) && specifier.startsWith('./ard/')) {
            return {url:new URL(specifier, shared).href, shortCircuit:true};
        }
        return next(specifier, context);
    },
});

// Copy pixels synchronously as a canvas would. Retain the submitted image
// references separately to verify reuse. CopyRect can overlap its source.
class Canvas {
    width = 0;
    height = 0;
    style = {};
    writes = [];
    copies = 0;
    getContext() { return this; }
    get pixels() {
        if (this.store?.length !== this.width * this.height * 4) {
            this.store = new Uint8ClampedArray(this.width * this.height * 4);
        }
        return this.store;
    }
    getImageData(x, y, w, h) {
        const data = new Uint8ClampedArray(w * h * 4);
        for (let i = 0; i < h; i++) {
            const start = ((y + i) * this.width + x) * 4;
            data.set(this.pixels.subarray(start, start + w * 4), i * w * 4);
        }
        return {data, width:w, height:h};
    }
    putImageData(image, x, y) {
        this.writes.push(image);
        this.paint(image, x, y);
    }
    paint(image, x, y) {
        const bytes = Math.min(image.width, this.width - x) * 4;
        for (let i = 0; i < Math.min(image.height, this.height - y); i++) {
            const start = i * image.width * 4;
            this.pixels.set(image.data.subarray(start, start + bytes), ((y + i) * this.width + x) * 4);
        }
    }
    drawImage(src, x, y, w, h, dx, dy) {
        this.copies++;
        if (w === undefined) this.paint(src, x, y);
        else this.paint(src.getImageData(x, y, w, h), dx, dy);
    }
    fillRect(x, y, w, h) {
        const rgba = [...this.fillStyle.match(/\d+/g).map(Number), 255];
        for (let i = 0; i < h; i++) for (let j = 0; j < w; j++) {
            this.pixels.set(rgba, ((y + i) * this.width + x + j) * 4);
        }
    }
    pixel(x, y) { return [...this.getImageData(x,y,1,1).data]; }
}
Object.assign(globalThis, {
    window:globalThis, location:{search:''}, addEventListener() {}, MutationObserver:class {},
    ImageData:class {
        constructor(data, width, height) {
            equal(data.length, width * height * 4);
            Object.assign(this, {data, width, height});
        }
    },
    document:{
        documentElement:{}, addEventListener() {}, getElementById() { return null; },
        body:{appendChild(node) { node.parentNode = this; }, removeChild() {}},
        createElement(name) { return name === 'canvas' ? new Canvas() : {style:{}, appendChild() {}, offsetWidth:1}; },
    },
});
const {default:RFB} = await import('../../vendor/viewer/noVNC/core/rfb.js');
const {default:Websock} = await import('../../vendor/viewer/noVNC/core/websock.js');
const {default:Display} = await import('../../vendor/viewer/noVNC/core/display.js');
const {default:RawDecoder} = await import('../../vendor/viewer/noVNC/core/decoders/raw.js');
const {default:CopyRect} = await import('../../vendor/viewer/noVNC/core/decoders/copyrect.js');
const {install} = await import('../viewer/android.js');

function viewer(w=12, h=9, {android=true, nativeRaw=false}={}) {
    const front = new Canvas();
    const display = new Display(front);
    const back = display._backbuffer;
    display.resize(w, h);
    front.copies = 0;
    const sock = new Websock();
    sock.init();
    const rfb = Object.assign(Object.create(RFB.prototype), {
        _listeners:new Map(), _rfbConnectionState:'connected', _enabledContinuousUpdates:true,
        _fbWidth:w, _fbHeight:h, _fbDepth:24, _FBU:{rects:0,encoding:null}, _sock:sock,
        _display:display, _decoders:{0:new RawDecoder(), 1:new CopyRect()},
        _fail(reason) { throw Error(reason); },
    });
    sock.on('message', () => rfb._handleMessage());
    if (android) {
        window.Hu = {post() {}, nativeRaw};
        const ui = {connect() { this.rfb = rfb; }};
        install(ui, false, {});
        ui.connect();
    }
    return {display, front, back, rfb, feed:data => sock._recvMessage({data})};
}

function rect(x, y, w, h, type, bytes=Buffer.alloc(0)) {
    const header = Buffer.alloc(12);
    [x,y,w,h].forEach((n,i) => header.writeUInt16BE(n,i*2));
    header.writeInt32BE(type,8);
    return Buffer.concat([header, bytes]);
}
const rgba = c => [c, c+1, c+2, 255];
const raw = (x,y,w,h,c) => rect(x,y,w,h,0,Buffer.alloc(w*h*4,Buffer.from([c,c+1,c+2,0])));
const update = (...items) => Buffer.concat([Buffer.from([0,0,0,items.length]), ...items]);

function nativeViewer(t) {
    const screen = new EventTarget();
    const doc = new EventTarget();
    const packets = [];
    let now = 0;
    t.mock.method(performance, 'now', () => now);
    const port = {postMessage(buffer) {
        const [id,op] = new Int32Array(buffer,0,2);
        const words = op === 15 ? 7 : buffer.byteLength / 4;
        packets.push({id, op, args:[...new Int32Array(buffer,8,words - 2)], data:new Uint8Array(buffer,words * 4)});
    }};
    const env = {
        HuMedia:port, innerWidth:400, innerHeight:240, devicePixelRatio:2,
        ResizeObserver:class { observe() {} disconnect() {} },
        MutationObserver:class { observe() {} disconnect() {} },
        getComputedStyle() { return {visibility:'visible',opacity:'1',display:'block'}; },
        addEventListener:screen.addEventListener.bind(screen),
        document:{...document, addEventListener:doc.addEventListener.bind(doc),
            documentElement:{classList:{toggle() {}}}, getElementById() { return {}; }},
    };
    for (const [key,value] of Object.entries(env)) {
        const original = Object.getOwnPropertyDescriptor(globalThis,key);
        Object.defineProperty(globalThis,key,{configurable:true,writable:true,value});
        t.after(() => original ? Object.defineProperty(globalThis,key,original) : delete globalThis[key]);
    }
    const v = viewer(320,180,{nativeRaw:true});
    v.front.pixels.fill(255); // Previously rendered opaque desktop.
    const box = {left:40, top:30, right:360, bottom:210};
    const styles = new Set();
    v.front.getBoundingClientRect = () => box;
    v.front.classList = {add:key => styles.add(key), remove:key => styles.delete(key)};
    v.rfb._ardEncryptionEnabled = true;
    const show = () => styles.has('huNativeTarget');
    const push = (n,x=40) => { now += 16; v.feed(update(raw(x,12,10,8,n))); };
    const start = () => { for (let n=0; n<8; n++) push(n); };
    const ack = n => port.onmessage({data:[packets[0].id,14,n].join(' ')});
    return {...v,box,screen,doc,packets,start,push,show,ack,tick:delta => now += delta};
}

test('native desktop seeds the complete image, bounds outstanding swaps and waits for reveal', t => {
    const {packets, start, push, ack, show, front, rfb} = nativeViewer(t);
    start();
    deepEqual(packets.map(p => p.op), [14,15]);
    deepEqual(packets[0].args, [320,180,80,60,640,360]);
    deepEqual(packets[1].args, [1,0,0,320,180]);
    deepEqual([...packets[1].data.slice(0,4)], [255,255,255,255]);
    const at = (320*12+40)*4;
    deepEqual([...packets[1].data.slice(at,at+4)], rgba(7));
    push(19);
    push(20);
    equal(packets.length,2);
    ack(1);
    equal(show(), false);
    deepEqual(packets[2].args,[2,40,12,10,8]);
    deepEqual([...packets[2].data.slice(0,4)],rgba(20));
    ack(2);
    equal(show(), true);
    for (let i=21;i<=25;i++) push(i);
    equal(packets.length, 4);
    deepEqual([...packets[3].data.slice(0,4)],rgba(21));
    ack(3);
    deepEqual([...packets[4].data.slice(0,4)],rgba(25));
    deepEqual(front.pixel(40,12),rgba(25));
    rfb.dispatchEvent(new Event('disconnect'));
    equal(show(),false);
    equal(packets.at(-1).op,16);
    ack(4);
    equal(packets.length,6);
});

test('do not promote a partially transparent desktop to an opaque layer', t => {
    const {front, packets, start} = nativeViewer(t);
    front.pixels[front.pixels.length - 1] = 254;
    start();
    equal(packets.length,0);
});

test('do not reveal a stale second swap while a newer patch waits', t => {
    const {start, push, show, ack, rfb, packets} = nativeViewer(t);
    start();
    ack(1);
    for (let i = 2; i <= 5; i++) push(i);
    ack(2);
    equal(show(),false);
    equal(packets.length,4);
    deepEqual([...packets.at(-1).data.slice(0,4)],rgba(5));
    ack(3);
    equal(show(),true);
    rfb.dispatchEvent(new Event('disconnect'));
});

test('continuous updates can hand off after a recent swap, even without an idle frame', t => {
    const {start,push,show,ack,rfb,packets,tick} = nativeViewer(t);
    start();
    push(41);
    ack(1);
    push(42);
    ack(2);
    tick(55);
    push(43);
    ack(3);
    equal(show(),false); // The last swap is old even though the new patch is fresh.
    push(44);
    ack(4);
    equal(show(),true);
    deepEqual([...packets.at(-1).data.slice(0,4)],rgba(44));
    rfb.dispatchEvent(new Event('disconnect'));
});

test('do not hand off while a second region still waits for submission', t => {
    const {start,push,show,ack,rfb} = nativeViewer(t);
    start();
    push(41);
    ack(1);
    push(42);
    ack(2);
    push(43,120);
    push(44);
    ack(3);
    equal(show(),false);
    ack(4);
    ack(5);
    equal(show(),true);
    rfb.dispatchEvent(new Event('disconnect'));
});

for (const reason of [1,2]) {
    test('native teardown permits a retry only for a transient loss, reason ' + reason, t => {
        const {start,push,show,ack,packets,tick,rfb} = nativeViewer(t);
        start();
        push(41);
        ack(1);
        ack(2);
        equal(show(),true);
        window.HuMedia.onmessage({data:[packets[0].id,5,reason].join(' ')});
        equal(show(),false);
        equal(packets.at(-1).op,16);
        tick(3300);
        start();
        equal(packets.at(-1).op,reason === 2 ? 15 : 16);
        rfb.dispatchEvent(new Event('disconnect'));
    });
}

test('transient geometry rejection before the first swap allows a fresh seed after cooldown', t => {
    const {start,push,show,packets,tick,rfb,front} = nativeViewer(t);
    const reply = (id, op, value) => window.HuMedia.onmessage({data:[id,op,value].join(' ')});
    start();
    const old = packets[0].id;
    push(44); // Waiting behind the seed. The fallback canvas already has these pixels.
    reply(old,5,2);
    deepEqual(packets.map(p => p.op),[14,15,16]);
    deepEqual(front.pixel(40,12),rgba(44));
    equal(show(),false);
    tick(2800);
    start();
    equal(packets.length,3);
    tick(100);
    start();
    const current = packets.at(-1).id;
    notEqual(current,old);
    deepEqual(packets.at(-1).args,[1,0,0,320,180]);
    reply(old,5,1);
    reply(old,14,1);
    push(45);
    equal(packets.length,5);
    reply(current,14,1);
    equal(show(),false);
    reply(current,14,2);
    equal(show(),true);
    rfb.dispatchEvent(new Event('disconnect'));
});

test('a responsive hidden layer can finish warming after the first watchdog tick', t => {
    const {start, push, show, ack, packets, tick, rfb} = nativeViewer(t);
    let expire;
    t.mock.method(globalThis, 'setTimeout', callback => { expire = callback; return 1; });
    t.mock.method(globalThis, 'clearTimeout', () => {});
    start();
    push(12);
    ack(1);
    for (let i = 2; i <= 9; i++) {
        tick(55);
        push(i + 20);
        ack(i);
    }
    // The ninth acknowledgement arrived after 500 ms. Swaps have kept
    // completing but the plane was never fresh enough to take over.
    expire();
    equal(show(), false);
    equal(packets.at(-1).op, 15);
    tick(8);
    ack(10);
    equal(show(), true);
    rfb.dispatchEvent(new Event('disconnect'));
});

test('an indefinitely lagging warmup yields to the canvas and can retry after cooldown', t => {
    const {start, push, show, ack, packets, tick, rfb} = nativeViewer(t);
    let expire;
    t.mock.method(globalThis, 'setTimeout', callback => { expire = callback; return 1; });
    t.mock.method(globalThis, 'clearTimeout', () => {});
    start();
    push(12);
    ack(1);
    for (let i = 2; i <= 17; i++) {
        tick(120);
        push(i + 20);
        ack(i);
    }
    expire();
    equal(show(), false);
    equal(packets.at(-1).op, 16);
    tick(3010);
    start();
    equal(packets.filter(p => p.op === 14).length, 2);
    equal(packets.at(-1).args[0], 1);
    rfb.dispatchEvent(new Event('disconnect'));
});

test('an unresponsive swap still times out and cannot enter a retry loop', t => {
    const {start, ack, packets, tick, rfb} = nativeViewer(t);
    let expire;
    t.mock.method(globalThis, 'setTimeout', callback => { expire = callback; return 1; });
    t.mock.method(globalThis, 'clearTimeout', () => {});
    start();
    tick(501);
    expire();
    ack(1);
    tick(60100);
    start();
    deepEqual(packets.map(p => p.op), [14,15,16]);
    rfb.dispatchEvent(new Event('disconnect'));
});

test('acknowledged seed without follow-up updates releases its unused layer', t => {
    const {start, ack, packets, tick} = nativeViewer(t);
    let expire;
    t.mock.method(globalThis, 'setTimeout', callback => { expire = callback; return 1; });
    t.mock.method(globalThis, 'clearTimeout', () => {});
    start();
    ack(1);
    tick(510);
    expire();
    deepEqual(packets.map(p => p.op),[14,15,16]);
});

test('a tiny pointer update survives coalescing of a different moving rectangle', t => {
    const {packets,start,push,ack,show,rfb} = nativeViewer(t);
    start();
    push(21);
    push(31,120);
    push(41);
    ack(1);
    deepEqual(packets[2].args,[2,120,12,10,8]);
    deepEqual([...packets[2].data.slice(0,4)],rgba(31));
    ack(2);
    deepEqual(packets[3].args,[3,40,12,10,8]);
    deepEqual([...packets[3].data.slice(0,4)],rgba(41));
    equal(show(),false);
    ack(3);
    equal(show(),true);
    rfb.dispatchEvent(new Event('disconnect'));
});

test('a fresh stable viewport can resume after a cooldown without accepting old replies', t => {
    const {packets,start,push,ack,show,rfb,screen,box,tick} = nativeViewer(t);
    start();
    ack(1);
    push(80);
    ack(2);
    box.left++;
    screen.dispatchEvent(new Event('huviewport'));
    equal(show(),false);
    start();
    equal(packets.at(-1).op,16);
    tick(3500);
    start();
    const id = packets.at(-1).id;
    notEqual(id,packets[0].id);
    deepEqual(packets.at(-1).args,[1,0,0,320,180]);
    ack(1); // Late callback for the old channel must not advance the new one.
    push(81);
    equal(packets.at(-1).args[0],1);
    window.HuMedia.onmessage({data:[id,14,1].join(' ')});
    window.HuMedia.onmessage({data:[id,14,2].join(' ')});
    equal(show(),true);
    rfb.dispatchEvent(new Event('disconnect'));
});

for (const [width,height] of [[2048,1024],[8193,32],[64,8193]]) {
    test(`an oversized ${width}x${height} desktop can shrink and start a fresh RAW streak`, t => {
        const {start,push,packets,rfb,display,front} = nativeViewer(t);
        const resize = (w,h) => {
            rfb._fbWidth = w;
            rfb._fbHeight = h;
            display.resize(w,h);
            front.pixels.fill(255);
        };
        resize(width,height);
        start();
        equal(packets.length,0);
        resize(320,180);
        for (let i=0;i<7;i++) push(i);
        equal(packets.length,0);
        push(7);
        deepEqual(packets.map(p => p.op),[14,15]);
        deepEqual(packets[1].args,[1,0,0,320,180]);
        rfb.dispatchEvent(new Event('disconnect'));
    });
}

for (const phase of ['seed pending','before reveal','visible','viewport event']) {
    test('a same-box resolution change retires the native texture (' + phase + ')', t => {
        const {start,push,ack,show,rfb,display,front,screen,packets,tick} = nativeViewer(t);
        start();
        if (phase !== 'seed pending') ack(1);
        push(50);
        if (phase === 'visible' || phase === 'viewport event') ack(2);
        // A standalone DisplayInfo2 changes the framebuffer without an FBU.
        // The CSS box and device pixel ratio stay exactly the same.
        rfb._fbWidth = 640;
        rfb._fbHeight = 360;
        display.resize(640,360);
        const count = packets.length;
        if (phase === 'seed pending') ack(1);
        if (phase === 'before reveal') ack(2);
        if (phase === 'viewport event') screen.dispatchEvent(new Event('huviewport'));
        if (phase === 'visible') {
            push(51,120); // In bounds even on the old, half-size texture.
            deepEqual(front.pixel(120,12),rgba(51));
        }
        equal(show(),false);
        deepEqual(packets.slice(count).map(p => p.op),[16]);
        front.pixels.fill(255);
        tick(3300);
        start();
        deepEqual(packets.at(-1).args,[1,0,0,640,360]);
        notEqual(packets.at(-1).id,packets[0].id);
        rfb.dispatchEvent(new Event('disconnect'));
    });
}

for (const cause of ['mixed','pan','hidden','stale swap','disjoint backlog','HP']) {
    test('native desktop immediately restores canvas on ' + cause, t => {
        const {start, push, ack, show, packets, screen, doc, box, rfb, front, feed} = nativeViewer(t);
        start();
        ack(1);
        push(55);
        ack(2);
        equal(show(),true);
        switch (cause) {
            case 'mixed':
                feed(update(raw(4,5,3,3,30),raw(6,7,5,5,40)));
                deepEqual(front.pixel(4,5),rgba(30));
                deepEqual(front.pixel(6,7),rgba(40));
                break;
            case 'pan':
                box.left--;
                screen.dispatchEvent(new Event('huviewport'));
                break;
            case 'hidden':
                document.hidden = true;
                doc.dispatchEvent(new Event('visibilitychange'));
                break;
            case 'stale swap': ack(1); break;
            case 'disjoint backlog':
                for (let n=0;n<6;n++) push(60+n,10+n*20);
                deepEqual(front.pixel(90,12),rgba(64));
                break;
            case 'HP': rfb._ardHp = {}; push(90); break;
        }
        equal(show(),false);
        equal(packets.at(-1).op,16);
        const length = packets.length;
        start();
        equal(packets.length,length);
    });
}

test('no native projection before encryption, during virtual startup or for a slow-changing desktop', t => {
    const {start, rfb, packets, tick, push} = nativeViewer(t);
    rfb._ardEncryptionEnabled = false;
    start();
    rfb._ardEncryptionEnabled = rfb._ardVirtualMediaPending = true;
    start();
    rfb._ardVirtualMediaPending = false;
    for (let i=0;i<12;i++) { tick(200); push(i); }
    equal(packets.length,0);
});

test('without the Android adapter, noVNC still buffers and flips individual scanlines', () => {
    const {front, back, feed} = viewer(12,9,{android:false});
    const frame = update(raw(1,2,4,3,65));
    feed(frame.subarray(0,-16));
    equal(back.writes.length,2);
    equal(front.writes.length + front.copies,0);
    feed(frame.subarray(-16));
    equal(back.writes.length,3);
    equal(front.copies,1);
    deepEqual(front.pixel(4,4),rgba(65));
});

test('fragmented one-rectangle updates commit once, with bounded storage', () => {
    const {front, back, feed} = viewer(960,600);
    const frame = update(raw(352,204,256,192,12));
    feed(frame.subarray(0,frame.length-1));
    equal(front.writes.length + front.copies + back.writes.length, 0);
    feed(frame.subarray(-1));
    deepEqual(front.pixel(352,204),rgba(12));
    feed(update(raw(352,204,256,192,27)));
    deepEqual(front.pixel(607,395),rgba(27));
    equal(front.writes.length,2);
    equal(front.copies,0);
    equal(back.writes.length,0);
    equal(back.copies, 0);
    equal(front.writes[0],front.writes[1]);
    for (const size of [2, 31, 128, 256]) feed(update(raw(0,0,size,size,57)));
    deepEqual(front.pixel(255,255),rgba(57));
    deepEqual(front.pixel(352,204),rgba(27));
    equal(new Set(front.writes.map(img => img.data.buffer)).size,1);
    equal(front.writes[0].data.buffer.byteLength,256*1024);
});

test('all four byte alignments preserve every RGB sample and replace the pad with opaque alpha', () => {
    const android = viewer();
    const classic = viewer(12,9,{android:false});
    for (let offset = 0; offset < 4; offset++) {
        // Equal pixel counts with different row strides must not share a stale ImageData shape.
        const [w,h] = offset % 2 ? [4,6] : [6,4];
        const data = Buffer.alloc(w*h*4);
        for (let i = 0; i < data.length; i++) data[i] = 37*i + 59*offset;
        // Prefix Bell messages to vary the receive queue's byte alignment.
        const message = Buffer.concat([Buffer.alloc(offset,2),update(rect(offset,1,w,h,0,data))]);
        android.feed(message);
        classic.feed(message);
        deepEqual(android.front.pixels,classic.front.pixels);
        for (let i = 3; i < data.length; i += 4) data[i] = 255;
        deepEqual(Buffer.from(android.front.getImageData(offset,1,w,h).data),data);
    }
    equal(android.front.writes.length,4);
    deepEqual(android.display.getImageData().data,classic.display.getImageData().data);
});

test('mixed RAW, pending LastRect, CopyRect and smaller viewport preserve previous colors', () => {
    const {front, back, display, feed} = viewer();
    feed(update(raw(0,0,4,2,11)));
    feed(update(raw(7,4,3,4,74)));
    deepEqual([...display.getImageData().data], [...front.pixels]);
    feed(update(rect(1,0,4,2,1,Buffer.from([0,0,0,0]))));
    equal(back.copies,3);
    deepEqual(front.pixel(4,1),rgba(11));
    deepEqual(front.pixel(9,7),rgba(74));
    const pair = update(raw(1,1,2,1,92), raw(7,4,1,1,28));
    feed(pair.subarray(0,-1));
    deepEqual(front.pixel(1,1),rgba(11));
    feed(pair.subarray(-1));
    deepEqual(front.pixel(1,1),rgba(92));
    deepEqual(front.pixel(7,4),rgba(28));
    const marker = update(raw(1,1,2,1,66), rect(0,0,0,0,-224));
    marker.writeUInt16BE(65535,2);
    feed(marker.subarray(0,-12));
    deepEqual(front.pixel(1,1),rgba(92));
    feed(marker.subarray(-12));
    deepEqual(front.pixel(1,1),rgba(66));
    feed(update(raw(6,4,2,1,55)));
    display.clipViewport = true;
    display.viewportChangeSize(6,4);
    display.viewportChangePos(6,4);
    deepEqual(front.pixel(0,0),rgba(55));
    feed(update(raw(6,4,1,1,12)));
    deepEqual(front.pixel(0,0),rgba(12));
    display.clipViewport = false;
    display.resize(16,11);
    deepEqual(front.pixel(1,1),rgba(66));
    deepEqual(front.pixel(6,4),rgba(12));
    deepEqual(front.pixel(7,4),rgba(55));
    feed(update(raw(4,5,2,2,71)));
    display.resize(9,8);
    deepEqual(front.pixel(5,6),rgba(71));
});

test('direct patches preserve translucent gaps and retain at most eight dirty regions', () => {
    const {front, back, display, feed} = viewer(36,6);
    // A composited target pixel need not match the translucent source.
    back.pixels.set([10,20,30,63],4);
    front.pixels.set([80,90,100,255],4);
    for (let i = 0; i < 16; i++) feed(update(raw(2*i,0,1,1,10+i)));
    equal(front.writes.length,16);
    equal(back.copies,8);
    feed(update(raw(30,0,1,1,93)));
    equal(back.copies,8);
    const snapshot = display.getImageData();
    equal(back.copies,16);
    deepEqual([...snapshot.data.slice(4,8)],[10,20,30,63]);
    deepEqual(front.pixel(1,0),[80,90,100,255]);
    for (let i = 0; i < 16; i++) {
        const color = rgba(i === 15 ? 93 : 10+i);
        deepEqual(front.pixel(2*i,0),color);
        deepEqual(back.pixel(2*i,0),color);
    }
});

test('CopyRect samples an unsaved RAW source and mixed updates commit atomically', () => {
    const {front, back, feed} = viewer();
    feed(update(raw(0,0,3,1,82)));
    feed(update(raw(2,0,2,1,77)));
    equal(back.copies,0);
    const move = rect(1,0,4,1,1,Buffer.from([0,0,0,0]));
    feed(update(move));
    deepEqual(front.pixel(2,0),rgba(82));
    deepEqual(front.pixel(3,0),rgba(77));
    deepEqual(front.pixel(4,0),rgba(77));
    const mixed = update(raw(0,0,2,1,21),move,raw(4,0,1,1,45));
    feed(mixed.subarray(0,-1));
    deepEqual(front.pixel(0,0),rgba(82));
    deepEqual(front.pixel(4,0),rgba(77));
    feed(mixed.subarray(-1));
    deepEqual(front.pixel(0,0),rgba(21));
    deepEqual(front.pixel(2,0),rgba(21));
    deepEqual(front.pixel(3,0),rgba(82));
    deepEqual(front.pixel(4,0),rgba(45));
    equal(front.writes.length,2);
});

test('progressive stripes stay hidden until complete and asynchronous operations retain order', async () => {
    const {front, back, display, feed, rfb} = viewer(512,300);
    feed(update(raw(0,0,2,2,10)));
    const large = update(raw(0,0,512,256,11));
    feed(large.subarray(0,16 + 65536 * 4));
    deepEqual(front.pixel(1,1),rgba(10));
    deepEqual(back.pixel(1,1),rgba(11));
    feed(large.subarray(16 + 65536 * 4));
    deepEqual(front.pixel(1,1),rgba(11));
    deepEqual(front.pixel(511,255),rgba(11));
    equal(front.writes.length,1);
    feed(update(raw(5,5,1,1,35)));
    display.fillRect(1,2,1,1,[12,22,32]);
    display.flip();
    deepEqual(front.pixel(1,2),[12,22,32,255]);
    deepEqual(front.pixel(5,5),rgba(35));
    feed(update(raw(5,5,1,1,46)));
    const img = Object.assign(new EventTarget(), {complete:false, width:1, height:1, data:Uint8Array.from(rgba(14))});
    display._renderQPush({type:'img', img, x:5,y:5, width:1,height:1});
    const tile = Uint8Array.from(rgba(32));
    const socket = {rQwait:() => false, rQshiftBytes:() => tile};
    equal(rfb._decoders[0].decodeRect(6,5,1,1,socket,display,24),true);
    tile.fill(0);
    display.flip();
    equal(display.pending(),true);
    deepEqual(front.pixel(5,5),rgba(46));
    img.complete = true;
    img.dispatchEvent(new Event('load'));
    await display.flush();
    deepEqual(front.pixel(5,5),rgba(14));
    deepEqual(front.pixel(6,5),rgba(32));
});

test('HP and low-depth input bypass the Android RAW presenter', () => {
    const {front, back, feed, rfb} = viewer();
    rfb._ardHpAllowed = true;
    feed(update(raw(0,0,2,2,11)));
    rfb._ardHpAllowed = false;
    rfb._ardHp = {};
    feed(update(raw(0,0,2,2,36)));
    rfb._ardHp = null;
    rfb._fbDepth = 8;
    feed(update(rect(1,1,1,1,0,Buffer.of(0x03))));
    equal(front.writes.length,0);
    equal(front.copies,3);
    notEqual(back.writes[0],back.writes[1]);
    deepEqual(front.pixel(0,0),rgba(36));
    deepEqual(front.pixel(1,1),[255,0,0,255]);
});

// Keep the real FBU parser and model just the two non-painting ARD cursor handlers.
function cursorViewer(t) {
    const v = nativeViewer(t);
    v.rfb._rfbAppleARD = true;
    v.rfb._decoders[1100] = {decodeRect:() => true};
    v.rfb._decoders[1104] = {decodeRect(x,y,w,h,sock) {
        if (sock.rQwait('predefined cursor',8)) return false;
        sock.rQskipBytes(8);
        return true;
    }};
    return {...v, position:rect(42,12,0,0,1100), shape:rect(0,0,0,0,1104,Buffer.alloc(8))};
}

test('single ARD cursor FBUs preserve RAW streak and visible layer without adding swaps', t => {
    const {feed,push,position,shape,packets,ack,show,box,rfb} = cursorViewer(t);
    for (let i = 0; i < 10; i++) feed(update(position));
    for (let i = 0; i < 7; i++) {
        push(i);
        feed(update(position));
    }
    equal(packets.length,0);
    const alpha = update(shape);
    feed(alpha.subarray(0,-1));
    feed(alpha.subarray(-1));
    push(7);
    deepEqual(packets.map(p => p.op),[14,15]);
    ack(1);
    feed(update(position));
    push(8);
    ack(2);
    feed(update(shape));
    feed(update(position));
    equal(show(),true);
    deepEqual(packets.map(p => p.op),[14,15,15]);
    box.left++;
    feed(update(position));
    equal(show(),false);
    equal(packets.at(-1).op,16);
    rfb.dispatchEvent(new Event('disconnect'));
    equal('singleEncoding' in rfb._FBU,false);
});

for (const cause of ['mixed cursor and RAW','LastRect','empty FBU','virtual gate']) {
    test('cursor exemption does not apply to ' + cause, t => {
        const {start,ack,push,show,feed,position,packets,rfb} = cursorViewer(t);
        start();
        ack(1);
        push(24);
        ack(2);
        feed(update(position));
        equal(show(),true);
        switch (cause) {
            case 'mixed cursor and RAW': feed(update(raw(4,5,3,3,30),position)); break;
            case 'LastRect': feed(update(rect(0,0,0,0,-224))); break;
            case 'empty FBU': feed(update()); break;
            case 'virtual gate': rfb._ardVirtualMediaPending = true; feed(update(position)); break;
        }
        equal(show(),false);
        equal(packets.at(-1).op,16);
        rfb.dispatchEvent(new Event('disconnect'));
    });
}

test('brief retries back off but a stable visible RAW session restores the initial cooldown', t => {
    const {packets,start,push,show,rfb,box,screen,tick} = nativeViewer(t);
    function reveal() {
        start();
        equal(packets.at(-1).op,15);
        const id = packets.at(-1).id;
        const swap = n => window.HuMedia.onmessage({data:[id,14,n].join(' ')});
        swap(1);
        push(42);
        swap(2);
        equal(show(),true);
    }
    function pan() {
        box.left++;
        screen.dispatchEvent(new Event('huviewport'));
        equal(show(),false);
    }
    reveal();
    pan();
    tick(3100);
    reveal();
    pan();
    tick(3100);
    start();
    equal(packets.at(-1).op,16);
    tick(3000);
    reveal();
    tick(5100);
    pan();
    tick(3100);
    reveal();
    rfb.dispatchEvent(new Event('disconnect'));
});

test('ordinary noVNC sessions never opt into single-rectangle metadata', () => {
    const {rfb,feed} = viewer(12,9,{android:false});
    feed(update(raw(0,0,2,2,12)));
    equal('singleEncoding' in rfb._FBU,false);
});
