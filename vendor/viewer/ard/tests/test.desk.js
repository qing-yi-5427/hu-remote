import {it} from 'node:test';
import assert from 'node:assert/strict';
import {parseShortcut} from '../desk-controls.js';
import {hasAvcIdr} from '../hp/native-avc.js';
globalThis.window=globalThis;
const {default:Decoder}=await import('../decoders/mvs.js');
it('separates Apple AVC parameter sets from an IDR access unit',()=>{
    assert.equal(hasAvcIdr(Uint8Array.of(0,0,1,0x67,6,2,0,0,1,0x41,19)),false);
    assert.equal(hasAvcIdr(Uint8Array.of(0,0,0,1,0x65,4)),true);
});
it('maps configurable Mac keyboard combinations without discarding invalid keys',()=>{
    assert.deepEqual(parseShortcut('Cmd+Shift+4'),[0xffeb,0xffe1,52]);
    assert.deepEqual(parseShortcut('Ctrl+F12'),[0xffe3,0xffc9]);
    assert.equal(parseShortcut('Cmd+Unknown'),null);
    assert.equal(parseShortcut('Ctrl+Ctrl+A'),null);
});
it('presents full-width stripes from the right row and retains dirty-region pixels',()=>{
    const d=new Decoder();d._fbWidth=4;d._fb=Uint8Array.from({length:64},(_,i)=>i);
    const calls=[];
    const display={blitImage(x,y,w,h,p,offset){calls.push([...p.subarray(offset,offset+w*h*4)]);}};
    d._blitRegion(display,0,1,4,1);d._blitRegion(display,1,2,2,2);
    assert.deepEqual(calls[0],[...d._fb.subarray(16,32)]);
    assert.deepEqual(calls[1],[...d._fb.subarray(36,44),...d._fb.subarray(52,60)]);
});
