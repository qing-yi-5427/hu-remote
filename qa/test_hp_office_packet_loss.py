import unittest

from hp_office_packet_loss import analyze, prove_motion
from hp_presented_office import summarize


class OfficePacketLossTests(unittest.TestCase):
    def test_capture_start_may_share_one_wgc_timestamp(self):
        events = [(0, 1000, 10, 8), (347, 1000, 11, 9), (9000, 2000, 12, 10)]
        self.assertTrue(prove_motion(events, 3))
        result = summarize({'visibleCaptures': events, 'seconds': 1}, 100000)
        self.assertEqual(result['observedPictures'], 3)
        self.assertEqual(result['picturesSharingCompositorTimestamp'], 1)
        self.assertEqual(result['updatesPerSecond'], 100)

    def test_accepts_forward_draw_counter_wrap(self):
        self.assertTrue(prove_motion([(0, 1000, 2, 65535), (10, 2000, 3, 0)], 2))

    def test_requires_forward_time_and_distinct_forward_draws(self):
        first = (0, 1000, 10, 8)
        for last in [(10, 1000, 11, 9), (10, 999, 11, 9), (10, 2000, 11, 7), (10, 2000, 11, 8)]:
            with self.subTest(last=last):
                self.assertFalse(prove_motion([first, last], 2))

    def test_avc_waits_for_real_resync_and_fresh_window_ids(self):
        events = [(0, ms * 10_000, draw, draw) for ms,draw in
                  [(1040, 2), (1050, 3), (1120, 4), (1180, 10), (1200, 11), (1220, 12)]]
        capture = {'visibleCaptures':events, 'mixedStripeSamples':0, 'unverifiedAfterStart':0,
                   'officeGuard':{'guardFailuresAfterStart':0}}
        end = {'sameEncryptedReadOnlyVirtualDisplay':True, 'state':'streaming', 'codec':'h264', 'stripes':1,
               'media':[3840,2160], 'fullPicture':True, 'authFailures':0, 'assemblerSkipped':4}
        transition = {'start':{'codec':'h264','authFailures':0,'assemblerSkipped':0}, 'end':end,
                      'drop':{'atBrowserMs':100,'frame':10}, 'offers':[], 'pictures':[], 'sinkChanged':False,
                      'sameSinkIdr':{'atBrowserMs':140,'presentedAtMs':160}}
        clocks = [{'offsetLowMs':1000, 'offsetHighMs':1000.1}]
        outcome = analyze(capture, transition, clocks, 5)
        self.assertEqual(outcome['mode'], 'same-sink-idr-resume')
        self.assertEqual(outcome['firstVerifiedPostRecoveryIds'], [10, 11, 12])
        self.assertEqual(analyze(capture, transition | {'sameSinkIdr':None}, clocks, 5)['mode'],
                         'same-sink-idr-recovery-not-observed')
        self.assertEqual(analyze(capture, transition | {'end':end | {'authFailures':1}}, clocks, 5)['mode'],
                         'media-authentication-changed')
        replacement = transition | {'sinkChanged':True, 'offers':[{'automatic':True,'reason':'stalled','generation':2}],
                                    'pictures':[{'generation':2,'atBrowserMs':165}]}
        self.assertEqual(analyze(capture, replacement | {'end':end | {'reoffering':False}}, clocks, 5)['mode'],
                         'h264-reoffer')
        replacement['offers'][0]['reason'] = 'overloaded'
        self.assertEqual(analyze(capture, replacement, clocks, 5)['mode'],
                         'inconclusive-reoffer-not-triggered-by-assembly-gap')
