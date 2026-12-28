"""Compare the shared monitor fixture to v0.3.5's display-info.js."""

import json
import shutil
import subprocess
import unittest
from pathlib import Path
from unittest.mock import Mock

from monitor_fixture import AUTO, SCENES, Monitors, WindowsMonitors, displays, mac

HERE = Path(__file__).parent


def layout(n, current=None, standalone=False):
    return {"report": displays.layout(n, current, standalone=standalone).hex()}


def reference(actions):
    result = subprocess.run(
        ["node", str(HERE / "monitor_reference.mjs")],
        input=json.dumps(actions),
        text=True,
        capture_output=True,
        timeout=10,
        check=True,
    )
    return json.loads(result.stdout)


@unittest.skipUnless(shutil.which("node"), "requires Node.js for the v0.3.5 oracle")
class DisplayTest(unittest.TestCase):
    def check_wire(self, mode, actions, expected):
        result = reference(actions)
        session = WindowsMonitors(None, None, mode)
        session.stats["encrypted"] = True
        session.send = Mock()
        session.frame()
        for packet in result["requests"]:
            session.dispatch(bytes.fromhex(packet))
        self.assertEqual(session.selections, list(expected))
        self.assertEqual(session.stats["frames"], 5)
        self.assertTrue(session.send.called)
        with self.assertRaises(mac.ProtocolError):
            session.dispatch(bytes.fromhex(result["requests"][0]))
        return result["snapshots"]

    def test_automatic_roles_and_replaced_ids(self):
        actions = [layout(0), layout(1, 31, True), layout(2, 131), layout(3, 231), layout(6)]
        self.check_wire("auto", actions, AUTO)

    def test_explicit_screen_roles_and_user_combined_choice(self):
        inspect = {"inspect": True}
        actions = [
            layout(0),
            inspect,
            {"click": 1},
            layout(1, 50, True),
            inspect,
            {"click": 3},
            layout(2, 142),
            inspect,
            {"click": 0},
            layout(3),
            inspect,
        ]
        snapshots = self.check_wire("menu", actions, Monitors.sequence)
        self.assertEqual(
            snapshots,
            [
                {"selected": selected, "menu": [None, *ids] if len(ids) > 1 else []}
                for ids, selected in SCENES.values()
            ],
        )

    def test_multiple_main_flags_and_empty_list_do_not_force_a_selection(self):
        result = reference([layout(5), layout(6), {"inspect": True}])
        self.assertEqual(result["requests"], [])
        self.assertEqual(result["snapshots"][0]["menu"], [None, 550, 531, 542])


if __name__ == "__main__":
    unittest.main()
