"""Check whether a genuine one-stripe office update presents after the last ACK."""

import argparse
import json
from pathlib import Path
import subprocess
import time

from hp_office_packet_loss import collect_probe, prove_motion, start_probe
from hp_presented_office import STATE, clock_bracket, validate
from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from studio_display import studio_release_hash, viewer, window_handle


INSTALL = r"""(async (display) => {
    const [{default: ui}, {extendSeq}] = await Promise.all([
        import('./noVNC/app/ui.js'), import('./ard/hp/seq.js'),
    ]);
    const rfb = ui.rfb, session = rfb?._ardHp, sink = session?._sink, decoder = sink?._decoder;
    const socket = decoder?.socket;
    const guarded = () => {
        const displays = rfb?._ardDisplays ?? [];
        const selected = rfb?._ardSelectedDisplay ?? (displays.length === 1 ? displays[0].id : null);
        return ui.connected && ui.rfb === rfb && rfb?._ardHp === session && rfb.viewOnly &&
            rfb._ardEncryptionEnabled && rfb.ardOnVirtualDisplay?.() && selected === display &&
            displays.filter(d => d.id === display).length === 1 && session.state === 'streaming' &&
            !session.reoffering() && session.video?.codec === 'hevc' && session.video.stripes === 4 &&
            session.video.width === 3840 && session.video.height === 2160 && session._sink === sink &&
            sink._fullShown && sink._decoder === decoder && decoder.nativePresentation &&
            document.visibilityState === 'visible' && new URLSearchParams(location.search).get('deskClipboard') === '0';
    };
    if (!socket?.onmessage || !guarded() || window.qaOfficeTail) throw Error('Native isolated fixture required');
    const onmessage = socket.onmessage;
    const originalPaint = sink._paint, originalPresent = sink._picturePresented;
    const originalPush = sink.push, originalProgress = sink.assemblyProgress;
    const originalGpu = decoder.presentGpu;
    const painted = [], presented = [], arrivals = [], commits = [];
    const pendingDecode = [], pendingPresent = [];
    const deferred = [], targetArrivals = [], arrivalsAfterBoundary = [];
    let holdDecode = false, holdPresent = false, decodeTimer, presentTimer, releasedAt, expired = false;
    let quiet = false, quietTimer, quietCut, deliveredThrough, targetStripe, targetSource, quietStop, replayedAt;
    let targetOverflow = false;
    let deferredBytes = 0, deferredAuCount = 0, replayedAuCount = 0;
    const read = (details = true) => ({guard:!!guarded(), catchUp:sink._catchUpSource, catchUps:sink.stats.catchUps ?? 0,
        heldDecode:pendingDecode.length, heldPresent:pendingPresent.length, releasedAt, expired,
        pending:[...sink._captures].map(([source, capture]) => ({source, waited:capture.waited,
            stripe:[...capture.frames.keys()]})), painted:details ? painted.slice() : undefined,
        presented:details ? presented.slice() : undefined, targetSource, targetArrivals:targetArrivals.slice(), targetOverflow,
        quiet, quietStop, deferredAuCount, deferredBytes, replayedAt, replayedAuCount,
        commits:details ? commits.slice() : undefined,
        arrivalsAfterBoundary:details ? arrivalsAfterBoundary.slice() : undefined,
        heldCatchUpAcks:details ? arrivals.slice() : undefined});
    const releaseDecode = () => {
        clearTimeout(decodeTimer);
        holdDecode = false;
        const replay = pendingDecode.splice(0);
        if (guarded()) for (const message of replay) onmessage.call(socket, message);
    };
    const releasePresent = () => {
        clearTimeout(presentTimer);
        holdPresent = false;
        releasedAt = performance.now();
        const replay = pendingPresent.splice(0);
        if (guarded()) for (const message of replay) onmessage.call(socket, message);
    };
    const replayMedia = (reason = 'complete') => {
        if (!quiet) return;
        clearTimeout(quietTimer);
        quiet = false;
        quietStop = reason;
        replayedAt = performance.now();
        const items = deferred.splice(0);
        if (guarded()) for (const [call, args] of items) {
            if (!guarded()) break;
            call.apply(sink, args);
            if (call === originalPush) replayedAuCount++;
        }
    };
    const defer = (call, args, bytes = 0) => {
        if (deferred.length >= 384 || deferredBytes + bytes > 8 * 1024 * 1024) {
            replayMedia('capacity');
            return call.apply(sink, args);
        }
        deferred.push([call, args]);
        if (call === originalPush) {
            deferredAuCount++;
            deferredBytes += bytes;
        }
    };
    sink.push = function (picture) {
        if ((!quiet && targetSource === undefined) || !guarded()) return originalPush.apply(this, arguments);
        const source = extendSeq(sink._latestSource ?? picture.frame, picture.frame);
        const au = {source, stripe:picture.stripe, don:picture.don, atBrowserMs:performance.now()};
        if (quiet && targetSource === undefined && arrivalsAfterBoundary.length >= 256) {
            replayMedia('boundary-arrival-limit');
            return originalPush.apply(this, arguments);
        }
        if (arrivalsAfterBoundary.length < 256) arrivalsAfterBoundary.push(au);
        if (quiet && targetSource === undefined && source > quietCut && picture.stripe === targetStripe) {
            targetSource = source;
            targetArrivals.push(...arrivalsAfterBoundary.filter(entry => entry.source === source));
            if (deliveredThrough > source) {
                replayMedia('newer-capture-already-delivered');
                return originalPush.apply(this, arguments);
            }
        } else if (source === targetSource) {
            if (targetArrivals.length >= 32) {
                targetOverflow = true;
                replayMedia('target-arrival-limit');
                return originalPush.apply(this, arguments);
            }
            targetArrivals.push(au);
        }
        if (!quiet) return originalPush.apply(this, arguments);
        if (deferred.length && source <= targetSource) {
            // Never submit target stripes ahead of an earlier decoder-order AU.
            // Preserve both captures, but reject the experiment's ordering.
            replayMedia('interleaved-at-capture-boundary');
            return originalPush.apply(this, arguments);
        }
        if (targetSource !== undefined && source > targetSource) return defer(originalPush, [picture], picture.data.byteLength);
        deliveredThrough = Math.max(deliveredThrough, source);
        return originalPush.apply(this, arguments);
    };
    sink.assemblyProgress = function (...args) {
        // Once a newer capture is queued, its assembly notifications stay with it.
        if (guarded() && quiet && deferred.length) return defer(originalProgress, args);
        return originalProgress.apply(this, args);
    };
    socket.onmessage = function (message) {
        const bytes = message.data instanceof ArrayBuffer ? new Uint8Array(message.data) : null;
        if (guarded() && bytes) {
            if (holdDecode && (bytes.length === 16 || bytes.length === 9)) {
                if (pendingDecode.length < 8) { pendingDecode.push(message); return; }
                releaseDecode();
            }
            if (holdPresent && bytes.length === 2 && bytes[0] === 255 && bytes[1] === 0 &&
                (pendingPresent.length || (sink._catchUpSource !== null && sink._gpuAcks[0]?.source >= sink._catchUpSource))) {
                if (pendingPresent.length < 12) {
                    pendingPresent.push(message);
                    if (arrivals.length < 12) arrivals.push({atBrowserMs:performance.now(), source:sink._gpuAcks[pendingPresent.length - 1]?.source});
                    return;
                }
                expired = true;
                releasePresent();
            }
        }
        return onmessage.call(this, message);
    };
    sink._paint = function (frame) {
        if (guarded() && painted.length < 2048) painted.push({atBrowserMs:performance.now(),
            source:sink._sourceOf.get(frame.timestamp), stripe:sink._stripeOf.get(frame.timestamp), don:frame.timestamp});
        return originalPaint.call(this, frame);
    };
    sink._picturePresented = function (source, full, stripes) {
        if (guarded() && presented.length < 1024) presented.push({atBrowserMs:performance.now(), source, full, stripes});
        return originalPresent.apply(this, arguments);
    };
    decoder.presentGpu = function (tiles) {
        const atBrowserMs = performance.now();
        const result = originalGpu.apply(this, arguments);
        if (result && guarded() && commits.length < 1024) commits.push({atBrowserMs, source:sink._pendingSource,
            stripes:tiles.map(({stripe, frame}) => [stripe, frame.timestamp])});
        return result;
    };
    window.qaOfficeTail = {
        read,
        arm() {
            if (!guarded() || holdDecode || holdPresent) throw Error('Native isolated fixture unavailable');
            holdDecode = holdPresent = true;
            decodeTimer = setTimeout(releaseDecode, 190);
            presentTimer = setTimeout(() => { expired = true; releasePresent(); }, 1000);
        },
        armQuiet(stripe) {
            if (!guarded() || !holdPresent || quiet || !Number.isInteger(sink._latestSource)) {
                throw Error('The native ACK hold was not ready');
            }
            quiet = true;
            quietCut = deliveredThrough = sink._latestSource;
            targetStripe = stripe;
            quietTimer = setTimeout(() => replayMedia('time-limit'), 1600);
            return {atBrowserMs:performance.now(), sourceBoundary:quietCut};
        },
        release() { releaseDecode(); releasePresent(); return read(); },
        replay() { replayMedia(); return read(); },
        close() {
            if (holdDecode) releaseDecode();
            if (holdPresent) releasePresent();
            replayMedia('cleanup');
            socket.onmessage = onmessage;
            delete sink.push;
            delete sink.assemblyProgress;
            delete sink._paint;
            delete sink._picturePresented;
            delete decoder.presentGpu;
            delete window.qaOfficeTail;
        },
    };
    return read();
})"""


