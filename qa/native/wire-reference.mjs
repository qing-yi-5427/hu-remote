// Run with Node from any checkout. This imports the reference implementation
// only while generating test data. The native apps never load these scripts.
import {readFileSync, writeFileSync} from 'node:fs';
import {strict as assert} from 'node:assert';
import {fileURLToPath} from 'node:url';
import {parseDisplayInfo2, reconcileSelection, setDisplayBytes} from '../../vendor/viewer/ard/display-info.js';

Object.assign(globalThis, {
    window: globalThis, addEventListener(){}, MutationObserver: class {},
    document: {
        documentElement: {}, body: { appendChild(item){item.parentNode=this;}, removeChild(){} },
        createElement(){return {style:{}, appendChild(){}, offsetWidth:1};},
        getElementById(){return null;},
    },
});
const {default:RFB} = await import('../../vendor/viewer/noVNC/core/rfb.js');
const {default:Websock} = await import('../../vendor/viewer/noVNC/core/websock.js');
await import('../../vendor/viewer/ard/ard-patch.js');
const source = path => readFileSync(new URL(path,import.meta.url),'utf8');
const inputs = source('../../android/viewer/input.js');
const magnify = Function(inputs.slice(inputs.indexOf('const BEGAN ='), inputs.indexOf('export function textCursor')) +
    '\nreturn sendMagnify;')();
const lines = [];
const hex = b => Buffer.from(b).toString('hex') || '-';
const sock = new Websock();
let output = [];
sock.attach({ readyState: WebSocket.OPEN, binaryType:'', protocol:'', onopen:null, onerror:null, onmessage:null, onclose:null,
    send(b){output.push(Buffer.from(b));}, close(){} });
const sent = () => hex(Buffer.concat(output.splice(0)));
const rfb = Object.assign(Object.create(RFB.prototype), {
    _rfbAppleARD:true, _sock:sock, _rfbConnectionState:'connected', _viewOnly:false,
    _pointerOffset:(x,y)=>({x,y}), _pointerPosition:(x,y)=>({x,y}),
});
for (const preset of ['millions','thousands','gray','halftone','adaptive','highperf']) {
    rfb._ardHpWanted=()=>preset==='highperf';
    rfb._ardEncryptionMode=2;
    rfb._ardQualityPreset=preset;
    rfb._ardHpStart=()=>{};
    rfb._sendEncodings();
    lines.push(['quality',preset,sent()].join(' '));
}
for (const [x,y] of [[0,0],[254,65535],[3811,2143]]) {
    for (const [phase,ratio] of [[1,1],[1,1.125],[2,.75],[2,1],[4,1],[8,.01]]) {
        magnify(sock,{x,y},phase,ratio);
        lines.push(['pinch',x,y,phase,ratio,sent()].join(' '));
    }
    for (const [dx,dy] of [[0,1],[.25,-.5],[60,90],[-67.5,-2.25],[.0625,0],[-2000.5,135.125]]) {
        rfb._handleWheel({clientX:x,clientY:y,deltaX:dx,deltaY:dy,deltaMode:0,stopPropagation(){},preventDefault(){}});
        lines.push(['wheel',x,y,dx,dy,sent()].join(' '));
    }
}
for (const id of [null,0,1,123456789,4294967294]) lines.push('select '+(id??'-')+' '+hex(setDisplayBytes(id)));
const displayFixture = source('../../vendor/viewer/ard/tests/test.display-info.js').match(/TWO_DISPLAYS = hex\(`([\s\S]*?)`\)/)[1];
const payload = Buffer.from(displayFixture.replace(/\s/g,''),'hex');
for (const length of [0,19,20,75,76,86,132]) {
    const data = payload.subarray(0,length);
    const info = parseDisplayInfo2(data);
    const d = info?.displays.map(d=>[d.id,+d.main,d.scale,d.x,d.y,d.fbX,d.fbY,d.w,d.h].join(','));
    lines.push('info '+hex(data)+' '+(info?[info.version,info.width,info.height,info.displayId,info.flags,...d].join('/'):'-'));
}
const list = parseDisplayInfo2(payload).displays;
let step = 0;
for (const preferMain of [false,true]) {
    for (const selected of [null,3,5]) {
        let choice = {selected,role:null,decided:selected!==null};
        for (const displays of [list, list.map(d=>({...d,id:d.id+10})), [list[0]],list]) {
            choice = reconcileSelection(displays,choice.selected,choice.role,choice.decided,preferMain);
            lines.push(['role',step++, +preferMain, selected??'-', displays.map(d=>d.id).join(','), choice.selected??'-'].join(' '));
        }
    }
}
const target = fileURLToPath(new URL('../../crates/ard-core/src/wire-reference.txt',import.meta.url));
const reference = lines.join('\n')+'\n';
if (process.argv.includes('--write')) writeFileSync(target,reference);
else assert.equal(readFileSync(target,'utf8').replaceAll('\r\n','\n'),reference);
console.log(lines.length+' v0.3.5 display, encoding, trackpad and wheel reference vectors');

// Verify the original pending-resize path with real ARD and RFB writers.
// Any of the seven chords may be held, then changed without releasing all
// buttons. Only F8 and a fresh click after all-up may reach the Mac.
Object.assign(rfb, {
    _mirraWindowsViewer: true, _ardEncryptionEnabled: true, _ardRequireVirtual: true,
    _ardVirtualMediaPending: false, _ardHpSkipHeldClick: false,
});
const samples = [];
for (const fresh of [1, 2, 4]) {
    let expected;
    for (let first = 1; first <= 7; ++first) {
        for (let added = 1; added <= 7; ++added) {
            rfb._ardHpPendingResize = {};
            rfb._sendMouse(2, 3, first);
            rfb._handleWheel({clientX:2, clientY:3, deltaX:0, deltaY:1, deltaMode:0,
                stopPropagation(){}, preventDefault(){}});
            rfb.sendKey(0xffc5, 'F8', true);
            rfb.sendKey(0xffc5, 'F8', false);
            rfb._ardHpPendingResize = null;
            for (const mask of [first, first | added, added, 0, fresh, 0]) {
                rfb._sendMouse(2, 3, mask);
            }
            const bytes = sent();
            assert.equal(bytes.length, 2 * (2 * 8 + 2 * 6));
            expected ??= bytes;
            assert.equal(bytes, expected);
        }
    }
    samples.push(fresh + ' ' + expected);
}
const resizeTarget = fileURLToPath(new URL('../../crates/ard-core/src/session/tests/resize-wire.txt', import.meta.url));
const resizeData = samples.join('\n') + '\n';
if (process.argv.includes('--write-resize')) writeFileSync(resizeTarget, resizeData);
else assert.equal(readFileSync(resizeTarget, 'utf8').replaceAll('\r\n', '\n'), resizeData);
console.log('147 v0.3.5 pending-resize mouse combinations, F8 and wheel');
