"""Match a click to the first submitted stripe set that carries its marker."""


def pairs(data, sent, submitted, expected, quantiles):
    problems = []

    def fail(msg):
        if msg not in problems:
            problems.append(msg)

    posted = data.get("posted_ns", [])
    down = data.get("down_ns", [])
    up = data.get("up_ns", [])
    markers = data.get("markers", [])
    latch = data.get("latch_ns", [])
    if data.get("expected") != expected or data.get("errors") or not data.get("target_class"):
        fail("synthetic driver failed")
    if any(len(x) != expected for x in (posted, down, up)):
        fail("incomplete press or release sequence")
    if len(markers) != len(sent) or len(latch) != len(sent):
        fail("incomplete frame marker sequence")
    first_frames = {}
    previous = 0
    for index, (value, at, end) in enumerate(zip(markers, latch, sent)):
        if type(value) is not int or value not in (previous, previous + 1) or value > expected:
            fail("non-consecutive response markers")
            continue
        if at > end or (index and at < sent[index - 1]):
            fail("inconsistent frame timing")
        if value and value <= len(down) and at < down[value - 1]:
            fail("response preceded click")
        if value < len(down) and at > down[value]:
            fail("marker did not reflect latest click")
        if value != previous:
            first_frames[value] = index
        previous = value
    timings = {
        k: []
        for k in (
            "posted_to_peer",
            "peer_to_latch",
            "latch_to_send",
            "sent_to_submit",
            "posted_to_submit",
        )
    }
    for i, (start, received, released) in enumerate(zip(posted, down, up)):
        if not (start <= received <= released) or (
            i and (start <= posted[i - 1] or received < up[i - 1])
        ):
            fail("inconsistent press/release order")
        index = first_frames.get(i + 1)
        if index is None or index not in submitted:
            fail("first response frame not submitted")
            continue
        t = submitted[index]
        if t < sent[index]:
            fail("response submission preceded final send")
        for key, elapsed in (
            ("posted_to_peer", received - start),
            ("peer_to_latch", latch[index] - received),
            ("latch_to_send", sent[index] - latch[index]),
            ("sent_to_submit", t - sent[index]),
            ("posted_to_submit", t - start),
        ):
            timings[key].append(elapsed / 1e6)
    if len(timings["posted_to_submit"]) != expected:
        fail("incomplete submitted response count")
    return {
        "target_class": data.get("target_class"),
        "focus_notifications": data.get("focus_notifications", False),
        "requested": expected,
        "posted": len(posted),
        "pressed": len(down),
        "released": len(up),
        "matched": len(timings["posted_to_submit"]),
        # Missing edges shift ordinal pairing. Counts still diagnose lost
        # clicks, but partial or corrupt samples cannot establish latency.
        "intervals_ms": {k: None if problems else quantiles(v) for k, v in timings.items()},
    }, problems
