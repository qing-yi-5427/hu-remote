"""Run Hu's Android regression suite against disposable, offline emulators only."""
import argparse
from contextlib import ExitStack, contextmanager, nullcontext
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
from xml.etree import ElementTree


HERE = Path(__file__).resolve().parent
DEBUG_PACKAGE = "top.qyvega.hu.debug"
NATIVE_PACKAGE = "top.qyvega.hu.nativeqa.debug"
CLOCK_TARGETS = {
    "baseline": "top.qyvega.hu.nativeqa.resizeclock.debug",
    "candidate": "top.qyvega.hu.nativeqa.resizeclock.candidate.debug",
}
NATIVE_TESTS = 52
RUNNER = DEBUG_PACKAGE + ".test/androidx.test.runner.AndroidJUnitRunner"
SWITCHES = ("huMacFixture", "huSyntheticClipboard", "huSshFixture", "huUi", "huMedia",
            "huHpFixture", "huWindow", "huDiscoveryUi", "huPip")
HIDDEN = getattr(subprocess, "CREATE_NO_WINDOW", 0)
RENDERERS = ("SurfaceView", "TextureView", "OpenGL ES · TextureView")
ERRORS = ("media-verification", "session-ended", "timeout", "activity-unavailable", "import", "media-link",
          "media-stats", "resource-release", "observation-limit")
MINIMUM = dict(commitsDelta=30, audioFramesDelta=60, videoPacketsDelta=31,
               audioPacketsDelta=60, feedbackDelta=10, batchesDelta=1, sampleMs=5000)
RESOURCES = """threads fds mediaThreads linkWorkers nativeHeap avcStarts avcEnds audioStarts audioEnds
    releaseErrors codecErrors lastCodecError trackErrors finalUnderruns trackReopens surfaceLosses""".split()
RELAY = """audioRejected videoRejected rejectedOtherPort configurations relayCommits audioBatches videoBatches
    singleVideoBatches""".split()
# Optional stage totals. A missing stage was not sampled and must not
# appear as a zero count, especially on older instrumented builds.
GAPS = """audioReceiveGaps audioReceiveGapPeakUs audioReceiveGapsBlocked
    videoReceiveGaps videoReceiveGapPeakUs videoReceiveGapsBlocked
    audioDeliveryGaps audioDeliveryGapPeakUs videoDeliveryGaps videoDeliveryGapPeakUs
    submitGaps submitGapPeakUs""".split()
GAP_DELTAS = [key + "Delta" for key in GAPS if not key.endswith("PeakUs")]
POINT = RELAY + GAPS + """elapsedPollMs hpGeneration sinkGeneration audioGeneration reofferGeneration assemblyStalls
    videoChanges audioChanges
    submitted referenceOnly skippedBeforeDecode catchUps supersededOutputs processingQueueSize oldestQueuedAgeMs pendingCommits
    peakBatchFeedUs peakBatchFlushUs peakBatchChannel peakBatchAccepted
    audioBurstHits videoBurstHits audioQueuePeakBytes videoQueuePeakBytes
    pictures commits decoded updates videoPackets audioPackets audioFrames feedback batches rejected
    relayErrors audioErrors relaySample relayAgeMs peakBatchUs peakFlushUs receiveRetries""".split()
MEDIA = POINT + GAP_DELTAS + [key + "Delta" for key in RELAY] + list(MINIMUM) + """cycle window elapsedMs settledMs
    initialUnderruns underrunsDelta maxPollGapMs sampleStartMs picturesHz decodedHz commitsHz updatesHz
    submittedDelta referenceOnlyDelta skippedBeforeDecodeDelta catchUpsDelta supersededOutputsDelta
    modeMilliHz appMilliHz rateReads rateChanges surfaceVoteMilliHz surfaceVoteCount surfaceVoteErrors
    audioFramesHz audioUnderruns audioConcealed audioQueueMs audioWorkerMs audioDroppedSamples
    audioBaseMs audioTargetMs audioStartFrames audioExpandedMs pcmSamples pcmExcluded
    pcmQueueP50Ms pcmQueueP95Ms pcmQueueP99Ms pcmDeviceP50Ms pcmDeviceP95Ms pcmDeviceP99Ms
    pcmTotalP50Ms pcmTotalP95Ms pcmTotalP99Ms
    peakPollRoundTripMs audioStartupTrimMs audioClockAdjustedMs width height stripes dropped surfaceP95Ms inputP95Ms
    packetToCommitP50Ms packetToCommitP95Ms packetToCommitP99Ms decoderErrors audioQueueDrops
    assemblySkipped assemblyMalformed keyPictures burstReferenceOnly peakPending decoderP95Ms assemblyP95Ms
    lateStripes beforeKey adaptiveLevel audioRestarts audioFailure
    audioSenderReports videoSenderReports correlatedAudio correlatedVideo renderTimes trackTimes headTimes
    avPairs avSignedP50Ms avP50Ms avP95Ms avP99Ms avHeadPairs avHeadSignedP50Ms avHeadP50Ms avHeadP95Ms avHeadP99Ms
    submitToCommitP95Ms peakBatchPackets relayAudioPackets relayVideoPackets rendererSwitches
    invalidWindows maxRejected maxRelayErrors maxAudioErrors finalRelaySample finalRelayAfterMs""".split()
TRACK_CONFIG = ("trackRate", "trackMode", "trackCapacityFrames", "trackBufferFrames")
TRACK_COUNTS = TRACK_CONFIG + (
    "trackReads", "trackChanges", "trackUnavailable", "trackThresholdFrames",
    "headDeltaSamples", "headDeltaSkipped", "headDeltaRepeated",
)
TRACK_DELTAS = ("headDeltaP50Ms", "headDeltaP95Ms", "headDeltaP99Ms")
MEDIA.extend(TRACK_COUNTS + TRACK_DELTAS)
TUNNEL_VIDEO = "packets packetsPerSecond durationMs gapsGe25ms gapsGt50ms peakGapUs".split()
OFFER = "atMs offer requested stripes frames videoPackets audioPackets videoFeedback audioFeedback rejectedFeedback".split()
FIXTURE = OFFER[3:] + """session sessionElapsedMs offers width height videoBytes acks rateReports pauseMs pauseCount
    pauseAtMs pauseAtOffer pauseAtFrame pauseElapsedMs workerStopTimeouts peakAudioSendGapUs peakFrameSendGapUs
    videoBurstUs videoBurstGroups videoHz videoClockHz
    audioSenderReports videoSenderReports rejectedBeforeRestartMedia rejectedAudioFeedback rejectedVideoFeedback""".split()
