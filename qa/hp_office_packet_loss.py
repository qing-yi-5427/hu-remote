"""Observe local HEVC or H.264 RTP gaps in an isolated virtual office session."""

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import subprocess
import time

from clipboard_preflight import session_state
from hp_presented_office import STATE, clock_bracket, validate
from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from studio_display import studio_release_hash, viewer, window_handle


INSTALL = r"""(async (expectedDisplay, traceCommits, expectedCodec = 'hevc') => {
    const {default: ui} = await import('./noVNC/app/ui.js');
    const {PAYLOAD_TYPE_HEVC,PAYLOAD_TYPE_H264} = await import('./ard/hp/offer-template.js');
    const {VideoSink} = await import('./ard/hp/video-sink.js');
    const avc = expectedCodec === 'h264';
    const {extendSeq} = avc ? await import('./ard/hp/seq.js') : {};
    const {hasAvcIdr} = avc ? await import('./ard/hp/native-avc.js') : {};
    const expectedStripes = avc ? 1 : 4;
    const r = ui.rfb, session = r?._ardHp;
    const origin = performance.timeOrigin;
    const safe = () => {
        const displays = r?._ardDisplays?.map(({id}) => id) ?? [];
        const selected = r?._ardSelectedDisplay ?? (displays.length === 1 ? displays[0] : null);
        return ui.rfb === r && r?._ardHp === session && ui.connected && r.viewOnly &&
            r._ardEncryptionEnabled && r.ardOnVirtualDisplay?.() && selected === expectedDisplay &&
            displays.filter(id => id === expectedDisplay).length === 1 &&
            document.visibilityState === 'visible' && performance.timeOrigin === origin;
    };
    if (!session || !safe() || session.state !== 'streaming' || !session._nativeMedia?._active ||
        typeof session._beginReoffer !== 'function' || typeof session._resizeDone !== 'function') {
        throw Error('Verified native virtual media session is unavailable');
    }
    let attempt, restorePush, timer, delayed;
    const current = () => ({
        sameEncryptedReadOnlyVirtualDisplay: !!safe(), state: session.state,
        reoffering: session.reoffering(), codec: session.video?.codec, stripes: session.video?.stripes,
        media: [session.video?.width, session.video?.height], fullPicture: !!session._sink?._fullShown,
        renderer: session._sink?.stats?.renderer ?? (avc && session._sink?._ctx ? 'Canvas 2D' : undefined),
        decoder: session._sink?.stats?.decoder,
        commits: session._sink?.stats?.commits, videoPackets: session.stats.videoPackets,
        ...(avc ? {assemblerSkipped: session._assembler?.stats.skipped} : {}),
        authFailures: session.stats.authFailures,
    });
    const stopDrop = () => {
        clearTimeout(timer);
        restorePush?.();
        restorePush = null;
    };
    const originalOffer = session._beginReoffer;
    const originalVideoFailure = session._streamingFail;
    const originalResizeDone = session._resizeDone;
    const originalPicture = session._onPicture;
    const prototype = VideoSink.prototype;
    const present = prototype._present;
    const presented = prototype._picturePresented;
    const submitted = new WeakMap();
    if (traceCommits) {
        prototype._present = function () {
            if (!attempt || this !== session._sink || !this._decoder?.nativePresentation) {
                return present.apply(this, arguments);
            }
            const before = this._gpuAcks.length;
            const source = this._pendingSource;
            const dons = Array.from(this._pending.values(), frame => frame.timestamp);
            const result = present.apply(this, arguments);
            if (this._gpuAcks?.length === before + 1) {
                if (!submitted.has(this)) submitted.set(this, []);
                submitted.get(this).push({source, dons});
            }
            return result;
        };
    }
    if (avc || traceCommits) {
        prototype._picturePresented = function (source, full, stripes) {
            if (traceCommits && attempt && this === session._sink && attempt.acks.length < 3000) {
                const queue = submitted.get(this);
                const dons = queue?.[0]?.source === source ? queue.shift().dons : [];
                attempt.acks.push([this === attempt.sink ? 'initial' : 'replacement',
                    source, stripes ?? [], performance.now(), dons]);
            }
            if (avc && attempt?.drop && this === attempt.sink && this === session._sink && full && safe()) {
                const restart = attempt.sameSinkIdr;
                if (restart && restart.presentedAtMs == null && Number.isInteger(source) &&
                    ((source - restart.frame) & 0xffff) < 0x8000) {
                    restart.presentedAtMs = performance.now();
                    restart.presentedSource = source;
                }
            }
            return presented.apply(this, arguments);
        };
    }
    if (avc) {
        session._onPicture = function (picture) {
            if (attempt?.drop && !attempt.sameSinkIdr && this._sink === attempt.sink && safe() &&
                picture.codec === 'h264' && picture.key && picture.don > attempt.drop.absoluteDon &&
                hasAvcIdr(picture.data)) {
                attempt.sameSinkIdr = {don:picture.don, frame:picture.frame, atBrowserMs:performance.now(),
                    presentedAtMs:null};
            }
            return originalPicture.apply(this, arguments);
        };
    }

    function pSliceType(start) {
        const rbsp = [];
        let zeros = 0;
        for (const byte of start.subarray((start[0] & 31) === 29 ? 4 : 2)) {
            if (zeros === 2 && byte === 3) { zeros = 0; continue; }
            rbsp.push(byte);
            if (rbsp.length === 9) break;
            zeros = byte === 0 ? zeros + 1 : 0;
        }
        let bit = 0;
        const readBit = () => bit < rbsp.length * 8 ? (rbsp[bit >> 3] >> (7 - (bit++ & 7))) & 1 : null;
        function golomb() {
            let prefix = 0, marker;
            while ((marker = readBit()) === 0) if (++prefix > 31) return null;
            if (marker === null) return null;
            let value = 1;
            for (let i=0; i<prefix; i++) {
                const next=readBit();
                if (next === null) return null;
                value = value * 2 + next;
            }
            return value - 1;
        }
        if (golomb() === null) return null;
        const slice = golomb();
        return slice === 0 || slice === 5 ? slice : null;
    }

    function h264MiddleP(assembler, rtp, stripe) {
        const {payload, extension, seq}=rtp;
        if (rtp.payloadType !== PAYLOAD_TYPE_H264 || rtp.marker || extension?.length !== 8 ||
            !Number.isInteger(seq) || seq < 0 || seq > 0xffff || !(payload instanceof Uint8Array) ||
            payload[0] & 0x80 || payload[1] !== 1) return null;
        const fuKind=payload[0] & 31;
        if (fuKind !== 28 && fuKind !== 29 || payload.length < (fuKind === 29 ? 5 : 3)) return null;
        const count=(extension[4] << 8) | extension[5], frame=(extension[6] << 8) | extension[7];
        if (count < 3 || count > 8192) return null;
        const don=fuKind === 29 ? (payload[2] << 8) | payload[3] : frame;
        const extendedSeq=extendSeq(assembler._avcSeq.get(stripe) ?? seq, seq);
        for (const picture of assembler._pictures.values()) {
            if (picture.data || picture.stripe !== stripe || picture.frame !== frame || picture.count !== count ||
                (picture.don & 0xffff) !== don || picture.parts.has(extendedSeq)) continue;
            for (let distance=1; distance < count; distance++) {
                const part=picture.parts.get(extendedSeq-distance)?.fragment;
                if (!part || (part[0] & 0xe0) !== (payload[0] & 0xe0) || (part[1] & 0x7f) !== 1) break;
                if ((part[1] & 0x80) !== 0) {
                    const sliceType=pSliceType(part);
                    if (sliceType !== null) return {nalType:1, fuKind, sliceType, don, absoluteDon:picture.don,
                        frame, packetCount:count, startSeq:(extendedSeq-distance) & 0xffff};
                    break;
                }
            }
        }
        return null;
    }
    let failureReason = null;
    session._streamingFail = function (reason, ...rest) {
        failureReason = reason;
        try { return originalVideoFailure.call(this, reason, ...rest); }
        finally { failureReason = null; }
    };
    session._beginReoffer = function (...args) {
        if (attempt?.drop && attempt.offers.length < 12) {
            attempt.offers.push({atBrowserMs:performance.now(), automatic:!!this._recovering,
                reason:failureReason, generation:this._reofferGen + 1});
        }
        return originalOffer.apply(this, args);
    };
    session._resizeDone = function (...args) {
        const completed = this._resizeSignalled && this._sink?._fullShown && !this._resizeOldSink;
        const result = originalResizeDone.apply(this, args);
        if (completed && safe() && attempt?.drop && attempt.pictures.length < 12) {
            attempt.pictures.push({atBrowserMs:performance.now(), generation:this._reofferGen,
                ...current()});
        }
        return result;
    };
    const publicAttempt = () => attempt && ({...attempt, sinkChanged:session._sink !== attempt.sink,
        sink:undefined, end:current()});
    window.qaOfficePacketLoss = {
        arm(waitMs, quietEpochMs, chosenStripe, delayMs) {
            stopDrop();
            clearTimeout(delayed);
            const start = current(), assembler = session._assembler;
            if (!start.sameEncryptedReadOnlyVirtualDisplay || start.state !== 'streaming' ||
                start.codec !== expectedCodec || start.stripes !== expectedStripes || start.media.join('x') !== '3840x2160' ||
                !start.fullPicture || start.reoffering || !session._nativeMedia?._active ||
                !assembler || assembler.diag.next === null || assembler.diag.stalled) return {start};
            attempt = {start, sink:session._sink, drop:null, offers:[], pictures:[], acks:[], armExpired:false,
                scopeChangedBeforeDrop:false, quietEpochMs, delayMs, deliveredAtMs:null, additionalPacketsWithheld:0};
            const previous = assembler.push;
            const own = Object.hasOwn(assembler, 'push');
            assembler.push = function (rtp, ...args) {
                if (!safe() || session.state !== 'streaming' || session.reoffering() ||
                    session._assembler !== assembler || session.video.codec !== expectedCodec) {
                    attempt.scopeChangedBeforeDrop = !attempt.drop;
                    stopDrop();
                    return previous.call(this, rtp, ...args);
                }
                // Reproduce a partial final picture with no later completed
                // AU on this epoch. A replacement stream has its own assembler.
                if (attempt.drop) {
                    if (performance.now() < attempt.drop.atBrowserMs + quietEpochMs) {
                        attempt.additionalPacketsWithheld++;
                        return;
                    }
                    stopDrop();
                    return previous.call(this, rtp, ...args);
                }
                const {payload, extension, ssrc, seq, timestamp, payloadType} = rtp;
                const stripe = (ssrc - session.video.ssrc) >>> 0;
                if (avc) {
                    const fragment=stripe === 0 ? h264MiddleP(assembler, rtp, stripe) : null;
                    if (fragment) {
                        attempt.drop={...fragment, atBrowserMs:performance.now(), payloadType, stripe, ssrc, seq,
                            timestamp, bytes:payload.length};
                        stopDrop();
                        return;
                    }
                    return previous.call(this, rtp, ...args);
                }
                // HEVC FU continuation of a trailing, non-IRAP VCL NAL unit.
                // The assembler must already hold the preceding fragment of this picture.
                if (payloadType === PAYLOAD_TYPE_HEVC && stripe < session.video.stripes &&
                    (chosenStripe === null || stripe === chosenStripe) &&
                    payload?.length > 5 && extension?.length === 8 && ((payload[0] >> 1) & 63) === 49 &&
                    (payload[2] & 0xc0) === 0 && (payload[2] & 63) <= 9 && !rtp.marker) {
                    const packetCount = (extension[4] << 8) | extension[5];
                    const frame = (extension[6] << 8) | extension[7];
                    const don = (payload[3] << 8) | payload[4];
                    for (const picture of assembler._pictures.values()) {
                        const prior = picture.parts.get((seq - 1) & 0xffff)?.fragment;
                        if (!picture.data && picture.stripe === stripe && picture.frame === frame &&
                            (!quietEpochMs || (picture.don === assembler.diag.next && assembler._pictures.size === 1)) &&
                            picture.count === packetCount && packetCount > 2 && (picture.don & 0xffff) === don &&
                            !picture.parts.has(seq) && prior && !(prior[2] & 0x40) &&
                            (prior[2] & 63) === (payload[2] & 63)) {
                            attempt.drop = {atBrowserMs:performance.now(), payloadType, nalType:payload[2] & 63,
                                stripe, ssrc, seq, timestamp, don, frame, packetCount, bytes:payload.length};
                            if (quietEpochMs) {
                                clearTimeout(timer);
                                timer = setTimeout(stopDrop, quietEpochMs);
                            } else {
                                stopDrop();
                                if (delayMs) delayed = setTimeout(() => {
                                    if (safe() && session._assembler === assembler && !session.reoffering()) {
                                        attempt.deliveredAtMs = performance.now();
                                        previous.call(assembler, rtp, session._now());
                                    }
                                }, delayMs);
                            }
                            return;
                        }
                    }
                }
                return previous.call(this, rtp, ...args);
            };
            restorePush = () => { if (own) assembler.push = previous; else delete assembler.push; };
            timer = setTimeout(() => { attempt.armExpired = true; stopDrop(); }, waitMs);
            return publicAttempt();
        },
        finish() { stopDrop(); return publicAttempt(); },
        close() {
            clearTimeout(delayed);
            stopDrop();
            if (avc || traceCommits) {
                prototype._picturePresented = presented;
            }
            if (traceCommits) prototype._present = present;
            if (avc) delete session._onPicture;
            delete session._beginReoffer;
            delete session._streamingFail;
            delete session._resizeDone;
            delete window.qaOfficePacketLoss;
        },
    };
    return current();
})"""


