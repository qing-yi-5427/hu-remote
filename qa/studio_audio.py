"""Test the stable viewer's software audio path on the saved Mac, with speakers bypassed."""

import argparse
from contextlib import contextmanager
import datetime
import hashlib
import json
from pathlib import Path
import queue
import shlex
from subprocess import TimeoutExpired
import tempfile
from threading import Thread

from legacy_session import wait_for
from studio_display import snapshot, viewer
from studio_transfers import SSH


HERE = Path(__file__).resolve().parent
STABLE_EXE = HERE.parent / "target" / "release" / "perchdesk-studio.exe"


@contextmanager
def mac_probe(ssh, bind=False):
    source = (HERE / "studio_audio.swift").read_text(encoding="utf-8")
    command = "/usr/bin/swift -swift-version 5 -e " + shlex.quote(source)
    if bind:
        command = "PERCHDESK_QA_AUDIO_BIND=1 " + command
    process = ssh.start(command)
    events = queue.Queue()

    def read():
        for line in process.stdout:
            events.put(line)
        events.put(None)

    reader = Thread(target=read, daemon=True)
    reader.start()

    def next_event():
        event = events.get(timeout=20)
        if event is None:
            raise RuntimeError("Mac audio fixture exited without a result")
        result = json.loads(event)
        if result.get("event") == "error":
            raise RuntimeError(f"Mac audio fixture failed at {result['stage']} (OSStatus {result['status']})")
        return result

    try:
        yield process, next_event
    finally:
        process.stdin.close()
        try:
            process.wait(timeout=5)
        except TimeoutExpired:
            process.kill()
            process.wait()
        reader.join(timeout=1)
        process.stdout.close()


def expect_event(event, expected):
    if event.pop("event") != expected:
        raise RuntimeError(f"Mac audio fixture did not report {expected}")
    return event


def test(ssh, report):
    with mac_probe(ssh) as (_, next_event):
        report["macBeforeSession"] = expect_event(next_event(), "inventory")

    with viewer("highperf", "physical", mute_audio=True) as (dev, _):
        def ready():
            state = snapshot(dev)
            if state["connected"] and state["encrypted"] and state["streaming"] and state["decoded"] > 0:
                return state

        state = wait_for(ready, 35, "Stable viewer did not start encrypted high-performance streaming")
        report["session"] = {key: state[key] for key in ("connected", "encrypted", "streaming", "nativeMedia", "media")}

        with mac_probe(ssh, bind=True) as (process, next_event):
            during = report["macDuringSession"] = expect_event(next_event(), "inventory")
            if not during["consoleUserMatches"] or during["matchingARDAudioDevices"] != 1:
                report["status"] = "blocked: no unique Apple screen-sharing virtual output for the current console user"
                report["audioCounters"] = dev.js("""(async()=>{
                    const {default:ui}=await import('./noVNC/app/ui.js');
                    const hp=ui.rfb?._ardHp, a=hp?._audio;
                    return {decoderReady:!!a, aacFramesDecoded:a?.stats.frames ?? 0,
                        concealedFrames:a?.stats.concealed ?? 0, playbackContextRunning:!!a?._sink?.running};
                })()""")
                return

            if next_event() != {"event": "bound", "virtualScreenSharingOutputVerified": True}:
                raise RuntimeError("Mac output binding was not verified")
            report["virtualScreenSharingOutputVerified"] = True

            probe = (HERE / "studio_audio_probe.js").read_text(encoding="utf-8")
            activated = dev.call("Runtime.evaluate", expression=f"({probe})()", awaitPromise=True,
                                 returnByValue=True, userGesture=True)
            if activated.get("result", {}).get("value") is not True:
                raise RuntimeError("Windows mute or playback-worklet verification failed")

            dev.js("window.__qaArdAudioStart()")
            process.stdin.write(b"PLAY\n")
            process.stdin.flush()
            report["syntheticToneSent"] = True
            completed = expect_event(next_event(), "completed")
            report["macSyntheticOutput"] = completed
            defaults = expect_event(next_event(), "defaults")
            report.update(defaults)
            detected = report["windowsPlayback"] = wait_for(lambda: dev.js("window.__qaArdAudioResult"), 7,
                                                             "Playback monitor did not finish")
            passed = (completed["allSyntheticFramesRendered"] and defaults["defaultOutputUnchanged"] and
                      detected["timingMatched"] and detected["localPlaybackMuted"] and
                      detected["playbackContextRunning"] and detected["aacFramesDecoded"] > 0)
            report["status"] = "pass" if passed else "fail: synthetic playback did not meet verification criteria"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    with STABLE_EXE.open("rb") as exe:
        digest = hashlib.file_digest(exe, "sha256").hexdigest()
    report = {"timestampUTC": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
              "releaseSha256": digest, "clipboardEnabled": False, "viewOnly": True,
              "windowsBrowserOutputDisabled": True, "syntheticToneSent": False,
              "macDefaultOutputChangedByTest": False, "recordedAudio": False}
    try:
        with tempfile.TemporaryDirectory() as folder:
            test(SSH(Path(folder)), report)
    except (RuntimeError, queue.Empty) as error:
        report["status"] = str(error) or "timeout: Mac audio fixture did not report readiness"
    result = json.dumps(report, ensure_ascii=False, indent=2)
    if args.report:
        args.report.write_text(result + "\n", encoding="utf-8")
    print(result)
    return 0 if report["status"] == "pass" else 2 if report["status"].startswith("blocked:") else 1


if __name__ == "__main__":
    raise SystemExit(main())