SILENCE_MS = 3000


def udp_rcvbuf_errors(text):
    """Match the Udp header by name. Never infer a value from the column position."""
    rows = [words[1:] for line in text.splitlines() if (words := line.split()) and words[0] == "Udp:"]
    if len(rows) != 2 or len(rows[0]) != len(rows[1]) or rows[0].count("RcvbufErrors") != 1:
        return None
    value = rows[1][rows[0].index("RcvbufErrors")]
    if re.fullmatch(r"[0-9]{1,20}", value) and int(value) < 2**64:
        return int(value)
    return None


def long_pause_reoffer(fixture):
    # Measure the first new offer, even when a later one starts the final
    # stable stream. A busy worker may take extra time to notice its stop.
    fields = ("pauseAtOffer", "pauseAtMs", "pauseElapsedMs")
    if not all(type(fixture.get(k)) is int and fixture[k] >= 0 for k in fields):
        return False
    if fixture.get("pauseInterrupted") is not True or fixture["pauseElapsedMs"] < SILENCE_MS:
        return False
    first = next((row for row in fixture.get("offerEvents", [])
                  if row.get("offer") == fixture["pauseAtOffer"] + 1), None)
    if first is None or type(first.get("atMs")) is not int:
        return False
    # Each host time is rounded separately to the nearest millisecond.
    elapsed = first["atMs"] - fixture["pauseAtMs"]
    return SILENCE_MS <= elapsed <= fixture["pauseElapsedMs"] + 1


def counters(source, numbers, flags=()):
    if not isinstance(source, dict):
        return {}
    result = {}
    for key in numbers:
        value = source.get(key)
        if type(value) in (int, float) and abs(value) < 2**53 and math.isfinite(value):
            result[key] = value
    for key in flags:
        if type(source.get(key)) is bool:
            result[key] = source[key]
    return result


def fixture_counts(source):
    result = counters(source, FIXTURE, ("mediaClosed", "pauseInterrupted", "workerStopped"))
    if "error" in source:
        result["fixtureError"] = True
    requests = source.get("requestedStripes")
    if isinstance(requests, list):
        result["requestedStripes"] = [n for n in requests[:8] if type(n) is int and n in (1, 4)]
    events = source.get("offerEvents")
    if isinstance(events, list):
        result["offerEvents"] = [counters(row, OFFER, ("startsMedia",)) for row in events[:8]]
    return result


def android_counts(source, point=False):
    flags = ("streaming", "reoffering", "deltaValid") if point else (
        "streaming", "reoffering", "encrypted", "virtual", "nativeSrtp", "audioRunning", "audioCorrecting",
        "hardware", "audioHardware", "lowLatency", "displayPriority", "panelVote",
        "sampleValid", "released")
    result = counters(source, POINT if point else MEDIA, flags + ("rendererConfirmed", "sampleVisible"))
    if source.get("rendererConfirmed") is True and source.get("renderer") in RENDERERS:
        result["renderer"] = source["renderer"]
    if not point:
        for key, label in (("decoder", "MediaCodec"), ("audioOutput", "AudioTrack")):
            if source.get(key) == label:
                result[key] = label
        if source.get("audioBackend") in ("MediaCodec", "FFmpeg"):
            result["audioBackend"] = source["audioBackend"]
        if isinstance(source.get("resources"), dict):
            result["resources"] = counters(source["resources"], RESOURCES, ("portsFree",))
        # One per cycle and one per stable SurfaceFlinger window.
        # These measure TCP packet reads, separate from fixture frame sends.
        for key in ("tunnelVideo", "sampleTunnelVideo"):
            counts = counters(source.get(key), TUNNEL_VIDEO)
            if counts:
                result[key] = counts
        if source.get("error") in ERRORS:
            result["error"] = source["error"]
        events = source.get("observations")
        if isinstance(events, list):
            result["observations"] = [android_counts(row, True) for row in events[:80] if isinstance(row, dict)]
    return result


def android_samples(raw, run, count, surface=None, windows=1, processes=None):
    # A failed launch can leave the previous app report in place.
    root = json.loads(raw)
    if not isinstance(root, dict) or type(root.get("runNumber")) is not int or root["runNumber"] != run:
        return []
    rows = [root] if count == 1 else root.get("cycles")
    if not isinstance(rows, list) or not 1 <= len(rows) <= count:
        return []
    if any(not isinstance(row, dict) or type(row.get("cycle")) is not int or row["cycle"] != index
           for index, row in enumerate(rows, 1)):
        return []
    samples = [android_counts(row) for row in rows]
    for sample, row in zip(samples, rows):
        if surface is not None:
            sample["surface"] = surface.result(row)
        if "windows" in row:
            segments = row["windows"]
            if not isinstance(segments, list) or len(segments) > windows:
                return []
            sample["windows"] = []
            previous = None
            for index, segment in enumerate(segments, 1):
                if (not isinstance(segment, dict) or type(segment.get("window")) is not int or
                        segment["window"] != index):
                    return []
                window = android_counts(segment)
                window["checksPassed"] = segment.get("failed") == []
                if surface is not None:
                    # Each cycle owns one contiguous sequence. Never bridge sessions.
                    current = dict(segment, cycle=segment.get("cycle", row["cycle"]))
                    window["surface"] = surface.result(current, previous)
                    previous = current
                sample["windows"].append(window)
            if (surface is not None and segments and sample["surface"].get("valid") and
                    row.get("sampleEndNs") == segments[-1].get("sampleEndNs")):
                sample["surface"] = sample["windows"][-1]["surface"]
    if processes is not None:
        pid = root.get("pid")
        if type(pid) is not int or pid <= 0 or pid in processes:
            return []
        processes.add(pid)
    return samples


def partial_report(raw, run, count):
    """Recover only a matching prefix after a failed multi-cycle invocation."""
    rows = []
    for line in raw.splitlines()[:count - 1]:
        try:
            item = json.loads(line)
        except (ValueError, RecursionError):
            break
        if not isinstance(item, dict) or type(item.get("runNumber")) is not int or item["runNumber"] != run:
            break
        row = item.get("sample")
        if not isinstance(row, dict) or type(row.get("cycle")) is not int or row["cycle"] != len(rows) + 1:
            break
        rows.append(row)
    return json.dumps(dict(runNumber=run, cycles=rows))


