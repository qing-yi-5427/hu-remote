"""Shared encrypted HP resize peer for isolated Windows and Android tests.

Generate the initial 1080p stream with media-fixtures.py and the second
stream with --resize (1280x720) or --resize-aligned (1536x864).
An F8 press and release authorize the first unchanged answer. Only the retry
gets the target display and matching stream. No account data, keystroke logs
or video are recorded.
"""

import struct
import threading

if __package__:
    from . import hp_fixture as hp
else:
    import hp_fixture as hp


INITIAL = (1920, 1080)
TARGET = (1280, 720)
F8 = 0xFFC5
DEBOUNCE_MS = 250


def streams(target=TARGET):
    return {size: hp.stream_units(size, 1) for size in (INITIAL, target)}


def request_size(message):
    """Read the one display and one mode on the encrypted 0x1d route."""
    hp.check(len(message) == 196 and message[0] == 29, "resize-length")
    hp.check(struct.unpack_from(">HHH", message, 2) == (192, 1, 1)
             and hp.number(message[12:14]) == 184 and hp.number(message[166:168]) == 1, "resize-record")
    width, height, points_x, points_y = struct.unpack_from(">4I", message, 168)
    hp.check((points_x, points_y) == (width, height), "resize-scale")
    return width, height


def result(stats):
    """Retain only the counters needed to audit this fixed interaction."""
    keys = (
        "authenticated", "encrypted", "virtualRequest", "offers", "closed", "workerStopped",
        "workerStopTimeouts", "videoFeedback", "audioFeedback", "rejectedFeedback", "frames",
        "rejectedBeforeRestartMedia", "rejectedAudioFeedback", "rejectedVideoFeedback",
        "rejectedPriorFeedback", "rejectedPriorBeforeMedia", "drainBeforeAnswer",
        "queuedAudioFeedback", "queuedVideoFeedback", "rejectedBeforeAnswer",
        "keyDown", "keyUp", "held", "otherKeys", "pendingPointers", "gestures", "outOfBounds",
        "dragDown", "dragUp", "heldMs", "clickDown", "clickUp", "buttons", "otherButtons",
        "requireDrag", "requireClick", "centerClick", "requestCount", "f8WhilePending", "retryAnswered",
        "initialFrames", "unchangedFrames", "finalFrames", "clipboardToMac", "clipboardFromMac",
    )
    saved = {k: stats[k] for k in keys if type(stats.get(k)) in (int, bool)}
    saved["failed"] = "error" in stats or stats.get("failed") is True
    return saved


def failures(stats):
    row = result(stats)
    problems = []
    if row["failed"] or any(row.get(k) is not True for k in ("authenticated", "encrypted", "virtualRequest")):
        problems.append("session")
    if row.get("requestCount") != 2 or row.get("offers") != 3 or row.get("retryAnswered") is not True:
        problems.append("resize-order")
    if any(row.get(k, 0) <= 0 for k in ("initialFrames", "unchangedFrames", "finalFrames", "audioFeedback", "videoFeedback")):
        problems.append("media")
    if row.get("rejectedFeedback") != 0 or row.get("rejectedBeforeAnswer", 0) != 0:
        problems.append("feedback")
    if (row.get("f8WhilePending") is not True or row.get("keyDown") != 1 or row.get("keyUp") != 1
            or row.get("held") != 0 or row.get("otherKeys") != 0):
        problems.append("keyboard")
    if row.get("pendingPointers") != 0 or row.get("gestures") != 0:
        problems.append("geometry")
    if row.get("outOfBounds") != 0 or row.get("otherButtons") != 0 or row.get("buttons") != 0:
        problems.append("pointer")
    drag, click = int(bool(row.get("requireDrag"))), int(bool(row.get("requireClick")))
    if (type(row.get("requireDrag")) is not bool or row.get("dragDown") != drag or row.get("dragUp") != drag
            or drag and row.get("heldMs", 0) < DEBOUNCE_MS):
        problems.append("drag")
    if type(row.get("requireClick")) is not bool or row.get("clickDown") != click or row.get("clickUp") != click:
        problems.append("click")
    if row.get("clipboardToMac") != 0 or row.get("clipboardFromMac") != 0:
        problems.append("clipboard")
    if (row.get("closed") is not True or row.get("workerStopped") is not True
            or row.get("workerStopTimeouts") != 0):
        problems.append("teardown")
    return problems


