"""Temporarily open the locally generated visual fixture in the test Mac's Safari."""

from base64 import b64encode
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from urllib.parse import quote

from legacy_session import wait_for


ACTIVE_FIXTURE_WORKLOADS = frozenset(('active-office', 'input', 'scale-probe', 'scale-probe-logical'))
FIXTURE_DISPLAY = """(async () => {
    const {default:ui}=await import('./noVNC/app/ui.js');
    const r=ui.rfb;
    if (!ui.connected || !r?._ardEncryptionEnabled || !r.ardOnVirtualDisplay?.()) return null;
    return {selected:r._ardSelectedDisplay ?? null, displays:r._ardDisplays?.map(display=>display.id) ?? []};
})()"""


def saved_mac():
    if host := os.environ.get('PERCHDESK_QA_HOST'):
        port = int(os.environ.get('PERCHDESK_QA_PORT', '5900'))
        if not 1 <= port <= 65535:
            raise ValueError('Invalid ARD port')
        return {'Host': host, 'Port': port}
    profile = Path(os.environ['LOCALAPPDATA']) / 'MirraWin' / 'last-mac.json'
    return json.loads(profile.read_text(encoding='utf-8-sig'))


def credential_file():
    if path := os.environ.get('PERCHDESK_QA_CREDENTIAL_FILE'):
        return Path(path).resolve(strict=True)
    return Path(__file__).resolve().parent.parent / '测试用mac账户.txt'


@contextmanager
def remote_fixture_process(command, capture_errors=False):
    username, _ = credential_file().read_text(encoding='utf-8-sig').splitlines()
    target = saved_mac()
    with tempfile.TemporaryDirectory(prefix='arp-qa-ssh-') as folder:
        folder = Path(folder)
        helper = folder / 'askpass.cmd'
        helper.write_text('@echo off\npowershell.exe -NoProfile -NonInteractive -Command '
                          '"(Get-Content -LiteralPath $env:ARP_QA_CREDENTIAL_FILE)[1]"\n', encoding='ascii')
        env = dict(os.environ, SSH_ASKPASS_REQUIRE='force', SSH_ASKPASS=str(helper),
                   ARP_QA_CREDENTIAL_FILE=str(credential_file()))
        args = ['ssh.exe', '-o', 'ConnectTimeout=4', '-o', 'StrictHostKeyChecking=accept-new',
                '-o', f'UserKnownHostsFile={folder / "known_hosts"}', '-o', 'PreferredAuthentications=password',
                '-o', 'NumberOfPasswordPrompts=1', '-l', username, target['Host'], command]
        with subprocess.Popen(args, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE if capture_errors else subprocess.DEVNULL,
                              creationflags=subprocess.CREATE_NO_WINDOW) as process:
            yield process


@contextmanager
def mac_fixture(hz=30, launch=True, lifetime=120):
    if hz not in (30, 60):
        raise ValueError('The visual fixture supports either 30 or 60 Hz')
    fixture = Path(__file__).with_name('display-fixture.html').read_bytes().replace(b'/*ARP_HZ*/30', str(hz).encode())
    fixture = fixture.replace(b'/*ARP_LIFETIME*/120000', str(int(lifetime * 1000)).encode())
    source = b64encode(fixture).decode('ascii')
    open_fixture = '/usr/bin/open -a Safari "$fixture" || exit 1' if launch else ''
    command = f'''folder=$(mktemp -d "${{TMPDIR:-/tmp}}/arp-visual.XXXXXX") || exit 1
fixture="$folder/fixture.html"
cleanup() {{ rm -f "$fixture" && rmdir "$folder" && printf 'ARP_FIXTURE_CLEANED\n'; }}
trap cleanup EXIT
printf '%s' '{source}' | /usr/bin/base64 -D > "$fixture" || exit 1
{open_fixture}
printf 'ARP_FIXTURE_READY\n%s\n' "$fixture"
read -r ignored
'''

    with remote_fixture_process(command) as process:
        ready = process.stdout.readline().strip()
        if ready != b'ARP_FIXTURE_READY':
            raise RuntimeError('Safari could not open the disposable test page')
        try:
            remote_file = process.stdout.readline().decode('utf-8').strip()
            if not remote_file.startswith('/') or '/arp-visual.' not in remote_file:
                raise RuntimeError('The temporary fixture path was not returned')
            yield 'file://' + quote(remote_file)
        finally:
            output, _ = process.communicate(b'done\n', timeout=10)
            if b'ARP_FIXTURE_CLEANED' not in output:
                raise RuntimeError('The Mac did not confirm cleanup of its disposable test page')


