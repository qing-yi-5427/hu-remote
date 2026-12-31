import copy
import ctypes as c
import inspect
import io
import json
import unittest
from unittest.mock import mock_open, patch

from fullscreen_modes import _mode_index, capture, display_verdict, mac_reader, main, verdict
from fullscreen_report import record


def trace(dpi=144, primary=False, maximized=False):
    x = 0 if primary else -3840
    y = 0 if primary else -720
    other = 3840 if primary else 0
    target = dict(bounds=[x, y, x + 3840, y + 2160], primary=primary,
                  pixels=[3840, 2160], hz=100, dpi=dpi)
    hd = dict(bounds=[other, 0, other + 1920, 1080], primary=not primary,
              pixels=[1920, 1080], hz=60, dpi=96)
    for n, display in enumerate((target, hd)):
        display["work"] = display["bounds"].copy()
        display["signals"] = [dict(
            adapter="a", targetId=n, sourceAdapter="a", sourceId=n,
            sourcePixels=display["pixels"].copy(), pixels=display["pixels"].copy(),
            hz=[display["hz"] * 1000, 1000], pathHz=[display["hz"], 1],
            rotation=1, scan=1, scaling=1, boost=False, available=True)]
    normal = [x + 250, y + 180, x + 1950, y + 1200]
    bounds = [x, y, x + 3840, y + 2090] if maximized else normal.copy()
    before = dict(displays={"4K": target, "HD": hd}, normalWorkspace=normal, window=dict(
        hwnd=45, pid=70, display="4K", bounds=bounds, client=[bounds[2] - bounds[0], bounds[3] - bounds[1]],
        maximized=maximized, minimized=False, dpi=dpi))
    during = copy.deepcopy(before)
    during["window"].update(bounds=target["bounds"].copy(), client=[3840, 2160], maximized=False)
    return [before, during, copy.deepcopy(before), copy.deepcopy(before)]


def secondary_trace():
    """Two complete trips on a 60 Hz secondary, with a separate 4K primary."""
    rows = trace(primary=True)
    for index, sample in enumerate(rows):
        hd = sample["displays"]["HD"]
        hd["bounds"] = hd["work"] = [-1920, 0, 0, 1080]
        normal = [-1800, 90, -180, 950]
        sample["normalWorkspace"] = normal
        sample["window"].update(display="HD", dpi=96, bounds=hd["bounds"] if index == 1 else normal,
                                client=[1920, 1080] if index == 1 else [1620, 860])
    rows.extend(copy.deepcopy(rows[1:]))
    for index, sample in enumerate(rows):
        sample.update(platform="win32", elapsedMs=index * 10, readMs=1)
    return rows