def summarize(capture, base, marker, condition, after, offsets, *, replayed=None, final=None):
    # WGC has correctly authenticated all four individual stripe nonces. This
    # one expected vector reflects the explicit sparse source update.
    expected_draws = [base['draw']] * 4
    expected_ticks = [base['tick']] * 4
    expected_draws[marker['stripe']] = marker['draw']
    expected_ticks[marker['stripe']] = marker['tick']
    matches = [sample for sample in capture['mixedStripeCaptures']
               if sample[2] == expected_ticks and sample[3] == expected_draws]
    target = condition['source'] if condition else None
    stale_pending = any(item['source'] == target for item in after['pending'])
    released = after['releasedAt']
    target_dons = {}
    for row in final['targetArrivals'] if final else []:
        stripe, don = row['stripe'], row['don']
        target_dons[stripe] = max(don, target_dons.get(stripe, don))
    target_stripes = set(target_dons) if replayed else {marker['stripe']}
    accepted = [entry for entry in after['presented'] if entry['source'] == target and
                set(entry.get('stripes', [])) == target_stripes and entry['atBrowserMs'] >= released]
    later_decodes = sum(entry.get('source', -1) > target for entry in after['painted']) if condition else 0
    stamps = [sample[1] / 10_000 for sample in matches]
    lower = min(clock['offsetLowMs'] for clock in offsets)
    upper = max(clock['offsetHighMs'] for clock in offsets)
    replay_at = replayed.get('replayedAt') if replayed else None
    base_proven = any(sample[2] == base['tick'] and sample[3] == base['draw'] and
                      sample[1] / 10_000 < released + lower
                      for sample in capture.get('visibleCaptures', []))
    posted = [stamp for stamp in stamps if stamp >= released + upper and
              (replay_at is None or stamp < replay_at + lower)]
    gpu_tail = [commit for commit in after.get('commits', []) if commit['source'] == target]
    concurrent = [commit for commit in after.get('commits', [])
                  if replay_at is not None and released <= commit['atBrowserMs'] < replay_at and
                  commit['source'] != target]
    outcome = 'inconclusive-catch-up-condition-not-observed'
    invalid_target = replayed and (final['targetOverflow'] or len(target_stripes) == 4)
    if invalid_target:
        outcome = 'inconclusive-target-capture-was-not-sparse'
    if condition:
        if replayed and (not after['quiet'] or replayed.get('quietStop') != 'complete' or
                         replayed['deferredAuCount'] != replayed['replayedAuCount']):
            outcome = 'inconclusive-media-hold-did-not-complete'
        elif replayed and (invalid_target or marker['stripe'] not in target_stripes or
                           target_stripes != set(condition['stripe'])):
            outcome = 'inconclusive-target-capture-was-not-sparse'
        elif replayed and any(stamp < released + upper for stamp in stamps):
            outcome = 'inconclusive-expected-marker-was-already-visible'
        elif replayed and not base_proven:
            outcome = 'inconclusive-final-full-baseline-not-observed'
        elif replayed and any(commit['atBrowserMs'] < released for commit in gpu_tail):
            outcome = 'inconclusive-target-commit-predated-ack-release'
        elif later_decodes:
            outcome = 'inconclusive-update-was-not-the-last-decode'
        # A preceding capture can update a disjoint band during the same ACK
        # callback. It cannot put the marker pixels in the target band.
        elif replayed and any(entry['source'] >= target or not entry['stripes'] or
                              any(stripe in target_stripes for stripe, _ in entry['stripes'])
                              for entry in concurrent):
            outcome = 'inconclusive-different-commit-during-quiet-window'
        elif (accepted and posted and not stale_pending and
              (not replayed or (len(gpu_tail) == 1 and
                                sorted(gpu_tail[0]['stripes']) == sorted([stripe, don] for stripe, don in target_dons.items()) and
                                gpu_tail[0]['atBrowserMs'] + upper <= posted[0]))):
            outcome = 'pass-tail-presented-after-real-ack'
        elif not accepted and not posted and stale_pending and (not replayed or not gpu_tail):
            outcome = 'tail-still-pending-after-real-ack'
        else:
            outcome = 'inconclusive-tail-evidence-disagreed'
    return {'outcome':outcome, 'expectedSparseWindowSamples':len(matches), 'firstExpectedSamples':matches[:16],
            'lastPendingCapture':stale_pending, 'laterDecodes':later_decodes, 'tailCommits':accepted,
            'tailGpuSubmissions':gpu_tail, 'otherCommitsDuringQuietWindow':concurrent,
            'targetStripes':sorted(target_stripes),
            'finalFullBaseObservedBeforeAckRelease':base_proven,
            'samplesBetweenReleaseAndReplay':len(posted),
            'delayedAckReleaseToVisibleMs':([round(posted[0] - released - upper, 3),
                                             round(posted[0] - released - lower, 3)] if posted else None)}