def fixture_display_id(dev):
    def current():
        state = dev.js(FIXTURE_DISPLAY)
        if not state:
            return None
        displays, selected = state['displays'], state['selected']
        if selected is None:
            if len(displays) != 1:
                return None
            selected = displays[0]
        if type(selected) is int and 0 < selected < 0xffffffff and displays.count(selected) == 1:
            return selected
        return None

    return wait_for(current, 3, 'Encrypted virtual session did not identify a unique target display')


def parse_fixture_audit(line, target, workload):
    expected_mode = b'input' if workload in ACTIVE_FIXTURE_WORKLOADS else b'passive'
    match = re.fullmatch(rb'ARP_NATIVE_AUDIT (input|passive) ([0-9]+) ([0-9]+) ([01]) ([01]) ([01])', line)
    if match is None:
        raise RuntimeError('The fixture did not attest to its display and window activation')
    mode, expected, actual, active, key, main = match.groups()
    if (mode != expected_mode or int(expected) != target or int(actual) != target or
            (mode == b'passive' and (active, key, main) != (b'0', b'0', b'0'))):
        raise RuntimeError('The fixture audit did not confirm the intended display and activation mode')
    return {'mode':mode.decode('ascii'), 'targetDisplay':target, 'windowDisplay':int(actual),
            'appActive':active == b'1', 'windowKey':key == b'1', 'windowMain':main == b'1'}


@contextmanager
def mac_native_fixture(lifetime=90, workload='pattern', *, dev, passive_front=False, display_link=False, seam_wide=False,
                       office_guard=False, no_office_animation=False, frame_timing=False, sparse_tail=False):
    if workload not in ('pattern', 'office', 'active-office', 'input', 'small-text', 'scale-probe', 'scale-probe-logical',
                        'seam-probe'):
        raise ValueError('Unknown AppKit fixture workload')
    if display_link and (workload != 'office' or not passive_front):
        raise ValueError('Display Link requires the verified passive office panel')
    if seam_wide and (workload != 'seam-probe' or not passive_front):
        raise ValueError('The wide-gamut column requires the verified passive seam panel')
    if (office_guard or no_office_animation or frame_timing) and (workload != 'office' or not passive_front):
        raise ValueError('Presentation diagnostics require the verified passive office panel')
    if sparse_tail and (not office_guard or workload != 'office' or not passive_front):
        raise ValueError('Sparse tail requires the nonce-guarded passive office panel')
    expected_display = fixture_display_id(dev)
    script = Path(__file__).with_name('visual_fixture.swift').read_bytes()
    source = b64encode(script)
    arguments = f'{workload} {int(lifetime)} {expected_display}'
    if passive_front:
        if workload in ACTIVE_FIXTURE_WORKLOADS:
            raise ValueError('Unconditional ordering is restricted to the verified passive panel')
        arguments += ' verified-passive-front'
    if display_link:
        arguments += ' display-link'
    if seam_wide:
        arguments += ' seam-wide-patch'
    if office_guard:
        arguments += ' office-presentation-guard'
    if no_office_animation:
        arguments += ' office-no-animation'
    if frame_timing:
        arguments += ' office-frame-timing'
    if sparse_tail:
        arguments += ' office-sparse-tail'
    command = f'''/usr/bin/xcode-select -p >/dev/null 2>&1 || exit 2
folder=$(mktemp -d "${{TMPDIR:-/tmp}}/arp-visual.XXXXXX") || exit 1
cleanup() {{ rm -f "$folder/fixture.swift"; rm -rf "$folder/module-cache"; rmdir "$folder" && printf 'ARP_FIXTURE_CLEANED\n'; }}
trap cleanup EXIT
IFS= read -r source || exit 1
printf '%s' "$source" | /usr/bin/base64 -D > "$folder/fixture.swift" || exit 1
/usr/bin/swift -module-cache-path "$folder/module-cache" "$folder/fixture.swift" {arguments}
'''
    with remote_fixture_process(command, capture_errors=True) as process:
        process.stdin.write(source + b'\n')
        process.stdin.flush()
        ready = process.stdout.readline().strip()
        flex_size = (re.fullmatch(rb'ARP_NATIVE_READY [1-9][0-9]* [1-9][0-9]*', ready)
                     if workload.startswith('scale-probe') or workload == 'seam-probe' else None)
        if ready != b'ARP_NATIVE_READY 3840 2160' and not flex_size:
            _, errors = process.communicate(timeout=15)
            if ready.startswith((b'ARP_NATIVE_VIRTUAL_DISPLAY_', b'ARP_NATIVE_OFFICE_CACHE_', b'ARP_NATIVE_TEXT_CACHE_',
                                 b'ARP_NATIVE_DISPLAY_LINK_')):
                raise RuntimeError(ready.decode('ascii'))
            compiler = re.findall(r'fixture\.swift:\d+:\d+: error: ([^\r\n]+)', errors.decode('utf-8', errors='replace'))
            if compiler:
                raise RuntimeError('AppKit fixture compiler: ' + '; '.join(compiler[:3]))
            raise RuntimeError('The native AppKit test window did not start')
        try:
            audit = parse_fixture_audit(process.stdout.readline().strip(), expected_display, workload)
            nonce = None
            if office_guard:
                line = process.stdout.readline().strip()
                match = re.fullmatch(rb'ARP_OFFICE_PRESENTATION_GUARD ([0-9a-f]{8})', line)
                if not match:
                    raise RuntimeError('The AppKit fixture did not return its presentation guard')
                nonce = match[1].decode('ascii')
            fixture = AppKitFixture(process, audit, workload, nonce, frame_timing=frame_timing)
            fixture.read_geometry()
            yield fixture
        finally:
            output, _ = process.communicate(b'done\n', timeout=15)
            if b'ARP_FIXTURE_CLEANED' not in output:
                raise RuntimeError('The Mac did not confirm cleanup of its temporary AppKit window')


