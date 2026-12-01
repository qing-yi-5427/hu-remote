"""Compare WGC visibility of one synthetic 4K HEVC stream with and without a 3px top exclusion."""

import argparse
from base64 import b64encode
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from app_executable import app_executable
from clipboard_preflight import session_state
from hp_hevc_native_replay import evaluate, window_summary
from hp_hevc_replay import generate, measure_replay
from hp_replay import workbench
from legacy_session import wait_for
from studio_display import window_handle


VIEW = [0, 0, 3840, 2160]
DESK_BAR = """if (topExclusion) {
        const bar = document.createElement('div');
        bar.id = 'deskBar';
        Object.assign(bar.style, {position:'fixed', inset:'0 0 auto 0',
            height:`${topExclusion/devicePixelRatio}px`, margin:'0', padding:'0', border:'0',
            transition:'none', background:'#12181c',pointerEvents:'none'});
        root.append(bar);
    }
    document.body.replaceChildren(root);"""


def replay_program():
    path = Path(__file__).with_name('hp_hevc_native_replay.js')
    program = path.read_text(encoding='utf-8')
    changes = (
        ('heartbeatRates = []})', 'heartbeatRates = [], topExclusion = 0})'),
        ('document.body.replaceChildren(root);', DESK_BAR),
        ('return {viewport,dpr:devicePixelRatio,wide,prepareMs,',
         'return {viewport,dpr:devicePixelRatio,wide,prepareMs,placement:sink._gpuPlacementKey,'),
    )
    for before, after in changes:
        if program.count(before) != 1:
            raise RuntimeError('The existing synthetic fixture no longer has its expected entry point')
        program = program.replace(before, after)
    return program


def run_case(exe, probe, profile, clip, packets, seconds, exclusion):
    captures = seconds * 60
    expected = VIEW * 2 + ([0, 0, 3840, exclusion] if exclusion else [])
    with workbench(exe, profile, with_pid=True, native_gpu=True) as (dev, pid):
        dev.js("window.ipc.postMessage('fullscreen')")
        wait_for(lambda: dev.js('[innerWidth,innerHeight].map(v=>Math.round(v*devicePixelRatio)).join()==="3840,2160"'),
                 8, 'The disposable viewer did not open at physical fullscreen 4K')
        dev.js('window.qaReplayBytes=[]; true')
        with clip.open('rb') as video:
            while part := video.read(512 * 1024):
                data = json.dumps(b64encode(part).decode('ascii'))
                dev.js(f'window.qaReplayBytes.push(Uint8Array.from(atob({data}),ch=>ch.charCodeAt(0))); true')
        options = {'packets':packets, 'captures':captures, 'nativeGpu':True, 'prepareNative':True,
                   'topExclusion':exclusion}
        layout = evaluate(dev, 'fixture setup', f'({replay_program()})({json.dumps(options)})', timeout=12)
        worker = None
        command = [str(probe), str(window_handle(pid).value), str(seconds), 'window-synthetic-fp16', str(captures)]

        def arm(phase):
            nonlocal worker
            if phase == 'first-picture' and worker is None:
                worker = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                          creationflags=subprocess.CREATE_NO_WINDOW)

        try:
            dense, _ = measure_replay(dev, pid, 'qaNativeReplay.dense()', timeout=seconds + 12, on_phase=arm)
            output, error = worker.communicate(timeout=seconds + 12) if worker else ('', 'No first picture reported')
        finally:
            if worker is not None and worker.poll() is None:
                worker.terminate()
                worker.wait(timeout=5)
        evaluate(dev, 'fixture cleanup', 'qaNativeReplay.close()')

    window = json.loads(output) if output.strip() else {}
    acknowledged = dense.get('transport') or {}
    geometry = dense.get('placement')
    matched = bool(worker and not worker.returncode and window.get('probeAuthenticated'))
    return {'excludedTopPixels':exclusion, 'intendedPlacement':expected,
            'reportedPlacement':geometry, 'placementMatches':geometry == ','.join(map(str,expected)),
            'wideGamut':layout['wide'], 'renderer':dense['renderer'], 'decodeErrors':dense['errors'],
            'nativeCommitAcks':acknowledged.get('gpuPresented'), 'placementAcks':acknowledged.get('gpuPlaced'),
            'nativeStages':acknowledged.get('gpuStages'), 'observedWgcCallbacks':len(window.get('observedWindowEvents', [])),
            'markerMatchesDuringProbe':window.get('markerMatches'), 'chromaMatchesDuringProbe':window.get('chromaMatches'),
            'probeAttemptReturned':bool(window), 'probeAuthenticated':matched,
            'windowSummary':window_summary(window) if matched else None,
            'probeError':error.strip() if not matched else None}


def file_hash(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--probe', type=Path, required=True)
    parser.add_argument('--seconds', type=int, choices=range(3, 9), default=4)
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    exe, probe = app_executable(args.exe), args.probe.resolve(strict=True)
    report = {'buildSha256':file_hash(exe), 'probeSha256':file_hash(probe), 'secondsPerCase':args.seconds,
              'windowsSessionState':session_state(), 'scope':'Loopback synthetic only. WGC of the disposable Studio HWND '
              'with a static 3px top exclusion outside every marker; no heartbeat, desktop capture or saved pixels.'}
    with tempfile.TemporaryDirectory(prefix='hu-exclusion-wgc-', ignore_cleanup_errors=True) as folder:
        home = Path(folder)
        clip = home / 'synthetic.hevc'
        packets, report['stream'] = generate(clip, args.seconds, 60)
        report['streamSha256'] = file_hash(clip)
        report['cases'] = []
        for index, exclusion in enumerate((0, 3, 0)):
            try:
                case = run_case(exe, probe, home / f'profile-{index}', clip, packets, args.seconds, exclusion)
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                case = {'excludedTopPixels':exclusion, 'failure':str(error)}
            report['cases'].append(case)
            print({k:case.get(k) for k in ('excludedTopPixels','placementMatches','nativeCommitAcks',
                   'observedWgcCallbacks','probeAuthenticated','probeError','failure')}, flush=True)
    report['experimentValid'] = all(case.get('placementMatches') and case.get('renderer') == 'D3D11 I444'
                                    and case.get('placementAcks') and case.get('nativeCommitAcks')
                                    and not case['decodeErrors'] and case.get('probeAttemptReturned')
                                    for case in report['cases'])
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2)+'\n', encoding='utf-8')
    return int(not report['experimentValid'])


if __name__ == '__main__':
    raise SystemExit(main())
