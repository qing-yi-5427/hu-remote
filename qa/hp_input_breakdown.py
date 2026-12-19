"""Summarise Hu 4K QA timings. Reads only numeric probe exports, never contacts a host."""
import argparse
from collections import Counter
import json
import math
from pathlib import Path
from statistics import median


def distribution(values):
    x = sorted(v for v in values if v is not None)
    if not x:
        return None
    return dict(n=len(x), median=round(median(x), 3),
                p95=x[math.ceil(len(x) * .95)-1], min=x[0], max=x[-1])


def summarize(rows, stripes=4):
    if not rows:
        raise ValueError("No captures")
    for r in rows:
        if len(r) not in (37, 40) or not all(
            v is None or type(v) in (int, float) and math.isfinite(v) for v in r
        ):
            raise ValueError("Invalid trace dimensions or non-numeric entry")
        if not (0 < r[1] < r[0] and abs(r[1]+sum(r[24:28])-r[0]) < .32):
            raise ValueError("Frame timing does not reconcile")
    # Only attribute TCP writes when exactly two were observed, both near the
    # JS key pair, with no extra control packet before the measured frame.
    wire = [r for r in rows if r[3] == 2 and -.25 <= r[4] <= 2
            and 0 <= r[5] < 1 and 0 < r[6] <= r[1]+.25]
    cursor = [r for r in rows if len(r) == 40 and r[37] == 1 and r[39] == 1
              and r[38] is not None and 0 < r[38] < r[1]]
    full = [r for r in rows if r[28] == (1 << stripes) - 1]
    result = {}
    for name, group, index in [
        ("key_to_present",rows,0), ("key_to_first_packet_js",rows,1),
        ("key_to_cursor_hidden",cursor,38), ("key_pair_call",rows,2),
        ("tcp_write_to_udp_receive",wire,6), ("udp_receive_to_authenticated",rows,7),
        ("tcp_rtt_sample",wire,9), ("first_to_first_decode",rows,24),
        ("decode_spread",rows,25), ("last_decode_to_submit",rows,26),
        ("submit_to_present",rows,27), ("payload_bytes",rows,31),
    ]:
        result[name] = distribution(r[index] for r in group)
    native_complete = [
        round(r[6] + max(r[20:20+stripes]), 3)
        for r in wire if r[28] == (1 << stripes) - 1
    ]
    result.update(
        tcp_to_last_udp=distribution(native_complete),
        native_complete_under_40=sum(t < 40 for t in native_complete),
        by_preceding_frames={
            n: distribution(r[0] for r in wire if r[12] == n)
            for n in sorted({r[12] for r in wire})
        },
        first_to_present=distribution(round(r[0]-r[1],3) for r in rows),
        cursor_to_first_packet_js=distribution(round(r[1]-r[38],3) for r in cursor),
        local_combined=distribution(round(r[1]-r[6],3) for r in wire),
        initial_packets_to_last_partition=distribution(max(r[16:16+stripes]) for r in full),
        initial_packets_to_last_byte=distribution(max(r[20:20+stripes]) for r in full),
        last_byte_to_present=distribution(round(r[0]-r[1]-max(r[20:20+stripes]),3) for r in full),
        preceding_frames=dict(Counter(r[12] for r in wire)),
        retransmit_counter_max=max((r[11] for r in wire), default=None),
        full_frames=len(full), under_40=sum(r[0]<40 for r in rows),
        media_clock_after_receipt=sum(r[15] is not None and r[15]<0 for r in rows),
    )
    return result


def analyze(path):
    def read(name):
        return json.loads((path / (name + ".json")).read_text(encoding="utf-8"))
    data = {key:read(key) for key in ("baseline","cursor32","localAgain","embedded","static")}
    groups = [read("series"+str(i)) for i in range(1,6)]
    pairs = []
    for group in groups:
        if sorted(x["stripe"] for x in group) != [2,3,4]:
            raise ValueError("Unpaired block")
        pairs.append({x["stripe"]:distribution(r[0] for r in x["data"]) for x in group})
    results = {k:summarize(v) for k,v in data.items()}
    for count in [2,3,4]:
        batches = [x for group in groups for x in group if x["stripe"] == count]
        rows = [r for x in batches for r in x["data"]]
        if any(len(x["data"]) != 8 for x in batches):
            raise ValueError("Incomplete block")
        info = results["paired"+str(count)] = summarize(rows,count)
        info["max_dropped"] = max(x["drop"] for x in batches)
        info["max_late"] = max(x["late"] for x in batches)
        info["p95_wins_vs_four"] = sum(g[count]["p95"]<g[4]["p95"] for g in pairs)
        if count == 4:
            results["default"] = summarize(data["baseline"]+data["cursor32"]+data["localAgain"]+rows)
    if (path / "confirmation1.json").is_file():
        confirmation = read("confirmation1") + read("confirmation2")
        if [x["stripe"] for x in confirmation] != [2,4,4,2] or any(
                len(x["data"]) != 20 for x in confirmation):
            raise ValueError("Incomplete confirmation")
        for count in (2,4):
            selected = [x for x in confirmation if x["stripe"] == count]
            rows = [r for x in selected for r in x["data"]]
            results["confirmation"+str(count)] = summarize(rows, count)
            if count == 4:
                ordered = [x for group in groups for x in group if x["stripe"] == 4]
                default = data["baseline"] + data["cursor32"] + data["localAgain"]
                results["allDefault"] = summarize(default + [
                    r for x in ordered for r in x["data"]
                ] + rows)
    return dict(groups=results, pairs=pairs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path, help="QA export folder or one JSON array of rows")
    parser.add_argument("--stripes", type=int, choices=(2, 3, 4), default=4,
                        help="partition count for a single array")
    args = parser.parse_args()
    if args.path.is_file():
        report = summarize(json.loads(args.path.read_text(encoding="utf-8")), args.stripes)
    else:
        report = analyze(args.path)
    print(json.dumps(report, ensure_ascii=False, indent=2))
