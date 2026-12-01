"""Decode a bounded, guarded office HEVC sample in memory and return marker IDs."""

from base64 import b64decode
from collections import Counter
import json
import os
from pathlib import Path
import re
from secrets import token_hex
import subprocess
from threading import Thread
import time
from uuid import UUID


LIMIT_BYTES = 24 * 1024 * 1024
LIMIT_AUS = 3072
MAX_SECONDS = 64
# A full encoded page stays below the DevTools WebSocket's 1 MiB message cap.
CHUNK_BYTES = 384 * 1024
ROW_PAGE = 1024
TRANSFER_CALL_TIMEOUT = 5
WIDTH = 368
STRIDE = 544
RAIL_ROWS = (173, 801, 1269, 1853)
TICK_ROWS = tuple(246 + s*(540-STRIDE) for s in range(4))
DRAW_ROWS = tuple(284 + s*(540-STRIDE) for s in range(4))
GUARD_TOPS = tuple(y - 128 - s*STRIDE for s,y in enumerate(RAIL_ROWS))
GUARD_Y = min(GUARD_TOPS)
GUARD_H = max(GUARD_TOPS) + 256 - GUARD_Y
ROI_BYTES = WIDTH * 9
FIRST_SLICE = re.compile(rb'\x00\x00\x00?\x01[\x00-\x3f]')
FRAME_LINE = re.compile(rb'\bn:\s*(\d+)\s+pts:')
SEI_DATA = re.compile(rb'User Data=([0-9a-f]{16})$')


def sample_limits(seconds):
    if type(seconds) is not int or not 1 <= seconds <= MAX_SECONDS:
        raise ValueError(f'Office HEVC samples require 1–{MAX_SECONDS} seconds')
    span = max(seconds, 10)
    return LIMIT_BYTES * span // 10, (LIMIT_AUS * span + 9) // 10


def _arm(dev, nonce, display_id, seconds, *, wait_for_automatic=False):
    if not isinstance(nonce, str) or not re.fullmatch(r'[0-9a-f]{8}', nonce):
        raise ValueError('A verified office fixture nonce is required')
    sample_limits(seconds)
    options = json.dumps(dict(nonce=nonce, display=display_id, seconds=seconds,
                              waitForAutomatic=wait_for_automatic))
    source = Path(__file__).with_suffix('.js').read_text(encoding='utf-8').replace('export ', '')
    dev.js(f'(async()=>{{{source}\nawait installOfficeAuProbe({options}); return true;}})()')


def arm_next_stream(dev, nonce, display_id, *, seconds=10):
    """Arm for the next automatic recovery after WGC verifies this display's fixture."""
    _arm(dev, nonce, display_id, seconds, wait_for_automatic=True)


def prepare(dev, nonce, display_id, *, seconds=5):
    """Arm after WGC has verified the live office nonce on this display."""
    _arm(dev, nonce, display_id, seconds)
    deadline = time.monotonic() + 13
    try:
        while time.monotonic() < deadline:
            state = dev.js('window.qaOfficeAuProbe.state()')
            if state['ready']:
                return state
            if state['stopReason']:
                raise RuntimeError(f"Office HEVC sample unavailable ({state['stopReason']})")
            time.sleep(.03)
        raise RuntimeError('The replacement HEVC reference chain did not present its first picture')
    except Exception:
        discard(dev)
        raise


def discard(dev):
    dev.js('window.qaOfficeAuProbe?.discard()')


def tagged_input(compressed, rows, token):
    """Attach a disposable prefix SEI label without changing any encoded slice."""
    return bytearray(b''.join(_tagged_chunks(compressed, rows, token)))


def _tagged_chunks(compressed, rows, token):
    for index, (_, _, _, offset, length) in enumerate(rows):
        unit = memoryview(compressed)[offset:offset+length]
        vcl = FIRST_SLICE.search(unit)
        if not vcl:
            raise RuntimeError('The captured HEVC access unit contained no slice')
        before = vcl.start()
        yield unit[:before]
        # 39 = prefix SEI, 5 = unregistered user data, 24 = UUID plus eight ASCII bytes.
        yield b'\x00\x00\x00\x01\x4e\x01\x05\x18' + token + f'{index:08x}'.encode('ascii') + b'\x80'
        yield unit[before:]


def _rois():
    labels = ''.join(f'[crop{i}]' for i in range(9))
    filters = [f'[0:v]showinfo=checksum=0,setpts=N/(60*TB),split=9{labels}']
    for index, y in enumerate((*TICK_ROWS, *DRAW_ROWS)):
        filters.append(f'[crop{index}]crop={WIDTH}:1:0:{y},extractplanes=y[roi{index}]')
    filters.append(f'[crop8]crop=1:{GUARD_H}:3614:{GUARD_Y},extractplanes=y,transpose=cclock,'
                   f'pad={WIDTH}:1:0:0[roi8]')
    stack = ''.join(f'[roi{i}]' for i in range(9))
    return ';'.join([*filters, f'{stack}vstack=inputs=9[out]'])