def collect_probe(child, seconds):
    stdout, stderr = child.communicate(timeout=seconds + 12)
    if child.returncode:
        raise RuntimeError(stderr.strip() or 'The named-window WGC probe returned no measurement')
    capture = json.loads(stdout)
    if capture.get('officeGuard') is None or not capture.get('visibleCaptures'):
        raise RuntimeError('WGC did not authenticate the office nonce and source ID across all stripes')
    return capture


def start_probe(options, hwnd, nonce, seconds):
    if not nonce or len(nonce) != 8:
        raise RuntimeError('The office fixture did not issue a four-stripe nonce')
    return subprocess.Popen([str(options.probe), str(hwnd), str(seconds), options.backend, nonce],
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                            creationflags=subprocess.CREATE_NO_WINDOW)


def advance(first, second):
    # WGC can return two nonce-authenticated surfaces with the same compositor
    # timestamp when capture starts. The probe's read time orders those samples.
    return (second[0] >= first[0] and second[1] >= first[1]
            and 0 < (second[3] - first[3]) % 65536 < 32768)


def prove_motion(events, required):
    return (len(events) >= required and events[-1][1] > events[0][1]
            and all(advance(a, b) for a, b in zip(events, events[1:])))


def milliseconds(event):
    return event[1] / 10_000  # QPC in 100 ns units from WGC SystemRelativeTime


