"""Exercise HP pairing, source checks and measurement boundaries without ADB."""

import json
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

if __package__:
    from . import hp_compare as hp
    from . import test_tablet
else:
    import hp_compare as hp
    import test_tablet


def trial():
    example = test_tablet.MediaWindowsTest()
    raw = json.dumps(example.report(2))
    (app,) = hp.tablet.android_samples(raw, 2, 1, windows=2)
    app.update(reofferGeneration=0, assemblyStalls=0, invalidWindows=0)
    app["resources"].update(codecErrors=0, trackErrors=0)
    for w in app["windows"]:
        w.update(
            width=3840,
            height=2160,
            stripes=1,
            renderer="SurfaceView",
            underrunsDelta=0,
            audioFramesHz=100,
            referenceOnlyDelta=0,
        )
        w["surface"] = {
            "valid": True,
            "layer": "surfaceview-blast",
            "refreshHz": 120.0,
            "fps": 59.9,
            "medianMs": 16.7,
            "p95Ms": 18,
            "p99Ms": 19,
            "over50ms": 0,
        }
    peer = example.peer()
    peer.update(
        requestedStripes=[1], width=3840, height=2160, stripes=1, peakFrameSendGapUs=16670, peakAudioSendGapUs=10002
    )
    measures = {name: {"median": 12.5, "max": 32.1, "n": 8} for name in hp.RESOURCES}
    return {
        "sessions": [{"index": 1, "fixture": peer, "android": app}],
        "resourceRuns": [{"partial": False, "measures": measures}],
        "freshProcess": True,
        "requestedCycles": 1,
        "complete": True,
        "functionalPassed": True,
        "performancePassed": True,
        "passed": True,
        "performanceLimits": dict(hp.LIMITS),
        "vmUdpRcvbufErrorsDelta": 0,
    }


def flags(report):
    return hp.assess(report, "3840x2160", 2, 120)


class Comparison(TestCase):
    def test_every_window_and_original_requirements_remain_mandatory(self):
        report = trial()
        self.assertEqual(flags(report), [])
        self.assertIn("raster", hp.assess(report, "1920x1080", 2, 120))
        self.assertIn("refresh", hp.assess(report, "3840x2160", 2, 60))
        self.assertIn("audit", hp.assess(report, "3840x2160", 3, 120))
        for index in (0, 1):
            for metric, value, flag in (
                ("width", 1920, "raster"),
                ("commitsHz", 57.9, "performance"),
                ("underrunsDelta", 1, "audio-underruns"),
                ("renderer", "TextureView", "producer"),
                ("audioFramesHz", None, "missing-window-metric"),
            ):
                report = trial()
                report["sessions"][0]["android"]["windows"][index][metric] = value
                self.assertIn(flag, flags(report))
            for metric, value in (("fps", 54.99), ("over50ms", 1), ("valid", False)):
                report = trial()
                report["sessions"][0]["android"]["windows"][index]["surface"][metric] = value
                self.assertIn("performance", flags(report))

    def test_diagnostic_bursts_require_actual_groups_and_do_not_pass_as_stock(self):
        report = trial()
        source = report["sessions"][0]["fixture"]
        source.update(videoBurstUs=8000, videoBurstGroups=3000, frames=500)
        self.assertIn("source-burst", flags(report))
        self.assertEqual(hp.assess(report, "3840x2160", 2, 120, 8000), [])
        source["videoBurstGroups"] = 500
        self.assertIn("source-burst", hp.assess(report, "3840x2160", 2, 120, 8000))
        del source["videoBurstGroups"]
        self.assertIn("source-burst", hp.assess(report, "3840x2160", 2, 120, 8000))

    def test_dirty_host_or_missing_resource_cannot_pass(self):
        report = trial()
        report["performanceLimits"]["minSurfaceHz"] = 40
        report["sessions"][0]["fixture"]["peakAudioSendGapUs"] = 25000
        report["resourceRuns"][0]["measures"]["hostCpuPct"]["max"] = 40.01
        del report["resourceRuns"][0]["measures"]["hostGpuPct"]
        self.assertCountEqual(flags(report), ("performance", "source-jitter", "resources", "host-cpu"))
        report = trial()
        report["resourceRuns"][0]["partial"] = True
        report["sessions"][0]["android"]["resources"]["finalUnderruns"] = 1
        self.assertCountEqual(flags(report), ("resources", "decoder-or-audio"))
        self.assertIn("session-count", flags({"sessions": []}))

    def test_never_compute_differences_for_invalid_or_unbalanced_pairs(self):
        a = {"variant": "A", "flags": [], "report": trial()}
        b = {"variant": "B", "flags": [], "report": trial()}
        b["report"]["sessions"][0]["android"]["windows"][1]["surface"]["p99Ms"] = 17.0
        result = hp.paired([b, a, a, b])
        self.assertEqual(result[0]["windows"], result[1]["windows"])
        self.assertEqual(result[0]["windows"][1]["surface"]["p99Ms"], -2.0)
        b["report"]["resourceRuns"][0]["measures"]["hostCpuPct"]["median"] += 5.1
        self.assertEqual(hp.paired([a, b]), [{"firstRun": 1, "flags": ["load-imbalance"]}])
        a["flags"].append("host-cpu")
        self.assertNotIn("windows", hp.paired([b, a])[0])
        with self.assertRaises(ValueError):
            hp.paired([a, a])

    def test_recheck_installed_inputs_and_keep_bad_trial(self):
        with tempfile.TemporaryDirectory() as folder:
            args = SimpleNamespace(
                output=Path(folder) / "run.json", seed=1226, pairs=1, size="3840x2160", windows=2, refresh=120
            )
            failed = trial()
            failed["passed"] = False
            with (
                patch.object(hp, "environment", side_effect=({"digest": 1}, {"digest": 1}, {"digest": 2})),
                patch.object(hp, "measure", return_value=failed),
                self.assertRaisesRegex(ValueError, "environment changed"),
            ):
                hp.run(args)
            record = json.loads(args.output.read_text())
            self.assertEqual(len(record["rows"]), 1)
            self.assertFalse(record["complete"])
            self.assertEqual(record["rows"][0]["flags"], ["performance"])

    def test_audited_size_is_distinct_from_the_original_request(self):
        self.assertEqual(hp.CLIENT_REQUEST, "1920x1080")
        self.assertEqual(hp.fixture("1920x1080").name, "media-full.bin")
        self.assertEqual(hp.fixture("3840x2160").name, "media-full-3840x2160.bin")
        with self.assertRaises(ValueError):
            hp.fixture("../elsewhere")
