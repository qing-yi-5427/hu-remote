import unittest

from hp_office_sparse_tail import summarize


class SparseTailObservationTests(unittest.TestCase):
    def measure(self, other_stripe):
        base = {'tick': 10, 'draw': 20}
        marker = {'tick': 11, 'draw': 21, 'stripe': 2}
        condition = {'source': 45, 'stripe': [2]}
        capture = {'visibleCaptures': [[0, 90000, 10, 20]],
                   'mixedStripeCaptures': [[1, 150000, [10, 10, 11, 10], [20, 20, 21, 20]]]}
        after = {'pending': [], 'releasedAt': 10, 'quiet': True, 'painted': [],
                 'presented': [{'source': 45, 'stripes': [2], 'atBrowserMs': 14}],
                 'commits': [{'source': 44, 'stripes': [[other_stripe, 190]], 'atBrowserMs': 12},
                             {'source': 45, 'stripes': [[2, 191]], 'atBrowserMs': 12}]}
        replay = {'quietStop': 'complete', 'replayedAt': 20, 'deferredAuCount': 2, 'replayedAuCount': 2}
        final = {'targetOverflow': False, 'targetArrivals': [{'stripe': 2, 'don': 191}]}
        return summarize(capture, base, marker, condition, after, [{'offsetLowMs': 0, 'offsetHighMs': 0}],
                         replayed=replay, final=final)

    def test_other_stripe_cannot_account_for_marker(self):
        self.assertEqual(self.measure(3)['outcome'], 'pass-tail-presented-after-real-ack')

    def test_another_submission_touching_marker_is_ambiguous(self):
        self.assertEqual(self.measure(2)['outcome'], 'inconclusive-different-commit-during-quiet-window')