def analyze(capture, transition, clocks, timeout_s):
    events = capture['visibleCaptures']
    avc = transition.get('start', {}).get('codec') == 'h264'
    result = {'automaticRecoveryOffers': sum(offer['automatic'] for offer in transition['offers']),
              'recoveryCodec': None, 'recoveryRenderer': None,
              'freshPicturesAfterRecovery': 0, 'recovered': False, 'timeout': False,
              'mixedStripeSamplesAcrossWindow': capture['mixedStripeSamples'],
              'unverifiedSamplesAcrossWindow': capture['unverifiedAfterStart'],
              'guardFailuresAcrossWindow': capture['officeGuard']['guardFailuresAfterStart']}
    if avc:
        result['reversedSourceIds'] = sum((b[3] - a[3]) % 65536 >= 32768 for a,b in zip(events, events[1:]))
        result['postLossAuthFailures'] = transition['end']['authFailures']
    if not transition['drop']:
        result.update(mode='no-eligible-packet', timeout=transition['armExpired'])
        return result
    low = min(clock['offsetLowMs'] for clock in clocks)
    high = max(clock['offsetHighMs'] for clock in clocks)
    dropped_at = transition['drop']['atBrowserMs']
    drop_low, drop_high = dropped_at + low, dropped_at + high
    # Capture IDs in RTP use 16 bits. Each attempt observes a single old
    # decoder for a few seconds, well short of that ID's wrap period.
    result['partialAcksForDamagedPicture'] = [
        {'delayMs': round(stamp - dropped_at, 3), 'stripes': stripes, 'dons': dons}
        for epoch, source, stripes, stamp, dons in transition['acks']
        if epoch == 'initial' and source % 65536 == transition['drop']['frame']
        and stamp >= dropped_at and len(stripes) < 4
    ] if transition.get('acks') else None
    before = [event for event in events if milliseconds(event) < drop_low]
    result.update(beforeVerifiedPictures=len(before), injectionQpcMs=[drop_low, drop_high],
                  maxVisibleGapMs=round(max((milliseconds(end) - milliseconds(start)
                                            for start, end in zip(events, events[1:])), default=0), 3))
    if not prove_motion(before, 2) or not prove_motion(events, 2):
        result['mode'] = 'insufficient-coherent-motion'
        return result
    last_before = before[-1]
    if any(not offer['automatic'] for offer in transition['offers']):
        result['mode'] = 'concurrent-non-recovery-renegotiation'
        return result
    state = transition['end']
    if transition.get('delayMs') and (transition.get('deliveredAtMs') is None or
                                      transition['offers'] or transition['sinkChanged']):
        result['mode'] = 'delayed-fragment-did-not-resume-on-original-stream'
        return result
    if not state['sameEncryptedReadOnlyVirtualDisplay'] or state['state'] != 'streaming':
        result['mode'] = 'session-lost'
        return result
    offers = transition['offers']
    ready = (transition.get('deliveredAtMs') or dropped_at) + high
    if avc and (state['authFailures'] != transition['start']['authFailures'] or state['authFailures'] != 0):
        result['mode'] = 'media-authentication-changed'
        return result
    if avc and (state['codec'] != 'h264' or state['stripes'] != 1):
        result['mode'] = 'whole-h264-mode-lost'
        return result
    if offers:
        if avc and offers[0]['reason'] != 'stalled':
            result['mode'] = 'inconclusive-reoffer-not-triggered-by-assembly-gap'
            return result
        picture = next((picture for picture in transition['pictures']
                        if picture['generation'] == offers[-1]['generation']), None)
        if not picture or not transition['sinkChanged'] or state['reoffering']:
            result.update(mode='replacement-picture-timeout', timeout=True)
            return result
        ready = picture['atBrowserMs'] + high
    elif avc:
        restart = transition.get('sameSinkIdr')
        result['sameSinkIdr'] = restart
        if (not restart or restart.get('presentedAtMs') is None or transition['sinkChanged'] or
                state.get('assemblerSkipped', 0) <= transition['start'].get('assemblerSkipped', 0)):
            result.update(mode='same-sink-idr-recovery-not-observed', timeout=True)
            return result
        ready = restart['presentedAtMs'] + high
    after = [event for event in events if milliseconds(event) >= ready and advance(last_before, event)]
    repeated = capture.get('sameDrawCaptures', [])
    result['verifiedRepeatedOldIdDuringRecovery'] = sum(
        drop_high <= milliseconds(event) < (milliseconds(after[0]) if after else ready)
        and event[3] == last_before[3] for event in repeated)
    result['repeatedIdListTruncated'] = capture.get('sameDrawCapturesTruncated')
    if not after or milliseconds(after[0]) - drop_low > timeout_s * 1000:
        result.update(mode='wgc-picture-timeout', timeout=True)
        return result
    if not prove_motion(after, 3) or not state['fullPicture'] or state['media'] != [3840, 2160]:
        result['mode'] = 'incomplete-recovered-motion'
        return result
    first = milliseconds(after[0])
    before_ms = milliseconds(last_before)
    codec = state['codec']
    recovered_mode = f'{codec}-reoffer' if offers else 'same-sink-idr-resume' if avc else 'same-sink-local-resume'
    result.update(mode=recovered_mode, recovered=True,
                  recoveryCodec=codec, recoveryRenderer=state.get('renderer'),
                  freshPicturesAfterRecovery=len(after), firstRecoveredSourceId=after[0][3],
                  lastPreLossSourceId=last_before[3], lastPreLossToRecoveredMs=round(first - before_ms, 3),
                  recoveryToWgcMsBounds=[round(first - drop_high, 3), round(first - drop_low, 3)])
    if avc:
        result['firstVerifiedPostRecoveryIds'] = [event[3] for event in after[:8]]
        result['recoveryStripes'] = state['stripes']
    return result


