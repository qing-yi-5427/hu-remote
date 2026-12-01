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


if __name__ == '__main__':
    unittest.main()
