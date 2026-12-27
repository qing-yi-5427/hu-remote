"""Foreground A/B Wi-Fi experiment using the isolated preview test runner.

No Mac, real credentials, shell UI input, screenshots, device settings writes or
internet traffic. Run only on an unlocked idle tablet with the same-signed
LinkWifiCheck test installed. Test tags are read only for the instrumentation PID.
"""

import argparse
import json
import re
import subprocess
import time
from pathlib import Path

if __package__:
    from .hp_link import adb_call, adb_process, adb_step, link_trace, tablet, timing
else:
    from hp_link import adb_call, adb_process, adb_step, link_trace, tablet, timing


TEST = "top.qyvega.hu.LinkWifiCheck#hold"
_SCAN_TYPES = ("roam", "background", "nan", "pno", "hotspot_2")
_SCAN_COUNTER = re.compile(r"\b(?:(" + "|".join(_SCAN_TYPES) + r")_)?scan_time_ms=(\d{1,20})\b")


def _radio_counters(line):
    """Keep only per-radio counters. Never combine the later total_* or per-link sections."""
    blocks = line.split("Radio Stats from radio_id=")[1:]
    if not blocks:
        # Old unlabelled rows only support the original positional comparison.
        return {i: {"": int(v)} for i, v in enumerate(re.findall(r"\bscan_time_ms=(\d{1,20})\b", line))}
    radios = {}
    for block in blocks:
        ident = re.match(r"(\d{1,10})\b", block)
        if not ident or ident[1] in radios:
            return {}
        fields = {}
        block = re.split(r"\b(?:total_radio_on_time_ms|radio_id)=", block, maxsplit=1)[0]
        for kind, value in _SCAN_COUNTER.findall(block):
            fields[kind] = int(value) if kind not in fields else None
        radios[ident[1]] = fields
    return radios


def _radio_delta(previous, current, kind):
    if not previous or previous.keys() != current.keys():
        return None
    changes = []
    for ident, counters in current.items():
        old, new = previous[ident].get(kind), counters.get(kind)
        if old is None or new is None or new < old:
            return None
        changes.append(new - old)
    return changes


def radio_samples(rows, origin, clocks, end):
    """Best-effort cross-check, never infer a scan or activation from a Wi-Fi lock."""
    offsets = [boot - mono for _, mono, boot in clocks]
    if not offsets or max(offsets) - min(offsets) > 2_000_000:
        return []
    offset = min(offsets)
    result = []
    last, previous = None, None
    for line in rows.splitlines():
        stamp = re.search(r"\btimestamp_ms=(\d+)\b", line)
        active = re.search(r"\bis_low_latency_activated=(true|false)\b", line)
        if not stamp or not active or not re.search(r"\brssi=-[1-9]\d?\b", line):
            continue
        when = int(stamp[1])*1_000_000 - offset
        if not origin <= when <= end or (last is not None and when <= last):
            continue
        counters = _radio_counters(line)
        changes = _radio_delta(previous, counters, "")
        sample = dict(atMs=round((when-origin)/1e6, 3), active=active[1]=="true",
                      scanDeltaMs=changes)
        if changes is not None:
            # Validate before summing: a reset can be hidden by another radio's increase.
            types = {}
            for kind in _SCAN_TYPES:
                deltas = _radio_delta(previous, counters, kind)
                if deltas is not None:
                    types[kind.replace("_", "")] = sum(deltas)
            if types:
                sample["scanByTypeMs"] = types
        result.append(sample)
        last, previous = when, counters
    return result


def phases(log, order, duration):
    boundaries = []
    end = None
    for line in log.splitlines():
        line = line.strip()
        match = re.fullmatch(r"BLOCK ([0-3]) (true|false) ([0-9]+)", line)
        if match:
            i, held, at = match.groups()
            if (end is not None or int(i) != len(boundaries) or
                    (held == "true") != (order[int(i)] == "b")):
                raise ValueError("Invalid sequence of lock modes")
            boundaries.append(int(at))
        elif line.startswith("ABORT"):
            raise RuntimeError("Tablet focus, lock or network changed")
        elif re.fullmatch(r"END [0-9]+", line):
            if end is not None:
                raise ValueError("Multiple trial endpoints")
            end = int(line.split()[1])
    if len(boundaries) != 4 or end is None:
        raise ValueError("Missing instrumentation boundaries")
    spans = list(zip(boundaries, boundaries[1:]+[end]))
    if not all(duration <= (b-a)/1e9 <= duration+1 for a,b in spans):
        raise ValueError("Invalid block timing")
    return spans


