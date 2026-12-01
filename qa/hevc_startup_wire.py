"""Collect codec negotiation and local HEVC close reasons without reading video pixels."""

import argparse
from base64 import b64encode
import json
from pathlib import Path
import subprocess
import tempfile
import time

from hp_replay import workbench
from legacy_session import wait_for
from studio_display import studio_release_hash, viewer


ATTACH = r"""(() => {
    const audit = window.qaHevcWire = {events: [], output: 0, transitions: [], sessionHook: false};
    const NativeSocket = WebSocket;
    window.WebSocket = new Proxy(NativeSocket, {
        construct(Target, args) {
            // noVNC checks the immediate socket prototype, so retain the real
            // WebSocket instance and add passive listeners directly to it.
            const socket = Reflect.construct(Target, args);
            const route = new URL(args[0], location.href);
            const name = route.pathname.split('/').at(-1);
            if (route.hostname !== '127.0.0.1' || !['wire', 'media', 'hevc'].includes(name)) return socket;
            const kind = name === 'hevc' && route.search === '?probe' ? 'hevc-probe' : name;
            const record = (event, value = null) => {
                if (audit.events.length < 40) audit.events.push({kind, event, value});
            };
            record('init');
            socket.addEventListener('open', () => record('open'));
            socket.addEventListener('close', e => record('close', {code: e.code,
                reason: kind === 'hevc' && e.code === 1011 ? e.reason.replace(/[\u0000-\u001f\u007f]/g, '').trim() : null}));
            if (name !== 'hevc') return socket;
            socket.addEventListener('message', e => {
                if (typeof e.data === 'string') {
                    if (['ready', 'unavailable', 'drained'].includes(e.data)) record('status', e.data);
                } else if (e.data.byteLength > 16) {
                    audit.output++;
                }
            });
            return socket;
        }
    });
    if (location.pathname.endsWith('/ard.html')) {
        import('./ard/hp/session.js').then(({HpSession}) => {
            const setState = HpSession.prototype._setState;
            HpSession.prototype._setState = function(state, reason) {
                if (audit.transitions.length < 24) {
                    const video = this.video;
                    audit.transitions.push({state, reason:reason??null, failure:this.failure??null,
                        video:video ? {codec:video.codec, width:video.width, height:video.height, stripes:video.stripes} : null,
                        mediaPackets:this.stats?.videoPackets??0, pictures:this.stats?.pictures??0});
                }
                return setState.call(this,state,reason);
            };
            audit.sessionHook = true;
        }).catch(() => {});
    }
})();"""


SNAPSHOT = """(async () => {
    const {default:ui} = await import('./noVNC/app/ui.js');
    const r = ui.rfb, h = r?._ardHp, sink = h?._sink;
    return {state:h?.state??null, failure:h?.failure??null, video:h?.video ? {
        codec:h.video.codec, width:h.video.width, height:h.video.height, stripes:h.video.stripes,
    } : null, viewOnly:!!r?.viewOnly, encrypted:!!r?._ardEncryptionEnabled, virtual:!!r?.ardOnVirtualDisplay?.(),
        requested:r?._ardVideoCodecs??null, decoder:sink?.stats.decoder??null,
        decoded:sink?.stats.decoded??null, commits:sink?.stats.commits??null,
        visibleCanvas:!!sink?._painted && sink._canvas?.style.visibility==='visible', audit:window.qaHevcWire};
})()"""


def connect_after_attach(dev):
    dev.call('Page.enable', timeout=3)
    dev.call('Page.addScriptToEvaluateOnNewDocument', source=ATTACH, runImmediately=True, timeout=3)
    ready = "Boolean(document.getElementById('start')?.onsubmit && window.qaHevcWire)"
    wait_for(lambda: dev.js(ready, timeout=2), 5, 'Early hook or launcher form did not initialize')
    allowed = """(() => {
        const q=new URLSearchParams(location.search);
        return q.get('readOnly')==='1' && q.get('clipboard')==='0';
    })()"""
    if not dev.js(allowed, timeout=2):
        raise RuntimeError('Startup diagnostic requires view-only and disabled clipboard')
    dev.js("document.getElementById('start').requestSubmit(); true", timeout=2)
    ready = "location.pathname.endsWith('/ard.html') && document.readyState==='complete' && window.qaHevcWire?.sessionHook"
    wait_for(lambda: dev.js(ready, timeout=2), 7, 'Early hook did not survive viewer document navigation')


