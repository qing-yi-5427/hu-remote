import copy
import ctypes as c
import inspect
import unittest
from unittest.mock import mock_open, patch

from fullscreen_modes import _mode_index, capture, display_verdict, mac_reader, main, verdict


def trace(dpi=144, primary=False, maximized=False):
    x = 0 if primary else -3840
    y = 0 if primary else -720
    other = 3840 if primary else 0
    target = dict(bounds=[x, y, x + 3840, y + 2160], primary=primary,
                  pixels=[3840, 2160], hz=100, dpi=dpi)
    hd = dict(bounds=[other, 0, other + 1920, 1080], primary=not primary,
              pixels=[1920, 1080], hz=60, dpi=96)
    for n, display in enumerate((target, hd)):
        display["signals"] = [dict(
            adapter="a", targetId=n, sourceAdapter="a", sourceId=n,
            sourcePixels=display["pixels"].copy(), pixels=display["pixels"].copy(),
            hz=[display["hz"] * 1000, 1000], pathHz=[display["hz"], 1],
            rotation=1, scan=1, scaling=1, boost=False, available=True)]
    bounds = [x, y, x + 3840, y + 2090] if maximized else [x + 250, y + 180, x + 1950, y + 1200]
    before = dict(displays={"4K": target, "HD": hd}, window=dict(
        display="4K", bounds=bounds, maximized=maximized, dpi=dpi))
    during = copy.deepcopy(before)
    during["window"].update(bounds=target["bounds"].copy(), maximized=False)
    return [before, during, copy.deepcopy(before)]