def trial(adb, binary, order, duration, loaded=True, *, phone=False, isolated=False, duplex=False):
    if order not in ("abba","baab") or duration not in range(3,48):
        raise ValueError("Unexpected order or block duration")
    tablet(adb, phone=phone)
    app = "top.qyvega.hu.linktest" if isolated else "top.qyvega.hu.preview"
    instrumentation = app + ".test/androidx.test.runner.AndroidJUnitRunner"

    def shell(command):
        return adb_call(adb, "shell", "-T", command)

    def logs(pid):
        return shell("logcat -d --pid="+pid+" -v raw -s HuLinkQA:I")

    if ("showing=false" not in shell("dumpsys window policy | grep showing=")
            or "mWakefulness=Awake" not in shell("dumpsys power | grep mWakefulness=")):
        raise RuntimeError("Unlock tablet before starting")
    if ("SessionService" in shell("dumpsys activity services "+app)
            or "SurfaceView[" in shell("dumpsys SurfaceFlinger --list | grep -F "+app+" || true")):
        raise RuntimeError("Do not interrupt a user session")
    if instrumentation not in shell("pm list instrumentation "+app):
        raise RuntimeError("Missing test runner")
    args = [*adb,"shell","am","instrument","-w","-r","-e","class",TEST,"-e","huWifiTrial",order,
            "-e","blockSeconds",str(duration),instrumentation]
    with link_trace(adb, binary, duration*4+30, loaded=loaded, phone=phone, duplex=duplex) as (report, _, _):
        # The device-side JUnit watchdog/finally owns the trial lock.
        with adb_process(args, stderr=subprocess.STDOUT) as runner:
            timeout = time.monotonic()+20
            pid = ""
            while runner.poll() is None and time.monotonic() < timeout:
                pid = shell("pidof "+app+" || true")
                if pid.isdecimal() and "READY" in logs(pid).splitlines():
                    break
                time.sleep(.24)
            else:
                raise RuntimeError("No ready instrumentation process")
            shell("am start -n "+app+"/top.qyvega.hu.MainActivity")
            print("Testing four foreground blocks",order,duration,"s each",flush=True)
            output = adb_step(runner.communicate, timeout=duration*4+45)[0]
            log = logs(pid)
            if runner.returncode or b"OK (1 test)" not in output:
                where = re.findall(rb'LinkWifiCheck.kt:[0-9]+',output)
                raise RuntimeError("Incomplete lock trial "+str(where[:4]))
            splits = phases(log,order,duration)
            clocks = [tuple(map(int, m.groups())) for line in log.splitlines()
                      if (m := re.fullmatch(r"CLOCK ([0-3]) ([0-9]+) ([0-9]+)", line.strip()))]
    t0 = report.pop("originNs")
    report.pop("senderOriginNs")
    report["order"] = order
    report["loaded"] = loaded
    report["duration"] = duration
    if duplex and len(clocks) == 4 and all(row[:2] == (i, splits[i][0]) for i,row in enumerate(clocks)):
        # Only keep relative time, on/off and cumulative scan deltas. No network identifiers.
        # radio_samples tolerates 2 ms of clock spread, plus millisecond counters.
        report["uncertaintyMs"] = 3
        try:
            rows = shell("dumpsys wifi | grep 'is_low_latency_activated' || true")
            report["radio"] = radio_samples(rows, t0, clocks, splits[-1][-1])
        except (RuntimeError, OSError, subprocess.TimeoutExpired):
            report["radio"] = []
    report["windows"] = []
    for i,(start,end) in enumerate(splits):
        # Omit one second at each boundary, including when the lock is unchanged.
        lo = start-t0+1_000_000_000
        hi = end-t0-1_000_000_000
        x = timing(report["pc"],report["sent"],lo,hi)
        if x["seconds"] < duration-2-.6:
            raise RuntimeError("Missing probe coverage")
        report["windows"].append(dict(index=i,held=order[i]=="b",lo=lo,hi=hi,**x))
    return report


if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb",required=True)
    parser.add_argument("--tablet",required=True)
    parser.add_argument("--phone",action="store_true",help="Require the lab phone instead of the tablet")
    parser.add_argument("--isolated",action="store_true",help="Only use the isolated linktest package")
    parser.add_argument("--binary",required=True,type=Path)
    parser.add_argument("--seconds",type=int,default=36)
    parser.add_argument("--order",choices=["abba","baab"],default="abba")
    parser.add_argument("--load",action="store_true")
    parser.add_argument("--duplex",action="store_true",help="Add independent 50 Hz uplink markers")
    parser.add_argument("--out",required=True,type=Path)
    args=parser.parse_args()
    if args.out.exists():
        parser.error("Refusing to replace a previous run")
    result=trial([args.adb,"-s",args.tablet],args.binary,args.order,args.seconds,args.load,
                 phone=args.phone,isolated=args.isolated,duplex=args.duplex)
    with args.out.open("x",encoding="utf-8") as f:
        json.dump(result,f,allow_nan=False)
    for w in result["windows"]:
        print(w["index"],w["held"],json.dumps({k:v for k,v in w.items() if k!="gaps"}))
