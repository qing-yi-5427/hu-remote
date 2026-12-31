"""The physical-device path must never launch UI or share emulator fixtures."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import Mock, patch
from zipfile import ZipFile

if __package__:
    from . import probe
else:
    import probe


def manifest():
    return f"""
E: manifest (line=2)
    A: package="{probe.PACKAGE}"
    E: uses-sdk (line=7)
    E: application (line=10)
       A: android:debuggable(0x0111)=true
    E: instrumentation (line=20)
       A: android:name(0x0112)="{probe.CLASS}"
       A: android:targetPackage(0x0113)="{probe.PACKAGE}"
"""


def response(row, code=-1):
    return f"INSTRUMENTATION_RESULT: huProbe={json.dumps(row)}\r\nINSTRUMENTATION_CODE: {code}"


class ProbeTests(TestCase):
    def test_manifest_rejects_a_real_app_or_permissions(self):
        valid = manifest()
        probe.verify_manifest(valid)
        for invalid in (
            valid.replace(probe.CLASS, "other"),
            valid.replace(probe.PACKAGE, "wrong"),
            valid.replace("true", "false"),
            valid + " E: uses-permission (line=2)\n",
            valid + " E: activity (line=3)\n",
            valid + " E: service (line=4)\n",
        ):
            with self.assertRaises(probe.ProbeError):
                probe.verify_manifest(invalid)

    def test_probe_rejects_stale_missing_and_extra_native_objects_before_install(self):
        with TemporaryDirectory() as work:
            build = Path(work)
            libs = build / "native/generated/nativeJni"
            files = {key: key.encode() for key in probe.native_libraries.LIBRARIES}
            for key, data in files.items():
                path = libs / key.removeprefix("lib/")
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
            apk = build / "probe.apk"
            with (
                patch.object(probe, "APK", apk),
                patch.object(probe, "BUILD", build),
                patch.object(probe, "aapt", return_value="tool"),
                patch.object(probe, "run", return_value=manifest()),
            ):
                def package(entries):
                    with ZipFile(apk, "w") as dest:
                        for name, content in entries.items():
                            dest.writestr(name, content)

                package(files)
                self.assertRegex(probe.apk_digest(), "^[a-f0-9]{64}$")
                key = next(iter(files))
                for invalid in (
                    {**files, key: b"other"},
                    {k: v for k, v in files.items() if k != key},
                    {**files, "lib/other/libunrelated.so": b"file"},
                ):
                    package(invalid)
                    with self.assertRaises(probe.ProbeError):
                        probe.apk_digest()

    def test_select_only_one_authorized_physical_and_an_idle_keyguard(self):
        first = "List of devices attached\nemulator-5588\tdevice\noffline\tunauthorized\n"
        self.assertEqual(probe.selected_device(first, "emulator-5588"), "emulator-5588")
        self.assertEqual(probe.selected_device(first + "a\tdevice\n", None), "a")
        for bad in (first, first + "a\tdevice\nb\tdevice\n"):
            with self.assertRaises(probe.ProbeError):
                probe.selected_device(bad, None)
        policy = " showing=true inputRestricted=true "
        self.assertTrue(probe.locked(" mWakefulness=Asleep", policy))
        self.assertFalse(probe.locked("mWakefulness=Awake", policy))
        self.assertFalse(probe.locked("mWakefulness=Asleep", policy.replace("true", "false")))

    def test_failed_command_cannot_leak_serial_in_errors(self):
        with patch.object(
            probe.subprocess, "run", return_value=SimpleNamespace(returncode=1, stdout="private", stderr="private")
        ):
            with self.assertRaises(probe.ProbeError) as result:
                probe.run("adb", "-s", "private", "get-state")
            self.assertNotIn("private", str(result.exception))

    def test_never_update_or_remove_an_existing_probe(self):
        device = Mock()
        device.absent.side_effect = probe.ProbeError("occupied")
        with self.assertRaises(probe.ProbeError):
            probe.Device.measure(device, ["audio"], {"apkSha256": "x"})
        device.adb.assert_not_called()

    def test_no_cleanup_when_install_failed_or_identity_changed(self):
        device = Mock()
        device.adb.return_value = "Failure"
        with self.assertRaises(probe.ProbeError):
            probe.Device.measure(device, ["audio"], {"apkSha256": "x"})
        device.adb.assert_called_once()
        self.assertIn("-R", device.adb.call_args.args)
        self.assertNotIn("-r", device.adb.call_args.args)
        device.adb.reset_mock()
        device.adb.return_value = "Success"
        device.verify_digest.side_effect = probe.ProbeError("changed")
        with self.assertRaises(probe.ProbeError):
            probe.Device.measure(device, ["audio"], {"apkSha256": "x"})
        device.adb.assert_called_once()

    def test_result_validation_requires_offscreen_marker_and_matching_case(self):
        row = {
            "stage": "done",
            "passed": True,
            "emulator": False,
            "jni": True,
            "hardware": True,
            "commits": 300,
            "ms": 5000,
            "submitted": 301,
            "drained": 301,
            "decoded": 1200,
            "latched": 290,
            "codecError": 0,
            "releaseErrors": 0,
            "markerMask": 15,
            "width": 3840,
            "height": 2160,
            "stripes": 4,
            "commitsHz": 60.0,
        }
        row.update({key: 1.0 for key in probe.TIMES})
        valid = response(row)
        self.assertTrue(probe.sample(valid, "uhd4", False)["passed"])
        i444 = dict(row, hevc=444, planarHevc=True, hardware=False, chroma444=True)
        self.assertTrue(probe.sample(response(i444), "hevc-uhd", False)["passed"])
        for parallel, variant in ((True, "parallel444-uhd"), (False, "inline444-uhd")):
            own = dict(i444, parallelHevc=parallel)
            self.assertTrue(probe.sample(response(own), variant, False)["passed"])
            for invalid in (
                dict(own, planarHevc=False),
                dict(own, hardware=True),
                dict(own, parallelHevc=not parallel),
                i444,
            ):
                with self.assertRaises(probe.ProbeError):
                    probe.sample(response(invalid), variant, False)
        p3 = dict(i444, parallelHevc=True, width=640, height=384, p3ToSrgb=True, p3Pictures=1204)
        self.assertTrue(probe.sample(response(p3), "parallel444-p3", False)["passed"])
        planes = dict(p3, planeSlots=True)
        self.assertTrue(probe.sample(response(planes), "planes444-p3", False)["passed"])
        with self.assertRaises(probe.ProbeError):
            probe.sample(response(p3), "planes444-p3", False)
        with self.assertRaises(probe.ProbeError):
            probe.sample(response(planes), "parallel444-p3", False)
        for invalid in (dict(p3, p3ToSrgb=False), dict(p3, p3Pictures=1203)):
            with self.assertRaises(probe.ProbeError):
                probe.sample(response(invalid), "parallel444-p3", False)
        for case in ("uhd4", "hardware444-uhd"):
            with self.assertRaises(probe.ProbeError):
                probe.sample(response(i444), case, False)
        with self.assertRaises(probe.ProbeError):
            probe.sample(response(dict(i444, chroma444=False)), "hevc-uhd", False)
        for different in (
            {"emulator": True},
            {"markerMask": 7},
            {"submitted": 310},
            {"commitsHz": 61},
            {"stripes": 1},
            {"ms": float("nan")},
            {"releaseErrors": 1},
            {"decoded": 300},
            {"unknown": "private"},
            {"commitGapP95Ms": 2},
        ):
            with self.assertRaises(probe.ProbeError):
                probe.sample(response({**row, **different}), "uhd4", False)
        failure = response({"stage": "codec", "passed": False, "codecError": 3}, code=0)
        self.assertFalse(probe.sample(failure, "uhd", False)["passed"])

    def test_audio_needs_exact_concealment_and_packet_count(self):
        row = {
            "stage": "done",
            "passed": True,
            "emulator": False,
            "jni": True,
            "hardware": False,
            "decoded": 150,
            "pcmFrames": 151,
            "concealed": 1,
            "dropped": 0,
            "audioErrors": 0,
        }
        self.assertTrue(probe.sample(response(row), "audio", False)["passed"])
        self.assertTrue(probe.sample(response(dict(row, audioRestarts=1)), "audio-restart", False)["passed"])
        with self.assertRaises(probe.ProbeError):
            probe.sample(response(row), "audio-restart", False)
        for different in ({"concealed": 0}, {"pcmFrames": 149}, {"dropped": 1}, {"decoded": 149, "pcmFrames": 150}):
            with self.assertRaises(probe.ProbeError):
                probe.sample(response({**row, **different}), "audio", False)
