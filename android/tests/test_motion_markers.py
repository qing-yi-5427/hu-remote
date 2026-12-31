"""Synthetic RAW and capture tests. No device, network, or recorder required."""
from contextlib import redirect_stderr
from fractions import Fraction
from io import BytesIO, StringIO, TextIOWrapper
import json
from pathlib import Path
import struct
import sys
import unittest
from unittest.mock import MagicMock, Mock, patch

if __package__:
    from . import mac_fixture as peer, motion_markers as markers
else:
    import mac_fixture as peer
    import motion_markers as markers


def cropped(frame):
    (w, h, x, y), _ = markers.region(*peer.SIZE)
    grey = frame[16::4]  # marker cells are achromatic
    start = (y - 204) * 256 + x - 352
    return b"".join(grey[i:i+w] for i in range(start, start + h * 256, 256))


class MarkerTest(unittest.TestCase):
    def test_same_single_raw_rectangle_and_all_128_markers(self):
        self.assertEqual(peer.SIZE, (960, 600))
        original = peer.update(peer.raw(352, 204, 256, 192, (1, 2, 3)))
        self.assertEqual(struct.unpack(">BBHHHHHi", original[:16]), (0, 0, 1, 352, 204, 256, 192, 0))
        _, pairs = markers.region(*peer.SIZE)
        for number in range(128):
            frame = peer.numbered_motion(number)
            self.assertEqual(len(frame), len(original))
            self.assertEqual(frame[:16], original[:16])
            self.assertEqual(markers.read_number(cropped(frame), pairs), number)

    def test_inverted_bands_fixed_cells_and_uncertain_samples(self):
        (w, h, x, y), pairs = markers.region(480, 320)
        self.assertEqual((w, h, x, y), (121, 57, 180, 132))
        self.assertEqual(pairs[2], (16, 56 * 121 + 16))
        _, pairs = markers.region(*peer.SIZE)
        pixels = cropped(peer.numbered_motion(1))
        for i, upper, lower in [(2, 241, 241), (2, 180, 16), (3, 75, 241),
                                (3, 16, 180), (0, 16, 241), (15, 16, 241)]:
            bad = bytearray(pixels)
            top, bottom = pairs[i]
            bad[top], bad[bottom] = upper, lower
            self.assertIsNone(markers.read_number(bad, pairs))

    def test_disjoint_motion_needs_a_rate_and_cannot_replace_numbered_markers(self):
        with patch.object(sys, "argv", ["fixture", "--motion-grid", "--motion-fps", "60"]), \
                patch.object(peer, "serve") as serve:
            peer.main()
            serve.assert_called_once_with(None, False, False, 60, False, None, True, False, False)
        for extra in ([], ["--motion-fps", "60", "--motion-numbered"]):
            with patch.object(sys, "argv", ["fixture", "--motion-grid", *extra]), \
                    patch.object(peer, "serve") as serve, redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                peer.main()
            serve.assert_not_called()

    def test_keyboard_echo_does_not_change_cadence_or_record_symbols(self):
        session = peer.Session(None, None, Mock())
        displayed = []

        def send(index):
            displayed.append(index)
            if len(displayed) == 2:
                session.stats["keyDown"] = 129
            if len(displayed) == 4:
                raise EOFError

        session.send = send
        ticks = [0, 0, .001, .025, .026, .05, .051, .07]
        with patch.object(peer.time, "perf_counter", side_effect=ticks), \
                patch.object(peer, "numbered_motion", side_effect=lambda n, fmt: n), self.assertRaises(EOFError):
            session.motion(60, echo_keys=True)
        self.assertEqual(displayed, [0, 0, 1, 1])
        self.assertTrue(session.stats["motionKeyEcho"])
        self.assertFalse(session.stats["motionNumbered"])

    def test_keyboard_echo_has_an_exclusive_mode(self):
        for extra in ([], ["--motion-fps", "60", "--motion-numbered"], ["--motion-fps", "59", "--motion-grid"]):
            with patch.object(sys, "argv", ["fixture", "--motion-key-echo", *extra]), \
                    patch.object(peer, "serve") as serve, redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                peer.main()
            serve.assert_not_called()
        with patch.object(sys, "argv", ["fixture", "--motion-key-echo", "--motion-fps", "60"]), \
                patch.object(peer, "serve") as serve:
            peer.main()
            serve.assert_called_once_with(None, False, False, 60, False, None, False, True, False)

    def test_numbered_mode_is_optional_and_requires_a_rate(self):
        for args, fps, numbered in [([], 0, False), (["--motion-fps", "60"], 60, False),
                                    (["--motion-numbered", "--motion-fps", "30"], 30, True)]:
            with patch.object(sys, "argv", ["fixture", *args]), patch.object(peer, "serve") as serve:
                peer.main()
                serve.assert_called_once_with(None, False, False, fps, numbered, None, False, False, False)
        with patch.object(sys, "argv", ["fixture", "--motion-numbered"]), patch.object(peer, "serve") as serve, \
                redirect_stderr(StringIO()), self.assertRaises(SystemExit):
            peer.main()
        serve.assert_not_called()

    def test_timing_records_only_completed_sends_and_preserves_slot_numbers(self):
        session = peer.Session(None, None, Mock())
        session.send = Mock(side_effect=[None, None, EOFError])
        ticks = [2., 2., 2.001, 2.04, 2.041, 2.06]
        timing = {}
        with patch.object(peer.time, "perf_counter", side_effect=ticks), \
                patch.object(peer.time, "perf_counter_ns", side_effect=[2000100000, 2040100000, 2060100000]), \
                patch.object(peer, "numbered_motion", side_effect=lambda n, fmt: n), self.assertRaises(EOFError):
            session.motion(59, True, timing)
        self.assertEqual(timing, {"fps": 59, "startNs": 2000000000,
                                  "tape": [(0, 2000100000, 2001000000), (2, 2040100000, 2041000000)]})

    def test_slot_skips_and_wrap_do_not_create_a_send_burst(self):
        session = peer.Session(None, None, Mock())
        session.send = Mock(side_effect=[None, None, EOFError])
        ticks = [0, 0, .001, 127.1 / 60, 127.2 / 60, 128.1 / 60]
        with patch.object(peer.time, "perf_counter", side_effect=ticks), \
                patch.object(peer, "numbered_motion", side_effect=lambda n, fmt: n), self.assertRaises(EOFError):
            session.motion(60, True)
        self.assertEqual([c.args[0] for c in session.send.call_args_list], [0, 127, 0])
        self.assertEqual((session.stats["motionSent"], session.stats["motionSlots"]), (2, 128))