class FullscreenModes(unittest.TestCase):
    def test_mixed_displays(self):
        for dpi in (96, 120, 144, 192):
            for primary in (False, True):
                for maximized in (False, True):
                    with self.subTest(dpi=dpi, primary=primary, maximized=maximized):
                        self.assertEqual(verdict(trace(dpi, primary, maximized)), [])

    def test_issue_6_and_transient_or_refresh_only_failures(self):
        for index in (1, 2):
            for update in (dict(pixels=[1920, 1080], hz=60), dict(hz=60), dict(dpi=96)):
                samples = trace()
                samples[index]["displays"]["4K"].update(update)
                self.assertIn("Windows display mode", verdict(samples)[0])

    def test_maximized_visible_bounds_alone_cannot_certify_the_restore_target(self):
        samples = trace(maximized=True)
        samples[0]["normalWorkspace"] = [-3200, -510, -1750, 430]
        samples[-1]["normalWorkspace"] = [120, 65, 1570, 1005]
        self.assertIn("unmaximize", verdict(samples)[0])
        self.assertEqual(display_verdict(samples), [])
        samples[-1]["normalWorkspace"] = samples[0]["normalWorkspace"]
        self.assertEqual(verdict(samples), [])

    def test_other_monitor_and_window_only(self):
        samples = trace()
        samples[-1]["displays"]["HD"]["hz"] = 59
        self.assertIn("Windows display mode", verdict(samples)[0])
        samples = trace()
        samples[-1]["window"].update(display="HD", dpi=96)
        self.assertIn("window changed monitor", verdict(samples))
        self.assertFalse(any("Windows display" in e for e in verdict(samples)))

    def test_no_false_pass_without_fullscreen_or_refresh(self):
        samples = trace()
        self.assertTrue(verdict(samples[::2]))
        self.assertTrue(verdict(samples[:2]))
        for sample in samples:
            sample["displays"]["4K"]["hz"] = 0
        self.assertTrue(verdict(samples))

    def test_virtual_mode_index_is_not_desktop_image_or_clone_group(self):
        self.assertEqual(_mode_index(0x00050004, 0x09), 5)
        self.assertEqual(_mode_index(0x0000FFFF, 0x19), 0)
        self.assertEqual(_mode_index(0x00050004, 1), 0x00050004)
        self.assertEqual(_mode_index(0xFFFF0004, 0x09), 0xFFFF)

    def test_signal_only_change_and_fractional_hz_on_either_screen(self):
        for name in ("HD", "4K"):
            for update in (dict(pixels=[1280, 720]), dict(hz=[59940, 1000]),
                           dict(pathHz=[60000, 1001]), dict(sourcePixels=[1024, 768]),
                           dict(targetId=99), dict(rotation=2)):
                with self.subTest(name=name, update=update):
                    samples = trace()
                    samples[1]["displays"][name]["signals"][0].update(update)
                    self.assertIn("active signal", verdict(samples)[0])

    def test_equivalent_fractions_and_portrait_active_signal(self):
        samples = trace()
        for s in samples:
            d = s["displays"]["HD"]
            d.update(pixels=[1080, 1920], bounds=[0, 0, 1080, 1920])
            d["signals"][0]["rotation"] = 2
        samples[1]["displays"]["HD"]["signals"][0]["hz"] = [60, 1]
        samples[1]["displays"]["HD"]["work"] = [0, 0, 1080, 1880]
        self.assertEqual(verdict(samples), [])

    def test_cloned_target_not_overwritten_by_source_name(self):
        samples = trace()
        for s in samples:
            targets = s["displays"]["4K"]["signals"]
            targets.append(dict(targets[0], targetId=2))
        self.assertEqual(verdict(samples), [])
        samples[1]["displays"]["4K"]["signals"][1]["hz"] = [60, 1]
        self.assertIn("active signal", verdict(samples)[0])

    def test_invalid_signal_never_passes_even_if_constant(self):
        for update in (dict(hz=[0, 1]), dict(pathHz=[1, 0]), dict(available=False),
                       dict(pixels=[0, 0]), dict(hz=[60]), dict(targetId=None)):
            samples = trace()
            for s in samples:
                s["displays"]["HD"]["signals"][0].update(update)
            self.assertIn("inconclusive", verdict(samples)[0])
        for s in samples:
            del s["displays"]["HD"]["signals"]
        self.assertIn("inconclusive", verdict(samples)[0])

    def test_capture_failures_and_gaps_never_pass(self):
        self.assertTrue(verdict([]))
        samples = trace()
        samples.insert(1, dict(error="QueryDisplayConfig failed"))
        self.assertIn("inconclusive", verdict(samples)[0])
        samples = trace()
        for s, elapsed in zip(samples, [0, 10, 50]):
            s["elapsedMs"] = elapsed
        self.assertEqual(verdict(samples, max_gap_ms=50), [])
        self.assertIn("gap", verdict(samples, max_gap_ms=20)[0])
        samples[1]["readMs"] = 200
        self.assertIn("gap", verdict(samples, max_gap_ms=50)[0])

    @patch("fullscreen_modes.time.sleep")
    @patch("fullscreen_modes.time.monotonic")
    def test_capture_records_unchanged_frames_and_recovers_after_error(self, monotonic, _sleep):
        monotonic.side_effect = [0, 0, 0, 0, .01, .01, .01, .02, .02]
        data = iter([dict(displays={"first": 1}), None, dict(displays={"first": 1})])

        def read():
            row = next(data)
            if row is None:
                raise OSError("temporary query failure")
            return row

        rows = list(capture(read, .02, 10))
        self.assertEqual([row["elapsedMs"] for row in rows], [0, 10, 20])
        self.assertIn("failure", rows[1]["error"])
        self.assertEqual(rows[0]["displays"], rows[2]["displays"])

    def test_output_only_mode_and_repeated_cycles(self):
        before, full, after = trace()
        samples = [before, full, full, after]
        self.assertTrue(verdict(samples, cycles=2))
        self.assertEqual(verdict(samples + [full, after], cycles=2), [])
        samples[1]["window"]["display"] = "HD"
        self.assertEqual(display_verdict(samples), [])
        self.assertTrue(verdict(samples))
        only_displays = [dict(displays=s["displays"]) for s in samples]
        self.assertEqual(display_verdict(only_displays), [])
        self.assertTrue(verdict(only_displays))

    def test_wrong_final_dimensions_zoom_and_minimized_transient(self):
        for field in [dict(bounds=[0, 0, 1920, 1080]), dict(dpi=96), dict(maximized=False)]:
            samples = trace(maximized=True)
            samples[-1]["window"].update(field)
            self.assertIn("did not restore", verdict(samples)[0])
        samples = trace()
        samples[1]["window"]["minimized"] = True
        self.assertIn("minimized", verdict(samples)[0])

    def test_outer_rect_alone_cannot_prove_fullscreen(self):
        samples = trace()
        samples[1]["window"]["client"] = [3840, 2090]
        self.assertTrue(verdict(samples))
        samples[1]["window"]["client"] = [3840, 2160]
        self.assertEqual(verdict(samples), [])
        samples[1]["window"]["dpi"] = 96
        self.assertTrue(verdict(samples))
        for s in samples:
            s["window"]["bounds"] = s["displays"]["4K"]["bounds"]
        self.assertTrue(verdict(samples))

    @patch("fullscreen_modes.c.CDLL")
    def test_mac_logical_pixels_and_reported_refresh_are_independent(self, load):
        def active(_size, ids, count):
            ids[0] = 42
            c.cast(count, c.POINTER(c.c_uint32))[0] = 1
            return 0

        cg = load.return_value
        cg.CGGetActiveDisplayList.side_effect = active
        cg.CGDisplayCopyDisplayMode.return_value = 1234
        fields = dict(Width=1920, Height=1080, PixelWidth=3840, PixelHeight=2160, RefreshRate=60.0)
        for field, value in fields.items():
            getattr(cg, "CGDisplayModeGet" + field).return_value = value
        read = mac_reader()
        self.assertEqual(read(), dict(displays={"42": fields}))
        cg.CGDisplayModeRelease.assert_called_once_with(1234)
        cg.CGDisplayModeGetRefreshRate.return_value = 0.0
        self.assertEqual(read()["displays"]["42"]["RefreshRate"], 0.0)
        cg.CGDisplayModeGetWidth.return_value = 0
        with self.assertRaises(RuntimeError):
            read()
        self.assertEqual(cg.CGDisplayModeRelease.call_count, 3)

    @patch("fullscreen_modes.c.CDLL")
    def test_mac_online_id_is_not_a_mode_and_ssh_reader_is_self_contained(self, load):
        # A pre-existing SSH process can report the new virtual display ID
        # online, with no active displays or no readable mode for the ID.
        def virtual_id(_size, ids, count):
            ids[0] = 77
            c.cast(count, c.POINTER(c.c_uint32))[0] = 1
            return 0

        cg = load.return_value
        cg.CGGetActiveDisplayList.return_value = 0
        cg.CGGetOnlineDisplayList.side_effect = virtual_id
        namespace = {}
        exec(inspect.getsource(mac_reader), namespace)
        read = namespace["mac_reader"]()
        with self.assertRaisesRegex(RuntimeError, r"no active displays.*online IDs \[77\].*fresh SSH"):
            read()
        cg.CGDisplayCopyDisplayMode.assert_not_called()
        cg.CGGetActiveDisplayList.side_effect = virtual_id
        cg.CGDisplayCopyDisplayMode.return_value = None
        with self.assertRaisesRegex(RuntimeError, r"no mode for display 77.*fresh SSH"):
            read()
        cg.CGDisplayModeRelease.assert_not_called()
        cg.CGGetActiveDisplayList.side_effect = None
        cg.CGGetActiveDisplayList.return_value = 1002
        with self.assertRaisesRegex(RuntimeError, r"CGGetActiveDisplayList error 1002"):
            read()

    def test_mac_cli_rejects_intermittent_failure_and_prints_recovery_hint(self):
        samples = [dict(elapsedMs=0, displays={"77": {"RefreshRate": 60}}),
                   dict(elapsedMs=50, error="no active displays, start a fresh SSH session"),
                   dict(elapsedMs=100, displays={"77": {"RefreshRate": 60}})]
        with patch("fullscreen_modes.sys.platform", "darwin"), \
                patch("fullscreen_modes.sys.argv", ["probe", "--out", "dummy.jsonl"]), \
                patch("builtins.open", mock_open()), patch("fullscreen_modes.mac_reader"), \
                patch("fullscreen_modes.capture", return_value=samples), \
                self.assertRaisesRegex(SystemExit, r"fresh SSH"):
            main()


if __name__ == "__main__":
    unittest.main()
