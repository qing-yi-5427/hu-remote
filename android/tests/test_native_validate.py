"""Pure report checks. No adb, emulator, network or credentials."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import Mock, patch

if __package__:
    from . import native_validate as validation, test_native_guest, test_native_startup, test_tablet
else:
    import native_validate as validation
    import test_native_guest
    import test_native_startup
    import test_tablet

ERROR = validation.probe.ProbeError


def measurements():
    example = test_tablet.MediaWindowsTest()
    source = dict(example.peer(), requestedStripes=[1], peakFrameSendGapUs=16000, peakAudioSendGapUs=10000)
    app, = validation.tablet.android_samples(json.dumps(example.report(1)), 2, 1, windows=1)
    point = app["windows"][0]
    for key in validation.WINDOW:
        point.setdefault(key, 0)
    point.update(width=1920, height=1080, stripes=1, host="private",
                 packetToCommitP50Ms=5.1, packetToCommitP95Ms=7, packetToCommitP99Ms=8)
    return (dict(passed=True, complete=True, sessions=[dict(android=app, fixture=source)]),
            dict(tests=validation.tablet.NATIVE_TESTS, failures=0, skipped=0, seconds=33.2))


def write(directory, name, record):
    path = directory / (name + ".json")
    path.write_text(json.dumps(record), encoding="utf8")
    return path


class Summary(TestCase):
    def test_incomplete_or_skipped_unit_tests_cannot_pass(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(ERROR):
                validation.counts(root)
            for count, skipped in [(1, 0), (2, 0), (1, 1)]:
                (root / "TEST-a.xml").write_text(
                    f'<testsuite tests="{count}" errors="0" failures="0" skipped="{skipped}">'
                    '<testcase name="private" /></testsuite>', encoding="utf8")
                if count == 1 and not skipped:
                    self.assertEqual(validation.counts(root), dict(tests=1, errors=0, failures=0, skipped=0))
                else:
                    with self.assertRaises(ERROR):
                        validation.counts(root)

    def test_numeric_allowlist_and_quantile_order(self):
        report, outcome = measurements()
        self.assertNotIn("private", str(validation.media(report, outcome)))
        for change in [dict(tests=1), dict(skipped=1), dict(failures=1), dict(seconds=None)]:
            with self.assertRaises(ERROR):
                validation.media(report, dict(outcome, **change))
        window = report["sessions"][0]["android"]["windows"][0]
        for bad in [1, "private", float("nan"), True, None]:
            window["packetToCommitP99Ms"] = bad
            with self.assertRaises(ERROR):
                validation.media(report, outcome)

    def test_extra_fields_never_leave_the_independent_fixture_reports(self):
        startup = test_native_startup.verified()
        startup["monitors"] = [dict(error=False, encrypted=True, confirmedEdges=112,
                                    selections=list(validation.native_startup.Monitors.sequence))]
        guest = list(map(test_native_guest.record, validation.native_guest.guest.CASES))
        resize = dict(authenticated=True, encrypted=True, virtualRequest=True, requestCount=2, offers=3,
                      retryAnswered=True, initialFrames=2, unchangedFrames=5, finalFrames=5,
                      audioFeedback=1, videoFeedback=2, rejectedFeedback=0, f8WhilePending=True,
                      keyDown=1, keyUp=1, held=0, otherKeys=0, pendingPointers=0, gestures=0, otherButtons=0,
                      outOfBounds=0, buttons=0, requireClick=True, requireDrag=True, clickDown=1, clickUp=1,
                      dragDown=1, dragUp=1, heldMs=700, centerClick=True, clipboardToMac=0, clipboardFromMac=0,
                      closed=True, workerStopped=True, workerStopTimeouts=0, viewportWidth=1920, viewportHeight=1080,
                      name="private")
        base = dict(emulator=True, complete=True, passed=True, failures=[], host="private")
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            reports = dict(
                startup=write(root, "startup", dict(base, completed=True, samples=startup)),
                guest=write(root, "guest", dict(base, samples=guest)),
                resize=write(root, "resize", dict(base, sample=resize)),
                batch=dict(passed=True, exact=True, ordered=True, sessionOk=True, bytes=sum(validation.native_batch.SIZES),
                           count=32, batchUs=128000, filename="private"),
            )
            details = validation.details(reports)
            self.assertNotIn("private", str(details))
            self.assertEqual(details["resize"]["heldMs"], 700)
            for marker in (dict(eligible=False), dict(diagnostic="quiet40")):
                write(root, "resize", dict(base, sample=resize, **marker))
                with self.assertRaises(ERROR):
                    validation.details(reports)
            write(root, "resize", dict(base, sample=resize))
            del startup["monitors"]
            write(root, "startup", dict(base, completed=True, samples=startup))
            with self.assertRaises(ERROR):
                validation.details(reports)

    def test_installed_apk_mismatch_blocks_the_run(self):
        dev = Mock()
        dev.adb.return_value = ""
        dev.shell.side_effect = ["enabled", "0"]
        with patch.object(validation.native_upgrade, "digest", return_value="0" * 64), \
                patch.object(validation.native_upgrade, "installed", return_value="f" * 64):
            with self.assertRaises(ERROR):
                validation.snapshot(dev)

    def test_no_implicit_or_physical_target(self):
        with patch.object(validation.probe, "Device") as device:
            for serial in ("", "adb", "other", "emulator-5588-other"):
                with self.assertRaises(ERROR):
                    validation.run(serial, Path("unused"), {})
            device.assert_not_called()
