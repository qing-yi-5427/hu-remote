"""Compare uninstrumented media counters with and without the 4K QA canvas readback."""

import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import time

from legacy_session import wait_for
from mac_fixture import mac_native_fixture
import process_resources
from studio_display import studio_release_hash, viewer


INSTALL = """(async () => {
    const { default: ui } = await import('./noVNC/app/ui.js');
    const rfb = ui.rfb;
    const session = rfb._ardHp;
    const sink = session._sink;
    const source = sink._canvas;
    const strip = Object.assign(document.createElement('canvas'), {width: 375, height: 8});
    const read = strip.getContext('2d', {willReadFrequently: true});
    let timer, animation, polls, matches, lastDraw, observedCommit, lastChange, gaps, trace, receive;
    const video = () => sink.stats.renderer === 'Video compositor' ? sink._videoPresenter?.video : null;

    function counters() {
        const visibleElement = video() ?? source;
        const presented = sink._decoder?.nativePresentation
            ? sink._fullShown && sink._gpuPlacementKey && sink._gpuPlacementKey !== 'hidden'
            : getComputedStyle(visibleElement).visibility === 'visible';
        if (ui.rfb !== rfb || rfb._ardHp !== session || session._sink !== sink ||
            session.state !== 'streaming' || !ui.connected || !rfb._ardEncryptionEnabled ||
            document.visibilityState !== 'visible' || !visibleElement.isConnected || !presented) throw Error('The session changed');
        const { decoded, submitted, dropped, stripeSets, commits, paintedRefreshes } = sink.stats;
        const {pictures, videoPackets, videoBytes, authFailures} = session.stats;
        return {timeMs: performance.now(), pictures, videoPackets, videoBytes, authFailures,
            submitted, dropped, decoded, stripeSets, commits, paintedRefreshes,
            referenceOnly:sink.stats.referenceOnly||0, catchUps:sink.stats.catchUps||0};
    }

    function fixtureRowsVisible() {
        counters();
        if (video() || !rfb.viewOnly || !rfb.ardOnVirtualDisplay() || source.width!==3840 || source.height!==2160) return false;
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
    function observeRefresh(time) {
        const commit = sink.stats.commits;
        if (commit !== observedCommit) {
            if (lastChange !== null) gaps.push(time-lastChange);
            observedCommit = commit;
            lastChange = time;
        }
        animation = requestAnimationFrame(observeRefresh);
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
        start(readback, tracePackets) {
            if (readback && (sink._decoder?.nativePresentation || video())) throw Error('This output requires window capture');
            const start = counters();
            polls = matches = lastDraw = 0;
            observedCommit = start.commits;
            gaps = [];
            lastChange = null;
            animation = requestAnimationFrame(observeRefresh);
            if (tracePackets) {
                trace=packetTiming(session.video.ssrc,session.video.stripes);
                receive=session._onPlainRtp;
                session._onPlainRtp=function(channel,rtp) {
                    if(channel===1) trace.observe(rtp);
                    return receive.call(this,channel,rtp);
                };
            }
            if (readback) timer = setTimeout(poll, 0);
            return start;
        },
        finish() {
            clearTimeout(timer);
            cancelAnimationFrame(animation);
            let packetTimingByStripe;
            if(trace) {
                session._onPlainRtp=receive;
                packetTimingByStripe=trace.finish();
                trace=null;
            }
            gaps.sort((a,b)=>a-b);
            const quantile = fraction => gaps.length ? gaps[Math.ceil(fraction*gaps.length)-1] : null;
            return {...counters(), polls, fullMarkerMatches: matches, packetTimingByStripe,
                windowRefreshGapMs: {samples:gaps.length, p50:quantile(.5), p95:quantile(.95),
                    p99:quantile(.99), max:quantile(1)}};
        },
    };
    const box = source.getBoundingClientRect();
    return {codec: session.video.codec, decoder: sink.stats.decoder, renderer:sink.stats.renderer,
        transport:sink._decoder?.transportStats, nativeSrtp: !!session._nativeMedia,
        stripes: session.video.stripes, media: [source.width, source.height], viewportCss: [box.width, box.height],
        devicePixelRatio};
})()"""

