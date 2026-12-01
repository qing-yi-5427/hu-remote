"""Compare requested stripe counts and codecs on one isolated Mac test pattern."""
import argparse
import json
from pathlib import Path
import time

import win32gui

from hp_seams import INSTALL, boundary_steps, small_text
from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from studio_display import snapshot, studio_release_hash, viewer, window_handle


OFFER = """(async (codec, count) => {
    const {default: ui} = await import('./noVNC/app/ui.js');
    const r = ui.rfb, s = r._ardHp, previous = s._sink;
    if (!qaSeams.guard() || !r.ardOnVirtualDisplay() || !r._ardEncryptionEnabled || !r.viewOnly)
        throw Error('Fixture required');
    if (!('_requestedStripes' in s)) throw Error('This build lacks explicit stripe negotiation');
    s._requestedStripes = count;
    s._videoCodecs = [codec];
    window.qaOfferStatus = () => ({state:s.state, codec:s.video?.codec, stripes:s.video?.stripes,
        freshSink:!!s._sink && s._sink !== previous, failure:s.failure,
        decoder:s._sink?.stats?.decoder, decoded:s._sink?.stats?.decoded});
    s.reoffer();
})"""


SWATCHES = """(async () => {
    const {default: ui} = await import('./noVNC/app/ui.js');
    if (!qaSeams.guard()) throw Error('Test pattern missing');
    const source = ui.rfb._ardHp._sink._canvas, h = source.height;
    const canvas = Object.assign(document.createElement('canvas'), {width:4, height:h});
    const ctx = canvas.getContext('2d', {willReadFrequently:true, colorSpace:'srgb'});
    for (let i=0; i<4; i++) ctx.drawImage(source, source.width-609+i*62, 0, 1,h, i,0,1,h);
    const pixels = ctx.getImageData(0,0,4,h).data;
    return Array.from({length:4}, (_,i) => {
        const distances = [], low=[255,255,255], high=[0,0,0];
        // Avoid window system decoration and the fixture's top marker.
        for (let y=65; y<h-64; y++) {
            const at=(y*4+i)*4;
            const rgb=[0,1,2].map(c=>pixels[at+c]);
            rgb.forEach((v,c)=>{low[c]=Math.min(low[c],v); high[c]=Math.max(high[c],v);});
            const jump=Math.max(...rgb.map((v,c)=>Math.abs(v-pixels[at-16+c])));
            distances.push({row:y,jump});
        }
        distances.sort((a,b)=>b.jump-a.jump);
        return {peakTransitions:distances.slice(0,4), rowsOverFive:distances.filter(x=>x.jump>5).length,
            channelRange:high.map((v,c)=>v-low[c])};
    });
})()"""


def compare(exe, codec, stripes, measure_text=False, direct=False):
    report = {'sha256': studio_release_hash(exe), 'requested': {'codec': codec, 'stripes': stripes}}
    with viewer('highperf', 'auto', mute_audio=True, executable=exe, codec=codec if direct else 'h264') as (dev, pid):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'Initial media did not stream')
        win32gui.ShowWindow(window_handle(pid).value, 3)
        time.sleep(2)
        display = fixture_display_id(dev)
        with mac_native_fixture(lifetime=58, workload='seam-probe', dev=dev, passive_front=True) as fixture:
            if fixture.audit['targetDisplay'] != display:
                raise RuntimeError('Virtual display changed')
            report['isolationAudit'] = fixture.audit
            comparison_rows = []

            def sample():
                if fixture_display_id(dev) != display:
                    raise RuntimeError('Virtual display changed')
                state = dev.js(INSTALL)
                wait_for(lambda: dev.js('qaSeams.phase()') == 'static', 5, 'Static fixture missing')
                pixels = dev.js(f'qaSeams.assembled({json.dumps(comparison_rows)})')
                result = {'viewer': state, 'incorrectRows': pixels['incorrectRows'],
                          'steps': boundary_steps(pixels), 'source': fixture.sample(),
                          'swatches': dev.js(SWATCHES)}
                if measure_text:
                    try:
                        result['text'] = small_text(dev, fixture, state, fixture.scale_screen())
                    except RuntimeError as error:
                        result['textError'] = str(error)
                return result
            report['default'] = sample()
            height = report['default']['viewer']['media'][1]
            stripe_height = ((height + 63) // 64) * 16
            comparison_rows = [stripe_height * i for i in (1, 2, 3)]
            if not direct:
                dev.js(f'{OFFER}({json.dumps(codec)}, {stripes})')
            try:
                if direct:
                    state = report['default']['viewer']
                    if (state['codec'], state['stripes']) != (codec, stripes):
                        raise RuntimeError('Direct startup negotiated different media')
                    report['negotiated'] = state
                else:
                    wait_for(lambda: (lambda x: x['freshSink'] and x['state'] == 'streaming' and x['decoded'] > 0)(
                        dev.js('qaOfferStatus()')), 12, 'No new decoded picture after capability negotiation')
                    report['negotiated'] = dev.js('qaOfferStatus()')
                report['immediate'] = sample()
                time.sleep(10)
                report['afterTenSeconds'] = sample()
            except RuntimeError as error:
                if not direct:
                    report['negotiated'] = dev.js('qaOfferStatus()')
                report['failure'] = str(error)
    return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--codec', choices=['h264', 'hevc'], required=True)
    parser.add_argument('--stripes', type=int, choices=[1, 4], required=True)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--text', action='store_true')
    parser.add_argument('--direct', action='store_true', help='Measure the explicitly selected codec from cold startup')
    args = parser.parse_args()
    result = compare(args.exe, args.codec, args.stripes, args.text, args.direct)
    args.report.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
    print(result.get('negotiated'), result.get('failure', ''))
