"""Synthetic Android window and HP reports shared by host-side checks."""

import json

if __package__:
    from . import hp_compare as hp, hp_summary as summary, tablet
else:
    import hp_compare as hp
    import hp_summary as summary
    import tablet


def window_record(count=6):
    windows = [dict(tablet.MINIMUM, window=i+1, failed=[], streaming=True, sampleVisible=True,
                    sampleValid=True, reoffering=False, decoder="MediaCodec", audioOutput="AudioTrack",
                    encrypted=True, virtual=True, nativeSrtp=True, audioRunning=True, rejected=0,
                    relayErrors=0, audioErrors=0, audioRejected=0, videoRejected=0, commitsHz=59,
                    videoBatches=120, singleVideoBatches=0, relayCommits=1, videoBatchesDelta=30,
                    sampleStartNs=1000+i, host="private") for i in range(count)]
    resources = dict(avcStarts=1, avcEnds=1, audioStarts=1, audioEnds=1, mediaThreads=0,
                     linkWorkers=0, portsFree=True, releaseErrors=0, finalUnderruns=0, names="private")
    return dict(windows[-1], runNumber=2, cycle=1, pid=100, released=True, windows=windows,
                maxRejected=0, maxRelayErrors=0, maxAudioErrors=0, settledMs=2200, resources=resources)


def peer_record(session=1):
    return dict(session=session, offers=1, workerStopped=True, workerStopTimeouts=0, rejectedFeedback=0,
                videoFeedback=1, audioFeedback=1)


def trial():
    raw = json.dumps(window_record(2))
    (app,) = hp.tablet.android_samples(raw, 2, 1, windows=2)
    app.update(reofferGeneration=0, assemblyStalls=0, invalidWindows=0)
    app["resources"].update(codecErrors=0, trackErrors=0)
    for w in app["windows"]:
        w.update(
            width=3840,
            height=2160,
            stripes=1,
            renderer="SurfaceView",
            underrunsDelta=0,
            audioFramesHz=100,
            referenceOnlyDelta=0,
        )
        w["surface"] = {
            "valid": True,
            "layer": "surfaceview-blast",
            "refreshHz": 120.0,
            "fps": 59.9,
            "medianMs": 16.7,
            "p95Ms": 18,
            "p99Ms": 19,
            "over50ms": 0,
        }
    peer = peer_record()
    peer.update(
        videoHz=60, videoClockHz=90_000,
        requestedStripes=[1], width=3840, height=2160, stripes=1, peakFrameSendGapUs=16670, peakAudioSendGapUs=10002
    )
    measures = {name: {"median": 12.5, "max": 32.1, "n": 8} for name in hp.RESOURCES}
    return {
        "sessions": [{"index": 1, "fixture": peer, "android": app}],
        "resourceRuns": [{"partial": False, "measures": measures}],
        "freshProcess": True,
        "requestedCycles": 1,
        "complete": True,
        "functionalPassed": True,
        "performancePassed": True,
        "passed": True,
        "performanceLimits": dict(hp.LIMITS),
        "vmUdpRcvbufErrorsDelta": 0,
    }


def fast_trial(hz):
    report = trial()
    report["performanceLimits"] = hp.limits_for(hz)
    session = report["sessions"][0]
    session["fixture"].update(videoHz=hz, peakFrameSendGapUs=1_025_000 // hz)
    for window in session["android"]["windows"]:
        window.update(commitsHz=hz - 1)
        window["surface"].update(fps=hz - 3, refreshHz=max(120, hz))
    return report


def rated_trial(vote):
    report = trial()
    for index, window in enumerate(report["sessions"][0]["android"]["windows"], 1):
        window.update(panelVote=vote, surfaceVoteCount=1, surfaceVoteErrors=0, appMilliHz=60_000,
                      modeMilliHz=120_000, surfaceVoteMilliHz=120_000 if vote else 60_000,
                      rateReads=index * 5, rateChanges=0)
    return report


def flags(report):
    return hp.assess(report, "3840x2160", 2, 120)


def sample():
    order = hp.standard.schedule(1226, 1)
    rows = [
        {"variant": kind, "report": trial(), "flags": []}
        for kind in order
    ]
    return {
        "complete": True,
        "order": order,
        "seed": 1226,
        "windows": 2,
        "fixture": "3840x2160",
        "requested": "1920x1080",
        "refreshHz": 120,
        "rows": rows,
        "environment": {
            "mediaSha256": "f" * 64,
            "senderSha256": "e" * 64,
            "apkSha256": {
                label: {"app": label.lower() * 64, "test": ("1" if label == "A" else "2") * 64} for label in "AB"
            },
        },
        "pairsBminusA": hp.paired(rows),
        "allPairsComparable": True,
    }


def read(record):
    return list(summary.rows(json.dumps(record).encode()))
