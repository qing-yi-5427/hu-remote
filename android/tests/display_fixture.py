"""Synthetic display lists for encrypted Android and Windows sessions."""

import struct

if __package__:
    from . import mac_fixture as mac
else:
    import mac_fixture as mac

ALL = 0xFFFFFFFF


def layout(change=0, current=None, *, standalone=False):
    """Return a complete 1105 update or 0x51 message, never an image.

    Server order is main, right, left. The combined menu is left, main,
    right. IDs change on each reconfiguration. Keep the current framebuffer
    at mac.SIZE to separate selection from remote mode changes.
    """
    if change not in range(7):
        raise ValueError("unknown screen configuration")
    w, h = mac.SIZE
    offset = change * 100
    widths = {
        0: (312, 384, 264),
        1: (312, 384, 264),
        2: (0, 560, 400),
        3: (0, w, 0),
        4: (0, 560, 400),
        5: (312, 384, 264),
        6: (0, 0, 0),
    }
    left, main, right = widths[change]
    data = bytearray()
    for index, width, x, primary in (
        (31, main, 0, 1),
        (42, right, main, int(change == 5)),
        (50, left, -left, 0),
    ):
        if not width:
            continue
        fx = x + left
        data += (
            struct.pack(
                ">ddI8hI",
                1,
                1,
                offset + index,
                0,
                x,
                h,
                x + width,
                0,
                fx,
                h,
                fx + width,
                primary,
            )
            + mac.PIXEL_FORMAT
        )
    info = (
        struct.pack(
            ">5HIIH", 5, w, h, w, h, ALL if current is None else current, 4, len(data) // 56
        )
        + data
    )
    block = mac.u16(len(info)) + info
    if standalone:
        return b"\x51" + block
    return mac.update(struct.pack(">8xI", 1105) + block)


def legacy():
    """Older 1101 reports have dimensions and IDs, no positions or main flag."""
    screens = [(71, 400), (72, 560)]
    w, h = mac.SIZE
    data = struct.pack(">8xI4H", 1101, w, h, len(screens), 0)
    for identifier, width in screens:
        data += struct.pack(">IHH4x", identifier, width, h) + mac.PIXEL_FORMAT
    return mac.update(data)


def selected(message):
    """Decode SetDisplay and reject malformed or ambiguous requests."""
    mac.check(
        len(message) == 8 and message[0] == 13 and message[1] <= 1 and message[2:4] == bytes(2),
        "set-display-layout",
    )
    identifier = mac.number(message[4:])
    mac.check(not message[1] or not identifier, "set-display-combined")
    return None if message[1] else identifier
