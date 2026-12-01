"""Compare packaged Studio letterbox placement against WGC and the real pointer transform."""

import argparse
from base64 import b64encode
import ctypes as c
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import time

from app_executable import app_executable
from hp_hevc_native_replay import evaluate
from hp_replay import workbench
from legacy_session import wait_for
from studio_display import window_handle
from websockets.exceptions import ConnectionClosedError


WIDTH, HEIGHT = 640, 480
FIXTURE = """(async (coded) => {
    const [{VideoSink}, {default:RFB}, {NativeHevc}] = await Promise.all([
        import('./ard/hp/video-sink.js'), import('./noVNC/core/rfb.js'), import('./ard/hp/native-hevc.js'),
        import('./ard/ard-patch.js'),
    ]);
    const root = document.createElement('main'), target = document.createElement('canvas');
    document.body.className = '';
    Object.assign(root.style, {position:'fixed', inset:'0', margin:'0', border:'0', background:'#101010'});
    Object.assign(target, {width:640,height:480});
    Object.assign(target.style, {position:'absolute', left:'50%', top:'50%', width:'56vw', height:'42vw',
        transform:'translate(-50%, -50%)', margin:'0', padding:'0', border:'0'});
    root.append(target);
    const pixel = n => n/devicePixelRatio + 'px';
    for (const [x,y,background] of [[12,12,'white'],[24,12,'#ff0000'],[12,24,'#00ff00'],[24,24,'#0000ff']]) {
        const marker = document.createElement('div');
        Object.assign(marker.style, {position:'fixed', left:pixel(x-3), top:pixel(y-3),
            width:pixel(6), height:pixel(6), background});
        root.append(marker);
    }
    const bar = document.createElement('div');
    bar.id = 'deskBar';
    Object.assign(bar.style, {position:'fixed', left:pixel(2),top:pixel(1),width:pixel(2),height:pixel(2),
        margin:'0', padding:'0', border:'0', transition:'none', background:'#222',pointerEvents:'none'});
    root.append(bar);
    document.body.replaceChildren(root);
    let tick = false;
    const heartbeat = setInterval(() => { tick = !tick; bar.style.background = tick ? '#222' : '#444'; }, 50);
    const wide = matchMedia('(color-gamut: p3)').matches;
    const prepared = await NativeHevc.prepare({width:640,height:480,stripes:1,wide});
    if (!prepared) throw Error('The local GPU decoder did not warm');
    const view = () => ({x:0,y:0,w:640,h:480,fbWidth:640,fbHeight:480,
        scale:target.getBoundingClientRect().width/640});
    const errors = [], sink = new VideoSink({target,view,width:640,height:480,stripes:1,
        waitForFullPicture:true,preparedHevc:prepared,onError:error=>errors.push(String(error))});
    // Exercise the packaged native path independently of GPU capability discovery.
    sink._decoder = sink._configureNative(NativeHevc);
    const down = Uint8Array.from(atob(coded), ch=>ch.charCodeAt(0));
    for (let don=0;don<4;don++) sink.push({don,frame:don,stripe:0,key:true,data:down});
    const reader = {_canvas:target,_ardHpView:view,_ardHpPointerBacking:{width:640,height:480}};
    window.qaDcompPlacement = {
        sample() {
            const box = target.getBoundingClientRect(), layout = sink.stats.nativeLayout;
            const edges = [box.left,box.top,box.right,box.bottom].map(n=>Math.round(n*devicePixelRatio));
            const [x,y,right,bottom]=edges,w=right-x,h=bottom-y,midX=Math.round(x+w/2),midY=Math.round(y+h/2);
            const left=Math.max(0,x), farX=Math.round(x+w*.75), farY=Math.round(y+h*.75);
            const points = [[left+2,y+2],[farX,y+2],[left+2,farY],[farX,farY],[midX-8,y+30],[midX+8,y+30],
                [left+28,midY-8],[left+28,midY+8],[right-2,farY],[farX,bottom-2]];
            const expectedColors = ['red','green','blue','white','red','green','red','blue','white','white'];
            if (x>8) { points.push([x-8,y+24]); expectedColors.push('dark'); }
            if (right+8 < innerWidth*devicePixelRatio) { points.push([right+8,y+24]); expectedColors.push('dark'); }
            const pointer = points.slice(0,10).map(([px,py]) => {
                const offset=RFB.prototype._pointerOffset.call(reader,(px+.5)/devicePixelRatio,(py+.5)/devicePixelRatio);
                const wire=RFB.prototype._pointerPosition.call(reader,offset.x,offset.y);
                return [wire.x,wire.y];
            });
            return {dpr:devicePixelRatio,chrome:[innerWidth,innerHeight],expected:[x,y,w,h],points,pointer,expectedColors,
                renderer:sink.stats.renderer,commits:sink.stats.commits,errors,
                current:Boolean(sink._fullShown && layout?.acknowledgement?.visible && layout.acknowledgement.current &&
                        layout.acknowledgement.count===layout.requested &&
                        layout?.latest?.rect?.slice(0,4).join() === [x,y,w,h].join()),
                placement:layout?.latest?.rect};
        },
        cropLeft(){
            target.style.left='-11vw';
            target.style.top='14vh';
            target.style.transform='none';
        },
        tinyOverlap(){
            target.style.left=pixel(300.625);
            target.style.top=pixel(180);
            target.style.transform='none';
            Object.assign(bar.style, {left:pixel(300.125),top:pixel(205),width:pixel(.625),height:pixel(8)});
        },
        close(){clearInterval(heartbeat);sink.close();},
    };
    return true;
})"""

