"""Associate native commit ACKs with unique ETW Presents on the same Windows clock."""

from bisect import bisect_left, bisect_right
from collections import Counter, defaultdict
from math import isfinite


# Account for quantization of the WebView's JS and CDP performance.now samples.
BROWSER_CLOCK_PADDING_MS = 0.2


def _browser_bounds(report, trace):
    clocks = [report[key] for key in ('clockBefore', 'clockAfter')]
    if any(clock.get('pageTimeOrigin') != trace['timeOriginMs'] for clock in clocks):
        raise ValueError('No two clock calibrations for the traced WebView document')
    low = min(clock['browser']['offsetLowMs'] for clock in clocks)
    high = max(clock['browser']['offsetHighMs'] for clock in clocks)
    if not (isfinite(low) and isfinite(high) and low <= high):
        raise ValueError('Invalid browser-to-QPC clock calibration')
    return low - BROWSER_CLOCK_PADDING_MS, high + BROWSER_CLOCK_PADDING_MS


def _present_rows(etw):
    fields = etw['rowFields']
    presents = []
    required = ('presentQpc', 'presentQpcMs', 'displayQpcMs', 'dropped', 'presentMode')
    for chain in etw['swapChains']:
        for raw in chain['rows']:
            row = dict(zip(fields, raw))
            present = {field: row[field] for field in required}
            present.update((field, row[field]) for field in ('apiReturnQpcMs', 'apiResult') if field in row)
            present['swapChain'] = chain['address']
            presents.append(present)
    return sorted(presents, key=lambda row: row['presentQpcMs'])


def _commit_windows(trace, offsets):
    painted = defaultdict(lambda: defaultdict(list))
    for source, stripe, don, time in trace['decoded']:
        painted[source][stripe].append((don, time))
    commit_windows = {}
    acks = defaultdict(list)
    for index, (source, stripes, ack_time) in enumerate(trace['presented']):
        acks[source].append((index, stripes))
        decoded = painted[source]
        if not stripes or any(len(decoded.get(stripe, [])) != 1 for stripe in stripes):
            continue
        last_paint = max(decoded[stripe][0][1] for stripe in stripes)
        if last_paint <= ack_time:
            commit_windows[index] = (last_paint + offsets[0], ack_time + offsets[1])
    return painted, acks, commit_windows


def _gap_details(report, matches):
    visible = report['physical']['visibleCaptures']
    brackets = {(first[3], last[3]): (first[1] / 10_000, last[1] / 10_000)
                for first, last in zip(visible, visible[1:])}
    authenticated = sorted((row[1] / 10_000, row[3]) for name in ('visibleCaptures', 'sameDrawCaptures')
                           for row in report['physical'].get(name, []))
    stamps = [stamp for stamp, _ in authenticated]

    def relative(stamp, bounds):
        first, last = bounds
        index = bisect_left(stamps, stamp)
        sample = authenticated[index] if index < len(authenticated) else None
        return {'fromGapStartMs': round(stamp - first, 3), 'toGapEndMs': round(last - stamp, 3),
                'strictlyInsideGap': first < stamp < last,
                'nextAuthenticatedSample': {'qpcMs': sample[0], 'draw': sample[1]} if sample else None}

    output = []
    for gap in report.get('streamWindowComparison', {}).get('windowGapDetails', []):
        pair = gap['fromDraw'], gap['toDraw']
        bounds = brackets.get(pair)
        rows = []
        for capture in gap.get('captures', []):
            source = capture['protocolId']
            match = matches.get(source, {'state': 'missing-native-stage-trace'})
            entry = dict(capture, **match)
            present = match.get('present')
            if present and bounds:
                entry['wgcTiming'] = {field: relative(present[field], bounds)
                                      for field in ('presentQpcMs', 'apiReturnQpcMs', 'displayQpcMs')
                                      if present.get(field) is not None}
            rows.append(entry)
        output.append({'fromDraw': pair[0], 'toDraw': pair[1], 'wgcGapQpcMs': bounds,
                       'protocolBracket': gap.get('protocolBracket'),
                       'unverifiedProtocolIds': gap.get('unverifiedProtocolIds', []), 'captures': rows})
    return output