def recovery_evidence(sample, fixture):
    """Check each relative clock independently. An offer alone does not
    establish a complete measurement window on the replacement sink."""
    target = fixture.get("pauseAtOffer")
    replacements = [row for row in fixture.get("offerEvents", [])
                    if target and row.get("offer", 0) > target and row.get("startsMedia")]
    if not replacements:
        return False, False
    last = replacements[-1]
    if (not sample.get("sampleValid") or sample.get("sampleMs", 0) < 5000 or
            "atMs" not in last or fixture.get("sessionElapsedMs", 0) - last["atMs"] < 5000):
        return True, False
    points = sample.get("observations", [])
    start = sample.get("sampleStartMs")
    generations = ("hpGeneration", "sinkGeneration", "reofferGeneration", "audioGeneration")
    stable = any(start is not None and p.get("elapsedPollMs") == start and p.get("streaming")
                 and not p.get("reoffering") and all(k in sample and p.get(k) == sample[k] for k in generations)
                 for p in points)
    earlier = any(p.get("streaming") and p.get("hpGeneration") == sample.get("hpGeneration")
                  and p.get("sinkGeneration", 0) < sample.get("sinkGeneration", 0)
                  and p.get("reofferGeneration", 0) < sample.get("reofferGeneration", 0)
                  and p.get("commits", 0) > 0 and p.get("elapsedPollMs", 0) < (start or 0) for p in points)
    return True, stable and earlier


def audit_failures(sample, host, windows):
    """Validate bounded, allowlisted evidence independently of instrumentation status."""
    errors = []
    resources = sample.get("resources", {})
    if sample.get("error"):
        errors.append(sample["error"])
    if (sample.get("released") is not True or sample.get("settledMs", 0) < 2200 or
            resources.get("portsFree") is not True or
            any(resources.get(k) != 0 for k in ("linkWorkers", "mediaThreads", "releaseErrors"))):
        errors.append("teardown")
    for name in ("avc", "audio"):
        starts = resources.get(name + "Starts", -1)
        if starts <= 0 or starts != resources.get(name + "Ends"):
            errors.append(name)
    if (host.get("workerStopped") is not True or host.get("workerStopTimeouts") != 0 or host.get("fixtureError") or
            host.get("rejectedFeedback") != 0 or
            any(host.get(k, 0) <= 0 for k in ("offers", "audioFeedback", "videoFeedback"))):
        errors.append("fixture")
    if any(sample.get(k) != 0 for k in ("maxRejected", "maxRelayErrors", "maxAudioErrors")):
        errors.append("cycle-errors")
    segments = sample.get("windows", [])
    if len(segments) != windows:
        errors.append("window-count")
    if segments:
        # Older diagnostic exports do not have the trailing poll pair.
        last = segments[-1]
        if any(k in source for k in ("finalRelaySample", "finalRelayAfterMs") for source in (sample, last)):
            if (not all(type(last.get(k)) is int for k in ("relaySample", "finalRelaySample", "finalRelayAfterMs"))
                    or last["finalRelaySample"] <= last["relaySample"] or last["finalRelayAfterMs"] < 0
                    or any(sample.get(k) != last[k] for k in ("finalRelaySample", "finalRelayAfterMs"))):
                errors.append("final-media-stats")
    for index, w in enumerate(segments, 1):
        failed = [k for k in ("checksPassed", "streaming", "sampleValid", "sampleVisible", "encrypted",
                              "virtual", "nativeSrtp", "audioRunning") if w.get(k) is not True]
        failed.extend(k for k, limit in MINIMUM.items() if type(w.get(k)) is not int or w[k] < limit)
        failed.extend(k for k in ("rejected", "audioErrors", "relayErrors") if w.get(k) != 0)
        failed.extend(k for k in ("audioRejected", "videoRejected") if k in w and w[k] != 0)
        if w.get("reoffering") is not False or w.get("decoder") != "MediaCodec" or w.get("audioOutput") != "AudioTrack":
            failed.append("native-stream")
        if failed:
            errors.append(f"window {index}: " + ", ".join(failed))
    return errors


def performance_failures(sessions, limits, udp_delta):
    """Each cycle must pass on its own. VM counters cover the entire invocation."""
    problems = []
    strict = limits.get("requireContinuity")
    if strict and udp_delta != 0:
        value = udp_delta if udp_delta is not None else "unavailable"
        problems.append(f"vmUdpRcvbufErrorsDelta={value}, expected 0")
    for row in sessions:
        sample, host = row["android"], row["fixture"]
        prefix = f"cycle {row['index']} "
        if "window-count" in row.get("auditFailures", ()):
            problems.append(prefix + "incomplete Android windows")
        if strict:
            for key in ("reofferGeneration", "assemblyStalls", "invalidWindows", "rejected", "maxRejected",
                        "offers", "rejectedFeedback"):
                source = host if key in ("offers", "rejectedFeedback") else sample
                expected = 1 if key == "offers" else 0
                value = source.get(key, "unavailable")
                if type(value) is not int or value != expected:
                    problems.append(f"{prefix}{key}={value}, expected {expected}")
        windows = sample.get("windows") or [sample]
        for i, window in enumerate(windows, 1):
            label = prefix if len(windows) == 1 else prefix + f"window {i} "
            problems.extend(window_failures(window, limits, label))
        if sample.get("windows") and sample.get("error"):
            problems.append(prefix + sample["error"])
    return problems


