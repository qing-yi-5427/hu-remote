"""Observe resize continuity and pointer scaling on a short real-Mac session."""

import argparse
import ctypes as c
from ctypes import wintypes as w
import json
from math import ceil, floor, sqrt
from pathlib import Path
import subprocess
import time

import win32api
import win32gui
from websockets.exceptions import ConnectionClosed
from legacy_session import wait_for
from mac_fixture import credential_file, fixture_display_id, mac_native_fixture, saved_mac
from single_file_smoke import native_window
from small_text import CROP_HEIGHT, CROP_WIDTH, FONT_SIZES, metrics, reference_crop
from studio_display import snapshot, studio_release_hash, viewer, window_handle


TRACE = """(async () => {
    const {default:ui}=await import('./noVNC/app/ui.js');
    const r=ui.rfb, box=document.getElementById('noVNC_container');
    const originalSession=r._ardHp;
    const timeline={sample:null, now:()=>performance.now(), state:()=>{
        const s=r._ardHp, canvas=r._canvas, rect=canvas.getBoundingClientRect();
        const sink=s?._sink, layout=sink?.stats?.nativeLayout, transport=sink?._decoder?.transportStats;
        return {css:[box.clientWidth,box.clientHeight],windowCss:[innerWidth,innerHeight],dpr:devicePixelRatio,
            screenCss:[screen.width,screen.height],
            fb:[r._fbWidth,r._fbHeight],media:s?.video ? [s.video.width,s.video.height] : null,
            canvas:[rect.left,rect.top,rect.width,rect.height].map(x=>+x.toFixed(2)),
            displayModes:r._ardDisplays?.map(({w,h,scale})=>({width:w,height:h,scale}))??[],
            renderer:sink?.stats?.renderer??null, codec:s?.video?.codec??null, commits:sink?.stats?.commits??0,
            decodedStripeSizes:sink?.stats?.stripeSizes??null, nativeVisible:transport?.gpuVisible??null,
            nativePlacement:layout?.acknowledgement??null, nativeClip:layout?.latest?.rect??null,
            nativeFirstVisible:layout?.firstVisibleAcknowledgement??null, nativePictureConfirmed:sink?._fullShown??false,
            sameSession:ui.rfb===r && r._ardHp===originalSession, virtual:r.ardOnVirtualDisplay?.()===true,
            state:s?.state??null,encrypted:!!r._ardEncryptionEnabled,connected:!!ui.connected};
    }};
    function time() { return Math.round((timeline.now()-timeline.sample.start)*10)/10; }
    function push(field, value) { if(timeline.sample)timeline.sample[field].push(value); }
    const ctx=r._display._targetCtx, draw=ctx.drawImage;
    ctx.drawImage=function(...args) {
        const result=draw.apply(this,args);
        if(timeline.sample && !r._ardHp) push('frames', [time(),1]);
        return result;
    };
    const resize=r._ardHpResize;
    if (resize) r._ardHpResize=function(display) {
        const accepted=resize.call(this,display);
        if(timeline.sample)push('proposals',{ms:time(),width:display.width,height:display.height,scale:display.scale,accepted});
        return accepted;
    };
    window.addEventListener('resize',()=>{
        if(timeline.sample)push('resizeEvents', {ms:time(),...timeline.state()});
    });
    r.addEventListener('ardhpstate',e=>{
        if(timeline.sample)push('events',{ms:time(),state:e.detail.state,reason:e.detail.reason??null});
    });
    let previous, commits=0;
    setInterval(()=>{
        const sink=r._ardHp?._sink, count=sink?.stats?.commits??0;
        const delta=sink===previous ? count-commits : count;
        if (timeline.sample && delta>0)push('frames',[time(),delta]);
        previous=sink; commits=count;
    },8);
    timeline.begin=()=>{timeline.sample={start:timeline.now(),before:timeline.state(),frames:[],
        proposals:[],resizeEvents:[],events:[]};};
    timeline.end=()=>{
        const elapsed=time(), {before,frames,proposals,resizeEvents,events}=timeline.sample;
        const bounds=[0,...frames.map(frame=>frame[0]),elapsed];
        const maxGap=Math.max(...bounds.slice(1).map((t,i)=>t-bounds[i]));
        timeline.sample=null;
        return {elapsedMs:elapsed,before,after:timeline.state(),updates:frames.reduce((n,x)=>n+x[1],0),
            consecutiveUpdateSamples:frames.length,maxGapIncludingEdgesMs:+maxGap.toFixed(1),
            maxBetweenUpdatesMs:frames.length<2?null:+Math.max(...frames.slice(1).map((f,i)=>f[0]-frames[i][0])).toFixed(1),
            firstUpdateMs:frames[0]?.[0]??null,lastUpdateMs:frames.at(-1)?.[0]??null,proposals,resizeEvents,events};
    };
    if (!r._ardHp) {
        // The normal browser handler still computes the canvas-relative point.
        // Replace its final send function so no pointer message can reach the Mac.
        r._sendMouse=function(x,y,buttons) {
            if(buttons===1)timeline.localPoint=[this._display.absX(x),this._display.absY(y)];
        };
    }
    window.scaleTrace=timeline;
})()"""

INPUT = """(() => {
    const canvas=document.querySelector('.noVNC_ard_hp_overlay');
    const sample=document.createElement('canvas'); sample.width=384; sample.height=1;
    const ctx=sample.getContext('2d',{willReadFrequently:true});
    const wordAt=y=>{
        ctx.drawImage(canvas,600,y,384,1,0,0,384,1);
        const row=ctx.getImageData(0,0,384,1).data;
        let word=0;
        for(let bit=0;bit<16;bit++)if(row[(12+bit*24)*4]>127)word|=1<<bit;
        return word;
    };
    window.scaleFixtureClick=()=>{
        const word=wordAt(92); return (word&255)===165 ? (word>>8)&15 : -1;
    };
    window.scaleFixtureMotion=()=>{
        const word=wordAt(164); return (word&255)===90 ? [(word>>8)&15,(word>>12)&15] : null;
    };
})()"""

