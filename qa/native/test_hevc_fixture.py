"""The loopback HEVC variant must retain all encoded picture bytes."""

import unittest
from types import SimpleNamespace
from unittest.mock import patch

import hevc_fixture as hevc


def nal(kind, body=b"data"):
    return bytes([kind << 1, 1]) + body


class Fixture(unittest.TestCase):
    def setUp(self):
        self.info = {
            "width": 3840,
            "height": 544,
            "profile": "Rext",
            "pix_fmt": "yuv444p",
            "color_space": "bt709",
            "color_range": "tv",
        }
        self.tagged = dict(self.info, color_primaries="smpte432", color_transfer="iec61966-2-1")
        self.first = [nal(32), nal(33), nal(34), nal(39), nal(19)]
        self.units = [self.first, [nal(1)]]
        self.size = (3840, 2160)

    def test_all_nals_except_sps_must_match(self):
        tagged = [nal(33, b"tagged") if hevc._tag(unit) == 33 else unit for unit in self.first]
        hevc._verify(self.first, tagged)
        for index in [0, 2, 3, 4]:
            changed = tagged.copy()
            changed[index] += b"x"
            with self.subTest(index=index), self.assertRaises(ValueError):
                hevc._verify(self.first, changed)
        for error in (tagged[1:], list(reversed(tagged)), [b"x"] + tagged[1:]):
            with self.assertRaises(ValueError):
                hevc._verify(self.first, error)
        with self.assertRaises(ValueError):
            hevc._verify([nal(1)], [nal(1)])

    @patch.object(hevc, "probe")
    @patch.object(hevc.subprocess, "run")
    def test_source_geometry_and_passthrough(self, run, probe):
        probe.return_value = self.info
        stream, info = hevc.prepare(self.units, self.size, "source")
        self.assertIs(stream, self.units)
        self.assertEqual(info, self.info)
        with self.assertRaises(ValueError):
            hevc.prepare(self.units, (1920, 1080), "source")
        with self.assertRaises(ValueError):
            hevc.prepare(self.units + [[nal(33)]], self.size, "p3")
        probe.return_value = dict(self.info, pix_fmt="yuv420p")
        with self.assertRaises(ValueError):
            hevc.prepare(self.units, self.size, "p3")
        run.assert_not_called()

    @patch.object(hevc, "probe")
    @patch.object(hevc.subprocess, "run")
    def test_only_filter_the_first_access_unit_and_verify_output(self, run, probe):
        edited = self.first.copy()
        edited[1] = nal(33, b"tagged")
        run.return_value = SimpleNamespace(stdout=hevc._join([edited]))
        probe.side_effect = [self.info, self.tagged]
        stream, info = hevc.prepare(self.units, self.size, "p3")
        self.assertEqual(stream, [edited, *self.units[1:]])
        self.assertIs(stream[1], self.units[1])
        self.assertEqual(run.call_args.kwargs["input"], hevc._join([self.first]))
        self.assertEqual(info, self.tagged)
        probe.side_effect = [self.info, dict(self.tagged, color_range="pc")]
        with self.assertRaises(ValueError):
            hevc.prepare(self.units, self.size, "p3")


if __name__ == "__main__":
    unittest.main()
