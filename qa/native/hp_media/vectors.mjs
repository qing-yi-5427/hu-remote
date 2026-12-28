// Rebuild test-vectors.txt offline using the exact v0.3.5 WebCrypto sender.
// All byte values and keys here are synthetic, including a rollover, two
// generations, a partial refresh and an independent audio SSRC.
import { createContext } from '../../../vendor/viewer/ard/hp/srtp.js';
import { fullIntraRequest, pictureAck } from '../../../vendor/viewer/ard/hp/feedback.js';
import { readFileSync, writeFileSync } from 'node:fs';
import { strictEqual } from 'node:assert/strict';

const path = new URL('../../../crates/ard-core/src/hp_media/test-vectors.txt', import.meta.url);
const u16 = x => [x >>> 8 & 255, x & 255];
const u32 = x => [...u16(x >>> 16), ...u16(x)];
let out = '';
function emit(name, bytes) {
    out += name + ' ' + Buffer.from(bytes).toString('hex') + '\n';
}
async function cipher(channel, id, outbound = false) {
    const block = Uint8Array.from({length: 92}, (_,i) => i + id*19 + channel*37);
    const offset = outbound ? 0 : 46;
    return createContext(block.subarray(offset,offset+32),block.subarray(offset+32,offset+46));
}

for (let id = 1; id <= 2; id++) {
    const a = await cipher(0, id);
    const v = await cipher(1, id);
    const feedback = await cipher(1, id, true);
    const ssrc = 0xffffffff;
    const video = async (seq,don,stripe,body,pt=123) => {
        const frame = don === 0 ? 65535 : don;
        return v.protectRtp(Uint8Array.from([0x90,pt,...u16(seq),...u32(don*400),
            ...u32(ssrc+stripe),0x93,0x11,0,1,0,1,...u16(frame),...body]));
    };
    const vec = (name,data) => emit(id+'-'+name,data);
    for (const seq of [65534,65535,0,1]) {
        vec('a'+seq, await a.protectRtp(Uint8Array.from([0x80,96,...u16(seq),
            ...u32(seq * 480),...u32(1111),seq & 255,0x00,0xff])));
    }
    vec('sr', await v.protectRtcp(Uint8Array.from([0x80,200,0,6,...u32(ssrc),
        ...u32(345678),...u32(0x80000000),...u32(65535*400),...u32(3),...u32(33)])));
    for (const [seq,don,stripe,nal] of [
        [65535,65535,0,0x65], [1,0,1,0x41], [0,1,0,0x41], [1,3,0,0x41],
    ]) {
        vec('v'+don,await video(seq,don,stripe,[0x79,...u16(don),0,2,nal,nal===0x65?0x88:0x9a]));
        vec('ack'+don,await feedback.protectRtcp(pictureAck({ssrc:99,don})));
    }
    vec('foreign',await video(0,4,3,[0x65,0x88]));
    vec('unsupported',await video(2,4,0,[0x28,0x01,0,4],100));
    vec('fir',await (await cipher(1,id,true)).protectRtcp(fullIntraRequest({ssrc:99})));
}
if (process.argv.includes('--write')) writeFileSync(path,out);
else strictEqual(readFileSync(path,'utf8').replaceAll('\r\n','\n'),out);
