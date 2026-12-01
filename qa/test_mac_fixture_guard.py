"""Offline checks for the display identity and activation contract."""

from contextlib import nullcontext
from io import BytesIO
import unittest
from unittest.mock import Mock, patch

from mac_fixture import fixture_display_id, mac_native_fixture, parse_fixture_audit


def check_once(action, _seconds, failure):
    value = action()
    if value is None:
        raise RuntimeError(failure)
    return value


class FixtureDisplayGuardTests(unittest.TestCase):
    def setUp(self):
        wait = patch('mac_fixture.wait_for', side_effect=check_once)
        wait.start()
        self.addCleanup(wait.stop)

    def test_uses_only_an_unambiguous_session_display(self):
        for state, expected in (({'selected':None,'displays':[77]},77),
                                ({'selected':78,'displays':[77,78]},78)):
            with self.subTest(state=state):
                self.assertEqual(fixture_display_id(Mock(**{'js.return_value':state})), expected)

    def test_refuses_to_start_a_fixture_without_an_agreed_display(self):
        for state in (None, {'selected':None,'displays':[]}, {'selected':None,'displays':[77,78]},
                      {'selected':79,'displays':[77]}, {'selected':77,'displays':[77,77]},
                      {'selected':0xffffffff,'displays':[0xffffffff]}):
            with self.subTest(state=state), patch('mac_fixture.remote_fixture_process') as remote:
                with self.assertRaisesRegex(RuntimeError,'unique target display'):
                    with mac_native_fixture(workload='seam-probe',dev=Mock(**{'js.return_value':state})):
                        self.fail('A rejected target reached the fixture body')
                remote.assert_not_called()

    def test_passive_audit_rejects_focus_or_incorrect_placement(self):
        for line in (b'ARP_NATIVE_AUDIT passive 77 78 0 0 0', b'ARP_NATIVE_AUDIT input 77 77 0 0 0',
                     b'ARP_NATIVE_AUDIT passive 77 77 1 0 0', b'ARP_NATIVE_AUDIT passive 77 77 0 1 0',
                     b'ARP_NATIVE_AUDIT passive 77 77 0 0 1', b''):
            with self.subTest(line=line), self.assertRaises(RuntimeError):
                parse_fixture_audit(line,77,'seam-probe')

    def test_active_input_is_explicit(self):
        audit = parse_fixture_audit(b'ARP_NATIVE_AUDIT input 77 77 1 1 0',77,'scale-probe')
        self.assertTrue(audit['windowKey'])
        self.assertEqual(audit['mode'],'input')

    def test_passive_launch_receives_the_selected_id_and_checks_the_audited_geometry(self):
        process = Mock(stdin=BytesIO())
        process.stdout = BytesIO(b'ARP_NATIVE_READY 2560 1402\nARP_NATIVE_AUDIT passive 77 77 0 0 0\n'
                                 b'ARP_NATIVE_GEOMETRY 77 1 0 0 2560 1402 1 -1 1\n')
        process.communicate.return_value = (b'ARP_FIXTURE_CLEANED\n',b'')
        with patch('mac_fixture.remote_fixture_process', return_value=nullcontext(process)) as remote:
            with mac_native_fixture(lifetime=12,workload='seam-probe',
                                    dev=Mock(**{'js.return_value':{'selected':None,'displays':[77]}})) as fixture:
                self.assertEqual(fixture.audit['targetDisplay'],77)
                self.assertFalse(fixture.audit['appActive'])
            self.assertIn('seam-probe 12 77',remote.call_args.args[0])
            process.communicate.assert_called_once_with(b'done\n',timeout=15)

    def test_display_link_requires_the_verified_office_panel(self):
        for workload, passive in (('pattern', True), ('office', False), ('active-office', True)):
            with self.subTest(workload=workload, passive=passive), patch('mac_fixture.remote_fixture_process') as remote:
                with self.assertRaisesRegex(ValueError, 'verified passive office panel'):
                    with mac_native_fixture(workload=workload, dev=Mock(), passive_front=passive, display_link=True):
                        self.fail('A rejected launch reached the fixture body')
                remote.assert_not_called()

    def test_display_link_uses_existing_placement_checks_and_separate_timing_sample(self):
        process = Mock(stdin=BytesIO())
        process.stdout = BytesIO(b'ARP_NATIVE_READY 3840 2160\nARP_NATIVE_AUDIT passive 77 77 0 0 0\n'
                                 b'ARP_NATIVE_GEOMETRY 77 1 0 0 3840 2160 1 -1 1\n'
                                 b'ARP_NATIVE_SOURCE 100 6 5\n'
                                 b'ARP_NATIVE_SOURCE_TIMING {"scheduler":"display-link","cgModeRefreshHz":null}\n')
        process.communicate.return_value = (b'ARP_FIXTURE_CLEANED\n', b'')
        with patch('mac_fixture.remote_fixture_process', return_value=nullcontext(process)) as remote:
            with mac_native_fixture(lifetime=12, workload='office', passive_front=True, display_link=True,
                                    dev=Mock(**{'js.return_value':{'selected':77,'displays':[77]}})) as fixture:
                self.assertEqual(fixture.sample(), {'elapsedMs':100, 'nominalTicks':6, 'drawCalls':5})
                self.assertEqual(fixture.sample_timing(), {'scheduler':'display-link', 'cgModeRefreshHz':None})
            self.assertIn('office 12 77 verified-passive-front display-link', remote.call_args.args[0])
            self.assertTrue(process.stdin.getvalue().endswith(b'sample\nsample-timing\n'))

    def test_display_link_unavailable_does_not_launch_timer_fallback(self):
        process = Mock(stdin=BytesIO(), stdout=BytesIO(b'ARP_NATIVE_DISPLAY_LINK_UNAVAILABLE\n'))
        process.communicate.return_value = (b'ARP_FIXTURE_CLEANED\n', b'')
        with patch('mac_fixture.remote_fixture_process', return_value=nullcontext(process)) as remote:
            with self.assertRaisesRegex(RuntimeError, 'ARP_NATIVE_DISPLAY_LINK_UNAVAILABLE'):
                with mac_native_fixture(workload='office', passive_front=True, display_link=True,
                                        dev=Mock(**{'js.return_value':{'selected':77,'displays':[77]}})):
                    self.fail('An unavailable Display Link reached the fixture body')
            remote.assert_called_once()

    def test_office_guard_arrives_with_placement_without_an_input_roundtrip(self):
        process = Mock(stdin=BytesIO())
        process.stdout = BytesIO(b'ARP_NATIVE_READY 3840 2160\nARP_NATIVE_AUDIT passive 77 77 0 0 0\n'
                                 b'ARP_OFFICE_PRESENTATION_GUARD 8f01a2b3\n'
                                 b'ARP_NATIVE_GEOMETRY 77 1 0 0 3840 2160 1 0 1\n')
        process.communicate.return_value = (b'ARP_FIXTURE_CLEANED\n', b'')
        with patch('mac_fixture.remote_fixture_process', return_value=nullcontext(process)) as remote:
            with mac_native_fixture(lifetime=12, workload='office', passive_front=True, office_guard=True,
                                    no_office_animation=True,
                                    dev=Mock(**{'js.return_value':{'selected':77,'displays':[77]}})) as fixture:
                self.assertEqual(fixture.presentation_nonce, '8f01a2b3')
            self.assertIn('office 12 77 verified-passive-front office-presentation-guard office-no-animation',
                          remote.call_args.args[0])
            self.assertEqual(process.stdin.getvalue().count(b'\n'), 1)


if __name__ == '__main__':
    unittest.main()
