"""Regression checks for the single-client emulator media archive."""

import json
from unittest import TestCase

if __package__:
    from . import media_summary as audit
else:
    import media_summary as audit


def failure():
    frame = dict(checksPassed=True, sampleValid=True, sampleVisible=True, streaming=True, reoffering=False,
                 sampleMs=5100, commitsHz=60, surface=dict(valid=True, fps=54, layer="sensitive"))
    android = dict(renderer="sensitive", decoder="MediaCodec", windows=[frame])
    row = dict(index=1, android=android, fixture={}, extra="sensitive")
    return dict(complete=False, passed=False, requestedCycles=2, functionalPassed=False,
                performanceLimits=dict(minSurfaceHz=55.0), performancePassed=False,
                performanceFailures=["cycle 1 fps=54, expected >= 55.0"], sessions=[row])


class MediaSummaryTest(TestCase):
    def test_partial_and_failed_attempts_remain_visible(self):
        trial = failure()
        trial["resourceRuns"] = [dict(partial=True, readFailures=dict(pid=1, other="sensitive"),
                                      guestClock=dict(reads=0), measures=dict(hostDecoderPct={"median": 0}))]
        result = audit.summary(json.dumps(trial).encode())
        self.assertEqual(len(result["reportSha256"]), 64)
        self.assertEqual(result["failureCount"], 1)
        self.assertFalse(result["passed"])
        self.assertEqual(result["requestedCycles"], 2)
        self.assertEqual(len(result["sessions"]), 1)
        self.assertTrue(result["resourceRuns"][0]["partial"])
        self.assertEqual(result["resourceRuns"][0]["hostDecoderPct"]["median"], 0)
        self.assertNotIn("sensitive", json.dumps(result))

    def test_incomplete_schedule_and_rewritten_threshold_result_cannot_pass(self):
        for update in (dict(complete=True), dict(passed=True), dict(functionalPassed=True), dict(performancePassed=True),
                       dict(performanceFailures=[]), dict(performanceLimits={"unknown": 3})):
            with self.subTest(keys=list(update)), self.assertRaises(ValueError):
                audit.summary(json.dumps({**failure(), **update}).encode())

    def test_non_numeric_and_non_finite_measurements_are_rejected(self):
        for value in ("sensitive", float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                audit.summary(json.dumps(dict(failure(), vmUdpRcvbufErrorsDelta=value)).encode())

    def test_functional_recovery_does_not_create_a_performance_verdict(self):
        trial = dict(complete=True, passed=True, sessions=[dict(index=1, stableAfterReoffer=True,
                     android=dict(audioUnderruns=11), fixture=dict(offers=2))])
        result = audit.summary(json.dumps(trial).encode())
        self.assertEqual(result["sessions"][0]["android"]["audioUnderruns"], 11)
        self.assertNotIn("performancePassed", result)
