"""Validate the diagnostic checker against the original handler and deliberate changes."""

import copy
import unittest

from diagnostics_report import inspect_data, reference


class Reports(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.baseline = reference()

    def session(self, hp=True):
        sample = copy.deepcopy(self.baseline["hp" if hp else "standard"])
        sample.update(awake="off", time="2026-12-28T15:25:23.007Z", viewOnly=hp)
        if not hp:
            sample.update(rfb={"decodedUpdates": 93})
            return sample
        sample.update(commitIntervalP50Ms=16.2, commitIntervalP99Ms=18.3)
        sample.update(commits=50, paintedRefreshes=None, droppedStripes=None)
        sample["audio"]["playback"]["skewMs"] = -87.22
        net = sample["network"]
        net["audio"].update(lost=0, missing=0)
        net["video"] = [dict(net["video"][0], index=n, lost=0, missing=0) for n in range(4)]
        return sample

    def test_real_export_handler_fields(self):
        self.assertEqual(self.baseline["hp"]["inputWaits"], 3)
        self.assertEqual(self.baseline["hp"]["network"]["video"][0]["lost"], 1)
        self.assertFalse(inspect_data(self.session(), self.baseline, "hevc"))
        self.assertFalse(inspect_data(self.session(False), self.baseline, "virtual"))

    def test_hidden_missing_fields_and_identifying_data_are_errors(self):
        for field in (
            "inputWaits",
            "guardedWaits",
            "assemblyStalls",
            "queueMs",
            "pipeline",
            "network",
        ):
            obj = self.session()
            del obj[field]
            self.assertTrue(inspect_data(obj, self.baseline, "hevc"), field)
        for field in ("avatar", "ssrc", "address", "clipboard", "username", "inputSource"):
            obj = self.session()
            obj["transport"] = {field: "hidden"}
            self.assertTrue(inspect_data(obj, self.baseline, "hevc"), field)

    def test_incomplete_displays_and_wrong_streams_fail(self):
        obj = self.session()
        obj["network"]["video"][3]["index"] = 0
        obj["network"]["video"][2]["lost"] = 1
        obj["commitIntervalP50Ms"] = 500
        obj["audio"]["playback"]["skewMs"] = None
        self.assertGreaterEqual(len(inspect_data(obj, self.baseline, "hevc")), 4)
        del obj["network"]["audio"]["jitterMs"]
        self.assertTrue(any("jitterMs" in e for e in inspect_data(obj, self.baseline, "hevc")))
