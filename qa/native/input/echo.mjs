// SPDX-License-Identifier: MPL-2.0
// v0.3.5 input, pasteboard and RAW decoder control in an isolated Node process.
// Only the in-memory target is synthetic. A match requires a complete update
// whose two independently checked marker bands agree.
import assert from 'node:assert/strict';
import {once} from 'node:events';
import {createConnection} from 'node:net';
import {readFileSync} from 'node:fs';
import {dirname, join} from 'node:path';
import Keyboard from '../../../vendor/viewer/noVNC/core/input/keyboard.js';
import {installStudioText} from '../../../vendor/viewer/ard/studio-text.js';
import {receiveClipboardImage, sendClipboardImage} from '../../../vendor/viewer/ard/mirra-transfer.js';

function marker(pixels) {
    let id = 0;
    for (let cell=0; cell<16; cell++) {
        const x = 352 + cell * 16 + 8;
        const p = (244 * 960 + x) * 4;
        const q = (356 * 960 + x) * 4;
        const top = pixels[p];
        const bottom = pixels[q];
        if ((top !== 16 && top !== 241) || top + bottom !== 257 ||
            pixels[p+1] !== top || pixels[p+2] !== top ||
            pixels[q+1] !== bottom || pixels[q+2] !== bottom) {
            throw Error('invalid marker band');
        }
        const bit = Number(top === 241);
        if (cell >= 2 && cell < 9) id |= bit << (cell-2);
        else if (bit !== Number(cell === 0 || cell >= 9 && cell % 2 === 1)) {
            throw Error('invalid marker guard');
        }
    }
    return id;
}

function surface(display) {
    const pixels = new Uint8Array(960 * 600 * 4);
    const blit = display.blitImage;
    let rows = 0, last = 0, expect;
    display.blitImage = (x,y,w,h,bytes,offset=0) => {
        blit();
        for (let row=0; row<h; row++) {
            const start = offset + row * w * 4;
            pixels.set(bytes.subarray(start,start+w*4), ((y+row)*960+x)*4);
        }
        if (x === 352 && w === 256) {
            assert.equal(y,204+rows,'partial or out-of-order rectangle');
            rows += h;
        }
    };
    display.flip = () => {
        if (!rows) return;
        assert.equal(rows,192,'incomplete marker');
        rows = 0;
        const id = marker(pixels);
        if (id === last) return;
        const end = process.hrtime.bigint();
        assert(expect && id === expect.id, 'unrelated or skipped frame');
        last = id;
        const done = expect;
        expect = undefined;
        clearTimeout(done.timeout);
        done.resolve(end);
    };
    return id => new Promise((resolve,reject) => {
        assert(!expect && id === ((last+1)&127));
        const timeout = setTimeout(() => reject(Error('missing marker')),10000);
        expect = {id,resolve,timeout};
    });
}

function syntheticInput(rfb, click) {
    const target = new EventTarget();
    const keyboard = rfb._keyboard = new Keyboard(target);
    keyboard.onkeyevent = rfb._handleKeyEvent.bind(rfb);
    installStudioText({current:() => rfb,sync:() => false,modifierLayout:'mco',notify() {}}).attach(rfb);
    keyboard.grab();
    return {
        submit() {
            for (const down of [true,false]) {
                if (click) {
                    rfb._handleMouse({
                        type:down ? 'mousedown' : 'mouseup', buttons:down ? 1 : 0,
                        clientX:53, clientY:79, preventDefault() {}, stopPropagation() {},
                    });
                } else {
                    target.dispatchEvent(Object.assign(new Event(down ? 'keydown' : 'keyup'),{
                        key:'a',code:'KeyA',keyCode:65,location:0,repeat:false,
                        getModifierState:() => false,
                    }));
                }
            }
        },
        close() {
            keyboard.ungrab();
            window.dispatchEvent(new Event('pagehide'));
        },
    };
}

function textReply(rfb) {
    return new Promise((resolve,reject) => {
        const timer = setTimeout(() => reject(Error('missing clipboard reply')),10000);
        rfb._writeClipboard = text => { clearTimeout(timer); resolve(text); };
        rfb.requestRemoteClipboard();
    });
}

export function bindEcho(rfb, {kind,samples,warmup,pauseMs}) {
    const waitFor = surface(rfb._display);
    const transfer = kind === 'text' || kind === 'image';
    const data = transfer ? [0,1].map(i => {
        const path = join(dirname(process.env.HU_INPUT_TRACE), 'payload-' + i);
        const bytes = readFileSync(path);
        return kind === 'text' ? bytes.toString('utf8') :
            {bytes, blob:new Blob([bytes],{type:'image/png'})};
    }) : [];
    return async () => {
        const input = transfer ? null : syntheticInput(rfb, kind === 'click');
        const markerNs = [], readNs = [], pauseNs = [];
        const port = Number(process.env.HU_INPUT_SCHEDULE);
        assert(Number.isInteger(port) && port >= 0 && port <= 65535);
        const timer = port ? createConnection(port, '127.0.0.1') : null;
        try {
            if (timer) {
                await once(timer, 'connect');
                timer.setNoDelay(true);
            }
            for (let i=0; i<warmup+samples; i++) {
                const pause = pauseMs[i%pauseMs.length];
                let waited = 0;
                if (pause) {
                    const start = process.hrtime.bigint();
                    timer.write(Buffer.of(pause));
                    const [reply] = await once(timer, 'data');
                    waited = Number(process.hrtime.bigint()-start);
                    assert(reply.length === 1 && reply[0] === pause);
                }
                if (i >= warmup) pauseNs.push(waited);
                const payload = data[i%2];
                const done = waitFor((i+1)&127);
                const start = process.hrtime.bigint();
                if (kind === 'text') rfb.forceClipboardPaste(payload);
                else if (kind === 'image') assert(await sendClipboardImage(rfb,payload.blob));
                else input.submit();
                const end = await done;
                if (i >= warmup) markerNs.push(Number(end-start));
                if (!transfer) continue;
                const readStart = process.hrtime.bigint();
                if (kind === 'text') {
                    const reply = await textReply(rfb);
                    assert(reply === payload,'text round trip');
                } else {
                    const reply = await receiveClipboardImage(rfb);
                    assert.equal(reply.type,'image/png');
                    assert(payload.bytes.equals(Buffer.from(await reply.arrayBuffer())), 'image round trip');
                }
                if (i >= warmup) readNs.push(Number(process.hrtime.bigint()-readStart));
            }
        } finally {
            timer?.destroy();
            input?.close();
        }
        if (!transfer) await textReply(rfb); // also drain the final release
        console.log('ECHO_NS='+JSON.stringify({markerNs,readNs,pauseNs}));
    };
}