def local(exe):
    with tempfile.TemporaryDirectory(prefix='hu-hevc-startup-local-', ignore_cleanup_errors=True) as profile:
        with workbench(exe, Path(profile)) as dev:
            connect_after_attach(dev)
            status = wait_for(lambda: dev.js("qaHevcWire.events.find(e=>e.kind==='hevc-probe'&&e.event==='status')", timeout=2),
                              5, 'The preinstalled hook did not observe the actual local capability response')
            synthetic_event = dev.js("""import('./ard/hp/session.js').then(({HpSession})=>{
                const session=new HpSession({onState(){}});
                session._setState('offering');
                session._fail('synthetic-startup-rejection');
                return qaHevcWire.transitions.at(-1)?.failure;
            })""", timeout=2)
            stream = subprocess.check_output([
                'ffmpeg', '-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=320x240:rate=30',
                '-frames:v', '1', '-c:v', 'libx265', '-threads', '2', '-preset', 'ultrafast',
                '-x265-params', 'pools=2:log-level=error:repeat-headers=1', '-f', 'hevc', 'pipe:1',
            ], timeout=15)
            encoded = json.dumps(b64encode(stream).decode('ascii'))
            answer = dev.js(f"""(async () => {{
                const {{NativeHevc}} = await import('./ard/hp/native-hevc.js');
                const data = Uint8Array.from(atob({encoded}), c=>c.charCodeAt(0));
                let decoder;
                try {{
                    return await new Promise((resolve, reject) => {{
                        const timer = setTimeout(()=>reject(Error('Native test did not close')), 3500);
                        decoder = new NativeHevc(frame=>frame.close(), ()=>{{}}, reason=>{{clearTimeout(timer); resolve(reason);}});
                        decoder.submit({{don: 1, data}});
                    }});
                }} finally {{ decoder?.close(); }}
            }})()""", timeout=5)
            audit = dev.js('qaHevcWire', timeout=2)
    expected = 'NVDEC: NVDEC requires progressive HEVC 8-bit 4:4:4'
    passed = (status['value'] == 'ready' and synthetic_event == 'synthetic-startup-rejection' and answer == expected and any(
        row['kind'] == 'hevc' and row['event'] == 'close' and row['value']['code'] == 1011
        for row in audit['events']))
    return {'localOnly': True, 'passed': passed, 'probe': status, 'nativeError': answer, 'audit': audit}


def live(exe):
    samples = []
    with viewer('highperf', '4k', codec='hevc', mute_audio=True, executable=exe, autostart=False) as (dev, _):
        connect_after_attach(dev)
        until = time.monotonic() + 13
        first_visible = None
        while time.monotonic() < until:
            sample = dev.js(SNAPSHOT, timeout=3)
            if not samples or samples[-1] != sample:
                samples.append(sample)
            if any(event['state'] == 'failed' for event in sample['audit']['transitions']):
                break
            if sample['state'] == 'streaming' and sample['visibleCanvas'] and first_visible is None:
                first_visible = time.monotonic()
            if first_visible is not None and time.monotonic() - first_visible >= 1.5:
                break
            time.sleep(.25)
    observed = bool(samples) and (samples[-1]['decoded'] or samples[-1]['audit']['transitions'])
    presented = any(sample['visibleCanvas'] and sample['decoder'] == 'NVDEC' and sample['state'] == 'streaming' and
                    sample['viewOnly'] and sample['encrypted'] and sample['virtual'] and
                    sample['video'] == {'codec': 'hevc', 'width': 3840, 'height': 2160, 'stripes': 4}
                    for sample in samples)
    return {'localOnly': False, 'samples': samples, 'observedVideoLifecycle': bool(observed),
            'verifiedVisible4kNvdec': presented}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    scopes = parser.add_mutually_exclusive_group(required=True)
    scopes.add_argument('--check-local', action='store_true')
    scopes.add_argument('--live-mac', action='store_true', help='Only during explicit authorization for the read-only virtual session')
    parser.add_argument('--exe', required=True, type=Path)
    parser.add_argument('--report', required=True, type=Path)
    args = parser.parse_args()
    sha = studio_release_hash(args.exe)
    report = local(args.exe) if args.check_local else live(args.exe)
    report.update(buildSha256=sha, framesRead=False, clipboardSync=False)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    print(args.report)
    return 0 if report.get('passed', report.get('observedVideoLifecycle')) else 2


if __name__ == '__main__':
    raise SystemExit(main())
