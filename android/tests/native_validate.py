"""Record a verified, redacted functional run of the native Android QA build.

Build with -IncludeTests -IncludeProbe -IncludeObserver. Install the matching
native debug app and its AndroidTest APK on the dedicated, offline HuNativeQA
emulator. This command never installs an APK or uses a physical device.
"""

import argparse
import json
import math
import re
from pathlib import Path
from xml.etree import ElementTree

if __package__:
    from . import native_batch, native_guest, native_resize, native_startup, native_upgrade, probe, tablet
else:
    import native_batch
    import native_guest
    import native_resize
    import native_startup
    import native_upgrade
    import probe
    import tablet

check = probe.check
BUILD = Path(__file__).resolve().parents[1] / "app/build/native"
ARTIFACTS = (
    "apk/preview/app-preview.apk", "hu-android-aac-source.zip", "apk/debug/app-debug.apk",
    "apk/androidTest/debug/app-debug-androidTest.apk", "hu-offline-probe-debug.apk", "hu-lan-observer-debug.apk",
)
INSTALLED = {tablet.NATIVE_PACKAGE: "app-debug.apk", tablet.NATIVE_PACKAGE + ".test": "app-debug-androidTest.apk"}
WINDOW = """
    width height stripes sampleMs commitsHz decodedHz updatesHz submittedDelta referenceOnlyDelta
    audioFramesHz audioQueueDrops audioUnderruns underrunsDelta packetToCommitP50Ms
    packetToCommitP95Ms packetToCommitP99Ms decoderErrors audioErrors
""".split()


def counts(directory):
    result = dict(tests=0, errors=0, failures=0, skipped=0)
    for path in directory.glob("TEST-*.xml"):
        suite = ElementTree.parse(path).getroot()
        check(suite.tag == "testsuite", "unexpected JUnit report")
        for name in result:
            count = int(suite.attrib[name])
            check(count >= 0, "negative JUnit counter")
            result[name] += count
        check(len(suite.findall("testcase")) == int(suite.attrib["tests"]), "incomplete JUnit report")
    check(result["tests"] > 0 and sum(result.values()) == result["tests"], "missing or unsuccessful unit tests")
    return result


def snapshot(device):
    device.verify()
    check(not device.adb("reverse", "--list"), "reverse mapping present")
    check(device.shell("cmd", "connectivity", "airplane-mode") == "enabled"
          and device.shell("settings", "get", "global", "wifi_on") in ("0", "3"), "offline emulator required")
    hashes = {Path(path).name: native_upgrade.digest(BUILD / "outputs" / path) for path in ARTIFACTS}
    for package, artifact in INSTALLED.items():
        check(native_upgrade.installed(device, package) == hashes[artifact], "wrong installed app or test APK")
    size = re.findall(r"\d+x\d+", device.shell("wm", "size"))[-1]
    density = int(re.findall(r"\d+", device.shell("wm", "density"))[-1])
    sdk = int(device.shell("getprop", "ro.build.version.sdk"))
    check(device.shell("getprop", "ro.product.cpu.abi") == "x86_64", "x86_64 QA emulator required")
    return dict(apkAndSourceSha256=hashes, kotlin=counts(BUILD / "test-results/testDebugUnitTest"),
                device=dict(api=sdk, abi="x86_64", viewport=size, density=density))


def numeric(source, fields):
    values = {key: source.get(key) for key in fields}
    check(all(type(value) in (int, float) and math.isfinite(value) and value >= 0
              for value in values.values()), "missing or invalid metric")
    return values


