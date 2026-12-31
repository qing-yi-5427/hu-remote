import copy
import unittest
from pathlib import Path

import occupancy
import water
from test_demand import burst


def record(rows):
    final = next(r for r in reversed(rows) if r["kind"] in ("R", "T", "D"))
    recovered = sum(r["kind"] == "D" for r in rows)
    return {
        "clocks": {"continuous": True},
        "starts": 1, "triggers": 0, "waits": recovered, "rescued": recovered,
        "authorized_audio": sum(r["kind"] == "A" for r in rows),
        "played": final["played"], "rendered": final["rendered"],
    }


class PassiveOccupancy(unittest.TestCase):
    def test_full_balance_and_unfinished_deferred_release(self):
        rows = burst(60)
        totals = record(rows)
        report, edges = occupancy.reconcile(rows[:140], water.replay(rows), totals)
        self.assertEqual(edges, [3936, 3936, 3936])
        self.assertEqual(report["consumed_pairs"], 60 * 8 * 480)
        self.assertEqual(report["initial_authorized"], 6)
        self.assertEqual(report["final_post_padding"], 1056)
        self.assertEqual(report["final_pending_pairs_including_unobserved_tail"], 2880)
        partial = rows[:-1]
        totals = record(partial)
        totals["waits"] += 1
        ledger, _ = occupancy.reconcile(partial, water.replay(partial), totals)
        self.assertEqual(ledger["final_post_padding"], 96)
        self.assertEqual(ledger["final_pending_pairs_including_unobserved_tail"], 3840)
        self.assertEqual(ledger["final_pairs"], 3936)

    def test_raw_prefix_checks_final_release_directly(self):
        rows = burst(100)
        for row in rows:
            if row["kind"] != "A":
                row.update(expired=0, empty=0, over_budget=0, waits=0, rescued=0)
        report = occupancy.replay_prefix(rows)
        self.assertEqual(report["validation"], "observed_csv_prefix_only")
        self.assertEqual(report["ledger"]["final_post_padding"], 1056)
        rows[-1]["expired"] = 1
        with self.assertRaises(ValueError):
            occupancy.replay_prefix(rows)

    def test_90_minute_zero_growth_keeps_partial_tail_out_of_slopes(self):
        # Repeat a two-second complete envelope, without fabricating an extra
        # 90 minutes of individual callback history.
        rows = burst(42)
        w = water.replay(rows)
        count = 2700
        start = w["bins"][0]["from_us"]
        b = w["bins"][0]
        w["bins"] = [{**b, "from_us": start + i * water.WIDTH_US} for i in range(count)]
        w["bins"].append(water.new_bin(start + count * water.WIDTH_US))
        w["bins"][-1]["partial"] = True
        w["last_at_us"] = w["bins"][-1]["from_us"]
        total = {
            **record(rows), "played": count * 96000, "rendered": count * 96000,
            "authorized_audio": count * 200 + 6, "waits": count * 25, "rescued": count * 25,
        }
        ledger, edges = occupancy.reconcile(rows, w, total)
        report = occupancy.summarize(w, edges)
        self.assertEqual(ledger["initial_pairs"], ledger["final_pairs"])
        self.assertEqual(report["fits_ppm"], {"low": 0.0, "mean": 0.0, "boundary": 0.0})
        self.assertEqual(len(report["segments"]), 30)
        self.assertEqual(report["regular_at_or_above_floor_s"], 0)
        self.assertIsNone(report["first_24s_at_or_above_floor_s"])

    def test_regression_and_eligibility_never_bridge_ineligible_buckets(self):
        self.assertAlmostEqual(occupancy.fit([(2 * i, i * 2.4) for i in range(50)]), 25)
        data = water.load_prefix(Path(__file__).with_name("soak64.water.csv"))
        normal = occupancy.summarize(data)
        self.assertNotIn("fits_ppm", normal)
        self.assertEqual(normal["complete_intervals"]["lowest_pairs"], 96)
        self.assertEqual(normal["complete_intervals"]["clean"], 30)
        for b in data["bins"]:
            b["min_pairs"] += 1920
            b["max_pairs"] += 1920
            b["sum_pairs"] += 1920 * b["pulls"]
        data["bins"][12]["generation_change"] = True
        data["bins"][25]["max_pull_us"] = 22000
        raised = occupancy.summarize(data)
        self.assertEqual(raised["first_24s_at_or_above_floor_s"], 26)
        self.assertEqual(raised["longest_at_or_above_floor_s"], 24)

    def test_corrupt_ledger_interruptions_and_rate_experiments_are_rejected(self):
        rows = burst(60)
        totals = record(rows)
        w = water.replay(rows)
        for target, key, amount in [
            ("bucket", "consumed_pairs", 1), ("bucket", "min_pairs", 1),
            ("bucket", "sum_pairs", 1), ("bucket", "abnormal", 1),
            ("total", "authorized_audio", 1), ("total", "starts", 1),
            ("total", "played", 480), ("total", "rendered", 480),
        ]:
            with self.subTest(field=key):
                a = copy.deepcopy(w)
                b = dict(totals)
                dest = a["bins"][1] if target == "bucket" else b
                dest[key] += amount
                with self.assertRaises(ValueError):
                    occupancy.reconcile(rows, a, b)
        with self.assertRaises(ValueError):
            occupancy.reconcile(rows, {**w, "drift": {}}, totals)
        with self.assertRaises(ValueError):
            occupancy.summarize({**w, "drift": {}})


if __name__ == "__main__":
    unittest.main()
