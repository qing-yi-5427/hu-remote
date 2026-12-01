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
    const source = sink._canvas;
    const strip = Object.assign(document.createElement('canvas'), {width: 375, height: 8});
    const read = strip.getContext('2d', {willReadFrequently: true});
    let timer, polls, matches, lastDraw;

    function counters() {
        if (ui.rfb !== rfb || rfb._ardHp !== session || session._sink !== sink ||
            session.state !== 'streaming' || !ui.connected || !rfb._ardEncryptionEnabled ||
            document.visibilityState !== 'visible' || !source.isConnected ||
            getComputedStyle(source).visibility !== 'visible') throw Error('The session changed');
        const { decoded, submitted, dropped, stripeSets, commits, paintedRefreshes } = sink.stats;
        const {pictures, videoPackets, videoBytes, authFailures} = session.stats;
        return {timeMs: performance.now(), pictures, videoPackets, videoBytes, authFailures,
            submitted, dropped, decoded, stripeSets, commits, paintedRefreshes};
    }

    function fixtureRowsVisible() {
        counters();
        if (!rfb.viewOnly || !rfb.ardOnVirtualDisplay() || source.width!==3840 || source.height!==2160) return false;
        const rows=[173,801,1269,1853];
        for(let i=0;i<rows.length;i++)
            read.drawImage(source,source.width-216,rows[i],192,1,0,i,192,1);
        const {data}=read.getImageData(0,0,192,rows.length);
        return rows.every((y,i)=>{
            const code=y^(y>>1);
            for(let bit=0;bit<12;bit++){
                const p=(i*192+bit*16+7)*4;
                if((data[p]+data[p+1]+data[p+2]>440)!==Boolean(code&(1<<bit)))return false;
            }
            return true;
        });
    }
    function poll() {
        // The fixture divides its 2160 source rows into four 540-row regions.
        // Encoded stripe padding does not change the barcode locations.
        const stride = source.height/4;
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
        fixtureRowsVisible,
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

COUNTERS = ('pictures', 'videoPackets', 'videoBytes', 'authFailures', 'submitted', 'dropped',
            'decoded', 'stripeSets', 'commits', 'paintedRefreshes')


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


def run(executable, seconds, codec=None, stripes=None):
    report = {'buildSha256':studio_release_hash(executable), 'clipboardSync':False, 'requestedCodec':codec or 'auto',
              'rtpTrace':False, 'fixture':'AppKit office scrolling without input',
              'measurement':'Single session in off/on/off order; only endpoint CDP calls during each interval. '
                            'The browser rAF proxy counts callbacks observing commit changes, not display scanout.'}
    with viewer('highperf', '4k', executable=executable, codec=codec, mute_audio=True) as (dev, _pid):
        dev.js("window.ipc.postMessage('fullscreen')")
        ready = """(async () => {
            const {default:ui}=await import('./noVNC/app/ui.js');
            const h=ui.rfb?._ardHp;
            return h?.state === 'streaming' && h?._sink?.stats?.stripeSets > 0 && document.visibilityState === 'visible';
        })()"""
        wait_for(lambda: dev.js(ready), 25, 'The fullscreen 4K session did not start')
        with mac_native_fixture(lifetime=seconds*3+35, workload='office', dev=dev, passive_front=True) as fixture:
            report['isolationAudit'] = fixture.audit
            report['session'] = state = dev.js(INSTALL)
            if (state['codec'] != (codec or 'h264') or state['media'] != [3840, 2160] or
                    state['stripes'] not in (1, 4) or (stripes and state['stripes'] != stripes)):
                raise RuntimeError('The negotiated 4K media did not match the requested test')
            report['intervals'] = []
            for flag in (False, True, False):
                wait_for(lambda:dev.js('qaReadbackInterval.fixtureRowsVisible()'),8,
                         'The four source row markers were not visible on the virtual screen')
                interval=measure(dev, fixture, seconds, flag)
                if not dev.js('qaReadbackInterval.fixtureRowsVisible()'):
                    raise RuntimeError('The office window was no longer visible at the end of the sample')
                report['intervals'].append(interval)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--seconds', type=int, default=12, choices=range(10, 21), metavar='10–20')
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--codec', choices=['h264', 'hevc'])
    parser.add_argument('--expect-stripes', type=int, choices=[1, 4])
    args = parser.parse_args()
    result = json.dumps(run(args.exe, args.seconds, args.codec, args.expect_stripes), indent=2)+'\n'
    args.report.write_text(result, encoding='utf-8')
    print(result)


if __name__ == '__main__':
    main()
