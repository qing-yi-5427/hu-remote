"""Compare a dropped H.264 reference using packaged WebView2, without a Mac."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile

from websockets.sync.client import connect

from app_executable import studio_command
from legacy_session import DevTools, viewer_endpoint, wait_for


WIDTH, ROWS, STRIPES = 96, 64, 2
RECOVERY_IDR = 304
DROPPED = 2
BASELINE = 'cdfcbe6eb7c58b81deebed4cbf6dd2692f141a6a0f8977ea1cc72247cbdcb698'


def planar_frame(changed, marker=False):
    y = bytes(220 if marker and 8 <= row < 24 and 4 <= col < 16
              else 27 + ((col * 29 + row * 7) % (35 if changed and col > 16 else 14))
              for row in range(ROWS) for col in range(WIDTH))
    u = bytes((151 if changed else 105) + row % 8
              for row in range(ROWS // 2) for _ in range(WIDTH // 2))
    v = bytes((117 if changed else 141) - col % 7
              for _ in range(ROWS // 2) for col in range(WIDTH // 2))
    return y + u + v


def fixture(ffmpeg):
    total = RECOVERY_IDR + 4
    stream = subprocess.run([
        ffmpeg, '-hide_banner', '-loglevel', 'error', '-f', 'rawvideo', '-pixel_format', 'yuv420p',
        '-video_size', f'{WIDTH}x{ROWS}', '-framerate', '30', '-i', 'pipe:0', '-c:v', 'libx264',
        '-threads', '1', '-preset', 'ultrafast', '-qp', '22', '-x264-params',
        f'aud=1:bframes=0:ref=1:keyint={RECOVERY_IDR}:scenecut=0', '-f', 'h264', 'pipe:1',
    ], input=planar_frame(False) * DROPPED + planar_frame(True) + planar_frame(True, marker=True) * (total - DROPPED - 1),
        capture_output=True, check=True, timeout=20).stdout
    pictures = []
    for nal in re.split(rb'\x00\x00(?:\x00)?\x01', stream)[1:]:
        kind = nal[0] & 31
        if kind == 9:
            pictures.append([])
        elif kind in (1, 5, 7, 8):
            pictures[-1].append(nal)
    assert len(pictures) == total
    assert [i for i, units in enumerate(pictures) if any(unit[0] & 31 == 5 for unit in units)] == [0, RECOVERY_IDR]
    assert any(unit[0] & 31 == 1 and unit[0] & 0x60 for unit in pictures[DROPPED])
    # Repeat the original parameters on the first dependent picture following the loss.
    parameters = [unit for unit in pictures[0] if unit[0] & 31 in (7, 8)]
    assert len(parameters) == 2 and all(unit[0] & 31 == 1 for unit in pictures[DROPPED + 1])
    pictures[DROPPED + 1][:0] = parameters
    encoded = [[base64.b64encode(nal).decode('ascii') for nal in units] for units in pictures]
    return {'width': WIDTH, 'stripeHeight': ROWS, 'stripes': STRIPES, 'drop': DROPPED,
            'idr': RECOVERY_IDR, 'annexBSha256': hashlib.sha256(stream).hexdigest(), 'pictures': encoded}


PROGRAM = r"""async fixture => {
    const [{HpSession, CHANNEL_VIDEO}, {VideoSink}, {generateSecrets}, proto, plist, {deflate}] =
        await Promise.all(['session', 'video-sink', 'negotiation', 'protobuf', 'plist', 'zlib']
            .map(name => import(`./ard/hp/${name}.js`)));
    const supported=await VideoSink.supportedCodecs();
    if(!supported.includes('h264')) throw Error('WebView2 H.264 decoding is unavailable');
    const {width, stripeHeight, stripes, drop, idr, pictures} = fixture;
    const height = stripeHeight * stripes;
    const base = 0x12671595;
    const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
    async function wait(check, label) {
        const until = performance.now() + 2500;
        while (!check()) {
            if (performance.now() > until) throw Error('Timed out waiting for ' + label);
            await pause(10);
        }
    }
    const u16 = n => [n >>> 8 & 255, n & 255];
    async function answer(ssrc) {
        const blob = async (field, fields) => plist.encode({avcMediaStreamNegotiatorMediaBlob:
            await deflate(proto.encode([{field, value: proto.encode(fields.map(([field,value]) => ({field,value})))}]))});
        const a = await blob(3, [[1, 0x579aea87]]);
        const v = await blob(5, [[1,ssrc], [4,width], [5,height], [6,stripes]]);
        return Uint8Array.of(...u16(18+a.length+v.length), ...u16(2), ...u16(2), 0,0,0,1,
            ...u16(a.length), ...u16(v.length), 0,0,0,0,0,0, ...a, ...v);
    }
    const sample = sink => new Uint8Array(sink._ctx.getImageData(0,0,width,height).data);
    const hash = async bytes => Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',bytes)),
        n => n.toString(16).padStart(2,'0')).join('');
    const pixelDiff = (left, right) => {
        let changed = 0, biggest = 0, sum = 0;
        for(let pos=0;pos<left.length;pos+=4) {
            let pixel=0;
            for(let c=0;c<3;c++) {
                const change=Math.abs(left[pos+c]-right[pos+c]);
                pixel=Math.max(pixel,change); sum+=change;
            }
            changed+=+(pixel!==0); biggest=Math.max(biggest,pixel);
        }
        return {changedPixels:changed, maxChannelDelta:biggest, meanChannelDelta:sum/(width*height*3)};
    };

    async function run(loss) {
        const display=document.createElement('div');
        display.style.cssText='position:absolute;top:60px;left:35px;background:black';
        const target=document.createElement('canvas');
        target.width=width; target.height=height;
        display.append(target); document.body.append(display);
        let now=0;
        const offers=[], warnings=[], states=[], frameFormats=new Map();
        const visibility=Object.assign(new EventTarget(),{hidden:false});
        function createSink(opts) {
            const sink=new VideoSink({target,...opts});
            const paint=sink._paint.bind(sink), formats=new Set();
            frameFormats.set(sink,formats);
            sink._paint=frame=>{
                formats.add(JSON.stringify({format:frame.format,matrix:frame.colorSpace.matrix,
                    primaries:frame.colorSpace.primaries,fullRange:frame.colorSpace.fullRange}));
                return paint(frame);
            };
            return sink;
        }
        const session=new HpSession({videoCodecs:['h264'], now:()=>now, visibility,
            feedback:{acks:false,reports:false,rateControl:false},
            sendOffer:bytes=>offers.push(bytes.length), createSink,
            onState:(...event)=>states.push(event), warn:warning=>warnings.push(warning)});
        function push(don, ssrc=base) {
            const group=Math.floor(don/stripes);
            const parts=pictures[don].map(nal=>Uint8Array.from(atob(nal),ch=>ch.charCodeAt(0)));
            const payload=Uint8Array.of(0x79,...u16(don),...parts.flatMap(nal=>[...u16(nal.length),...nal]));
            // AVC STAP-B carries a separate decode number from the shared Apple capture ID.
            now=Math.max(now+1, Math.round((don*1000)/30));
            session._onPlainRtp(CHANNEL_VIDEO,{ssrc:ssrc+(don%stripes),seq:don,marker:true,
                extension:Uint8Array.of(0x93,0x11,0,1,0,1,...u16(group)),payloadType:123,payload});
        }
        const sinkPicture = sink => wait(()=>sink.stats.decoded===sink.stats.submitted &&
            sink.stats.submitted>0,'all submitted WebCodecs pictures');
        try {
            session.state='offering';
            session._secrets=generateSecrets();
            await session._startMedia(await answer(base));
            // Synthetic time drives this test, including the actual assembler watchdog.
            for(const key of session._intervals) clearInterval(key);
            session._intervals.clear();
            const first=session._sink;
            push(0); push(1);
            await wait(()=>first.stats.stripeSets===1 && session.state==='streaming','the baseline two-stripe image');
            const pre=sample(first);
            if(!loss) push(drop);
            push(drop+1);
            if(loss) { now+=250; session._assembler.tick(now); }
            if(first.stats.submitted>2)await sinkPicture(first);
            await pause(45);
            const early=sample(first);
            for(let don=drop+2;don<idr;don++) {
                push(don);
                if(!session.reoffering() && (don+1)%12===0) await sinkPicture(first);
            }
            if(!session.reoffering())await sinkPicture(first);
            if(loss && session.reoffering())await wait(()=>offers.length>0,'the actual session recovery offer');
            await pause(45);
            const untilIdr=sample(first);
            const beforeTail={submitted:first.stats.submitted,decoded:first.stats.decoded,commits:first.stats.commits,
                decoder:first.stats.decoder??'WebCodecs',firstCanvasVisible:first._canvas.style.visibility==='visible',
                assembler:{...session._assembler.stats},state:session.state,firstCanvasHeld:!!first._holding,
                formats:[...frameFormats.get(first)].map(JSON.parse)};
            let last=first, replacement=null;
            if(session.reoffering()) {
                session.handleAnswer(await answer(base+16));
                await wait(()=>session._sink!==first && !!session._sink,'the replacement video sink');
                last=session._sink;
                push(idr,base+16);
                await sinkPicture(last);
                await pause(60);
                replacement={firstStripeDecoded:last.stats.decoded,
                    newCanvasHidden:last._canvas.style.visibility==='hidden',
                    oldCanvasVisible:first._canvas.style.visibility==='visible' && first._canvas.isConnected,
                    oldPixelsAfterFirstStripe:await hash(sample(first))};
                push(idr+1,base+16);
                await wait(()=>!session.reoffering() && last._canvas.style.visibility==='visible',
                    'all stripes revealed together');
                replacement.completeStripes=last.stats.stripeSets;
                replacement.oldCanvasClosed=!first._canvas.isConnected;
            } else {
                push(idr); push(idr+1);
                await sinkPicture(last);
                await pause(45);
            }
            const recovered=sample(last);
            push(idr+2,last===first?base:base+16); push(idr+3,last===first?base:base+16);
            await sinkPicture(last);
            await pause(45);
            return {pre,early,untilIdr,recovered,tail:sample(last), beforeTail, replacement, offers,warnings,states,
                finalState:session.state, finalSink:{...last.stats,formats:[...frameFormats.get(last)].map(JSON.parse)},
                sourceSeconds:(idr-1)/30};
        } finally { session.close(); display.remove(); }
    }

    const healthy=await run(false), lost=await run(true);
    const stages=['pre','early','untilIdr','recovered','tail'];
    const compare={};
    for(const stage of stages) compare[stage]={...pixelDiff(healthy[stage],lost[stage]),
        healthy:await hash(healthy[stage]),lost:await hash(lost[stage]),
        lostVersusLastGood:pixelDiff(lost.pre,lost[stage])};
    for(const report of [healthy,lost]) for(const key of stages) delete report[key];
    return {compare, healthy,lost, userAgent:navigator.userAgent};
}"""


def readback(exe, media, software, program=PROGRAM):
    with (socket.socket() as diagnostic, socket.socket() as fixture_host,
          tempfile.TemporaryDirectory(prefix='hu-avc-qa-', ignore_cleanup_errors=True) as root):
        diagnostic.bind(('127.0.0.1', 0))
        debug = diagnostic.getsockname()[1]
        diagnostic.close()
        fixture_host.bind(('127.0.0.1', 0))
        flags = (f'--remote-debugging-port={debug} --remote-debugging-address=127.0.0.1 '
                 '--disable-background-networking --no-proxy-server')
        if software:
            flags += ' --disable-accelerated-video-decode'
        env = {**os.environ, 'LOCALAPPDATA': root, 'WEBVIEW2_USER_DATA_FOLDER': root,
               'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS': flags}
        args = [*studio_command(exe), '--host', '127.0.0.1', '--port', str(fixture_host.getsockname()[1]),
                '--autostart', '0', '--view-only', '1', '--clipboard', '0', '--reconnect', '0']
        child = subprocess.Popen(args, env=env)
        try:
            endpoint = wait_for(lambda: viewer_endpoint(debug, 'start.html'), 18, 'The isolated WebView2 page did not open')
            with connect(endpoint, proxy=None) as ws:
                dev = DevTools(ws)
                assert dev.js('window.isSecureContext && typeof VideoDecoder === "function" && !!window.ipc')
                result = dev.js(f'({program})({json.dumps(media)}).catch(error => ({{error:String(error)}}))', timeout=40)
                if 'error' in result:
                    raise RuntimeError(result['error'])
                dev.js("window.ipc.postMessage('close')")
            assert child.wait(timeout=7) == 0
            return result
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=7)


def validate(result, *, candidate):
    parts = result['compare']
    healthy, lost = result['healthy'], result['lost']
    assert healthy['finalState'] == lost['finalState'] == 'streaming'
    assert healthy['finalSink']['decoded'] == RECOVERY_IDR + 4 and not healthy['offers'], healthy
    assert parts['pre']['changedPixels'] == parts['recovered']['changedPixels'] == parts['tail']['changedPixels'] == 0, parts
    if candidate:
        assert len(lost['offers']) == 1 and lost['beforeTail']['firstCanvasHeld']
        assert lost['beforeTail']['submitted'] == lost['beforeTail']['decoded'] == DROPPED, lost
        assert parts['untilIdr']['lostVersusLastGood']['changedPixels'] == 0, parts
        replacement = lost['replacement']
        assert replacement['firstStripeDecoded'] == 1 and replacement['newCanvasHidden'] and replacement['oldCanvasVisible']
        assert replacement['oldPixelsAfterFirstStripe'] == parts['pre']['lost']
        assert replacement['completeStripes'] == 1 and replacement['oldCanvasClosed']
    else:
        assert not lost['offers'] and lost['replacement'] is None, lost
        assert parts['early']['changedPixels'] > 0 and parts['untilIdr']['changedPixels'] > 0, parts
        assert parts['untilIdr']['lostVersusLastGood']['changedPixels'] > 0, parts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--candidate', type=Path)
    parser.add_argument('--candidate-sha256')
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--ffmpeg', default='ffmpeg')
    parser.add_argument('--software', action='store_true', help='Hold the WebCodecs decoder backend fixed for pixel-identical comparison.')
    args = parser.parse_args()
    if not args.baseline and not args.candidate:
        parser.error('Provide a baseline and/or candidate executable.')
    media = fixture(args.ffmpeg)
    report = {'fixture': {key: value for key, value in media.items() if key != 'pictures'},
              'loopbackOnly': True, 'macConnected': False, 'softwareVideoDecode': args.software}
    for label, path, expected in (('baseline', args.baseline, BASELINE),
                                  ('candidate', args.candidate, args.candidate_sha256)):
        if path:
            with path.open('rb') as exe:
                digest = hashlib.file_digest(exe, 'sha256').hexdigest()
            assert not expected or digest == expected.lower(), (label, digest, expected)
            report[label] = {'sha256':digest, **readback(path, media, args.software)}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    for label in ('baseline', 'candidate'):
        if label in report:
            validate(report[label], candidate=label=='candidate')
            print(f'{label} {report[label]["sha256"]} verified')
    if 'baseline' in report and 'candidate' in report:
        for stage, baseline in report['baseline']['compare'].items():
            assert baseline['healthy'] == report['candidate']['compare'][stage]['healthy'], stage
        print('No-loss playback matched between the two builds at every checkpoint')


if __name__ == '__main__':
    main()