def exercise_loss(dev, options, hwnd, nonce, trial):
    seconds = options.timeout + 6
    before_clock = clock_bracket(lambda: dev.js('performance.now()'), 6)
    with start_probe(options, hwnd, nonce, seconds) as child:
        try:
            time.sleep(1.25)  # WGC is already collecting when the single drop is armed.
            if child.poll() is not None:
                collect_probe(child, seconds)
                raise RuntimeError('The WGC observation stopped before the intended injection')
            args = [2000, options.quiet_epoch_ms, options.drop_stripe, options.delay_ms]
            trial['arm'] = dev.js(f'qaOfficePacketLoss.arm(...{json.dumps(args)})')
            if 'offers' not in trial['arm']:
                raise RuntimeError('The original 4K media session could not be safely armed')
            trial['capture'] = collect_probe(child, seconds)
        finally:
            if child.poll() is None:
                child.terminate()
            trial['transition'] = dev.js('qaOfficePacketLoss.finish()')
    after_clock = clock_bracket(lambda: dev.js('performance.now()'), 6)
    trial['browserToQpcClocks'] = [before_clock, after_clock]
    trial['outcome'] = analyze(trial['capture'], trial['transition'], trial['browserToQpcClocks'], options.timeout)


def explain_mixed(trial):
    # Join by marker *values* on all four stripes. The browser capture ID is
    # unrelated to AppKit's draw counter. Keep both identities in the report.
    wire = defaultdict(lambda: defaultdict(set))
    by_don = {}
    for row in trial['softwareMarkers']['rows']:
        marker = (row['tick'], row['draw'])
        wire[row['frameId']][row['stripe']].add(marker)
        by_don[row['don']] = (row['frameId'], row['stripe'], marker)
    mixed_at_input = {}
    ambiguous_captures = []
    for capture, rows in wire.items():
        if any(len(markers) > 1 for markers in rows.values()):
            ambiguous_captures.append(capture)
        elif len(rows) == 4:
            signature = tuple(next(iter(rows[stripe])) for stripe in range(4))
            if len(set(signature)) > 1:
                mixed_at_input[capture] = signature
    canvas = [None] * 4
    mixed_at_ack = []
    sizes = Counter()
    for epoch, capture, stripes, stamp, dons in trial['transition']['acks']:
        if epoch != 'replacement':
            continue
        sizes[len(stripes)] += 1
        for i, stripe in enumerate(stripes):
            unit = by_don.get(dons[i]) if i < len(dons) else None
            canvas[stripe] = unit[2] if unit and unit[:2] == (capture, stripe) else None
        if None not in canvas and len(set(canvas)) > 1:
            mixed_at_ack.append((tuple(canvas), capture, stripes, stamp))
    examples = []
    for _, qpc, ticks, draws in trial['capture']['mixedStripeCaptures']:
        signature = tuple(zip(ticks, draws))
        examples.append({'wgcQpc': qpc, 'windowDraws': draws,
                         'matchingMixedWireCaptureIds': [c for c, sig in mixed_at_input.items() if sig == signature],
                         'matchingNativeAcks': [[c, stripes, stamp] for sig, c, stripes, stamp in mixed_at_ack
                                                if sig == signature]})
    return {'verifiedSoftwareStripes': len(trial['softwareMarkers']['rows']),
            'fullMixedCapturesAtInput': sorted(mixed_at_input),
            'ambiguousCaptureIds': sorted(ambiguous_captures),
            'replacementAcksByStripeCount': dict(sizes), 'mixedAcknowledgedImages': len(mixed_at_ack),
            'windowExamples': examples}


