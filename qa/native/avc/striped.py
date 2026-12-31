"""Build a synthetic High 5.2 low-delay four-stripe stream from testsrc2.

Use x264's actual CABAC macroblocks unchanged. Adapt only the ordering fields
of this tightly specified test input to reproduce an Apple-like 16-reference
SPS, 12-bit frame_num, explicit POC, and an IDR followed by non-IDR I stripes.
No captured video is required. Verify decoded NV12 against the original input.
"""
import re


def ue(value):
    code = f"{value + 1:b}"
    return "0" * (len(code) - 1) + code


def pack(bits, padding):
    bits += padding * (-len(bits) % 8)
    return int(bits, 2).to_bytes(len(bits) // 8, "big")


def escape(rbsp):
    out = bytearray()
    zeros = 0
    for byte in rbsp:
        if zeros == 2 and byte < 4:
            out.append(3)
            zeros = 0
        out.append(byte)
        zeros = zeros + 1 if byte == 0 else 0
    return out


def sps(restrict):
    bits = "01100100" + "00000000" + "00110100"   # High 5.2
    bits += ue(0) + ue(1) + ue(0) + ue(0) + "00"  # 4:2:0, 8-bit
    bits += ue(8) + ue(0) + ue(9) + ue(16) + "0"
    bits += ue(239) + ue(33) + "110"               # 3840x544 progressive
    bits += "100110111" + f"{12:08b}{13:08b}{1:08b}"  # full P3 sRGB
    bits += "00000"  # no timing information
    if restrict:
        bits += "11" + ue(0) + ue(0) + 2 * ue(16) + ue(0) + ue(16)
    else:
        bits += "0"
    return b"\x27" + escape(pack(bits + "1", "0"))


def slice_unit(nal, index):
    body = nal[1:].replace(b"\0\0\x03", b"\0\0")
    bits = "".join(f"{byte:08b}" for byte in body[:32])
    pos = 0

    def read(count):
        nonlocal pos
        value = bits[pos:pos+count]
        pos += count
        return value

    def golomb():
        zeros = bits.index("1", pos) - pos
        return read(2 * zeros + 1)

    intra = index < 4
    assert (nal[0] & 31) == (5 if intra else 1)
    first = golomb()
    assert golomb() == ue(7 if intra else 5)
    assert golomb() == ue(0)
    read(4)  # x264 single-reference frame number
    rewritten = first + ue(2 if intra else 0) + ue(0) + f"{index:012b}"
    if intra:
        idr_id = golomb()
        assert read(2) == "00"
        if index == 0:
            rewritten += idr_id
    else:
        assert read(3) == "000"
    rewritten += f"{index:013b}"
    if intra:
        rewritten += "00" if index == 0 else "0"
    else:
        # The test encoder uses only the immediately preceding picture.
        # Retain the last four short-term reference pictures for all stripes.
        rewritten += "001" + ue(1) + ue(3) + ue(0) + golomb()  # cabac_init_idc
    rewritten += golomb()  # slice_qp_delta
    assert golomb() == ue(1)
    rewritten += ue(1)
    assert read(-pos % 8).strip("1") == ""
    return bytes([0x25 if index == 0 else 0x21]) + escape(
        pack(rewritten, "1") + body[pos // 8:])


def convert(source, restrict=False):
    index = -1
    output = bytearray()
    for nal in re.split(rb"\x00\x00(?:\x00)?\x01", source):
        if not nal:
            continue
        kind = nal[0] & 31
        if kind == 9:
            index += 1
        elif kind == 7:
            nal = sps(restrict)
        elif kind == 8:
            nal = b"\x28" + nal[1:]
        elif kind in (1, 5):
            nal = slice_unit(nal, index)
        else:
            continue
        output += b"\0\0\0\1" + nal
    return bytes(output)
