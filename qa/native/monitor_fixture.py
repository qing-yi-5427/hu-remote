"""Check screen selection at the ARD boundary and, for QA, in the Studio menu."""

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "android/tests"))
import display_fixture as displays
import mac_fixture as mac
from native_startup import Monitors

AUTO = (31, 131, 231, 331)
SCENES = {
    "screens-initial": ([50, 31, 42], 31),
    "screens-replaced": ([150, 131, 142], 150),
    "screens-unplugged": ([231, 242], 231),
    "screens-single": ([331], None),
}


class WindowsMonitors(Monitors):
    """Same menu protocol as Android, plus unattended changes for both Windows builds."""

    def __init__(self, client, key, mode):
        super().__init__(client, key)
        self.mode = mode
        self.stats["selections"] = self.selections

    def paint(self, index):
        super().paint(index)
        self.stats["frames"] += 1

    def frame(self):
        mac.check(self.stats["encrypted"] and not self.stats.get("control"), "read-only")
        if self.mode == "menu":
            return super().frame()
        mac.check(not self.stats["virtual"], "expected-shared-desktop")
        self.send(displays.legacy())
        self.paint(0)
        self.send(displays.layout())

    def dispatch(self, message):
        mac.check(message[0] not in (4, 5, 11, 23, 28, 29, 31, 34, 255), "unexpected-client-action")
        if message[0] == 10:
            mac.check(message[3] == 0, "control-mode")
        if message[0] == 21:
            mac.check(not mac.number(message[2:4]), "clipboard-enabled")
        if self.mode == "menu":
            return super().dispatch(message)
        if message[0] != 13:
            return
        screen = displays.selected(message)
        n = len(self.selections)
        mac.check(n < len(AUTO) and screen == AUTO[n], "unexpected-selection")
        self.selections.append(screen)
        self.paint(n + 1)
        if n + 1 < len(AUTO):
            self.send(displays.layout(n + 1, current=screen, standalone=n == 0))
        else:
            # Neither report can supersede the latest non-empty v5 list.
            self.send(displays.layout(6) + displays.legacy())


def problems(mode, sessions, output):
    expected = AUTO if mode == "auto" else Monitors.sequence
    if len(sessions) != 1 or sessions[0].get("selections") != list(expected):
        return ["monitor selection or recovery sequence"]
    if mode != "menu":
        return []
    path = output / "window.json"
    report = json.loads(path.read_bytes()) if path.is_file() else {}
    chrome = report.get("chrome") or {}
    shots = chrome.get("samples", [])
    if (
        not chrome.get("done")
        or report.get("first_route") != "rfb"
        or report.get("endings") != []
        or [s["name"] for s in shots] != list(SCENES)
    ):
        return ["incomplete display menu sequence"]
    errors = []
    for shot in shots:
        name = shot["name"]
        monitors, selected = SCENES[name]
        multi = len(monitors) > 1
        if (
            not shot.get("ok")
            or not (output / (name + ".png")).is_file()
            or not shot.get("popup")
            or shot.get("monitors") != monitors
            or shot["selected"] != selected
            or shot.get("monitor_menu") != multi
            or shot.get("monitor_rows") != multi
        ):
            errors.append("unexpected monitor menu " + name)
    return errors
