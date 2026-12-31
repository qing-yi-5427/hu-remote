// SPDX-License-Identifier: MPL-2.0
// Public test vectors. These synthetic keys are never used on a connection.
import { buildOffer, parseAnswer, parseMessage1, parseStreamPorts, ntpFromUnixMs } from '../../../vendor/viewer/ard/hp/negotiation.js';
import * as pb from '../../../vendor/viewer/ard/hp/protobuf.js';
import * as plist from '../../../vendor/viewer/ard/hp/plist.js';
import { deflate } from '../../../vendor/viewer/ard/hp/zlib.js';

const u16 = x => [x >> 8, x & 255];
const framed = body => Uint8Array.of(...u16(body.length),...body);
const field = (field,value) => ({field,value});
const blobKey = 'avcMediaStreamNegotiatorMediaBlob';

async function answerStream(number,parameters) {
    return plist.encode({
        [blobKey]: await deflate(pb.encode([field(1,1),field(number,pb.encode(parameters)),field(6,'Viceroy 1.7.0')])),
        avcMediaStreamOptionRemoteEndpointInfo: pb.encode([field(1,0),field(3,'Test1,1')]),
        '元数据': '🔎',
    });
}
export async function makeAnswer({width=3840,height=2160,count=4,audio=0x579aea87,video=0x12671595,extra=[]}={}) {
    const sound = await answerStream(3,[field(1,audio),field(6,1)]);
    const picture = await answerStream(5,[field(1,video),field(4,width),field(5,height),...(count===null?[]:[field(6,count)]),...extra]);
    return framed([0,2,0,2,0,0,0,1,...u16(sound.length),...u16(picture.length),0,0,0,0,0,0,...sound,...picture]);
}
export function messageOne() {
    const strings = ['Macmini9,1','unknown','unknown'];
    return framed([0,2,0,0,0,1,0,0,0,0,...strings.flatMap(s=>u16(s.length+1)),...strings.flatMap(s=>[...Buffer.from(s),0]),0,0,0,0]);
}
export const ports = framed([0,1,0,1,0,0,0,0,23,12,0,0,0,1,23,13,0,0,0,1,...new Array(16).fill(0)]);

export async function negotiationVectors(row,hex) {
    const secrets = {
        sessionId: Uint8Array.from({length:16},(_,i)=>0xa0+i),
        audioKeys: Uint8Array.from({length:92},(_,i)=>i),
        videoKeys: Uint8Array.from({length:92},(_,i)=>255-i),
        audioSsrc: 0x11223344, videoSsrc: 0xf1e2d3c4,
        callIds: ['6c2abaf6-be13-413a-9c3e-2094daf1c85b','AAAAAAAA-BBBB-4CCC-8DDD-EEEEEEEEEEEE'],
    };
    for (const ms of [0,1500,1733812889327]) {
        for (const [videoCodecs,requestedStripes] of [[['h264'],1],[['h264'],4],[['hevc'],4],[['h264','hevc'],4]]) {
            for (const captureWithoutCursor of [true,false]) {
                const ntpTime=ntpFromUnixMs(ms);
                const bytes=await buildOffer(secrets,{ntpTime,videoCodecs,requestedStripes,captureWithoutCursor});
                row('offer',ms,ntpTime,videoCodecs.join(','),requestedStripes,captureWithoutCursor,hex(bytes));
            }
        }
    }
    const hello=messageOne();
    for (let i=0;i<=hello.length;i++) {
        const payload=hello.slice(0,i);
        let result='-';
        try { result=parseMessage1(payload).strings.join('|'); } catch {}
        row('hello',hex(payload),result);
    }
    const valid=await makeAnswer();
    for (const bytes of [ports,valid]) {
        for (const payload of [bytes,bytes.slice(0,-1),bytes.slice(0,1)]) {
            const parsed=parseStreamPorts(payload);
            row('ports',hex(payload),parsed?.audioPort??'-',parsed?.videoPort??'-');
        }
    }
    const answers=[{}, {audio:0xffffffff,video:0xfffffffe,width:1280,height:800}, {width:0}, {height:0}, {width:65536},
        {audio:0x100000000}, {video:0x100000000}, {count:0}, {count:null}, {count:1}, {count:2}, {count:3}, {count:5},
        {count:'1'}, {extra:[field(6,4)]}, {extra:[field(9,'extension')]}, {extra:[field(1,123)]}];
    const candidates=await Promise.all(answers.map(makeAnswer));
    for (let i=0;i<valid.length;i+=7) candidates.push(valid.slice(0,i));
    for (let i=0;i<valid.length;i+=3) {
        const mutated=valid.slice();
        mutated[i]^=0xff;
        candidates.push(mutated);
    }
    for (const requestedStripes of [1,4]) {
        for (const payload of candidates) {
            let result='-';
            try {
                const {version,audio,video}=await parseAnswer(payload,{requestedStripes});
                result=[version,audio.ssrc,video.ssrc,video.width,video.height,video.stripes].join(',');
            } catch {}
            row('answer',requestedStripes,hex(payload),result);
        }
    }
}

import { deepStrictEqual, strictEqual } from 'node:assert';
import { inflate } from '../../../vendor/viewer/ard/hp/zlib.js';

async function inspectOffer(hex) {
    const raw = Buffer.from(hex,'hex');
    strictEqual(raw.readUInt16BE(2),raw.length-4);
    const a = raw.readUInt16BE(10), v = raw.readUInt16BE(12);
    strictEqual(220+a+v,raw.length);
    // Preserve every byte except lengths derived from the compressed size.
    const header = Buffer.concat([raw.subarray(0,2),raw.subarray(4,10),raw.subarray(14,36)]);
    const keys = [raw.subarray(36,128),raw.subarray(128+a,220+a)];
    const streams = [];
    for (const data of [raw.subarray(128,128+a), raw.subarray(220+a)]) {
        const decoded = plist.decode(data);
        // No ignored bytes, illegal offsets or re-ordered dictionary fields.
        deepStrictEqual(Buffer.from(plist.encode(decoded)),data);
        const inflated = await inflate(decoded[blobKey]);
        const canonical = plist.encode({...decoded,[blobKey]:inflated});
        streams.push(canonical);
    }
    return {header,keys,streams};
}

export async function verifyOffers(rows,native) {
    const expected = rows.filter(r=>r.startsWith('offer\t')).map(line=>line.split('\t').at(-1));
    const actual = native.split('\n');
    strictEqual(expected.length,24);
    strictEqual(actual.length,expected.length);
    let exact=0,maxDelta=0;
    for(let index=0;index<expected.length;index++){
        deepStrictEqual(await inspectOffer(actual[index]),await inspectOffer(expected[index]));
        if(actual[index]===expected[index]) exact++;
        maxDelta=Math.max(maxDelta,Math.abs(actual[index].length-expected[index].length)/2);
    }
    console.log('0x1c offers', {checked:actual.length,rawWireIdentical:exact,maxCompressedSizeDelta:maxDelta,fieldsAndInflatedProtobufIdentical:actual.length});
}
