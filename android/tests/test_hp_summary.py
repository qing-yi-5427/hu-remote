"""The redacted CSV must not promote a partial or mislabelled pair."""

import json
import unittest

if __package__:
    from . import hp_summary as summary
    from . import test_hp_compare
else:
    import hp_summary as summary
    import test_hp_compare


def sample():
    order = summary.hp.standard.schedule(1226, 1)
    rows = [
        {"variant": kind, "report": test_hp_compare.trial(), "flags": []}
        for kind in order
    ]
    return {
        "complete": True,
        "order": order,
        "seed": 1226,
        "windows": 2,
        "fixture": "3840x2160",
        "requested": "1920x1080",
        "refreshHz": 120,
        "rows": rows,
        "environment": {
            "mediaSha256": "f" * 64,
            "senderSha256": "e" * 64,
            "apkSha256": {
                label: {"app": label.lower() * 64, "test": ("1" if label == "A" else "2") * 64} for label in "AB"
            },
        },
        "pairsBminusA": summary.hp.paired(rows),
        "allPairsComparable": True,
    }


def read(record):
    return list(summary.rows(json.dumps(record).encode()))


class HpSummary(unittest.TestCase):
    def test_independent_source_panel_and_clock_are_checked_before_export(self):
        record = sample()
        self.assertNotIn("sourceHz", read(record)[0])
        record["sourceHz"] = 90
        for row in record["rows"]:
            row["report"] = test_hp_compare.fast_trial(90)
        record["pairsBminusA"] = summary.hp.paired(record["rows"])
        window = read(record)[0]
        self.assertEqual(window["targetHz"], 120)
        self.assertEqual(window["sourceHz"], 90)
        self.assertEqual(window["source_videoHz"], 90)
        self.assertEqual(window["source_videoClockHz"], 90_000)
        for hz in (60, 120, 144, 59.9, None):
            with self.assertRaises(summary.schema.probe.ProbeError):
                read(dict(record, sourceHz=hz))
        record["videoBurstUs"] = 11112
        with self.assertRaises(summary.schema.probe.ProbeError):
            read(record)

    def test_single_apk_panel_experiment_cannot_be_exported_as_a_release_pair(self):
        record = sample()
        record.update(scope=summary.hp.PANEL_TRIAL, sourceHz=60)
        record["environment"]["api"] = 35
        apks = record["environment"]["apkSha256"]
        apks["A"] = apks["B"]
        for row in record["rows"]:
            row["report"] = test_hp_compare.rated_trial(row["variant"] == "B")
        record["pairsBminusA"] = summary.hp.paired(record["rows"])
        windows = read(record)
        self.assertEqual({p["scope"] for p in windows}, {"native-panel-vote"})
        self.assertEqual({p["android_surfaceVoteMilliHz"] for p in windows}, {60_000, 120_000})
        self.assertEqual({p["android_panelVote"] for p in windows}, {0, 1})
        for scope in (None, "unknown", summary.hp.LEGACY_NATIVE):
            with self.assertRaises(summary.schema.probe.ProbeError):
                read(dict(record, scope=scope))
        del record["scope"]
        with self.assertRaises(summary.schema.probe.ProbeError):
            read(record)

    def test_every_window_is_reported_and_local_strings_are_absent(self):
        record = sample()
        record["environment"]["localLog"] = "private"
        record["rows"][0]["report"]["sessions"][0]["fixture"]["address"] = "private"
        rows = read(record)
        self.assertEqual(len(rows), 4)
        self.assertEqual([row["window"] for row in rows], [1, 2, 1, 2])
        self.assertEqual(rows[-1]["surface_p95Ms"], 18)
        self.assertNotIn("private", str(rows))

    def test_missing_window_is_preserved_and_blocks_both_trials(self):
        record = sample()
        first = record["rows"][0]
        first["report"]["sessions"][0]["android"]["windows"].pop()
        first["flags"] = test_hp_compare.flags(first["report"])
        record.update(
            pairsBminusA=summary.hp.paired(record["rows"]), allPairsComparable=False
        )
        rows = read(record)
        self.assertEqual([row["observed"] for row in rows], [1, 0, 1, 1])
        self.assertTrue(
            all(row["pairFlags"] and row["comparable"] == 0 for row in rows)
        )

    def test_refuse_renamed_trials_and_tampered_flags(self):
        for path in ("variant", "flags", "pairs", "order", "hash"):
            record = sample()
            if path == "variant":
                record["rows"][0]["variant"] = "=x"
            elif path == "flags":
                record["rows"][1]["flags"].append("=private")
            elif path == "pairs":
                record["pairsBminusA"] = []
            elif path == "order":
                record["order"] = record["order"][::-1]
            else:
                record["environment"]["senderSha256"] = "private"
            with self.assertRaises(summary.schema.probe.ProbeError):
                read(record)
