"""Measure 4K keyboard and mouse echo through WebView input dispatch and the real Mac video path."""
import argparse
import json
from pathlib import Path
from statistics import median
from time import monotonic
from legacy_session import wait_for
from mac_fixture import mac_native_fixture
from studio_display import viewer, snapshot, studio_release_hash


def measure(executable=None, h264_video=False):
    with viewer("highperf", "4k", control=True, executable=executable,
                native_gpu="auto" if h264_video else False, mute_audio=True) as (dev, _):
        wait_for(lambda: snapshot(dev)["streaming"], 35, "Mac 4K video did not start")
        dev.js("window.ipc.postMessage('fullscreen')")
        with mac_native_fixture(lifetime=60, workload="input", dev=dev) as fixture:
            geometry = fixture.geometry()
            if not geometry["onScreen"] or not geometry["activeSpace"]:
                raise RuntimeError("The QA window is not visible on the Mac virtual display")
            if h264_video:
                wait_for(lambda: dev.js("""import('./noVNC/app/ui.js').then(({default:ui})=>{
                    const r=ui.rfb, h=r?._ardHp, sink=h?._sink, p=sink?._videoPresenter;
                    if (!ui.connected || r.viewOnly || !r._ardEncryptionEnabled || !r.ardOnVirtualDisplay() ||
                        h?.video?.codec!=='h264' || h.video.stripes!==1 || sink.stats.renderer!=='Video compositor' ||
                        !p?.ready || p.video.videoWidth!==3840 || p.video.videoHeight!==2160 ||
                        getComputedStyle(p.video).visibility!=='visible' ||
                        new URLSearchParams(location.search).get('deskClipboard')!=='0') return false;
                    window.qaEchoVideo=p.video;window.qaEchoMode=p.mode;
                    return true;})"""), 18, "The real H.264 video surface did not become visible")
            dev.js("""(() => {
                const src = window.qaEchoVideo || document.querySelector('.noVNC_ard_hp_overlay');
                if (src.width !== 3840 || src.height !== 2160) throw Error('Unexpected resolution');
                const marker = document.createElement('canvas');
                marker.width = 384; marker.height = 1;
                const ctx = marker.getContext('2d', {willReadFrequently:true});
                window.qaInputWord = () => {
                    if (!src.isConnected || getComputedStyle(src).visibility!=='visible') return -1;
                    ctx.drawImage(src,600,92,384,1,0,0,384,1);
                    const row = ctx.getImageData(0,0,384,1).data;
                    let word=0;
                    for(let bit=0;bit<16;bit++) if(row[(12+bit*24)*4]>127) word|=1<<bit;
                    return (word & 255) === 165 ? word : -1;
                };
                window.qaScreenPoint = ([x,y]) => {
                    const b=src.getBoundingClientRect();
                    return [b.left+x*b.width/3840,b.top+y*b.height/2160];
                };
                window.qaInputTime = {};
                for(const event of ['mousedown','keydown'])
                    window.addEventListener(event,()=>{qaInputTime[event]=performance.now();},true);
                window.qaInputEcho = async (which,count) => {
                    const until=performance.now()+2000;
                    while(performance.now()<until){
                        const word=qaInputWord(), shift=which==='mousedown'?8:12;
                        if(word>=0 && ((word>>shift)&15)===count && qaInputTime[which])
                            return +(performance.now()-qaInputTime[which]).toFixed(1);
                        await new Promise(r=>setTimeout(r,3));
                    }
                    return null;
                };
            })()""")
            wait_for(lambda: dev.js("qaInputWord() === 165"), 10, "Mac test pattern absent; no input sent")
            mouse, keyboard = [], []
            points = [(300,220),(3470,230),(360,1860),(3510,1890),(1920,1080),(2780,1390)]
            for n, (x, y) in enumerate(points * 2, start=1):
                if not fixture.geometry()["activeSpace"] or dev.js("qaInputWord()") < 0:
                    raise RuntimeError("The Mac test window left the active desktop")
                at_x, at_y = dev.js(f"qaScreenPoint([{x},{y}])")
                dev.call("Input.dispatchMouseEvent", type="mouseMoved", x=at_x, y=at_y)
                for action, buttons in (("mousePressed",1), ("mouseReleased",0)):
                    dev.call("Input.dispatchMouseEvent",type=action,x=at_x,y=at_y,button="left",buttons=buttons,clickCount=1)
                elapsed = dev.js(f"qaInputEcho('mousedown',{n})")
                observed = fixture.input_state()
                if elapsed is None or observed["clicks"] != n:
                    raise RuntimeError(f"Click {n} did not produce an identifiable Mac video echo")
                mouse.append({"requested":[x,y],"received":[observed["x"],observed["y"]],"echoMs":elapsed})
                if not observed["focused"]:
                    raise RuntimeError("Mac QA window lost key focus; keyboard sample stopped")
                for action in ("rawKeyDown","keyUp"):
                    dev.call("Input.dispatchKeyEvent",type=action,key="q",code="KeyQ",windowsVirtualKeyCode=81,nativeVirtualKeyCode=81)
                elapsed = dev.js(f"qaInputEcho('keydown',{n})")
                if elapsed is None or fixture.input_state()["keys"] != n:
                    raise RuntimeError(f"Key {n} did not produce an identifiable Mac video echo")
                keyboard.append(elapsed)
            return {"inputOrigin":"WebView2 CDP Input -> normal viewer event handlers",
                    "echoSurface":"visible HTML video" if h264_video else "decoded Mac 4K video canvas",
                    "colorRoute":dev.js("window.qaEchoMode || null"), "systemClipboardsUsed":False,
                    "releaseSha256":studio_release_hash(executable),
                    "mouse":mouse,"keyboardEchoMs":keyboard,
                    "mouseMedianMs":median(row["echoMs"] for row in mouse),"keyboardMedianMs":median(keyboard),
                    "maxCoordinateErrorPixels":max(abs(a-b) for row in mouse for a,b in zip(row["requested"],row["received"])),
                    "resolution":snapshot(dev)["media"]}


