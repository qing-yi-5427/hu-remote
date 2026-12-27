"""Synthetic layer names and timestamps only. No ADB, shell or network."""
import json
import threading
import unittest

if __package__:
    from . import hp_surface as hp, tablet
else:
    import hp_surface as hp
    import tablet


ACTIVITY = "top.qyvega.hu.debug/top.qyvega.hu.MainActivity"
MAIN = ACTIVITY + "#123"
BLAST = "SurfaceView[" + ACTIVITY + "](BLAST)#456"
START = 8_345_000_000_000_001
STEP = 20_000_000


def window(renderer="SurfaceView", start=START, cycle=1):
    return dict(cycle=cycle, sampleValid=True, sampleVisible=True, rendererConfirmed=True, renderer=renderer,
                sampleStartNs=start, sampleEndNs=start + 5 * hp.SECOND, sampleMs=5010)


def add(sampler, name, first, last, step=STEP, ambiguous=False):
    rows = "\n".join(f"0 {START + i * step} 0" for i in range(first, last + 1))
    sampler.observe(name, f"{step}\n" + rows, ambiguous)


def pair():
    generation = dict(hpGeneration=1, sinkGeneration=1, reofferGeneration=0, audioGeneration=1,
                      videoChanges=0, audioChanges=0, failed=[])
    first = dict(window(), window=1, elapsedPollMs=7000, **generation)
    second = dict(window(start=first["sampleEndNs"] + 10_000_000), window=2,
                  sampleStartMs=7000, elapsedPollMs=12010, **generation)
    return first, second