def _sample_labels(stderr, token):
    label = b'UUID='+str(UUID(bytes=token)).encode('ascii')
    labels = []
    ours = False
    for line in stderr.splitlines():
        if not line.startswith(b'[Parsed_showinfo_'):
            continue
        if frame := FRAME_LINE.search(line):
            if int(frame[1]) != len(labels):
                raise RuntimeError('The software frame sequence changed while reading HEVC labels')
            labels.append(None)
            ours = False
        elif b'UUID=' in line:
            ours = line.rstrip().endswith(label)
        elif ours and (data := SEI_DATA.search(line.rstrip())):
            if not labels or labels[-1] is not None:
                raise RuntimeError('A software frame returned duplicate HEVC labels')
            labels[-1] = int(bytes.fromhex(data[1].decode('ascii')), 16)
            ours = False
    if not labels or None in labels:
        raise RuntimeError('FFmpeg did not preserve the independent HEVC picture labels')
    return labels


def _roi_process(compressed, rows, *, seconds=5):
    """Read decoder labels and luma rows through local pipes."""
    _, max_aus = sample_limits(seconds)
    if not 0 < len(rows) <= max_aus:
        raise RuntimeError('The decoder received an invalid office sample size')
    token = token_hex(8).encode('ascii')
    command = ['ffmpeg','-hide_banner','-nostdin','-loglevel','info','-hwaccel','none',
               '-threads','4' if seconds > 10 else '2','-c:v','hevc','-f','hevc','-i','pipe:0',
               '-filter_complex_threads','1','-filter_complex',_rois(),'-map','[out]',
               '-fps_mode','passthrough','-frames:v',str(len(rows)+1),
               '-threads:v','1','-pix_fmt','gray','-f','rawvideo','pipe:1']
    env = {key:value for key,value in os.environ.items() if key.upper() != 'FFREPORT'}
    timeout = max(45, 15 + 3 * seconds)
    writer_errors = []
    read_errors = []
    outputs = [b'', b'']
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env) as decoder:
        def write_access_units():
            with decoder.stdin as pipe:
                try:
                    for chunk in _tagged_chunks(compressed, rows, token):
                        pipe.write(chunk)
                    pipe.flush()
                except (OSError, RuntimeError) as error:
                    writer_errors.append(str(error))

        def read_bounded(pipe, limit, index):
            with pipe:
                try:
                    outputs[index] = pipe.read(limit + 1)
                    if len(outputs[index]) <= limit:
                        return
                    read_errors.append('FFmpeg exceeded the office sample output budget')
                except OSError:
                    read_errors.append('Could not read the software decoder output')
                decoder.kill()

        # Send one AU at a time and drain both bounded output pipes independently.
        pixel_limit = (len(rows) + 1) * ROI_BYTES
        message_limit = 1024 * 1024 + len(rows) * 2048
        workers = [Thread(target=write_access_units),
                   Thread(target=read_bounded, args=(decoder.stdout, pixel_limit, 0)),
                   Thread(target=read_bounded, args=(decoder.stderr, message_limit, 1))]
        for worker in workers:
            worker.start()
        try:
            decoder.wait(timeout=timeout)
        finally:
            if decoder.poll() is None:
                decoder.kill()
                decoder.wait()
            for worker in workers:
                worker.join()
    if read_errors:
        raise RuntimeError(read_errors[0])
    if decoder.returncode:
        raise RuntimeError('FFmpeg could not decode the independent HEVC sample')
    if writer_errors:
        raise RuntimeError(writer_errors[0])
    pixels, messages = outputs
    labels = _sample_labels(messages, token)
    if len(pixels) != len(labels)*ROI_BYTES:
        raise RuntimeError('The software label count did not match its luma rows')
    return pixels, labels


def _word(pixels, points):
    return sum((pixels[position] > 128) << bit for bit,position in enumerate(points))


def read_marker(pixels, nonce, stripe):
    tick = _word(pixels, (stripe*WIDTH+40+21*i for i in range(16)))
    draw = _word(pixels, ((stripe+4)*WIDTH+40+21*i for i in range(16)))
    guard_start = 8*WIDTH + GUARD_TOPS[stripe] - GUARD_Y
    actual = _word(pixels, (guard_start+4+8*i for i in range(32)))
    expected = nonce ^ (((stripe+1)*0x9e3779b9) & 0xffffffff) ^ (draw << 16 | tick)
    return (draw, tick) if actual == expected else None


