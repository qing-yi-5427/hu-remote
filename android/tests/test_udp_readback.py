"""Offline Android kernel UDP diagnostics. No adb or sockets are used."""

import subprocess
from unittest import TestCase
from unittest.mock import Mock, call

if __package__:
    from . import hp_summary, test_hp_summary, udp_readback as udp
else:
    import hp_summary
    import test_hp_summary
    import udp_readback as udp

PACKAGE = "com.test.app"
HEADER = " sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode ref pointer drops"
UID = "10557"


def rows(*, uid=UID, drops=0, audio=0, queue=1536, inode=72659):
    def entry(port, loss, identity, queued):
        return (f" 1543: 0100007F:170{port} 00000000:0000 07 00000000:{queued:08X} "
                f"00:00000000 00000000 {uid} 0 {identity} 2 0000000000000000 {loss}")
    return "\n".join([HEADER, entry("D", drops, inode, queue), entry("C", audio, 72657, 44)])


def probe(*samples):
    dev = Mock()
    dev.shell.side_effect = [UID, *samples]
    counters = udp.SocketCounters()
    for _ in samples:
        counters.sample(dev, PACKAGE)
    return dev, counters.report()


class Counters(TestCase):
    def test_loopback_filter_and_anonymous_peak_values(self):
        dev, record = probe(HEADER, rows(queue=2048), rows(drops=31, audio=2), HEADER)
        self.assertEqual(dev.shell.call_args_list, [
            call("run-as", PACKAGE, "id", "-u", timeout=2),
            *[call("grep", "-E", udp.FILTER, "/proc/net/udp", timeout=2)] * 4,
        ])
        self.assertEqual(record, dict(reads=2, idle=2, errors=0, changes=0,
                                      videoDrops=31, audioDrops=2, videoPeakRx=2048, audioPeakRx=44))
        self.assertEqual(udp.issues(record), ["udp-drops"])
        self.assertEqual(udp.table(rows().replace("00000000:0000 ", "0100007F:AA34 "), UID),
                         {"video": ("72659", 0, 1536), "audio": ("72657", 0, 44)})

    def test_one_bad_or_foreign_row_invalidates_both_endpoints(self):
        text = rows()
        for invalid in (
            "", "header", rows(uid="10009"), rows(inode=72657), rows(inode=0),
            rows(drops=-2), rows(drops=2**32), rows(queue=2**32),
            text.replace("0100007F:", "00000000:"),
            text.replace("00000000:0000 ", "0200007F:8000 "),
            text.replace("170C", "170D"), text.replace("170C", "170E"),
            text.replace("uid timeout", "timeout uid"), text.rsplit("\n", 1)[0],
            text + "\n" + text.splitlines()[1],
        ):
            with self.assertRaises(ValueError):
                udp.table(invalid, UID)

    def test_shell_failure_stops_sampling_and_does_not_leak_content(self):
        for err in [PermissionError("private"), subprocess.CalledProcessError(1, "private"),
                    subprocess.TimeoutExpired("private", 2), "private"]:
            dev, record = probe(err, rows())
            self.assertEqual(dev.shell.call_count, 2)
            self.assertEqual(record, dict(reads=0, errors=1, idle=0, changes=0))
            self.assertEqual(udp.issues(record), ["udp-readback"])
            dev = Mock()
            dev.shell.side_effect = [err]
            counter = udp.SocketCounters()
            counter.sample(dev, PACKAGE)
            self.assertEqual(counter.report(), record)

    def test_identity_and_counter_discontinuity_is_not_a_clean_run(self):
        for samples in ((rows(), rows(inode=72590)), (rows(), HEADER, rows()), (rows(drops=2), rows())):
            _, record = probe(*samples)
            self.assertEqual(record["changes"], 1)
            self.assertEqual(udp.issues(record), ["udp-readback"])
        _, sample = probe(rows(), rows())
        self.assertEqual(udp.issues(sample), [])
        for bad in (None, [], {}, dict(sample, reads=1), dict(sample, videoDrops=False), dict(sample, idle=-1)):
            self.assertEqual(udp.issues(bad), ["udp-readback"])

    def test_annotated_diagnostic_records_do_not_escape_into_normal_pairs(self):
        report = test_hp_summary.sample()
        report.update(scope=hp_summary.hp.LEGACY_NATIVE, sourceHz=60, socketReadback=True)
        for row in report["rows"]:
            if row["variant"] == "B":
                row["report"] = test_hp_summary.test_hp_compare.rated_trial(False)
            _, record = probe(rows(), rows())
            row["report"]["resourceRuns"][0]["socketCounters"] = dict(record, private="private")
        records = test_hp_summary.read(report)
        self.assertTrue(all(row["socketReadback"] == 1 and row["socket_videoPeakRx"] == 1536 for row in records))
        self.assertNotIn("private", str(records))
        for value in (False, "yes", None):
            with self.assertRaises(hp_summary.schema.probe.ProbeError):
                test_hp_summary.read(dict(report, socketReadback=value))
        sample = report["rows"][0]["report"]["resourceRuns"][0]["socketCounters"]
        sample["videoDrops"] = 5
        with self.assertRaises(hp_summary.schema.probe.ProbeError):
            test_hp_summary.read(report)