class ResizePeer(hp.HighPerformance):
    def __init__(self, client, key, report, link, media, *, require_drag=False, require_click=False,
                 drain_before_answer=False, target=TARGET, video_hz=60):
        super().__init__(client, key, report, link, INITIAL, {1: media[INITIAL]}, 35, 1, video_hz=video_hz)
        self.target = target
        self.target_stream = media[target]
        self.pending = threading.Event()
        self.resized = threading.Event()
        self.clicked = threading.Event()
        self.first_offer = None
        self.pressed_at = 0
        self._prior = ()
        self.stats.update(
            rejectedPriorFeedback=0, rejectedPriorBeforeMedia=0, drainBeforeAnswer=drain_before_answer,
            queuedAudioFeedback=0, queuedVideoFeedback=0, rejectedBeforeAnswer=0,
            requireDrag=require_drag, requireClick=require_click, requestCount=0,
            f8WhilePending=False, otherKeys=0, pendingPointers=0, otherButtons=0,
            dragDown=0, dragUp=0, heldMs=0, clickDown=0, clickUp=0, centerClick=False,
            initialFrames=0, unchangedFrames=0, finalFrames=0, retryAnswered=False,
        )

    def feed(self, channels, stripes, base):
        try:
            super().feed(channels, stripes, base)
        finally:
            # Each worker fully stops before its successor starts. Retain
            # only the previous synthetic offer's local validators until
            # the next worker exits. No packets are queued or replayed.
            self._prior = tuple(channel.valid_feedback for channel in channels) if self.stats["offers"] < 3 else ()

    def before_answer(self):
        if not self._prior or not self.stats["drainBeforeAnswer"]:
            return
        # The old sender has stopped but its current answer is still in
        # effect. Service one nonblocking batch up to Link's usual bound,
        # using the same channel validator. Never wait for late packets.
        for channel, packet in self.link.feedback():
            if self._prior[channel](packet):
                self.stats["queuedVideoFeedback" if channel else "queuedAudioFeedback"] += 1
            else:
                self.stats["rejectedBeforeAnswer"] += 1
                self.stats["rejectedFeedback"] += 1
                self.stats["rejectedVideoFeedback" if channel else "rejectedAudioFeedback"] += 1

    def rejected_feedback(self, channel, packet, before_media):
        if self._prior and self._prior[channel](packet):
            self.stats["rejectedPriorFeedback"] += 1
            self.stats["rejectedPriorBeforeMedia"] += int(before_media)

    def key_event(self, message):
        down = message[1] if message[0] == 4 else message[3]
        if (self.first_offer is None or hp.number(message[4:8]) != F8
                or down != 1 - self.stats["keys"]):
            self.stats["otherKeys"] += 1
            return
        super().key_event(message)
        if not down:
            self.stats["f8WhilePending"] = True
            offer, self.first_offer = self.first_offer, None
            super().dispatch(offer)
            self.stats["initialFrames"] = self.stats["offerEvents"][1]["frames"]

    def pointer(self, message):
        mask, x, y = struct.unpack_from(">BHH", message, 1)
        before = self.stats["buttons"]
        super().pointer(message)
        if self.stats["requestCount"] and not self.stats["retryAnswered"]:
            self.stats["pendingPointers"] += 1
            return
        if mask == before:
            return
        if {before, mask} != {0, 1}:
            self.stats["otherButtons"] += 1
            return
        if self.stats["retryAnswered"]:
            if mask:
                self.stats["clickDown"] += 1
                self.stats["centerClick"] = (x, y) == (self.target[0] // 2, self.target[1] // 2)
            else:
                self.stats["clickUp"] += 1
                self.clicked.set()
        elif mask:
            self.stats["dragDown"] += 1
            self.pressed_at = self.elapsed_ms()
        else:
            self.stats["dragUp"] += 1
            self.stats["heldMs"] = self.elapsed_ms() - self.pressed_at

    def dispatch(self, message):
        tag = message[0]
        requests, offers = self.stats["requestCount"], self.stats["offers"]
        if tag == 29:
            hp.check(self.stats["encrypted"] and requests < 2 and offers == requests + 1, "resize-order")
            hp.check(request_size(message) == self.target, "resize-geometry")
            hp.check(self.stats["buttons"] == 0, "resize-during-drag")
            self.stats["requestCount"] += 1
        elif tag == 28:
            hp.check(requests == offers and self.first_offer is None, "unexpected-reoffer")
            if offers == 1:
                # Keep sending the first stream. Respond only to the expected
                # F8 down/up sequence, never to an arbitrary key or a timer.
                self.first_offer = message
                self.pending.set()
                return
            if offers == 2:
                self.size = self.target
                self.streams = {1: self.target_stream}
                self.send(hp.update(hp.display_info(self.target)))
            super().dispatch(message)
            if offers == 2:
                sent = self.stats["offerEvents"][2]["frames"]
                self.stats["unchangedFrames"] = sent - self.stats["initialFrames"]
                self.stats["retryAnswered"] = True
                self.resized.set()
        else:
            super().dispatch(message)

    def run(self):
        try:
            super().run()
        finally:
            self._prior = ()
            self.first_offer = None
            if self.stats["retryAnswered"]:
                self.stats["finalFrames"] = self.stats["frames"] - self.stats["offerEvents"][2]["frames"]
            self.report()