def decode_sample(compressed, rows, nonce, *, seconds=5):
    frames, positions = _roi_process(compressed, rows, seconds=seconds)
    accepted, seen = [], set()
    unauthenticated = 0
    for index, lookup in enumerate(positions):
        if not 0 <= lookup < len(rows) or lookup in seen:
            raise RuntimeError('Software decode lost the unique stream DON label')
        seen.add(lookup)
        frame, stripe, don, _, _ = rows[lookup]
        source = memoryview(frames)[index*ROI_BYTES:(index+1)*ROI_BYTES]
        marker = read_marker(source, nonce, stripe)
        if marker is None:
            unauthenticated += 1
            continue
        draw, tick = marker
        accepted.append(dict(frameId=frame, stripe=stripe, don=don, draw=draw, tick=tick))
    accepted.sort(key=lambda row:row['don'])
    return {'status':'measured' if accepted else 'no-authenticated-AUs','rows':accepted,
            'accessUnits':len(rows), 'decoded':len(seen), 'missingDecoded':len(rows)-len(seen),
            'unauthenticatedDecoded':unauthenticated}


def collect(dev, nonce):
    """Transfer a frozen observer over loopback and wipe the browser copy."""
    compressed = bytearray()
    try:
        try:
            metadata = dev.js(f'window.qaOfficeAuProbe.finish({json.dumps(nonce)})')
            size, count = metadata['size'], metadata['rowCount']
            limits = sample_limits(metadata['seconds'])
            if metadata['stopReason'] == 'stream-changed' or not count:
                return metadata, compressed
            if not 0 < size <= limits[0] or not 0 < count <= limits[1]:
                raise RuntimeError('The office sample exceeded its memory budget')
            rows = metadata.get('rows')
            if rows is None:
                rows = []
                for start in range(0, count, ROW_PAGE):
                    page_count = min(ROW_PAGE, count - start)
                    page = dev.js(f'window.qaOfficeAuProbe.metadata({start},{page_count})', timeout=TRANSFER_CALL_TIMEOUT)
                    if len(page) != page_count:
                        raise RuntimeError('The office sample row transfer was truncated')
                    rows.extend(page)
                metadata['rows'] = rows
            if len(rows) != count:
                raise RuntimeError('The office sample row count changed during transfer')
            offset = 0
            don = rows[0][2]
            for frame, stripe, current, at, length in rows:
                if stripe not in range(4) or current != don or at != offset or length <= 0:
                    raise RuntimeError('The office sample metadata was not a contiguous HEVC decode chain')
                offset += length
                don += 1
            if offset != size:
                raise RuntimeError('The office sample length did not match its decode chain')
            compressed = bytearray(size)
            for at in range(0, size, CHUNK_BYTES):
                length = min(CHUNK_BYTES, size-at)
                block = dev.js(f'window.qaOfficeAuProbe.chunk({at},{length})', timeout=TRANSFER_CALL_TIMEOUT)
                chunk = b64decode(block, validate=True)
                if len(chunk) != length:
                    raise RuntimeError('An office sample transfer was truncated')
                compressed[at:at+length] = chunk
            return metadata, compressed
        finally:
            discard(dev)
    except BaseException:
        compressed.clear()
        raise


def decode_collected(sample, nonce):
    """Decode the offline sample and consume its compressed memory buffer."""
    metadata, compressed = sample
    try:
        if not compressed:
            return {'status':'unavailable','stopReason':metadata['stopReason'],'rows':[]}
        seconds = metadata['seconds']
        result = decode_sample(compressed, metadata['rows'], int(nonce, 16), seconds=seconds)
        # Distinguish periodic repeated source images from an HEVC random
        # access picture. Only numeric NAL types and AU identities survive.
        nal_types = Counter()
        random_access = []
        markers_by_don = {row['don']: row for row in result['rows']}
        for frame, stripe, don, at, size in metadata['rows']:
            vcl = FIRST_SLICE.search(compressed, at, at + size)
            if not vcl:
                raise RuntimeError('Unable to classify an HEVC access unit')
            nal_type = (compressed[vcl.end() - 1] >> 1) & 63
            nal_types[nal_type] += 1
            marker = markers_by_don.get(don)
            if marker is not None:
                marker.update(encodedBytes=size, firstVclType=nal_type)
            if 16 <= nal_type <= 23:
                random_access.append([frame, stripe, don, nal_type])
        result.update(firstVclTypeCounts=dict(nal_types), randomAccessUnits=random_access)
        result.update({key:metadata[key] for key in ('startMs','deadlineMs','stopReason')})
        result.update(secondsRequested=seconds, compressedBytes=len(compressed),
                      byteCapacity=sample_limits(seconds)[0], accessUnitCapacity=sample_limits(seconds)[1])
        return result
    finally:
        compressed.clear()


def finish(dev, nonce):
    """Return verified numeric markers without saving encoded or decoded pictures."""
    return decode_collected(collect(dev, nonce), nonce)
