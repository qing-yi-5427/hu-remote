"""Clipboard pull after an unannounced Cmd+C on the synthetic ARD peer."""
import io
import json
import struct
import unittest
import zlib

if __package__:
    from . import mac_fixture as peer
else:
    import mac_fixture as peer


CMD, CTRL, OPT, SHIFT, C = 0xffe7, 0xffe3, 0xffe9, 0xffe1, ord("c")
SEED = "Hu·copy-seed".encode()
SYNC = struct.pack(">BBHI", 21, 0, 1, 0)
PULL = struct.pack(">BBHI", 11, 0, 0, 0)


def upload(value, uti=peer.TEXT_UTI):
    raw = peer.u32(1) + peer.u32(len(uti)) + uti + bytes(8) + peer.u32(len(value)) + value
    encoder = zlib.compressobj()
    packed = encoder.compress(raw) + encoder.flush(zlib.Z_FULL_FLUSH)
    return struct.pack(">BBHIII", 31, 0, 0, 7, len(raw), len(packed)) + packed


def chord(*symbols, extended=False):
    def key(symbol, down):
        if extended:
            return struct.pack(">BBHII", 255, 0, down, symbol, 0)
        return struct.pack(">BBHI", 4, down, 0, symbol)
    return (b"".join(key(s, 1) for s in symbols) +
            b"".join(key(s, 0) for s in reversed(symbols)))


class CopyFixture(unittest.TestCase):
    def setUp(self):
        self.session = peer.Session(None, None, lambda: None)
        self.sent = []
        self.session.send = self.sent.append

    def dispatch(self, data):
        stream = io.BytesIO(data)
        while stream.tell() < len(data):
            self.session.dispatch(peer.client_message(stream.read))
        replies = self.sent[:]
        self.sent.clear()
        return replies

    def test_copy_requires_a_fresh_pull_and_reseeding_does_not_reuse_a_result(self):
        self.assertEqual(self.dispatch(SYNC), [peer.state(2)])
        self.assertEqual(self.dispatch(upload(SEED) + PULL), [peer.pasteboard(SEED)])
        self.assertEqual(self.dispatch(chord(CMD, C, C)), [])  # auto-repeat
        self.assertEqual(self.dispatch(PULL), [peer.pasteboard("Hu·copy-1".encode())])
        self.assertEqual(self.dispatch(upload(SEED) + chord(0xffec, C, extended=True)), [])
        self.assertEqual(self.dispatch(PULL), [peer.pasteboard("Hu·copy-2".encode())])
        stats = self.session.stats
        self.assertEqual((stats["copySeeds"], stats["copyCommands"], stats["held"]), (2, 2, 0))
        self.assertNotIn("Hu·copy", json.dumps(stats, ensure_ascii=False))

    def test_only_exact_text_opts_in_and_the_mode_is_session_local(self):
        other = peer.Session(None, None, lambda: None)
        other.dispatch(upload(SEED))
        self.dispatch(upload(SEED, b"public.png") + upload(SEED + b"-suffix"))
        self.assertEqual(self.dispatch(chord(CMD, C) + PULL), [peer.pasteboard(peer.TEXT)])
        self.assertNotIn("copySeeds", self.session.stats)
        self.assertNotIn("copyCommands", self.session.stats)

    def test_pending_paste_checks_order_and_accepts_only_one_refill(self):
        text = upload(peer.PASTE_SEED)
        self.assertEqual(self.dispatch(chord(CMD, ord("v")) + text), [])
        self.assertEqual(self.dispatch(chord(CMD, ord("v"))), [peer.state(3) * 2])
        self.assertEqual(self.dispatch(text + PULL), [peer.state(2), peer.pasteboard(peer.PASTE_ACK)])
        with self.assertRaises(peer.ProtocolError):
            self.dispatch(text)

    def test_no_copy_for_other_keys_and_finder_still_notifies(self):
        self.dispatch(SYNC + upload(SEED))
        for keys in [(C,), (CTRL, C), (CMD, SHIFT, C), (CMD, ord("v"))]:
            self.assertEqual(self.dispatch(chord(*keys) + PULL), [peer.pasteboard(SEED)])
        self.assertEqual(self.dispatch(chord(CMD, OPT, C) + PULL),
                         [peer.state(2), peer.pasteboard(peer.SELECTION)])
        self.assertEqual(self.session.stats["copyCommands"], 0)


if __name__ == "__main__":
    unittest.main()
