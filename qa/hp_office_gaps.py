"""Join content-free timing traces from one isolated office capture."""

from bisect import bisect_right
from collections import Counter, defaultdict
from math import ceil
from statistics import median


def offset(report, name):
    bounds = [report[key][name] for key in ('clockBefore', 'clockAfter')]
    low = min(item['offsetLowMs'] for item in bounds)
    high = max(item['offsetHighMs'] for item in bounds)
    return (low + high) / 2, (high - low) / 2


def spans(values):
    if not values:
        return None
    values = sorted(values)
    return {'min': round(values[0], 3), 'median': round(median(values), 3),
            'p95': round(values[ceil(.95 * len(values)) - 1], 3), 'max': round(values[-1], 3)}


def analyze_stages(report):
    trace = report['stageTrace']
    events = report['physical']['visibleCaptures']
    draws = report['drawTiming']
    if (draws['frameTimingsTruncated'] or report['physical'].get('sameDrawCapturesTruncated')
            or trace['stopReason'] != 'finished' or any(trace['invalid'].values())):
        raise RuntimeError('Trace contains truncated or invalid frame metadata')
    draw_ms = {frame: seconds * 1000 for frame, seconds in draws['frameTimings']}
    if len(draw_ms) != len(draws['frameTimings']):
        raise RuntimeError('Source frame identifiers repeated in this measurement')

    browser_offset, browser_error = offset(report, 'browser')
    mac_offset, mac_error = offset(report, 'mac')
    # WGC timestamps describe the final window. Its authenticated draw ID is
    # an AppKit counter, independent of the protocol capture ID in the sink.
    window = [(ticks / 10000, draw) for _, ticks, _, draw in events]
    if any(draw not in draw_ms for _, draw in window):
        raise RuntimeError('Mac draw history does not cover the measured window')

    stages = {}
    for stage in ('input', 'decoded', 'presented'):
        captures = defaultdict(dict)
        for row in trace[stage]:
            source = row[0]
            stripes = row[1] if stage == 'presented' else [row[1]]
            for stripe in stripes:
                captures[source][stripe] = row[-1] + browser_offset
        stages[stage] = captures
    if not all(stages.values()):
        raise RuntimeError('Missing receive, decode or native presentation trace')

    # Two-sided margin removes still-outstanding work on either trace edge.
    left = max(window[0][0], trace['startedAtMs'] + browser_offset) + 150
    right = min(window[-1][0], trace['endedAtMs'] + browser_offset) - 150
    if right <= left:
        raise RuntimeError('Window and media traces do not overlap')
    incoming = {source: rows for source, rows in stages['input'].items()
                if left <= min(rows.values()) and max(rows.values()) <= right}
    if not incoming:
        raise RuntimeError('No input captures in the measurement interval')
    offered = Counter(tuple(row[:3]) for row in trace['input'] if row[0] in incoming)
    decoded = Counter(tuple(row[:3]) for row in trace['decoded'] if row[0] in incoming)
    incomplete = {}
    for stage in ('decoded', 'presented'):
        missing = []
        for source, stripes in incoming.items():
            absent = stripes.keys() - stages[stage].get(source, {}).keys()
            if absent:
                missing.append([source, sorted(absent)])
        incomplete[stage] = {'count': len(missing), 'captures': missing}

    by_time = {name: sorted(max(rows.values()) for rows in captures.values()) for name, captures in stages.items()}
    repeats = sorted(item[1] / 10000 for item in report['physical'].get('sameDrawCaptures', []))
    largest_gaps = []
    for (earlier, prev), (later, current) in sorted(zip(window, window[1:]),
                                                     key=lambda pair: pair[1][0] - pair[0][0], reverse=True)[:12]:
        # These stage counts share a Windows clock, not a source identifier.
        # They must not be interpreted as identifying a particular AppKit draw.
        counts = {name: bisect_right(times, later) - bisect_right(times, earlier) for name, times in by_time.items()}
        largest_gaps.append({'fromDraw': prev, 'toDraw': current, 'windowGapMs': round(later - earlier, 3),
                             'macDrawGapMs': round(draw_ms[current] - draw_ms[prev], 3),
                             'betweenWindowSamples': counts, 'repeatSamples': bisect_right(repeats, later) -
                             bisect_right(repeats, earlier)})

    ages = [tick - (draw_ms[draw] + mac_offset) for tick, draw in window]
    if min(ages) < -mac_error - 1:
        raise RuntimeError('Source and window clock calibration is inconsistent')
    since_input = [max(stages['presented'][source][stripe] for stripe in rows) - max(rows.values())
                   for source, rows in incoming.items() if rows.keys() <= stages['presented'].get(source, {}).keys()]
    period = {}
    for stage, times in by_time.items():
        interior = [t for t in times if left <= t <= right]
        period[stage] = spans([b - a for a, b in zip(interior, interior[1:])])
    return {
        'clockUncertaintyMs': {'browser': round(browser_error, 3), 'mac': round(mac_error, 3)},
        'interiorSeconds': round((right - left) / 1000, 3),
        'receivedCaptureCount': len(incoming),
        'receivedStripesPerCapture': dict(sorted(Counter(len(rows) for rows in incoming.values()).items())),
        'accessUnits': {'received': offered.total(), 'missingAtDecoderOutput': (offered - decoded).total(),
                        'unexpectedAtDecoderOutput': (decoded - offered).total()},
        'inputCapturesMissingStripesAtLaterStage': incomplete,
        'captureSpacingMs': period,
        'macDrawToWindowMs': spans(ages),
        'lastInputStripeToLastNativeAckMs': spans(since_input),
        'largestWindowGaps': largest_gaps,
    }


