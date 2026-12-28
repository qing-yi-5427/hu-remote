"""Verify native Windows rendering against a loopback-only 4K RFB fixture."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import tempfile
import time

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


def run_case(executable, output, initial_pixels, dpi, window, mode, *, launch=None):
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
        command = [str(executable), '--host', '127.0.0.1',
                   '--port', str(listener.getsockname()[1]), '--qa-dir', str(output)]
        if launch is None:
            subprocess.run(command, env=env, check=True, timeout=15)
        else:
            launch(command, env)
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
    args = parser.parse_args()
    executable = args.exe.resolve(strict=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    initial_pixels = fixture_pixels()
    report = {}
    for tag, dpi, window, mode in CASES:
        report[tag] = run_case(executable, output / tag, initial_pixels, dpi, window, mode)
        print(f'{tag}: {report[tag]}', flush=True)
    (output / 'report.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
