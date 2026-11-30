"""Return only categorized power/Screen Sharing events from a short, supplied Mac time window."""

import argparse
import json
from pathlib import Path
from subprocess import TimeoutExpired

from mac_fixture import remote_fixture_process


REMOTE = r'''
from collections import Counter
from datetime import datetime, timedelta, timezone
import json
import os
import re
import subprocess
import sys

hkt = timezone(timedelta(hours=8))
start, end = [datetime.fromisoformat(t).replace(tzinfo=hkt) for t in sys.argv[1:3]]

def read(args, timeout=5):
    try:
        result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                text=True, errors="replace", timeout=timeout)
    except subprocess.TimeoutExpired:
        return None, "timeout"
    return (result.stdout, "available") if result.returncode == 0 else (None, "unavailable")

def pref(key, current_host=False):
    args = ["/usr/bin/defaults"]
    if current_host:
        args.append("-currentHost")
    value, _ = read([*args, "read", "com.apple.screensaver", key])
    try:
        return int(value.strip()) if value is not None else None
    except ValueError:
        return None

def time_hkt(time):
    return time.astimezone(hkt).isoformat(timespec="seconds")

settings, settings_status = read(["/usr/bin/pmset", "-g", "custom"])
timers, source = {}, None
for line in (settings or "").splitlines():
    line = line.strip()
    if line in ("AC Power:", "Battery Power:", "UPS Power:"):
        source = line[:-1]
        timers[source] = {}
    elif source and (match := re.fullmatch(r"(displaysleep|sleep|standby|standbydelay(?:high|low)?)\s+(\d+)", line)):
        timers[source][match.group(1)] = int(match.group(2))

power, _ = read(["/usr/bin/pmset", "-g", "batt"])
power_source = next((name for name in ("AC Power", "Battery Power", "UPS Power")
                     if power and power.startswith("Now drawing from '" + name + "'")), None)

pm_patterns = {
    "display_power_off": r"\bdisplay(?: is)? turned off\b",
    "display_power_on": r"\bdisplay(?: is)? turned on\b",
    "system_sleep_idle": r"\bentering sleep state due to\b.*\bidle sleep\b",
    "system_sleep_other": r"\bentering sleep state due to\b",
    "system_dark_wake": r"\bdarkwake from\b",
    "system_full_wake": r"\bwake from\b",
}

pm_log, pm_log_status = read(["/usr/bin/pmset", "-g", "log"], timeout=12)
nearby_power_events = []
for line in (pm_log or "").splitlines():
    match = re.match(r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d [+-]\d{4})\s+(.*)", line)
    if not match:
        continue
    date = datetime.strptime(match.group(1), "%Y-%m-%d %H:%M:%S %z")
    if not start - timedelta(seconds=30) <= date <= end + timedelta(seconds=45):
        continue
    for category, pattern in pm_patterns.items():
        if re.search(pattern, match.group(2), re.I):
            nearby_power_events.append({"at": time_hkt(date), "category": category})
            break

processes = {"powerd": "powerd", "WindowServer": "WindowServer", "screensharingd": "Screen Sharing",
             "screensharingagent": "Screen Sharing", "ARDAgent": "Screen Sharing",
             "Screen Sharing": "Screen Sharing"}
words = ("sleep", "wake", "screen saver", "screensaver", "lockscreen", "screen lock", "screenlock",
         "display idle", "display power", "display off", "display on", "lost connection", "connection lost",
         "disconnected", "disconnecting", "stream stopped", "stream stalled", "stopping stream",
         "video stopped", "no video", "remote display", "virtual display", "display removed",
         "backlight", "blank", "darkwake", "inactivity", "UserIsActive", "UserInactive", "displayState",
         "displaySleep", "displayPower", "screenPowerState", "DPMS", "virtualDisplay")
predicate = ("(" + " OR ".join(f'process == "{p}"' for p in processes) + ") AND (" +
             " OR ".join(f'eventMessage CONTAINS[c] "{word}"' for word in words) + ")")
local_start, local_end = (t.astimezone().strftime("%Y-%m-%d %H:%M:%S") for t in (start, end))
unified_log, unified_status = read(["/usr/bin/log", "show", "--style", "ndjson", "--info", "--debug", "--start",
                                   local_start, "--end", local_end, "--predicate", predicate], timeout=20)
unified_patterns = {
    "display_power_off": r"display(?: is)? (?:(?:turned|powered) off|went to sleep)|display sleep (?:began|started)",
    "display_power_on": r"display(?: is)? (?:(?:turned|powered) on|woke)",
    "system_sleep": r"entering .*sleep|system is going to sleep|system will sleep",
    "screen_saver_activation": r"(?:screensaver|screen saver).{0,30}(?:started|activated|began)|starting (?:screensaver|screen saver)",
    "screen_saver_exit": r"(?:screensaver|screen saver).{0,30}(?:stopped|deactivated|ended)",
    "screen_locked": r"screen (?:is |was )?locked|(?:lockscreen|screen lock).{0,30}(?:engaged|activated)",
    "screen_unlocked": r"screen (?:is |was )?unlocked|(?:lockscreen|screen lock).{0,30}(?:disengaged|deactivated)",
    "display_removed": r"(?:remote |virtual )?display.{0,48}(?:removed|disconnected|destroyed)|remov(?:ed|ing).{0,30}(?:remote |virtual )?display",
    "screen_sharing_connection_end": r"lost connection|connection lost|disconnected|disconnecting",
    "screen_sharing_stream_stop": r"stream (?:stopped|stalled)|stopping stream|video stopped|no video",
    "user_activity_assertion_metadata": r"userisactive",
    "idle_or_lock_related_metadata": r"screen ?saver|lockscreen|screen ?lock|display ?idle|inactivity|userinactive",
    "virtual_display_metadata": r"virtual ?display|remote ?display",
    "display_state_metadata": r"backlight|blank|display.{0,5}(?:state|sleep|power)|screenpowerstate|\bdpms\b",
}
summaries = Counter()
matched_rows, parsed_rows, selected_rows = 0, 0, 0
for line in (unified_log or "").splitlines():
    try:
        item = json.loads(line)
    except ValueError:
        continue
    if not isinstance(item, dict):
        continue
    label = processes.get(os.path.basename(item.get("processImagePath", "") or ""))
    if not label or not item.get("eventMessage") or not item.get("timestamp"):
        continue
    selected_rows += 1
    timestamp = re.sub(r"([+-]\d\d)(\d\d)$", r"\1:\2", item["timestamp"])
    timestamp = re.sub(r"\.(\d{6})\d+", r".\1", timestamp)
    try:
        date = datetime.fromisoformat(timestamp)
    except ValueError:
        continue
    if date.tzinfo is None or not start <= date <= end:
        continue
    parsed_rows += 1
    for category, pattern in unified_patterns.items():
        if category.startswith("screen_sharing_") and label != "Screen Sharing":
            continue
        if re.search(pattern, item["eventMessage"], re.I):
            summaries[(time_hkt(date), label, category)] += 1
            matched_rows += 1
            break

print(json.dumps({"windowHKT": [time_hkt(start), time_hkt(end)],
    "currentPowerManagementStatus": settings_status, "currentPowerSource": power_source,
    "currentPowerTimers": timers,
    "screenSaverIdleCurrentHostSeconds": pref("idleTime", current_host=True),
    "screenSaverIdleUserDomainSeconds": pref("idleTime"),
    "screenLockPasswordRequiredCurrentHostPreference": pref("askForPassword", current_host=True),
    "screenLockPasswordDelayCurrentHostPreferenceSeconds": pref("askForPasswordDelay", current_host=True),
    "screenLockPasswordRequiredPreference": pref("askForPassword"),
    "screenLockPasswordDelayPreferenceSeconds": pref("askForPasswordDelay"),
    "pmsetHistoryStatus": pm_log_status, "nearbyPowerEvents": nearby_power_events,
    "unifiedLogStatus": unified_status, "unifiedSelectedRows": selected_rows, "unifiedFilteredRows": parsed_rows,
    "unifiedCategorizedRows": matched_rows,
    "unifiedEvents": [{"at": at, "process": label, "category": category, "count": count}
                      for (at, label, category), count in sorted(summaries.items())],
    "rawSystemLogsExported": False}))
'''


def main():
    from datetime import datetime
    import shlex

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--start", required=True, help="HKT wall time in ISO format")
    parser.add_argument("--end", required=True, help="HKT wall time in ISO format")
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    start, end = (datetime.fromisoformat(t) for t in (args.start, args.end))
    if start.tzinfo is not None or end.tzinfo is not None or not 0 < (end - start).total_seconds() <= 1800:
        parser.error("Supply a local Hong Kong time window no longer than 30 minutes")
    command = "/usr/bin/python3 - " + " ".join(shlex.quote(t.isoformat()) for t in (start, end))
    with remote_fixture_process(command, capture_errors=True) as process:
        try:
            result, _ = process.communicate(REMOTE.encode("utf-8"), timeout=50)
        except TimeoutExpired:
            process.kill()
            process.communicate()
            raise SystemExit("Read-only Mac diagnostics timed out")
        if process.returncode:
            raise SystemExit("The Mac could not run the requested read-only diagnostics")
    output = json.dumps(json.loads(result), indent=2, sort_keys=True)
    if args.report:
        args.report.write_text(output + "\n", encoding="utf-8")
    print(output)


if __name__ == "__main__":
    main()
