"""Validate three guest epochs without aligning a host and a device clock.

The worker sends both channels serially, so an end before read bounds all
earlier sends. A later last send alone cannot date any particular datagram.
All original receiver rejections remain part of the diagnostic.
"""

import hashlib
import json

if __package__:
    from . import native_resize, resize_summary
else:
    import native_resize
    import resize_summary


def require(value, code):
    if not value:
        raise ValueError(code)


def last_send(begin, end, read, dispatch, worker):
    if end < read:
        return "before-read"
    if begin > dispatch and end < worker:
        return "after-dispatch"
    if begin > read and end < dispatch:
        return "after-read"
    if begin > read:
        return "after-read-boundary"
    return "overlap"


def epoch_records(values, answers, sample):
    require(len(answers) == 3 and isinstance(values, list) and len(values) == 36, "incomplete")
    require(all(type(n) is int and 0 <= n < 2**63 for n in values), "invalid-field")
    records = []
    accepted = [0, 0]
    committed = 0
    rejected = [0, 0]
    for index, answer in enumerate(answers):
        old, new, read, dispatch, worker, activated, *channels = values[index * 12:index * 12 + 12]
        require(old == index and new == answer["offer"] == index + 1, "generation")
        require(committed < read <= dispatch <= worker <= activated, "ordering")
        prior, valid = answer["prior"], answer["valid"]
        for counts in (prior, valid):
            require(isinstance(counts, list) and len(counts) == 2
                    and all(type(n) is int and 0 <= n < 2**31 for n in counts), "count")
        require(sum(prior) == answer["rejectedOld"], "rejection-count")
        row = dict(previous=old, next=new, readNs=read, dispatchNs=dispatch, workerNs=worker, activatedNs=activated,
                   hostWriteUs=answer["sendUs"])
        if sum(prior):
            row.update(hostFirstOldUs=answer["firstObservedUs"], hostLastOldUs=answer["lastObservedUs"])
        for ch, name in enumerate(("audio", "video")):
            count, begin, end = channels[ch * 3:ch * 3 + 3]
            received = valid[ch] - accepted[ch]
            rejected[ch] += prior[ch]
            require(received >= 0 and count == received + prior[ch], "accounting")
            record = dict(sent=count, valid=received, rejectedPrior=prior[ch])
            if count:
                require(index > 0 and committed <= begin <= end <= worker, "send-order")
                record.update(lastBeginNs=begin, lastEndNs=end,
                              interval=last_send(begin, end, read, dispatch, worker))
            else:
                require(begin == end == 0, "empty-channel")
            row[name] = record
        accepted = valid
        committed = activated
        records.append(row)
    require(sum(rejected) == sample["rejectedPriorFeedback"], "missing-prior")
    for ch, name in enumerate(("Audio", "Video")):
        require(rejected[ch] <= sample["rejected" + name + "Feedback"]
                and accepted[ch] <= sample[name.lower() + "Feedback"] + sample["queued" + name + "Feedback"],
                "bad-total")
    return records


def analyze(raw, mode):
    """Keep only checked counters and fixed diagnostic labels, even on failure."""
    result = dict(mode=mode, reportSha256=hashlib.sha256(raw).hexdigest(), matched=False)
    try:
        report = json.loads(raw)
        require(report["diagnostic"] == "guest-clock" and report["eligible"] is False
                and report["passed"] is False and report["emulator"] is True, "wrong-trial")
        sample = report["sample"]
        require(mode in ("A", "B") and sample["drainBeforeAnswer"] is (mode == "A"), "wrong-order")
        require(type(report["complete"]) is bool, "bad-completion")
        fields = {}
        for field in resize_summary.COUNTERS + resize_summary.FLAGS:
            value = sample.get(field)
            require(value is None or type(value) in (bool, int) and 0 <= value < 2**53, "bad-sample")
            if value is not None:
                fields[field] = value
        failures = report["failures"]
        expected = native_resize.failures(fields)
        require(set(expected) <= set(failures) <= {*expected, "transport", "unexpected-connection"}, "wrong-result")
        passed = report["complete"] and not failures
        require(report["observedChecksPassed"] is passed, "wrong-result")
        result.update(complete=report["complete"], observedChecksPassed=passed, failures=failures, peer=fields)
        result.update(resize_summary.diagnostics(report, quiet=False))
        result["hostTrace"] = resize_summary.trace(report)
        result["epochs"] = epoch_records(report["guestNs"], report["timing"]["handover"], fields)
        result["matched"] = True
    except (KeyError, TypeError, ValueError, IndexError) as exc:
        codes = ("generation", "ordering", "incomplete", "count", "accounting", "rejection-count",
                 "missing-prior", "bad-total", "send-order", "empty-channel", "wrong-order", "wrong-result")
        result["error"] = exc.args[0] if type(exc) is ValueError and exc.args and exc.args[0] in codes else "invalid"
    return result
