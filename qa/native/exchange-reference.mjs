// Reference messages produced by the shipped client, never sent to a peer.
import {strict as assert} from 'node:assert';
import {readFileSync, writeFileSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {inflateSync,constants} from 'node:zlib';
import {uploadFile, downloadFile, sendClipboardImage} from '../../vendor/viewer/ard/mirra-transfer.js';

const lines = [];
function client() {
    const sent = [];
    const rfb = Object.assign(new EventTarget(),{_rfbAppleARD:true,_rfbConnectionState:'connected',
        _ardCapabilityBitmap:new Uint8Array(16).fill(255),
        _sock:{sQpushBytes(b){sent.push(Buffer.from(b));},flush(){}}});
    return {rfb,sent};
}
for (const length of [0,1,32767,32768,32769,66000,1048576]) {
    const {rfb,sent} = client();
    const task = uploadFile(rfb,new File([Buffer.alloc(length,42)],'互-test.txt',{lastModified:1733333333000}),'/Users/QA/Downloads');
    task.catch(()=>{});
    for(let tries=0;tries<500 && sent.at(-1)?.readUInt16BE(8)!==104;tries++)await new Promise(r=>setTimeout(r,2));
    assert.equal(sent.at(-1).readUInt16BE(8),104);
    // Normalize only the random id. Do not normalize timestamps or lengths.
    for(const packet of sent)packet.writeUInt32BE(0x10203040,10);
    lines.push('upload '+length+' '+createHash('sha256').update(Buffer.concat(sent)).digest('hex'));
    rfb.dispatchEvent(new Event('disconnect'));
    await assert.rejects(task);
}
{
    const {rfb,sent} = client();
    const task = downloadFile(rfb,'/Users/QA/互-test.txt');
    sent[0].writeUInt32BE(0x10203040,10);
    lines.push('download '+sent[0].toString('hex'));
    rfb.dispatchEvent(new Event('disconnect'));
    await assert.rejects(task);
}
for(const signature of ['89504e470d0a1a0a','ffd8ffe0']){
    const {rfb,sent} = client();
    const source=Buffer.from(signature+'1234567890','hex');
    await sendClipboardImage(rfb,new Blob([source]));
    const raw=inflateSync(sent[0].subarray(16),{finishFlush:constants.Z_SYNC_FLUSH});
    lines.push('image '+source.toString('hex')+' '+raw.toString('hex'));
}
const url=new URL('../../crates/ard-core/src/exchange-reference.txt',import.meta.url);
const contents=lines.join('\n')+'\n';
if (process.argv.includes('--write')) writeFileSync(url,contents);
else assert.equal(readFileSync(url,'utf8').replaceAll('\r\n','\n'), contents);
console.log(lines.length+' upload, download and pasteboard reference vectors');
