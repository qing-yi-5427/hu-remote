"""Failure injection for the link diagnostics. All external operations are mocked."""
import subprocess
import threading
import traceback
import unittest
from contextlib import nullcontext
from functools import partial
from unittest.mock import Mock, patch

if __package__:
    from . import hp_link, link_wifi_trial
else:
    import hp_link, link_wifi_trial


PRIVATE = "do-not-print-test-transport"


class LinkCleanupTests(unittest.TestCase):
    def setUp(self):
        def stub(module, name):
            p = patch.object(module, name)
            self.addCleanup(p.stop)
            return p.start()

        stub(hp_link, "tablet").return_value = PRIVATE
        binary = stub(hp_link, "Path").return_value
        binary.name, binary.stat.return_value.st_size = "hp-link", 1
        binary.is_symlink.return_value = False
        binary.read_bytes.return_value = b"x"
        self.sender = stub(hp_link, "Sender").return_value
        self.sender.reader = None
        self.run = stub(subprocess, "run")
        self.run.return_value = Mock(returncode=0, stdout=hp_link.hashlib.sha256(b"x").hexdigest().encode())
        self.launch = stub(subprocess, "Popen")
        self.proc = self.launch.return_value
        self.proc.stdout.readline.return_value = b"READY 999 35 0\n"
        self.proc.poll.return_value = None

    def exercise(self, message):
        with self.assertRaisesRegex(RuntimeError, message) as failure:
            with hp_link.link_trace([PRIVATE], "hp-link", 5):
                pass
        self.assertNotIn(PRIVATE, "".join(traceback.format_exception(failure.exception)))
        commands = [c.args[0] for c in self.run.call_args_list]
        target = commands[0][-1].removeprefix("test ! -e ")
        self.assertRegex(target, r"^/data/local/tmp/hu-link-[a-f0-9]{18}$")
        self.assertEqual(commands[1][-1], target)
        self.assertEqual(commands[-1][-1], "rm -f "+target+" && test ! -e "+target)

    def test_never_remove_preexisting_target(self):
        self.run.return_value.returncode = 1
        with self.assertRaisesRegex(RuntimeError, "ADB operation failed"):
            with hp_link.link_trace([PRIVATE], "hp-link", 5):
                self.fail("Unexpected probe")
        self.run.assert_called_once()
        self.launch.assert_not_called()

    def test_partial_push_timeout_still_removes_target(self):
        ok = self.run.return_value
        self.run.side_effect = [ok, subprocess.TimeoutExpired([PRIVATE], 12), ok]
        self.exercise("timed out")
        self.launch.assert_not_called()

    def test_failed_start_closes_sender(self):
        self.launch.side_effect = OSError(PRIVATE)
        self.exercise("ADB operation failed")
        self.sender.finish.assert_called_once()

    def test_ready_timeout_terminates_client_without_communicating(self):
        unblock = threading.Event()
        self.addCleanup(unblock.set)
        self.proc.stdout.readline.side_effect = lambda size: unblock.wait(2) and b""
        self.proc.terminate.side_effect = unblock.set
        with patch.object(hp_link, "_ready", partial(hp_link._ready, timeout=.01)):
            self.exercise("startup timed out")
        self.proc.terminate.assert_called_once()
        self.proc.communicate.assert_not_called()
        self.sender.worker.start.assert_not_called()
        self.sender.finish.assert_called_once()

    def test_stalled_client_escalates_once_and_still_removes_target(self):
        self.proc.communicate.side_effect = subprocess.TimeoutExpired([PRIVATE], 16)
        self.proc.wait.side_effect = subprocess.TimeoutExpired([PRIVATE], 5)
        self.exercise("timed out")
        self.proc.kill.assert_called_once()
        self.assertEqual(self.proc.wait.call_count, 2)

    def test_unconfirmed_removal_is_an_explicit_failure(self):
        self.proc.stdout.readline.return_value = PRIVATE.encode()
        self.run.side_effect = [self.run.return_value]*4 + [subprocess.TimeoutExpired([PRIVATE], 12)]
        self.exercise("confirm removal")
        self.proc.communicate.assert_not_called()

    def test_runner_timeout_does_not_disclose_command(self):
        self.proc.communicate.side_effect = subprocess.TimeoutExpired([PRIVATE], 57)
        self.proc.wait.side_effect = [subprocess.TimeoutExpired([PRIVATE], 5), 0]
        replies = ["showing=false", "mWakefulness=Awake", "", "",
                   "top.qyvega.hu.linktest.test/androidx.test.runner.AndroidJUnitRunner",
                   "123", "READY", ""]
        with patch.object(link_wifi_trial, "tablet"), \
                patch.object(link_wifi_trial, "adb_call", side_effect=replies), \
                patch.object(link_wifi_trial, "link_trace", return_value=nullcontext(({}, None, None))), \
                self.assertRaisesRegex(RuntimeError, "timed out") as failure:
            link_wifi_trial.trial([PRIVATE], "hp-link", "abba", 3, isolated=True)
        self.assertNotIn(PRIVATE, "".join(traceback.format_exception(failure.exception)))
        self.proc.kill.assert_called_once()
