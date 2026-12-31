"""Independent checks of the synthetic guest-approval transcript."""

import socket
from contextlib import ExitStack
from copy import deepcopy
from unittest import TestCase
from unittest.mock import patch

if __package__:
    from . import native_guest
else:
    import native_guest


def record(case):
    grant = case in native_guest.guest.GRANTED
    control = case in ("control", "control-disconnect")
    request = case != "control-unsupported"
    count = int(case == "control")
    return dict(
        case=case, requested=request, scheme=(31 if case.startswith("observe") else 32) if request else 0,
        modes=[int(control)] if grant else [], authenticated=grant, encrypted=grant, frames=int(grant),
        other=False, held=0, keyDown=count, keyUp=count,
    )


class Approval(TestCase):
    def setUp(self):
        self.rows = list(map(record, native_guest.guest.CASES))

    def test_every_case_once(self):
        self.assertEqual(native_guest.failures(self.rows), [])
        for subset in (self.rows[1:], self.rows + self.rows[-1:], self.rows[::-1]):
            self.assertIn("scenario-order", native_guest.failures(subset))

    def test_wrong_request_or_unauthorized_action_cannot_pass(self):
        for index, row in enumerate(self.rows):
            for key in ("requested", "scheme", "authenticated", "encrypted", "frames",
                        "held", "other", "keyDown", "keyUp", "modes"):
                with self.subTest(case=row["case"], field=key):
                    changed = deepcopy(self.rows)
                    changed[index][key] = [1 - row[key][0]] if key == "modes" and row[key] else (
                        [0] if key == "modes" else int(not row[key])
                    )
                    self.assertTrue(native_guest.failures(changed))

    def test_control_readonly_never_briefly_grants_input(self):
        row = next(r for r in self.rows if r["case"] == "control-readonly")
        row["modes"].insert(0, 1)
        self.assertIn("control-readonly/mode", native_guest.failures(self.rows))

    def test_witness_distinguishes_pending_from_authenticated_progress(self):
        def request(peer, case, **kwargs):
            peer.stats.update(request=True, scheme=31, phase="pending")
            peer.report()
            peer.stats.update(authenticated=True, phase="session-select")
            peer.report()
            peer.stats.update(encrypted=True, phase="streaming", modes=[0])
            peer.report()

        with ExitStack() as resources:
            ui, server = map(resources.enter_context, socket.socketpair())
            ui.settimeout(0.2)
            server.settimeout(0.2)
            ui.sendall(bytes([1, 2, 3, 4]))
            with (
                patch.object(native_guest.Peer, "request", request),
                patch.object(native_guest.Peer, "frame"),
                patch.object(native_guest.Peer, "drain"),
            ):
                row = native_guest.run_case(server, None, native_guest.guest.CASES.index("observe"))
                self.assertTrue(row["requested"] and row["encrypted"])
                self.assertEqual([ui.recv(1) for _ in range(3)], [b"\x01", b"\x02", b"\x03"])

    def test_control_key_must_be_encrypted_paired_and_exact(self):
        peer = native_guest.Peer(None, None, lambda: None)
        down = bytes.fromhex("04 01 00 00 00 00 ff c5")
        up = bytes.fromhex("04 00 00 00 00 00 ff c5")
        with self.assertRaises(native_guest.mac.ProtocolError):
            peer.key_event(down)
        peer.stats["encrypted"] = True
        for invalid in (up, down[:-1] + b"\xc4"):
            with self.assertRaises(native_guest.mac.ProtocolError):
                peer.key_event(invalid)
        peer.key_event(down)
        with self.assertRaises(native_guest.mac.ProtocolError):
            peer.key_event(down)
        peer.key_event(up)
        self.assertEqual(peer.stats["held"], 0)
