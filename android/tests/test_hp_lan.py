"""No device, LAN, real account, or prebuilt media is needed."""
from contextlib import ExitStack, contextmanager, redirect_stderr, redirect_stdout
from io import StringIO
import os
from pathlib import Path
import socket
import struct
import sys
import unittest
from unittest.mock import MagicMock, Mock, patch

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import padding
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

with patch.object(sys, "path", [str(Path(__file__).parent), *sys.path]):
    import hp_lan as lan
    import mac_fixture as mac


DISPLAY = struct.pack(">BBH", 29, 0, 0)
REQUEST = struct.pack(">BBHHHI", 18, 0, 1, 1, 1, 1)
ACK = struct.pack(">BBHHH", 18, 0, 2, 1, 0)


def encodings(*codes):
    return struct.pack(">BBH", 2, 0, len(codes)) + b"".join(mac.u32(n) for n in codes)


class LoginTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.key = lan.hp.rsa.generate_private_key(public_exponent=65537, key_size=2048)

    @contextmanager
    def peer(self, setup, kind=lan.Synthetic, preselected=False):
        # Only the fixture's own disposable key and synthetic account. Queue
        # the bounded test conversation before invoking the real login parser.
        server, client = socket.socketpair()
        with server, client:
            client.settimeout(1)
            session = (kind(server, self.key, lambda: None) if kind is mac.Session else
                       kind(server, self.key, lambda: None, Mock(ports=(31000, 31001)),
                            (1920, 1080), {}, 5, 1))
            if preselected:
                session.preselected = True
            secret = os.urandom(16)
            fields = b"fixture".ljust(64, b"\0") + b"fixture-pass".ljust(64, b"\0")
            cipher = Cipher(algorithms.AES(secret), modes.ECB()).encryptor()
            wrapped = self.key.public_key().encrypt(secret, padding.PKCS1v15())
            record = (b"\x01\0RSA1\0\x01" + cipher.update(fields) + cipher.finalize()
                      + struct.pack("<H", len(wrapped)) + wrapped)
            selection = b"" if preselected else struct.pack(">HH4xB65x", 72, 1, 2 if session.high_performance else 0)
            client.sendall(mac.BANNER + b"\x21\0\0\0\x0a\x01\0RSA1\0\0\0\0" +
                           mac.u32(len(record)) + record + b"\xc1" + selection + setup)
            client.shutdown(socket.SHUT_WR)
            yield session, client

    def test_public_key_format_selection_and_both_negotiation_orders(self):
        full = encodings(1103, 1010, 1110)
        for kind, preselected, setup in [
            (mac.Session, False, encodings(1103) + REQUEST),
            (lan.hp.HighPerformance, False, DISPLAY + full + REQUEST),
            (lan.Synthetic, False, DISPLAY + full + REQUEST),
            (lan.Synthetic, True, DISPLAY + full + REQUEST),
            (lan.Synthetic, True, REQUEST + DISPLAY + encodings(1010, 1110)),
        ]:
            with self.subTest(kind=kind.__name__, preselected=preselected, request_first=setup.startswith(REQUEST)), \
                    self.peer(setup + ACK, kind, preselected) as (session, client):
                session.login()
                self.assertTrue(session.stats["authenticated"] and session.stats["encrypted"])
                self.assertEqual(session.stats["virtual"], session.high_performance)

                def read(n):
                    return lan.hp.read_exact(client, n)

                self.assertEqual(read(14), mac.BANNER + b"\x01\x21")
                fmt = (serialization.PublicFormat.SubjectPublicKeyInfo if kind is lan.Synthetic
                       else serialization.PublicFormat.PKCS1)
                der = self.key.public_key().public_bytes(serialization.Encoding.DER, fmt)
                self.assertEqual(read(10), mac.u32(len(der)+6) + b"\x01\0\0\0" + mac.u16(len(der)))
                self.assertEqual(read(len(der)), der)
                self.assertEqual(read(8), bytes(8))
                name = read(mac.number(read(24)[-4:]))
                self.assertEqual(mac.number(name[2:6]), 2 if preselected else 6)
                if not preselected:
                    self.assertEqual(read(20), struct.pack(">HHIIHHI", 10, 1, 7, 0, 6, 1, 0))
                self.assertEqual(read(20), mac.update(struct.pack(">HHHHiI", 0, 0, 0, 0, 1103, 1)))
                self.assertEqual(len(read(32)), 32)
                if session.high_performance:
                    session.frame()
                    self.assertEqual(session.stats["phase"], "waiting-offer")

    def test_default_mode_still_requires_explicit_encoding_before_request(self):
        for kind in (mac.Session, lan.hp.HighPerformance, lan.Synthetic):
            for setup in [encodings(1010, 1110) + REQUEST, REQUEST + encodings(1103, 1010, 1110)]:
                with self.subTest(kind=kind.__name__), self.peer(DISPLAY + setup + ACK, kind) as (session, _):
                    with self.assertRaises(mac.ProtocolError):
                        session.login()
                    self.assertTrue(session.stats["authenticated"])
                    self.assertFalse(session.stats["encrypted"])

    def test_preselected_still_checks_request_and_acknowledgement(self):
        codecs = encodings(1010, 1110)
        for case, setup, failure in [
            ("duplicate", REQUEST + REQUEST + codecs + ACK, mac.ProtocolError),
            ("invalid-request", REQUEST[:-1] + b"\x02" + codecs + ACK, mac.ProtocolError),
            ("invalid-ack", REQUEST + codecs + ACK[:3] + b"\x03" + ACK[4:], mac.ProtocolError),
            ("missing-ack", REQUEST + codecs, EOFError),
        ]:
            with self.subTest(case=case), self.peer(DISPLAY + setup, preselected=True) as (session, _):
                with self.assertRaises(failure):
                    session.login()
                self.assertTrue(session.stats["authenticated"])
                self.assertFalse(session.stats["encrypted"])
                session.link.send.assert_not_called()

    def test_preselected_without_1103_requires_both_hp_encodings_during_login(self):
        for code in (1010, 1110):
            setup = DISPLAY + REQUEST + encodings(code) + ACK
            with self.subTest(code=code), self.peer(setup, preselected=True) as (session, _):
                with self.assertRaises(mac.ProtocolError):
                    session.login()
                self.assertTrue(session.stats["authenticated"])
                self.assertFalse(session.stats["encrypted"])
                self.assertIsNone(session.encoder)
                self.assertIsNone(session.decoder)

    def test_encryption_alone_cannot_start_media_without_virtual_display_and_hp(self):
        for missing, setup in [
            ("display", encodings(1103, 1010, 1110) + REQUEST),
            ("hp", DISPLAY + encodings(1103) + REQUEST),
        ]:
            for preselected in (False, True):
                with self.subTest(missing=missing, preselected=preselected), \
                        self.peer(setup + ACK, preselected=preselected) as (session, _):
                    if missing == "display" and preselected:
                        # The client closed without the required first
                        # encrypted request. No metadata may be sent yet.
                        with self.assertRaises(EOFError):
                            session.login()
                        self.assertNotIn("encryptedVirtual", session.stats)
                        self.assertFalse(session.stats["virtual"])
                    else:
                        session.login()
                    self.assertTrue(session.stats["encrypted"])
                    with self.assertRaisesRegex(mac.ProtocolError, "hp-not-selected"):
                        session.frame()
                    self.assertEqual(session.stats["offers"], 0)
                    session.link.send.assert_not_called()


