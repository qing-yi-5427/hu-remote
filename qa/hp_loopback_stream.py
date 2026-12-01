"""Replay synthetic 4K stripes over loopback UDP through the packaged SRTP relay."""

import argparse
import hashlib
import hmac
import json
from pathlib import Path
import re
import secrets
import socket
import struct
import tempfile
import time

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

from hp_replay import generate, workbench
from app_executable import app_executable


BASE_SSRC = 0x29A001
STRIPES = 4
PREFIX = re.compile(rb'\x00\x00(?:\x00)?\x01')


def encryptor(secret):
    master, salt = secret[:32], int.from_bytes(secret[32:] + bytes(2), 'big')

    def ctr(key, iv, payload):
        cipher = Cipher(algorithms.AES(key), modes.CTR(iv.to_bytes(16, 'big'))).encryptor()
        return cipher.update(payload) + cipher.finalize()

    def derive(label, size):
        return ctr(master, salt ^ (label << 64), bytes(size))

    key, auth = derive(0, 32), derive(1, 20)
    packet_salt = int.from_bytes(derive(2, 14) + bytes(2), 'big')

    def protect(ssrc, sequence, header, payload):
        iv = packet_salt ^ (ssrc << 64) ^ (sequence << 16)
        body = header + ctr(key, iv, payload)
        return body + hmac.digest(auth, body + struct.pack('>I', sequence >> 16), 'sha1')[:10]
    return protect


def datagrams(stream, packets, secret, base=BASE_SSRC):
    seq = [0] * STRIPES
    protect = encryptor(secret)
    frames = []
    for don, (start, size, _) in enumerate(packets):
        capture, stripe = divmod(don, STRIPES)
        if stripe == 0:
            frames.append([])
        ssrc = base + stripe
        parts = []
        for nal in PREFIX.split(stream[start:start + size])[1:]:
            kind = nal[0] & 31
            if kind not in (1, 5, 7, 8):
                continue
            if len(nal) <= 1200:
                parts.append(struct.pack('>BHH', 0x79, don, len(nal)) + nal)
            else:
                for cursor in range(1, len(nal), 1200):
                    fragment = kind | (0x80 if cursor == 1 else 0) | (0x40 if cursor + 1200 >= len(nal) else 0)
                    parts.append(struct.pack('>BBH', (nal[0] & 0xe0) | 29, fragment, don) + nal[cursor:cursor + 1200])
        for index, payload in enumerate(parts):
            marker = 0x80 if index + 1 == len(parts) else 0
            header = struct.pack('>BBHIIHHHH', 0x90, 123 | marker, seq[stripe] & 0xffff,
                                 capture * 1500, ssrc, 0x9311, 1, len(parts), capture)
            frames[-1].append(protect(ssrc, seq[stripe], header, payload))
            seq[stripe] += 1
    return frames