def analyze_present_etw(report):
    """Join only complete, single native commit windows to unshared ETW records."""
    etw = report.get('presentEtw', {})
    if etw.get('state') != 'ok' or etw.get('rowsTruncated') or etw.get('excludedPidRows'):
        return {'state': 'unavailable', 'traceState': etw.get('state'),
                'reason': etw.get('reason', 'Missing, truncated or unscoped PresentMon rows')}
    trace = report['stageTrace']
    if (trace['stripes'] != 4 or trace['stopReason'] != 'finished' or any(trace['invalid'].values()) or
            report['physical'].get('sameDrawCapturesTruncated')):
        return {'state': 'unavailable', 'reason': 'Native or WGC trace lacks complete four-stripe timing'}
    try:
        offsets = _browser_bounds(report, trace)
    except ValueError as error:
        return {'state': 'unavailable', 'reason': str(error)}
    presents = _present_rows(etw)
    ticks = [row['presentQpcMs'] for row in presents]
    painted, acks, windows = _commit_windows(trace, offsets)
    # Sparse commits also claim a potentially shared ETW record. The endpoint
    # arrays count competing intervals without assigning by order or FPS.
    starts = sorted(span[0] for span in windows.values())
    ends = sorted(span[1] for span in windows.values())
    stripes = set(range(trace['stripes']))
    matches = {}
    for source, decoded in painted.items():
        if decoded.keys() != stripes or any(len(values) != 1 for values in decoded.values()):
            matches[source] = {'state': 'incomplete-or-duplicate-paints'}
            continue
        commits = acks[source]
        if len(commits) != 1 or len(commits[0][1]) != len(stripes) or set(commits[0][1]) != stripes:
            matches[source] = {'state': 'missing-or-split-ack'}
            continue
        span = windows.get(commits[0][0])
        if span is None:
            matches[source] = {'state': 'invalid-native-clock-order'}
            continue
        match = matches[source] = {'causalQpcMs': span}
        if span[0] < etw['readyQpcMs'] or span[1] > etw['stopQpcMs']:
            match['state'] = 'outside-etw-interval'
            continue
        left, right = bisect_left(ticks, span[0]), bisect_right(ticks, span[1])
        if right == left:
            match['state'] = 'no-present-in-bracket'
        elif right - left > 1:
            match.update(state='multiple-presents-in-bracket', candidates=right - left,
                         candidateSwapChains=sorted({row['swapChain'] for row in presents[left:right]}))
        elif bisect_right(starts, ticks[left]) - bisect_left(ends, ticks[left]) != 1:
            match['state'] = 'present-claimed-by-another-commit'
        elif (returned := presents[left].get('apiReturnQpcMs')) is not None and returned > span[1]:
            match['state'] = 'present-returned-after-ack-bracket'
        else:
            match.update(state='matched', present=presents[left])
    paired = [value['present'] for value in matches.values() if value['state'] == 'matched']
    chain_counts = Counter(row['swapChain'] for row in paired)
    compared_chains = sorted({row['swapChain'] for row in presents})
    api_only = etw.get('evidence') == 'dxgi-api-only'
    api_results = Counter(row['apiResult'] for row in paired if row.get('apiResult') is not None)
    return {'state': 'ok', 'browserOffsetBoundsMs': offsets, 'processId': etw['processId'],
            'evidence': etw.get('evidence', 'presentmon-display-tracking'),
            'etwSwapChains': compared_chains, 'matchedBySwapChain': dict(chain_counts),
            'noSingleSwapChain': len(compared_chains) > 1,
            'matchCounts': dict(Counter(row['state'] for row in matches.values())),
            'matched': len(paired), 'dropped': None if api_only else sum(row['dropped'] is True for row in paired),
            'withDisplayQpc': None if api_only else sum(row['displayQpcMs'] is not None for row in paired),
            'withSuccessfulApiResult': sum(count for code, count in api_results.items()
                                           if code < 0x80000000) if api_only else None,
            'apiResultCounts': {f'0x{code:08x}': count for code, count in sorted(api_results.items())} if api_only else None,
            'windowGaps': _gap_details(report, matches)}
