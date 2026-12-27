"""Synthetic local intervals only. No ADB, sockets or captured user data."""
import json
import unittest

if __package__:
    from .link_correlation import MS, analyze, compare_scans, scan_alignment
else:
    from link_correlation import MS, analyze, compare_scans, scan_alignment


def report():
    sent = [[i, i * 20_000] for i in range(100)]

    def rows(skew):
        result = []
        for i, us in sent:
            end = 500 * MS + us * 1000
            for n in (10, 60):  # one burst within and one after the measurement
                if n <= i < n+5:
                    end = (500 + n*20 + 80) * MS + (i-n) * 30_000
            result.append([i, end + 50*MS + 200_000 + skew, 200_000, 0, 0])
        return result

    return dict(
        segments=[dict(startNs=550*MS, endNs=1500*MS,
                       observedEvents=[[0, 784, 99], [1, 784, 103], [2, 784, 99], [1, 1000, 50]])],
        control=dict(offsetNs=-50*MS, pc=rows(7_000), mac=rows(0), sent=sent),
        hostTx=dict(probes=[p.copy() for p in sent], txAvailable=1, txStartUs=0,
                    tx=[[i*10_000, 10_000] for i in range(1, 201)]))


class CorrelationTests(unittest.TestCase):
    def test_common_gap_and_complete_interface_bins(self):
        d = report()
        d["control"]["unrelated"] = "never-copy"
        result = analyze(d)
        self.assertNotIn("never-copy", json.dumps(result, allow_nan=False))
        for key in ("videoEvents", "paired", "pairedOutside", "compressedPairs"):
            self.assertEqual(result[key], 1)
        event, = result["events"]
        self.assertEqual(event["recoverySkewUs"], 7)
        self.assertEqual(event["mac"]["queueMs"], .2)
        self.assertEqual(event["pc"]["kernelMs"], 100)
        self.assertEqual(event["pc"]["first4SendMs"], 60)
        self.assertEqual(event["mac"]["first4KernelMs"], .09)
        # Common interval [680.007, 780] trimmed to [690.007, 770].
        self.assertEqual(event["interfaceTx"], dict(samples=7, durationMs=70, bytes=70_000, MBps=1))

    def test_recovery_compensates_realtime_offset(self):
        d = report()
        for row in d["control"]["pc"]:
            row[1] -= 300_000
            row[3] += 300_000
        self.assertEqual(analyze(d)["ranges"]["recoverySkewUs"]["median"], 7)
        # Even two internally consistent lanes cannot be compared across a clock jump.
        for row in d["control"]["pc"]:
            row[3] += MS
        self.assertEqual(analyze(d)["paired"], 0)

    def test_missing_duplicate_or_clock_step_at_gap(self):
        for kind in ("missing", "duplicate", "age", "drift", "suspend"):
            with self.subTest(kind=kind):
                d = report()
                rows = d["control"]["mac"]
                if kind == "missing":
                    del rows[9]
                elif kind == "duplicate":
                    rows.insert(10, rows[10])
                elif kind == "age":
                    rows[10][2] = -1
                else:
                    for row in rows[10:]:
                        row[3 if kind == "drift" else 4] += MS
                result = analyze(d)
                self.assertEqual(result["paired"], 0)
                self.assertIsNone(result["events"][0]["mac"])
                self.assertIsNotNone(result["events"][0]["pc"])

    def test_missing_packet_after_gap_does_not_prove_compression(self):
        d = report()
        del d["control"]["mac"][12]
        result = analyze(d)
        self.assertEqual(result["paired"], 1)
        self.assertEqual(result["compressedPairs"], 0)
        self.assertIsNone(result["events"][0]["mac"]["compressed"])

    def test_sender_or_reader_pause_does_not_count(self):
        d = report()
        for pair in d["hostTx"]["probes"][10:]:
            pair[1] += 80_000
        self.assertEqual(analyze(d)["paired"], 0)
        d = report()
        for row in d["control"]["pc"][10:15]:
            row[2] += 80*MS - (row[0]-10) * (20*MS-30_000)
        self.assertEqual(analyze(d)["paired"], 0)

    def test_missing_evidence_is_not_zero_throughput(self):
        d = report()
        d["hostTx"]["txMissedSlots"] = 1
        result = analyze(d)
        self.assertEqual(result["paired"], 1)
        self.assertIsNone(result["events"][0]["interfaceTx"])
        d["hostTx"]["txMissedSlots"] = 0
        del d["hostTx"]["tx"][21:24]
        self.assertIsNone(analyze(d)["events"][0]["interfaceTx"])
        del d["hostTx"]
        result = analyze(d)
        self.assertFalse(result["lanes"]["mac"]["available"])
        self.assertEqual(result["paired"], 0)
        self.assertIsNone(result["events"][0]["recoverySkewUs"])
        del d["control"]
        self.assertEqual(analyze(d)["ranges"], {})

    def test_straddling_gap_is_neither_inside_nor_outside(self):
        d = report()
        d["segments"][0]["startNs"] = 700 * MS
        result = analyze(d)
        self.assertEqual(result["excludedVideoEvents"], 1)
        self.assertEqual(result["lanes"]["pc"]["boundary"], 1)
        self.assertEqual(result["pairedOutside"], 1)
        self.assertEqual(result["events"], [])

    def test_nonfinite_event_or_reversed_clock_is_rejected(self):
        d = report()
        d["segments"][0]["observedEvents"][1][1] = float("nan")
        with self.assertRaises(ValueError):
            analyze(d)
        d = report()
        d["control"]["sent"][12][1] = 0
        with self.assertRaises(ValueError):
            analyze(d)


