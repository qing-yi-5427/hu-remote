"""Synthetic counters and fake instrumentation only. No device or sockets."""
from argparse import Namespace
import json
import struct
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import mac_fixture, standard_compare as compare
else:
    import mac_fixture
    import standard_compare as compare


def motion(seconds=0, **updates):
    data = dict.fromkeys(compare.COUNTERS, 0)
    data.update(motionId="run-tag", motionRate=60, motionNumbered=False, motionSeconds=seconds,
                motionSent=seconds*60, motionSlots=seconds*60, authenticated=True, encrypted=True,
                phase="streaming", virtual=False, held=0, buttons=0)
    return dict(data, **updates)


def surface(**updates):
    return dict(dict(refreshHz=60, seconds=12, fps=60, p95Ms=17, p99Ms=18, over50ms=0, ge1_5T=0), **updates)


def profile(variant):
    report = dict(variant=variant, ms=12001, frames=720, direct=720 if variant == "B" else 0,
                  overflow=False, other="not-for-report")
    for key in ("beforeDecode", "decode", "blit", "flip", "submit", "updateGap"):
        report[key] = dict(n=719 if key in ("beforeDecode", "updateGap") else 720, p50=1, p95=2,
                           p99=3, max=4, ge25=0, over50=0, other="not-for-report")
    return report


