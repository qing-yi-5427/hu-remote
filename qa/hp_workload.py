"""Measure the real ARD High Performance overlay while Safari renders a 60 Hz fixture."""

import json
from pathlib import Path
import statistics
import time

from legacy_session import key, wait_for
from mac_fixture import mac_fixture, mac_native_fixture
from process_resources import difference, snapshot


OFFICE_PROBE = """(() => {
    const rfb = window.testUI.rfb;
    const canvas = rfb?._canvas;
    const source = document.querySelector('canvas.noVNC_ard_hp_overlay');
    if (!canvas || source?.width !== 3840 || source.height !== 2160 ||
        new URLSearchParams(location.search).get('deskClipboard') !== '0')
        throw Error('Office input requires the dedicated 4K viewer with clipboard disabled');
    canvas.focus({preventScroll: true});
    const sample = document.createElement('canvas');
    sample.width = 1152;
    sample.height = 1;
    const context = sample.getContext('2d', {willReadFrequently: true});
    window.arpOfficeKeyAt = null;
    window.addEventListener('keydown', event => {
        if (event.code === 'F20') window.arpOfficeKeyAt = performance.now();
    }, true);
    window.arpOfficeRead = () => {
        if (window.testUI.rfb !== rfb || !rfb.ardHighPerformanceActive ||
            !rfb._ardEncryptionEnabled || rfb.viewOnly ||
            document.hidden || document.activeElement !== canvas || !document.hasFocus())
            return null;
        context.drawImage(source, 600, 140, 1152, 1, 0, 0, 1152, 1);
        const marker = context.getImageData(0, 0, 1152, 1).data;
        const words = [0, 0, 0];
        for (let bit = 0; bit < 48; bit++)
            if (marker[(12 + bit * 24) * 4] > 127) words[bit >> 4] |= 1 << (bit % 16);
        const selected = words[1] % 8;
        const visible = index => {
            context.drawImage(source, 459, 208 + index * 32, 1, 1, 0, 0, 1, 1);
            const [r, g, b] = context.getImageData(0, 0, 1, 1).data;
            return g > 145 && b > 150 && g - r > 75;
        };
        const highlighted = visible(selected) && !visible((selected + 7) % 8);
        return {nonce: words[0], actions: words[1], draw: words[2], highlighted};
    };
})()"""


def type_without_clipboard(dev, text):
    dev.js(f"""(async () => {{
        const {{default: UI}} = await import('./noVNC/app/ui.js');
        for (const char of {json.dumps(text)}) UI.rfb.sendKey(char.codePointAt(0), '');
    }})()""")


def open_in_remote_safari(dev, url):
    dev.js("import('./noVNC/app/ui.js').then(({default:UI}) => { window.ardBenchUi = UI; })")
    key(dev, 0xff1b)
    time.sleep(.2)
    key(dev, 0xffeb, ord(' '))
    time.sleep(.5)
    key(dev, 0xffeb, ord('a'))
    type_without_clipboard(dev, 'Safari')
    time.sleep(.6)
    key(dev, 0xff0d)
    time.sleep(2)
    key(dev, 0xffeb, 0xffe1, ord('n'))
    time.sleep(1)
    key(dev, 0xffeb, ord('l'))
    time.sleep(.4)
    type_without_clipboard(dev, url)
    time.sleep(.4)
    key(dev, 0xff0d)


