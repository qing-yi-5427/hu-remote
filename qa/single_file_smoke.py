"""Check the distributable as the only file in a clean Windows directory."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import tempfile
from threading import Event
import time
import uuid

import win32cred
import win32gui
import win32process
from app_executable import app_executable
from launcher_live import run as live_launcher, session_credential
from legacy_session import wait_for
from studio_display import window_handle
from studio_smoke import run as studio_smoke


DEFAULT_WINDOW_PROBE = (Path(__file__).resolve().parent.parent / 'target/window-clarity-probe'
                        / 'release/hu-dcomp-placement.exe')


@contextmanager
def native_window(executable, profile=None, password='fixture'):
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as appdata:
        arguments = [str(executable)]
        target = None
        if profile:
            profile_id = 'qa-' + uuid.uuid4().hex
            target = 'PerchDesk/Profile/' + profile_id
            folder = Path(appdata) / 'PerchDesk'
            folder.mkdir()
            (folder / 'profiles.json').write_text(json.dumps([{**profile, 'id': profile_id}]), encoding='utf-8')
            session_credential(target, password)
            arguments += ['--profile', profile_id]
        try:
            process = subprocess.Popen(arguments, env={**os.environ, 'LOCALAPPDATA': appdata})
            try:
                def visible():
                    if process.poll() is not None:
                        raise RuntimeError('The standalone application exited early')
                    try:
                        return window_handle(process.pid).value
                    except RuntimeError:
                        return None

                hwnd = wait_for(visible, 8, 'The standalone application did not open a visible window')
                yield hwnd
            finally:
                if process.poll() is None:
                    try:
                        win32gui.PostMessage(window_handle(process.pid).value, 0x0010, 0, 0)
                        process.wait(timeout=4)
                    except (RuntimeError, subprocess.TimeoutExpired, win32gui.error):
                        process.terminate()
                        process.wait(timeout=5)
        finally:
            if target:
                win32cred.CredDelete(target, win32cred.CRED_TYPE_GENERIC)


def check_home(executable):
    with native_window(executable) as hwnd:
        assert win32gui.GetWindowText(hwnd) == '互'
        left, top, right, bottom = win32gui.GetClientRect(hwnd)
        assert right > left and bottom > top
        return {'visible': True, 'windowTitle': '互'}


def serve_native_frame(server, width, height, rgb, acknowledged):
    with server.accept()[0] as session, session.makefile('rb') as source:
        session.settimeout(8)
        session.sendall(b'RFB 003.003\n')
        assert source.read(12) == b'RFB 003.003\n'
        session.sendall(struct.pack('>I', 2) + b'\x03' * 16)
        assert len(source.read(16)) == 16
        session.sendall(bytes(4))
        assert source.read(1) == b'\x01'
        # The test client requests its own pixel format before any updates.
        session.sendall(struct.pack('>HH', width, height) + bytes(20))
        assert source.read(1) == b'\x00'
        assert len(source.read(19)) == 19
        assert source.read(2) == b'\x02\x00'
        count = int.from_bytes(source.read(2), 'big')
        assert len(source.read(count * 4)) == count * 4
        request = struct.pack('>HHHH', 0, 0, width, height)
        assert source.read(10) == b'\x03\x00' + request
        pixel = bytes([rgb[2], rgb[1], rgb[0], 0])
        session.sendall(b'\x00\x00\x00\x01' + request + bytes(4) + pixel * (width * height))
        assert source.read(10) == b'\x03\x01' + request
        acknowledged.set()
        # Hold the connection until WM_CLOSE, so the frame stays in the viewer.
        source.read(1)


def verify_window_center(hwnd, probe):
    if not probe.is_file():
        raise RuntimeError('Build the hu-dcomp-placement QA probe for occluded-window pixel verification')
    _, pid = win32process.GetWindowThreadProcessId(hwnd)
    result = subprocess.run([str(probe), str(hwnd), str(pid), 'original-center'], capture_output=True,
                            timeout=6, creationflags=subprocess.CREATE_NO_WINDOW)
    if result.returncode:
        raise RuntimeError(result.stderr.decode('utf-8', 'replace').strip() or 'WGC pixel verification failed')
    if json.loads(result.stdout).get('centerMatches') is not True:
        raise RuntimeError('WGC did not verify the synthetic center pixel')


def check_original(executable, window_probe=None):
    with socket.socket() as fixture, ThreadPoolExecutor(1) as threads:
        fixture.bind(('127.0.0.1', 0))
        fixture.listen()
        fixture.settimeout(8)
        width, height = 640, 400
        rgb = (240, 40, 180)
        acknowledged = Event()
        response = threads.submit(serve_native_frame, fixture, width, height, rgb, acknowledged)
        settings = {'host': '127.0.0.1', 'port': str(fixture.getsockname()[1]), 'screen': 'Original',
                    'auth': 'Vnc', 'remember': True, 'clipboard': False, 'reconnect': False, 'read_only': True}
        with native_window(executable, settings) as hwnd:
            def rendered():
                if response.done():
                    response.result()
                if not acknowledged.is_set():
                    return None
                left, top, right, bottom = win32gui.GetClientRect(hwnd)
                point = (left + right) // 2, (top + bottom) // 2
                hit = win32gui.WindowFromPoint(win32gui.ClientToScreen(hwnd, point))
                if hit != hwnd:
                    return 'WGC'
                dc = win32gui.GetDC(hwnd)
                try:
                    pixel = win32gui.GetPixel(dc, *point)
                    if win32gui.WindowFromPoint(win32gui.ClientToScreen(hwnd, point)) != hwnd:
                        return 'WGC'
                    return 'GDI' if tuple((pixel >> shift) & 255 for shift in (0, 8, 16)) == rgb else None
                finally:
                    win32gui.ReleaseDC(hwnd, dc)

            pixel_source = wait_for(rendered, 6, 'The native viewer did not paint the synthetic framebuffer')
            if pixel_source == 'WGC':
                verify_window_center(hwnd, window_probe or DEFAULT_WINDOW_PROBE)
        response.result(timeout=3)
        return {'transport': 'loopback VNC framebuffer fixture', 'framebuffer': [width, height],
                'paintedSyntheticPixel': True, 'pixelSource': pixel_source, 'receivedIncrementalRequest': True}


def run(executable, live_mac, window_probe=None):
    with tempfile.TemporaryDirectory(prefix='perchdesk-single-file-', ignore_cleanup_errors=True) as scratch:
        binary = Path(scratch) / 'hu-remote.exe'
        shutil.copyfile(executable, binary)
        assert list(binary.parent.iterdir()) == [binary]
        with binary.open('rb') as stream:
            digest = hashlib.file_digest(stream, 'sha256').hexdigest()
        result = {'releaseSha256': digest, 'isolatedFiles': [binary.name], 'systemClipboardsUsed': False,
                  'home': check_home(binary), 'original': check_original(binary, window_probe),
                  'studio': studio_smoke(binary, check_licenses=True)}
        if live_mac:
            result['highPerformance'] = live_launcher(binary, require_single=True)
            assert result['highPerformance']['releaseSha256'] == digest
        time.sleep(.5)
        assert list(binary.parent.iterdir()) == [binary]
        return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path)
    parser.add_argument('--live-mac', action='store_true')
    parser.add_argument('--window-probe', type=Path)
    parser.add_argument('--report', type=Path)
    opts = parser.parse_args()
    output = json.dumps(run(app_executable(opts.exe), opts.live_mac, opts.window_probe), ensure_ascii=False, indent=2)
    if opts.report:
        opts.report.write_text(output + '\n', encoding='utf-8')
    print(output)
