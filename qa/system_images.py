"""Test image sync on the real Mac with a guarded or a simulated Windows clipboard."""
import argparse
import base64
from contextlib import contextmanager, nullcontext
import hashlib
import io
import json
from pathlib import Path
import secrets
import shlex
import tempfile
import time
import win32clipboard as clip
import win32con
import win32gui
import pywintypes
from PIL import Image
from legacy_session import wait_for
from studio_display import viewer, snapshot
from studio_text import open_windows, OLE32, USER32
from studio_transfers import SSH

SIZE=(11,13)
WIN=(199,41,73)
MAC=(49,141,209)

def encoded(rgb, fmt):
    data=io.BytesIO()
    Image.new("RGB", SIZE, rgb).save(data, format=fmt)
    return data.getvalue()

def marker_locked():
    for fmt in (win32con.CF_DIB, 17):  # CF_DIBV5
        if not clip.IsClipboardFormatAvailable(fmt):
            continue
        try:
            with Image.open(io.BytesIO(clip.GetClipboardData(fmt))) as img:
                if img.size != SIZE:
                    continue
                rgb=img.convert("RGB")
                low=rgb.getpixel((0,0))
                if all(p==low for p in rgb.getdata()):
                    return low
        except (OSError, ValueError, pywintypes.error):
            continue
    return None


def bitmap_fingerprint():
    for fmt in (win32con.CF_DIB, 17):
        if clip.IsClipboardFormatAvailable(fmt):
            raw = clip.GetClipboardData(fmt)
            if isinstance(raw, bytes):
                return fmt, hashlib.sha256(raw).digest()
    return None

@contextmanager
def guarded_windows():
    hwnd=win32gui.CreateWindowEx(0,"STATIC","PerchDesk QA",0,0,0,0,0,0,0,0,None)
    original=[]
    modified=False
    staging_format=clip.RegisterClipboardFormat('PerchDesk.QA.BitmapStaging')
    staging_token=secrets.token_bytes(16)
    stage_sequence=None
    try:
        with open_windows(hwnd):
            original_bitmap=bitmap_fingerprint()
            fmt=clip.EnumClipboardFormats(0)
            while fmt:
                dup=OLE32.OleDuplicateData(clip.GetClipboardDataHandle(fmt),fmt,0)
                if not dup: raise RuntimeError("Unable to preserve an existing Windows clipboard format")
                original.append((fmt,dup))
                fmt=clip.EnumClipboardFormats(fmt)
        sequence=clip.GetClipboardSequenceNumber()
        def clear_and_set(fmt, data):
            nonlocal modified
            clip.EmptyClipboard()
            try:
                clip.SetClipboardData(fmt,data)
            except Exception:
                restore()
                modified=False
                raise
            modified=True
        def staged():
            return clip.IsClipboardFormatAvailable(staging_format) and clip.GetClipboardData(staging_format)==staging_token
        def stage():
            nonlocal stage_sequence
            with open_windows(hwnd):
                if sequence!=clip.GetClipboardSequenceNumber(): raise RuntimeError("Clipboard changed outside this test")
                clear_and_set(staging_format,staging_token)
            stage_sequence=clip.GetClipboardSequenceNumber()
        def put():
            with open_windows(hwnd):
                if clip.GetClipboardSequenceNumber()!=stage_sequence or not staged():
                    raise RuntimeError("Windows clipboard changed during baseline sampling")
                clear_and_set(win32con.CF_DIB,encoded(WIN,"BMP")[14:])
        def restore():
            for fmt,dup in original:
                if not USER32.SetClipboardData(fmt,dup): raise RuntimeError("Windows clipboard restoration failed")
        def check():
            with open_windows(hwnd): return marker_locked()==MAC
        state={"restored":False}
        yield stage,put,check,state
    finally:
        try:
            if modified:
                with open_windows(hwnd):
                    if staged() or marker_locked() in (WIN,MAC):
                        clip.EmptyClipboard()
                        restore()
                        state["restored"]=original_bitmap is None or bitmap_fingerprint()==original_bitmap
                        if not state["restored"]: raise RuntimeError("Restored Windows bitmap did not verify")
        finally:
            win32gui.DestroyWindow(hwnd)