# Extend only the H.264 test's timeline. rVFC observes compositor submissions
# separately from the viewer's VideoTrack write counter and WGC/DComp ACKs.
VIDEO_TRACE = """(async () => {
    const {default:ui}=await import('./noVNC/app/ui.js');
    const trace=window.scaleTrace, state=trace.state, end=trace.end, videos=new WeakMap();
    let serial=0;
    const current=()=>ui.rfb?._ardHp?._sink;
    const rect=element=>{
        const {left,top,width,height}=element.getBoundingClientRect();
        return [left,top,width,height];
    };
    const color=frame=>frame?.colorSpace?.toJSON() ?? null;
    trace.videoElement=()=>current()?._videoPresenter?.video;
    trace.state=()=>{
        const base=state(), sink=current(), presenter=sink?._videoPresenter;
        const video=presenter?.video, canvas=sink?._canvas;
        let output=null;
        if (video instanceof HTMLVideoElement) {
            let track=videos.get(video);
            if (!track) {
                track={id:++serial,frames:0,presentedSize:null};
                videos.set(video,track);
                const onFrame=(_, meta)=>{
                    if (!video.isConnected) return;
                    track.frames=meta.presentedFrames;
                    track.presentedSize=[meta.width,meta.height];
                    video.requestVideoFrameCallback(onFrame);
                };
                video.requestVideoFrameCallback?.(onFrame);
            }
            const css=getComputedStyle(video), overlay=getComputedStyle(canvas);
            output={...track, mode:presenter.mode, worker:!!presenter._conversion, ready:presenter.ready,
                inputColor:color(presenter._latest?.frame), outputColor:color(presenter._trackInput?.frame),
                size:[video.videoWidth,video.videoHeight], readyState:video.readyState,
                visible:video.isConnected && css.display!=='none' && css.visibility==='visible' && Number(css.opacity)>0,
                videoCss:rect(video), canvasCss:rect(canvas), matchedClip:css.clipPath===overlay.clipPath,
                canvasHidden:overlay.visibility==='hidden'};
        }
        return {...base, stripes:ui.rfb?._ardHp?.video?.stripes, videoOutput:output,
            decoder:sink?.stats?.decoder??null, targetGamut:sink?._canvasOptions?.colorSpace??null,
            wideGamut:window.matchMedia('(color-gamut: p3)').matches,
            clipboardDisabled:new URLSearchParams(location.search).get('deskClipboard')==='0'};
    };
    // Record changes, including a held old video during a new sink's startup.
    // Do not assign native visibility ACK semantics to these DOM observations.
    setInterval(()=>{
        const sample=trace.sample;
        if (!sample) return;
        const sink=current(), video=sink?._videoPresenter?.video;
        const visibleVideos=[...document.querySelectorAll('video.noVNC_ard_hp_overlay')]
            .filter(v=>getComputedStyle(v).visibility==='visible');
        const entry={renderer:sink?.stats?.renderer??null, media:state().media,
            activeVisible:visibleVideos.includes(video), visibleVideoSizes:visibleVideos.map(v=>[v.videoWidth,v.videoHeight])};
        const changes=sample.videoHandoffs ??= [], last=changes.at(-1);
        if (changes.length<64 && JSON.stringify(entry)!==last?.key) {
            changes.push({ms:trace.now()-sample.start,key:JSON.stringify(entry),...entry});
        }
    },40);
    trace.end=()=>{
        const videoHandoffs=(trace.sample.videoHandoffs ?? []).map(({key,...entry})=>entry);
        return {...end(),videoHandoffs};
    };
})()"""