def window_failures(sample, limits, prefix):
    problems = []
    invalid = [key for key in ("sampleValid", "sampleVisible", "streaming") if sample.get(key) is not True]
    if sample.get("reoffering") is not False:
        invalid.append("reoffering")
    if sample.get("sampleMs", 0) < 5000:
        invalid.append("sampleMs < 5000")
    if sample.get("checksPassed") is False:
        invalid.append("window checks")
    if sample.get("error"):
        invalid.append(sample["error"])
    if invalid:
        problems.append(prefix + "invalid Android sample, check " + ", ".join(invalid))
    metrics = [("minCommitHz", "commitsHz", sample)]
    if ("minSurfaceHz" in limits or "maxSurfaceOver50ms" in limits or
            (limits.get("requireContinuity") and "surface" in sample)):
        # Only SurfaceSampler supplies this field, never the app's output callbacks.
        surface = sample.get("surface", {})
        if surface.get("valid") is True:
            metrics.extend([("minSurfaceHz", "fps", surface), ("maxSurfaceOver50ms", "over50ms", surface)])
        else:
            problems.append(prefix + "invalid SurfaceFlinger sample, " + surface.get("reason", "unavailable"))
    for name, key, source in metrics:
        if name not in limits:
            continue
        value, limit = source.get(key), limits[name]
        maximum = key == "over50ms"
        if (type(value) not in (int, float) or not math.isfinite(value) or value < 0 or
                (maximum and type(value) is not int)):
            problems.append(f"{prefix}{name} requires a valid {key} measurement")
        elif (value > limit if maximum else value < limit):
            problems.append(f"{prefix}{key}={value}, expected {'<=' if maximum else '>='} {limit}")
    return problems


def clock_failures(sample, fixture, require_timestamps):
    """SR receipt alone never certifies a local output timestamp."""
    problems = []
    for source in ("audio", "video"):
        field = source + "SenderReports"
        if not 0 < sample.get(field, 0) <= fixture.get(field, 0):
            problems.append(field)
        key = "correlated" + source.title()
        if sample.get(key, 0) <= 0:
            problems.append(key)
    if require_timestamps:
        pairs = sample.get("avPairs", 0)
        if (sample.get("renderer") != "SurfaceView" or not sample.get("rendererConfirmed") or
                sample.get("stripes") != 1 or not 0 < pairs <= min(sample.get("trackTimes", 0),
                                                                    sample.get("renderTimes", 0))):
            problems.append("avPairs")
        if ("avSignedP50Ms" not in sample or not
                0 <= sample.get("avP50Ms", -1) <= sample.get("avP95Ms", -1) <= sample.get("avP99Ms", -1)):
            problems.append("avDistribution")
    return problems


AUDIO_START_MS = (40, 60, 80, 100)


def audio_start_failures(sample, fixture, requested):
    """Only compare confirmed thresholds and fresh, time-stamped PCM output."""
    problems = []
    windows = sample.get("windows") or []
    if not windows:
        return ["missingWindows"]
    pcm = pairs = 0
    for index, window in enumerate(windows, 1):
        prefix = f"window{index}/"
        problems.extend(prefix + key for key in clock_failures(window, fixture, True))
        if (window.get("audioBaseMs") != requested or window.get("audioStartFrames") != requested * 48 or
                not requested <= window.get("audioTargetMs", -1) <= 130):
            problems.append(prefix + "threshold")
        # The PCM trace and the native clock pair are sampled by different
        # threads. Require progress within each series, not simultaneous totals.
        if (window.get("pcmSamples", 0) <= pcm or
                window.get("pcmExcluded") != 0 or window.get("avPairs", 0) <= pairs):
            problems.append(prefix + "observations")
        pcm = window.get("pcmSamples", 0)
        pairs = window.get("avPairs", 0)
        for name in ("pcmQueue", "pcmDevice", "pcmTotal"):
            p50, p95, p99 = (window.get(f"{name}P{rank}Ms", -1) for rank in (50, 95, 99))
            if not 0 <= p50 <= p95 <= p99 <= 2000:
                problems.append(prefix + name)
        for key in ("audioStartupTrimMs", "audioDroppedSamples", "audioQueueDrops", "audioUnderruns",
                    "audioErrors", "audioConcealed", "audioRestarts"):
            if window.get(key) != 0:
                problems.append(prefix + key)
    return problems


