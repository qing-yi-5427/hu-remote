"""Offline acceptance of the HEVC decode label and the synthetic office nonce."""

from base64 import b64encode
import os
import re
import shutil
import subprocess
import unittest
from unittest.mock import patch

from hp_office_au_probe import (
    CHUNK_BYTES, DRAW_ROWS, GUARD_TOPS, GUARD_Y, LIMIT_AUS, LIMIT_BYTES,
    ROI_BYTES, ROW_PAGE, TICK_ROWS, WIDTH, _roi_process, collect, decode_collected,
    decode_sample, read_marker, sample_limits, tagged_input,
)


NONCE = 0xa12bc456


def set_word(pixels, points, word):
    for bit, position in enumerate(points):
        pixels[position] = 250 if word & (1 << bit) else 7


def guard(nonce, stripe, draw, tick):
    return nonce ^ (((stripe+1)*0x9e3779b9) & 0xffffffff) ^ (draw << 16 | tick)


def clipped_region(stripe, draw, tick, nonce=NONCE):
    clipped = bytearray(ROI_BYTES)
    set_word(clipped, (WIDTH*stripe+40+21*i for i in range(16)), tick)
    set_word(clipped, (WIDTH*(stripe+4)+40+21*i for i in range(16)), draw)
    start = 8*WIDTH + GUARD_TOPS[stripe] - GUARD_Y
    set_word(clipped, (start+4+8*i for i in range(32)), guard(nonce, stripe, draw, tick))
    return clipped