class HpSurfaceTest(unittest.TestCase):
    def setUp(self):
        self.sampler = hp.SurfaceSampler(None)

    def test_layer_selection_is_exact(self):
        listing = "\n".join(["Layer{" + MAIN + "}", "Layer{" + BLAST + " z=0}",
                             "Background for " + BLAST, MAIN.replace(".debug", ".other"),
                             MAIN.replace("MainActivity", "Dialog"), MAIN + "-other"])
        self.assertEqual(hp.layers(listing), [MAIN, BLAST])
        self.assertEqual(hp.layers(MAIN + "\r\n" + BLAST + "\r\n"), [MAIN, BLAST])

    def test_tablet_vri_and_hashed_blast_names_keep_their_exact_query_names(self):
        direct = "abc1234 " + BLAST
        main = "VRI-" + MAIN
        names = [direct, main, "Background for " + direct, "a12bc34 " + MAIN,
                 "Bounds for - " + MAIN, "VRI-" + MAIN.replace(".debug", ".preview")]
        listing = "\n".join("RequestedLayerState{" + name + " parentId=42}" for name in names)
        self.assertEqual(hp.layers(listing), [direct, main])
        add(self.sampler, direct, 0, 250)
        add(self.sampler, main, 0, 125, 40_000_000)
        self.assertEqual(self.sampler.result(window())["fps"], 50)
        self.assertEqual(self.sampler.result(window("TextureView"))["fps"], 25)

    def test_vanished_layer_does_not_hide_replacement_or_leak_the_sampler(self):
        done = threading.Event()
        commands = []
        def shell(command):
            commands.append(command)
            if "--list" in command:
                return MAIN + "\n" + BLAST + "\nunrelated"
            if MAIN in command:
                raise TimeoutError("private")
            done.set()
            return "16666667\n0 42 0"
        with hp.SurfaceSampler(shell) as sampler:
            self.assertTrue(done.wait(1))
        self.assertFalse(sampler.worker.is_alive())
        self.assertIn(BLAST, sampler.history)
        self.assertTrue(all("unrelated" not in command for command in commands))

    def test_window_crop_deduplication_and_different_renderers(self):
        for i in range(-10, 231, 50):
            add(self.sampler, BLAST, i, i + 100)
        add(self.sampler, MAIN, -2, 127, 40_000_000)
        for renderer, kind, fps in [("SurfaceView", "surfaceview-blast", 50),
                                    ("TextureView", "main-window", 25),
                                    ("OpenGL ES · TextureView", "main-window", 25)]:
            result = self.sampler.result(window(renderer))
            self.assertTrue(result["valid"])
            self.assertEqual((result["layer"], result["fps"]), (kind, fps))
            self.assertEqual(result["presentations"], 5 * fps + 1)
            self.assertEqual(result["startGapMs"], 0)
            self.assertEqual(result["endGapMs"], 0)

    def test_motionless_predecessor_is_excluded_but_two_moving_layers_are_ambiguous(self):
        add(self.sampler, BLAST, 0, 250)
        add(self.sampler, BLAST + "1", -50, 2)
        self.assertTrue(self.sampler.result(window())["valid"])
        add(self.sampler, BLAST + "2", 0, 250)
        self.assertEqual(self.sampler.result(window()), hp.invalid("ambiguous-layer"))

    def test_duplicate_name_or_disjoint_history_is_invalid(self):
        add(self.sampler, MAIN, 0, 250, ambiguous=True)
        self.assertEqual(self.sampler.result(window("TextureView")), hp.invalid("ambiguous-layer"))
        add(self.sampler, BLAST, 0, 110)
        add(self.sampler, BLAST, 111, 250)
        self.assertEqual(self.sampler.result(window()), hp.invalid("history-gap"))

    def test_no_fallback_to_other_layer_or_extrapolation(self):
        add(self.sampler, MAIN, 0, 250)
        self.assertEqual(self.sampler.result(window()), hp.invalid("no-layer-data"))
        add(self.sampler, BLAST, 100, 250)
        self.assertEqual(self.sampler.result(window()), hp.invalid("insufficient-coverage"))
        for changes in [dict(sampleVisible=False), dict(rendererConfirmed=False), dict(sampleValid=False),
                        dict(error="private"), dict(sampleStartNs=None), dict(sampleMs=1000),
                        dict(sampleEndNs=START + hp.SECOND)]:
            result = self.sampler.result(dict(window("TextureView"), **changes))
            self.assertFalse(result["valid"])
            self.assertNotIn("fps", result)

    def test_multi_cycle_alignment_and_export_privacy(self):
        add(self.sampler, BLAST, 0, 250)
        add(self.sampler, MAIN, 250, 375, 40_000_000)
        samples = [window(), window("TextureView", START + 10 * hp.SECOND, 2)]
        raw = json.dumps(dict(runNumber=7, cycles=samples))
        measured = tablet.android_samples(raw, 7, 2, self.sampler)
        self.assertEqual([s["surface"]["fps"] for s in measured], [50, 25])
        self.assertNotIn("surface", tablet.android_samples(raw, 7, 2)[0])
        for secret in ("sampleStartNs", "sampleEndNs", str(START), ACTIVITY, "BLAST)#"):
            self.assertNotIn(secret, json.dumps(measured))

    def test_historical_timestamps_do_not_take_refresh_period_from_future_reads(self):
        add(self.sampler, BLAST, 0, 250)
        self.sampler.observe(BLAST, f"8333333\n0 {START + 250 * STEP} 0")
        self.assertEqual(self.sampler.result(window())["refreshHz"], 50)

    def test_one_long_interval_crossing_windows_is_counted_only_once(self):
        first, second = pair()
        stamps = list(range(249)) + list(range(253, 501))  # 100 ms across the boundary.
        self.sampler.observe(BLAST, "20000000\n" + "\n".join(f"0 {START+i*STEP} 0" for i in stamps))
        raw = json.dumps(dict(second, windows=[first, second], runNumber=7))
        sample, = tablet.android_samples(raw, 7, 1, self.sampler, 2)
        a, b = (w["surface"] for w in sample["windows"])
        self.assertEqual((a["over50ms"], b["over50ms"]), (0, 1))
        self.assertEqual((b["boundaryIntervals"], b["maxMs"]), (1, 100))
        self.assertEqual(b, sample["surface"])
        self.assertEqual(a["intervals"] + b["intervals"], len(stamps) - 1)
        self.assertNotIn(BLAST, json.dumps(sample))
        self.assertNotIn(str(START), json.dumps(sample))
        # Re-run with the same reader, but no predecessor in this session.
        self.assertEqual(self.sampler.result(second)["over50ms"], 0)

    def test_exact_50ms_boundary_is_not_over_50ms(self):
        first, second = pair()
        for gap, count in ((50_000_000, 0), (50_000_001, 1)):
            sampler = hp.SurfaceSampler(None)
            times = [START+i*STEP for i in range(249)]
            times += [times[-1]+gap]
            times += [START+i*STEP for i in range(252, 501)]
            sampler.observe(BLAST, "20000000\n" + "\n".join(f"0 {t} 0" for t in times))
            summary = sampler.result(second, first)
            self.assertEqual((summary["boundaryIntervals"], summary["over50ms"]), (1, count))

    def test_preserves_all_pictures_during_a_slow_poll_and_checks_the_limit(self):
        first, second = pair()
        second.update(sampleStartNs=first["sampleEndNs"] + 125_000_000)
        add(self.sampler, BLAST, 0, 500)
        summary = self.sampler.result(second, first)
        self.assertEqual((summary["boundaryIntervals"], summary["over50ms"]), (7, 0))
        self.assertEqual((summary["fps"], summary["maxMs"]), (50, 20))

    def test_no_bridging_across_unrelated_or_unverified_windows(self):
        first, second = pair()
        add(self.sampler, BLAST, 0, 500)
        for changes in (dict(cycle=2), dict(window=3), dict(failed=["rejected"]), dict(sampleStartMs=7001),
                        dict(hpGeneration=2), dict(reofferGeneration=1), dict(sinkGeneration=2),
                        dict(audioGeneration=2), dict(videoChanges=1), dict(audioChanges=1)):
            self.assertNotIn("boundaryIntervals", self.sampler.result(dict(second, **changes), first))
        del first["videoChanges"]
        self.assertNotIn("boundaryIntervals", self.sampler.result(second, first))

    def test_no_bridging_across_layer_change_or_missing_snapshot_overlap(self):
        first, second = pair()
        for other in (BLAST, BLAST + "1"):
            sampler = hp.SurfaceSampler(None)
            add(sampler, BLAST, 0, 248)
            add(sampler, other, 253, 500)
            result = sampler.result(second, first)
            self.assertTrue(result["valid"])
            self.assertNotIn("boundaryIntervals", result)
            self.assertEqual(result["over50ms"], 0)


if __name__ == "__main__":
    unittest.main()
