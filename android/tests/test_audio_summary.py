"""Audit exported timing pairs without opening an emulator."""

import json
import unittest

if __package__:
    from . import audio_summary as summary, test_audio_compare
else:
    import audio_summary as summary
    import test_audio_compare


def sample():
    order = summary.audio.hp.standard.schedule(1226, 1)
    runs = [test_audio_compare.row(variant) for variant in order]
    return dict(
        scope="emulator-native-audio", complete=True, order=order,
        rows=runs, seed=1226, size="3840x2160", refreshHz=120, windows=2,
        startMs={"A": 100, "B": 40},
        environment=dict.fromkeys(("nativeApk", "instrumentation", "media", "sender"), "f" * 64),
        pairsBminusA=summary.audio.paired(runs), allPairsComparable=True,
    )


def read(record):
    return list(summary.rows(json.dumps(record).encode()))


class AudioSummary(unittest.TestCase):
    def test_keep_negative_offset_and_hide_paths(self):
        record = sample()
        record["environment"]["path"] = "private"
        record["rows"][0]["report"]["sessions"][0]["android"]["device"] = "private"
        rows = read(record)
        self.assertEqual([r["window"] for r in rows], [1, 2, 1, 2])
        self.assertEqual({r["avSignedP50Ms"] for r in rows}, {-100, -40})
        self.assertTrue(all(r["comparable"] for r in rows))
        self.assertNotIn("private", str(rows))

    def test_reject_new_threshold_or_edited_gates(self):
        for field, value in (("startMs", {"A": 100, "B": 30}), ("allPairsComparable", False)):
            with self.subTest(field=field), self.assertRaises(summary.schema.probe.ProbeError):
                read(dict(sample(), **{field: value}))
        changed = sample()
        changed["rows"][0]["flags"].append("ignored")
        with self.assertRaises(summary.schema.probe.ProbeError):
            read(changed)

    def test_preserve_missing_window_and_block_incomplete_pairs(self):
        record = sample()
        first = record["rows"][0]
        first["report"]["sessions"][0]["android"]["windows"].pop()
        first["flags"] = summary.audio.assess(
            first["report"], record["startMs"][first["variant"]], "3840x2160", 2, 120,
        )
        record.update(pairsBminusA=summary.audio.paired(record["rows"]), allPairsComparable=False)
        rows = read(record)
        self.assertEqual(len(rows), 4)
        self.assertEqual(rows[1]["observed"], 0)
        self.assertIsNone(rows[1]["avSignedP50Ms"])
        self.assertTrue(all(not row["comparable"] for row in rows))
