import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

if __package__:
    from . import test_lan_summary as lan
    from . import variant_summary as summary
else:
    import test_lan_summary as lan
    import variant_summary as summary


def interrupted(directory):
    variants = summary.variants
    schedule = variants.hp_compare.standard.schedule(1226, 1)
    trials = []
    names = {"A": "baseline", "B": "parallel"}
    for n, kind in enumerate(schedule, 1):
        report = dict(
            lan.sample(), synthetic=True, variant=names[kind], fixtureStats={}
        )
        raw = json.dumps(report).encode()
        (directory / f"run-{n}.json").write_bytes(raw)
        row = summary.schema.row(raw, n)
        row.update(
            flags=variants.assess(row, {}, 120),
            peakAudioSendGapUs=None,
            peakFrameSendGapUs=None,
            variantId=kind,
        )
        trials.append(row)
    data = {
        "synthetic": True,
        "complete": True,
        "rows": trials,
        "seed": 1226,
        "order": schedule,
        "a": names["A"],
        "b": names["B"],
        "mode": "hevc",
        "size": "3840x2160",
        "seconds": 45,
        "refreshHz": 120,
        "sourceSha256": "f" * 64,
        "pairsBminusA": [
            variants.pair(*sorted(trials, key=lambda row: row["variantId"]))
        ],
        "allPairsComparable": False,
    }
    (directory / "summary.json").write_text(json.dumps(data), encoding="utf-8")
    return data


class VariantSummary(TestCase):
    def test_reports_both_failed_samples_and_omits_layer_name(self):
        with TemporaryDirectory() as work:
            directory = Path(work)
            interrupted(directory)
            rows = list(summary.replay(directory, 1))
            self.assertEqual(len(rows), 2)
            self.assertNotIn("private", repr(rows))
            for row in rows:
                self.assertEqual(row["comparable"], 0)
                self.assertIn("session", row["pairFlags"])
                self.assertIsNone(row["surface_fps"])

    def test_rejects_new_pair_status_and_replaced_files(self):
        with TemporaryDirectory() as work:
            directory = Path(work)
            data = interrupted(directory)
            data["allPairsComparable"] = True
            (directory / "summary.json").write_text(json.dumps(data), encoding="utf-8")
            with self.assertRaises(summary.schema.probe.ProbeError):
                list(summary.replay(directory, 1))
            interrupted(directory)
            (directory / "run-2.json").write_bytes(
                (directory / "run-1.json").read_bytes()
            )
            with self.assertRaises(summary.schema.probe.ProbeError):
                list(summary.replay(directory, 1))
