"""Independent integer oracle and error cases for synthetic Android samples."""

import json
from unittest import TestCase

if __package__:
    from . import media_colors as colors
    from . import probe
else:
    import media_colors as colors
    import probe


# Patches YUV = (104,90,193), (160,161,55), (28,128,128), (218,128,128).
RGB = {
    (1, 0): (0xDB4C16, 0x25C8ED, 0x0E0E0E, 0xEBEBEB),
    (1, 1): (0xCE5121, 0x2DBCDD, 0x1C1C1C, 0xDADADA),
    (6, 0): (0xCE411A, 0x33D6EA, 0x0E0E0E, 0xEBEBEB),
    (6, 1): (0xC34725, 0x3AC9DA, 0x1C1C1C, 0xDADADA),
}


def payload(default):
    row = {
        "passed": True,
        "stage": "done",
        "jni": True,
        "emulator": True,
        "matrixSets": 6,
        "releaseErrors": 0,
        "codecError": 0,
        "hardware": False,
        "planarHevc": True,
    }
    for matrix, full in colors.LABELS:
        for index, pixel in enumerate(RGB[(default if matrix == 2 else matrix, full)]):
            row[f"rgb_{matrix}_{full}_{index}"] = pixel
    return row


def sample(row, case="matrix-hevc444"):
    raw = f"INSTRUMENTATION_RESULT: huProbe={json.dumps(row)}\nINSTRUMENTATION_CODE: -1"
    return probe.sample(raw, case, True)


class MediaColors(TestCase):
    def test_chroma_luma_and_range_independently_distinguishable(self):
        for (matrix, full), patches in RGB.items():
            reference = {"matrix": matrix, "full": full, "maxError": 0}
            self.assertEqual(colors.classify(patches), reference)
            almost = [patch + 3 for patch in patches]
            self.assertEqual(colors.classify(almost), dict(reference, maxError=3))

    def test_unspecified_matrix_reports_what_was_actually_seen(self):
        for default in (1, 6):
            row = sample(payload(default))
            self.assertTrue(row["passed"])
            for full in (0, 1):
                self.assertEqual(row["colors"][f"2_{full}"]["matrix"], default)
                self.assertEqual(row["colors"][f"2_{full}"]["full"], full)

    def test_wrong_stated_matrix_or_range_must_fail_with_evidence(self):
        for matrix, full, observed in ((1, 1, (6, 1)), (6, 0, (1, 0)), (2, 1, (6, 0))):
            row = payload(1)
            for i, pixel in enumerate(RGB[observed]):
                row[f"rgb_{matrix}_{full}_{i}"] = pixel
            result = sample(row)
            self.assertFalse(result["passed"])
            info = result["colors"][f"{matrix}_{full}"]
            self.assertFalse(info["matches"])
            self.assertEqual((info["matrix"], info["full"]), observed)
        row = payload(6)
        row["rgb_2_0_2"] += 4
        self.assertFalse(sample(row)["passed"])

    def test_unsupported_readbacks_do_not_turn_into_a_functional_pass(self):
        row = payload(1)
        self.assertTrue(sample(dict(row, planeSlots=True), "matrix-planes")["passed"])
        with self.assertRaises(probe.ProbeError):
            sample(row, "matrix-planes")
        for case in ("matrix-avc", "matrix-legacy", "matrix-hevc420"):
            self.assertTrue(sample(dict(row, planarHevc=False), case)["passed"])
            with self.assertRaises(probe.ProbeError):
                sample(row, case)
        for invalid in (
            dict(row, matrixSets=5),
            dict(row, releaseErrors=1),
            dict(row, rgb_1_0_2=0x1000000),
            dict(row, rgb_1_0_2=True),
            dict(row, rgb_4_1_1=32),
            dict(row, hardware=True),
            {k: v for k, v in row.items() if k != "rgb_6_1_3"},
        ):
            with self.assertRaises(probe.ProbeError):
                sample(invalid)

    def test_patch_offsets_match_raw_i420_and_i444(self):
        for full_chroma in (False, True):
            source = colors.raster(full_chroma)
            offset = 0
            for index, patch in enumerate(colors.PATCHES):
                for channel, value in enumerate(patch):
                    step = 1 if full_chroma or channel == 0 else 2
                    width, height = colors.WIDTH // step, colors.ROWS // step
                    center = offset + width * (height // 2)
                    self.assertEqual(source[center + width // 2], value)
                    self.assertEqual(source[center + 36 // step], colors.MARKERS[index][channel])
                    if full_chroma:
                        self.assertEqual(source[center + 102], colors.MARKERS[0][channel])
                        self.assertEqual(source[center + 103], colors.MARKERS[3][channel])
                    offset += width * height
            self.assertEqual(offset, len(source))