class RecordingTest(unittest.TestCase):
    def test_content_changes_repeats_and_capture_intervals_are_distinct(self):
        result = markers.summarize([0, 10, 20, 60, 111, 160], [126, 127, 127, 1, 2, 2], Fraction(1, 1000))
        self.assertEqual((result["steps"], result["repeat"], result["missing"], result["wraps"]), (3, 2, 1, 1))
        self.assertEqual((result["measuredHz"], result["expectedHz"], result["trailingHoldMs"]), (18.75, 25, 49))
        self.assertEqual((result["over50ms"], result["maxMs"]), (1, 51))
        held = markers.summarize([0, 1, 2, 3, 4], [127, 127, 127, 127, 0], Fraction(1, 60))
        self.assertEqual((held["captureOver50ms"], held["over50ms"], held["wraps"]), (0, 1, 1))
        frozen = markers.summarize([0, 1, 2], [0, 0, 0], Fraction(1, 10))
        self.assertEqual((frozen["measuredHz"], frozen["repeat"], frozen["trailingHoldMs"]), (0, 2, 200))
        self.assertIsNone(frozen["maxMs"])

    def test_lowest_one_second_counts_only_distinct_content_in_a_complete_window(self):
        tb = Fraction(1, 60)
        seq = list(range(121))
        self.assertEqual(markers.summarize(seq, seq, tb)["minChanges1s"], 60)
        # This burst of repeats straddles the whole-second boundary. Both
        # adjacent fixed buckets would understate the visible interruption.
        held = [50 if 51 <= t <= 68 else t for t in seq]
        sample = markers.summarize(seq, held, tb)
        self.assertEqual(sample["minChanges1s"], 42)
        self.assertEqual(sample["missing"], 18)
        self.assertIsNone(markers.summarize(seq[:60], seq[:60], tb)["minChanges1s"])
        self.assertEqual(markers.summarize(seq, [7] * len(seq), tb)["minChanges1s"], 0)
        self.assertEqual(markers.summarize(seq, [min(t, 60) for t in seq], tb)["minChanges1s"], 0)

    def test_rejects_damage_time_reversal_and_ambiguous_wraps(self):
        for pts, ids, reason in [([1], [9], "frame-count"), ([1, 2], [9], "frame-count"),
                                 ([1, 1], [1, 2], "non-increasing-pts"), ([2, 1], [1, 2], "non-increasing-pts"),
                                 ([0, None], [1, 2], "invalid-timestamps"), ([0, 1], [2, 1], "ambiguous-sequence"),
                                 ([0, 1], [0, 64], "ambiguous-sequence"), ([0, 64], [127, 0], "ambiguous-sequence")]:
            with self.subTest(pts=pts, ids=ids), self.assertRaisesRegex(markers.InvalidSample, reason):
                markers.summarize(pts, ids, Fraction(1, 60))
        with self.assertRaises(markers.InvalidSample) as err:
            markers.summarize([1, 2, 3, 4], [3, None, 128, 6], Fraction(1, 30))
        self.assertEqual(err.exception.details, dict(valid=False, reason="invalid-markers", encoded=4, invalid=2))

    def test_local_files_only(self):
        with patch.object(markers.subprocess, "run") as probe:
            for path in ("https://example.invalid/test.mp4", "//remote/test.mp4", r"\\remote\share\test.mp4"):
                with self.assertRaisesRegex(markers.InvalidSample, "local-file-required"):
                    markers.analyze(path)
            probe.assert_not_called()

    def test_probe_and_decoder_must_agree(self):
        stream = dict(width=960, height=600, nb_frames="2", time_base="1/60")
        frames = [dict(width=960, height=600, pts=t) for t in (0, 1)]
        data = cropped(peer.numbered_motion(127)) + cropped(peer.numbered_motion(0))
        probe = Mock(returncode=0, stderr=b"", stdout=json.dumps(dict(streams=[stream], frames=frames)))
        for pixels, code, expected in [(data, 0, True), (data[:-1], 0, False),
                                        (data * 2, 0, False), (data, 1, False)]:
            decoder = MagicMock()
            decoder.__enter__.return_value = decoder
            decoder.stdout = BytesIO(pixels)
            decoder.wait.return_value = code
            with patch.object(markers.subprocess, "run", return_value=probe), \
                    patch.object(markers.subprocess, "Popen", return_value=decoder):
                if expected:
                    self.assertEqual(markers.analyze(Path(__file__))["measuredHz"], 60)
                else:
                    with self.assertRaises(markers.InvalidSample):
                        markers.analyze(Path(__file__))