MAC_PROBE=r'''
import AppKit
let board=NSPasteboard.general
let arguments=Array(CommandLine.arguments.dropFirst())
let readOnly=arguments.first=="read-only"
guard arguments.count==3,
      let windowsFixture=Data(base64Encoded:arguments[1]),
      let macFixture=Data(base64Encoded:arguments[2]) else { exit(2) }
let originalCount=board.changeCount
var originals=[NSPasteboardItem]()
var size=0
if !readOnly {
    for item in board.pasteboardItems ?? [] {
        let copy=NSPasteboardItem()
        for t in item.types {
            guard let d=item.data(forType:t) else { exit(2) }
            size += d.count; if size>64*1024*1024 { exit(2) }
            if !copy.setData(d,forType:t) { exit(2) }
        }
        originals.append(copy)
    }
    guard board.changeCount==originalCount else { exit(2) }
}
let staging=NSPasteboard.PasteboardType("com.perchdesk.qa.bitmap-staging")
let stagingData=Data([35,190,14,119])
var modified=false
func originalsMatch() -> Bool {
    let actual=board.pasteboardItems ?? []
    return actual.count==originals.count && zip(actual,originals).allSatisfy { pair in
        let (a,b)=pair
        return Set(a.types)==Set(b.types) && a.types.allSatisfy { a.data(forType:$0)==b.data(forType:$0) }
    }
}
func marker() -> String {
    // A color-managed AppKit conversion can change RGB even when top-level PNG bytes match.
    let formats:[NSPasteboard.PasteboardType]=[.png,.tiff,.init("public.jpeg")]
    for format in formats {
        guard let bytes=board.data(forType:format) else { continue }
        if bytes==windowsFixture { return "win" }
        if bytes==macFixture { return "mac" }
    }
    return "other"
}
func owned() -> Bool {
    let before=board.changeCount
    return (board.data(forType:staging)==stagingData || ["win","mac"].contains(marker())) && board.changeCount==before
}
func restore() -> String {
    if !modified { return board.changeCount==originalCount ? "unchanged" : "unmodified-external-change" }
    guard owned() else { return "ownership-unknown" }
    board.clearContents()
    let written=originals.isEmpty || board.writeObjects(originals)
    return written && originalsMatch() ? "restored" : "restore-failed"
}
func say(_ s:String){print(s);fflush(stdout)}
say("ready")
var reported=false
while let cmd=readLine() {
    if cmd=="get" { say(marker()) }
    else if cmd=="inspect" {
        let types=board.types ?? []
        say([marker(), types.contains(.png) ? "png" : "no-png",
             types.contains(.tiff) ? "tiff" : "no-tiff", owned() ? "owned" : "unowned"].joined(separator:" "))
    }
    else if cmd=="stage" {
        guard !readOnly && board.changeCount==originalCount else { say("changed"); continue }
        board.clearContents()
        modified=true
        say(board.setData(stagingData,forType:staging) ? "ok" : "write-failed")
    }
    else if cmd=="put" {
        guard !readOnly && modified && owned() else { say("changed"); continue }
        board.clearContents(); say(board.setData(macFixture,forType:.png) ? "ok" : "write-failed")
    } else if cmd=="done" {
        let result=restore()
        say(result)
        // Keep the original in memory while the harness inspects ambiguous ownership.
        if result != "ownership-unknown" { reported=true; break }
    } else if cmd=="leave-untouched" {
        say("snapshot-released-without-restore")
        reported=true
        break
    }
}
if !reported { say(restore()) }
'''


class FixtureNotCurrent(RuntimeError):
    pass