def compare_bitstream_draws(report):
    """Match two types of content ID only through authenticated stripe pixels."""
    media = report['softwareMarkers']
    trace = report['stageTrace']
    rows = media.get('rows', [])
    if not rows:
        raise RuntimeError('The independent decoder returned no authenticated media stripe')
    by_au = {(source % 65536, stripe, don): source for source, stripe, don, _ in trace['input']}
    ack = {(source, stripe) for source, stripes, _ in trace['presented'] for stripe in stripes}
    captures = defaultdict(dict)
    access_units = defaultdict(dict)
    for row in rows:
        stripe = row['stripe']
        source = by_au.get((row['frameId'] % 65536, stripe, row['don']))
        if source is not None:
            captures[source][stripe] = (row['draw'], row['tick'])
            if 'encodedBytes' in row:
                access_units[source][stripe] = (row['encodedBytes'], row['firstVclType'])
    full_ids = set(range(trace['stripes']))
    complete, mixed = {}, []
    for source, stripes in captures.items():
        if stripes.keys() != full_ids:
            continue
        if len(set(stripes.values())) == 1:
            complete[source] = next(iter(stripes.values()))
        else:
            mixed.append(source)
    window = {(draw, tick) for _, _, tick, draw in report['physical']['visibleCaptures']}
    common = sorted(window & set(complete.values()))
    if len(common) < 3 or common[0][0] >= common[-1][0]:
        raise RuntimeError('The independent decoder and WGC lack a common authenticated measurement interval')
    low, high = common[0][0], common[-1][0]
    decoded = {source: marker for source, marker in complete.items() if low < marker[0] < high}
    verified_draws = {draw for draw, _ in window if low < draw < high}
    mac_draws = {draw for draw, _ in report['drawTiming']['frameTimings'] if low < draw < high}
    missed = mac_draws - verified_draws
    decoded_draws = {marker[0] for marker in decoded.values()}
    missed_after_ack = {draw for source, (draw, _) in decoded.items() if draw in missed and
                        all((source, stripe) in ack for stripe in full_ids)}
    # A missing draw alone cannot establish where it disappeared. Locate the
    # surrounding WGC images in this same stream by their authenticated pixels.
    by_marker = defaultdict(list)
    for source, marker in complete.items():
        by_marker[marker].append(source)
    gaps = []
    wire = trace.get('wireTiming') or {}
    rtp = defaultdict(list)
    feedback = defaultdict(list)
    for source, stripe, stamp, arrival in wire.get('rtp', []):
        rtp[source].append((stripe, stamp, arrival))
    for channel, packet_type, kind, when in wire.get('rtcp', []):
        feedback[channel, packet_type, kind].append(when)
    events = report['physical']['visibleCaptures']
    for before, after in zip(events, events[1:]):
        start, end = (before[3], before[2]), (after[3], after[2])
        if not (low <= start[0] < end[0] - 1 < high):
            continue
        detail = {'fromDraw': start[0], 'toDraw': end[0],
                  'windowGapMs': round((after[1] - before[1]) / 10_000, 3)}
        gaps.append(detail)
        first, last = sorted(by_marker[start]), sorted(by_marker[end])
        # Consecutive protocol pictures can carry the identical Mac draw.
        # Preserve all those copies around a gap; reject disjoint occurrences.
        if (not first or not last or first[-1] >= last[0] or last[-1] - first[0] > 4096 or
                first[-1] - first[0] + 1 != len(first) or last[-1] - last[0] + 1 != len(last)):
            detail['protocolBracket'] = None
            continue
        bracket = range(first[0], last[-1] + 1)
        detail.update(protocolBracket=[first[0], last[-1]],
                      unverifiedProtocolIds=[s for s in bracket if s not in complete],
                      captures=[{'protocolId': s, 'macDraw': complete[s][0],
                                 'allStripesAcknowledged': all((s, stripe) in ack for stripe in full_ids)}
                                for s in bracket if s in complete])
        for entry in detail['captures']:
            source = entry['protocolId']
            if access_units[source]:
                entry['encodedBytesByStripe'] = {s: item[0] for s, item in access_units[source].items()}
                entry['firstVclTypeByStripe'] = {s: item[1] for s, item in access_units[source].items()}
            if rtp[source]:
                first_packet = min(row[2] for row in rtp[source])
                entry['rtpTimestamps'] = sorted({row[1] for row in rtp[source]})
                entry['firstPacketBrowserMs'] = first_packet
                entry['precedingFeedbackMs'] = {
                    '/'.join(map(str, key)): round(first_packet - times[pos-1], 3)
                    for key, times in feedback.items() if (pos := bisect_right(times, first_packet))
                }
    return {
        'boundaryDrawIds': [low, high], 'macDrawsBetweenBounds': len(mac_draws),
        'windowDrawsOutsideCommonBounds': sorted({draw for draw, _ in window if draw < low or draw > high}),
        'windowGapDetails': gaps,
        'completeStreamCapturesBetweenBounds': len(decoded), 'distinctStreamDrawIds': len(decoded_draws),
        'distinctWindowDrawIds': len(verified_draws), 'mixedAuthenticatedProtocolCaptureIds': sorted(mixed),
        'windowMissesPresentInCompleteStreamAndAcknowledged': sorted(missed_after_ack),
        'windowMissesPresentInCompleteStreamWithoutFullAck': sorted((missed & decoded_draws) - missed_after_ack),
        'windowMissesWithoutCompleteStreamMarker': sorted(missed - decoded_draws),
        'windowDrawsWithoutCompleteStreamMarker': sorted(verified_draws - decoded_draws),
    }