INSTALL = """async ({secret, base, expected, returnPort}) => {
    const [{HpSession}, {VideoSink}, {NativeMedia, NATIVE_MEDIA}, {generateSecrets}, proto, plist, {deflate}] =
        await Promise.all(['session','video-sink','native-media','negotiation','protobuf','plist','zlib']
            .map(name=>import('./ard/hp/'+name+'.js')));
    const codecs = await VideoSink.supportedCodecs();
    if (!codecs.includes('h264')) throw Error('H.264 unavailable');
    const url = new URL('media', location.href);
    url.protocol = 'ws:';
    const socket = new WebSocket(url, NATIVE_MEDIA);
    socket.binaryType = 'arraybuffer';
    await new Promise((resolve,reject)=>{socket.onopen=resolve;socket.onerror=reject;});
    if (socket.protocol !== NATIVE_MEDIA) throw Error('Native media not negotiated');
    socket.send(Uint8Array.of(2, returnPort>>8, returnPort&255, returnPort>>8, returnPort&255));
    const box = document.createElement('main'), target = document.createElement('canvas');
    box.style.cssText = 'position:relative;width:min(100vw,177.77vh);aspect-ratio:16/9';
    target.width=3840; target.height=2160; target.style.cssText='width:100%;height:100%;display:block';
    box.append(target); document.body.replaceChildren(box); document.body.style.margin='0';
    const offers=[], faults=[], states=[];
    const session = new HpSession({videoCodecs:codecs, createSink:opts=>new VideoSink({target,...opts}),
        sendOffer:()=>offers.push('recovery'), warn:e=>faults.push(e), onState:s=>states.push(s)});
    session._ws=socket; session._wsOpen=true; session._nativeMedia=new NativeMedia(socket);
    session.state='offering'; session._secrets=generateSecrets();
    session._secrets.videoKeys.set(secret,46);
    socket.onmessage=e=>session._onMedia(e.data);
    await session._prepareOffer(session._secrets);
    const u16=n=>[n>>8,n&255];
    const blob=async (number,fields)=>plist.encode({avcMediaStreamNegotiatorMediaBlob:
        await deflate(proto.encode([{field:number,value:proto.encode(fields.map(([field,value])=>({field,value})))}]))});
    const a=await blob(3,[[1,base+8]]), v=await blob(5,[[1,base],[4,3840],[5,2160],[6,4]]);
    const answer=video=>Uint8Array.of(...u16(18+a.length+video.length),...u16(2),...u16(2),0,0,0,1,
        ...u16(a.length),...u16(video.length),0,0,0,0,0,0,...a,...video);
    await session._startMedia(answer(v));
    const original=session._sink, strip=document.createElement('canvas');
    strip.width=432; strip.height=4;
    const read=strip.getContext('2d',{willReadFrequently:true}), observed=new Map();
    let sink=original, raf=0, commits=0, mixed=0, maxBacklog=0, lastMarks=[], visibleBeforeSwitch=0;
    const mixedSamples=[];
    function watch(){
        maxBacklog=Math.max(maxBacklog,sink.backlog);
        if(sink.stats.commits!==commits && sink._painted){
            commits=sink.stats.commits;
            for(let i=0;i<4;i++)read.drawImage(sink._canvas,0,i*544+42,432,1,0,i,432,1);
            const data=read.getImageData(0,0,432,4).data;
            lastMarks=Array.from({length:4},(_,i)=>{
                let word=0;
                for(let bit=0;bit<13;bit++){
                    const p=(i*432+20+32*bit)*4;
                    if(data[p]+data[p+1]+data[p+2]>400)word|=1<<bit;
                }
                return word;
            });
            const frame=lastMarks[0]>>2;
            if(lastMarks.every((value,i)=>value===4*frame+i)) {
                if(!observed.has(frame))observed.set(frame,performance.now());
            }
            else {
                mixed++;
                if(mixedSamples.length<12)mixedSamples.push({marks:[...lastMarks],replacement:sink!==original,
                    commits,submitted:sink.stats.submitted,decoded:sink.stats.decoded,
                    pendingStripes:Array.from(sink._pending.keys()),backlog:sink.backlog});
            }
        }
        raf=requestAnimationFrame(watch);
    }
    watch();
    window.syntheticRecovery = () => offers.length && session._pendingSecrets ?
        {keys:Array.from(session._pendingSecrets.videoKeys.slice(46)), held:original.holding,
         marks:[...lastMarks],submitted:original.stats.submitted} : null;
    window.acceptRecovery = async () => {
        const replacement=await blob(5,[[1,base+16],[4,3840],[5,2160],[6,4]]);
        session.handleAnswer(answer(replacement));
        const deadline=performance.now()+2000;
        while(session._sink===original && performance.now()<deadline)await new Promise(r=>setTimeout(r,5));
        if(session._sink===original || !original.holding)throw Error('No held picture during rekey');
        visibleBeforeSwitch=observed.size; observed.clear(); commits=0; lastMarks=[];
        sink=session._sink;
        return sink._canvas.style.visibility==='hidden' && original._canvas.style.visibility==='visible';
    };
    window.finishReplay = async (expectedFinal=expected) => {
        const deadline=performance.now()+1500;
        while(performance.now()<deadline && session.state==='streaming' &&
              (sink.stats.decoded<expectedFinal*4 || lastMarks.at(-1)!==expectedFinal*4-1))
            await new Promise(r=>setTimeout(r,10));
        cancelAnimationFrame(raf);
        const seconds=Array(Math.ceil(expectedFinal/60)).fill(0), gaps=[];
        let previous=null;
        for(const [frame, timestamp] of observed){
            seconds[Math.floor(frame/60)]++;
            if(previous!==null)gaps.push(timestamp-previous);
            previous=timestamp;
        }
        gaps.sort((a,b)=>a-b);
        const p95=gaps.length?Number(gaps[Math.ceil(gaps.length*.95)-1].toFixed(1)):null;
        const result={states:[...states],session:session.state,media:{...session.stats},sink:{...sink.stats},
            assembler:session._assembler.diag,maxBacklogSampled:maxBacklog,finalBacklog:sink.backlog,
            visibleComplete:observed.size,observedPerSourceSecond:seconds,observedFrameGapP95Ms:p95,
            visibleBeforeSwitch,mixed,mixedSamples,lastMarks,offers,faults};
        session.close(); return result;
    };
    return true;
}"""


