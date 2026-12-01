"""Replay generated H.264 stripe access units inside the release WebView2."""

import argparse
from base64 import b64encode
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile

from websockets.sync.client import connect

from app_executable import app_executable, studio_command
from legacy_session import DevTools, viewer_endpoint, wait_for


SPARSE_COUNT = 12


def generate(path, seconds):
    frame_count = seconds * 240 + SPARSE_COUNT
    filters = ['scale=3840:544:flags=neighbor', 'drawbox=x=0:y=20:w=432:h=42:color=black:t=fill']
    for bit in range(13):
        filters.append(f"drawbox=x={12+bit*32}:y=30:w=24:h=24:color=white:t=fill:enable='bitand(n,{1<<bit})'")
    subprocess.run(['ffmpeg','-hide_banner','-nostdin','-loglevel','error','-y','-f','lavfi','-i',
                    'testsrc2=size=960x136:rate=240','-filter_threads','2','-vf',','.join(filters),
                    '-frames:v',str(frame_count),'-an','-c:v','libx264','-threads','4','-preset','ultrafast',
                    '-tune','zerolatency','-profile:v','high','-level:v','5.2','-pix_fmt','yuv420p',
                    '-crf','24','-maxrate','50M','-bufsize','50M','-x264-params',f'cabac=1:keyint={frame_count+1}:scenecut=0:aud=1',
                    '-f','h264',str(path)], check=True, timeout=120)
    desc = subprocess.check_output(['ffprobe','-v','error','-f','h264','-show_entries','packet=pos,size,flags',
                                     '-show_packets','-of','json',str(path)], timeout=25)
    packets = [[int(p['pos']), int(p['size']), 'K' in p['flags']] for p in json.loads(desc)['packets']]
    if len(packets) != frame_count or not packets[0][2]:
        raise RuntimeError('The generated A/V timebase did not produce the expected H.264 access units')
    return packets


@contextmanager
def workbench(exe, profile, *, with_pid=False, native_gpu=False):
    with socket.socket() as reserve:
        reserve.bind(('127.0.0.1',0))
        port = reserve.getsockname()[1]
    env = {**os.environ, 'LOCALAPPDATA':str(profile), 'WEBVIEW2_USER_DATA_FOLDER':str(profile/'webview'),
           'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':f'--remote-debugging-port={port} --remote-debugging-address=127.0.0.1 --mute-audio'}
    arguments = [*studio_command(exe), '--host', '127.0.0.1', '--port', '9',
                 '--autostart', '0', '--clipboard', '0', '--view-only', '1']
    if native_gpu:
        arguments.extend(('--native-gpu', '1'))
    child = subprocess.Popen(arguments, env=env)
    try:
        address = wait_for(lambda: viewer_endpoint(port,'start.html'), 15, 'The isolated packaged workbench did not open')
        with connect(address,proxy=None) as ws:
            dev = DevTools(ws)
            yield (dev, child.pid) if with_pid else dev
            dev.js("window.ipc.postMessage('close')")
        child.wait(timeout=7)
    finally:
        if child.poll() is None:
            child.terminate()
            child.wait(timeout=5)


def run(exe, seconds):
    with tempfile.TemporaryDirectory(prefix='perchdesk-4k-replay-', ignore_cleanup_errors=True) as directory:
        scratch = Path(directory)
        clip = scratch/'synthetic.h264'
        packets = generate(clip,seconds)
        fixture_digest = hashlib.sha256(clip.read_bytes()).hexdigest()
        source = Path(__file__).with_suffix('.js').read_text(encoding='utf-8')
        with workbench(exe,scratch/'profile') as dev:
            sink_digest = dev.js("""(async()=>{
                const data=await(await fetch('./ard/hp/video-sink.js')).arrayBuffer();
                return [...new Uint8Array(await crypto.subtle.digest('SHA-256',data))]
                    .map(x=>x.toString(16).padStart(2,'0')).join('');
            })()""")
            dev.js('window.qaReplayBytes=[]; true')
            with clip.open('rb') as video:
                while part := video.read(512*1024):
                    encoded = json.dumps(b64encode(part).decode('ascii'))
                    dev.js(f'window.qaReplayBytes.push(Uint8Array.from(atob({encoded}), ch=>ch.charCodeAt(0))); true')
            inputs = json.dumps({'packets':packets,'seconds':seconds,'sparseCount':SPARSE_COUNT})
            result = dev.js(f'({source})({inputs})',timeout=seconds+18)
        dense = result['dense']
        expected_packets = seconds*240
        passed = (not result['errors'] and dense['submitted'] == dense['decoded'] == expected_packets and
                  dense['dropped'] == 0 and dense['lateStripes'] == 0 and dense['backlogAfterDrain'] == 0 and
                  dense['fullCanvasCommits'] == seconds*60 and dense['rafReadbackMixedCaptureStates'] == 0 and
                  dense['lastDenseSample'] == list(range(expected_packets-4,expected_packets)) and
                  result['sparseAllConfirmed'] and result['interleaved']['passed'])
        return {'buildSha256':hashlib.sha256(exe.read_bytes()).hexdigest(),'sinkAssetSha256':sink_digest,
                'syntheticAvcSha256':fixture_digest,'syntheticAvcBytes':clip.stat().st_size,
                'scope':'Packaged VideoSink access unit input through actual WebCodecs, canvas and visible-window rAF readback. '
                        'No remote Mac, no desktop capture, no UDP/SRTP or network re-offer, and no panel scanout measurement.',
                'clipboardSync':False,'passed':passed,'result':result}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe',type=Path,required=True)
    parser.add_argument('--seconds',type=int,choices=range(8,13),default=10,metavar='8–12')
    parser.add_argument('--report',type=Path,required=True)
    args=parser.parse_args()
    report=run(app_executable(args.exe),args.seconds)
    output=json.dumps(report,indent=2)+'\n'
    args.report.write_text(output,encoding='utf-8')
    print(output)
    if not report['passed']:
        parser.exit(1, 'The synthetic stream did not satisfy the decode and presentation checks.\n')