class StandardCompareTest(unittest.TestCase):
    def test_disjoint_workload_visits_nine_positions_and_preserves_fixed_wire(self):
        cells = []
        for n in range(126):
            tile = mac_fixture.motion_tile(n, True)
            self.assertEqual(len(tile), 16 + 256 * 192 * 4)
            x, y, w, h, encoding = struct.unpack(">HHHHi", tile[4:16])
            self.assertEqual((w, h, encoding), (256, 192, 0))
            self.assertLessEqual(x + w, 960)
            self.assertLessEqual(y + h, 600)
            cells.append((x, y))
        self.assertEqual(cells, cells[:9] * 14)
        for n, (x, y) in enumerate(cells[:9]):
            for xx, yy in cells[:n]:
                self.assertTrue(abs(xx - x) >= 256 or abs(yy - y) >= 192)
        self.assertEqual(mac_fixture.motion_tile(0, False),
                         mac_fixture.update(mac_fixture.raw(352, 204, 256, 192, (200, 120, 120))))
        with self.assertRaisesRegex(ValueError, "fixture changed"):
            compare.assess(motion(), motion(12, motionGrid=True), surface(), [10] * 12, 40, [20])
        row = compare.assess(motion(motionGrid=True), motion(12, motionGrid=True), surface(), [10] * 12, 40, [20])
        self.assertTrue(row["grid"])

    def test_high_refresh_requires_matching_fixture_display_and_budget(self):
        for rate in (90, 120, 144):
            start = motion(motionRate=rate, motionGe1_5T=0)
            end = motion(12, motionRate=rate, motionSent=12*rate, motionSlots=12*rate, motionGe1_5T=0)
            args = ([10]*12, 40, [20], rate)
            sf = surface(refreshHz=rate, fps=rate)
            self.assertEqual(compare.assess(start, end, sf, *args)["flags"], [])
            self.assertEqual(compare.assess(start, end, surface(), *args)["flags"], ["refresh"])
            delayed = dict(end, motionGe1_5T=1)
            self.assertEqual(compare.assess(start, delayed, sf, *args)["flags"], ["source-jitter"])
            with self.assertRaises(ValueError):
                compare.assess(start, motion(12), sf, *args)
            path = Mock()
            path.read_text.return_value = json.dumps(dict(loopbackOnly=True, size=[960, 600], sessions=[end]))
            self.assertEqual(compare.snapshot(path, rate), end)
            with self.assertRaises(ValueError):
                compare.snapshot(path)

    def test_schedule_and_direction_even_when_b_runs_first(self):
        order = compare.schedule(1226)
        self.assertIn(order, ("ABBABAAB", "BAABABBA"))
        self.assertEqual(order[:2], compare.schedule(1226, 1))
        a = dict(variant="A", surface=surface(), hostCpuPct=[10], flags=[])
        b = dict(variant="B", surface=surface(p99Ms=16), hostCpuPct=[11], flags=[])
        result = compare.summary([b, a, a, dict(b, surface=surface(p99Ms=26), hostCpuPct=[17])])
        self.assertEqual(result["cleanPairs"], 1)
        self.assertEqual(result["cleanMedianP99DeltaMs"], -2)
        self.assertEqual(result["allMedianP99DeltaMs"], 3)
        self.assertEqual(result["pairsBminusA"][1]["flags"], ["load-imbalance"])
        with self.assertRaises(ValueError):
            compare.summary([a, a])

    def test_rejects_stale_and_preserves_confounders(self):
        for end in (motion(), motion(12, motionId="changed"), motion(12, motionSlots=1),
                    motion(12, motionOver50ms=-1), motion(float("nan"))):
            with self.assertRaises(ValueError):
                compare.assess(motion(), end, surface(), [10]*12, 40, [20])
        end = motion(14, motionSlots=841, motionSlowSends=1, gestures=1)
        row = compare.assess(motion(), end, surface(refreshHz=None), [10]*12, 40, [45])
        self.assertEqual(row["source"]["skipped"], 1)
        self.assertEqual(row["flags"], ["source-window", "source-slots", "source-jitter",
                                        "refresh", "interaction", "host"])

    def test_live_loopback_and_approved_layer_only(self):
        path = Mock()
        for state in (motion(), motion(closed=True), motion(virtual=True), motion(motionRate=59),
                      motion(motionKeyEcho=True)):
            path.read_text.return_value = json.dumps(dict(loopbackOnly=True, size=[960, 600], sessions=[state]))
            if state == motion():
                self.assertEqual(compare.snapshot(path), state)
            else:
                with self.assertRaises(ValueError):
                    compare.snapshot(path)
        name = compare.DEBUG + "/top.qyvega.hu.MainActivity"
        window, blast = name + "#1", "SurfaceView[" + name + "](BLAST)#5"
        self.assertEqual(compare.active_layer("{" + window + " active}", compare.DEBUG), ("window", window))
        for listing in ("other." + window, window + "\n" + name + "#2", window + "\n{" + blast + "}"):
            with self.assertRaises(ValueError):
                compare.active_layer(listing, compare.DEBUG)

    def test_raw_requires_the_unique_guest_egl_buffer_descendant(self):
        package = "top.qyvega.hu.preview"
        name = package + "/top.qyvega.hu.MainActivity"
        base = "{" + name + "#12}\n{SurfaceView[" + name + "](BLAST)#13 parentId=14}\n"
        holder = "{9ab3c42 SurfaceView[" + name + "]#14 parentId=12}"
        raw = "{HuRaw#23 parentId=14}"
        child = "{bbq-wrapper#32 parentId=23 layerStack=0}"
        chain = base + child + "\n" + raw + "\n" + holder
        self.assertEqual(compare.active_layer(chain + "\n{bbq-wrapper#33 parentId=230}", package),
                         ("surface", "bbq-wrapper#32"))
        for listing in (chain.replace(holder, ""), chain.replace(raw, ""), chain.replace(child, ""),
                        chain.replace(" parentId=14}", "}"), chain.replace(" parentId=23 ", " "),
                        chain.replace("parentId=23 ", "parentId=230 "), chain.replace(package, compare.DEBUG),
                        chain + "\n" + raw, chain + "\n{HuRaw#24 parentId=14}",
                        chain + "\n{bbq-wrapper#33 parentId=23}", chain + "\n{bbq-wrapper#32 parentId=21}",
                        chain + "\n" + holder.replace("#14", "#15")):
            with self.subTest(listing=listing), self.assertRaises(ValueError):
                compare.active_layer(listing, package)

    @patch.object(compare.subprocess, "check_output")
    def test_rejects_physical_or_online_before_instrumentation(self, adb):
        with self.assertRaises(ValueError):
            compare.Emulator("device")
        adb.assert_not_called()
        dev = compare.Emulator("emulator-5554")
        adb.side_effect = ["0", "1", "disabled", "1", "enabled", "1"]
        for _ in range(3):
            with self.assertRaises(RuntimeError):
                dev.environment()
        self.assertFalse(any("instrument" in str(call) for call in adb.call_args_list))

    @patch.object(compare.subprocess, "check_output")
    def test_scoped_instrumentation_and_standalone_identity(self, adb):
        dev = compare.Emulator("emulator-5554")
        path = "package:/data/app/~~ABc==/top.qyvega.hu.debug-xyz==/base.apk"
        adb.side_effect = [path, "a"*64 + "  base.apk", path + "\n" + path, "OK (1 test)", "FAILURES!!!"]
        self.assertEqual(dev.digest(compare.DEBUG), "a"*64)
        with self.assertRaises(ValueError):
            dev.digest(compare.DEBUG)
        dev.instrument("A", 12)
        invocation = adb.call_args.args[0]
        self.assertEqual(invocation[:4], ["adb", "-s", "emulator-5554", "shell"])
        for flag in ("ViewerAndroidTest#encryptedDesktop", "huStandardSeconds 12", "huStandardProfile A",
                     "huStandardAuto true", compare.RUNNER):
            self.assertIn(flag, invocation[4])
        with self.assertRaises(RuntimeError):
            dev.instrument("B", 12)

    def test_failed_warmup_keeps_the_cause_instead_of_sampling_a_closed_window(self):
        dev = compare.Emulator("emulator-5554")
        args = Namespace(instrument_profile=True, seconds=12)
        with patch.object(compare, "wait_ready", return_value=motion()), \
                patch.object(compare, "cpu_samples"), patch.object(compare, "ThreadPoolExecutor") as pool, \
                patch.object(dev, "shell", return_value="WebView profile modules unavailable /private") as shell:
            future = pool.return_value.__enter__.return_value.submit.return_value
            future.done.return_value = True
            future.result.side_effect = lambda: dev.instrument("B", 12)
            with self.assertRaisesRegex(RuntimeError, "^WebView profile modules unavailable$"):
                compare.collect(args, dev, "B", compare.DEBUG, set(), {})
            shell.assert_called_once()
            self.assertNotIn("SurfaceFlinger", shell.call_args.args)

    def test_stage_counts_and_privacy(self):
        for updates in (dict(overflow=True), dict(direct=0), dict(frames=719), dict(ms=float("inf"))):
            with self.assertRaises(ValueError):
                compare.stages(dict(profile("B"), **updates), "B")
        self.assertNotIn("not-for-report", json.dumps(compare.stages(profile("A"), "A")))

    def test_slow_send_does_not_change_timing_tape(self):
        session = mac_fixture.Session(None, None, Mock())
        session.send = Mock()
        tape = {}
        # Two scheduled packets one second apart. Only one takes >= half a frame.
        clock = Mock(perf_counter=Mock(side_effect=[0, 0, .009, 1, 1.001, EOFError]),
                     perf_counter_ns=Mock(side_effect=[0, 1_000_000_000]))
        with patch.object(mac_fixture, "time", clock), patch.object(mac_fixture, "raw", return_value=b""), \
                self.assertRaises(EOFError):
            session.motion(60, timing=tape)
        self.assertEqual(session.stats["motionRate"], 60)
        self.assertEqual(session.stats["motionSlowSends"], 1)
        self.assertEqual(session.stats["motionGe25ms"], 1)
        self.assertEqual(session.stats["motionOver50ms"], 1)
        self.assertEqual(tape["tape"], [(0, 0, 9000000), (60, 1000000000, 1001000000)])

    def test_cpu_counter_uses_elapsed_total(self):
        load = []
        stop = Mock(wait=Mock(side_effect=[False, False, True]))
        with patch.object(compare, "host_times", side_effect=[(0, 100), (80, 200), (170, 400)]):
            compare.cpu_samples(stop, load)
        self.assertEqual(load, [20, 55])

    def test_short_automatic_pair(self):
        done, ready = threading.Event(), threading.Event()
        dev = Mock()
        dev.environment.return_value = {"api":35}
        dev.digest.return_value = "a"*64
        dev.shell.side_effect = lambda *args: compare.RUNNER if args[0] == "pm" else \
            compare.DEBUG + "/top.qyvega.hu.MainActivity#123"
        dev.profile.side_effect = lambda: profile(dev.variant) if done.is_set() else {"armed":dev.variant}

        def instrument(variant, seconds):
            self.assertEqual(seconds, 12)
            dev.variant = variant
            dev.calls = 0
            done.clear()
            ready.set()
            self.assertTrue(done.wait(2))

        def snapshot(path, fps=60):
            self.assertEqual(fps, 60)
            self.assertTrue(ready.wait(2))
            dev.calls += 1
            if dev.calls == 3:
                ready.clear()
                done.set()
            return motion(12 if dev.calls == 3 else 0, motionId="run-tag" + dev.variant)

        def cpu(stop, load, limit=None):
            load.extend([15] * (limit or 12))

        dev.instrument.side_effect = instrument
        with tempfile.TemporaryDirectory() as temp, patch.object(compare, "Emulator", return_value=dev), \
                patch.object(compare, "snapshot", side_effect=snapshot), patch.object(compare, "cpu_samples", cpu), \
                patch.object(compare.surface_rate, "measure", return_value=surface()), patch("builtins.print"):
            report, output = Path(temp)/"motion.json", Path(temp)/"result.json"
            report.write_text(json.dumps(dict(loopbackOnly=True, size=[960,600], sessions=[])), encoding="utf-8")
            args = Namespace(report=report, output=output, seed=1226, pairs=1, seconds=12, ceiling=40,
                             a=compare.DEBUG, b=compare.DEBUG, serial="emulator-5554",
                             same_apk=True, instrument_profile=True)
            compare.run(args)
            text = output.read_text(encoding="utf-8")
            self.assertEqual(json.loads(text)["comparison"]["cleanPairs"], 1)
            self.assertEqual(dev.instrument.call_count, 2)
            for item in ("run-tag", "not-for-report", "emulator-5554", "MainActivity", "#123"):
                self.assertNotIn(item, text)
            with self.assertRaises(FileExistsError):
                compare.run(args)


if __name__ == "__main__":
    unittest.main()
