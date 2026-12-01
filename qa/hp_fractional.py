"""Probe an experimental 1.5x ARD virtual-display request in a disposable session."""

import argparse
import json
from pathlib import Path
import time

from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import snapshot, studio_release_hash, viewer
from studio_scale import INPUT, click, nominal_point


STATE = """(async () => {
    const {default:ui}=await import('./noVNC/app/ui.js');
    const r=ui.rfb, h=r._ardHp, box=document.querySelector('#noVNC_container');
    return {connected:!!ui.connected, encrypted:!!r._ardEncryptionEnabled,state:h?.state,
        media:[h?.video?.width,h?.video?.height], framebuffer:[r._fbWidth,r._fbHeight],
        css:[box.clientWidth,box.clientHeight], displays:r._ardDisplays?.map(({w,h,scale})=>[w,h,scale])};
})()"""


def run(exe):
    with viewer('highperf', 'auto', control=True, mute_audio=True, executable=exe) as (dev, _):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'The disposable fractional probe did not stream')
        before = dev.js(STATE)
        width, height = before['css']
        request = {'width':width,'height':height,'scale':1.5}
        dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb.viewOnly=true)")
        wire = dev.js("import('./ard/hp/virtual-display.js').then(m=>m.virtualDisplayFor(" +
                      json.dumps(request) + ").modes[0])")
        proposal = dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb._ardHpResize(" + json.dumps(request) + "))")
        time.sleep(4)
        after = dev.js(STATE)
        report = {'buildSha256':studio_release_hash(exe), 'request':request, 'requestAcceptedByClient':bool(proposal),
                  'wireMode':wire,'before':before,'after':after,'clipboardSync':False}
        if after['state'] != 'streaming' or not after['encrypted']:
            report['result'] = 'The test transport did not keep streaming after the proposal.'
            return report
        with mac_native_fixture(lifetime=24, workload='scale-probe', dev=dev) as fixture:
            source = fixture.scale_screen()
            report['source'] = source
            expected = [wire['pixelWidth'],wire['pixelHeight']]
            accepted = source['backingScale'] == 1.5 and source['logicalPoints'] == before['css'] and after['media'] == expected
            report['serverUsedFractionalGeometry'] = accepted
            if not accepted:
                report['result'] = 'The server did not expose the requested 1.5x backing for the same logical work area.'
                return report
            dev.js(INPUT)
            wait_for(lambda:fixture.text_focus() and dev.js('scaleFixtureClick()===0'), 6,
                     'The AppKit probe was not the visible key window')
            point = [after['media'][0]//3,after['media'][1]//2]
            dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb.viewOnly=false)")
            click(dev,nominal_point(dev,after['media'],point,True))
            wait_for(lambda:dev.js('scaleFixtureClick()===1'), 3, 'No guarded Mac input echo')
            event = fixture.input_state()
            actual = [event['x'],event['y']]
            report['pointer'] = {'requested':point,'received':actual,
                                 'maxBackingPixelError':max(abs(a-b) for a,b in zip(point,actual))}
    return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    output = json.dumps(run(args.exe), indent=2)+'\n'
    args.report.write_text(output, encoding='utf-8')
    print(output)
