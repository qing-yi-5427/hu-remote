"""Verify native Windows rendering against a loopback-only 4K RFB fixture."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import tempfile
import time
import uuid

from PIL import Image


QA = Path(__file__).resolve().parent
SOURCE = (3840, 2160)
RESIZED = (1280, 900)
RED = (255, 0, 0)
CYAN = (0, 255, 255)
GREEN = (20, 231, 46)
BLUE = (20, 80, 230)
CASES = (
    ('fit-dpi125', '1.25', '740x530', 'fit'),
    ('fit-small-dpi150', '1.5', '560x375', 'fit'),
    ('actual-dpi125', '1.25', '740x530', 'actual'),
    ('actual-dpi175', '1.75', '740x530', 'actual'),
    ('fit-latest-damage', '1.5', '740x530', 'damage'),
    ('fit-source-resized', '1.5', '740x530', 'resize'),
)
ARD_OLD = (640, 400)
ARD_NEW = (896, 512)
OLD_QUADRANTS = ((227, 36, 151), (231, 201, 29), (35, 146, 229), (225, 48, 62))
NEW_QUADRANTS = ((36, 211, 193), (151, 72, 216), (66, 218, 45), (244, 127, 39))
ARD_CAPTURE_MS = 3100


def synthetic_ard_session(client, source):
    from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

    # Use a known Mersenne prime and fixed peer data only for this loopback fixture.
    prime, count, secret = (1 << 521)-1, 66, 0x72bb9afeba71d
    banner = b'RFB 003.889\n'
    client.sendall(banner)
    assert source.read(12) == banner
    client.sendall(b'\x01\x1e')
    assert source.read(1) == b'\x1e'
    client.sendall(struct.pack('>HH', 2, count) + prime.to_bytes(count, 'big') +
                   pow(2, secret, prime).to_bytes(count, 'big'))
    ciphertext = source.read(128)
    public = int.from_bytes(source.read(count), 'big')
    key = hashlib.md5(pow(public, secret, prime).to_bytes(count, 'big'), usedforsecurity=False).digest()
    clear = Cipher(algorithms.AES(key), modes.ECB()).decryptor().update(ciphertext)
    assert clear.startswith(b'fixture\x00') and clear[64:].startswith(b'fixture\x00')
    client.sendall(bytes(4))
    assert source.read(1) == b'\xc1'
    client.sendall(struct.pack('>HH', *ARD_OLD) + bytes(16) + b'\x00\x00\x00\x07Fixture')
    # Client's normal Apple setup. Fixed-size messages or SetEncodings.
    for kind, length in ((0x21,65), (10,3), (13,7), (21,7), (2,None), (0,19),
                         (2,None), (18,11), (3,9), (9,15)):
        assert source.read(1) == bytes([kind]), kind
        if length is None:
            length = int.from_bytes(source.read(3)[1:], 'big') * 4
        assert len(source.read(length)) == length, kind
    session_key, iv = bytes(range(16)), bytes(range(16, 32))
    rekey = Cipher(algorithms.AES(key), modes.ECB()).encryptor().update(session_key + iv)
    client.sendall(ard_update(struct.pack('>HHHHiI', 0, 0, 0, 0, 1103, 1) + rekey))
    assert source.read(8) == b'\x12\x00\x00\x02\x00\x01\x00\x00'
    return (Cipher(algorithms.AES(session_key), modes.CBC(iv)).encryptor(),
            Cipher(algorithms.AES(session_key), modes.CBC(iv)).decryptor())


def ard_update(*rectangles):
    return struct.pack('>BBH', 0, 0, len(rectangles)) + b''.join(rectangles)


def ard_tunnel_send(client, encryptor, sequence, message):
    for start in range(0, len(message), 16384):
        part = message[start:start+16384]
        body = struct.pack('>H', len(part)) + part + bytes(-(len(part)+22) % 16)
        tag = hashlib.sha1(struct.pack('>I', sequence) + body).digest()
        record = encryptor.update(body + tag)
        client.sendall(struct.pack('>H', len(record)) + record)
        sequence += 1
    return sequence


def ard_tunnel_receive(source, decryptor, sequence):
    size = source.read(2)
    assert len(size) == 2, 'Client closed before the phase acknowledgement'
    payload = decryptor.update(source.read(int.from_bytes(size, 'big')))
    assert hashlib.sha1(struct.pack('>I', sequence)+payload[:-20]).digest() == payload[-20:]
    return payload[2:2+int.from_bytes(payload[:2], 'big')]


def quadrants(extent, colors):
    half_width, half_height = (number//2 for number in extent)
    return [patch((n%2)*half_width, (n//2)*half_height, half_width, half_height, color)
            for n,color in enumerate(colors)]


def serve_transient_ard(listener, phase, events):
    with listener.accept()[0] as client, client.makefile('rb') as source:
        client.settimeout(10)
        encryptor, decryptor = synthetic_ard_session(client, source)
        outgoing = incoming = 0

        def send(message):
            nonlocal outgoing
            outgoing = ard_tunnel_send(client, encryptor, outgoing, message)

        def wait_for_auto_update():
            nonlocal incoming
            while True:
                message = ard_tunnel_receive(source, decryptor, incoming)
                incoming += 1
                if message[:1] == b'\x09':
                    return

        send(ard_update(*quadrants(ARD_OLD, OLD_QUADRANTS)))
        if phase != 'initial':
            # Keep the established old raster on screen before reconfiguration.
            time.sleep(.65)
            width, height = ARD_NEW
            payload = struct.pack('>5H2IH', 2, width//2, height//2, width, height, 0xffffffff, 0, 0)
            if phase == 'partial':
                send(b'\x51' + struct.pack('>H', len(payload)) + payload)
            else:
                send(ard_update(struct.pack('>HHHHiH', 0, 0, 0, 0, 1105, len(payload)) + payload))
            wait_for_auto_update()
            events['metadataAcknowledgedAt'] = time.monotonic()
            if phase in ('partial', 'complete'):
                top_left, top_right, bottom_left, bottom_right = quadrants(ARD_NEW, NEW_QUADRANTS)
                send(ard_update(top_left, bottom_right))
                if phase == 'complete':
                    # Fill the two disjoint holes in a different update.
                    send(ard_update(top_right, bottom_left))
        # Apple MiscStatus 4 asks the client for an auto-update request. This
        # confirms all preceding rectangles were consumed before our readback.
        send(b'\x14\x00\x00\x04\x00\x01\x00\x04')
        wait_for_auto_update()
        events['phaseAcknowledgedAt'] = time.monotonic()
        # Leave this precise phase displayed until the QA window exits.
        try:
            while source.read(1):
                pass
        except ConnectionResetError:
            pass


def run_transient_ard_case(executable, phase):
    import win32cred
    from launcher_live import session_credential

    with (tempfile.TemporaryDirectory(prefix='hu-ard-resize-') as directory,
          socket.socket() as listener, ThreadPoolExecutor(1) as threads):
        folder = Path(directory)
        profiles = folder / 'PerchDesk'
        profiles.mkdir()
        capture = folder / 'capture'
        capture.mkdir()
        listener.bind(('127.0.0.1', 0))
        listener.listen(1)
        listener.settimeout(7)
        identifier = 'qa-'+uuid.uuid4().hex
        env = {key: value for key,value in os.environ.items() if not key.upper().startswith('MACDESK_QA_')}
        env.update(LOCALAPPDATA=directory, MACDESK_QA_WINDOW='740x530', MACDESK_QA_EFFECTIVE_DPI='1.5',
                   MACDESK_QA_SCREENSHOT='1', MACDESK_QA_SECONDS='4.2',
                   MACDESK_QA_CAPTURE_AFTER_MS=str(ARD_CAPTURE_MS))
        (profiles / 'profiles.json').write_text(json.dumps([{
            'id':identifier, 'host':'127.0.0.1', 'port':str(listener.getsockname()[1]),
            'screen':'Original', 'auth':'Mac', 'username':'fixture', 'remember':True,
            'clipboard':False, 'read_only':True, 'reconnect':False,
        }]), encoding='utf-8')
        key = 'PerchDesk/Profile/'+identifier
        session_credential(key, 'fixture')
        events = {}
        try:
            server = threads.submit(serve_transient_ard, listener, phase, events)
            launched = time.monotonic()
            subprocess.run([str(executable), '--profile', identifier, '--qa-dir', str(capture)],
                           env=env, check=True, timeout=12)
            server.result(timeout=5)
        finally:
            win32cred.CredDelete(key, win32cred.CRED_TYPE_GENERIC)
        measurements = json.loads((capture / 'metrics.json').read_text(encoding='utf-8'))
        with Image.open(capture / 'capture.png') as png:
            image = png.convert('RGB')
        width, height = image.size
        colors = [image.getpixel((round(width*x), round(height*y))) for y in (.36,.74) for x in (.30,.70)]
        expected_colors = NEW_QUADRANTS if phase == 'complete' else OLD_QUADRANTS
        expected_extent = list(ARD_NEW if phase == 'complete' else ARD_OLD)
        confirmed_ms = round(1000*(events['phaseAcknowledgedAt']-launched))
        # The app's QA clock starts after the Popen clock. This guard proves
        # the target phase was acknowledged before the minimum readback time.
        readback_ms = measurements['first_paint_readback_ms']
        result = {'windowPixels':list(image.size), 'sourcePixels':measurements['framebuffer_pixels'],
                  'expectedSourcePixels':expected_extent, 'colors':colors, 'expectedColors':expected_colors,
                  'captureMsOnAppClock':readback_ms, 'frameBatchesApplied':measurements['frame_batches_applied'],
                  'phaseAcknowledgedMsAfterLaunch':confirmed_ms}
        result['pass'] = (0 <= confirmed_ms < ARD_CAPTURE_MS-250 and readback_ms >= ARD_CAPTURE_MS and
                          measurements['frame_batches_applied'] > 0 and result['sourcePixels'] == expected_extent and
                          colors == list(expected_colors))
        return result


def pixel(rgb):
    red, green, blue = rgb
    return bytes((blue, green, red, 0))


def fixture_pixels():
    """One-pixel stripes exercise exact 1:1 and averaging at reduced scale."""
    width, height = SOURCE
    markers = 128
    stripes = (pixel((0, 0, 0)) + pixel((255, 255, 255))) * (width // 2 - markers)
    return (pixel(RED) * markers + stripes + pixel(CYAN) * markers) * height


def expect_request(source, size, incremental):
    expected = struct.pack('>BHHHH', incremental, 0, 0, *size)
    while message := source.read(1):
        match message[0]:
            case 3:
                if source.read(9) == expected:
                    return
            case 4:
                source.read(7)
            case 5:
                source.read(5)
            case kind:
                raise AssertionError(f'Unexpected RFB client message {kind}')
    raise EOFError('Client closed before requesting a framebuffer update')


def patch(x, y, width, height, rgb):
    return struct.pack('>HHHHi', x, y, width, height, 0) + pixel(rgb) * (width * height)


def serve(listener, initial_pixels, resize):
    with listener.accept()[0] as client, client.makefile('rb') as source:
        client.settimeout(8)
        client.sendall(b'RFB 003.003\n')
        assert source.read(12) == b'RFB 003.003\n'
        client.sendall(struct.pack('>I', 2) + b'\x03' * 16)
        assert len(source.read(16)) == 16
        client.sendall(bytes(4))
        assert source.read(1) == b'\x01'
        client.sendall(struct.pack('>HH', *SOURCE) + bytes(20))
        assert source.read(1) == b'\x00'
        assert len(source.read(19)) == 19
        assert source.read(2) == b'\x02\x00'
        encoding_bytes = int.from_bytes(source.read(2), 'big') * 4
        assert len(source.read(encoding_bytes)) == encoding_bytes
        expect_request(source, SOURCE, 0)
        client.sendall(b'\x00\x00\x00\x01' + struct.pack('>HHHHi', 0, 0, *SOURCE, 0))
        client.sendall(initial_pixels)
        expect_request(source, SOURCE, 1)

        time.sleep(.3)  # Let the first readback finish before changing the pixels.
        for index in range(10):
            time.sleep(.075)
            color = (10 + index, 213, 36)
            client.sendall(b'\x00\x00\x00\x02' + patch(440, 820, 48, 22, color)
                           + patch(3430, 1400, 48, 22, color))
            expect_request(source, SOURCE, 1)
        if resize:
            desktop_size = struct.pack('>HHHHi', 0, 0, *RESIZED, -223)
            client.sendall(b'\x00\x00\x00\x02' + desktop_size + patch(0, 0, *RESIZED, BLUE))
            expect_request(source, RESIZED, 0)
        else:
            client.sendall(b'\x00\x00\x00\x01' + patch(1770, 880, 300, 400, GREEN))
            expect_request(source, SOURCE, 1)

        try:
            while source.read(1):
                pass
        except ConnectionResetError:
            pass
        return 12


def run_case(executable, output, initial_pixels, dpi, window, mode):
    late = mode in ('damage', 'resize')
    with (tempfile.TemporaryDirectory(prefix='hu-native-render-') as data,
          socket.socket() as listener, ThreadPoolExecutor(1) as threads):
        listener.bind(('127.0.0.1', 0))
        listener.listen(1)
        listener.settimeout(7)
        exchange = threads.submit(serve, listener, initial_pixels, mode == 'resize')
        env = {key: value for key, value in os.environ.items()
               if not key.upper().startswith('MACDESK_QA_')}
        env.update(LOCALAPPDATA=data, MACDESK_QA_AUTH='vnc', MACDESK_QA_PASSWORD='fixture',
                   MACDESK_QA_WINDOW=window, MACDESK_QA_EFFECTIVE_DPI=dpi,
                   MACDESK_QA_SCREENSHOT='1', MACDESK_QA_SECONDS='3.5',
                   MACDESK_QA_CAPTURE_AFTER_MS='2600' if late else '0')
        if mode == 'actual':
            env['MACDESK_QA_NATIVE_ACTUAL'] = '1'
        subprocess.run([str(executable), '--host', '127.0.0.1',
                        '--port', str(listener.getsockname()[1]), '--qa-dir', str(output)],
                       env=env, check=True, timeout=15)
        acknowledged = exchange.result(timeout=8)

    metrics = json.loads((output / 'metrics.json').read_text(encoding='utf-8'))
    assert metrics['framebuffer_pixels'] == list(RESIZED if mode == 'resize' else SOURCE), metrics
    assert metrics['frame_batches_applied'] >= 3, metrics
    with Image.open(output / 'capture.png') as png:
        image = png.convert('RGB')
    width, height = image.size
    y = (height + 100) // 2  # Sample within the desktop, below its toolbar.
    samples = [image.getpixel((width // 2 + offset, y)) for offset in range(55)]
    if mode == 'actual':
        assert set(samples) == {(0, 0, 0), (255, 255, 255)}, samples
        assert all(before != after for before, after in zip(samples, samples[1:])), samples
    elif late:
        assert samples[0] == (BLUE if mode == 'resize' else GREEN), samples
    else:
        assert all(red == green == blue and 85 <= red <= 200 for red, green, blue in samples), samples
        left = [image.getpixel((x, y)) for x in range(width // 10)]
        right = [image.getpixel((x, y)) for x in range(width * 9 // 10, width)]
        assert RED in left and CYAN in right, image.size
    return {'effectiveDpi': float(dpi), 'updatesAcknowledged': acknowledged,
            'frameBatchesApplied': metrics['frame_batches_applied'],
            'windowPixels': list(image.size), 'sourcePixels': metrics['framebuffer_pixels'],
            'captureMs': metrics['first_paint_readback_ms'], 'sampleColors': sorted(set(samples))}


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     epilog='Build with cargo build --locked -p ard-desktop --features qa.')
    parser.add_argument('--exe', type=Path, default=QA.parent / 'target/debug/hu-remote.exe')
    parser.add_argument('--output', type=Path, default=QA / 'results/native-render')
    parser.add_argument('--transient-ard-resize', action='store_true',
                        help='Use a synthetic encrypted ARD peer to verify the native displayed frame across split resize')
    args = parser.parse_args()
    executable = args.exe.resolve(strict=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    if args.transient_ard_resize:
        with executable.open('rb') as binary:
            checksum = hashlib.file_digest(binary, 'sha256').hexdigest()
        result = {'buildSha256':checksum, 'entry':'--profile (Mac account, Original, view only)',
                  'capture':'qa-enabled native render readback of loopback synthetic pixels', 'cases':{}}
        for phase in ('initial','metadata','partial','complete'):
            try:
                result['cases'][phase] = run_transient_ard_case(executable, phase)
            except (AssertionError, OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
                result['cases'][phase] = {'pass':False, 'failure':str(error) or type(error).__name__}
            print(f"{phase}: {result['cases'][phase]}", flush=True)
        result['pass'] = all(case['pass'] for case in result['cases'].values())
        (output / 'transient-ard-resize.json').write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
        return 0 if result['pass'] else 1
    initial_pixels = fixture_pixels()
    report = {}
    for tag, dpi, window, mode in CASES:
        report[tag] = run_case(executable, output / tag, initial_pixels, dpi, window, mode)
        print(f'{tag}: {report[tag]}', flush=True)
    (output / 'report.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
