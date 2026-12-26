"""Exercise the disposable emulator's IME setup without running ADB."""

import unittest
from unittest.mock import Mock

if __package__:
    from .tablet import Tablet
else:
    from tablet import Tablet


KEY = "show_ime_with_hard_keyboard"
READ = ("shell", "settings", "get", "secure", KEY)
ON = ("shell", "settings", "put", "secure", KEY, "1")


class KeyboardFixtureTest(unittest.TestCase):
    def emulator(self, *responses):
        emulator = object.__new__(Tablet)
        emulator.run = Mock(side_effect=responses)
        return emulator

    def test_keeps_enabled_setting(self):
        emulator = self.emulator("1")
        with emulator.software_keyboard():
            pass
        emulator.run.assert_called_once_with(*READ)

    def test_restores_absent_or_disabled_setting_on_failure(self):
        for initial, restore in (("0", ("put", "secure", KEY, "0")), ("null", ("delete", "secure", KEY))):
            with self.subTest(initial=initial):
                emulator = self.emulator(initial, "", "1", "")
                with self.assertRaisesRegex(RuntimeError, "fixture failure"):
                    with emulator.software_keyboard():
                        emulator.run.assert_called_with(*ON)
                        raise RuntimeError("fixture failure")
                self.assertEqual([c.args for c in emulator.run.call_args_list],
                                 [READ, ON, READ, ("shell", "settings", *restore)])

    def test_does_not_overwrite_a_concurrent_change(self):
        emulator = self.emulator("null", "", "0")
        with emulator.software_keyboard():
            pass
        self.assertEqual([c.args for c in emulator.run.call_args_list], [READ, ON, READ])

    def test_refuses_physical_device_before_running_adb(self):
        with self.assertRaises(ValueError):
            Tablet("not-an-emulator")