COUNTERS = ('pictures', 'videoPackets', 'videoBytes', 'authFailures', 'submitted', 'dropped',
            'decoded', 'stripeSets', 'commits', 'paintedRefreshes', 'referenceOnly', 'catchUps')


def source_cadence(start, end, scheduler):
    if start['scheduler'] != scheduler or end['scheduler'] != scheduler:
        raise RuntimeError('The AppKit fixture ran with the wrong source clock')

    def event_rate(count, clock):
        first, last = start[clock], end[clock]
        delta = end[count] - start[count]
        return round(delta / (last - first), 2) if delta > 0 and first is not None and last is not None and last > first else None

    callback_rate = event_rate('callbackCount', 'lastCallbackHostSeconds')
    target_rate = event_rate('callbackCount', 'lastTargetTimestampSeconds')
    if scheduler == 'display-link' and (callback_rate is None or target_rate is None):
        raise RuntimeError('The verified virtual-window Display Link did not report advancing callbacks and targets')
    return {
        'sourceCallbacksPerSecond': callback_rate,
        'sourceDrawCadenceHz': event_rate('drawCalls', 'lastDrawHostSeconds'),
        'displayLinkTimestampCadenceHz': event_rate('callbackCount', 'lastDisplayTimestampSeconds'),
        'displayLinkTargetCadenceHz': target_rate,
    }


def measure(dev, fixture, pid, seconds, readback, trace_packets, scheduler):
    initial_source = fixture.sample_timing()
    resource_start = process_resources.snapshot(pid)
    initial = dev.js(f'qaReadbackInterval.start({json.dumps(readback)}, {json.dumps(trace_packets)})')
    time.sleep(seconds)
    final = dev.js('qaReadbackInterval.finish()')
    resources = process_resources.difference(resource_start, process_resources.snapshot(pid))
    final_source = fixture.sample_timing()
    elapsed = (final['timeMs'] - initial['timeMs']) / 1000
    source_elapsed = (final_source['elapsedMs'] - initial_source['elapsedMs']) / 1000
    return {'readback':readback, 'viewerStart':initial, 'viewerEnd':final,
            'viewerIntervalSeconds':round(elapsed,3),
            'counterDeltas':{name:final[name]-initial[name] for name in COUNTERS},
            'counterRates':{name:round((final[name]-initial[name])/elapsed,2) for name in COUNTERS},
            'sourceStart':initial_source, 'sourceEnd':final_source, 'windowsProcessTree':resources,
            'sourceDrawsPerSecond':round((final_source['drawCalls']-initial_source['drawCalls'])/source_elapsed,2),
            **source_cadence(initial_source, final_source, scheduler)}


@contextmanager
def observe_session(dev, report):
    dev.js("""Promise.all([import('./noVNC/app/ui.js'),import('./ard/hp/video-sink.js')]).then(([{default:ui},{VideoSink}])=>{
        let session, attached;
        const changes=[];
        const failures=[];
        const failed=VideoSink.prototype._decoderFailed;
        VideoSink.prototype._decoderFailed=function(reason, ...details) {
            failures.push({timeMs:performance.now(), reason, decoder:this.stats.decoder, renderer:this.stats.renderer,
                commits:this.stats.commits, submitted:this.stats.submitted, decoded:this.stats.decoded,
                bufferedStripes:this._bufferedStripes, pending:this._decoder?.decodeQueueSize,
                processing:this._decoder?.processingQueueSize, transport:this._decoder?.transportStats,
                nativeLayout:this.stats.nativeLayout});
            if(failures.length>8) failures.shift();
            return failed.call(this,reason,...details);
        };
        window.qaOfficeSessionState = () => {
            const r=ui.rfb;
            if(r && r !== attached) {
                attached=r;
                r.addEventListener('ardhpstate', ({detail})=>{
                    const s=r._ardHp;
                    changes.push({timeMs:performance.now(), state:detail.state, failure:detail.failure,
                        reason:detail.reason, pictures:s?.stats.pictures, decoded:s?._sink?.stats.decoded});
                    if(changes.length>24) changes.shift();
                });
            }
            session = r?._ardHp ?? session;
            const sink = session?._sink;
            return {state:session?.state, failure:session?.failure, codecFallback:session?.stats.codecFallback,
                mediaPictures:session?.stats.pictures,
                decoder:sink?.stats.decoder, renderer:sink?.stats.renderer, transport:sink?._decoder?.transportStats,
                decoded:sink?.stats.decoded, commits:sink?.stats.commits, nativeLayout:sink?.stats.nativeLayout,
                transitions:changes.slice(),sinkFailures:failures.slice()};
        };
        qaOfficeSessionState();
    })""")
    try:
        yield
    finally:
        try:
            report['lastMediaState'] = dev.js('qaOfficeSessionState()')
        except RuntimeError:
            report['lastMediaState'] = {'state':'viewer unavailable'}


