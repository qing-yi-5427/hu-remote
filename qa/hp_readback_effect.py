"""Compare uninstrumented media counters with and without the 4K QA canvas readback."""

import argparse
import json
from pathlib import Path
import time

from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import studio_release_hash, viewer


INSTALL = """(async () => {
    const { default: ui } = await import('./noVNC/app/ui.js');
    const rfb = ui.rfb;
    const session = rfb._ardHp;
    const sink = session._sink;
    const source = document.querySelector('canvas.noVNC_ard_hp_overlay');
    const strip = Object.assign(document.createElement('canvas'), {width: 375, height: 8});
    const read = strip.getContext('2d', {willReadFrequently: true});
    let timer, polls, matches, lastDraw;

    function counters() {
        if (ui.rfb !== rfb || rfb._ardHp !== session || session._sink !== sink ||
            session.state !== 'streaming' || !ui.connected || !rfb._ardEncryptionEnabled ||
            document.visibilityState !== 'visible' || !source.isConnected ||
            getComputedStyle(source).visibility !== 'visible') throw Error('The session changed');
        const { decoded, stripeSets, commits, paintedRefreshes } = sink.stats;
        return {timeMs: performance.now(), decoded, stripeSets, commits, paintedRefreshes};
    }

    function poll() {
        const stride = sink._stripeHeight ?? 540;
        for (let n = 0; n < 4; n++) {
            read.drawImage(source, 0, 246 + n * stride, 375, 1, 0, n * 2, 375, 1);
            read.drawImage(source, 0, 284 + n * stride, 375, 1, 0, n * 2 + 1, 375, 1);
        }
        const {data} = read.getImageData(0, 0, 375, 8);
        const row = n => {
            let word = 0;
            for (let bit = 0; bit < 16; bit++) {
                const i = (n * 375 + 40 + bit * 21) * 4;
                if (data[i] + data[i + 1] + data[i + 2] > 440) word |= 1 << bit;
            }
            return word;
        };
        const states = Array.from({length: 4}, (_, n) => [row(n*2), row(n*2+1)]);
        const [tick, draw] = states[0];
        if (draw > lastDraw && tick >= draw && states.every(([t,d]) => t === tick && d === draw)) {
            matches++;
            lastDraw = draw;
        }
        polls++;
        timer = setTimeout(poll, 4);
    }

    window.qaReadbackInterval = {
        start(readback) {
            const start = counters();
            polls = matches = lastDraw = 0;
            if (readback) timer = setTimeout(poll, 0);
            return start;
        },
        finish() {
            clearTimeout(timer);
            return {...counters(), polls, fullMarkerMatches: matches};
        },
    };
    const box = source.getBoundingClientRect();
    return {codec: session.video.codec, decoder: sink.stats.decoder, nativeSrtp: !!session._nativeMedia,
        stripes: session.video.stripes, media: [source.width, source.height], viewportCss: [box.width, box.height],
        devicePixelRatio};
})()"""

COUNTERS = ('decoded', 'stripeSets', 'commits', 'paintedRefreshes')


def measure(dev, fixture, seconds, readback):
    initial_source = fixture.sample()
    initial = dev.js(f'qaReadbackInterval.start({json.dumps(readback)})')
    time.sleep(seconds)
    final = dev.js('qaReadbackInterval.finish()')
    final_source = fixture.sample()
    elapsed = (final['timeMs'] - initial['timeMs']) / 1000
    source_elapsed = (final_source['elapsedMs'] - initial_source['elapsedMs']) / 1000
    return {'readback':readback, 'viewerStart':initial, 'viewerEnd':final,
            'viewerIntervalSeconds':round(elapsed,3),
            'counterDeltas':{name:final[name]-initial[name] for name in COUNTERS},
            'counterRates':{name:round((final[name]-initial[name])/elapsed,2) for name in COUNTERS},
            'sourceStart':initial_source, 'sourceEnd':final_source,
            'sourceDrawsPerSecond':round((final_source['drawCalls']-initial_source['drawCalls'])/source_elapsed,2)}


def run(executable, seconds):
    report = {'buildSha256':studio_release_hash(executable), 'clipboardSync':False, 'requestedCodec':'auto',
              'rtpTrace':False, 'fixture':'AppKit office scrolling without input',
              'measurement':'Single session in off/on/off order; only endpoint CDP calls during each interval. '
                            'The browser rAF proxy counts callbacks observing commit changes, not display scanout.'}
    with viewer('highperf', '4k', executable=executable) as (dev, _pid):
        dev.js("window.ipc.postMessage('fullscreen')")
        ready = """(async () => {
            const {default:ui}=await import('./noVNC/app/ui.js');
            const h=ui.rfb?._ardHp;
            return h?.state === 'streaming' && h?._sink?.stats?.stripeSets > 0 && document.visibilityState === 'visible';
        })()"""
        wait_for(lambda: dev.js(ready), 25, 'The fullscreen 4K session did not start')
        with mac_native_fixture(lifetime=seconds*3+35, workload='office', dev=dev) as fixture:
            report['isolationAudit'] = fixture.audit
            dev.js('window.arpHpOnlyLocate = true; window.arpHpAppKit = true')
            locate = Path(__file__).with_name('hp_workload.js').read_text(encoding='utf-8')
            wait_for(lambda: dev.js(locate)['state'] == 'fixture-located', 12,
                     'The AppKit test fixture was not visible')
            report['session'] = state = dev.js(INSTALL)
            if state['codec'] != 'h264' or state['media'] != [3840, 2160] or state['stripes'] != 4:
                raise RuntimeError('The fixture requires matching H.264 4K media with four stripes')
            report['intervals'] = [measure(dev, fixture, seconds, flag) for flag in (False, True, False)]
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--seconds', type=int, default=12, choices=range(10, 21), metavar='10–20')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    result = json.dumps(run(args.exe, args.seconds), indent=2)+'\n'
    args.report.write_text(result, encoding='utf-8')
    print(result)


if __name__ == '__main__':
    main()
