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
        counters = [int(s) for s in re.findall(r"\bscan_time_ms=(\d+)\b", line)]
        changes = None
        if previous and len(counters) == len(previous) and all(x >= y for x,y in zip(counters,previous)):
            changes = [x-y for x,y in zip(counters,previous)]
        result.append(dict(atMs=round((when-origin)/1e6, 3), active=active[1]=="true",
                           scanDeltaMs=changes))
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