@contextmanager
def local_media():
    host = "127.0.0.1"
    with ExitStack() as stack:
        peers = [stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM)) for _ in range(3)]
        for peer in peers:
            peer.bind((host, 0))
            peer.settimeout(1)
        ports = tuple(s.getsockname()[1] for s in peers[:2])
        with patch.object(lan, "UDP", ports):
            link = lan.Media(stack, host, host)
        yield link, peers


class LanTests(unittest.TestCase):
    def test_preselected_is_an_explicit_cli_choice(self):
        argv = ["hp_lan", "--allow-lan", "--pc", "pc", "--tablet", "test", "--report", "unused.json"]
        for enabled in [False, True]:
            report = MagicMock()
            report.exists.return_value = False
            with (patch.object(sys, "argv", argv + (["--preselected"] if enabled else [])),
                  patch.object(lan, "Path", return_value=report), redirect_stdout(StringIO()),
                  patch.object(lan, "endpoints", return_value=("pc", "test")),
                  patch.object(lan, "serve", return_value={"complete": True}) as serve):
                self.assertEqual(lan.main(), 0)
                serve.assert_called_once_with("pc", "test", (1920, 1080), 45, False, enabled)

    def test_explicit_opt_in_and_limits_before_any_probe(self):
        argv = ["hp_lan", "--pc", "10.1.0.2", "--tablet", "10.1.0.3:5555", "--report", "test.json"]
        for extra in ([], ["--preselected"], ["--allow-lan", "--seconds", "121"],
                      ["--allow-lan", "--seconds", "0"],
                      ["--allow-lan", "--numbered", "--size", "3840x2160"]):
            with (patch.object(sys, "argv", argv + extra), redirect_stderr(StringIO()),
                  patch.object(lan, "endpoints") as probe, self.assertRaises(SystemExit)):
                lan.main()
            probe.assert_not_called()

    def test_only_verified_device_and_wired_subnet(self):
        serial = "10.1.0.3:5555"
        with (patch.object(lan.hp_link, "tablet", return_value="10.1.0.3") as tablet,
              patch.object(lan.subprocess, "run", return_value=Mock(stdout=b"24")) as powershell):
            for pc in ("0.0.0.0", "127.0.0.1", "8.8.8.8", "10.1.0.2;echo"):
                with self.assertRaises(ValueError):
                    lan.endpoints(pc, serial)
            powershell.assert_not_called()
            tablet.assert_not_called()
            self.assertEqual(lan.endpoints("10.1.0.2", serial), ("10.1.0.2", "10.1.0.3"))
            tablet.assert_called_once_with(["adb", "-s", serial])
            for host in ("10.1.0.2", "10.1.0.0", "10.1.0.255", "10.1.1.3", "192.0.2.1"):
                tablet.return_value = host
                with self.assertRaises(ValueError):
                    lan.endpoints("10.1.0.2", serial)

    def test_other_peer_closed_before_banner_and_cannot_extend_deadline(self):
        listener, wrong, right = Mock(), Mock(), Mock()
        listener.accept.side_effect = [(wrong, ("10.1.0.4", 1)), (right, ("10.1.0.3", 2))]
        self.assertIs(lan.accept_one(listener, "10.1.0.3"), right)
        wrong.close.assert_called_once()
        wrong.sendall.assert_not_called()
        right.close.assert_not_called()
        listener.accept.side_effect = [(wrong, ("10.1.0.4", 1))]
        with patch.object(lan.time, "monotonic", side_effect=[0, 1, 61]), self.assertRaises(TimeoutError):
            lan.accept_one(listener, "10.1.0.3")

    def test_udp_connected_channels_only_accept_expected_peer_ports(self):
        self.assertEqual(lan.UDP, (5900, 5901))
        with local_media() as (link, peers):
            for ch, peer in enumerate(peers[:2]):
                link.send(ch, [bytes([ch])])
                data, sender = peer.recvfrom(10)
                self.assertEqual(data, bytes([ch]))
                self.assertEqual(sender, ("127.0.0.1", link.ports[ch]))
                peers[2].sendto(b"wrong", sender)
                peer.sendto(b"expected", sender)
                self.assertTrue(lan.select.select(link.udp, [], [], 1)[0])
                self.assertEqual(list(link.feedback()), [(ch, b"expected")])
        self.assertTrue(all(s.fileno() == -1 for s in link.udp))

    def test_udp_registration_only_consumes_a_first_empty_packet_per_channel(self):
        for nonempty_first in (False, True):
            with self.subTest(nonempty_first=nonempty_first), local_media() as (link, peers):
                def deliver(ch, data):
                    peers[ch].sendto(data, ("127.0.0.1", link.ports[ch]))
                    self.assertTrue(lan.select.select([link.udp[ch]], [], [], 1)[0])
                    return list(link.feedback())

                self.assertEqual(list(link.registration), [False, False])
                self.assertEqual(deliver(0, b""), [])
                self.assertEqual(list(link.registration), [True, False])
                self.assertEqual(deliver(0, b""), [(0, b"")])
                if nonempty_first:
                    self.assertEqual(deliver(1, b"feedback"), [(1, b"feedback")])
                    self.assertEqual(deliver(1, b""), [(1, b"")])
                else:
                    self.assertEqual(deliver(1, b""), [])
                self.assertEqual(deliver(1, b""), [(1, b"")])
                self.assertEqual(list(link.registration), [True, not nonempty_first])

    def test_bad_handshake_closes_without_media_or_private_fields(self):
        with ExitStack() as stack:
            server, client = (stack.enter_context(s) for s in socket.socketpair())
            client.sendall(b"bad-banner!!")
            link = Mock()
            session = lan.Synthetic(server, None, lambda: None, link, (1920, 1080), {}, 5, 1)
            session.stats["ignored"] = "must not appear"
            result = session.measure()
            self.assertFalse(result["authenticated"])
            self.assertTrue(result["workerStopped"])
            self.assertEqual(result["error"], "banner")
            self.assertNotIn("ignored", result)
            link.send.assert_not_called()

    def test_short_synthetic_stream_reaches_both_loopback_sockets_and_closes_control(self):
        with local_media() as (link, peers), ExitStack() as stack:
            server, client = (stack.enter_context(s) for s in socket.socketpair())
            client.settimeout(1)
            stream = {1: [[bytes([0x65, 1, 2])]]}
            session = lan.Synthetic(server, None, lambda: None, link, (1920, 1080), stream, .10, 1)
            session.feed([lan.hp.Sender(bytes([i]) * 92) for i in (1, 2)], 1, 0)
            self.assertEqual(session.stats["phase"], "media-complete")
            self.assertEqual(client.recv(1), b"")
            for peer, payload_type in zip(peers[:2], [96, 123]):
                self.assertEqual(peer.recv(1500)[1] & 127, payload_type)

    def test_only_media_messages_dispatched_and_reoffer_stops(self):
        session = lan.Synthetic(Mock(), None, lambda: None, Mock(), (3840, 2160), {}, 5, 1)
        with patch.object(lan.hp.HighPerformance, "dispatch") as dispatch:
            for tag in (4, 5, 11, 21, 23, 31, 34, 255):
                session.dispatch(bytes([tag]))
            dispatch.assert_not_called()
            session.dispatch(bytes([28]))
            dispatch.assert_called_once_with(bytes([28]))
            session.stats["offers"] = 1
            with self.assertRaisesRegex(lan.hp.ProtocolError, "unexpected-reoffer"):
                session.dispatch(bytes([28]))

    def test_bounded_send_gaps_and_close_at_end_of_stream(self):
        session = lan.Synthetic(Mock(), None, lambda: None, Mock(), (3840, 2160), {}, 5, 1)
        with patch.object(lan.hp.HighPerformance, "sent_at", return_value=100_000_001):
            session.sent_at("peakFrameSendGapUs", 50_000_001)
            session.sent_at("peakAudioSendGapUs", 1)
            for _ in range(40):
                session.sent_at("peakFrameSendGapUs", 50_000_000)
        self.assertEqual(session.stats["sendOver50ms"], 40)
        self.assertEqual(len(session.stats["sendGaps"]), 32)
        with patch.object(lan.hp.HighPerformance, "feed"):
            session.feed()
        session.client.shutdown.assert_called_once_with(socket.SHUT_RDWR)
        self.assertTrue(session.stop.is_set())


if __name__ == "__main__":
    unittest.main()
