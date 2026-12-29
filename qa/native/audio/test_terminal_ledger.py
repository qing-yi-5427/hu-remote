import copy
import unittest
from collections import defaultdict

from drift import analyze as drift
from sources import evidence, worker_evidence
from terminal_ledger import compare_snapshot, inspect
from test_drift import run_samples

PREFIX = [{"revision": 1}]


def report(n=10, queue=960):
    played = n * 480 - queue
    rendered = played + 480
    t = {
        "version": 1, "active": True, "device_starts": 1, "errors": 0,
        "decoded": n, "decode_errors": 0, "unavailable": 0, "concealed": 0,
        "rendered": rendered, "silent": rendered,
        "admission": {
            "revision": 1, "generation": 1, "accepted": n, "rejected": 0,
            "queue_drops": 0, "cancelled": 0, "pending": 0,
        },
        "worker": {"revision": 1, "generation": 1, "dispatched": n, "cancelled": 0, "pending": 0},
        "pcm": {
            "written": n * 480, "played": played, "queued": queue,
            "dropped": 0, "cleared": 0, "underflows": 0,
        },
    }
    return defaultdict(int, {
        "complete": True, "authorized_audio": n, "played": played, "rendered": rendered,
        "clocks": defaultdict(int, {"continuous": True, "single_revision": True}),
        "starts": 1, "underflows": 0, "triggers": 0, "waits": 3, "rescued": 3, "terminal": t,
    })