SHORTCUT_PROBE = """(async () => {
    const {default:ui} = await import('./noVNC/app/ui.js');
    const source = document.querySelector('.noVNC_ard_hp_overlay');
    const canvas = ui.rfb?._canvas;
    const settings = new URLSearchParams(location.search);
    if (!canvas || source?.width !== 3840 || source.height !== 2160 || settings.get('deskClipboard') !== '0')
        throw Error('Expected a 4K controlling viewer with clipboard sync disabled');
    for (const event of ['beforecopy', 'copy'])
        window.addEventListener(event, e => e.preventDefault(), {capture:true});
    canvas.focus({preventScroll:true});
    const sample = document.createElement('canvas');
    sample.width = 1152; sample.height = 1;
    const ctx = sample.getContext('2d', {willReadFrequently:true});
    window.qaShortcutFrame = () => {
        ctx.drawImage(source, 600, 140, 1152, 1, 0, 0, 1152, 1);
        const row = ctx.getImageData(0, 0, 1152, 1).data;
        const words = [0, 0, 0];
        for (let bit = 0; bit < 48; bit++)
            if (row[(12 + bit * 24) * 4] > 127) words[bit >> 4] |= 1 << (bit % 16);
        return words[0] === 0xca4d ? [words[1], words[2]] : null;
    };
    window.qaShortcutReady = () => document.hasFocus() && document.activeElement === canvas &&
        !document.querySelector('#noVNC_clipboard_sync_button')?.classList.contains('noVNC_selected');
    return settings.get('deskCtrlCommand');
})()"""


def shortcut_chord(dev, fixture, result, baseline):
    control = dict(key="Control", code="ControlLeft", windowsVirtualKeyCode=162, nativeVirtualKeyCode=162, location=1)
    letter = dict(key="c", code="KeyC", windowsVirtualKeyCode=67, nativeVirtualKeyCode=67)
    dev.call("Input.dispatchKeyEvent", type="rawKeyDown", modifiers=2, **control)
    letter_down = False
    try:
        def received_modifier():
            state = fixture.shortcut_state()
            if not state["ownsKeyboard"]:
                raise RuntimeError("Mac QA window lost active key focus while holding the modifier")
            return state if state["modifierChanges"] > baseline["modifierChanges"] and state["modifiersHeld"] in (1, 2) else None

        modifier = wait_for(received_modifier, 2, "Mac QA window did not confirm receipt of the modifier")
        result["modifierBeforeChord"] = modifier["modifiersHeld"]
        if not dev.js("qaShortcutReady() && qaShortcutFrame()?.[0] === 0"):
            raise RuntimeError("WebView lost keyboard focus or the untouched fixture marker")
        time_before_arm = monotonic()
        guard = fixture.shortcut_state(arm=True)
        if not guard["ownsKeyboard"] or not guard["armed"] or monotonic() - time_before_arm > .25:
            raise RuntimeError("Mac QA window did not freshly confirm that it could intercept the chord")
        result["activeKeyWindowBeforeDispatch"] = True
        result["chordDispatched"] = letter_down = True
        dev.call("Input.dispatchKeyEvent", timeout=.4, type="rawKeyDown", modifiers=2, **letter)
    finally:
        try:
            if letter_down:
                dev.call("Input.dispatchKeyEvent", type="keyUp", modifiers=2, **letter)
        finally:
            dev.call("Input.dispatchKeyEvent", type="keyUp", modifiers=0, **control)


