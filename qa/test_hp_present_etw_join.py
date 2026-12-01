import csv
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from hp_dxgi_etw import ROW_FIELDS as RAW_FIELDS
from hp_present_etw import ROW_FIELDS, _read_csv
from hp_present_etw_join import analyze_present_etw


def sample():
    clock = {'pageTimeOrigin': 123, 'browser': {'offsetLowMs': 999.9, 'offsetHighMs': 1000.1}}
    parts = [0, 1, 2, 3]
    return {'clockBefore': clock, 'clockAfter': clock, 'stageTrace': {
        'timeOriginMs': 123, 'stripes': 4, 'stopReason': 'finished', 'invalid': {'decoded': 0},
        'decoded': [[source, stripe, source * 4 + stripe, at + stripe]
                    for source, at in ((100, 5), (101, 20)) for stripe in parts],
        'presented': [[100, parts, 10], [101, parts, 25]],
    }, 'presentEtw': {
        'state': 'ok', 'processId': 42, 'readyQpcMs': 1000, 'stopQpcMs': 1030, 'rowFields': ROW_FIELDS,
        'swapChains': [{'address': '0xaa', 'rows': [[10090000, 1009, None, None, True, 'Composed: Flip', 0, 0],
                                                   [10240000, 1024, None, 1026.0, False, 'Composed: Flip', 0, 0]]}],
    }, 'physical': {'visibleCaptures': [[0, 10070000, 8, 10], [20000, 10270000, 10, 12]],
                    'sameDrawCaptures': [[19000, 10265000, 8, 10]]},
        'streamWindowComparison': {'windowGapDetails': [{'fromDraw': 10, 'toDraw': 12,
                                                        'captures': [{'protocolId': 100, 'macDraw': 10},
                                                                     {'protocolId': 101, 'macDraw': 11}]}]}}


class PresentJoin(unittest.TestCase):
    def test_unique_presents_distinguish_drop_and_display_within_gap(self):
        result = analyze_present_etw(sample())
        self.assertEqual((result['matched'], result['dropped'], result['withDisplayQpc']), (2, 1, 1))
        first, second = result['windowGaps'][0]['captures']
        self.assertNotIn('displayQpcMs', first['wgcTiming'])
        relation = second['wgcTiming']['displayQpcMs']
        self.assertTrue(relation['strictlyInsideGap'])
        self.assertEqual(relation['nextAuthenticatedSample'], {'qpcMs': 1026.5, 'draw': 10})

    def test_multiple_chains_and_a_sparse_competitor_prevent_assignment(self):
        report = sample()
        row = [10095000, 1009.5, None, 1012, False, 'Composed: Flip', 0, 0]
        report['presentEtw']['swapChains'].append({'address': '0xbb', 'rows': [row]})
        report['stageTrace']['decoded'].append([102, 0, 408, 23.8])
        report['stageTrace']['presented'].append([102, [0], 24.4])
        result = analyze_present_etw(report)
        self.assertEqual(result['matched'], 0)
        self.assertTrue(result['noSingleSwapChain'])
        self.assertEqual(result['matchCounts']['multiple-presents-in-bracket'], 1)
        self.assertEqual(result['matchCounts']['present-claimed-by-another-commit'], 1)
        self.assertEqual(result['windowGaps'][0]['captures'][0]['candidateSwapChains'], ['0xaa', '0xbb'])

    def test_split_commit_and_presents_outside_trace_stay_unmatched(self):
        report = sample()
        report['presentEtw']['readyQpcMs'] = 1009.1
        report['stageTrace']['presented'][1:2] = [[101, [0, 1], 22], [101, [2, 3], 25]]
        result = analyze_present_etw(report)
        self.assertEqual(result['matchCounts'], {'outside-etw-interval': 1, 'missing-or-split-ack': 1})

    def test_raw_dxgi_hresult_is_independent_of_display(self):
        report = sample()
        report['presentEtw'].update(evidence='dxgi-api-only', rowFields=RAW_FIELDS,
                                    swapChains=[{'address': '0xab', 'rows': [
                                        [10090000, 1009, None, None, None, 0, 0, 1009.12, 0],
                                        [10240000, 1024, None, None, None, 0, 0, 1025.9, 0],
                                    ]}])
        result = analyze_present_etw(report)
        self.assertEqual(result['matched'], 1)
        self.assertEqual(result['withSuccessfulApiResult'], 1)
        self.assertIsNone(result['dropped'])
        self.assertIsNone(result['withDisplayQpc'])
        self.assertEqual(result['matchCounts']['present-returned-after-ack-bracket'], 1)

    def test_no_relabel_of_presentmon_2_cpu_start_as_present_call(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / 'present.csv'
            with path.open('w', newline='') as output:
                writer = csv.writer(output)
                writer.writerow(['CPUStartQPC', 'ProcessID', 'Dropped', 'MsUntilDisplayed',
                                 'SwapChainAddress', 'PresentMode'])
                writer.writerow([10090000, 42, 0, 1, '0xaa', 'Composed: Flip'])
            with self.assertRaisesRegex(ValueError, 'Present-call QPCTime'):
                _read_csv(path, 42, 10_000_000)

    def test_legacy_csv_preserves_qpc_and_does_not_display_dropped_frame(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / 'present.csv'
            with path.open('w', newline='') as output:
                writer = csv.writer(output)
                writer.writerow(['QPCTime', 'ProcessID', 'Dropped', 'msUntilDisplayed',
                                 'SwapChainAddress', 'PresentMode', 'PresentFlags', 'SyncInterval'])
                writer.writerows([[10090000, 42, 0, 1.25, '0xaa', 'Composed: Flip', 0, 0],
                                  [10190000, 42, 1, 0, '0xaa', 'Composed: Flip', 0, 0]])
            chain, = _read_csv(path, 42, 10_000_000)['swapChains']
            self.assertEqual(chain['displayedCount'], 1)
            self.assertEqual(chain['droppedCount'], 1)
            self.assertEqual(chain['rows'][0][:5], [10090000, 1009, None, 1010.25, False])
            self.assertEqual(chain['rows'][1][:5], [10190000, 1019, None, None, True])


if __name__ == '__main__':
    unittest.main()
