"""The comparison fixture must feed the same pixels to both clients."""
import struct
import unittest

import mac_fixture as mac


class PixelOrder(unittest.TestCase):
    def check_pair(self, legacy, native):
        self.assertEqual(legacy[:4], native[:4])
        offset = 4
        for _ in range(int.from_bytes(legacy[2:4], 'big')):
            self.assertEqual(legacy[offset:offset+12], native[offset:offset+12])
            x, y, w, h, encoding = struct.unpack_from('>HHHHi', legacy, offset)
            offset += 12
            if encoding == 1101:
                offset += 20
                self.assertEqual(legacy[offset:offset+16], mac.PIXEL_FORMAT)
                self.assertEqual(native[offset:offset+16], mac.BGRX)
                offset += 16
                continue
            self.assertEqual(encoding, 0)
            end = offset + w * h * 4
            for i, j in enumerate((2, 1, 0, 3)):
                self.assertEqual(legacy[offset+i:end:4], native[offset+j:end:4], (x, y, i, j))
            offset = end
        self.assertEqual(len(legacy), offset)
        self.assertEqual(len(native), offset)

    def test_reference_and_all_markers(self):
        self.check_pair(mac.picture(), mac.picture(mac.BGRX))
        for frame in range(128):
            self.check_pair(mac.numbered_motion(frame), mac.numbered_motion(frame, mac.BGRX))
        for grid, period in ((False, 120), (True, 126)):
            for slot in range(period):
                self.check_pair(mac.motion_tile(slot, grid), mac.motion_tile(slot, grid, mac.BGRX))
