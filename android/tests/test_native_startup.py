"""Strict startup schedule tests. These run without a device."""

import unittest
from io import BytesIO
from unittest.mock import Mock

if __package__:
    from . import native_startup as startup
else:
    import native_startup as startup


def verified():
    rows = {}
    for case in startup.CASES.values():
        duration = 5000 if case in startup.CONSOLE else 10000
        rows[case] = [
            {
                "encrypted": True,
                "grant": case not in startup.PENDING,
                "error": False,
                "highPerformance": True,
                "durationMs": duration,
                "redialGapMs": None,
                "switchMs": 5000 if case == "auto-in-place" else None,
            }
        ]
        if case in startup.TWO:
            rows[case].append(
                {**rows[case][0], "redialGapMs": 6000, "highPerformance": case != "h264-reconnect"}
            )
    return rows


class StartupTests(unittest.TestCase):
    def test_expected_rows(self):
        self.assertEqual(startup.failures(verified()), [])

    def test_missing_encryption_changed_dial_and_premature_grace_all_fail(self):
        for case, field, value in (
            ("hevc-timeout", "encrypted", False),
            ("auto-pending", "grant", True),
            ("hevc-timeout", "redialGapMs", 2000),
            ("hevc-timeout", "highPerformance", False),
            ("h264-denied", "switchMs", 5000),
            ("hevc-denied", "switchMs", 5000),
            ("h264-reconnect", "highPerformance", True),
            ("auto-in-place", "switchMs", 0),
            ("auto-pending", "durationMs", 5000),
            ("auto-pending", "durationMs", 14000),
        ):
            rows = verified()
            rows[case][-1][field] = value
            with self.subTest(case=case, field=field):
                self.assertTrue(startup.failures(rows))

    def test_missing_extra_and_replayed_dials(self):
        rows = verified()
        del rows["h264-denied"]
        rows["hevc-timeout"] *= 2
        rows["auto-in-place"].clear()
        self.assertEqual(
            set(startup.failures(rows)),
            {
                "h264-denied/count",
                "hevc-timeout/count",
                "auto-in-place/count",
            },
        )

    def test_first_encrypted_request_is_consumed_exactly_once(self):
        server = startup.Silent(Mock(), Mock(), "h264-denied")
        data = BytesIO(b"\x1d\0\0\x08\0\x01" + bytes(6) + b"next")
        server.read = data.read
        server.encrypted_virtual_request()
        self.assertTrue(server.stats["virtual"] and server.stats["virtualRequest"])
        self.assertEqual(server.stats["encryptedVirtual"], 1)
        self.assertEqual(data.read(), b"next")
        with self.assertRaises(startup.mac.ProtocolError):
            server.dispatch(b"\x1d\0\0\x08\0\x01" + bytes(6))

    def test_malformed_or_misordered_encrypted_request_never_grants_a_route(self):
        for packet in (bytes([10, 0, 0, 0]), b"\x1d\0\0\0", b"\x1d\0\0\x08" + bytes(8)):
            server = startup.Silent(Mock(), Mock(), "h264-denied")
            server.read = BytesIO(packet).read
            with self.assertRaises(startup.mac.ProtocolError):
                server.encrypted_virtual_request()
            self.assertFalse(server.stats["virtual"])
            self.assertNotIn("encryptedVirtual", server.stats)

    def test_preselected_route_forbids_control_and_payloads(self):
        server = startup.Silent(Mock(), Mock(), "h264-denied")
        server.dispatch(bytes([10, 0, 0, 0]))
        for packet in [bytes([10, 0, 0, 1]), b"\x17", b"\x1f", b"\x22", b"\x02\0\0\0"]:
            with self.assertRaises(startup.mac.ProtocolError):
                server.dispatch(packet)

    def test_unapproved_ordinary_switch_in_explicit_hevc_is_rejected(self):
        server = startup.Silent(Mock(), Mock(), "hevc-denied")
        with self.assertRaises(startup.mac.ProtocolError):
            server.dispatch(b"\x02\0\0\x01\0\0\0\0")

    def test_monitor_sequence_rejects_stale_index_and_allows_all_displays(self):
        session = startup.AndroidMonitors(Mock(), Mock())
        session.paint = Mock()
        session.send = Mock()
        session.stats["encrypted"] = True

        def select(d):
            return bytes([13, int(d is None), 0, 0]) + startup.mac.u32(d or 0)

        self.assertEqual(startup.Monitors.sequence, (31, 50, 150, 142, 231, None))
        first_key = bytes((4, 1, 0, 0)) + startup.mac.u32(65)
        with self.assertRaises(startup.mac.ProtocolError):
            session.dispatch(first_key)
        session.dispatch(select(31))
        with self.assertRaises(startup.mac.ProtocolError):
            session.dispatch(select(50))
        with self.assertRaises(startup.mac.ProtocolError):
            session.dispatch(bytes((4, 0, 0, 0)) + startup.mac.u32(65))
        for key in (65, 233, 0x0100754C, 0x0101F600, 65293, 65289, *([46] * 50)):
            for pressed in (1, 0):
                session.dispatch(bytes((4, pressed, 0, 0)) + startup.mac.u32(key))
        self.assertEqual(session.typed, 112)
        with self.assertRaises(startup.mac.ProtocolError):
            session.dispatch(first_key)
        for selected in startup.Monitors.sequence[1:-1]:
            session.dispatch(select(selected))
        with self.assertRaises(startup.mac.ProtocolError):
            session.dispatch(select(242))
        rows = verified()
        rows["monitors"] = [session.record(None)]
        self.assertEqual(startup.failures(rows), ["monitors/selection"])
        session.dispatch(select(None))
        rows["monitors"] = [session.record(None)]
        self.assertEqual(startup.failures(rows), [])
        rows["monitors"][0].pop("confirmedEdges")
        self.assertEqual(startup.failures(rows), ["monitors/typing"])

    def test_no_legacy_or_unscoped_host_route(self):
        tablet = Mock(native=False)
        with self.assertRaises(ValueError), startup.fixture(tablet):
            self.fail("Requires native emulator")
        tablet.map.assert_not_called()