class MediaLog:
    """Pair by fixture connection order and instrumentation cycle, never by a nearest timestamp."""
    def __init__(self, path=None, pause_ms=0, require_reoffer=False, limits=None, windows=1, fresh_cycles=0,
                 size=None, stripes=None, sender_reports=False, require_timestamps=False, video_burst_us=0,
                 audio_start_ms=None, video_hz=60, panel_vote=False):
        self.panel_vote = panel_vote
        self.video_hz = video_hz
        self.audio_start_ms = audio_start_ms
        self.video_burst_us = video_burst_us
        self.sender_reports, self.require_timestamps = sender_reports, require_timestamps
        self.size, self.stripes = size, stripes
        self.path, self.pause_ms, self.require_reoffer = path, pause_ms, require_reoffer
        self.limits = limits
        self.windows, self.fresh_cycles = windows, fresh_cycles
        self.processes = set() if fresh_cycles else None
        self.udp_total = 0
        self.fixtures = {}
        self.sessions = []
        self.resources = []

    def observe(self, line):
        try:
            raw = json.loads(line)
        except (ValueError, RecursionError):
            return
        if isinstance(raw, dict) and type(raw.get("session")) is int and 1 <= raw["session"] <= 21:
            self.fixtures[raw["session"]] = fixture_counts(raw)

    def record(self, samples, count, failed, udp_delta=None):
        offset = len(self.sessions)
        expected = len(samples) if failed else count
        # A worker that misses its five-second stop deadline still publishes
        # the failure counter. No extra wait when the summaries are ready.
        deadline = time.monotonic() + (5.5 if samples else 1.5)
        while offset + max(1, expected) not in self.fixtures and time.monotonic() < deadline:
            time.sleep(.05)
        complete = len(samples) == count
        for i in range(1, count + 1):
            index = offset + i
            sample = samples[i - 1] if i <= len(samples) else {}
            fixture = self.fixtures.get(index, {})
            if failed and not sample and not fixture:
                break
            resumed, stable = recovery_evidence(sample, fixture)
            row = dict(index=index, android=sample, fixture=fixture, reofferedAfterPause=resumed,
                       stableAfterReoffer=stable)
            if self.sender_reports:
                issues = clock_failures(sample, fixture, self.require_timestamps)
                if self.audio_start_ms is not None:
                    issues.extend(audio_start_failures(sample, fixture, self.audio_start_ms))
                if issues:
                    row["clockFailures"] = issues
                    complete = False
            if self.pause_ms >= SILENCE_MS:
                row["reofferedAfter3sPause"] = long_pause_reoffer(fixture)
                if self.require_reoffer and not row["reofferedAfter3sPause"]:
                    complete = False
            if self.windows > 1 or self.fresh_cycles or "windows" in sample or "resources" in sample:
                errors = audit_failures(sample, fixture, self.windows)
                if errors:
                    row["auditFailures"] = errors
                    complete = False
            self.sessions.append(row)
            summary = dict(row, android={k: v for k, v in sample.items() if k not in ("observations", "windows")})
            if "windows" in sample:
                summary["windows"] = len(sample["windows"])
            print("Media diagnostics", json.dumps(summary, allow_nan=False), flush=True)
            if (not fixture or fixture.get("workerStopTimeouts") or
                    (self.pause_ms and fixture.get("pauseCount") != 1) or
                    (self.require_reoffer and not stable)):
                complete = False
        # A completed prefix of a fresh-process run is only diagnostic until
        # all requested connections have independently passed.
        final = complete and (not self.fresh_cycles or len(self.sessions) == self.fresh_cycles)
        report = dict(sessions=self.sessions, complete=final, passed=final and not failed)
        if self.sender_reports:
            report.update(senderReports=True, requireOutputTimestamps=self.require_timestamps)
            if self.audio_start_ms is not None:
                report["audioStartMs"] = self.audio_start_ms
        if self.resources:
            report["resourceRuns"] = self.resources
        if self.windows > 1:
            report["requestedWindows"] = self.windows
        if self.fresh_cycles:
            report["freshProcess"] = True
            report["requestedCycles"] = self.fresh_cycles
            self.udp_total = (self.udp_total + udp_delta if self.udp_total is not None and udp_delta is not None
                              else None)
            udp_delta = self.udp_total
        if udp_delta is not None:
            # One instrumentation invocation may contain multiple cycles.
            report["vmUdpRcvbufErrorsDelta"] = udp_delta
            print(f"VM UDP RcvbufErrors increased by {udp_delta} during measurement.", flush=True)
        if self.limits:
            problems = performance_failures(self.sessions, self.limits, udp_delta)
            if len(samples) != count:
                problems.append(f"received {len(samples)} of {count} Android samples")
            result = dict(functionalPassed=report["passed"], performancePassed=not problems,
                          performanceLimits=self.limits, performanceFailures=problems)
            report.update(result, passed=report["passed"] and not problems)
            print("Media acceptance", json.dumps(result, allow_nan=False), flush=True)
        if self.path:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile(dir=self.path.parent, delete=False) as out:
                tmp = Path(out.name)
            try:
                tmp.write_text(json.dumps(report, allow_nan=False, indent=2) + "\n", encoding="utf-8")
                tmp.replace(self.path)
            finally:
                tmp.unlink(missing_ok=True)
        if not complete and not failed:
            raise RuntimeError("Incomplete media report or requested schedule not observed")
        if not failed and report.get("performanceFailures"):
            raise RuntimeError("Media performance checks failed: " + "; ".join(report["performanceFailures"]))


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def fixture(stack, name, media=None, *, motion=None, observe=None):
    # Resolve a cached interpreter first so the child we own is the listener,
    # not a package manager that could leave an orphan on shutdown.
    python, env = sys.executable, os.environ.copy()
    if name == "ssh" and importlib.util.find_spec("paramiko") is None:
        python, site = json.loads(subprocess.check_output(
            ["uv", "run", "--offline", "--with", "paramiko", "python", "-B", "-c",
             "import json,paramiko,sys,pathlib;print(json.dumps([sys._base_executable,"
             "str(pathlib.Path(paramiko.__file__).parent.parent)]))"], text=True, timeout=25))
        env["PYTHONPATH"] = site
    elif os.name == "nt" and sys.prefix != sys.base_prefix:
        # Windows venv launchers create a second process. Keep the fixture's
        # PID under direct control so killing its launcher cannot orphan it.
        python = sys._base_executable
        env["PYTHONPATH"] = os.pathsep.join(sys.path)
    args = [python, "-B", str(HERE / f"{name}_fixture.py"), "--ephemeral"]
    if motion:
        if name != "mac" or media:
            raise ValueError("motion requires the isolated desktop fixture")
        args.extend(("--motion-fps", str(getattr(motion, "fps", 60)), "--report", str(motion.report)))
        if motion.grid:
            args.append("--motion-grid")
    if media and media.size:
        args.extend(("--size", media.size))
    if media and media.stripes:
        args.extend(("--stripes", str(media.stripes)))
    if media and media.pause_ms:
        args.extend(("--pause-ms", str(media.pause_ms)))
    if media and getattr(media, "sender_reports", False) is True:
        args.append("--sender-reports")
    if media and getattr(media, "video_hz", 60) != 60:
        args.extend(("--hz", str(media.video_hz)))
    if media and getattr(media, "video_burst_us", 0):
        args.extend(("--video-burst-us", str(media.video_burst_us)))
    if media and media.windows > 1:
        args.extend(("--seconds", "120"))
    proc = subprocess.Popen(args,
                            stdout=subprocess.PIPE, env=env, creationflags=HIDDEN)
    stack.callback(stop, proc)
    greeting = []

    def drain():
        with proc.stdout:
            greeting.append(proc.stdout.readline())
            for line in proc.stdout:
                if media:
                    media.observe(line)
                if observe:
                    observe(line)

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    deadline = time.monotonic() + 25
    while not greeting and time.monotonic() < deadline:
        reader.join(.05)
    if not greeting or not greeting[0]:
        raise RuntimeError(f"{name} fixture failed to start")
    ready = json.loads(greeting[0])
    if not ready.get("ready"):
        raise RuntimeError(f"{name} fixture not ready")
    return ready


def feedback_clock(output):
    """One three-generation response. Do not return any instrumentation text."""
    rows = re.findall(r"^INSTRUMENTATION_STATUS: huFeedbackV1=([^\n]*)$", output, re.M)
    if len(rows) != 1 or not re.fullmatch(r"[0-9]{1,19}(?:/[0-9]{1,19}){35}\r?", rows[0]):
        raise RuntimeError("Missing or ambiguous guest feedback clock")
    values = [int(value) for value in rows[0].split("/")]
    if max(values) >= 2**63:
        raise RuntimeError("Invalid feedback clock")
    return values


