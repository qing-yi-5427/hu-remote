"""Cold-launch the actual preview APK on the dedicated offline AVD only.

By default, refuse any existing install or retained data. --upgrade-from
requires the exact prior QA APK, matching package and verified certificate.
--rollback-to requires the current preview and the prior validation record.
Keep an upgraded installation. Record only hashes, counters and timings, never device
identifiers, paths, window titles or accessibility text.
"""

import argparse
import json
import re
import sys
from pathlib import Path
from xml.etree import ElementTree

if __package__:
    from . import native_upgrade as upgrade, probe
else:
    import native_upgrade as upgrade
    import probe

check = probe.check
APP = "top.qyvega.hu.nativeqa.preview"
ENTRY = APP + "/top.qyvega.hu.MainActivity"
APK = Path(__file__).resolve().parents[1] / "app/build/native/outputs/apk/preview/app-preview.apk"


def verify_manifest(dump):
    check(re.findall(r'(?m)^\s*A: package="([^"]+)"', dump) == [APP], "wrong application")
    check("android:debuggable" not in dump, "expected non-debuggable preview")
    check('="top.qyvega.hu.MainActivity"' in dump, "missing preview activity")


def home_counts(view):
    source = re.search(r"<hierarchy\b.*?</hierarchy>", view, re.S)
    check(source and len(source[0]) < 1024 * 1024, "no bounded hierarchy")
    try:
        nodes = [node for node in ElementTree.fromstring(source[0]).iter("node")
                 if node.get("package") == APP]
    except ElementTree.ParseError:
        raise probe.ProbeError("invalid hierarchy") from None
    labels = sum(node.get("class") == "android.widget.TextView" and bool(node.get("text")) for node in nodes)
    controls = sum(node.get("clickable") == "true" and node.get("enabled") == "true" for node in nodes)
    check(labels >= 2 and controls >= 1, "missing native startup controls")
    check(all("WebView" not in node.get("class", "") for node in nodes), "unexpected browser view")
    return dict(nodes=len(nodes), labels=labels, controls=controls)


def absent(device):
    return not device.shell("pm", "list", "packages", "-u", "--user", "0", APP)


def verify_device(device, prior=None):
    device.verify()
    check(device.emulator and device.shell("getprop", "ro.product.cpu.abi") == "x86_64", "expected a QA emulator")
    check(device.shell("pm", "list", "users").count("UserInfo{") == 1, "expected one QA user")
    check(not device.adb("reverse", "--list"), "reverse mapping in use")
    check(device.shell("cmd", "connectivity", "airplane-mode") == "enabled"
          and device.shell("settings", "get", "global", "wifi_on") == "0", "offline QA emulator only")
    if not prior:
        check(absent(device), "preview installation or data already present")


def preflight_upgrade(device, prior, target):
    verify_manifest(probe.run(probe.aapt(), "dump", "xmltree", "--file", "AndroidManifest.xml", prior))
    expected = upgrade.digest(prior)
    probe.run(sys.executable, "-B", Path(__file__).parents[1] / "tools/apk_signatures.py", prior, target, timeout=60)
    check(upgrade.digest(prior) == expected, "previous QA build changed")
    check(upgrade.installed(device, APP) == expected, "installed preview differs from the supplied QA APK")
    return expected


def rollback_digest(path):
    data = json.loads(path.read_bytes())
    check(data.get("passed") is True and data.get("emulator") is True and data.get("unchanged") is True,
          "missing verified preview record")
    expected = data["apkAndSourceSha256"]["app-preview.apk"]
    check(re.fullmatch("[0-9a-f]{64}", expected), "malformed preview digest")
    return expected


def run(device, record, prior=None, rollback=None, reference=None):
    check((rollback is None) == (reference is None), "a rollback requires its validation record")
    check(rollback is None or prior is None, "choose either an upgrade or a rollback")
    target = rollback or APK
    if rollback:
        prior = APK
    verify_device(device, prior)
    sha = upgrade.digest(target)
    if rollback:
        check(sha == rollback_digest(reference) and sha != upgrade.digest(prior),
              "rollback target differs from its previous validation")
    verify_manifest(probe.run(probe.aapt(), "dump", "xmltree", "--file", "AndroidManifest.xml", target))
    flags = []
    if prior:
        record["priorSha256"] = preflight_upgrade(device, prior, target)
        flags.append("-r")
    check(upgrade.digest(target) == sha, "target QA build changed")
    record.update(stage="install", apkSha256=sha)
    check("Success" in device.adb("install", *flags, "--user", "0", str(target), timeout=40),
          "preview installation failed")
    try:
        check(upgrade.installed(device, APP) == sha, "installed preview changed")
        record["stage"] = "launch"
        launch = device.adb("shell", "am", "start", "-W", "--user", "0", "-n", ENTRY, timeout=30)
        check(re.search(r"(?m)^Status: ok\s*$", launch), "preview launch failed")
        check(re.search(r"(?m)^LaunchState: COLD\s*$", launch), "expected a cold activity launch")
        record["cold"] = True
        for field in ("TotalTime", "WaitTime"):
            sample = re.search(r"(?m)^" + field + r": (\d{1,8})\s*$", launch)
            if sample:
                record[field + "Ms"] = int(sample[1])
        record["stage"] = "home"
        check(ENTRY in device.shell("dumpsys window | grep -F 'mCurrentFocus='"), "expected preview focus")
        view = device.adb("exec-out", "uiautomator", "dump", "/dev/tty", timeout=15)
        record["home"] = home_counts(view)
        check(ENTRY in device.shell("dumpsys window | grep -F 'mCurrentFocus='"), "lost preview focus")
    finally:
        check(upgrade.installed(device, APP) == sha, "refusing to remove unexpected installation")
        if prior:
            device.shell("am", "force-stop", "--user", "0", APP)
            record["retained"] = True
        else:
            device.adb("uninstall", APP, timeout=25)
            record["removed"] = absent(device)
            check(record["removed"], "preview cleanup incomplete")
    record.update(passed=True, stage="complete")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-emulator", required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--upgrade-from", type=Path, help="Exact previous QA APK. Keep the upgraded preview.")
    parser.add_argument("--rollback-to", type=Path, help="Install a verified earlier preview over the current build.")
    parser.add_argument("--reference", type=Path, help="Matching native_validate.py summary for --rollback-to.")
    args = parser.parse_args()
    check(re.fullmatch(r"emulator-\d{4,5}", args.disposable_emulator), "expected emulator identifier")
    report = dict(emulator=True, passed=False, stage="preflight")
    args.report.parent.mkdir(parents=True, exist_ok=True)
    with args.report.open("x", encoding="utf-8", newline="\n") as output:
        try:
            run(probe.Device(None, args.disposable_emulator), report, args.upgrade_from, args.rollback_to, args.reference)
        finally:
            json.dump(report, output, indent=2)
            output.write("\n")


if __name__ == "__main__":
    main()
