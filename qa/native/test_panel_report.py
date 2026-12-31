"""Fault injection for the in-session native menu driver."""

import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from panel_report import NAMES, inspect_panels
from PIL import Image


class Panels(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.out = Path(folder.name)
        self.rows = []
        for i, name in enumerate(NAMES):
            image = Image.new("RGB", (640, 537), (10, 15, 20 + i))
            image.paste("white", box=(10, 220, 160, 300))
            image.save(self.out / f"{name}.png")
            self.rows.append(
                {
                    "name": name,
                    "size": [640, 537],
                    "exchange": name if i < 3 else None,
                    "input": name == "input",
                    "input_blocked": name == "input",
                    "ok": True,
                    "drag": 28,
                    "full": False,
                    "mini": False,
                    "display": False,
                    "diagnostics": False,
                    "popup": False,
                }
            )

    def inspect(self):
        report = {
            "chrome": {"samples": self.rows, "done": True},
            "content_px": [640, 480],
            "ended": False,
            "retries": 0,
        }
        (self.out / "window.json").write_text(json.dumps(report), encoding="utf8")
        return inspect_panels(self.out, [640, 480])

    def test_complete(self):
        self.assertEqual(self.inspect(), [])

    def test_repeated_wrong_or_open_panel(self):
        for i, key, value in [
            (1, "exchange", "upload"),
            (2, "popup", True),
            (4, "input_blocked", True),
        ]:
            previous = self.rows[i][key]
            self.rows[i][key] = value
            self.assertTrue(self.inspect())
            self.rows[i][key] = previous
        self.rows.reverse()
        self.assertTrue(self.inspect())

    def test_match_content_below_title_bar(self):
        with Image.open(self.out / "input.png") as img:
            img.paste("black", box=(0, 0, 640, 57))
            img.save(self.out / "upload.png")
        self.assertEqual(len(self.inspect()), 1)

    def test_blank_missing_and_toolbar_only(self):
        Image.new("RGB", (640, 537)).save(self.out / "clipboard.png")
        (self.out / "download.png").unlink()
        Image.new("RGB", (640, 57)).save(self.out / "input.png")
        self.assertEqual(len(self.inspect()), 3)


if __name__ == "__main__":
    unittest.main()
