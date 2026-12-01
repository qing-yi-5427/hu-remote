import unittest

from hp_office_gaps import analyze_stages, compare_bitstream_draws


def sample_report():
    # Separate namespaces: AppKit draw IDs start at 100, wire capture IDs at
    # 500. Every source update here touches only stripes 1 and 3.
    times = list(range(0, 1000, 20))
    trace = {'startedAtMs': 0, 'endedAtMs': 1000, 'stopReason': 'finished', 'invalid': {},
             'input': [], 'decoded': [], 'presented': []}
    for i, t in enumerate(times):
        for stripe in (1, 3):
            don = 4 * i + stripe
            trace['input'].append([500 + i, stripe, don, t])
            trace['decoded'].append([500 + i, stripe, don, t + 1])
        trace['presented'].append([500 + i, [1, 3], t + 2])
    offset = {'offsetLowMs': 0, 'offsetHighMs': 0}
    clock = {'mac': offset, 'browser': offset}
    return {'stageTrace': trace, 'clockBefore': clock, 'clockAfter': clock,
            'physical': {'visibleCaptures': [[0, int((t + 15) * 10000), i, 100 + i]
                                              for i, t in enumerate(times) if i != 20]},
            'drawTiming': {'frameTimingsTruncated': False,
                           'frameTimings': [[100 + i, t / 1000] for i, t in enumerate(times)]}}


class OfficeGapTests(unittest.TestCase):
    def test_omitted_window_draw_and_sparse_acks_are_independent(self):
        analysis = analyze_stages(sample_report())
        self.assertEqual(analysis['inputCapturesMissingStripesAtLaterStage']['presented']['count'], 0)
        gap = analysis['largestWindowGaps'][0]
        self.assertEqual((gap['fromDraw'], gap['toDraw'], gap['macDrawGapMs']), (119, 121, 40))
        self.assertEqual(analysis['macDrawToWindowMs']['median'], 15)

    def test_wrong_decoded_don_even_when_same_stripes_are_present(self):
        report = sample_report()
        report['stageTrace']['decoded'][40][2] += 10
        analysis = analyze_stages(report)
        self.assertEqual(analysis['accessUnits']['missingAtDecoderOutput'], 1)
        self.assertEqual(analysis['accessUnits']['unexpectedAtDecoderOutput'], 1)

    def test_truncated_trace_is_rejected(self):
        report = sample_report()
        report['stageTrace']['stopReason'] = 'capacity'
        with self.assertRaises(RuntimeError):
            analyze_stages(report)

    def test_bitstream_marker_links_protocol_ids_through_pixel_content(self):
        report = sample_report()
        trace = report['stageTrace']
        trace['stripes'] = 4
        trace['input'] = []
        trace['presented'] = []
        rows = []
        for i in range(50):
            capture = 65530 + i
            for stripe in range(4):
                don = 1100 + 4 * i + stripe
                trace['input'].append([capture, stripe, don, 20 * i])
                rows.append({'frameId': capture % 65536, 'stripe': stripe, 'don': don,
                             'draw': 100 + i, 'tick': i})
            trace['presented'].append([capture, [0, 1, 2, 3], 20 * i + 2])
        report['softwareMarkers'] = {'rows': rows}
        result = compare_bitstream_draws(report)
        self.assertEqual(result['windowMissesPresentInCompleteStreamAndAcknowledged'], [120])
        self.assertEqual(result['windowMissesWithoutCompleteStreamMarker'], [])
        gap = result['windowGapDetails'][0]
        self.assertEqual(gap['protocolBracket'], [65549, 65551])
        self.assertEqual([row['macDraw'] for row in gap['captures']], [119, 120, 121])
        self.assertTrue(all(row['allStripesAcknowledged'] for row in gap['captures']))
        rows[:] = [r for r in rows if r['draw'] != 120]
        result = compare_bitstream_draws(report)
        self.assertEqual(result['windowMissesWithoutCompleteStreamMarker'], [120])
        self.assertEqual(result['windowGapDetails'][0]['unverifiedProtocolIds'], [65550])
