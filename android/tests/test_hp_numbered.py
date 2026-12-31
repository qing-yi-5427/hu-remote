"""Exercise HP marker generation and replay without FFmpeg, sockets or a clock."""
from contextlib import redirect_stderr
from importlib import import_module
from io import StringIO
from pathlib import Path
import re
import sys
import unittest
from unittest.mock import Mock, call, patch

with patch.object(sys, "path", [str(Path(__file__).parent), *sys.path]):
    import hp_fixture as hp
    import motion_markers as markers
    fixtures = import_module("media-fixtures")


class NumberedMediaTest(unittest.TestCase):
    def test_filters_match_all_raw_numbers_at_1080p_centers(self):
        # Evaluate the generated solid rectangles at the two sampling rows only.
        pairs = [((x, 428), (x, 652)) for x in range(720, 1201, 32)]
        boxes = []
        for box in fixtures.numbered_filters():
            match = re.fullmatch(r"drawbox=x=(\d+):y=(\d+):w=(\d+):h=32:color=(black|white):t=fill"
                                 r"(?::enable='mod\(floor\(n/(\d+)\),2\)')?", box)
            self.assertIsNotNone(match)
            x, y, width, color, divisor = match.groups()
            boxes.append((int(x), int(y), int(width), 255 if color == "white" else 0, int(divisor or 0)))
        for n in range(128):
            pixels = {}
            for x, y, width, color, divisor in boxes:
                if not divisor or (n // divisor) % 2:
                    for cx in range(x + 16, x + width, 32):
                        pixels[cx, y + 16] = color
            self.assertEqual(markers.read_number(pixels, pairs), n)

    def test_numbered_only_encodes_one_60hz_stream(self):
        with patch.object(sys, "argv", ["fixtures", "--numbered"]), patch.object(fixtures, "OUTPUT"), \
                patch.object(fixtures.subprocess, "run", return_value=Mock(stdout=b"")) as run:
            # Stop before writing anything. No delimiters in this mock output.
            with self.assertRaisesRegex(RuntimeError, "delimiter"):
                fixtures.main()
        run.assert_called_once()
        command = run.call_args.args[0]
        self.assertIn("testsrc2=size=1920x1080:rate=60", command)
        self.assertEqual(command[command.index("-frames:v")+1], "128")
        self.assertIn("keyint=64", command[command.index("-x264-params")+1])
        self.assertIn(fixtures.numbered_filters()[0], command[command.index("-vf")+1])
        with patch.object(sys, "argv", ["fixtures", "--numbered"]), patch.object(fixtures, "OUTPUT"), \
                patch.object(fixtures, "encode") as encode:
            fixtures.main()
            encode.assert_called_once_with("media-numbered.bin", 1920, 1080, 1, numbered=True)

    def test_mode_limits_and_defaults(self):
        for args, stripes in [([], None), (["--numbered"], 1), (["--numbered", "--stripes", "1"], 1)]:
            with patch.object(sys, "argv", ["fixture", *args]), patch.object(hp, "serve") as serve:
                hp.main()
                self.assertEqual(serve.call_args.args[0].stripes, stripes)
                self.assertEqual(serve.call_args.args[0].size, "1920x1080")
        for args in [["--size", "2728x1818"], ["--size", "3840x2160"], ["--stripes", "4"]]:
            with patch.object(sys, "argv", ["fixture", "--numbered", *args]), patch.object(hp, "serve"), \
                    redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                hp.main()
        for pair in [("--numbered", "--tablet"), ("--numbered", "--uhd"), ("--tablet", "--uhd")]:
            with patch.object(sys, "argv", ["fixtures", *pair]), patch.object(fixtures, "OUTPUT"), \
                    patch.object(fixtures, "encode"), redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                fixtures.main()

    def test_uhd_pair_is_opt_in_and_uses_aligned_stripes(self):
        with patch.object(sys, "argv", ["fixtures", "--uhd"]), patch.object(fixtures, "OUTPUT"), \
                patch.object(fixtures, "encode") as encode:
            fixtures.main()
            self.assertEqual(encode.call_args_list, [
                call("media-full-3840x2160.bin", 3840, 2160, 1),
                call("media-stripes-3840x2160.bin", 3840, 544, 4, p3=True),
            ])
        for args, count in [([], 3), (["--tablet"], 9)]:
            with patch.object(sys, "argv", ["fixtures", *args]), patch.object(fixtures, "OUTPUT"), \
                    patch.object(fixtures, "encode") as encode:
                fixtures.main()
                self.assertEqual(encode.call_count, count)
                self.assertTrue(all(c.args[1] != 3840 for c in encode.call_args_list))

    def test_uhd_fixture_modes_and_missing_file_hint(self):
        for n in (None, 1, 4):
            args = ["fixture", "--size", "3840x2160"] + (["--stripes", str(n)] if n else [])
            with patch.object(sys, "argv", args), patch.object(hp, "serve") as serve:
                hp.main()
                options = serve.call_args.args[0]
                self.assertEqual((options.size, options.stripes, options.numbered), ("3840x2160", n, False))
        with patch.object(hp, "MEDIA") as media:
            media.__truediv__.return_value.is_file.return_value = False
            with self.assertRaisesRegex(SystemExit, "media-fixtures.py --uhd"):
                hp.stream_units((3840, 2160), 4)
            with self.assertRaisesRegex(hp.ProtocolError, "numbered-requires"):
                hp.stream_units((3840, 2160), 1, True)

    def test_normal_streams_still_loop_after_one_second(self):
        for stripes, size, name in [(1, (1920, 1080), "media-full.bin"),
                                    (4, (2728, 1818), "media-stripes-2728x1818.bin"),
                                    (1, (3840, 2160), "media-full-3840x2160.bin"),
                                    (4, (3840, 2160), "media-stripes-3840x2160.bin")]:
            with patch.object(hp, "MEDIA") as media:
                path = media.__truediv__.return_value
                path.read_bytes.return_value = b"\0\0\0\5\0\0\1\x61\x01" * (60 * stripes)
                self.assertEqual(len(hp.stream_units(size, stripes)), 60 * stripes)
                media.__truediv__.assert_called_once_with(name)

    def test_replay_wraps_at_128_without_resetting_rtp_time(self):
        with patch.object(hp, "MEDIA") as media:
            path = media.__truediv__.return_value
            path.read_bytes.return_value = b"".join(b"\0\0\0\5\0\0\1\x61" + bytes([n]) for n in range(128))
            stream = hp.stream_units((1920, 1080), 1, True)
            media.__truediv__.assert_called_once_with("media-numbered.bin")
            with self.assertRaisesRegex(hp.ProtocolError, "test-duration"):
                hp.stream_units((1920, 1080), 1)

        peer = object.__new__(hp.HighPerformance)
        peer.streams = {1: stream}
        peer.seconds, peer.pause_ms, peer.paused_at = 30, 0, None
        peer.stats = dict(frames=0, audioPackets=0, videoPackets=0, videoBytes=0)
        peer.stop = Mock()
        peer.stop.is_set.side_effect = lambda: peer.stats["frames"] >= 130
        peer.link = Mock()
        peer.link.feedback.return_value = []
        peer.report = Mock()
        video = Mock()
        video.packet.return_value = b""
        with patch.object(hp.time, "perf_counter", side_effect=[0] + [3] * 260):
            peer.feed([Mock(), video], 1, 0)
        calls = video.packet.call_args_list
        self.assertEqual([call.args[3][-1] for call in calls], list(range(128)) + [0, 1])
        self.assertEqual([call.args[1] for call in calls], [i * 1500 for i in range(130)])

    def test_hevc_maintains_headers_and_wraps_every_fragment_don(self):
        sps = b"\x42\x01\x80"
        large = b"\x26\x01" + b"\x80" * 2500
        first, start, middle, end = hp.hevc_payloads([sps, large], 65536 + 17)
        self.assertEqual(first, b"\x42\x01\0\x11\x80")
        self.assertEqual(start[:5], b"\x62\x01\x93\0\x11")
        self.assertEqual(middle[:5], b"\x62\x01\x13\0\x11")
        self.assertEqual(end[:5], b"\x62\x01\x53\0\x11")
        self.assertEqual(start[5:] + middle[5:] + end[5:], large[2:])
        with self.assertRaisesRegex(hp.ProtocolError, "hevc-four-stripes"):
            hp.stream_units((1920, 1080), 1, hevc=True)