def run(options, report):
    if not options.probe.is_file():
        raise RuntimeError('The named-window nonce-capable WGC probe binary is unavailable')
    expected_codec = 'h264' if options.h264 else 'hevc'
    report.update(executableSha256=studio_release_hash(options.exe), requestedLosses=options.losses,
                  windowsSessionState=session_state(), requestedNativeGpu=options.native_gpu,
                  requestedRecoveryTimeoutSeconds=options.timeout, pixelFormat=options.backend,
                  quietEpochMs=options.quiet_epoch_ms, requestedStripe=options.drop_stripe, delayedDeliveryMs=options.delay_ms,
                  method=f'An admitted {expected_codec.upper()} fragment is withheld at the assembler on an encrypted read-only virtual session. '
                         'A nonzero quietEpochMs suppresses subsequent video on that old stream only. '
                         'WGC samples the same window and nonce across all four stripes throughout recovery.',
                  losses=[])
    with viewer('highperf', '4k', executable=options.exe, native_gpu=options.native_gpu, mute_audio=True,
                codec='h264' if options.h264 else None) as (dev, pid):
        dev.js("window.ipc.postMessage('fullscreen')")
        report['start'] = wait_for(lambda: (state := dev.js(STATE)) and state['physicalViewport'] == [0, 0, 3840, 2160]
                                    and state['commits'] > 0 and state, 30, 'Fullscreen HP picture not ready')
        if options.h264:
            state = report['start']
            if (state['codec'] != 'h264' or state['stripes'] != 1 or state['media'] != [3840, 2160] or
                    not state['nativePictureConfirmed'] or state['authFailures'] != 0):
                raise RuntimeError('Expected a visible, authenticated 3840×2160 H.264 single-stripe session')
        else:
            validate(report['start'], options.native_gpu)
        display = fixture_display_id(dev)
        lifetime = 35 + options.losses * (options.timeout + 14)
        with mac_native_fixture(lifetime=lifetime, workload='office', dev=dev, passive_front=True,
                                office_guard=True, no_office_animation=True, display_link=options.h264) as fixture:
            report['isolationAudit'] = fixture.audit
            if fixture.audit['targetDisplay'] != display:
                raise RuntimeError('The passive fixture and virtual display do not match')
            hwnd = window_handle(pid).value
            nonce = fixture.presentation_nonce
            with start_probe(options, hwnd, nonce, 2) as child:
                try:
                    report['baseline'] = collect_probe(child, 2)
                finally:
                    if child.poll() is None:
                        child.terminate()
            if not prove_motion(report['baseline']['visibleCaptures'], 12):
                raise RuntimeError('The isolated office motion was not authenticated before injection')
            if report['baseline']['mixedStripeSamples'] or report['baseline']['unverifiedAfterStart']:
                raise RuntimeError('Baseline contains unverified or mixed output')
            dev.js(f'({INSTALL})({display}, {json.dumps(options.decode_last_recovery)}, {json.dumps(expected_codec)})')
            try:
                for index in range(options.losses):
                    trial = {'number': index + 1}
                    report['losses'].append(trial)
                    if window_handle(pid).value != hwnd or fixture_display_id(dev) != display:
                        raise RuntimeError('The tested window or virtual display changed before injection')
                    inspect_media = options.decode_last_recovery and index == options.losses - 1
                    if inspect_media:
                        from hp_office_au_probe import arm_next_stream, finish
                        arm_next_stream(dev, nonce, display, seconds=10)
                    exercise_loss(dev, options, hwnd, nonce, trial)
                    if inspect_media:
                        trial['softwareMarkers'] = finish(dev, nonce)
                        if not trial['softwareMarkers']['rows']:
                            raise RuntimeError('No independently authenticated HEVC stripe available for comparison')
                        if 'mixedStripeCaptures' not in trial['capture']:
                            raise RuntimeError('The WGC probe does not report individual mixed frames')
                        comparison = trial['mixedComparison'] = explain_mixed(trial)
                        if (not comparison['replacementAcksByStripeCount'] or
                                comparison['fullMixedCapturesAtInput'] or comparison['ambiguousCaptureIds'] or
                                comparison['mixedAcknowledgedImages']):
                            raise RuntimeError('The replacement HEVC stream or native commits failed the stripe comparison')
                    outcome = trial['outcome']
                    if not outcome['recovered']:
                        break
                    if fixture_display_id(dev) != display or window_handle(pid).value != hwnd:
                        raise RuntimeError('The tested window or virtual display changed after injection')
                    if index + 1 < options.losses and (outcome['recoveryCodec'] != 'hevc' or
                                                      outcome['freshPicturesAfterRecovery'] < 30):
                        report['nextLossBlocked'] = 'Second injection requires HEVC and 30 coherent advancing IDs after recovery'
                        break
                report['sourceEnd'] = fixture.sample_timing()
            finally:
                dev.js('try { window.qaOfficeAuProbe?.discard() } finally { window.qaOfficePacketLoss?.close() }')
    report['recoveredAll'] = (len(report['losses']) == options.losses and
                              all(loss['outcome']['recovered'] for loss in report['losses']))
    report['continuedHevcAll'] = report['recoveredAll'] and all(
        loss['outcome']['recoveryCodec'] == 'hevc' for loss in report['losses'])
    if options.h264:
        report['continuedH264All'] = report['recoveredAll'] and all(
            loss['outcome']['recoveryCodec'] == 'h264' for loss in report['losses'])
    report['noMixedSamplesDuringCapture'] = all(not loss['outcome']['mixedStripeSamplesAcrossWindow']
                                                for loss in report['losses'])
    report['allWindowsVerified'] = all(not (loss['outcome']['unverifiedSamplesAcrossWindow'] or
                                            loss['outcome']['guardFailuresAcrossWindow'])
                                       for loss in report['losses'])
    partial_acks = [loss['outcome'].get('partialAcksForDamagedPicture') for loss in report['losses']]
    report['damagedPartialCommitObserved'] = (any(partial_acks)
                                              if all(acks is not None for acks in partial_acks) else None)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--live-mac', action='store_true', required=True, help='Explicitly enable the passive virtual Mac test')
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--probe', type=Path, default=Path('target/present-probe/release/hu-present-probe.exe'))
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--h264', action='store_true', help='Exercise one authenticated P-slice loss on whole-screen H.264')
    parser.add_argument('--losses', type=int, choices=(1, 2), default=1)
    parser.add_argument('--drop-stripe', type=int, choices=range(4),
                        help='Select the same stripe in before-and-after comparisons')
    timing = parser.add_mutually_exclusive_group()
    timing.add_argument('--quiet-epoch-ms', type=int, choices=(0, 1600), default=0,
                        help='After the missing fragment, withhold later video on the same media epoch only')
    timing.add_argument('--delay-ms', type=int, choices=(75,), default=0,
                        help='Reinsert the valid packet on the same stream after this delay')
    parser.add_argument('--timeout', type=int, choices=range(5, 16), default=10, metavar='SECONDS')
    parser.add_argument('--backend', choices=('window', 'window-fp16'), default='window-fp16')
    parser.add_argument('--decode-last-recovery', action='store_true',
                        help='Read authenticated stripe markers from the last replacement HEVC stream using FFmpeg')
    route = parser.add_mutually_exclusive_group()
    route.add_argument('--native-gpu', action='store_true')
    route.add_argument('--auto-gpu', dest='native_gpu', action='store_const', const='auto')
    args = parser.parse_args()
    if args.h264 and (args.losses != 1 or args.drop_stripe not in (None, 0) or args.quiet_epoch_ms or
                      args.delay_ms or args.decode_last_recovery):
        parser.error('--h264 requires a single loss on stripe 0 and uses the standard same-session recovery check')
    if args.delay_ms and args.decode_last_recovery:
        parser.error('The delayed-packet control expects the same stream and has no replacement stream to decode')
    result = {}
    try:
        run(args, result)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        result.update(error=str(error), recoveredAll=False)
    finally:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
    expected_codec_pass = 'continuedH264All' if args.h264 else 'continuedHevcAll'
    raise SystemExit(0 if (result['recoveredAll'] and result[expected_codec_pass]
                           and result['noMixedSamplesDuringCapture'] and result['allWindowsVerified']
                           and (result['damagedPartialCommitObserved'] is False or
                                not args.decode_last_recovery)) else 1)