def send_frames(sender, frames, reorder=False):
    start = time.perf_counter()
    for index, frame in enumerate(frames):
        wait = start + index/60 - time.perf_counter()
        if wait > 0:
            time.sleep(wait)
        if reorder:
            # Change order within the receive window on every stripe.
            frame = [packet for offset in range(0,len(frame),8) for packet in reversed(frame[offset:offset+8])]
        for packet in frame:
            sender.sendto(packet, ('127.0.0.1', 5901))
    return time.perf_counter() - start


def run(exe, seconds, loss):
    secret = secrets.token_bytes(46)
    with tempfile.TemporaryDirectory(prefix='hu-loopback-', ignore_cleanup_errors=True) as folder:
        scratch = Path(folder)
        clip = scratch / 'bars.h264'
        packets = generate(clip, seconds)
        stream = clip.read_bytes()
        frames = datagrams(stream, packets[:seconds * 60 * STRIPES], secret)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sender, workbench(exe, scratch/'profile') as dev:
            sender.bind(('127.0.0.1', 0))
            setup = {'base': BASE_SSRC, 'secret': list(secret), 'expected': len(frames),
                     'returnPort': sender.getsockname()[1]}
            ready = dev.js(f'({INSTALL})({json.dumps(setup)}).catch(e=>String(e?.stack||e))')
            if ready is not True:
                raise RuntimeError(f'Could not start loopback media: {ready}')
            cut = len(frames)//2
            recovery = None
            if loss:
                # Withhold one complete reference capture. Continue sending
                # dependent pictures long enough to exercise the real watchdog.
                first = frames[:cut] + [[]] + frames[cut+1:cut+31]
                send_seconds = send_frames(sender, first, reorder=True)
                state = dev.js('syntheticRecovery()')
                if not state or not state['held']:
                    raise RuntimeError('The lost capture did not trigger a new media offer and picture hold')
                key = bytes(state.pop('keys'))
                assert state['submitted'] == cut*4
                assert state['marks'] == list(range(cut*4-4,cut*4))
                expected_final = len(frames)-cut
                replacement = datagrams(stream, packets[:expected_final*4], key, BASE_SSRC+16)
                assert dev.js('acceptRecovery()')
                send_seconds += send_frames(sender,replacement,reorder=True)
                count = sum(map(len, first)) + sum(map(len, replacement))
                recovery = {'droppedCapture':cut, 'oldSinkAtRekey':state, 'reordered':True}
            else:
                expected_final = len(frames)
                send_seconds = send_frames(sender, frames)
                count = sum(map(len, frames))
            result = dev.js(f'finishReplay({expected_final})')
    media, sink = result['media'], result['sink']
    passed = (result['session'] == 'streaming' and len(result['offers']) == int(loss) and
              (loss or not result['faults']) and
              media['videoPackets'] == count and media['authFailures'] == 0 and
              sink['decoded'] == expected_final*4 and sink['dropped'] == 0 and result['finalBacklog'] == 0 and
              result['mixed'] == 0 and result['lastMarks'] == list(range(expected_final*4-4, expected_final*4)))
    return {'exeSha256': hashlib.sha256(exe.read_bytes()).hexdigest(), 'passed': passed, 'loopback': True,
            'inputHz': 60, 'sourceSeconds': seconds, 'sendSeconds': send_seconds,
            'sentPackets': count, 'recovery': recovery, 'streamSha256': hashlib.sha256(stream).hexdigest(), 'result': result}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--seconds', type=int, choices=range(8,13), default=10)
    parser.add_argument('--loss', action='store_true', help='Inject one missing capture and reorder pending packets; verify rekey.')
    args = parser.parse_args()
    report = run(app_executable(args.exe), args.seconds, args.loss)
    args.report.write_text(json.dumps(report, indent=2)+'\n', encoding='utf-8')
    print(json.dumps(report))
    raise SystemExit(0 if report['passed'] else 1)