class TimingTest(unittest.TestCase):
    def setUp(self):
        self.times = [t * 1_000_000 for t in (100, 120, 140, 160, 180)]
        self.ids = [126, 127, 127, 1, 2]
        tape = [[i, t, t + 1] for i, t in [(126, 60_000_000), (127, 80_600_000),
                                            (129, 119_800_000), (130, 151_700_000)]]
        self.source = dict(startNs=0, fps=59, tape=tape)
        self.probes = [[10_000_000, 80_000_000, 500_000], [10_900_000, 140_000_000, 700_000],
                       [10_600_000, 200_000_000, 600_000]]

    def test_v2_version_length_count_and_pts_agreement(self):
        pts = [10, 30, 50, 70, 90]
        blob = b"#VV1NSC0PET1ME2#" + struct.pack("<IQI5Q", 2, 0, 5, *self.times)
        self.assertEqual(markers.capture_times(blob, pts, Fraction(1, 1000)), (tuple(self.times), 0))
        for bad in [blob[1:], blob + b"!", bytes(16) + blob[16:], blob[:16] + b"\1" + blob[17:],
                    blob[:28] + b"\4" + blob[29:], blob[:-8] + blob[-16:-8]]:
            with self.assertRaises(markers.InvalidSample):
                markers.capture_times(bad, pts, Fraction(1, 1000))
        with self.assertRaisesRegex(markers.InvalidSample, "v2-pts-mismatch"):
            markers.capture_times(blob, pts[:-1] + [91], Fraction(1, 1000))

    def test_both_clock_segments_skip_initial_and_repeat_count_strictly_over_50ms(self):
        result = markers.measure_timing(self.times, self.ids, 59, [self.source, self.probes])
        # First observations have ages of 50, 51 and 39 ms, including the 127 -> 1 wrap.
        self.assertEqual(result, dict(changes=3, medianMs=50, p95Ms=51, over50ms=1,
                                      clockRoundTripMs=.7, clockDriftMs=.6, clockResidualMs=.6))
        with self.assertRaisesRegex(markers.InvalidSample, "no-timed-changes"):
            markers.measure_timing(self.times, [126] * 5, 59, [self.source, self.probes])

    def test_reject_bad_clocks_or_ambiguous_log(self):
        for index, field, value, reason in [(0, 1, self.times[0], "clock-window"),
                                            (1, 0, 12_000_000, "clock-instability"),
                                            (2, 0, 12_500_000, "clock-instability"),
                                            (2, 2, 4_000_000, "invalid-clock-probes")]:
            probes = [p[:] for p in self.probes]
            probes[index][field] = value
            with self.assertRaisesRegex(markers.InvalidSample, reason):
                markers.measure_timing(self.times, self.ids, 59, [self.source, probes])
        first = self.source["tape"][0]
        for update, reason in [(dict(fps=60), "invalid-send-log"), (dict(tape=[first] * 2), "invalid-send-log"),
                               (dict(tape=[first]), "unmatched-send"),
                               (dict(tape=[first, [254, 90_000_000, 90_000_001]]), "unmatched-send"),
                               (dict(tape=[first, [255, 90_000_000, 90_000_001]]), "ambiguous-wrap")]:
            with self.assertRaisesRegex(markers.InvalidSample, reason):
                markers.measure_timing(self.times, self.ids, 59, [self.source | update, self.probes])
        with self.assertRaisesRegex(markers.InvalidSample, "local-file-required"):
            markers.analyze(__file__, timing="//remote/cal.json")