def summarize(payload, samples):
    if len(samples) < 2:
        return {'observedFrames': len(samples)}
    first, last = samples[0], samples[-1]
    elapsed = (last[0] - first[0]) / 1000
    displayed = len(samples) - 1
    source_frames = last[2] - first[2]
    gaps = sorted(new[0] - old[0] for old, new in zip(samples, samples[1:]))
    per_second = [0] * int((payload['horizonMs'] - 1000) // 1000)
    for time_ms, _, _ in samples:
        index = int((time_ms - 1000) // 1000)
        if 0 <= index < len(per_second):
            per_second[index] += 1
    return {
        'secondsBetweenFirstAndLastCounter': round(elapsed, 3),
        'actualSampleHorizonMs': payload['horizonMs'],
        'observedSourceFrames': source_frames,
        'observedSourceFps': round(source_frames / elapsed, 2),
        'sourceMissedClockTicks': max(0, last[1] - first[1] - source_frames),
        'observedViewerFrames': displayed,
        'observedViewerFps': round(displayed / elapsed, 2),
        'unobservedSourceFrames': max(0, source_frames - displayed),
        'frameGapP50Ms': round(statistics.median(gaps), 2),
        'frameGapP95Ms': round(gaps[int(.95 * (len(gaps) - 1))], 2),
        'frameGapP99Ms': round(gaps[int(.99 * (len(gaps) - 1))], 2),
        'frameGapMaxMs': round(gaps[-1], 2),
        'gapsOver25Ms': sum(gap > 25 for gap in gaps),
        'tailWithoutVisibleChangeMs': round(payload['horizonMs'] - last[0], 2),
        'pollsPerSecond': round(payload['polls'] * 1000 / payload['horizonMs'], 2),
        'observedViewerFramesBySecond': per_second,
        'observedFpsAcrossCompleteSeconds': round(sum(per_second) / len(per_second), 2) if per_second else None,
    }


def source_measurement(fixture, initial):
    final = fixture.sample()
    elapsed = final['elapsedMs'] - initial['elapsedMs']
    draws = final['drawCalls'] - initial['drawCalls']
    return {'appKitGeometry': fixture.geometry(), 'isolationAudit': fixture.audit, 'appKitSourceInitial': initial,
            'appKitSourceFinal': final, 'appKitDrawsPerSecond': round(1000 * draws / elapsed, 2) if elapsed else None}


def office_action(dev, fixture):
    geometry = fixture.geometry()
    before = fixture.office_state()
    if (geometry['sessionLocked'] == 1 or geometry['activeSpace'] != 1 or geometry['onScreen'] == 0
            or not before['ownsKeyboard']):
        raise RuntimeError('No office input sent: the fixture is not the visible, unlocked key window.')
    visual = dev.js("arpOfficeRead()")
    if not visual or not visual['highlighted'] or any(visual[k] != before[k] for k in ('nonce', 'actions', 'draw')):
        raise RuntimeError('No office input sent: the decoded video does not match the focused fixture.')

    key_event = dict(key='F20', code='F20', windowsVirtualKeyCode=131, nativeVirtualKeyCode=131, modifiers=0)
    dev.js("window.arpOfficeKeyAt = null")
    armed_at = time.monotonic()
    armed = fixture.office_state(arm=True)
    if (not armed['ownsKeyboard'] or not armed['armed']
            or any(armed[k] != before[k] for k in ('nonce', 'actions', 'draw'))
            or time.monotonic() - armed_at > .25):
        raise RuntimeError('No office input sent: the key window did not freshly authorize the fixture action.')
    try:
        dev.call("Input.dispatchKeyEvent", timeout=.4, type='rawKeyDown', **key_event)
    finally:
        dev.call("Input.dispatchKeyEvent", timeout=.4, type='keyUp', **key_event)

    action = before['actions'] + 1
    observed = wait_for(
        lambda: (state if (state := fixture.office_state())['actions'] == action and state['draw'] > 0 else None),
        3, 'The fixture did not confirm the editor-row selection input.',
    )
    rendered = wait_for(
        lambda: dev.js(f"""(() => {{
            const v = arpOfficeRead();
            return v?.nonce === {observed['nonce']} && v.actions === {action} &&
                   v.draw === {observed['draw']} && v.highlighted && window.arpOfficeKeyAt !== null
                ? {{ms: Math.round((performance.now() - window.arpOfficeKeyAt) * 10) / 10}} : null;
        }})()"""),
        3, 'The video did not show the confirmed editor-row highlight.',
    )
    return {'action': action, 'selectedRow': action % 8 + 1, 'draw': observed['draw'], 'echoObservedMs': rendered['ms']}


def run_traced_workload(dev, source, fixture, seconds, active_office):
    if active_office:
        dev.js(OFFICE_PROBE)
    dev.js("window.arpHpRun = null; void (" + source +
           ").then(result => window.arpHpRun = {result}, () => window.arpHpRun = {failed: true}); true")
    started = time.monotonic()
    checkpoints, interactions = [], []
    next_snapshot, next_input = 0, 3
    input_error = None

    def checkpoint(elapsed):
        return {'elapsedSeconds': round(elapsed, 2), 'source': fixture.sample(),
                'system': fixture.geometry(), 'viewer': dev.js("window.arpHpSnapshot?.() ?? null")}

    while (elapsed := time.monotonic() - started) < seconds + 12:
        if elapsed >= next_snapshot:
            checkpoints.append(checkpoint(elapsed))
            next_snapshot += 30
        if active_office and input_error is None and next_input <= elapsed < seconds:
            try:
                interactions.append({'elapsedSeconds': round(elapsed, 2), **office_action(dev, fixture)})
            except (RuntimeError, TimeoutError) as error:
                input_error = str(error)
            next_input += 30
        if dev.js("window.arpHpRun !== null"):
            break
        time.sleep(.25)
    checkpoints.append(checkpoint(time.monotonic() - started))
    run = dev.js("window.arpHpRun")
    if run is None or run.get('failed'):
        result = {'state': 'visual-measurement-failed'}
    else:
        result = run['result']
    result['checkpoints'] = checkpoints
    if active_office:
        result['activeOffice'] = {'plannedActions': len(range(3, seconds, 30)), 'confirmed': interactions,
                                  'error': input_error}
    return result


def workload_failures(result, session, seconds):
    failures = []
    summary = result.get('wholeFrameSummary', {})
    if result.get('state') != 'measured' or not summary.get('observedViewerFrames'):
        failures.append('No confirmed full-width frames were measured.')
    if result.get('horizonMs', 0) < (seconds + 1) * 1000 - 150:
        failures.append('The timed visual sample ended early.')
    if summary.get('tailWithoutVisibleChangeMs', 0) > 1000 or summary.get('frameGapMaxMs', 0) > 1000:
        failures.append('Full-frame visual updates paused for more than one second.')
    if not session['hpActive'] or not session['encrypted']:
        failures.append('The final session was not running encrypted High Performance.')
    if office := result.get('activeOffice'):
        if office['error'] or len(office['confirmed']) != office['plannedActions']:
            failures.append('Some test-window editor inputs or video echoes were not confirmed.')
    return failures


def run_hp_workload(dev, pid=None, seconds=15, remote_safari=True, fullscreen=True, appkit=False,
                    appkit_workload='pattern', active_office=False):
    source = Path(__file__).with_name('hp_workload.js').read_text(encoding='utf-8')
    fixture_mode = 'active-office' if active_office else appkit_workload
    fixture = (mac_native_fixture(lifetime=seconds + 32, workload=fixture_mode, dev=dev) if appkit else
               mac_fixture(hz=60, launch=not remote_safari, lifetime=seconds + 32))
    descriptor = {'appKitWorkload': appkit_workload} if appkit and appkit_workload != 'pattern' else {}
    with fixture as selected:
        if not appkit:
            if remote_safari:
                open_in_remote_safari(dev, selected)
            else:
                dev.js("import('./noVNC/app/ui.js').then(({default:UI}) => { window.ardBenchUi = UI; })")
                time.sleep(2)
        dev.js(f'window.arpHpOnlyLocate = true; window.arpHpAppKit = {json.dumps(appkit)}')
        initial_source = selected.sample() if appkit else None
        latest = None

        def locate():
            nonlocal latest
            latest = dev.js(source)
            return latest if latest['state'] == 'fixture-located' else None

        try:
            located = wait_for(locate, 12, 'The 60 Hz fixture did not appear in the High Performance overlay')
        except RuntimeError:
            if appkit and latest:
                return {**latest, **source_measurement(selected, initial_source), **descriptor}
            raise
        try:
            if not appkit and fullscreen and located['stimulus']['width'] < located['resolution'][0] * .9:
                key(dev, 0xffe3, 0xffeb, ord('f'))
                time.sleep(2)
                wait_for(locate, 6, 'The 60 Hz fixture did not return after entering full screen')
            dev.js(f'window.arpHpOnlyLocate = false; window.arpHpBenchMs = {seconds * 1000};')
            before = snapshot(pid) if pid is not None else None
            initial_source = selected.sample() if appkit else None
            if initial_source:
                dev.js(f"window.arpHpInitialTick = {initial_source['nominalTicks']}")
            result = (run_traced_workload(dev, source, selected, seconds, active_office) if appkit else
                      dev.js(source, timeout=seconds + 12))
            if result['state'] in ('measured', 'visual-counter-stalled'):
                result['stripeSummaries'] = [summarize(result, samples) for samples in result['samples']]
                result['wholeFrameSummary'] = summarize(result, result['fullMatches'])
            if before:
                result['resources'] = difference(before, snapshot(pid))
            if appkit:
                result.update(source_measurement(selected, initial_source))
                result.update(descriptor)
            return result
        finally:
            if not appkit:
                key(dev, 0xffeb, ord('w'))