def run(executable, seconds, codec=None, stripes=None, report=None, trace_packets=False, feedback_ab=False,
        *, display_link=False, expect_codec=None, recover_under_motion=False, uninterrupted=False):
    if report is None:
        report = {}
    scheduler = 'display-link' if display_link else 'timer'
    requested_codec = None if codec in (None, 'auto') else codec
    expected_codec = expect_codec or requested_codec or 'h264'
    report.update({'buildSha256':studio_release_hash(executable), 'clipboardSync':False, 'requestedCodec':codec or 'auto',
              'expectedCodec':expected_codec, 'expectedStripes':stripes,
              'sourceScheduler':scheduler, 'sourceClockRequestHz':60,
              'rtpTrace':trace_packets, 'rateControlComparison': feedback_ab, 'uninterrupted':uninterrupted,
              'fixture':'AppKit office scrolling without input',
              'measurement':'Single session with three timed intervals; only endpoint CDP calls during each interval. '
                            'The browser rAF proxy counts callbacks observing commit changes, not display scanout.'})
    with (viewer('highperf', '4k', executable=executable, codec=requested_codec, mute_audio=True) as (dev, pid),
          observe_session(dev, report)):
        dev.js("window.ipc.postMessage('fullscreen')")
        ready = """(async () => {
            const {default:ui}=await import('./noVNC/app/ui.js');
            const h=ui.rfb?._ardHp;
            return h?.state === 'streaming' && h?._sink?.stats?.stripeSets > 0 && document.visibilityState === 'visible';
        })()"""
        report['initialMediaState'] = dev.js('qaOfficeSessionState()')
        wait_for(lambda: dev.js(ready), 25, 'The fullscreen 4K session did not start')
        report['readyMediaState'] = dev.js('qaOfficeSessionState()')
        with mac_native_fixture(lifetime=seconds*3+35, workload='office', dev=dev, passive_front=True,
                                display_link=display_link) as fixture:
            report['isolationAudit'] = fixture.audit
            if display_link:
                def display_link_ready():
                    sample = fixture.sample_timing()
                    return (sample['scheduler'] == scheduler and sample['callbackCount'] >= 2 and
                            sample['lastTargetTimestampSeconds'] is not None)
                wait_for(display_link_ready, 4, 'The verified virtual-window Display Link produced no usable callbacks')
            program = INSTALL
            if trace_packets:
                timing = Path(__file__).with_name('hp_packet_timing.js').read_text(encoding='utf-8')
                entry = 'const rfb = ui.rfb;'
                program = INSTALL.replace(entry, timing.replace('export function', 'function') + '\n' + entry)
            report['session'] = state = dev.js(program)
            if (state['codec'] != expected_codec or state['media'] != [3840, 2160] or
                    state['stripes'] not in (1, 4) or (stripes and state['stripes'] != stripes)):
                raise RuntimeError(f'The negotiated media was {state["codec"]} {state["media"]} with {state["stripes"]} '
                                   f'stripe(s). The test expected {expected_codec} at 3840×2160'
                                   + (f' with {stripes} stripe(s)' if stripes else ''))
            report['intervals'] = []
            for index, middle in enumerate((False, True, False)):
                if index == 0 or not uninterrupted:
                    wait_for(lambda:dev.js('qaReadbackInterval.fixtureRowsVisible()'),8,
                             'The four source row markers were not visible on the virtual screen')
                if feedback_ab:
                    feedback = dev.js(f"""import('./noVNC/app/ui.js').then(({{default:ui}})=>{{
                        if (!qaReadbackInterval.fixtureRowsVisible()) throw Error('Office fixture missing');
                        const s=ui.rfb._ardHp;
                        window.qaInitialFeedback ??= s._feedback.rateControl;
                        s._feedback.rateControl={str(not middle).lower()} && window.qaInitialFeedback;
                        return {{ ...s._feedback }};
                    }})""")
                    if not middle and not feedback['rateControl']:
                        raise RuntimeError('The rate control baseline is inactive')
                interval=measure(dev, fixture, pid, seconds, middle and not feedback_ab and not uninterrupted,
                                 trace_packets, scheduler)
                if feedback_ab:
                    interval['feedback'] = feedback
                if (index == 2 or not uninterrupted) and not dev.js('qaReadbackInterval.fixtureRowsVisible()'):
                    raise RuntimeError('The office window was no longer visible at the end of the sample')
                report['intervals'].append(interval)
            if recover_under_motion:
                dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
                    const r=ui.rfb, s=r._ardHp, old=s._sink, display=r._ardSelectedDisplay;
                    if(!qaReadbackInterval.fixtureRowsVisible() || !r.viewOnly || !r.ardOnVirtualDisplay() ||
                        !r._ardEncryptionEnabled || !s._autoHevcFallback) throw Error('Automatic HEVC fixture required');
                    const loss=old._planar?._gl.getExtension('WEBGL_lose_context');
                    if(!loss) throw Error('Context loss is unavailable');
                    window.qaOfficeRecovered=()=>ui.rfb===r && r._ardHp===s && r._ardSelectedDisplay===display &&
                        s._sink!==old && s._sink?._fullShown && s.state==='streaming' && s.video?.codec==='h264' &&
                        s.video.stripes===1 && s.stats.codecFallback;
                    loss.loseContext();
                    return true;
                })""")
                report['forcedContextLoss'] = wait_for(lambda:dev.js('qaOfficeRecovered()'), 18,
                                                        'H.264 did not recover on the same moving virtual screen')
                report['recoveredMedia'] = dev.js(INSTALL)
                wait_for(lambda:dev.js('qaReadbackInterval.fixtureRowsVisible()'), 8,
                         'The recovered canvas did not show the moving office fixture')
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--seconds', type=int, default=12, choices=range(10, 21), metavar='10–20')
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--codec', choices=['auto', 'h264', 'hevc'])
    parser.add_argument('--expect-codec', choices=['h264', 'hevc'],
                        help='Validate the negotiated codec independently of the automatic selection')
    parser.add_argument('--expect-stripes', type=int, choices=[1, 4])
    parser.add_argument('--packet-timing', action='store_true', help='Measure sequence loss and capture timing without saving video')
    parser.add_argument('--compare-rate-control', action='store_true', help='Keep readback off and compare RTCP rate control on/off/on')
    parser.add_argument('--recover-under-motion', action='store_true', help='Trigger GPU context loss after the timed auto HEVC samples')
    parser.add_argument('--uninterrupted', action='store_true', help='Verify the fixture pixels before and after timing; avoid all in-window GPU readbacks')
    parser.add_argument('--display-link', action='store_true', help='Clock the verified virtual office window with macOS Display Link')
    args = parser.parse_args()
    if args.expect_codec and args.codec in ('h264', 'hevc') and args.expect_codec != args.codec:
        parser.error('--expect-codec must match an explicitly requested codec')
    report = {}
    try:
        run(args.exe, args.seconds, args.codec, args.expect_stripes, report, args.packet_timing, args.compare_rate_control,
            display_link=args.display_link, expect_codec=args.expect_codec, recover_under_motion=args.recover_under_motion,
            uninterrupted=args.uninterrupted)
    except RuntimeError as error:
        report['failure'] = str(error)
    result = json.dumps(report, indent=2)+'\n'
    args.report.write_text(result, encoding='utf-8')
    print(result)
    if 'failure' in report:
        raise SystemExit(1)


if __name__ == '__main__':
    main()
