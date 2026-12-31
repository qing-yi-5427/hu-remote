import json
import tempfile
import unittest
from pathlib import Path

from desktop_suite import HOME, profile_files, verify_home


class LauncherTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def prepare(self, name):
        folder = self.root / name
        language, expected, preference, source, _ = HOME[name]
        original = profile_files(folder, language, preference, source)
        if not preference:
            default = "dark" if source == "old" else "system"
            (folder / "appearance.json").write_text(json.dumps(default), encoding="utf-8")
        metrics = {
            "language": expected,
            "home_language_available": True,
            "home_connect_available": True,
            "window_pixels": [1110, 795],
            "readback_distinct_samples": 170,
            "licenses_entry_visible": True,
            "licenses_back_visible": True,
            "license_overview_items": 8,
            "license_complete_visible": True,
            "licenses_components": 20,
            "licenses_text_scrollable": True,
        }
        return folder, original, metrics

    def test_existing_profiles_and_global_preferences_are_preserved(self):
        for tag in HOME:
            folder, original, metrics = self.prepare(tag)
            self.assertFalse(verify_home(tag, folder, original, metrics))
            (folder / "profiles.json").write_bytes(b"[]")
            self.assertIn("profile file changed", verify_home(tag, folder, original, metrics))
            if original:
                self.assertTrue(all(not p["remember"] for p in json.loads(original)))

    def test_fallback_language_does_not_replace_the_saved_tag(self):
        folder, original, metrics = self.prepare("precedence")
        (folder / "language.json").write_bytes(b'"en"')
        (folder / "appearance.json").write_bytes(b'"dark"')
        self.assertEqual(
            verify_home("precedence", folder, original, metrics),
            ["appearance migration or priority", "language fallback changed"],
        )

    def test_require_accessible_launcher_and_notices(self):
        for tag, keys in [
            ("notices", ["license_complete_visible", "license_overview_items"]),
            ("licenses", ["licenses_text_scrollable", "licenses_components"]),
        ]:
            folder, original, metrics = self.prepare(tag)
            for key in [
                *keys,
                "licenses_entry_visible",
                "licenses_back_visible",
                "home_connect_available",
                "home_language_available",
                "window_pixels",
            ]:
                with self.subTest(tag=tag, key=key):
                    self.assertTrue(verify_home(tag, folder, original, {**metrics, key: None}))


if __name__ == "__main__":
    unittest.main()