class OfficeAccessUnitTests(unittest.TestCase):
    def test_authentication_covers_every_stripe_and_both_counters(self):
        for stripe in range(4):
            with self.subTest(stripe=stripe):
                roi = clipped_region(stripe, 517, 521)
                self.assertEqual(read_marker(roi, NONCE, stripe), (517, 521))
                self.assertIsNone(read_marker(roi, NONCE ^ 1, stripe))
                roi[WIDTH*stripe+40] ^= 255
                self.assertIsNone(read_marker(roi, NONCE, stripe))

    def test_reordered_outputs_join_to_their_unique_AU_and_drop_wrong_nonce(self):
        rows = [[70,0,20,0,8], [70,1,21,8,8], [71,3,22,16,8]]
        crops = clipped_region(3, 42, 43) + clipped_region(0, 40, 41) + clipped_region(1,40,41,NONCE ^ 1)
        with patch('hp_office_au_probe._roi_process', return_value=(crops,[2,0,1])):
            result = decode_sample(b'', rows, NONCE)
        self.assertEqual(result['unauthenticatedDecoded'], 1)
        self.assertEqual(result['rows'], [
            {'frameId':70,'stripe':0,'don':20,'draw':40,'tick':41},
            {'frameId':71,'stripe':3,'don':22,'draw':42,'tick':43},
        ])
        with patch('hp_office_au_probe._roi_process', return_value=(crops,[2,0,0])):
            with self.assertRaisesRegex(RuntimeError, 'unique'):
                decode_sample(b'', rows, NONCE)

    def test_prefix_labels_preserve_every_original_slice_byte(self):
        headers = b'\x00\x00\x00\x01\x40\x01\x89'
        slice_bytes = b'\x00\x00\x00\x01\x26\x01\x12\x33'
        raw = headers + slice_bytes
        coded = tagged_input(raw, [(0,0,2,0,len(raw))], b'acf01b2399cd451e')
        self.assertTrue(coded.startswith(headers))
        self.assertTrue(coded.endswith(slice_bytes))

    def test_long_sample_budgets_preserve_short_default_and_allow_timing_margin(self):
        for seconds in (5, 10):
            self.assertEqual(sample_limits(seconds), (LIMIT_BYTES, LIMIT_AUS))
        for seconds in (30, 34, 60, 64):
            self.assertGreater(sample_limits(seconds)[1], seconds * 60 * 4)
        with self.assertRaises(ValueError):
            sample_limits(65)

    def test_collect_pages_over_loopback_then_offline_decode_consumes_stream(self):
        count, au_size = 1500, 300
        encoded = (b'\x00\x00\x00\x01\x26\x01' + b'\x7a' * (au_size - 6)) * count
        rows = [[i // 4, i % 4, i, i * au_size, au_size] for i in range(count)]

        class Dev:
            pages = []
            chunks = []
            discarded = False

            def js(self, expression, timeout=None):
                if '.finish(' in expression:
                    return dict(size=len(encoded), rowCount=count, seconds=34,
                                startMs=2, deadlineMs=34002, stopReason='completed')
                if '.discard()' in expression:
                    self.discarded = True
                    return None
                method, offset, length = re.search(r'(metadata|chunk)\((\d+),(\d+)\)', expression).groups()
                offset, length = int(offset), int(length)
                if method == 'metadata':
                    self.pages.append((offset, length, timeout))
                    return rows[offset:offset+length]
                self.chunks.append((offset, length, timeout))
                return b64encode(encoded[offset:offset+length]).decode('ascii')

        dev = Dev()
        sample = collect(dev, 'a12bc456')
        self.assertTrue(dev.discarded)
        self.assertEqual([length for _, length, _ in dev.pages], [ROW_PAGE, count-ROW_PAGE])
        self.assertEqual([length for _, length, _ in dev.chunks], [CHUNK_BYTES, len(encoded)-CHUNK_BYTES])
        self.assertEqual(sample[1], encoded)
        with patch('hp_office_au_probe.decode_sample', return_value={'rows':[]}) as decode:
            decoded = decode_collected(sample, 'a12bc456')
            self.assertEqual(decoded['compressedBytes'], len(encoded))
            self.assertEqual(decoded['firstVclTypeCounts'], {19: count})
            self.assertEqual(decoded['randomAccessUnits'][-1], [374, 3, 1499, 19])
        self.assertEqual(decode.call_args.kwargs, {'seconds':34})
        self.assertEqual(sample[1], b'')

    @unittest.skipUnless(shutil.which('ffmpeg'), 'FFmpeg not installed')
    def test_real_ffmpeg_preserves_labels_across_B_reorder_and_reads_marker_roi(self):
        width, height, total = 3840, 544, 12
        raw_pictures = bytearray()
        for index in range(total):
            draw, tick = 200+index, 300+index
            picture = bytearray([7])*(width*height)
            set_word(picture, (TICK_ROWS[0]*width+40+21*i for i in range(16)), tick)
            set_word(picture, (DRAW_ROWS[0]*width+40+21*i for i in range(16)), draw)
            set_word(picture, ((GUARD_TOPS[0]+4+8*i)*width+3614 for i in range(32)),
                     guard(NONCE, 0, draw, tick))
            raw_pictures.extend(picture)
        args = ['ffmpeg','-hide_banner','-nostdin','-loglevel','error','-f','rawvideo',
                '-pixel_format','gray','-video_size',f'{width}x{height}','-framerate','30','-i','pipe:0',
                '-c:v','libx265','-preset','ultrafast','-threads','2','-x265-params',
                'pools=2:frame-threads=1:log-level=error:lossless=1:repeat-headers=1:aud=1:bframes=2:b-adapt=0:keyint=30',
                '-f','hevc','pipe:1']
        env = {key:value for key,value in os.environ.items() if key.upper() != 'FFREPORT'}
        result = subprocess.run(args, input=raw_pictures, capture_output=True, timeout=30, env=env, check=True)
        stream = result.stdout
        cuts = [m.start() for m in re.finditer(rb'\x00\x00\x00?\x01\x46', stream)] + [len(stream)]
        self.assertEqual((cuts[0], len(cuts)), (0, total+1))
        rows = [[i,0,i,at,cuts[i+1]-at] for i,at in enumerate(cuts[:-1])]
        clips, indexes = _roi_process(stream, rows)
        self.assertEqual(sorted(indexes), list(range(total)))
        self.assertNotEqual(indexes, sorted(indexes))
        for index in range(total):
            clipped = memoryview(clips)[index*ROI_BYTES:(index+1)*ROI_BYTES]
            self.assertEqual(read_marker(clipped, NONCE, 0), (200+index, 300+index))


if __name__ == '__main__':
    unittest.main()