def run(windows_fixture=False, read_existing=False):
    if not windows_fixture:
        from clipboard_preflight import require_clipboard_desktop
        require_clipboard_desktop()
    windows = nullcontext((None, None, None, None)) if windows_fixture else guarded_windows()
    with tempfile.TemporaryDirectory() as folder, windows as (stage_win, put_win, has_mac, win_guard):
        ssh=SSH(Path(folder))
        arguments=['read-only' if read_existing else 'guarded',
                   base64.b64encode(encoded(WIN,"PNG")).decode(), base64.b64encode(encoded(MAC,"PNG")).decode()]
        with ssh.start('swift -swift-version 5 -e '+shlex.quote(MAC_PROBE)+' '+shlex.join(arguments)) as mac:
            if mac.stdout.readline().strip()!=b'ready': raise RuntimeError("Could not preserve Mac pasteboard")
            def ask(command):
                mac.stdin.write(command.encode()+b'\n');mac.stdin.flush()
                return mac.stdout.readline().strip().decode()
            result={"mode":"encrypted high-performance virtual display","size":SIZE}
            if windows_fixture:
                result.update(windowsBoundary="synthetic clipboard IPC and HTTP adapter",
                              windowsSystemClipboardAccessed=False)
            try:
                if read_existing and ask('get') != 'win':
                    raise FixtureNotCurrent('The known synthetic Mac PNG is no longer current')
                with viewer("highperf","physical",control=True) as (dev,pid):
                    wait_for(lambda:snapshot(dev)["decoded"]>0,25,"High performance viewer did not paint")
                    dev.call('Emulation.setFocusEmulationEnabled', enabled=True)
                    if windows_fixture:
                        adapter=Path(__file__).with_name('system_images_adapter.js').read_text(encoding='utf8').strip().removesuffix(';')
                        markers={key:base64.b64encode(encoded(color,"PNG")).decode() for key,color in
                                 [('windowsPng',WIN),('macPng',WIN if read_existing else MAC)]}
                        markers['receiveOnly']=read_existing
                        if not dev.js(f'({adapter})({json.dumps(markers)})'):
                            raise RuntimeError('Windows clipboard fixture not installed')
                    else:
                        dev.js("""(async()=>{
                            window.imageProbe={reads:0,baseline:0,images:0,http:[],received:0,focus:document.hasFocus()};
                            const {default:ui}=await import('./noVNC/app/ui.js');
                            const cb=window.perchDeskClipboardResult;
                            window.perchDeskClipboardResult=r=>{imageProbe.reads++;if(Number.isInteger(r.sequence)&&r.sequence>0)imageProbe.baseline++;
                            if(r.image!=null)imageProbe.images++;cb(r)};
                            const remote=ui.rfb._perchRemoteImage;
                            ui.rfb._perchRemoteImage=b=>{imageProbe.received++;remote(b)};
                            const http=window.fetch;window.fetch=async(p,o)=>{const r=await http(p,o);
                            if(p==='clipboard-image')imageProbe.http.push([o?.body?.size||0,r.status]);return r};
                        })()""")
                    if read_existing:
                        if ask('get') != 'win':
                            raise FixtureNotCurrent('The known synthetic Mac PNG changed during viewer setup')
                    elif ask('stage') != 'ok':
                        raise RuntimeError("Mac pasteboard changed during the test setup")
                    if not windows_fixture:
                        stage_win()
                    dev.js("document.getElementById('noVNC_clipboard_sync_button').click()")
                    if not dev.js("document.getElementById('noVNC_clipboard_sync_button').classList.contains('noVNC_selected')"):
                        raise RuntimeError('Automatic clipboard synchronization did not enable')
                    def observed(fn):
                        try: return bool(wait_for(fn,13,'Image did not arrive'))
                        except RuntimeError: return False
                    if windows_fixture:
                        first_poll = observed(lambda: dev.js('perchDeskImageFixture.evidence.localPolls >= 2'))
                        startup = dev.js('perchDeskImageFixture.evidence.clipboardPacketsSent')
                        if not first_poll or startup:
                            raise RuntimeError('Unexpected automatic clipboard output before a synthetic copy')
                        if not read_existing:
                            dev.js('perchDeskImageFixture.copyWindowsFixture()')
                    else:
                        if not observed(lambda: dev.js('imageProbe.baseline > 0 && imageProbe.reads >= 2')):
                            raise RuntimeError('Windows clipboard baseline was not reported by the viewer')
                        put_win()
                    if not read_existing:
                        first=observed(lambda: ask('get')=='win')
                        result['fixturePngToMacPasteboardAutomatic' if windows_fixture else
                               'windowsDibToMacPasteboardAutomatic']=first
                    can_receive=read_existing or ask('put')=='ok'
                    if windows_fixture:
                        second=observed(lambda: dev.js('perchDeskImageFixture.evidence.matchedMacImageWrites > 0')) if can_receive else None
                        activity=dev.js("perchDeskImageFixture.evidence")
                        result.update(macPngToWindowsFixtureAutomatic=second,
                                      noImageSentBeforeSyntheticCopy=startup==0,activity=activity)
                        if read_existing:
                            result['noImageSentToMac']=activity['clipboardPacketsSent']==0
                    else:
                        result.update(macPngToWindowsDibAutomatic=observed(has_mac) if can_receive else None,
                                      activity=dev.js("imageProbe"))
                    if not can_receive:
                        result['secondDirectionBlockedByOwnership']=True
            except FixtureNotCurrent:
                result.update(sourceFixturePresent=False, macPngToWindowsFixtureAutomatic=None,
                              macCurrentFixtureAndFormats=ask('inspect').split())
            finally:
                restoration=ask('done')
                if restoration=='ownership-unknown':
                    # Do not discard the snapshot until the same process has rechecked the current pasteboard.
                    inspections=[]
                    for _ in range(3):
                        inspections.append(ask('inspect'))
                        restoration=ask('done')
                        if restoration!='ownership-unknown': break
                        time.sleep(.4)
                    result['macGuardInspections']=inspections
                    if restoration=='ownership-unknown': restoration=ask('leave-untouched')
                result['macClipboardGuard']=restoration
                if restoration not in ('restored','unchanged','unmodified-external-change','snapshot-released-without-restore'):
                    raise RuntimeError("Mac pasteboard guard did not finish")
            result['macClipboardRestored']=restoration=='restored'
            if read_existing:
                result['macClipboardUnchanged']=restoration=='unchanged'
    if win_guard is not None:
        result['windowsClipboardRestored']=win_guard['restored']
    print(json.dumps(result))
    return result

if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--windows-fixture',action='store_true',help='Use generated in-memory bitmap data on Windows')
    parser.add_argument('--read-existing-fixture',action='store_true',help='Only read the known synthetic PNG already on the Mac')
    parser.add_argument('--report',type=Path)
    options=parser.parse_args()
    if options.read_existing_fixture and not options.windows_fixture:
        parser.error('--read-existing-fixture requires --windows-fixture')
    result=run(windows_fixture=options.windows_fixture,read_existing=options.read_existing_fixture)
    name=('system-images-mac-read-only.json' if options.read_existing_fixture else
          'system-images-mac-with-windows-fixture.json' if options.windows_fixture else 'system-images.json')
    report=options.report or Path(__file__).with_name('results').joinpath(name)
    report.write_text(json.dumps(result,indent=2)+'\n',encoding='utf8')
    if result.get('sourceFixturePresent') is False:
        raise SystemExit(2)
