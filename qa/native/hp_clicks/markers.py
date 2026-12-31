"""Independent 4K H.264 stripe access units for synthetic click responses.

Each marker encodes seven bits plus fixed guard cells. Every stripe has the
same two complementary rows. No desktop or microphone data is used.
"""

import re
import subprocess

COUNT = 128
STRIPES = 4
SIZE = (3840, 544)
START = re.compile(rb"\x00\x00(?:\x00)?\x01")
DELIMITER = re.compile(rb"\x00\x00(?:\x00)?\x01\x09")


def pattern(marker):
    bits = [(marker >> i) & 1 for i in range(7)]
    upper = [1, 0, *bits, 1, 0, 1, 0, 1, 0, 1]
    return upper + [1 - bit for bit in upper]


def verify(frame, marker):
    if len(frame) != 32 or any(
        value < 220 if white else value > 35 for value, white in zip(frame, pattern(marker))
    ):
        raise ValueError("Unexpected decoded echo marker")


def ffmpeg(args, data=None):
    return subprocess.run(
        ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", *args, "pipe:1"],
        input=data,
        stdout=subprocess.PIPE,
        check=True,
        timeout=40,
    ).stdout


def bank():
    # Each access unit may be selected in any order. Keep SPS/PPS and IDR,
    # dropping the delimiter and encoder metadata like the regular HP fixture.
    filters = ["drawbox=x=0:y=272:w=iw:h=272:color=white:t=fill"]
    for cell in (0, 2, 3, 4, 5, 6, 7, 8, 9, 11, 13, 15):
        for y, color in ((0, "white"), (272, "black")):
            box = f"drawbox=x={240 * cell}:y={y}:w=240:h=272:color={color}:t=fill"
            if 2 <= cell <= 8:
                box += f":enable='mod(floor(n/{1 << (cell - 2)}),2)'"
            filters.append(box)
    encoded = ffmpeg(
        [
            "-f",
            "lavfi",
            "-i",
            f"color=black:s={SIZE[0]}x{SIZE[1]}:r=60",
            "-vf",
            ",".join(filters),
            "-frames:v",
            str(COUNT),
            "-an",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "2",
            "-preset",
            "veryfast",
            "-tune",
            "zerolatency",
            "-profile:v",
            "high",
            "-crf",
            "18",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "smpte432",
            "-color_trc",
            "iec61966-2-1",
            "-x264-params",
            "aud=1:keyint=1:scenecut=0:repeat-headers=1",
            "-bsf:v",
            "h264_metadata=colour_primaries=12:transfer_characteristics=13:matrix_coefficients=1",
            "-f",
            "h264",
        ]
    )
    offsets = [m.start() for m in DELIMITER.finditer(encoded)] + [len(encoded)]
    if offsets[0] or len(offsets) != COUNT + 1:
        raise ValueError("Unexpected marker bank")
    units = []
    for i in range(COUNT):
        parts = START.split(encoded[offsets[i] : offsets[i + 1]])
        parts = [p for p in parts if p and p[0] & 31 in (5, 7, 8)]
        if {p[0] & 31 for p in parts} != {5, 7, 8}:
            raise ValueError("Missing independent IDR marker")
        units.append(parts)
    # Decode exactly the NALs used on the wire. Sample each cell centre.
    pixels = ffmpeg(
        [
            "-threads",
            "2",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-vf",
            "scale=16:2:flags=neighbor,format=gray",
            "-f",
            "rawvideo",
        ],
        b"".join(b"\x00\x00\x00\x01" + unit for frame in units for unit in frame),
    )
    if len(pixels) != 32 * COUNT:
        raise ValueError("Incomplete echo marker decode")
    for i in range(COUNT):
        verify(pixels[32 * i : 32 * (i + 1)], i)
    return units


class AdaptiveStream:
    """Latch a marker once per frame, before packetizing the first stripe."""

    def __init__(self, units, timeline):
        self.units = units
        self.timeline = timeline
        self.index = 0
        self.marker = 0

    def __len__(self):
        return len(self.units) * STRIPES

    def __getitem__(self, index):
        if index != self.index % len(self):
            raise ValueError("Unexpected media worker restart or stripe order")
        if self.index % STRIPES == 0:
            self.marker = self.timeline.latch()
        self.index += 1
        return self.units[self.marker % len(self.units)]
