"""No-device guard tests for the isolated in-place update."""

import unittest
from unittest.mock import Mock

import native_upgrade as upgrade


class UpgradeGuards(unittest.TestCase):
    def test_package_allowlist_is_exact(self):
        for name in (upgrade.APP, upgrade.TEST):
            self.assertEqual(upgrade.package_name(f'    A: package="{name}"'), name)
        for name in (
            "top.qyvega.hu",
            "top.qyvega.hu.debug",
            "top.qyvega.hu.nativeqa.debug",
            upgrade.TEST + ".other",
            "",
            "unexpected",
        ):
            with self.assertRaises(upgrade.probe.ProbeError):
                upgrade.package_name(f'    A: package="{name}"')

    def test_existing_application_or_retained_data_blocks_setup(self):
        device = Mock()
        device.shell.return_value = ""
        self.assertTrue(upgrade.absent(device))
        for name in (upgrade.APP, upgrade.TEST):
            device.shell.return_value = "package:" + name
            self.assertFalse(upgrade.absent(device))
            self.assertIn("-u", device.shell.call_args.args)

    def test_installation_must_be_scoped_to_expected_application(self):
        device = Mock()
        for value in (
            "",
            "package:/data/app/other/base.apk",
            f"package:/data/app/{upgrade.APP}-x/../base.apk",
        ):
            device.shell.return_value = value
            with self.assertRaises(upgrade.probe.ProbeError):
                upgrade.installed(device, upgrade.APP)
        device.shell.side_effect = [f"package:/data/app/~~X/{upgrade.APP}-Abc123=/base.apk", "abc test"]
        self.assertEqual(upgrade.installed(device, upgrade.APP), "abc")

    def test_login_mismatch_must_stop_before_authentication(self):
        result = {"authenticated": False, "encrypted": False, "phase": "checking-identity", "closed": True}
        self.assertEqual(upgrade.login_result(result), "identity")
        for key, value in (
            ("error", "failed"),
            ("closed", False),
            ("phase", "opening"),
            ("authenticated", True),
            ("encrypted", True),
        ):
            self.assertEqual(upgrade.login_result({**result, key: value}), "failed")
        result.update(authenticated=True, encrypted=True, frames=1)
        self.assertEqual(upgrade.login_result(result), "ready")
        result["frames"] = 0
        self.assertEqual(upgrade.login_result(result), "failed")