DPI_FIXTURE = """(async () => {
    const [{VideoSink}, {default:RFB}] = await Promise.all([
        import('./ard/hp/video-sink.js'), import('./noVNC/core/rfb.js'),
        import('./ard/ard-patch.js'),
    ]);
    const root=document.createElement('div'), target=document.createElement('canvas');
    Object.assign(root.style,{position:'fixed',inset:'0'});
    Object.assign(target.style,{width:'640px',height:'480px'});
    root.append(target);
    document.body.replaceChildren(root);
    const reports={actualDpr:devicePixelRatio, size:[innerWidth,innerHeight], resizeEvents:0,
        fits:0, dpiEvents:0, placements:[]};
    window.addEventListener('resize',()=>reports.resizeEvents++);
    window.addEventListener('ardviewportdpi',()=>reports.dpiEvents++);
    const rfb={_ardHpPresentedSize:{width:640,height:480}, _updateScale(){reports.fits++;}};
    const sink=new VideoSink({target,width:640,height:480,stripes:1,
        view:()=>({x:0,y:0,w:640,h:480,fbWidth:640,fbHeight:480,scale:1}), onDpiChange:dpr=>{
            RFB.prototype._ardHpDpiChanged?.call(rfb,dpr);
            RFB.prototype._ardHpDpiChanged?.call(rfb,dpr); // simultaneous held and replacement notifications
        }});
    sink._decoder={nativePresentation:true,state:'configured',
        placeGpu(rect){reports.placements.push(rect); return reports.placements.length;},close(){}};
    sink._painted=true;
    sink._watchGpuLayout();
    sink._align();
    window.qaDpiPlacement={sample:()=>({...reports,dpr:devicePixelRatio,css:[innerWidth,innerHeight]}),
        close(){sink.close();}};
    return reports;
})()"""