def resize_timeline(output, *, failed):
    """Accept only monotonic relative UI times, never instrumentation text."""
    rows = re.findall(r"^INSTRUMENTATION_STATUS: huResizeV1=([^\n]*)$", output, re.M)
    if not rows and failed:
        return []
    if len(rows) != 1 or not re.fullmatch(r"0(?:/[0-9]{1,9}){0,8}\r?", rows[0]):
        raise RuntimeError("Missing or ambiguous resize timeline")
    offsets = [int(value) for value in rows[0].split("/")]
    if offsets != sorted(offsets) or (not failed and len(offsets) != 9):
        raise RuntimeError("Invalid resize timeline")
    return offsets


class Tablet:
    package = DEBUG_PACKAGE
    runner = RUNNER
    native = False
    software_audio = False
    observe_process = False
    observe_host_decoder = False
    observe_guest_clock = False
    udp_readback = False

    def __init__(self, serial, native=False, *, resize_clock=False):
        self.native = native
        slot = "baseline" if resize_clock is True else resize_clock
        if slot is not False and (not native or slot not in CLOCK_TARGETS):
            raise ValueError("Use an isolated native clock build")
        if native:
            self.package = CLOCK_TARGETS[slot] if slot else NATIVE_PACKAGE
            self.runner = self.package + ".test/androidx.test.runner.AndroidJUnitRunner"
        if not re.fullmatch(r"emulator-\d{4,5}", serial):
            raise ValueError("Specify a disposable Android emulator, e.g. emulator-5574")
        self.adb = ["adb", "-s", serial]
        if self.run("shell", "getprop", "ro.kernel.qemu") != "1":
            raise RuntimeError("This suite never runs on a physical device")
        if (self.run("shell", "cmd", "connectivity", "airplane-mode") != "enabled" or
                self.run("shell", "settings", "get", "global", "wifi_on") not in ("0", "3")):
            raise RuntimeError("Use airplane mode with Wi-Fi off on the disposable emulator")
        if self.runner not in self.run("shell", "pm", "list", "instrumentation"):
            raise RuntimeError("Install Hu Debug and its matching AndroidTest APK first")

    def run(self, *args, timeout=12):
        return subprocess.check_output(self.adb + list(args), encoding="utf-8", timeout=timeout).strip()

    @contextmanager
    def software_keyboard(self):
        # The full suite asks for an actual on-screen IME, even when the AVD
        # also emulates a hardware keyboard. Never change a physical device.
        key = "show_ime_with_hard_keyboard"
        read = ("shell", "settings", "get", "secure", key)
        previous = self.run(*read)
        if previous not in ("0", "null"):
            yield
            return
        restore = ("delete", "secure", key) if previous == "null" else ("put", "secure", key, previous)
        try:
            self.run("shell", "settings", "put", "secure", key, "1")
            print("Enabled the emulator's on-screen keyboard for the UI suite.", flush=True)
            yield
        finally:
            if self.run(*read) == "1":
                self.run("shell", "settings", *restore)

    def map(self, stack, remote, local):
        src, dst = f"tcp:{remote}", f"tcp:{int(local)}"
        self.run("reverse", "--no-rebind", src, dst)

        def unmap():
            if any(row.split()[-2:] == [src, dst] for row in self.run("reverse", "--list").splitlines()):
                self.run("reverse", "--remove", src)

        stack.callback(unmap)

    def full_screen_tip(self):
        # Android's one-time navigation hint takes focus from the test app.
        # Never confirm a permission, keyguard prompt or an app-owned dialog.
        windows = self.run("shell", "dumpsys window | grep -E 'mCurrentFocus=|mFocusedApp='")
        if "ImmersiveModeConfirmation" not in windows or self.package + "/" not in windows:
            return False
        dump = self.run("exec-out", "uiautomator", "dump", "/dev/tty")
        xml = re.search(r"<hierarchy\b.*?</hierarchy>", dump, re.S)
        if not xml:
            return False
        root = ElementTree.fromstring(xml[0])
        title = root.find(".//*[@package='android'][@resource-id='android:id/immersive_cling_title']")
        button = root.find(".//*[@package='android'][@resource-id='android:id/ok'][@clickable='true']")
        if title is None or button is None:
            return False
        x, y, right, bottom = map(int, re.findall(r"\d+", button.get("bounds")))
        if self.run("shell", "dumpsys window | grep -E 'mCurrentFocus=|mFocusedApp='") != windows:
            return False
        self.run("shell", "input", "tap", str((x + right) // 2), str((y + bottom) // 2))
        print("Dismissed Android's first-use full-screen hint.", flush=True)
        return True

    def test(self, arguments, expected, timeout=240, *, exchange_metrics=False, key_metrics=False,
             resize_marks=None, resize_clock=None):
        cmd = self.adb + ["shell", "am", "instrument", "-w", "-r", *arguments, self.runner]
        with tempfile.TemporaryFile() as output:
            proc = subprocess.Popen(cmd, stdout=output, stderr=subprocess.STDOUT, creationflags=HIDDEN)
            try:
                start = time.monotonic()
                check_hint = (resize_clock is None and self.run(
                    "shell", "settings", "get", "secure", "immersive_mode_confirmations") != "confirmed")
                while proc.poll() is None:
                    if check_hint and time.monotonic() - start < 20 and self.full_screen_tip():
                        check_hint = False
                    if time.monotonic() - start > timeout:
                        raise TimeoutError("Android tests stalled")
                    time.sleep(.8)
            finally:
                if proc.poll() is None:
                    stop(proc)
                    self.run("shell", "am", "force-stop", self.package)
            output.seek(0)
            result = output.read().decode("utf-8", "replace")
        codes = [int(c) for c in re.findall(r"INSTRUMENTATION_STATUS_CODE: (-?\d+)", result)]
        if resize_marks is not None:
            resize_marks.extend(resize_timeline(result, failed=any(code < 0 for code in codes)))
        if resize_clock is not None:
            resize_clock.extend(feedback_clock(result))
        if proc.returncode or codes.count(0) != expected or any(code < 0 for code in codes):
            # Instrumentation output may contain arbitrary assertion text.
            print(f"Passed {codes.count(0)} of {expected}, non-successes {sum(c < 0 for c in codes)}", file=sys.stderr)
            raise RuntimeError("Android suite failed or skipped a case")
        seconds = round(time.monotonic() - start, 1)
        print(f"{expected} passed, no skips, {seconds:.1f}s", flush=True)
        if key_metrics:
            rows = re.findall(r"^INSTRUMENTATION_STATUS: huKeyV1=([0-9/,]{1,4096})\r?$", result, re.M)
            if len(rows) != 1:
                raise RuntimeError("Missing or ambiguous input measurements")
            return rows[0]
        if exchange_metrics:
            rows = re.findall(r"^INSTRUMENTATION_STATUS: huExchangeV1=([0-9/]{1,224})\r?$", result, re.M)
            if len(rows) != 1:
                raise RuntimeError("Missing or ambiguous exchange measurements")
            return rows[0]
        return dict(tests=expected, failures=0, skipped=0, seconds=seconds)

    def vm_udp_errors(self):
        try:
            return udp_rcvbuf_errors(self.run("shell", "grep '^Udp:' /proc/net/snmp 2>/dev/null", timeout=2))
        except (OSError, subprocess.SubprocessError, ValueError):
            return None

    def media(self, log, cycles=3, full=False, measure_surface=False, measure_udp=False):
        # The marker is local to the app report and is never exported.
        run = time.monotonic_ns() % 2_147_483_646 + 1
        args = ["-e", "huHpRun", str(run)]
        if log.audio_start_ms is not None:
            args.extend(("-e", "huHpStartMs", str(log.audio_start_ms)))
        if getattr(log, "panel_vote", False) is True:
            if not self.native:
                raise ValueError("The direct panel experiment requires native playback")
            args.extend(("-e", "huHpPanelVote", "true"))
        if self.software_audio:
            args.extend(("-e", "huHpSoftware", "true"))
        if log.size:
            args.extend(("-e", "huHpSize", log.size))
        if full:
            args.extend(arg for flag in SWITCHES for arg in ("-e", flag, "true"))
            if self.native:
                args.extend(("-e", "huStartupFixture", "true", "-e", "huGuestFixture", "true",
                             "-e", "huResizeFixture", "true"))
        else:
            args.extend(("-e", "huHpFixture", "true", "-e", "huHpCycles", str(cycles),
                         "-e", "huHpWindows", str(log.windows),
                         "-e", "class", "top.qyvega.hu.HpLoopbackAndroidTest"))
        resources = nullcontext()
        if self.observe_process:
            if __package__:
                from .process_metrics import ProcessSampler
            else:
                from process_metrics import ProcessSampler
            resources = ProcessSampler(self.adb[-1], self.package, udp_readback=self.udp_readback,
                                       host_decoder=self.observe_host_decoder, guest_clock=self.observe_guest_clock)
        monitor = nullcontext()
        if measure_surface:
            if __package__:
                from .hp_surface import SurfaceSampler
            else:
                from hp_surface import SurfaceSampler
            monitor = SurfaceSampler(lambda command: self.run("shell", command, timeout=2), native=self.native)
        failed = True
        surface = None
        udp_delta = None
        try:
            with resources, monitor as surface:
                before = self.vm_udp_errors() if measure_udp else None
                try:
                    expected = 1
                    if full:
                        # RawSurfaceAndroidTest uses @SdkSuppress(minSdkVersion = 34).
                        if self.native:
                            expected = NATIVE_TESTS
                        else:
                            expected = 30 if int(self.run("shell", "getprop", "ro.build.version.sdk")) >= 34 else 26
                    outcome = self.test(args, expected, max(240, (32 + 7 * (log.windows - 1)) * cycles + 15))
                finally:
                    if measure_udp:
                        after = self.vm_udp_errors()
                        if before is not None and after is not None and after >= before:
                            udp_delta = after - before
            failed = False
        finally:
            try:
                raw = self.run("shell", "run-as", self.package, "cat",
                               "files/hp-loopback.json", "2>/dev/null || true")
                if failed and cycles > 1 and not raw:
                    partial = self.run("shell", "run-as", self.package, "cat",
                                       "files/hp-loopback.json.part", "2>/dev/null || true")
                    raw = partial_report(partial, run, cycles)
                samples = android_samples(raw, run, cycles, surface, log.windows, log.processes)
            except (OSError, subprocess.SubprocessError, ValueError, RecursionError):
                samples = []
            try:
                if self.observe_process:
                    log.resources.append(resources.report())
                log.record(samples, cycles, failed, udp_delta)
            except Exception:
                if not failed:
                    raise
                print("Media diagnostics unavailable", file=sys.stderr)
        return outcome


def main(argv=None, *, native_reports=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", action="store_true", help="Run the isolated Rust + Kotlin debug APK")
    parser.add_argument("--force-software-audio", action="store_true", help="Exercise the replaceable AAC fallback")
    parser.add_argument("--audio-start-ms", type=int, choices=AUDIO_START_MS,
                        help="Debug-only native AudioTrack start threshold. Requires output timestamp checks")
    parser.add_argument("--media-size", choices=("1920x1080", "2728x1818", "3408x2272", "3840x2160"),
                        help="Match the virtual resolution and the generated HP stream")
    parser.add_argument("--media-stripes", type=int, choices=(1,4), help="Require one or four AVC stripes")
    parser.add_argument("--disposable-emulator", required=True,
                        help="Replaces test app preferences and the emulator's clipboard")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--repeat-media", action="store_true", help="Follow the suite with media sessions")
    group.add_argument("--media-only", action="store_true", help="Only run media sessions")
    parser.add_argument("--measure-surface", action="store_true",
                        help="Media-only. Sample the matching debug SurfaceFlinger layer for each stable window")
    parser.add_argument("--measure-process", action="store_true",
                        help="Also collect main-process CPU/PSS and optional host-wide CPU/GPU counters")
    parser.add_argument("--measure-host-decoder", action="store_true",
                        help="Include host NVIDIA video decode utilization in the existing GPU sample")
    parser.add_argument("--measure-guest-clock", action="store_true",
                        help="Read the emulator clock alongside each process CPU sample, recording relative intervals only")
    parser.add_argument("--sender-reports", action="store_true",
                        help="Native media-only. Require accepted audio and video sender clocks")
    parser.add_argument("--require-output-timestamps", action="store_true",
                        help="With sender reports, require MediaCodec and AudioTimestamp pairs on a direct layer")
    parser.add_argument("--measure-udp", action="store_true",
                        help="Media-only. Report one VM-wide UDP RcvbufErrors delta across all cycles if readable")
    parser.add_argument("--min-commit-hz", type=float, help="Minimum whole-picture commits/s per stable sample")
    parser.add_argument("--min-surface-hz", type=float, help="Minimum SurfaceFlinger layer presentations/s")
    parser.add_argument("--max-surface-over50ms", type=int, help="Maximum layer intervals over 50 ms per sample")
    parser.add_argument("--require-continuity", action="store_true",
                        help="Require uninterrupted sessions and zero rejections and VM UDP buffer errors")
    parser.add_argument("--media-cycles", type=int, choices=range(1, 21), metavar="1..20",
                        help="Number of media-only or additional sessions (default 3)")
    parser.add_argument("--media-windows", type=int, choices=range(1, 13), metavar="1..12",
                        help="Media-only. Five-second windows per session (default 1)")
    parser.add_argument("--fresh-process", action="store_true",
                        help="Media-only. Restart the debug app between sessions and verify different processes")
    parser.add_argument("--media-pause-ms", type=int, default=0, metavar="0|50..5000",
                        help="Media-only. Delay sending once after 180 pictures, e.g. 200 or 4500 ms")
    parser.add_argument("--require-reoffer", action="store_true",
                        help="Require recovery. For pauses of 3000 ms or more, verify 3 s elapsed before the first new offer")
    parser.add_argument("--report", type=Path, help="Write only allowlisted media counters to a JSON file")
    args = parser.parse_args(argv)
    reports = native_reports or {}
    outcome = None
    if args.sender_reports and not (args.native and args.media_only):
        parser.error("--sender-reports requires --native --media-only")
    if args.require_output_timestamps and (not args.sender_reports or args.media_stripes == 4):
        parser.error("--require-output-timestamps requires --sender-reports and single stream")
    if args.audio_start_ms is not None and not args.require_output_timestamps:
        parser.error("--audio-start-ms requires --require-output-timestamps")
    if args.force_software_audio and not (args.native and args.media_only):
        parser.error("--force-software-audio requires --native --media-only")
    if args.media_cycles and not (args.repeat_media or args.media_only):
        parser.error("--media-cycles needs --media-only or --repeat-media")
    if (args.media_windows or args.fresh_process) and not args.media_only:
        parser.error("--media-windows and --fresh-process need --media-only")
    if args.measure_guest_clock and not args.measure_process:
        parser.error("--measure-guest-clock requires --measure-process")
    if args.measure_host_decoder and not args.measure_process:
        parser.error("--measure-host-decoder requires --measure-process")
    if args.measure_process and not args.media_only:
        parser.error("--measure-process requires --media-only")
    if (args.measure_surface or args.measure_udp) and not args.media_only:
        parser.error("--measure-surface and --measure-udp need --media-only")
    if args.media_pause_ms and (not args.media_only or not 50 <= args.media_pause_ms <= 5000):
        parser.error("--media-pause-ms needs --media-only and a value from 50 to 5000")
    if args.require_reoffer and not args.media_pause_ms:
        parser.error("--require-reoffer needs --media-pause-ms")
    limits = {}
    for key, hz in (("minCommitHz", args.min_commit_hz), ("minSurfaceHz", args.min_surface_hz)):
        if hz is not None:
            if not math.isfinite(hz) or hz <= 0:
                parser.error("Minimum rates must be finite and positive")
            limits[key] = hz
    if args.max_surface_over50ms is not None:
        if args.max_surface_over50ms < 0:
            parser.error("--max-surface-over50ms must be nonnegative")
        limits["maxSurfaceOver50ms"] = args.max_surface_over50ms
    if args.require_continuity:
        if not args.measure_udp or args.media_pause_ms:
            parser.error("--require-continuity needs --measure-udp and no scheduled pause")
        limits["requireContinuity"] = True
    if limits and not args.media_only:
        parser.error("Performance requirements need --media-only")
    if (args.min_surface_hz is not None or args.max_surface_over50ms is not None) and not args.measure_surface:
        parser.error("SurfaceFlinger requirements need --measure-surface")
    cycles = args.media_cycles or 3
    log = MediaLog(args.report, args.media_pause_ms, args.require_reoffer, limits,
                   args.media_windows or 1, cycles if args.fresh_process else 0,
                   args.media_size, args.media_stripes, args.sender_reports, args.require_output_timestamps,
                   audio_start_ms=args.audio_start_ms)
    tablet = Tablet(args.disposable_emulator, args.native)
    tablet.software_audio = args.force_software_audio
    tablet.observe_process = args.measure_process
    tablet.observe_host_decoder = args.measure_host_decoder
    tablet.observe_guest_clock = args.measure_guest_clock
    with ExitStack() as stack:
        services = [("hp", 15910)]
        if not args.media_only:
            services.extend([("mac", 15900), ("ssh", 15922)])
        for name, port in services:
            server = fixture(stack, name, log if name == "hp" else None)
            tablet.map(stack, port, server["port"])
            if name == "hp":
                tablet.map(stack, 15911, server["bridge"])
        if not args.media_only:
            if args.native:
                if __package__:
                    from .native_batch import fixture as batch_fixture
                    from .native_guest import fixture as guest_fixture
                    from .native_resize import fixture as resize_fixture
                    from .native_startup import fixture as startup_fixture
                else:
                    from native_batch import fixture as batch_fixture
                    from native_guest import fixture as guest_fixture
                    from native_resize import fixture as resize_fixture
                    from native_startup import fixture as startup_fixture
                stack.enter_context(batch_fixture(tablet, reports.get("batch")))
                stack.enter_context(startup_fixture(tablet, reports.get("startup")))
                stack.enter_context(guest_fixture(tablet, reports.get("guest")))
                stack.enter_context(resize_fixture(tablet, reports.get("resize")))
            with tablet.software_keyboard():
                outcome = tablet.media(log, 1, full=True)
        if args.fresh_process:
            for _ in range(cycles):
                tablet.run("shell", "am", "force-stop", NATIVE_PACKAGE if args.native else DEBUG_PACKAGE)
                tablet.media(log, 1, measure_surface=args.measure_surface, measure_udp=args.measure_udp)
        elif args.repeat_media or args.media_only:
            tablet.media(log, cycles, measure_surface=args.measure_surface, measure_udp=args.measure_udp)
    return outcome


if __name__ == "__main__":
    main()