class ArrivalsTest(unittest.TestCase):
    @staticmethod
    def parse(blob):
        log = Mock()
        log.open.return_value = TextIOWrapper(BytesIO(blob), encoding="utf-8", newline="")
        with patch.object(markers, "local_file", return_value=log):
            return markers.read_arrivals("fixture.arrived")

    def test_exact_log_and_contiguous_positive_guest_times(self):
        self.assertEqual(self.parse(b"M 0 5 0\r\nM 1 12 0\nM 2 19 0"), [5, 12, 19])
        for line in (b"", b"M 0 10 0", b"M 2 10 0", b"M 1 5 0", b"M 1 4 0",
                     b"M 1 0 0", b"M 1 -8 0", b"M 01 10 0", b"M 1 10 1", b"M 1 10 0 ",
                     b"M  1 10 0", b"M 1\t10 0", b"X 1 10 0", b"M 1 10 0\n\n", b"\xff"):
            with self.subTest(line=line), self.assertRaisesRegex(markers.InvalidSample, "invalid-arrivals"):
                self.parse(b"M 0 5 0\n" + line)
        with self.assertRaisesRegex(markers.InvalidSample, "local-file-required"):
            markers.analyze(__file__, arrivals="//remote/log")

    def test_wrap_first_observations_and_only_intervals_inside_the_visible_span(self):
        # Frame 128 is invisible, but both surrounding source intervals count.
        arrivals = [i * 16_000_000 for i in range(1, 127)]
        base = arrivals[-1] + 90_000_000
        arrivals.extend(base + ms * 1_000_000 for ms in (0, 16, 32, 52, 66, 165))
        times = [base + ms * 1_000_000 for ms in (60, 66, 82, 103, 105)]
        result = markers.measure_arrivals(times, [126, 127, 127, 1, 2], arrivals)
        self.assertEqual(result, dict(changes=3, medianMs=50, p95Ms=51, p99Ms=51, maxMs=51, over50ms=1,
                                      sourceIntervals=4, sourceP95Ms=20, sourceMaxMs=20))

    def test_resume_uses_first_changed_id_on_either_side_even_when_frames_are_skipped(self):
        arrivals = [ms * 1_000_000 for ms in (0, 16, 32, 148, 149, 150, 166)]
        times = [ms * 1_000_000 for ms in (14, 44, 60, 127, 185, 200)]
        result = markers.measure_arrivals(times, [0, 1, 1, 1, 5, 6], arrivals)
        self.assertEqual(result["resumes"], [
            dict(sourceGapMs=116, visibleGapMs=141, afterResumeMs=37, skippedBefore=1, skippedAfter=2)])
        self.assertEqual(result["changes"], 3)

    def test_resume_excludes_initial_held_id_and_gaps_of_exactly_90ms(self):
        arrivals = [ms * 1_000_000 for ms in (0, 120, 210, 227)]
        times = [ms * 1_000_000 for ms in (40, 88, 132, 222, 244)]
        result = markers.measure_arrivals(times, [0, 0, 1, 2, 3], arrivals)
        self.assertEqual(result["sourceMaxMs"], 120)
        self.assertNotIn("resumes", result)
        self.assertNotIn("recovery", result)

    @staticmethod
    def recovery(arrivals, visible):
        return markers.measure_arrivals([ms * 1_000_000 for ms, _ in visible],
                                        [slot % 128 for _, slot in visible],
                                        [ms * 1_000_000 for ms in arrivals])["recovery"]

    def test_recovery_wrap_skips_repeats_and_counts_all_arrivals_at_100ms(self):
        base = 126 * 16 + 110
        arrivals = [i * 16 for i in range(127)] + [base + i * 10 for i in range(55)]
        # Behind at updates 1..8: 4, 3, 3, 2, 2, 1, 0, 0. At 100 ms
        # number 9 is still visible while the never-shown 10 has arrived.
        observations = [(-125, -2), (-107, -1), (40, 0), (50, 2), (60, 3),
                        (70, 5), (80, 6), (89, 7), (90, 9), (100, 9),
                        (110, 11), (500, 26), (501, 27)]
        rows = self.recovery(arrivals, [(base + ms, 127 + n) for ms, n in observations])
        self.assertEqual(rows, [dict(coverageMs=500, cutoff="500ms", updates=9, firstMs=40,
                                     firstBehind=4, meanBehind2to8=1.571, behindAt100Ms=1,
                                     within3Ms=50, within2Ms=70)])

    def test_recovery_needs_two_changes_and_does_not_extrapolate_short_recordings(self):
        arrivals = [0, 16] + list(range(126, 301, 10))
        visible = [(3, 0), (20, 1), (146, 2), (151, 2), (196, 4), (226, 9), (236, 10), (246, 12)]
        row, = self.recovery(arrivals, visible)
        self.assertEqual(row, dict(coverageMs=120, cutoff="recording-end", updates=5, firstMs=20,
                                   firstBehind=2, meanBehind2to8=None, behindAt100Ms=3,
                                   within3Ms=100, within2Ms=None))
        # A repeated ID cannot confirm the first result. One frame exactly
        # at the 100 ms checkpoint counts, one ms less is unmeasured.
        short, = self.recovery(arrivals, visible[:5] + [(225, 4)])
        self.assertIsNone(short["behindAt100Ms"])
        self.assertIsNone(short["within3Ms"])
        exact, = self.recovery(arrivals, visible[:6])
        self.assertEqual(exact["behindAt100Ms"], 3)
        self.assertIsNone(exact["within3Ms"])

    def test_slow_first_update_does_not_reuse_the_pre_pause_picture(self):
        row, = self.recovery([0, 16] + list(range(126, 301, 10)),
                             [(3, 0), (20, 1), (226, 1), (236, 2), (246, 2), (260, 4)])
        self.assertEqual((row["firstMs"], row["firstBehind"], row["updates"]), (110, 11, 2))
        self.assertIsNone(row["behindAt100Ms"])
        self.assertIsNone(row["within3Ms"])

    def test_recovery_stops_before_the_next_pause_even_when_markers_are_skipped(self):
        rows = self.recovery([0, 10, 110, 120, 220, 235, 250],
                             [(0, 0), (10, 1), (220, 4), (235, 5)])
        self.assertEqual(rows, [
            dict(coverageMs=10, cutoff="next-gap", updates=0, firstMs=None, firstBehind=None,
                 meanBehind2to8=None, behindAt100Ms=None, within3Ms=None, within2Ms=None),
            dict(coverageMs=15, cutoff="recording-end", updates=2, firstMs=0, firstBehind=0,
                 meanBehind2to8=None, behindAt100Ms=None, within3Ms=0, within2Ms=0)])
        # The next gap is known only from the forwarding log. Do not use
        # the late picture or repeat to confirm recovery into that pause.
        row, = self.recovery([0, 10, 110, 120, 220],
                             [(0, 0), (10, 1), (120, 2), (130, 2), (151, 3)])
        self.assertEqual((row["cutoff"], row["updates"], row["within2Ms"]), ("next-gap", 1, None))

    def test_recovery_compares_unrounded_gap_and_checkpoint_nanoseconds(self):
        arrivals = [0, 10_000_000, 100_000_000, 190_000_001, 210_000_000, 290_000_001]
        seen = arrivals[:5] + [290_000_000]
        result = markers.measure_arrivals(seen, [0, 1, 2, 3, 4, 4], arrivals)
        row, = result["recovery"]
        self.assertEqual(len(result["resumes"]), 1)
        self.assertEqual(row["coverageMs"], 100)
        self.assertIsNone(row["behindAt100Ms"])

    def test_age_and_wrap_must_be_unambiguous_even_for_initial_and_held_frames(self):
        arrivals = [1 + i * 16_000_000 for i in range(130)]
        for times, ids, source, reason in [
                ([1, 2], [0, 1], arrivals, "unmatched-send"),
                ([1, arrivals[1] + 10**9], [0, 1], arrivals, "unmatched-send"),
                ([1, 10**9 + 1], [0, 0], arrivals, "unmatched-send"),
                ([129, 130], [0, 1], range(1, 131), "unmatched-send"),
                ([1, arrivals[129]], [0, 1], arrivals, "ambiguous-wrap"),
                ([1, 2], [0, 0], arrivals, "no-timed-changes")]:
            with self.subTest(times=times), self.assertRaisesRegex(markers.InvalidSample, reason):
                markers.measure_arrivals(times, ids, source)
        self.assertEqual(markers.measure_arrivals(arrivals[:2], [0, 1], arrivals)["medianMs"], 0)

    def test_v2_pipeline_and_incompatible_options(self):
        with self.assertRaisesRegex(markers.InvalidSample, "arrivals-require-60hz"):
            markers.analyze(__file__, fps=59, arrivals="fixture")
        with self.assertRaisesRegex(markers.InvalidSample, "conflicting-timing"):
            markers.analyze(__file__, timing="calibration", arrivals="fixture")
        with patch.object(sys, "argv", ["markers", "video", "--timing", "cal", "--arrivals", "log"]), \
                redirect_stderr(StringIO()), self.assertRaises(SystemExit):
            markers.main()
        stream = dict(width=960, height=600, nb_frames="4", time_base="1/1000")
        frames = [dict(width=960, height=600, pts=i * 16) for i in range(4)]
        times = [10**9 + i * 16_000_000 for i in range(4)]
        probe = Mock(returncode=0, stderr=b"", stdout=json.dumps(dict(streams=[stream], frames=frames)))
        v2 = b"#VV1NSC0PET1ME2#" + struct.pack("<IQI4Q", 2, 0, 4, *times)
        track = Mock(returncode=0, stderr=b"", stdout=v2)
        decoder = MagicMock()
        decoder.__enter__.return_value = decoder
        decoder.stdout = BytesIO(b"".join(cropped(peer.numbered_motion(n)) for n in (0, 1, 1, 3)))
        decoder.wait.return_value = 0
        with patch.object(markers.subprocess, "run", side_effect=[probe, track]), \
                patch.object(markers.subprocess, "Popen", return_value=decoder), \
                patch.object(markers, "read_arrivals", return_value=[t - 40_000_000 for t in times]):
            result = markers.analyze(__file__, arrivals="fixture")
        self.assertEqual(result["steps"], 2)
        self.assertNotIn("timing", result)
        self.assertEqual(result["arrivals"], dict(changes=2, medianMs=40, p95Ms=40, p99Ms=40, maxMs=40,
                                                  over50ms=0, sourceIntervals=3, sourceP95Ms=16,
                                                  sourceMaxMs=16, ptsResidualMs=0))