def run(options, report):
    if not options.probe.is_file():
        raise RuntimeError('The mixed-stripe-aware WGC probe binary is unavailable')
    report['executableSha256'] = studio_release_hash(options.exe)
    report['mode'] = ('controlled-ack-delay-and-media-hold' if options.quiet_tail else
                      'controlled-local-ack-delay' if options.hold_acks else 'observational')
    with viewer('highperf', '4k', executable=options.exe, native_gpu=True, mute_audio=True) as (dev, pid):
        dev.js("window.ipc.postMessage('fullscreen')")
        validate(wait_for(lambda: (state := dev.js(STATE)) and state['physicalViewport'] == [0, 0, 3840, 2160] and
                          state.get('nativePictureConfirmed') and state, 24, 'The native 4K viewer did not become ready'), True)
        display = fixture_display_id(dev)
        hwnd = window_handle(pid).value
        with mac_native_fixture(lifetime=35, workload='office', dev=dev, passive_front=True, office_guard=True,
                                no_office_animation=True, sparse_tail=True) as fixture:
            report['isolationAudit'] = fixture.audit
            nonce = fixture.presentation_nonce
            with start_probe(options, hwnd, nonce, 2) as child:
                try:
                    baseline = collect_probe(child, 2)
                finally:
                    if child.poll() is None:
                        child.terminate()
            if not prove_motion(baseline['visibleCaptures'], 12) or 'mixedStripeCaptures' not in baseline:
                raise RuntimeError('The WGC probe did not authenticate motion or lacks mixed-stripe samples')
            report['before'] = dev.js(f'({INSTALL})({display})')
            try:
                first_clock = clock_bracket(lambda: dev.js('performance.now()'), 6)
                with start_probe(options, hwnd, nonce, 5) as child:
                    try:
                        time.sleep(.8)
                        if options.hold_acks:
                            dev.js('qaOfficeTail.arm()')
                            deadline = time.monotonic() + .28
                            while time.monotonic() < deadline:
                                if dev.js('qaOfficeTail.read(false).catchUp !== null'):
                                    break
                                time.sleep(.007)
                        report['base'] = fixture.office_tail()
                        if options.quiet_tail:
                            report['sourceSettleMs'] = options.settle_ms
                            # Give WindowServer and the video source a new capture opportunity
                            # after the final full redraw, before issuing the one-band update.
                            time.sleep(options.settle_ms / 1000)
                            report['quietBoundary'] = dev.js('qaOfficeTail.armQuiet(2)')
                            marker_issued = report['quietBoundary']['atBrowserMs']
                        else:
                            marker_issued = dev.js('performance.now()')
                        report['markerIssuedBrowserMs'] = marker_issued
                        report['marker'] = fixture.office_tail(draw=True)
                        stripe = report['marker']['stripe']
                        condition = None
                        deadline = time.monotonic() + (.55 if options.quiet_tail else .32)
                        # Require the real sparse wait to expire before any held native ACK is released.
                        while time.monotonic() < deadline:
                            phase = dev.js('qaOfficeTail.read(false)' if options.quiet_tail else 'qaOfficeTail.read()')
                            anchor = phase['catchUp']
                            if not phase['guard'] or phase['expired'] or (options.quiet_tail and not phase['quiet']):
                                break
                            if anchor is not None and phase['heldPresent']:
                                if options.quiet_tail:
                                    group = phase['targetArrivals']
                                    expected_stripes = {entry['stripe'] for entry in group}
                                    if len(expected_stripes) == 4:
                                        break
                                    after_marker = {phase.get('targetSource')} if group else set()
                                else:
                                    expected_stripes = {stripe}
                                    after_marker = {entry.get('source') for entry in phase['painted']
                                                    if entry['atBrowserMs'] >= marker_issued and entry.get('stripe') == stripe}
                                condition = next((item for item in phase['pending'] if item['source'] > anchor and
                                                  item['waited'] and set(item['stripe']) == expected_stripes and
                                                  item['source'] in after_marker), None)
                                if condition:
                                    break
                            time.sleep(.011)
                        report['beforeAckRelease'] = dev.js('qaOfficeTail.read()')
                        report['condition'] = condition
                        dev.js('qaOfficeTail.release()')
                        quiet_end = replayed = None
                        if options.quiet_tail:
                            if condition:
                                time.sleep(.40)
                            quiet_end = report['beforeMediaReplay'] = dev.js('qaOfficeTail.read()')
                            replayed = report['mediaReplay'] = dev.js('qaOfficeTail.replay()')
                        report['capture'] = collect_probe(child, 5)
                    finally:
                        if child.poll() is None:
                            child.terminate()
                after = report['end'] = dev.js('qaOfficeTail.read()')
                if not after['guard'] or fixture_display_id(dev) != display or window_handle(pid).value != hwnd:
                    raise RuntimeError('The guarded fixture changed while testing sparse presentation')
                last_clock = clock_bracket(lambda: dev.js('performance.now()'), 6)
                report['browserToQpcClocks'] = [first_clock, last_clock]
                report['result'] = summarize(report['capture'], report['base'], report['marker'], condition,
                                             quiet_end if quiet_end is not None else after, (first_clock, last_clock),
                                             replayed=replayed, final=after)
            finally:
                dev.js('window.qaOfficeTail?.close()')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--live-mac', action='store_true', required=True)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--probe', type=Path, required=True)
    parser.add_argument('--backend', choices=('window', 'window-fp16'), default='window-fp16')
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--hold-acks', action='store_true', help='Boundedly delay delivery of genuine local bridge messages')
    parser.add_argument('--quiet-tail', action='store_true', help='Keep newer real AUs out of the decoder through the ACK verdict')
    parser.add_argument('--settle-ms', type=int, choices=range(60, 251), default=150, metavar='60-250',
                        help='Delay between the last full draw and the one-stripe marker in quiet mode')
    options = parser.parse_args()
    if options.quiet_tail and not options.hold_acks:
        parser.error('--quiet-tail requires --hold-acks')
    report = {}
    try:
        run(options, report)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        report['error'] = str(error)
    finally:
        options.report.parent.mkdir(parents=True, exist_ok=True)
        options.report.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    raise SystemExit(0 if report.get('result', {}).get('outcome') == 'pass-tail-presented-after-real-ack' else 1)
