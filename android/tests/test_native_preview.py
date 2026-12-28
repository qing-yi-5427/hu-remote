"""Guards for launching one newly-installed non-debuggable native preview."""

import json
from unittest import TestCase
from unittest.mock import Mock, patch

if __package__:
    from . import native_preview as preview
else:
    import native_preview as preview


def home(package):
    return f"""
    <hierarchy>
      <node package="{package}" class="android.widget.TextView" text="private"/>
      <node package="{package}" class="android.widget.TextView" text="two" enabled="true" clickable="true"/>
    </hierarchy>
    """


class NativePreviewGuards(TestCase):
    def test_manifest_requires_exact_qa_application_and_native_entry(self):
        good = f'A: package="{preview.APP}"\nA: android:name="top.qyvega.hu.MainActivity"'
        preview.verify_manifest(good)
        for value in (good + " android:debuggable", good.replace(preview.APP, "top.qyvega.hu"),
                      good.replace("MainActivity", "Other")):
            with self.assertRaises(preview.probe.ProbeError):
                preview.verify_manifest(value)

    def test_a_native_home_is_required_and_text_is_not_exported(self):
        value = home(preview.APP)
        self.assertEqual(preview.home_counts(value), dict(nodes=2, labels=2, controls=1))
        for bad in (home("unrelated"), value.replace('clickable="true"', ''),
                    value.replace("</hierarchy>", f'<node package="{preview.APP}" class="android.webkit.WebView"/>'
                                  "</hierarchy>")):
            with self.assertRaises(preview.probe.ProbeError):
                preview.home_counts(bad)

    def test_preexisting_app_or_retained_package_prevents_installation(self):
        device = Mock(emulator=True)
        device.shell.side_effect = ["x86_64", "UserInfo{0}", "enabled", "0", "package:" + preview.APP]
        device.adb.return_value = ""
        with self.assertRaisesRegex(preview.probe.ProbeError, "already present"):
            preview.run(device, {})
        device.adb.assert_called_once_with("reverse", "--list")

    def test_upgrade_requires_a_digest_match_and_never_uninstalls(self):
        device = Mock()
        previous = preview.APK
        with patch.object(preview, "verify_device"), patch.object(preview.probe, "run"), \
                patch.object(preview.probe, "aapt"), patch.object(preview, "verify_manifest"), \
                patch.object(preview.upgrade, "digest", return_value="expected"), \
                patch.object(preview.upgrade, "installed", return_value="different") as installed:
            with self.assertRaisesRegex(preview.probe.ProbeError, "differs"):
                preview.run(device, {}, previous)
            device.adb.assert_not_called()
            installed.return_value = "expected"
            device.adb.side_effect = ["Success", "Status: ok\nLaunchState: COLD", home(preview.APP)]
            device.shell.return_value = preview.ENTRY
            record = {}
            preview.run(device, record, previous)
            self.assertTrue(record["retained"] and record["passed"] and record["cold"])
            self.assertEqual(device.adb.call_args_list[0].args[:2], ("install", "-r"))
            self.assertNotIn("uninstall", [call.args[0] for call in device.adb.call_args_list])

    def test_rollback_requires_the_verified_prior_digest_and_preserves_data(self):
        device, target, proof = Mock(), preview.APK.with_name("prior.apk"), Mock()
        record = dict(passed=True, emulator=True, unchanged=True, apkAndSourceSha256={"app-preview.apk": "a" * 64})
        proof.read_bytes.return_value = json.dumps(record).encode()
        with self.assertRaisesRegex(preview.probe.ProbeError, "requires"):
            preview.run(device, {}, rollback=target)
        with patch.object(preview, "verify_device"), patch.object(preview.probe, "run"), \
                patch.object(preview.probe, "aapt"), patch.object(preview, "verify_manifest"), \
                patch.object(preview.upgrade, "digest", side_effect=lambda p: ("b" if p == target else "c") * 64), \
                patch.object(preview.upgrade, "installed", side_effect=["c" * 64, "b" * 64, "b" * 64]):
            with self.assertRaisesRegex(preview.probe.ProbeError, "differs"):
                preview.run(device, {}, rollback=target, reference=proof)
            device.adb.assert_not_called()
            record["apkAndSourceSha256"]["app-preview.apk"] = "b" * 64
            proof.read_bytes.return_value = json.dumps(record).encode()
            device.adb.side_effect = ["Success", "Status: ok\nLaunchState: COLD", home(preview.APP)]
            device.shell.return_value = preview.ENTRY
            receipt = {}
            preview.run(device, receipt, rollback=target, reference=proof)
            self.assertEqual(receipt["priorSha256"], "c" * 64)
            self.assertEqual(receipt["apkSha256"], "b" * 64)
            self.assertTrue(receipt["cold"] and receipt["retained"])
            self.assertEqual(device.adb.call_args_list[0].args, ("install", "-r", "--user", "0", str(target)))

    def test_unconfirmed_cold_start_fails_while_retaining_the_upgraded_package(self):
        device = Mock()
        with patch.object(preview, "verify_device"), patch.object(preview.probe, "run"), \
                patch.object(preview.probe, "aapt"), patch.object(preview, "verify_manifest"), \
                patch.object(preview.upgrade, "digest", return_value="expected"), \
                patch.object(preview.upgrade, "installed", return_value="expected"):
            device.adb.side_effect = ["Success", "Status: ok\nLaunchState: WARM"]
            record = {}
            with self.assertRaisesRegex(preview.probe.ProbeError, "cold"):
                preview.run(device, record, preview.APK)
            self.assertTrue(record["retained"])
            device.shell.assert_called_once_with("am", "force-stop", "--user", "0", preview.APP)

    def test_mismatched_installed_digest_never_opens_or_removes_the_package(self):
        device = Mock()
        device.adb.return_value = "Success"
        with patch.object(preview, "verify_device"), patch.object(preview.probe, "run"), \
                patch.object(preview.probe, "aapt"), patch.object(preview, "verify_manifest"), \
                patch.object(preview.upgrade, "digest", return_value="expected"), \
                patch.object(preview.upgrade, "installed", return_value="different"):
            with self.assertRaisesRegex(preview.probe.ProbeError, "refusing"):
                preview.run(device, {})
        self.assertEqual(device.adb.call_count, 1)
        self.assertEqual(device.adb.call_args.args[0], "install")
