import copy
import unittest

from fullscreen_modes import verdict


def trace(dpi=144, primary=False, maximized=False):
    x = 0 if primary else -3840
    y = 0 if primary else -720
    other = 3840 if primary else 0
    target = dict(bounds=[x, y, x + 3840, y + 2160], primary=primary,
                  pixels=[3840, 2160], hz=100, dpi=dpi)
    hd = dict(bounds=[other, 0, other + 1920, 1080], primary=not primary,
              pixels=[1920, 1080], hz=60, dpi=96)
    bounds = [x, y, x + 3840, y + 2090] if maximized else [x + 250, y + 180, x + 1950, y + 1200]
    before = dict(displays={"4K": target, "HD": hd}, window=dict(
        display="4K", bounds=bounds, maximized=maximized, dpi=dpi))
    during = copy.deepcopy(before)
    during["window"].update(bounds=target["bounds"].copy(), maximized=False)
    return [before, during, copy.deepcopy(before)]


class FullscreenModes(unittest.TestCase):
    def test_mixed_displays(self):
        for dpi in (96, 120, 144, 192):
            for primary in (False, True):
                for maximized in (False, True):
                    with self.subTest(dpi=dpi, primary=primary, maximized=maximized):
                        self.assertEqual(verdict(trace(dpi, primary, maximized)), [])

    def test_issue_6_and_transient_or_refresh_only_failures(self):
        for index in (1, 2):
            for update in (dict(pixels=[1920, 1080], hz=60), dict(hz=60), dict(dpi=96)):
                samples = trace()
                samples[index]["displays"]["4K"].update(update)
                self.assertIn("Windows display mode", verdict(samples)[0])

    def test_other_monitor_and_window_only(self):
        samples = trace()
        samples[-1]["displays"]["HD"]["hz"] = 59
        self.assertIn("Windows display mode", verdict(samples)[0])
        samples = trace()
        samples[-1]["window"].update(display="HD", dpi=96)
        self.assertIn("window changed monitor", verdict(samples))
        self.assertFalse(any("Windows display" in e for e in verdict(samples)))

    def test_no_false_pass_without_fullscreen_or_refresh(self):
        samples = trace()
        self.assertTrue(verdict(samples[::2]))
        self.assertTrue(verdict(samples[:2]))
        for sample in samples:
            sample["displays"]["4K"]["hz"] = 0
        self.assertTrue(verdict(samples))


if __name__ == "__main__":
    unittest.main()