def shortcut_case(mapping, result):
    with viewer("highperf", "4k", control=True, mute_audio=True, ctrl_command=mapping) as (dev, _):
        def ready():
            state = snapshot(dev)
            return state["encrypted"] and state["streaming"] and state["media"] == [3840, 2160]

        wait_for(ready, 35, "Encrypted 4K desktop did not start")
        dev.js("window.ipc.postMessage('fullscreen')")
        with mac_native_fixture(lifetime=60, workload="input", dev=dev) as fixture:
            if dev.js(SHORTCUT_PROBE) != ("1" if mapping else "0"):
                raise RuntimeError("Viewer did not confirm the requested Ctrl-to-Command setting")
            wait_for(lambda: dev.js("qaShortcutReady() && qaShortcutFrame()?.[0] === 0"), 10,
                     "Focused viewer and untouched Mac QA marker were not both visible")
            result["preflightVideoMarker"] = True

            geometry = fixture.geometry()
            result["macGeometryFlags"] = {key: geometry[key] for key in ("onScreen", "activeSpace", "sessionLocked")}
            # WindowServer can omit the on-screen field for a virtual-display
            # window. The decoded marker and AppKit's isVisible check prove
            # visibility in that case. Explicit off-screen/locked states fail.
            if geometry["onScreen"] == 0 or geometry["activeSpace"] != 1 or geometry["sessionLocked"] == 1:
                raise RuntimeError("Mac QA window is not visible on the active unlocked display")

            def keyboard_owner():
                state = fixture.shortcut_state()
                return state if state["ownsKeyboard"] and state["observed"] == 0 and state["modifiersHeld"] == 0 else None

            baseline = wait_for(keyboard_owner, 4, "The Mac fixture was not the active application and key window")
            shortcut_chord(dev, fixture, result, baseline)

            def intercepted():
                state = fixture.shortcut_state()
                return state if state["observed"] == 1 and state["frame"] > 0 else None

            observed = wait_for(intercepted, 3, "Mac test window did not intercept the chord")
            result["observed"] = observed
            event = 1 | (observed["modifiers"] << 8) | (4096 if observed["character"] == "c" else 0)
            frame = [event, observed["frame"] & 65535]
            wait_for(lambda: dev.js("qaShortcutFrame()") == frame, 3, "Decoded video did not show the intercepted chord")
            result["decodedFrame"] = observed["frame"]
            result["passed"] = (observed["ownsKeyboard"] and observed["character"] == "c" and
                                observed["modifiers"] == (1 if mapping else 2))


def shortcut_mapping():
    digest = studio_release_hash()
    results = []
    for mapping in (True, False):
        result = {"mappingEnabled": mapping, "expected": "Command+c" if mapping else "Control+c",
                  "chordDispatched": False, "passed": False}
        results.append(result)
        try:
            shortcut_case(mapping, result)
        except RuntimeError as error:
            result["reason"] = str(error)
            if result["chordDispatched"] and "observed" not in result:
                break
    return {"test": "Windows Ctrl+C from the viewer to an isolated Mac key-event fixture",
            "releaseSha256": digest, "clipboardSyncEnabled": False, "systemClipboardsUsed": False,
            "resolution": [3840, 2160], "cases": results,
            "passed": len(results) == 2 and all(result["passed"] for result in results)}


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", type=Path)
    parser.add_argument("--exe", type=Path, help="Portable executable for the input echo test")
    parser.add_argument("--h264-video", action="store_true", help="Measure the visible automatic H.264 compositor")
    parser.add_argument("--shortcut-mapping", action="store_true", help="Check Ctrl+C with mapping on and off")
    args = parser.parse_args()
    if args.shortcut_mapping and (args.exe or args.h264_video):
        parser.error("--exe and --h264-video apply to the input echo test")
    result = shortcut_mapping() if args.shortcut_mapping else measure(args.exe, args.h264_video)
    data = json.dumps(result, indent=2)
    if args.report:
        args.report.write_text(data + "\n", encoding="utf-8")
    print(data)
    if args.shortcut_mapping and not result["passed"]:
        raise SystemExit(1)
