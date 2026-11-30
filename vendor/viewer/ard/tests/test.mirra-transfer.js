import { test } from 'node:test';
import { deepEqual, equal, rejects } from 'node:assert/strict';
import { inflateSync, constants } from 'node:zlib';
import { receiveClipboardImage, sendClipboardImage, completeImageRequest, uploadFile, downloadFile, readTransferMessage } from '../mirra-transfer.js';

const b32 = n => { const b=Buffer.alloc(4); b.writeUInt32BE(n); return b; };
const chunk = (...items) => Buffer.concat(items);
const fixture = () => {
    const rfb = new EventTarget();
    rfb._rfbAppleARD = true;
    rfb._rfbConnectionState = 'connected';
    rfb._ardCapabilityBitmap = new Uint8Array(32).fill(255);
    const sent = [];
    const sock = rfb._sock = { sQpushBytes: b => sent.push(Buffer.from(b)), flush() {} };
    rfb.requestRemoteClipboard = () => { rfb.requested = true; };
    return { rfb, sock, sent };
};
const packet = (id, opcode, data) => {
    const b = Buffer.alloc(13 + data.length);
    b.writeUInt32BE(8 + data.length,1); b.writeUInt16BE(1,5); b.writeUInt16BE(opcode,7); b.writeUInt32BE(id,9); b.set(data,13);
    return b;
};
function receive(rfb, type, bytes) {
    let remaining = bytes;
    Object.assign(rfb._sock, {
        rQwait: (_,n) => remaining.length < n,
        rQpeekBytes: n => remaining.subarray(0,n),
        rQskipBytes: n => { remaining=remaining.subarray(n); },
        rQshiftBytes: n => {const result=remaining.subarray(0,n); remaining=remaining.subarray(n); return result;},
    });
    const handled=readTransferMessage(rfb,type);
    return [handled,remaining.length];
}

test('C4/C5 Apple pasteboard image round trip without touching local clipboard', async () => {
    const {rfb,sent}=fixture();
    const image=Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jAkcAAAAASUVORK5CYII=','base64');
    await sendClipboardImage(rfb,new Blob([image]));
    equal(sent[0][0],31);
    const pasteboard=inflateSync(sent[0].subarray(16), { finishFlush: constants.Z_SYNC_FLUSH });
    equal(pasteboard.length,sent[0].readUInt32BE(8));
    const waiting=receiveClipboardImage(rfb);
    equal(rfb.requested,true);
    equal(completeImageRequest(rfb,pasteboard),true);
    const result=await waiting;
    equal(result.type,'image/png'); deepEqual(Buffer.from(await result.arrayBuffer()),image);
});

test('C4/C5 native file upload waits for the Mac 0x22 completion', async () => {
    const {rfb,sent}=fixture();
    const file=new File([Buffer.alloc(66000,42)],'document.txt');
    const sending=uploadFile(rfb,file,'/Users/example/Downloads');
    for (let spins=0; spins<100 && !sent.some(b=>b.readUInt16BE(8)===104);spins++) await new Promise(r=>setTimeout(r,3));
    const id=sent[0].readUInt32BE(10);
    deepEqual(sent.map(b=>b.readUInt16BE(8)),[2,100,101,102,102,102,104]);
    equal(sent.every(b=>b[0]===34 && b.readUInt32BE(10)===id),true);
    equal(receive(rfb,34,packet(id,200,Buffer.alloc(4)))[0],true);
    equal(await sending,'document.txt');
});

test('C4/C5 native file download returns bytes and safe name, never auto-saves', async () => {
    const {rfb,sent}=fixture();
    await rejects(downloadFile(rfb,'/Users/../file'),/路径/);
    const getting=downloadFile(rfb,'/Users/example/document.txt');
    const id=sent[0].readUInt32BE(10);
    equal(sent[0].readUInt16BE(8),1);
    const bytes=Buffer.from('0x22 native file sample');
    const name=Buffer.from('document.txt');
    const item=Buffer.alloc(105+name.length);
    item[0]=1; item.writeBigUInt64BE(BigInt(bytes.length),42); item.writeUInt16BE(name.length,100); item.set(name,104);
    equal(receive(rfb,34,packet(id,101,item))[0],true);
    equal(receive(rfb,34,packet(id,102,chunk(b32(bytes.length),bytes)))[0],true);
    equal(receive(rfb,34,packet(id,104,Buffer.alloc(4)))[0],true);
    const result=await getting;
    equal(result.name,'document.txt'); deepEqual(Buffer.from(await result.blob.arrayBuffer()),bytes);
});

test('C5 Apple 0x20 discard matches the APK and preserves the next frame', () => {
    const {rfb}=fixture();
    const frame=chunk(b32(0x1234),b32(3),Buffer.from([42,43,44]),Buffer.from([1,2]));
    deepEqual(receive(rfb,32,frame.subarray(0,10)),[false,10]);
    deepEqual(receive(rfb,32,frame),[true,2]);
});