def media(report, outcome):
    check(report.get("complete") is True and report.get("passed") is True, "media suite failed")
    check(len(report["sessions"]) == 1, "unexpected media session count")
    session = report["sessions"][0]
    source, app = session["fixture"], session["android"]
    check(not tablet.audit_failures(app, source, 1), "functional media audit")
    check(source.get("requestedStripes") == [1], "unexpected requested stripe count")
    stats = numeric(outcome, ("tests", "failures", "skipped", "seconds"))
    check(stats["tests"] == tablet.NATIVE_TESTS and not stats["failures"] and not stats["skipped"],
          "suite count changed, failed or skipped")
    stats["source"] = dict(numeric(source, ("peakFrameSendGapUs", "peakAudioSendGapUs")), requestedStripes=[1])
    check(len(app["windows"]) == 1, "wrong number of media windows")
    stats["windows"] = [numeric(window, WINDOW) for window in app["windows"]]
    for point in stats["windows"]:
        check([point[k] for k in ("width", "height", "stripes")] == [1920, 1080, 1], "unexpected media raster")
        check(point["packetToCommitP50Ms"] <= point["packetToCommitP95Ms"] <= point["packetToCommitP99Ms"],
              "out of order media quantile")
    return stats


def details(reports):
    checked = {}
    for key in ("guest", "startup", "resize"):
        data = json.loads(reports[key].read_bytes())
        complete = "completed" if key == "startup" else "complete"
        check(all(data.get(field) is True for field in ("passed", "emulator", complete))
              and data.get("failures") == [], "incomplete native fixture")
        if key == "guest":
            check(not native_guest.failures(data["samples"]), "guest verification failed")
            checked["guestCases"] = list(native_guest.guest.CASES)
        elif key == "startup":
            samples = data["samples"]
            check("monitors" in samples and not native_startup.failures(samples), "startup verification failed")
            checked["startupCases"] = list(native_startup.CASES.values())
            checked["displaySelections"] = list(native_startup.Monitors.sequence)
            checked["confirmedEdges"] = samples["monitors"][0]["confirmedEdges"]
        else:
            sample = data["sample"]
            check(data.get("eligible", True) is True and "diagnostic" not in data,
                  "a diagnostic cannot qualify as a resize run")
            check(not native_resize.failures(sample), "window verification failed")
            checked["resize"] = dict(native_resize.resize.result(sample),
                                     **numeric(sample, ("viewportWidth", "viewportHeight")))
    batch = reports["batch"]
    check(all(batch.get(key) is True for key in ("sessionOk", "passed", "ordered", "exact"))
          and batch.get("count") == len(native_batch.SIZES)
          and batch.get("bytes") == sum(native_batch.SIZES), "file verification failed")
    checked["orderedUploads"] = numeric(batch, ("bytes", "count", "batchUs"))
    return checked


def run(serial, raw, record):
    check(re.fullmatch(r"emulator-\d{4,5}", serial), "expected an explicit emulator serial")
    reports = {name: raw.with_name(raw.stem + "-" + name + ".json") for name in ("startup", "resize", "guest")}
    check(not any(path.exists() for path in (raw, *reports.values())), "use a new report path")
    reports["batch"] = {}
    raw.parent.mkdir(parents=True, exist_ok=True)
    device = probe.Device(None, serial)
    record["stage"] = "artifacts"
    before = snapshot(device)
    record.update(before)
    record["stage"] = "instrumentation"
    try:
        outcome = tablet.main(["--native", "--disposable-emulator", serial, "--report", str(raw)],
                              native_reports=reports)
    finally:
        record["unchanged"] = snapshot(device) == before
    check(record["unchanged"], "APK, tests or device environment changed during run")
    record["stage"] = "audit"
    record["suite"] = media(json.loads(raw.read_bytes()), outcome)
    record["fixtures"] = details(reports)
    record.update(stage="complete", passed=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", type=Path, required=True, help="Unused path for the full media fixture report")
    parser.add_argument("--summary", type=Path, required=True, help="Unused path for redacted evidence")
    args = parser.parse_args()
    record = dict(emulator=True, synthetic=True, passed=False, stage="setup")
    args.summary.parent.mkdir(parents=True, exist_ok=True)
    with args.summary.open("x", encoding="utf-8") as output:
        try:
            run(args.disposable_emulator, args.report, record)
        finally:
            json.dump(record, output, ensure_ascii=False, allow_nan=False, indent=2)
            output.write("\n")


if __name__ == "__main__":
    main()
