"""Check the isolated decoder probe's handling of macOS geometry lock flags."""

import unittest

from hp_decoder_match import passive_geometry_matches


class PassiveGeometryTests(unittest.TestCase):
    def test_missing_lock_flag_still_requires_same_visible_display(self):
        geometry = {'screenNumber': 71, 'onScreen': 1, 'sessionLocked': -1}
        self.assertTrue(passive_geometry_matches(geometry, 71))
        self.assertFalse(passive_geometry_matches(geometry, 72))
        self.assertFalse(passive_geometry_matches({**geometry, 'onScreen': 0}, 71))

    def test_explicit_lock_blocks_geometry(self):
        geometry = {'screenNumber': 71, 'onScreen': 1, 'sessionLocked': 0}
        self.assertTrue(passive_geometry_matches(geometry, 71))
        self.assertFalse(passive_geometry_matches({**geometry, 'sessionLocked': 1}, 71))


if __name__ == '__main__':
    unittest.main()