def generate(path):
    def stripe(left, right):
        return (bytes(left) * (WIDTH // 2) + bytes(right) * (WIDTH // 2)) * (HEIGHT // 2)

    rgb = stripe((230, 15, 15), (15, 230, 15)) + stripe((15, 15, 230), (230, 230, 230))
    command = ['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', '-f', 'rawvideo',
               '-pixel_format', 'rgb24', '-video_size', f'{WIDTH}x{HEIGHT}', '-i', 'pipe:0',
               '-vf', 'scale=out_range=full:out_color_matrix=bt709,format=yuv444p', '-frames:v', '1',
               '-c:v', 'libx265', '-preset', 'ultrafast', '-profile:v', 'main444-8', '-crf', '10',
               '-x265-params', 'pools=1:frame-threads=1:log-level=error:bframes=0:aud=1:repeat-headers=1:'
               'range=full:colorprim=bt709:transfer=iec61966-2-1:colormatrix=bt709', '-f', 'hevc', str(path)]
    subprocess.run(command, input=rgb, check=True, timeout=20)
    return path.read_bytes()


def read_phase(dev, pid, hwnd, probe, previous=None, cropped=False):
    def ready():
        state = dev.js('qaDcompPlacement.sample()')
        if state['errors']:
            raise RuntimeError(str(state['errors']))
        if state['current'] and (previous is None or previous != state['chrome']) and (state['expected'][0] < 0) == cropped:
            return state

    state = wait_for(ready, 7, 'The resized geometry did not receive a visible native acknowledgement')
    time.sleep(.12)
    output = subprocess.run([str(probe), str(hwnd), str(pid), json.dumps(state['points'])],
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=5)
    if output.returncode:
        raise RuntimeError(output.stderr.decode('utf-8', 'replace').strip())
    state['captured'] = json.loads(output.stdout)
    x, y, width, height = state['expected']
    reference = [[int((px + .5 - x) * WIDTH / width), int((py + .5 - y) * HEIGHT / height)]
                 for px, py in state['points'][:10]]
    state['maxPointerError'] = max(abs(a - b) for point, expected in zip(state['pointer'], reference)
                                   for a, b in zip(point, expected))
    return state


def read_tiny_overlap(dev):
    dev.js('qaDcompPlacement.tinyOverlap()')

    def ready():
        state = dev.js('qaDcompPlacement.sample()')
        if state['errors'] or (state['current'] and state['expected'][:2] == [301, 180]):
            return state

    return wait_for(ready, 7, 'The fractional control overlap did not exercise the zero-width exclusion')


def run(exe, profile, probe, coded):
    user = c.windll.user32
    user.SetThreadDpiAwarenessContext(c.c_void_p(-4))
    reports = {}
    with workbench(exe, profile, with_pid=True, native_gpu=True) as (dev, pid):
        hwnd = window_handle(pid).value
        wait_for(lambda: dev.js("document.readyState === 'complete'"), 3, 'The local workbench did not finish loading')
        evaluate(dev, 'local color fixture', f'{FIXTURE}({json.dumps(b64encode(coded).decode())})', timeout=10)
        reports['normal'] = read_phase(dev, pid, hwnd, probe)
        dev.js("window.ipc.postMessage('maximize')")
        reports['maximized'] = read_phase(dev, pid, hwnd, probe, reports['normal']['chrome'])
        dev.js("window.ipc.postMessage('maximize')")
        reports['restored'] = read_phase(dev, pid, hwnd, probe, reports['maximized']['chrome'])
        for width, height in [(1695, 1107), (1536, 1022), (1760, 1160), (1650, 1030)]:
            if not user.SetWindowPos(c.c_void_p(hwnd), None, 0, 0, width, height, 0x0016):
                raise RuntimeError('Could not resize the disposable fixture HWND')
        reports['fastResizeSettled'] = read_phase(dev, pid, hwnd, probe, reports['restored']['chrome'])
        dev.js('qaDcompPlacement.cropLeft()')
        reports['leftClipped'] = read_phase(dev, pid, hwnd, probe, cropped=True)
        tiny = read_tiny_overlap(dev)
        dev.js('qaDcompPlacement.close()')
    return {'phases': reports, 'tinyOverlap': tiny}


def run_dpi(exe, profile):
    with workbench(exe, profile, native_gpu=True) as dev:
        initial = evaluate(dev, 'no-connection DPI fixture', DPI_FIXTURE, timeout=10)
        width, height = initial['size']
        try:
            observations = []
            for ratio in [1.25, 1.75, initial['actualDpr']]:
                dev.call('Emulation.setDeviceMetricsOverride', width=width, height=height,
                         deviceScaleFactor=ratio, mobile=False)
                wait_for(lambda: abs(dev.js('devicePixelRatio') - ratio) < 0.001, 4, 'The synthetic DPI did not apply')
                time.sleep(.15)
                observations.append(dev.js('qaDpiPlacement.sample()'))
        finally:
            dev.js('qaDpiPlacement.close()')
            dev.call('Emulation.clearDeviceMetricsOverride')
    return {'initial': initial, 'observations': observations}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', type=Path, required=True)
    parser.add_argument('--after', type=Path, required=True)
    parser.add_argument('--probe', type=Path)
    parser.add_argument('--dpi-only', action='store_true', help='Exercise actual WebView2 DPI events without opening a decoder')
    parser.add_argument('--report', type=Path, required=True)
    options = parser.parse_args()
    if not (options.dpi_only or options.probe):
        parser.error('The native composition check requires --probe')
    packages = {mode: app_executable(getattr(options, mode)) for mode in ('before', 'after')}
    hashes = {mode: hashlib.sha256(exe.read_bytes()).hexdigest() for mode, exe in packages.items()}
    if hashes['before'] == hashes['after']:
        parser.error('The before and after packages must have different SHA-256 values')
    report = {'dpiOnlyScope': 'WebView2 emulated DPI at unchanged CSS size; no native monitor settings changed'}
    with tempfile.TemporaryDirectory(prefix='hu-dcomp-placement-', ignore_cleanup_errors=True) as directory:
        home = Path(directory)
        if not options.dpi_only:
            coded = generate(home / 'colors.hevc')
            report.update(videoSha256=hashlib.sha256(coded).hexdigest(),
                          windowScope='Physical WGC markers from one isolated local synthetic session per build')
        for mode, exe in packages.items():
            report[mode] = {'sha256': hashes[mode], 'dpiOnly': run_dpi(exe, home / f'{mode}-dpi')}
            if options.dpi_only:
                continue
            for attempt in range(2):
                try:
                    report[mode].update(run(exe, home / f'{mode}-{attempt}', options.probe.resolve(strict=True), coded))
                    break
                except ConnectionClosedError as error:
                    if attempt:
                        report[mode]['nativeFailure'] = str(error)
                except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
                    report[mode]['nativeFailure'] = str(error)
                    break
    dpi = report['after']['dpiOnly']
    report['dpiPass'] = all(obs['fits'] == obs['dpiEvents'] == index and obs['resizeEvents'] == 0 and
                            obs['css'] == dpi['initial']['size'] and
                            obs['placements'][-1][2:4] == [round(WIDTH * obs['dpr']), round(HEIGHT * obs['dpr'])]
                            for index, obs in enumerate(dpi['observations'], 1))
    report['pass'] = report['dpiPass']
    if not options.dpi_only:
        after = report['after'].get('tinyOverlap', {})
        before = report['before'].get('tinyOverlap', {})
        phases = report['after'].get('phases')
        report['pass'] = bool(report['dpiPass'] and phases and after.get('current') and
                              len(after['placement']) == 8 and not after['errors'] and
                              any('invalid GPU placement' in error for error in before.get('errors', [])) and
                              all(case['captured']['colors'] == case['expectedColors'] and case['maxPointerError'] <= 2
                                  for case in phases.values()))
    options.report.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    raise SystemExit(not report['pass'])
