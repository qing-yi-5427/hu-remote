"""The standalone preview verifier needs no repository, keystore or device."""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch
from zipfile import ZipFile
import json
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
try:
    import check_delivery as delivery
    import prepare_delivery as prepare
finally:
    sys.path.pop(0)


BADGING = """package: name='top.qyvega.hu.nativeqa.preview' versionCode='3005' versionName='0.3.5'
minSdkVersion:'30'
targetSdkVersion:'35'
launchable-activity: name='top.qyvega.hu.MainActivity'
native-code: 'arm64-v8a' 'armeabi-v7a' 'x86_64'
"""


class DeliveryTests(TestCase):
    def test_application_variant_sdk_identity_and_complete_abis(self):
        valid = delivery.badging(BADGING)
        self.assertEqual(valid["versionCode"], 3005)
        self.assertEqual(delivery.badging(BADGING.replace("minSdk", "sdk")), valid)
        for invalid in (BADGING + "application-debuggable\n", BADGING + BADGING,
                        BADGING.replace(".nativeqa.preview", ""), BADGING.replace("30'", "31'"),
                        BADGING.replace("35'", "36'"), BADGING.replace("MainActivity", "Other"),
                        BADGING.replace("'arm64-v8a'", "'x86_64'")):
            with self.assertRaises(ValueError):
                delivery.badging(invalid)

    def test_wrong_core_or_unknown_build_inputs_cannot_be_staged(self):
        with patch.object(prepare, "git", side_effect=["a" * 40, "b" * 40, "core1", "core2"]):
            with self.assertRaisesRegex(ValueError, "basis"):
                prepare.revisions("a" * 40, "b" * 40)
        with patch.object(prepare, "git", side_effect=["a" * 40, "b" * 40, "core", "core", "", "x"]):
            with self.assertRaisesRegex(ValueError, "inputs"):
                prepare.revisions("a" * 40, "b" * 40)

    def test_browser_and_unexpected_media_assets_fail_the_offline_check(self):
        with TemporaryDirectory() as temp:
            apk = Path(temp) / delivery.APK
            for kind in ("ok", "extra", "dex", "script", "missing"):
                with ZipFile(apk, "w") as z:
                    for name in delivery.LIBS:
                        if kind != "missing" or name != delivery.LIBS[-1]:
                            z.writestr(name, b"synthetic")
                    z.writestr("assets/notices.txt", b"")
                    z.writestr("assets/strings.tsv", b"")
                    z.writestr("classes.dex", b"ok")
                    if kind == "extra":
                        z.writestr("assets/other.dat", b"x")
                    if kind == "script":
                        z.writestr("res/raw/example.JS", b"x")
                    if kind == "dex":
                        z.writestr("classes2.dex", b"Landroid/webkit/WebView;")
                if kind == "ok":
                    self.assertEqual(sorted(delivery.binaries(apk)), delivery.LIBS)
                else:
                    with self.assertRaises(ValueError):
                        delivery.binaries(apk)

    def test_expected_digest_detects_edited_scripts_and_replaced_checksums(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "verify").mkdir()
            for name in delivery.FILES:
                (root / name).write_bytes(b"fixture")
            manifest = dict(schema=1, candidate="q36", coreCommit="1" * 40, buildCommit="2" * 40,
                            release=False, android=delivery.badging(BADGING), jniSha256={},
                            checks=dict(coldUpgradeOnOfflineEmulator=True, physicalDeviceAcceptance=False,
                                        performanceAcceptance=False),
                            files={n: delivery.item(root / n) for n in (delivery.APK, delivery.SOURCE)})
            (root / "manifest.json").write_text(json.dumps(manifest), encoding="utf8")
            sums = root / "SHA256SUMS"
            sums.write_bytes(delivery.inventory(root))
            pin = delivery.sha(sums)
            with patch.object(delivery, "binaries", return_value={}), patch.object(delivery, "sources"), \
                    patch.object(delivery, "sdk_metadata", return_value=manifest["android"]) as sdk:
                self.assertEqual(delivery.verify(root, pin), manifest)
                sdk.assert_called_once()
                (root / "verify/apk_signatures.py").write_bytes(b"changed")
                with self.assertRaisesRegex(ValueError, "inventory"):
                    delivery.verify(root, pin)
                sums.write_bytes(delivery.inventory(root))
                with self.assertRaisesRegex(ValueError, "SHA256SUMS"):
                    delivery.verify(root, pin)