class FullscreenModes(unittest.TestCase):
    def test_frame_pixel_must_be_outside_the_client_on_a_free_edge(self):
        rows = secondary_trace()
        for i in (1, 4):
            rows[i].update(windowStyle=0x16cf0000, clientOrigin=[-1920, 0])
            rows[i]["window"]["bounds"] = [-1920, 0, 0, 1081]
        self.assertFalse(verdict(rows, cycles=2, margin=True))
        self.assertTrue(verdict(rows, cycles=2, windowed=True))
        for key, value in [("client", [1920, 1081]), ("bounds", [-1920, 0, 1, 1080])]:
            bad = copy.deepcopy(rows)
            bad[4]["window"][key] = value
            self.assertTrue(verdict(bad, cycles=2, margin=True))

    def test_windowed_fullscreen_is_a_normal_window_on_every_cycle(self):
        rows = secondary_trace()
        for i in (1, 4):
            rows[i].update(windowStyle=0x16cf0000, clientOrigin=[-1920, 0])
        self.assertFalse(verdict(rows, cycles=2, windowed=True))
        self.assertTrue(verdict(rows, cycles=2, native_border=True))
        rows[4]["windowStyle"] = 0x16800000
        self.assertTrue(verdict(rows, cycles=2, windowed=True))
        rows[4]["windowStyle"] = 0x17cf0000
        rows[4]["window"]["maximized"] = True
        self.assertTrue(verdict(rows, cycles=2, windowed=True))

    def test_native_guard_uses_each_fullscreen_run_without_reclassifying_old_logs(self):
        rows = secondary_trace()
        self.assertFalse(verdict(rows, cycles=2))
        self.assertTrue(verdict(rows, cycles=2, native_border=True))
        for i in (1, 4):
            rows[i].update(windowStyle=0x16800000, clientOrigin=[-1920, 0])
        self.assertFalse(verdict(rows, cycles=2, native_border=True))
        for wrong in (0x16000000, 0x16cf0000, 0x96800000, None):
            rows[4]["windowStyle"] = wrong
            self.assertTrue(verdict(rows, cycles=2, native_border=True))
        rows[4].update(windowStyle=0x16800000, clientOrigin=[-1919, 0])
        self.assertTrue(verdict(rows, cycles=2, native_border=True))

    def test_compact_report_includes_transient_modes_and_never_reports_a_window(self):
        rows = secondary_trace()
        primary = rows[3]["displays"]["4K"]
        primary["pixels"] = [1920, 1080]
        primary["signals"][0]["sourcePixels"] = [1920, 1080]
        primary["signals"][0]["hz"] = [99900, 1000]
        rows[0]["window"]["private"] = "do not write this"
        file = io.StringIO()
        changes = record(file, iter(rows))
        self.assertTrue(changes)
        result = file.getvalue()
        self.assertEqual(result.count("次采样  +"), 3)  # baseline, change, recovery
        self.assertIn("主屏 4K  桌面 1920×1080", result)
        self.assertIn("活动信号 3840×2160 99.900 Hz", result)
        self.assertIn("CCD source pixels", result)
        self.assertNotIn("do not write this", result)

    def test_compact_report_explains_unavailable_and_failed_read(self):
        rows = secondary_trace()
        rows[1]["displays"]["4K"]["signals"][0]["available"] = False
        rows[2] = {"elapsedMs": 20, "readMs": 1, "error": "private exception"}
        output = io.StringIO()
        self.assertTrue(record(output, rows))
        self.assertIn("暂时不可用", output.getvalue())
        self.assertIn("读取显示状态失败", output.getvalue())
        self.assertNotIn("private exception", output.getvalue())
        stable = io.StringIO()
        self.assertFalse(record(stable, secondary_trace()))
        self.assertIn("未检测到显示模式变化", stable.getvalue())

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

    def test_issue_6_secondary_fullscreen_primary_desktop_downscales_but_signal_keeps_4k(self):
        rows = secondary_trace()
        self.assertEqual(verdict(rows, cycles=2), [])
        # Model the three Advanced Display screenshots. Raw CCD fractions,
        # source fields and positions are simulated, not supplied by the reporter.
        for sample in rows[4:]:
            primary = sample["displays"]["4K"]
            primary["signals"][0].update(hz=[99900, 1000], pathHz=[999, 10])
        for sample in rows[5:]:
            primary = sample["displays"]["4K"]
            primary.update(pixels=[1920, 1080], bounds=[0, 0, 1920, 1080], work=[0, 0, 1920, 1080])
            primary["signals"][0].update(sourcePixels=[1920, 1080], scaling=3)
        failures = verdict(rows, cycles=2, max_gap_ms=50)
        self.assertEqual(failures, display_verdict(rows, max_gap_ms=50))
        self.assertTrue(all("4K (primary)" in failure for failure in failures))
        report = "\n".join(failures)
        self.assertIn("active signal vSync 100.00 Hz (100/1) -> 99.90 Hz (999/10)", report)
        self.assertIn("CCD path refresh 100.00 Hz (100/1) -> 99.90 Hz (999/10)", report)
        self.assertIn("sample 5 at 40 ms", failures[0])
        self.assertIn("GDI desktop pixels 3840x2160 -> 1920x1080", report)
        self.assertIn("CCD source pixels 3840x2160 -> 1920x1080", report)
        self.assertIn("active signal pixels unchanged at 3840x2160", report)
        self.assertNotIn("active signal pixels 3840x2160 ->", report)
        self.assertEqual(report.count("CCD source pixels"), 1)
        self.assertIn("sample 6 at 50 ms", report)
        self.assertNotIn("60.00 Hz", report)

    def test_desktop_source_and_target_pixel_changes_are_independent_even_if_transient(self):
        for key, layer in (("desktop", "GDI desktop pixels"), ("sourcePixels", "CCD source pixels"),
                           ("pixels", "active signal pixels")):
            with self.subTest(layer=layer):
                rows = secondary_trace()
                primary = rows[1]["displays"]["4K"]
                if key == "desktop":
                    primary["pixels"] = [1920, 1080]
                else:
                    primary["signals"][0][key] = [1920, 1080]
                failures = verdict(rows, cycles=2)
                self.assertEqual(len(failures), 1)
                self.assertIn(f"{layer} 3840x2160 -> 1920x1080", failures[0])
                self.assertIn("sample 2", failures[0])

    def test_path_refresh_is_not_target_vsync_and_reduced_fractions_compare_equal(self):
        rows = secondary_trace()
        path = rows[1]["displays"]["4K"]["signals"][0]
        path.update(hz=[10000, 100], pathHz=[100000, 1000])
        self.assertEqual(verdict(rows, cycles=2), [])
        path["pathHz"] = [100000, 1001]
        failures = verdict(rows, cycles=2)
        self.assertEqual(len(failures), 1)
        self.assertIn("CCD path refresh 100.00 Hz (100/1) -> 99.90 Hz (100000/1001)", failures[0])
        self.assertIn("active signal vSync unchanged at 100.00 Hz", failures[0])

    def test_cloned_target_enumeration_order_and_duplicate_ids(self):
        rows = secondary_trace()
        for sample in rows:
            targets = sample["displays"]["4K"]["signals"]
            targets.append(dict(targets[0], targetId=2))
        targets.reverse()
        self.assertEqual(display_verdict(rows), [])
        targets[0]["targetId"] = targets[1]["targetId"]
        self.assertIn("inconclusive", display_verdict(rows)[0])

    def test_unavailable_target_does_not_hide_desktop_change_or_invent_a_signal_change(self):
        rows = secondary_trace()
        primary = rows[4]["displays"]["4K"]
        primary["signals"][0]["available"] = False
        primary["pixels"] = [1920, 1080]
        failures = verdict(rows, cycles=2)
        self.assertEqual(len(failures), 2)
        self.assertIn("inconclusive: active target unavailable on 4K", failures[0])
        self.assertIn("GDI desktop pixels 3840x2160 -> 1920x1080", failures[1])
        self.assertTrue(all("sample 5" in f for f in failures))

    def test_sub_hundredth_hz_change_in_monitor_without_window_is_visible(self):
        rows = secondary_trace()
        for row in rows:
            row["displays"]["4K"]["signals"][0]["hz"] = [159975, 1000]
        rows[-1]["displays"]["4K"]["signals"][0]["hz"] = [159976, 1000]
        failures = verdict(rows, cycles=2)
        self.assertEqual(len(failures), 1)
        self.assertIn("159.975 Hz (6399/40) -> 159.976 Hz (19997/125)", failures[0])

    def test_offline_replay_of_windows_jsonl_never_opens_a_device_or_writes_a_file(self):
        rows = secondary_trace()
        args = ["probe", "--replay", "trial.jsonl", "--interval-ms", "10", "--cycles", "2"]
        with patch("fullscreen_modes.sys.platform", "linux"), patch("fullscreen_modes.sys.argv", args), \
                patch("fullscreen_modes.windows_reader") as reader, patch("builtins.print") as output:
            log = mock_open(read_data="".join(json.dumps(s) + "\n" for s in rows))
            with patch("builtins.open", log):
                main()
            log.assert_called_once_with("trial.jsonl", encoding="utf-8-sig")
            log().write.assert_not_called()
            self.assertIn("PASS", output.call_args.args[0])
            rows[4]["displays"]["4K"]["signals"][0]["sourcePixels"] = [1920, 1080]
            with patch("builtins.open", mock_open(read_data="".join(json.dumps(s) + "\n" for s in rows))), \
                    self.assertRaisesRegex(SystemExit, "CCD source pixels"):
                main()
            reader.assert_not_called()

    def test_offline_replay_rejects_corrupt_or_non_windows_samples(self):
        for row in ("{", "", '{"platform":"darwin"}'):
            with patch("fullscreen_modes.sys.argv", ["probe", "--replay", "bad.jsonl"]), \
                    patch("builtins.open", mock_open(read_data=row + "\n")), patch("sys.stderr"), \
                    self.assertRaises(SystemExit) as exit_status:
                main()
            self.assertEqual(exit_status.exception.code, 2)

    def test_maximized_visible_bounds_alone_cannot_certify_the_restore_target(self):
        samples = trace(maximized=True)
        samples[-1]["normalWorkspace"] = [120, 65, 1570, 1005]
        self.assertIn("unmaximize", verdict(samples)[0])
        self.assertEqual(display_verdict(samples), [])
        samples[-1]["normalWorkspace"] = samples[0]["normalWorkspace"]
        self.assertEqual(verdict(samples), [])

    def test_each_maximized_restore_checks_the_normal_target_even_if_the_last_one_is_correct(self):
        before, full, after, stable = trace(maximized=True)
        rebased = dict(after, normalWorkspace=[120, 65, 1570, 1005])
        rows = [before, full, rebased, rebased, full, after, stable]
        self.assertIn("unmaximize", verdict(rows, cycles=2)[0])
        self.assertTrue(verdict(rows, cycles=1))
        self.assertEqual(display_verdict(rows), [])
        # A pending SetWindowPlacement may finish on the next sample.
        self.assertEqual(verdict([before, full, rebased, after, stable]), [])

    def test_unchanged_old_screen_placement_still_needs_a_manual_unmaximize(self):
        rows = trace(primary=True, maximized=True)
        for s in rows:
            s["normalWorkspace"] = [3990, 200, 5470, 1050]
        self.assertIn("unmaximize", verdict(rows)[0])
        for s in rows:
            # A left-hand taskbar shifts the workspace into this monitor.
            s["displays"]["4K"]["work"][0] = 100
            s["normalWorkspace"] = [-1260, 200, -10, 1050]
        self.assertEqual(verdict(rows), [])
        del rows[0]["displays"]["4K"]["work"]
        self.assertIn("inconclusive", verdict(rows)[0])

    def test_a_single_matching_frame_is_not_a_settled_restore(self):
        before, full, after, stable = trace(maximized=True)
        normal = trace()[0]
        self.assertTrue(verdict([before, full, after]))
        for wrong in ([after], [after, normal, normal], [after, stable, normal, normal]):
            rows = [before, full, *wrong, full, after, stable]
            self.assertIn("settle", verdict(rows, cycles=2)[0])
            self.assertTrue(verdict(rows, cycles=1))
        self.assertTrue(verdict([before, full, after, stable, normal, after]))

    def test_allow_brief_transition_before_the_next_fullscreen_but_never_a_mode_change(self):
        before, full, after, stable = trace(maximized=True)
        transition = trace()[0]
        rows = [before, full, transition, after, stable, transition, full, after, stable]
        self.assertEqual(verdict(rows, cycles=2), [])
        transition["displays"]["HD"]["signals"][0]["hz"] = [50, 1]
        self.assertIn("active signal", verdict(rows, cycles=2)[0])

    def test_missing_window_data_and_identity_changes_never_pass(self):
        for field in trace()[0]["window"]:
            with self.subTest(field=field):
                rows = trace()
                for row in rows:
                    del row["window"][field]
                self.assertIn("inconclusive", verdict(rows)[0])
        for field in ("hwnd", "pid"):
            rows = trace()
            rows[1]["window"][field] += 1
            self.assertIn("owner", verdict(rows)[0])
        rows = trace(maximized=True)
        for row in rows:
            del row["normalWorkspace"]
        self.assertIn("inconclusive", verdict(rows)[0])
        for bad in (None, [0, 0], [300, 0], [300, -1]):
            rows = trace()
            rows[1]["window"]["client"] = bad
            self.assertIn("inconclusive", verdict(rows)[0])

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

    def test_missing_path_metadata_or_bad_display_records_never_pass(self):
        for field in trace()[0]["displays"]["HD"]["signals"][0]:
            with self.subTest(field=field):
                rows = trace()
                for s in rows:
                    del s["displays"]["HD"]["signals"][0][field]
                self.assertIn("inconclusive", verdict(rows)[0])
        for invalid in (None, {}, {"displays": None}, {"displays": [1]}, {"displays": {"4K": None}}):
            rows = trace()
            rows.insert(2, invalid)
            self.assertIn("inconclusive", verdict(rows)[0])

    def test_capture_failures_and_gaps_never_pass(self):
        self.assertTrue(verdict([]))
        samples = trace()
        samples.insert(1, dict(error="QueryDisplayConfig failed"))
        self.assertIn("inconclusive", verdict(samples)[0])
        samples = trace()
        for s, elapsed in zip(samples, [0, 10, 50, 60]):
            s["elapsedMs"] = elapsed
            s["readMs"] = 1
        self.assertEqual(verdict(samples, max_gap_ms=50), [])
        self.assertIn("gap", verdict(samples, max_gap_ms=20)[0])
        samples[1]["readMs"] = 200
        self.assertIn("gap", verdict(samples, max_gap_ms=50)[0])
        for field in ("readMs", "elapsedMs"):
            for value in (None, -1, float("nan"), float("inf")):
                bad = [dict(s, readMs=1) for s in samples]
                bad[0][field] = value
                self.assertIn("gap", display_verdict(bad, max_gap_ms=50)[0])
            del bad[0][field]
            self.assertIn("gap", display_verdict(bad, max_gap_ms=50)[0])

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
        before, full, after, stable = trace()
        samples = [before, full, full, after, stable]
        self.assertTrue(verdict(samples, cycles=2))
        self.assertEqual(verdict(samples + [full, after, stable], cycles=2), [])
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