class ScanTests(unittest.TestCase):
    def test_recovery_is_not_the_same_as_complete_gap(self):
        samples = [dict(atMs=0), dict(atMs=3000, scanDeltaMs=[0, 52]),
                   dict(atMs=6000, scanDeltaMs=[0, 0]), dict(atMs=9000, scanDeltaMs=[54])]
        result = scan_alignment(samples, [(-20, 100), (1000, 1100), (6300, 6400)],
                                [(-200, 7000)], 45)
        self.assertEqual(result["counts"]["increased"], dict(complete=1, withRecovery=1,
                         inComplete=2, allRecoveries=3, wholeGaps=2))
        self.assertEqual(result["counts"]["unchanged"]["complete"], 1)
        self.assertEqual(result["unmatched"], 0)

    def test_clock_boundaries_and_video_blind_time(self):
        samples = [dict(atMs=i*3000, scanDeltaMs=[51]) for i in range(4)]
        result = scan_alignment(samples, [(2890, 3001), (2900, 3050), (4400, 4600), (8940, 9001)],
                                [(-50, 4500), (4550, 9050)], 50)
        self.assertEqual(result["unmatched"], 4)
        self.assertEqual(sum(b["complete"] for b in result["bins"]), 2)
        self.assertEqual(result["counts"]["increased"]["complete"], 0)
        self.assertTrue(all(b["ambiguous"] for b in result["bins"]))
        self.assertEqual(result["counts"]["increased"]["withRecovery"], 0)

    def test_dropped_or_reset_counters_are_unknown(self):
        samples = [dict(atMs=0), dict(atMs=3000, scanDeltaMs=None), dict(atMs=6000, scanDeltaMs=[])]
        result = scan_alignment(samples, [(1100, 1200)], [(0, 6000)], 0)
        self.assertEqual(result["counts"]["unknown"]["complete"], 2)
        self.assertEqual(result["counts"]["unknown"]["withRecovery"], 1)
        self.assertEqual(result["counts"]["unchanged"]["complete"], 0)

    def test_invalid_radio_measurements(self):
        for series, tolerance in (([dict(atMs=1), dict(atMs=0)], 0),
                                  ([dict(atMs=0), dict(atMs=1, scanDeltaMs=[-51])], 0),
                                  ([], float("nan")), ([], -1)):
            with self.assertRaises(ValueError):
                scan_alignment(series, [], [(0, 1000)], tolerance)

    def test_two_probes_and_partial_coverage(self):
        data = report()
        data["radio"] = [dict(atMs=600), dict(atMs=1100, scanDeltaMs=[53]),
                         dict(atMs=2000, scanDeltaMs=[50])]
        data["uncertaintyMs"] = 10
        result = compare_scans(data)
        self.assertEqual(result["pc"]["counts"]["increased"]["withRecovery"], 2)
        self.assertEqual(result["video"]["counts"]["increased"]["withRecovery"], 1)
        self.assertEqual(result["mac"], result["pc"])
        del data["control"]["pc"][30]
        del data["segments"][0]["observedEvents"]
        result = compare_scans(data)
        self.assertIsNone(result["pc"])
        self.assertIsNone(result["video"])
        self.assertIsNotNone(result["mac"])

    def test_pc_alone_uses_its_own_origin(self):
        data = report()["control"]
        data["radio"] = [dict(atMs=600), dict(atMs=810, scanDeltaMs=[0]),
                         dict(atMs=1200, scanDeltaMs=[53])]
        data["uncertaintyMs"] = 1
        result = compare_scans(data)
        self.assertEqual(list(result), ["pc"])
        self.assertEqual(result["pc"]["counts"]["increased"]["withRecovery"], 1)
        self.assertEqual(result["pc"]["unmatched"], 1)

    def test_sender_pause_is_not_observed_radio_coverage(self):
        data = report()["control"]
        data["radio"] = [dict(atMs=600), dict(atMs=1100, scanDeltaMs=[55])]
        data["uncertaintyMs"] = 1
        for pair in data["sent"][10:]:
            pair[1] += 80_000
        self.assertIsNone(compare_scans(data)["pc"])


if __name__ == "__main__":
    unittest.main()