class ClosingLedger(unittest.TestCase):
    def test_source_and_device_must_agree_with_the_independent_clock_integral(self):
        data = report(320)
        t = data["terminal"]
        t["pcm"]["played"] += 1
        t["pcm"]["queued"] -= 1
        t["trim"] = {"extra": 1, "phase": 500, "integral": 48_000_500,
                     "active_frames": 96001, "peak_millihz": 500, "rate_millihz": 0,
                     "minimum": 1700, "stopped": False}
        self.assertTrue(inspect(data, PREFIX)["closed_muted_ledger"])
        for key, value in [("extra", 0), ("phase", 499), ("minimum", 1640), ("integral", 0)]:
            bad = copy.deepcopy(data)
            bad["terminal"]["trim"][key] = value
            with self.assertRaises(ValueError):
                inspect(bad, PREFIX)

        t["trim"].update(phase=300, retired_phase=200, relearns=1)
        interrupted = inspect(data, PREFIX)
        self.assertIn("trim_interrupted", interrupted["unverified"])
        self.assertFalse(interrupted["closed_muted_ledger"])
        t["trim"]["relearns"] = 0
        with self.assertRaises(ValueError):
            inspect(data, PREFIX)

    def test_old_log_and_incomplete_worker_are_not_interchangeable(self):
        data = report()
        self.assertTrue(inspect(data, PREFIX)["closed_muted_ledger"])
        data["terminal"] = None
        with self.assertRaises(ValueError):
            inspect(data, PREFIX)
        del data["terminal"]
        self.assertIsNone(inspect(data, PREFIX))
        with self.assertRaises(ValueError):
            worker_evidence({}, {"summary": data})
        with self.assertRaises(ValueError):
            inspect({**report(), "complete": False}, PREFIX)

    def test_unknown_payload_is_not_exported_and_cancelled_input_must_balance(self):
        data = report()
        t = data["terminal"]
        for section in (t, t["worker"], t["admission"], t["pcm"]):
            section["extra"] = "excluded"
        t["admission"].update(accepted=21, queue_drops=1, pending=2, cancelled=3)
        t["worker"].update(pending=1, cancelled=4)
        verified = inspect(data, PREFIX)
        self.assertNotIn("excluded", str(verified))
        self.assertEqual(verified["pending_at_close"], 3)
        self.assertEqual(verified["cancelled_before_close"], 7)
        self.assertFalse(verified["closed_muted_ledger"])
        t["worker"]["dispatched"] += 1
        with self.assertRaisesRegex(ValueError, "packet"):
            inspect(data, PREFIX)

    def test_epoch_mismatch_and_cleared_reserve_stay_visible(self):
        data = report()
        t = data["terminal"]
        t["admission"].update(generation=2, revision=2)
        t["pcm"].update(queued=480, cleared=480)
        self.assertEqual(inspect(data, PREFIX)["unverified"], ["epoch_changed", "discarded_pcm"])
        t["admission"]["accepted"] += 1
        t["worker"]["pending"] = 1
        with self.assertRaisesRegex(ValueError, "superseded"):
            inspect(data, PREFIX)
        self.assertIn("epoch_changed", inspect(report(), [{"revision": 2}])["unverified"])

    def test_damaged_or_malformed_counters_cannot_pass(self):
        for section, key, value in (
            ("pcm", "queued", 561), ("pcm", "written", 5279), ("pcm", "played", 4000),
            ("admission", "accepted", 9), ("admission", "rejected", False),
            ("worker", "revision", 3), ("worker", "generation", 0), ("worker", "pending", 26),
            (None, "decoded", 9), (None, "errors", -1), (None, "rendered", 999),
            (None, "version", 2), (None, "active", 1),
        ):
            data = report()
            target = data["terminal"]
            with self.subTest(key=key):
                (target[section] if section else target)[key] = value
                with self.assertRaises(ValueError):
                    inspect(data, PREFIX)

    def test_balanced_concealment_is_not_lossless(self):
        data = report()
        data["terminal"].update(decoded=9, decode_errors=1, concealed=1)
        self.assertIn("incomplete_decode", inspect(data, PREFIX)["unverified"])
        for key, value in [("active", False), ("errors", 1), ("silent", 0), ("device_starts", 2)]:
            data = report()
            data["terminal"][key] = value
            self.assertFalse(inspect(data, PREFIX)["closed_muted_ledger"])
        data = report()
        data["rescued"] -= 1
        self.assertFalse(inspect(data, PREFIX)["closed_muted_ledger"])

    def test_window_can_precede_last_decode_but_still_cannot_pass_legacy_comparison(self):
        prior = run_samples(0)
        last = prior["samples"][-1]["audio"]
        n, queued = last["decoded"], last["queue"]
        summary = report(n + 1, queued + 480)
        record = {
            "summary": summary, "prefix_covers_entire_session": False,
            "terminal": inspect(summary, PREFIX),
        }
        for flight in [0, 1]:
            last["received"] = n + flight
            with self.assertRaises(ValueError):
                evidence(prior, record)
            if flight:
                with self.assertRaisesRegex(ValueError, "awaiting decode"):
                    drift(prior)
            new = worker_evidence(prior, record)
            comparison = new["window_to_terminal"]
            self.assertEqual(comparison["window_pending_input"], flight)
            self.assertEqual(comparison["after_window_accepted"], 1 - flight)
            self.assertEqual(comparison["queue_change_pairs"], 480)
            self.assertFalse(comparison["same_pcm_ledger"])
            self.assertEqual(new["session"]["final_queue_pairs"], queued + 480)
        summary["terminal"]["admission"].update(accepted=n + 2, pending=1)
        record["terminal"] = inspect(summary, PREFIX)
        with self.assertRaisesRegex(ValueError, "terminal ledger"):
            worker_evidence(prior, record)

    def test_short_clip_can_only_prove_endpoint_counts_with_an_actual_worker_snapshot(self):
        window = run_samples(0)
        window["samples"] = window["samples"][-1:]
        a = window["samples"][0]["audio"]
        s = report(a["decoded"], a["queue"])
        record = {"summary": s, "prefix_covers_entire_session": True, "terminal": inspect(s, PREFIX)}
        with self.assertRaises(ValueError):
            drift(window)
        with self.assertRaises(ValueError):
            evidence(window, record)
        verified = worker_evidence(window, record)
        self.assertTrue(verified["window_to_terminal"]["same_pcm_ledger"])
        for key, value in verified["independent_snapshot_fit"].items():
            if key.endswith("_ppm"):
                self.assertIsNone(value)

    def test_window_to_close_releases_or_bad_generation(self):
        original = {"audio": {"decoded": 10, "received": 10, "silent": 4320, "queue": 960},
                    "video": {"gen": 1}}
        tail = inspect(report(10, 480), PREFIX)
        change = compare_snapshot(tail, original)
        self.assertEqual(change["after_window_released_pairs"], 480)
        self.assertEqual(change["queue_change_pairs"], -480)
        for section, key, value in [
            ("audio", "received", 11), ("audio", "queue", 880),
            ("audio", "silent", 5760), ("video", "gen", 2),
        ]:
            fake = copy.deepcopy(original)
            fake[section][key] = value
            with self.assertRaises(ValueError):
                compare_snapshot(tail, fake)


if __name__ == "__main__":
    unittest.main()