class AppKitFixture:
    def __init__(self, process, audit, workload, presentation_nonce=None, *, frame_timing=False):
        self.process = process
        self.audit = audit
        self.workload = workload
        self.presentation_nonce = presentation_nonce
        self.frame_timing = frame_timing

    def read_geometry(self):
        geometry = self.process.stdout.readline().decode('ascii').split()
        if geometry[:1] == ['ARP_NATIVE_VIRTUAL_DISPLAY_REJECTED']:
            raise RuntimeError('The Mac fixture closed after its display isolation changed')
        if len(geometry) != 10 or geometry[0] != 'ARP_NATIVE_GEOMETRY':
            raise RuntimeError('The AppKit fixture did not confirm its window placement')
        keys = ('screenNumber', 'windowNumber', 'x', 'y', 'width', 'height', 'onScreen', 'sessionLocked', 'activeSpace')
        readout = dict(zip(keys, map(int, geometry[1:])))
        if readout['screenNumber'] != self.audit['targetDisplay']:
            raise RuntimeError('The fixture geometry did not match its audited display')
        return readout

    def geometry(self):
        self.process.stdin.write(b'geometry\n')
        self.process.stdin.flush()
        return self.read_geometry()

    def office_tail(self, *, draw=False):
        command, pattern, keys = (
            (b'office-tail-draw\n', rb'ARP_OFFICE_TAIL_MARKER ([0-3]) ([0-9]+) ([0-9]+)', ('stripe', 'draw', 'tick')) if draw else
            (b'office-tail-stop\n', rb'ARP_OFFICE_TAIL_BASE ([0-9]+) ([0-9]+)', ('draw', 'tick'))
        )
        if self.workload != 'office' or self.presentation_nonce is None:
            raise ValueError('Sparse tail requires the nonce-guarded passive office panel')
        self.process.stdin.write(command)
        self.process.stdin.flush()
        match = re.fullmatch(pattern, self.process.stdout.readline().strip())
        if not match:
            raise RuntimeError('The guarded office fixture did not confirm its sparse marker')
        return dict(zip(keys, map(int, match.groups())))

    def motion_state(self):
        self.process.stdin.write(b'motion\n')
        self.process.stdin.flush()
        fields = self.process.stdout.readline().decode('ascii').split()
        if len(fields) != 7 or fields[0] != 'ARP_SCALE_MOTION':
            raise RuntimeError('The AppKit fixture did not report drag and wheel coordinates')
        return dict(zip(('dragCount', 'dragX', 'dragY', 'wheelCount', 'wheelX', 'wheelY'), map(int, fields[1:])))

    def scale_screen(self):
        self.process.stdin.write(b'scale-screen\n')
        self.process.stdin.flush()
        fields = self.process.stdout.readline().decode('ascii').split()
        if len(fields) != 4 or fields[0] != 'ARP_SCALE_SCREEN':
            raise RuntimeError('The disposable fixture did not report its Mac display backing scale')
        return {'logicalPoints': [int(fields[1]), int(fields[2])], 'backingScale': float(fields[3])}

    def sample(self):
        self.process.stdin.write(b'sample\n')
        self.process.stdin.flush()
        sample = self.process.stdout.readline().decode('ascii').split()
        if len(sample) != 4 or sample[0] != 'ARP_NATIVE_SOURCE':
            raise RuntimeError('The AppKit fixture did not return source animation counts')
        return dict(zip(('elapsedMs', 'nominalTicks', 'drawCalls'), map(int, sample[1:])))

    def sample_timing(self, *, include_frames=False):
        """Read the source clock and, if requested, its stamped draw IDs and times."""
        if self.workload != 'office':
            raise ValueError('Source timing is available for the passive office fixture')
        if include_frames and not self.frame_timing:
            raise ValueError('Enable frame_timing before starting the office fixture')
        self.process.stdin.write(b'sample-timing-frames\n' if include_frames else b'sample-timing\n')
        self.process.stdin.flush()
        marker, _, payload = self.process.stdout.readline().partition(b' ')
        if marker == b'ARP_NATIVE_SOURCE_TIMING':
            try:
                return json.loads(payload)
            except ValueError:
                pass
        raise RuntimeError('The AppKit fixture did not return source timing')

    def seam_motion(self, moving):
        self.process.stdin.write(b'seam-move\n' if moving else b'seam-static\n')
        self.process.stdin.flush()
        if self.process.stdout.readline().strip() != b'ARP_SEAM_MOTION ' + (b'1' if moving else b'0'):
            raise RuntimeError('The AppKit seam fixture did not confirm its motion state')

    def input_state(self):
        self.process.stdin.write(b'input\n')
        self.process.stdin.flush()
        fields = self.process.stdout.readline().decode('ascii').split()
        if len(fields) != 6 or fields[0] != 'ARP_INPUT':
            raise RuntimeError('The Mac fixture did not report controlled input')
        return dict(zip(('focused', 'clicks', 'keys', 'x', 'y'), map(int, fields[1:])))

    def shortcut_state(self, *, arm=False):
        self.process.stdin.write(b'shortcut-arm\n' if arm else b'shortcut\n')
        self.process.stdin.flush()
        fields = self.process.stdout.readline().decode('ascii').split()
        if len(fields) != 10 or fields[0] != 'ARP_SHORTCUT':
            raise RuntimeError('The Mac fixture did not report its shortcut guard')
        _, owner, armed, flags, changes, count, character, received_flags, frame, route = fields
        return {'ownsKeyboard': owner == '1', 'armed': armed == '1', 'modifiersHeld': int(flags),
                'modifierChanges': int(changes), 'observed': int(count), 'character': character,
                'modifiers': int(received_flags), 'frame': int(frame), 'interceptedBy': route}

    def text_focus(self):
        self.process.stdin.write(b'text-focus\n')
        self.process.stdin.flush()
        response = self.process.stdout.readline().strip()
        if response not in (b'ARP_TEXT_FOCUS 0', b'ARP_TEXT_FOCUS 1'):
            raise RuntimeError('The AppKit fixture did not confirm small-text focus')
        return response.endswith(b'1')

    def office_state(self, *, arm=False):
        self.process.stdin.write(b'office-arm\n' if arm else b'office\n')
        self.process.stdin.flush()
        fields = self.process.stdout.readline().decode('ascii').split()
        if len(fields) != 6 or fields[0] != 'ARP_OFFICE_ACTION':
            raise RuntimeError('The office fixture did not confirm its input guard')
        names = ('ownsKeyboard', 'armed', 'nonce', 'actions', 'draw')
        return dict(zip(names, map(int, fields[1:])))

    def text_reference(self):
        self.process.stdin.write(b'text-reference\n')
        self.process.stdin.flush()
        fields = self.process.stdout.readline().decode('ascii').split()
        if len(fields) != 7 or fields[0] != 'ARP_TEXT_REFERENCE':
            raise RuntimeError('The focused AppKit fixture did not export its synthetic text')
        _, nonce, x, y, width, height, pixels = fields
        return (nonce, [int(x), int(y), int(width), int(height)], pixels)