NATIVE_CONTROLS = r"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$element = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]::new($env:PERCHDESK_QA_HWND -as [long]))
$condition = [System.Windows.Automation.Condition]::TrueCondition
$nodes = $element.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
$readOnly = $false
$extent = $null
foreach ($node in $nodes) {
    $name = $node.Current.Name
    if ($name -eq '仅查看') { $readOnly = $true }
    if ($name -match '^(\d+) × (\d+)$') { $extent = @([int]$Matches[1], [int]$Matches[2]) }
}
@{readOnly=$readOnly; framebuffer=$extent} | ConvertTo-Json -Compress
"""


def monitors():
    user = c.windll.user32
    procedure = c.WINFUNCTYPE(w.BOOL, w.HMONITOR, w.HDC, c.POINTER(w.RECT), w.LPARAM)
    found = []

    @procedure
    def visit(handle, _dc, area, _data):
        x, y = w.UINT(), w.UINT()
        dpi = None
        if c.windll.shcore.GetDpiForMonitor(w.HMONITOR(handle), 0, c.byref(x), c.byref(y)) == 0:
            dpi = (x.value, y.value)
        rect = area.contents
        found.append((handle, [rect.left, rect.top, rect.right, rect.bottom], dpi))
        return True

    if not user.EnumDisplayMonitors(None, None, visit, 0):
        raise RuntimeError('Could not enumerate Windows displays')
    return found


def window(dev, pid):
    user = c.windll.user32
    hwnd = window_handle(pid)
    rect = w.RECT()
    if not user.GetWindowRect(hwnd, c.byref(rect)):
        raise RuntimeError('Could not read the Studio window bounds')
    return hwnd, rect, user.GetDpiForWindow(hwnd)


def resize_window(hwnd, rect):
    for step in range(1, 7):
        if not c.windll.user32.SetWindowPos(hwnd, None, 0, 0, rect.right-rect.left+step*25,
                                           rect.bottom-rect.top+step*16, 0x16):
            raise RuntimeError('Could not resize the Studio window')
        time.sleep(.055)


def native_controls(hwnd):
    import os
    from base64 import b64encode

    script = b64encode(NATIVE_CONTROLS.encode('utf-16-le')).decode('ascii')
    powershell = Path(os.environ['SystemRoot']) / 'System32/WindowsPowerShell/v1.0/powershell.exe'
    response = subprocess.run([str(powershell), '-NoProfile', '-EncodedCommand', script],
                              env={**os.environ, 'PERCHDESK_QA_HWND': str(hwnd)},
                              capture_output=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW)
    if response.returncode:
        raise RuntimeError('Native toolbar accessibility lookup failed')
    return json.loads(response.stdout)


def native_paint(hwnd):
    _, _, width, height = win32gui.GetClientRect(hwnd)
    dc = win32gui.GetDC(hwnd)
    try:
        colors = tuple(win32gui.GetPixel(dc, width*x//20, height*y//20)
                       for y in range(5, 16) for x in range(5, 16))
        if -1 in colors or 0xffffffff in colors:
            raise RuntimeError('Native client pixels were not available')
        return [width, height], colors
    finally:
        win32gui.ReleaseDC(hwnd, dc)


def native_paint_sample(hwnd, seconds):
    initial = time.perf_counter()
    extent, previous = native_paint(hwnd)
    distinct = [len(set(previous))]
    samples, changes = 1, 0
    while time.perf_counter()-initial < seconds:
        time.sleep(.04)
        _, current = native_paint(hwnd)
        distinct.append(len(set(current)))
        samples += 1
        changes += current != previous
        previous = current
    return {'clientPixels': extent, 'pixelSampleReadbacks': samples, 'paintSampleChanges': changes,
            'distinctSampleColorsRange': [min(distinct), max(distinct)]}


def native_original(executable):
    target = saved_mac()
    username, password = credential_file().read_text(encoding='utf-8-sig').splitlines()[:2]
    profile = {'host': target['Host'], 'port': str(target['Port']), 'username': username,
               'screen': 'Original', 'auth': 'Mac', 'remember': True, 'reconnect': False,
               'clipboard': False, 'read_only': True}
    with native_window(executable, profile, password) as hwnd:
        status = None

        def connected():
            nonlocal status
            if len(set(native_paint(hwnd)[1])) <= 4:
                return None
            status = native_controls(hwnd)
            return status if status['readOnly'] and status['framebuffer'] else None

        try:
            first = wait_for(connected, 10, 'Native original did not paint a framebuffer and show the toolbar')
        except RuntimeError as error:
            raise RuntimeError(f'{error}; {status}, client size {native_paint(hwnd)[0]}') from None
        left, top, right, bottom = win32gui.GetWindowRect(hwnd)
        initial = native_paint_sample(hwnd, 2)
        resize_window(hwnd, w.RECT(left, top, right, bottom))
        time.sleep(.35)
        final = native_paint_sample(hwnd, 2)
        second = native_controls(hwnd)
        assert final['clientPixels'] != initial['clientPixels'], 'Native client size did not change'
        return {'nativeWindowDpi': c.windll.user32.GetDpiForWindow(hwnd), 'readOnly': True,
                'before': {**initial, 'toolbar': first}, 'after': {**final, 'toolbar': second},
                'framebufferMaintained': first == second and min(final['distinctSampleColorsRange']) > 4,
                'sourcePrivatePixelsPersisted': False}


def emulation(dev, factor):
    width, height = dev.js('[innerWidth, innerHeight]')
    dev.call('Emulation.setDeviceMetricsOverride', width=width, height=height,
             deviceScaleFactor=factor, mobile=False)


def trace(dev, pid, action, wait=1.8):
    start_dpi = window(dev, pid)[2]
    dev.js('scaleTrace.begin()')
    action()
    time.sleep(wait)
    result = dev.js('scaleTrace.end()')
    result['nativeWindowDpi'] = [start_dpi, window(dev, pid)[2]]
    return result


def nominal_point(dev, extent, point, overlay):
    selector = '.noVNC_ard_hp_overlay' if overlay else '#noVNC_container canvas'
    box = dev.js(f"(()=>{{const b=document.querySelector('{selector}').getBoundingClientRect();"
                 "return [b.left,b.top,b.width,b.height]})()")
    return [box[0] + (point[0] + .5)*box[2]/extent[0], box[1] + (point[1] + .5)*box[3]/extent[1]]


def click(dev, point):
    for kind, buttons in (('mousePressed', 1), ('mouseReleased', 0)):
        dev.call('Input.dispatchMouseEvent', type=kind, x=point[0], y=point[1], button='left',
                 buttons=buttons, clickCount=1)


def local_pointer(dev):
    size = dev.js('scaleTrace.state().fb')
    points = [[size[0]//5, size[1]//5], [3*size[0]//4, 3*size[1]//4]]
    samples = []
    for point in points:
        dev.js('scaleTrace.localPoint=null')
        click(dev, nominal_point(dev, size, point, False))
        received = wait_for(lambda: dev.js('scaleTrace.localPoint'), 1, 'Original-mode local pointer route did not run')
        samples.append({'requested': point, 'locallyMapped': received})
    return samples


def dimensions(executable, mode, density):
    with viewer(mode, density, mute_audio=True, executable=executable) as (dev, pid):
        wait_for(lambda: (s if (s := snapshot(dev))['encrypted'] and s['connected'] and
                          (s['streaming'] if mode == 'highperf' else s['framebuffer'][0]) else None),
                 25, 'The encrypted display did not start')
        # Give the adaptive media session a moment to finish initial sizing.
        time.sleep(.65)
        dev.js(TRACE)
        hwnd, rect, _ = window(dev, pid)
        result = {'before': dev.js('scaleTrace.state()')}
        result['nativeResize'] = trace(dev, pid, lambda: resize_window(hwnd, rect), 2.3)
        if mode == 'share':
            result['nativeResize']['localPointer'] = local_pointer(dev)
        result['emulatedDpr'] = []
        for dpr in (1.0, 2.0, 1.5):
            sample = trace(dev, pid, lambda: emulation(dev, dpr), 2.6)
            sample['requestedDpr'] = dpr
            if mode == 'share':
                sample['localPointer'] = local_pointer(dev)
            result['emulatedDpr'].append(sample)
        return result


def native_visible(state):
    placement = state.get('nativePlacement') or {}
    return (state['renderer'] == 'D3D11 I444' and state['codec'] == 'hevc' and state['nativeVisible'] is True and
            state['nativePictureConfirmed'] and state['nativeFirstVisible'] and placement.get('current') and
            placement.get('visible') and state['nativeClip'] and state['state'] == 'streaming' and
            state['encrypted'] and state['connected'] and state['virtual'] and state['sameSession'])


APPLE_P3 = {'primaries':'smpte432', 'transfer':'iec61966-2-1', 'matrix':'bt709', 'fullRange':True}
RGB_SRGB = {'primaries':'bt709', 'transfer':'iec61966-2-1', 'matrix':'rgb', 'fullRange':True}


def video_stream(state):
    return (state['codec'] == 'h264' and state.get('stripes') == 1 and
            state['sameSession'] and state['state'] == 'streaming' and state['encrypted'] and
            state['connected'] and state['virtual'] and state.get('clipboardDisabled'))


def video_visible(state):
    output = state.get('videoOutput')
    if (not video_stream(state) or state['renderer'] != 'Video compositor' or state.get('decoder') != 'WebCodecs'
            or not state['nativePictureConfirmed'] or not output or not output['visible'] or not output['ready']
            or output['readyState'] < 2 or output['frames'] <= 0 or output['size'] != state['media']
            or output['presentedSize'] != state['media'] or not output['matchedClip'] or not output['canvasHidden']
            or state['targetGamut'] != 'srgb' or state['wideGamut']):
        return False
    rect, overlay = output['videoCss'], output['canvasCss']
    if (len(rect) != 4 or len(overlay) != 4 or min(rect[2:]) <= 0 or
            any(abs(a-b) > .03 for a,b in zip(rect, overlay))):
        return False
    if output['inputColor'] == APPLE_P3:
        return output['mode'] == 'p3-srgb' and output['worker'] and output['outputColor'] == RGB_SRGB
    # Direct BT.709 is only valid when the decoded input really has that gamut.
    source = output['inputColor'] or {}
    return (output['mode'] == 'bt709' and not output['worker'] and source.get('primaries') == 'bt709'
            and source.get('matrix') == 'bt709' and source.get('transfer') in ('iec61966-2-1','bt709')
            and isinstance(source.get('fullRange'), bool) and output['outputColor'] == source)


def native_resize_fixture(dev, state, result, *, video=False):
    extent = state['media']
    visible = video_visible if video else native_visible
    visibility_guard = 'videoStillVisible' if video else 'nativeStillVisible'
    with mac_native_fixture(lifetime=36 if video else 24, workload='scale-probe', dev=dev) as fixture:
        wait_for(fixture.text_focus, 5, 'The disposable Mac window did not become the active key window')
        display = fixture.scale_screen()
        fixture_pixels = [round(n*display['backingScale']) for n in display['logicalPoints']]
        if fixture_pixels != extent:
            raise RuntimeError('AppKit display size did not match the negotiated media; no click sent')
        result.update(display=display, backingPixels=fixture_pixels, isolationAudit=fixture.audit,
                      initialGeometry=fixture.geometry())
        def settled_geometry():
            geometry = fixture.geometry()
            return geometry if [geometry['width'], geometry['height']] == display['logicalPoints'] else None

        geometry = wait_for(settled_geometry, 2,
                            'The AppKit window did not settle over the full audited virtual display; no click sent')
        sampled_video = None
        if video:
            def ready_video():
                live = dev.js('scaleTrace.state()')
                result['lastViewer'] = live
                return live if live['media'] == extent and visible(live) else None

            # An idle desktop may not select Video; let this phase's guarded
            # animated AppKit fixture drive the unmodified production decision.
            ready = wait_for(ready_video, 12, 'The accurate H.264 video surface did not become visible')
            geometry = fixture.geometry()
            if (geometry['onScreen'] != 1 or geometry['activeSpace'] != 1 or geometry['sessionLocked'] == 1 or
                    fixture_display_id(dev) != fixture.audit['targetDisplay'] or not fixture.text_focus()):
                raise RuntimeError('The synthetic tile lost visible fixture ownership; no pixels read or click sent')
            sampled_video = ready['videoOutput']['id']
            nonce, region, raw = fixture.text_reference()
            # Inspect only the guarded synthetic tile from the actual Video
            # surface. No full desktop screenshot or pixels are saved.
            result['windowComposition'] = composite_text(dev, fixture, nonce, region, raw, extent, video=True)
            geometry = fixture.geometry()
        before = fixture.input_state()
        current = dev.js('scaleTrace.state()')
        guards = {'sameVirtualDisplay':fixture_display_id(dev) == fixture.audit['targetDisplay'],
                  'onScreen':geometry['onScreen'] == 1, 'activeSpace':bool(geometry['activeSpace']),
                  'notExplicitlyLocked':geometry['sessionLocked'] != 1, 'keyWindow':bool(before['focused']),
                  'focusedAppKitFixture':fixture.text_focus(), visibility_guard:bool(visible(current)),
                  'mediaUnchanged':current['media'] == extent,
                  'fullLogicalWindow':[geometry['width'], geometry['height']] == display['logicalPoints']}
        if video:
            guards['sameAuthenticatedVideoSurface'] = (current.get('videoOutput') or {}).get('id') == sampled_video
        result.update(geometry=geometry, inputGuards=guards, viewport=current)
        if not all(guards.values()):
            raise RuntimeError('The visible viewport and guarded virtual input window did not agree; no click sent')
        point = [round(extent[0]*.42), round(extent[1]*.48)]
        if video:
            rect = current['videoOutput']['videoCss']
            css = [rect[i]+(point[i]+.5)*rect[i+2]/extent[i] for i in range(2)]
        else:
            css = nominal_point(dev, extent, point, True)
        # Also verify the local hit belongs to the disposable viewer's RFB
        # canvas. Native output has no DOM pixels; the AppKit count is the
        # independent input receipt.
        if not dev.js(f"(()=>{{const p={json.dumps(css)};return document.elementFromPoint(...p)===document.querySelector('#noVNC_container canvas')}})()"):
            raise RuntimeError('Local controls cover the guarded point; no click sent')
        click(dev, css)
        after = wait_for(lambda: (s if (s := fixture.input_state())['clicks'] == before['clicks']+1 else None),
                         3, 'No AppKit input receipt after the guarded click')
        def next_update():
            state_after = dev.js('scaleTrace.state()')
            if not visible(state_after) or state_after['media'] != extent or state_after['commits'] <= current['commits']:
                return None
            if video:
                old, new = current['videoOutput'], state_after['videoOutput']
                if new['id'] != old['id'] or new['frames'] <= old['frames']:
                    return None
            return state_after

        updates = wait_for(next_update, 3, 'The presenter did not display an update after the guarded click')
        received = [after['x'],after['y']]
        result['input'] = {'requested':point,'received':received,'maxErrorPixels':max(abs(a-b) for a,b in zip(point,received)),
                           ('videoWritesAfterInput' if video else 'nativeCommitsAfterInput'):
                               updates['commits']-current['commits']}
        if video:
            result['input']['videoFramesAfterInput'] = updates['videoOutput']['frames']-current['videoOutput']['frames']


def native_resize_follow_window(executable, density, result, *, gpu=True):
    with viewer('highperf', density, control=True, mute_audio=True, executable=executable, native_gpu=gpu) as (dev, pid):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'The encrypted virtual display did not start')
        dev.js(TRACE)
        hwnd, rect, dpi = window(dev, pid)
        if dpi != 144:
            raise RuntimeError('The window is not on the actual 150% DPI Windows display')
        user = c.windll.user32
        if gpu == 'auto' and (user.IsZoomed(hwnd) or user.IsIconic(hwnd)):
            raise RuntimeError('The Auto GPU test did not begin in a normal window')
        result['before'] = wait_for(lambda: (s if native_visible(s := dev.js('scaleTrace.state()')) else None), 8,
                                    'Native D3D placement did not become visible before resize')

        def check_fixture(phase):
            fixture_report = result[phase + 'Fixture'] = {}
            try:
                native_resize_fixture(dev, result[phase], fixture_report)
            except RuntimeError as error:
                fixture_report['error'] = str(error)

        check_fixture('before')
        action = (lambda: user.ShowWindow(hwnd, 3)) if gpu == 'auto' else (lambda: resize_window(hwnd, rect))
        result['nativeResize'] = trace(dev, pid, action, 2.3)
        result['after'] = wait_for(lambda: (s if native_visible(s := dev.js('scaleTrace.state()')) and
                                   s['media'] != result['before']['media'] else None),
                                   12, 'The resized native D3D placement did not become visible at the new media size')
        if gpu == 'auto' and not user.IsZoomed(hwnd):
            raise RuntimeError('Win32 did not maximize the test viewer')
        check_fixture('after')
        if gpu == 'auto':
            result['nativeRestore'] = trace(dev, pid, lambda: user.ShowWindow(hwnd, 9), 2.3)
            result['restored'] = wait_for(lambda: (s if native_visible(s := dev.js('scaleTrace.state()')) and
                                          s['media'] == result['before']['media'] and s['css'] == result['before']['css'] else None),
                                          12, 'Restoring the window did not bring back the initial visible media and viewport')
            if user.IsZoomed(hwnd) or user.IsIconic(hwnd):
                raise RuntimeError('Win32 did not return the viewer to a normal window')
            check_fixture('restored')


def h264_video_follow_window(executable, density, result):
    with viewer('highperf', density, control=True, mute_audio=True, executable=executable,
                native_gpu='auto', codec='h264') as (dev, pid):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'The encrypted H.264 virtual display did not start')
        dev.js(TRACE)
        dev.js(VIDEO_TRACE)
        hwnd, _, dpi = window(dev, pid)
        raw_handle = hwnd.value
        user = c.windll.user32

        def windows_state():
            _, _, width, height = win32gui.GetClientRect(raw_handle)
            return {'clientPixels':[width,height], 'dpi':user.GetDpiForWindow(hwnd),
                    'maximized':bool(user.IsZoomed(hwnd)), 'minimized':bool(user.IsIconic(hwnd))}

        if dpi != 144 or user.IsZoomed(hwnd) or user.IsIconic(hwnd):
            raise RuntimeError('The H.264 test requires an ordinary window at real 150% DPI')
        monitor = win32api.GetMonitorInfo(win32api.MonitorFromWindow(raw_handle, 2))
        left, top, right, bottom = monitor['Work']
        # Give the normal window a comparable workload to maximized mode.
        # The product selects Video only after sustained slow Canvas draws.
        # This adjusts the actual HWND, not browser DPI or the route decision.
        # At the 4K size cap, two windows with nearly identical aspect ratios
        # can map to media sizes within the resize debounce. Leave a clear
        # height change so both directions exercise genuine renegotiation.
        width, height = round((right-left)*.94), round((bottom-top)*.76)
        win32gui.SetWindowPos(raw_handle, 0, left+(right-left-width)//2, top+(bottom-top-height)//2,
                              width, height, 0x14)

        def check_phase(phase, maximized, expected_screen=None, previous=None):
            fixture_report = result[phase+'Fixture'] = {}

            def match():
                live = dev.js('scaleTrace.state()')
                screen = windows_state()
                fixture_report.update(lastViewer=live, realWindow=screen)
                if (not video_stream(live) or live['dpr'] != 1.5 or screen['dpi'] != 144 or
                        screen['maximized'] != maximized or screen['minimized'] or
                        not verified_density(live, density, live['dpr']) or
                        any(abs(x*live['dpr']-y) > 1 for x,y in zip(live['windowCss'], screen['clientPixels']))):
                    return None
                if expected_screen and (live['media'] != expected_screen['media'] or live['css'] != expected_screen['css']):
                    return None
                if previous and (live['media'] == previous['media'] or live['css'] == previous['css']):
                    return None
                return live

            sizing = wait_for(match, 16, f'{phase}: virtual media did not match the real resized window')
            before_fixture = fixture_report['realWindow']
            try:
                native_resize_fixture(dev, sizing, fixture_report, video=True)
            except RuntimeError as error:
                fixture_report['error'] = str(error)
                raise RuntimeError(f'{phase}: {error}') from error
            current = fixture_report['viewport']
            if (current['css'] != sizing['css'] or current['media'] != sizing['media'] or
                    windows_state() != before_fixture):
                raise RuntimeError(f'{phase}: the viewport moved while the disposable video target was active')
            result[phase] = current

        def change_window(name, show, verify_phase):
            first_dpi = windows_state()['dpi']
            dev.js('scaleTrace.begin()')
            try:
                user.ShowWindow(hwnd, show)
                verify_phase()
            finally:
                timeline = dev.js('scaleTrace.end()')
                timeline['nativeWindowDpi'] = [first_dpi, windows_state()['dpi']]
                result[name] = timeline

        check_phase('before', False)
        first = result['before']
        change_window('nativeResize', 3, lambda: check_phase('after', True, previous=first))
        change_window('nativeRestore', 9, lambda: check_phase('restored', False, expected_screen=first))


def resize_minimize_restore(executable, density):
    with viewer('highperf', density, mute_audio=True, executable=executable) as (dev, pid):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'The display did not start')
        dev.js(TRACE)
        start = dev.js('scaleTrace.state()')
        hwnd, rect, dpi = window(dev, pid)
        api = c.windll.user32
        resize_window(hwnd, rect)
        api.ShowWindow(hwnd, 6)  # SW_MINIMIZE before the resize debounce expires.
        wait_for(lambda: api.IsIconic(hwnd), 2, 'The test viewer did not minimize')
        try:
            time.sleep(.9)
        finally:
            api.ShowWindow(hwnd, 9)  # SW_RESTORE
        wait_for(lambda: not api.IsIconic(hwnd), 2, 'The test viewer did not restore')
        restored = trace(dev, pid, lambda: None, 2.6)
        return {'beforeResize': start, 'afterRestore': restored, 'nativeDpiBefore': dpi,
                'wasMinimized': True, 'restoreWindowed': not bool(api.IsIconic(hwnd))}


def input_echo(executable):
    expected = [3840,2160]
    with viewer('highperf', '4k', control=True, mute_audio=True, executable=executable) as (dev, pid):
        wait_for(lambda: (s if (s := snapshot(dev))['streaming'] and s['media'] == expected else None), 25,
                 'The fixed virtual display did not start')
        with mac_native_fixture(lifetime=45, workload='input', dev=dev) as fixture:
            dev.js(INPUT)
            wait_for(lambda: dev.js('scaleFixtureClick()===0'), 8, 'The disposable Mac input marker was not visible')
            samples = []
            for dpr, point in ((None,[800,480]),(1.0,[2850,1500]),(2.0,[800,480]),(1.5,[2850,1500])):
                if dpr is not None:
                    emulation(dev, dpr)
                    time.sleep(.25)
                geometry = fixture.geometry()
                previous = fixture.input_state()
                if (not geometry['onScreen'] or not geometry['activeSpace'] or not previous['focused'] or
                        dev.js('scaleFixtureClick()') != previous['clicks']):
                    raise RuntimeError('The disposable Mac input window was not the visible key window; no click sent')
                css = nominal_point(dev, expected, point, True)
                start = time.perf_counter()
                click(dev, css)
                count = previous['clicks']+1
                wait_for(lambda: dev.js(f'scaleFixtureClick()==={count}'), 3, 'No Mac video echo after the guarded click')
                now = fixture.input_state()
                actual = [now['x'], now['y']]
                samples.append({'requestedDpr':dpr,'observedDpr':dev.js('devicePixelRatio'),
                                'nativeWindowDpi':window(dev,pid)[2], 'requested':point,'received':actual,
                                'maxErrorPixels':max(abs(a-b) for a,b in zip(point,actual)),
                                'echoBoundMs':round(1000*(time.perf_counter()-start),1)})
            return samples


def compositor_pixel(value):
    nearest = round(value)
    return nearest if abs(value-nearest) < 1e-6 else value


def compositor_clip(left, top, right, bottom, dpr):
    # CDP takes CSS coordinates, but rounds the compositor clip's origin
    # and dimensions to whole device pixels. Choose those pixels explicitly.
    x, y = ceil(compositor_pixel(left*dpr)), ceil(compositor_pixel(top*dpr))
    width, height = floor(compositor_pixel(right*dpr))-x, floor(compositor_pixel(bottom*dpr))-y
    return ({'x':x/dpr, 'y':y/dpr, 'width':width/dpr, 'height':height/dpr, 'scale':1},
            (x, y, width, height))


def composite_text(dev, fixture, nonce, region, raw, frame_size, *, dark=False, normalize_image=None, video=False):
    from base64 import b64decode
    from io import BytesIO

    from PIL import Image, ImageOps

    surface = "scaleTrace.videoElement()" if video else "document.querySelector('.noVNC_ard_hp_overlay')"
    position = dev.js(f"(()=>{{const r={surface}.getBoundingClientRect();"
                      "return [r.left,r.top,r.width,r.height,innerWidth,innerHeight,devicePixelRatio]})()")
    left, top, width, height = region
    dpr = position[6]
    scale_x, scale_y = position[2]/frame_size[0], position[3]/frame_size[1]
    origin_x, origin_y = position[0]+left*scale_x, position[1]+top*scale_y
    right, bottom = origin_x+width*scale_x, origin_y+height*scale_y
    clip, (x, y, capture_width, capture_height) = compositor_clip(origin_x, origin_y, right, bottom, dpr)
    if not (capture_width > 0 and capture_height > 0 and x >= 0 and y >= 0 and
            x+capture_width <= position[4]*dpr and y+capture_height <= position[5]*dpr and fixture.text_focus()):
        raise RuntimeError('The identified synthetic tile was not entirely inside the Windows viewport')
    capture = dev.call('Page.captureScreenshot', format='png', fromSurface=True, captureBeyondViewport=False, clip=clip)
    if not fixture.text_focus():
        raise RuntimeError('The AppKit text tile lost focus during window composition readback')
    bitmap = Image.open(BytesIO(b64decode(capture['data'], validate=True)))
    if bitmap.size != (capture_width, capture_height):
        raise RuntimeError('The screenshot dimensions did not match the requested compositor pixels')
    color = None
    glyph_shape_only = False
    if normalize_image is not None:
        normalized, color = normalize_image(bitmap)
        if normalized is None:
            glyph_shape_only = True
        else:
            bitmap = normalized
    bitmap = bitmap.convert('L')
    reference = Image.frombytes('L', (width, height), b64decode(raw, validate=True))
    step_x, step_y = 1/compositor_pixel(scale_x*dpr), 1/compositor_pixel(scale_y*dpr)
    offset_x = (x-compositor_pixel(origin_x*dpr))*step_x
    offset_y = (y-compositor_pixel(origin_y*dpr))*step_y

    def project(x_source, y_source):
        return round((x_source-offset_x)/step_x-.5), round((y_source-offset_y)/step_y-.5)

    token = int(nonce, 16)
    for index, marker_y in enumerate((12, height-12)):
        observed = sum((bitmap.getpixel(project(44+8*i+.5, marker_y+.5)) < 128) << (63-i) for i in range(64))
        if observed != token ^ (0xffffffffffffffff if index else 0):
            raise RuntimeError('Composited window readback did not contain the two authenticated text markers')

    def reference_at(dx, dy):
        return reference.transform(bitmap.size, Image.Transform.AFFINE,
                                   (step_x,0,offset_x+dx*step_x,0,step_y,offset_y+dy*step_y),
                                   resample=Image.Resampling.BILINEAR, fillcolor=255)

    marker_rows = [project(40, sy)[1] for sy in (12, height-12)]
    marker_positions = [(x,y) for row in marker_rows for y in range(max(0,row-6),min(row+7,bitmap.height))
                        for x in range(4,min(bitmap.width,round(556/step_x)))]
    aligned = []
    for dy in range(-2,3):
        for dx in range(-2,3):
            sample = reference_at(dx, dy)
            error = sum(abs(sample.getpixel(position)-bitmap.getpixel(position)) for position in marker_positions)
            aligned.append((error,abs(dx)+abs(dy),dx,dy))
    _, _, dx, dy = min(aligned)
    known_reference = reference_at(dx, dy)
    def edge(sx, sy):
        return ceil((sx-offset_x)/step_x-.5), ceil((sy-offset_y)/step_y-.5)

    glyph_left, glyph_top = edge(12,24)
    glyph_right, glyph_bottom = edge(12+CROP_WIDTH,24+CROP_HEIGHT)
    crop = (glyph_left,glyph_top,glyph_right,glyph_bottom)
    black = bitmap.getpixel(project(10,12))
    white = bitmap.getpixel(project(26,12))
    if white-black < 160:
        raise RuntimeError('Composited marker contrast was too low for a text comparison')
    reference_crop = known_reference.crop(crop)
    observed_crop = bitmap.crop(crop)
    if dark:
        reference_crop = ImageOps.invert(reference_crop)
        observed_crop = ImageOps.invert(observed_crop)
        black, white = 255-white, 255-black
    result = metrics(reference_crop.tobytes(), observed_crop.tobytes(), black, white,
                     width=glyph_right-glyph_left, height=glyph_bottom-glyph_top)
    for sample in result:
        sample['macLogicalPoints'] = sample.pop('fontPx')
    if glyph_shape_only:
        # A neutral glyph mask can use the observed gray midpoint of its
        # own black/white patches. Untagged RGB is not calibrated luma.
        result = [{key: sample[key] for key in ('macLogicalPoints', 'referenceStrokePixels', 'strokeRecall', 'strokeF1')}
                  for sample in result]
    return {'markerIdentityVerified':True, 'captureSizePixels':list(bitmap.size),
            'capturePhysicalOrigin':[x,y], 'clipCss':[clip['width'],clip['height']],
            'windowPixelsPerMacBackingPixel':[round(1/step_x,4),round(1/step_y,4)],
            'alignmentInWindowPixels':[dx,dy], 'fontMetrics':result,
            'glyphShapeOnly':glyph_shape_only,
            **({'screenshotColor': color} if color is not None else {})}


def gesture_echo(dev, fixture, extent):
    def guarded_state():
        state = fixture.motion_state()
        marker = [state['dragCount'] % 16, state['wheelCount'] % 16]
        if (not fixture.text_focus() or not fixture.geometry()['activeSpace'] or
                dev.js('scaleFixtureMotion()') != marker):
            raise RuntimeError('The guarded AppKit motion fixture was not active; no gesture sent')
        return state

    old = guarded_state()
    start = nominal_point(dev, extent, [round(extent[0]*.30),round(extent[1]*.38)], True)
    requested_drag = [round(extent[0]*.69),round(extent[1]*.61)]
    end = nominal_point(dev, extent, requested_drag, True)
    dev.call('Input.dispatchMouseEvent', type='mousePressed', x=start[0], y=start[1], button='left', buttons=1, clickCount=1)
    try:
        dev.call('Input.dispatchMouseEvent', type='mouseMoved', x=end[0], y=end[1], button='left', buttons=1)
        def drag_echo():
            motion = fixture.motion_state()
            if motion['dragCount'] <= old['dragCount'] or dev.js('scaleFixtureMotion()') != [
                    motion['dragCount']%16,motion['wheelCount']%16]:
                return None
            if max(abs(a-b) for a,b in zip(requested_drag,(motion['dragX'],motion['dragY']))) > 3:
                return None
            return motion

        after = wait_for(drag_echo, 2, 'No Mac video echo reached the target of the controlled drag')
        actual_drag = [after['dragX'], after['dragY']]
    finally:
        dev.call('Input.dispatchMouseEvent', type='mouseReleased', x=end[0], y=end[1], button='left', buttons=0, clickCount=1)

    old = guarded_state()
    requested_wheel = [round(extent[0]*.56), round(extent[1]*.55)]
    wheel = nominal_point(dev, extent, requested_wheel, True)
    # Set the pointer before rolling, as on a physical mouse.
    dev.call('Input.dispatchMouseEvent', type='mouseMoved', x=wheel[0], y=wheel[1], button='none', buttons=0)
    dev.call('Input.dispatchMouseEvent', type='mouseWheel', x=wheel[0], y=wheel[1], deltaX=0, deltaY=64)
    wait_for(lambda: dev.js(f'scaleFixtureMotion()?.[1]!=={old["wheelCount"]%16} && scaleFixtureMotion()!==null'),
             2, 'No Mac video echo for a controlled wheel gesture')
    after = fixture.motion_state()
    actual_wheel = [after['wheelX'], after['wheelY']]
    return {name:{'requested':requested,'received':actual,'maxErrorPixels':max(abs(a-b) for a,b in zip(requested,actual))}
            for name,requested,actual in [('drag',requested_drag,actual_drag),('wheel',requested_wheel,actual_wheel)]}


def default_probe(executable, density, logical_text=False, gestures=False):
    from base64 import b64decode
    with viewer('highperf', density, control=True, mute_audio=True, executable=executable) as (dev, pid):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'The default virtual display did not start')
        time.sleep(.65)
        dev.js(TRACE)
        workload = 'scale-probe-logical' if logical_text else 'scale-probe'
        with mac_native_fixture(lifetime=35, workload=workload, dev=dev) as fixture:
            dev.js(INPUT)
            wait_for(fixture.text_focus, 5, 'The disposable Mac window did not become the active key window')
            wait_for(lambda: dev.js('scaleFixtureClick()===0'), 8, 'The disposable Mac input marker was not visible')
            display = fixture.scale_screen()
            state = dev.js('scaleTrace.state()')
            extent = state['media']
            overlay = dev.js("(()=>{const b=document.querySelector('.noVNC_ard_hp_overlay').getBoundingClientRect();return [b.width,b.height]})()")
            result = {'display':display,'viewer':state,'nativeWindowDpi':window(dev,pid)[2],
                      'cssPixelsPerMacPoint': [round(v/p,4) for v,p in zip(overlay,display['logicalPoints'])],
                      'macBackingPixelsPerCssPixel': [round(px/v,4) for px,v in zip(extent,overlay)]}
            dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb.viewOnly=true)")
            try:
                nonce, region, raw = fixture.text_reference()
                reference = reference_crop(nonce, region, raw)
                probe = Path(__file__).with_name('small_text_probe.js').read_text(encoding='utf-8')
                dev.js(f'({probe})()')
                request = json.dumps({'nonce':nonce, 'region':region, 'capture':True, 'frameSize':extent})
                sampled = wait_for(lambda:dev.js(f'qaReadSmallText({request})'), 6,
                                   'Both synthetic glyph identifiers were not visible together')
                if not fixture.text_focus():
                    raise RuntimeError('The synthetic text lost foreground focus')
                observed = b64decode(sampled.pop('grayPixels'), validate=True)
                result['text'] = {**sampled, 'source': 'AppKit Menlo reference glyph pixels, identical test sizes',
                                  'fontMetrics': metrics(reference, observed, sampled['blackPatch'], sampled['whitePatch'])}
                if logical_text:
                    for sample, points in zip(result['text']['fontMetrics'], FONT_SIZES):
                        sample['macBackingFontPixels'] = sample.pop('fontPx')*display['backingScale']
                        sample['macLogicalPoints'] = points
                    result['text']['sizing'] = 'identical Mac logical sizes, rasterized at each display backing scale'
                    result['text']['windowComposition'] = composite_text(dev, fixture, nonce, region, raw, extent)
                    for sample in result['text']['windowComposition']['fontMetrics']:
                        sample['expectedFontWindowsPixels'] = sample['macLogicalPoints']*display['backingScale']*result['text']['windowComposition']['windowPixelsPerMacBackingPixel'][0]
            except RuntimeError as error:
                result['textProbeError'] = str(error)
            finally:
                dev.js("import('./noVNC/app/ui.js').then(({default:ui})=>ui.rfb.viewOnly=false)")
            coordinates = []
            for fraction in (.28, .73):
                wanted = [round(extent[0]*fraction),round(extent[1]*.48)]
                before = fixture.input_state()
                if (not fixture.text_focus() or not fixture.geometry()['activeSpace'] or
                        dev.js('scaleFixtureClick()') != before['clicks']):
                    raise RuntimeError('Input fixture no longer guarded; no click sent')
                css = nominal_point(dev, extent, wanted, True)
                click(dev, css)
                wait_for(lambda:dev.js(f"scaleFixtureClick()==={before['clicks']+1}"), 2, 'No Mac video echo after input')
                after = fixture.input_state()
                actual = [after['x'],after['y']]
                coordinates.append({'requested':wanted,'received':actual,
                                    'maxErrorPixels':max(abs(a-b) for a,b in zip(wanted,actual))})
            result['realMacPointer'] = coordinates
            if gestures:
                try:
                    result['realMacGestures'] = gesture_echo(dev, fixture, extent)
                except RuntimeError as error:
                    result['gestureProbeError'] = str(error)
            return result


def verify_report(report):
    mode = report['mode']
    checks = report.get('checks', {})
    if report.get('h264Video'):
        if report.get('failure'):
            return {'pass':False,'checks':{'h264ResizeCompleted':False}}
        phases = [checks[key] for key in ('before','after','restored')]
        fixtures = [checks[key+'Fixture'] for key in ('before','after','restored')]
        first, maximized, restored = phases
        windows = [sample['realWindow'] for sample in fixtures]
        results = {
            'sameEncryptedSessionAndActualVisibleVideo': all(video_visible(state) for state in phases),
            'correctSrgbVideoForEachDecodedColorSpace': all(
                x['videoOutput']['mode'] == ('p3-srgb' if x['videoOutput']['inputColor'] == APPLE_P3 else 'bt709')
                for x in phases),
            'realNormalMaximizedRestoredAt150Percent': [sample['maximized'] for sample in windows] == [False,True,False]
                and all(sample['dpi'] == 144 and not sample['minimized'] for sample in windows)
                and all(state['dpr'] == 1.5 for state in phases)
                and windows[0]['clientPixels'] == windows[2]['clientPixels'] != windows[1]['clientPixels']
                and first['css'] == restored['css'] != maximized['css']
                and first['media'] == restored['media'] != maximized['media'],
            'actualMacBackingPixelsMatchEachMediaSize': all(
                state['media'] == fixture.get('backingPixels') and
                verified_density(state, report['density'], state['dpr'])
                for state,fixture in zip(phases,fixtures)),
            'composedVideoContainsAllThreeAuthenticatedMacTargets': all(
                (tile := fixture.get('windowComposition',{})).get('markerIdentityVerified') and
                len(tile['fontMetrics']) == 4 and all(font['referenceStrokePixels'] > 0 for font in tile['fontMetrics'])
                for fixture in fixtures),
            'allThreeGuardedAppKitClicksAccurateAndVideoAdvanced': all(
                fixture['input']['maxErrorPixels'] <= 3 and fixture['input']['videoFramesAfterInput'] > 0 and
                all(fixture['inputGuards'].values()) for fixture in fixtures),
            'observedVideoOutputAfterBothWindowChanges': all(
                checks[key]['updates'] > 0 and checks[key]['nativeWindowDpi'] == [144,144] and
                checks[key]['videoHandoffs'] for key in ('nativeResize','nativeRestore')),
        }
    elif report.get('nativeGpu'):
        if report.get('failure'):
            return {'pass':False,'checks':{'nativeResizeCompleted':False}}
        first, last = checks['before'], checks['after']
        fixtures = [checks['beforeFixture'], checks['afterFixture']]
        results = {
            'sameEncryptedNativeSessionAndVisibleAcks':all(native_visible(state) for state in (first,last)),
            'windowAndMediaChangedAtReal150Percent':checks['nativeResize']['nativeWindowDpi'] == [144,144] and
                all(state['dpr'] == 1.5 for state in (first,last)) and first['css'] != last['css'] and first['media'] != last['media'],
            'actualMacBackingPixelsMatchBothMediaSizes': all(state['media'] == fixture.get('backingPixels') and
                verified_density(state,report['density'],state['dpr']) for state,fixture in zip((first,last),fixtures)),
            'bothGuardedAppKitClicksAccurate':all(fixture.get('input',{}).get('maxErrorPixels',float('inf')) <= 3 for fixture in fixtures),
            'presentedUpdatesAfterResize':checks['nativeResize']['updates'] > 0 and last['commits'] > 0,
        }
        if report['nativeGpu'] == 'auto':
            restored = checks['restored']
            fixtures.append(checks['restoredFixture'])
            phases = (first, last, restored)
            results.update({
                'sameEncryptedNativeSessionAndVisibleAcks': all(native_visible(state) for state in phases),
                'restoredInitialMediaAndViewportAtReal150Percent': checks['nativeRestore']['nativeWindowDpi'] == [144,144] and
                    restored['dpr'] == 1.5 and first['css'] == restored['css'] and first['media'] == restored['media'],
                'restoredAppKitBackingMatchesMedia': restored['media'] == fixtures[2].get('backingPixels') and
                    verified_density(restored, report['density'], restored['dpr']),
                'allThreeGuardedAppKitClicksAccurate':all(fixture.get('input',{}).get('maxErrorPixels',float('inf')) <= 3
                                                        for fixture in fixtures),
                'presentedUpdatesAfterRestore': checks['nativeRestore']['updates'] > 0 and restored['commits'] > 0,
            })
    elif mode == 'default-probe':
        state, display = checks['viewer'], checks['display']
        results = {
            'encryptedStream': state['encrypted'] and state['connected'] and state['state'] == 'streaming',
            'densityMatchesNegotiatedMode': verified_density(state, report['density'], state['dpr']),
            'appKitScaleMatchesAdvertisedMode': any(mode['scale'] == display['backingScale'] and
                [mode['width'],mode['height']] == state['media'] for mode in state['displayModes']),
            'mediaMatchesBackingPixels': state['media'] == [n*display['backingScale'] for n in display['logicalPoints']],
            'syntheticTextDecoded': 'text' in checks and len(checks['text']['fontMetrics']) == 4 and 'textProbeError' not in checks,
            'realMacInputWithin3BackingPixels': (len(checks['realMacPointer']) == 2 and
                all(sample['maxErrorPixels'] <= 3 for sample in checks['realMacPointer'])),
        }
        if 'realMacGestures' in checks or 'gestureProbeError' in checks:
            results['dragAndWheelWithin3BackingPixels'] = ('realMacGestures' in checks and
                all(sample['maxErrorPixels'] <= 3 for sample in checks['realMacGestures'].values()))
    elif mode == 'input':
        results = {'fourRealMacInputsWithin3BackingPixels': len(report['samples']) == 4 and
                   all(sample['maxErrorPixels'] <= 3 for sample in report['samples'])}
    elif mode == 'native-original':
        results = {'readOnlyAndFramebufferMaintained': checks['readOnly'] and checks['framebufferMaintained']}
    elif mode == 'resize-minimize-restore':
        first, restored = checks['beforeResize'], checks['afterRestore']
        state = restored['after']
        results = {'observedMinimizeAndRestore': checks['wasMinimized'] and checks['restoreWindowed'],
                   'sizeChanged': first['css'] != state['css'] and first['media'] != state['media'],
                   'restoredEncryptedAndStreaming': state['encrypted'] and state['connected'] and state['state'] == 'streaming',
                   'mediaCommitObservedNearEnd': restored['updates'] > 5 and restored['lastUpdateMs'] >= restored['elapsedMs']-500,
                   'restoredGeometryMatched': verified_density(state, report['density'], state['dpr'])}
    else:
        native = checks['nativeResize']
        results = {'clientResized': native['before']['css'] != native['after']['css'],
                   'connectedAfterResize': native['after']['connected'] and native['after']['encrypted'],
                   'drawsObserved': all(sample['updates'] > 0 for sample in [native, *checks['emulatedDpr']])}
        if mode == 'highperf':
            results['mediaResized'] = native['before']['media'] != native['after']['media'] and bool(native['proposals'])
            results['nativeResizedGeometry'] = verified_density(native['after'], report['density'], native['after']['dpr'])
            results['emulatedDprMediaAndLogicalGeometry'] = all(
                sample['nativeWindowDpi'][0] == sample['nativeWindowDpi'][1] and
                sample['before']['css'] == sample['after']['css'] and
                abs(sample['after']['dpr']-sample['requestedDpr']) < .01 and
                verified_density(sample['after'], report['density'], sample['requestedDpr'])
                for sample in checks['emulatedDpr']) and [sample['requestedDpr'] for sample in checks['emulatedDpr']] == [1,2,1.5]
        else:
            results['originalFramebufferUnchanged'] = native['before']['fb'] == native['after']['fb']
            results['localPointerWithin3Pixels'] = all(max(abs(a-b) for a,b in zip(point['requested'],point['locallyMapped'])) <= 3
                for sample in [native, *checks['emulatedDpr']] for point in sample['localPointer'])
    return {'pass': all(results.values()), 'checks': results}


def verified_density(state, density, dpr):
    width, height = state['css']
    media_width, media_height = state['media']
    budget = 3840*2160
    scale = 2 if density == 'retina' or (density in ('auto','logical') and dpr >= 1.125) else 1
    multiplier = dpr if density == 'physical' else scale
    target_width, target_height = width*multiplier, height*multiplier
    capped = target_width*target_height > budget or target_width > 7680 or target_height > 4320
    if density == 'logical' and capped and scale == 2:
        scale = 1
        target_width, target_height = width, height
        capped = target_width*target_height > budget or target_width > 7680 or target_height > 4320
    advertised = any(mode['scale'] == scale and [mode['width'],mode['height']] == state['media']
                     for mode in state['displayModes'])
    if not advertised or media_width*media_height > budget:
        return False
    if not capped:
        # The request uses even Mac dimensions, so rounding can cost at most one point.
        return abs(media_width-target_width) <= scale and abs(media_height-target_height) <= scale

    fit = min(sqrt(budget/(target_width*target_height)),7680/target_width,4320/target_height)
    if density == 'auto' and scale == 2 and 'screenCss' in state:
        screen_width, screen_height = state['screenCss']
        fit = min(fit,max(width,screen_width)*dpr/target_width,max(height,screen_height)*dpr/target_height)
        physical_width, physical_height = width*dpr, height*dpr
        if abs(target_width*fit-physical_width) <= 16 and abs(target_height*fit-physical_height) <= 16:
            return abs(media_width-physical_width) <= 4 and abs(media_height-physical_height) <= 4
    return abs(media_width-target_width*fit) <= 6 and abs(media_height-target_height*fit) <= 6


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--mode', choices=['highperf','share','input','default-probe','native-original',
                                          'resize-minimize-restore'], required=True)
    parser.add_argument('--density', choices=['physical','auto','logical','retina'], default='physical')
    parser.add_argument('--logical-text', action='store_true', help='Use equal Mac logical font sizes and read the composed Windows tile')
    parser.add_argument('--gestures', action='store_true', help='Verify guarded drag and wheel coordinates in the default probe')
    parser.add_argument('--verify', action='store_true', help='Exit nonzero if an observed acceptance check fails')
    gpu = parser.add_mutually_exclusive_group()
    gpu.add_argument('--native-gpu', action='store_true', help='Force native D3D for the guarded real 150%% window-resize check')
    gpu.add_argument('--auto-gpu', dest='native_gpu', action='store_const', const='auto',
                     help='Use the launcher GPU policy; check normal, maximized and restored windows')
    gpu.add_argument('--h264-video', action='store_true',
                     help='Check the accurate H.264 video surface in real normal, maximized and restored windows')
    options = parser.parse_args()
    if (options.native_gpu or options.h264_video) and options.mode != 'highperf':
        parser.error('Video window checks require --mode highperf')
    c.windll.user32.SetProcessDpiAwarenessContext(c.c_void_p(-4))
    report = {'buildSha256':studio_release_hash(options.exe), 'mode':options.mode,'density':options.density,
              'monitors':[{'bounds':bounds,'dpi':dpi} for _,bounds,dpi in monitors()],
              'systemClipboardsUsed':False,'resolutionChangeSource':'Win32 SetWindowPos',
              'dprSimulation':'WebView2 CDP device scale at unchanged CSS window extent'}
    if options.h264_video:
        report.update(h264Video=True, requestedCodec='h264', requestedNativeGpu='auto',
                      resolutionChangeSource='Win32 SetWindowPos, ShowWindow maximize and restore',
                      dprSimulation=None, checks={})
        try:
            h264_video_follow_window(options.exe, options.density, report['checks'])
        except (ConnectionClosed, RuntimeError, OSError, subprocess.TimeoutExpired, ValueError, win32gui.error) as error:
            report['failure'] = str(error)
    elif options.native_gpu:
        report['nativeGpu'] = options.native_gpu
        if options.native_gpu == 'auto':
            report['resolutionChangeSource'] = 'Win32 ShowWindow maximize and restore'
        report['dprSimulation'] = None
        report['checks'] = {}
        try:
            native_resize_follow_window(options.exe, options.density, report['checks'], gpu=options.native_gpu)
        except RuntimeError as error:
            report['failure'] = str(error)
    elif options.mode == 'input':
        report['samples'] = input_echo(options.exe)
    elif options.mode == 'default-probe':
        report['checks'] = default_probe(options.exe, options.density, options.logical_text, options.gestures)
    elif options.mode == 'native-original':
        report['checks'] = native_original(options.exe.resolve(strict=True))
    elif options.mode == 'resize-minimize-restore':
        report['checks'] = resize_minimize_restore(options.exe, options.density)
    else:
        report['checks'] = dimensions(options.exe, options.mode, options.density)
    report['verification'] = verify_report(report)
    options.report.write_text(json.dumps(report,indent=2)+'\n', encoding='utf-8')
    print(json.dumps({'mode':options.mode,'report':options.report.name,'pass':report['verification']['pass']}))
    if options.verify and not report['verification']['pass']:
        parser.exit(1, 'One or more acceptance checks failed. See the recorded verification results.\n')


if __name__ == '__main__':
    main()
