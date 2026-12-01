"""Deterministic regressions for matched HEVC source and color reference math."""

from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from hevc_color_reference import fp16_step, matched_sources, p3_from_yuv, reference_rgb, source_profiles, unorm8, unorm8_linear_bounds


class HevcColorReferenceTests(unittest.TestCase):
    def test_neutral_full_range_and_display_p3_unorm_storage(self):
        self.assertEqual(p3_from_yuv((0, 128, 128)), (0, 0, 0))
        for component in reference_rgb((255, 128, 128), 'webgl-p3'):
            self.assertAlmostEqual(component, 1.0, places=7)
        self.assertEqual(unorm8(.5), 128/255)
        self.assertEqual(unorm8(-.01), 0)
        self.assertEqual(unorm8(1.04), 1)

    def test_native_keeps_the_real_comb_overshoot_that_unorm_clips(self):
        pixel = (130, 202, 53)
        self.assertAlmostEqual(p3_from_yuv(pixel)[2], 1.0482917647, places=9)
        native = reference_rgb(pixel, 'native-fp16')
        shared = reference_rgb(pixel, 'webgl-p3')
        self.assertAlmostEqual(native[2] - shared[2], .1246, places=3)
        bounded = reference_rgb(pixel, 'native-fp16-bounded')
        self.assertGreater(native[2], bounded[2])
        self.assertGreater(bounded[2], 1, 'a valid bounded P3 color can still extend scRGB')
        self.assertLess(abs(shared[2] - bounded[2]), .001)

    def test_storage_budget_uses_actual_target_precision(self):
        pixel = (130, 202, 53)
        self.assertEqual(unorm8_linear_bounds(pixel, 'native-fp16-bounded'), (0, 0, 0))
        self.assertGreater(unorm8_linear_bounds(pixel, 'webgl-p3')[2], 0)
        self.assertEqual(fp16_step(3.25), 2**-9)
        self.assertEqual(fp16_step(0), 2**-24)

    def test_samples_join_on_source_identity_instead_of_position(self):
        first = {'window':{'syntheticColorsBySourceId':{'0':'first', '4':'shared-four', '8':'shared-eight'}}}
        second = {'window':{'syntheticColorsBySourceId':{'4':'native-four', '9':'last'}}}
        self.assertEqual(matched_sources(first, second), {4:('shared-four','native-four')})

    @staticmethod
    def software_roi(don):
        plane_length = 2*432
        planes = [bytearray(plane_length), bytearray([128])*plane_length, bytearray([128])*plane_length]
        for bit in range(13):
            if don & (1 << bit):
                planes[0][20+32*bit] = 235
        for channel, code in zip(planes, (130, 202, 53), strict=True):
            channel[432] = code
        return b''.join(planes)

    def test_software_roi_checks_all_four_embedded_ids_before_using_pixels(self):
        output = b''.join(self.software_roi(don) for don in range(4, 8))
        with patch('hevc_color_reference.subprocess.run', return_value=SimpleNamespace(stdout=output)):
            selected = source_profiles(Path('synthetic.hevc'), [1])
            self.assertEqual(list(selected), [4, 5, 6, 7])
            self.assertEqual(selected[4]['comb'][0], (130, 202, 53))
            self.assertEqual(selected[4]['white'], (235, 128, 128))
        swapped = b''.join(self.software_roi(don) for don in [4, 6, 5, 7])
        with patch('hevc_color_reference.subprocess.run', return_value=SimpleNamespace(stdout=swapped)):
            with self.assertRaisesRegex(RuntimeError, 'DON marker'):
                source_profiles(Path('synthetic.hevc'), [1])


if __name__ == '__main__':
    unittest.main()
