"""Compare synthetic AppKit source rows, raw VideoFrames and the composed screen."""

import argparse
from base64 import b64decode
import ctypes as c
from io import BytesIO
import json
from math import ceil, floor
from pathlib import Path
import time

import win32gui
from PIL import Image, ImageCms

from legacy_session import wait_for
from mac_fixture import fixture_display_id, mac_native_fixture
from small_text import FONT_SIZES, metrics, reference_crop
from studio_display import snapshot, studio_release_hash, viewer, window_handle
from studio_scale import INPUT, click, composite_text, compositor_clip, gesture_echo, nominal_point


NATIVE_YUV = """(() => {
    const columns = width => ({neutralGradient:width-700, smoothColorGradient:width-310,
        ...Object.fromEntries(Array.from({length:4},(_,i)=>[`color${i}`,width-640+i*62+31]))});
    function matchesFixtureRows(rows, start, visibleRows) {
        const checkpoints=[60,Math.floor(visibleRows/2),visibleRows-18];
        return new Set(checkpoints).size===3&&
            checkpoints.every(row=>row>=50&&row<visibleRows&&rows[row]===start+row);
    }
    const rectArray = r => [r.x,r.y,r.width,r.height];
    function packedPixel(bytes, layout, format, x, y) {
        const yAt=layout[0].offset+y*layout[0].stride+x;
        const uvX=Math.floor(x/2), uvY=Math.floor(y/2);
        const uAt=layout[1].offset+uvY*layout[1].stride+(format==='NV12'?uvX*2:uvX);
        const vAt=format==='NV12'?uAt+1:layout[2].offset+uvY*layout[2].stride+uvX;
        if ([yAt,uAt,vAt].some(at=>at<0||at>=bytes.length)) throw RangeError('Unexpected packed plane layout');
        return [bytes[yAt],bytes[uAt],bytes[vAt]];
    }
    function frameMetadata(frame) {
        const coded=frame.codedRect;
        const visible=frame.visibleRect;
        const color=frame.colorSpace;
        return {format:frame.format??null, codedRect:coded?rectArray(coded):[0,0,frame.codedWidth,frame.codedHeight],
            visibleRect:visible?rectArray(visible):null,display:[frame.displayWidth,frame.displayHeight],
            colorSpace:color?{primaries:color.primaries??null,transfer:color.transfer??null,
                matrix:color.matrix??null,fullRange:color.fullRange??null}:null};
    }
    async function sample(frame, width, startRow, visibleRows) {
        const metadata=frameMetadata(frame);
        const unavailable=reason=>({state:'unavailable',reason,...metadata});
        if (frame.format!=='I420' && frame.format!=='NV12') return unavailable('native-format-unavailable');
        const v=frame.visibleRect;
        if (!v || v.width!==frame.displayWidth || v.height!==frame.displayHeight ||
            width!==v.width || visibleRows<7) return unavailable('fixture-raster-does-not-match');
        const probes=Object.entries(columns(width));
        const evenDown=n=>n-(n%2), evenUp=n=>Math.ceil(n/2)*2;
        const x=evenDown(v.x+Math.min(...probes.map(([,col])=>col)));
        const right=evenUp(v.x+Math.max(...probes.map(([,col])=>col))+1);
        const bands={};
        try {
            for (const [name,row] of [['top',0],['bottom',visibleRows-7]]) {
                const y=evenDown(v.y+row);
                const bottom=evenUp(v.y+row+7);
                const rect={x,y,width:right-x,height:bottom-y};
                if (x<v.x || y<v.y || right>v.x+v.width || bottom>v.y+v.height) {
                    return unavailable('fixture-rectangle-is-not-chroma-aligned');
                }
                const options={rect}; // Keep the source format, without requesting a conversion.
                const bytes=new Uint8Array(frame.allocationSize(options));
                const layout=await frame.copyTo(bytes,options);
                if (layout.length!==(frame.format==='I420'?3:2)) return unavailable('unexpected-plane-count');
                bands[name]={copyRect:rectArray(rect), planeLayout:layout.map(({offset,stride})=>({offset,stride})),
                    copiedSourceRows:[startRow+row,startRow+row+6], samples:Object.fromEntries(probes.map(([label,col])=>
                        [label,Array.from({length:7},(_,i)=>packedPixel(bytes,layout,frame.format,v.x+col-x,v.y+row+i-y))]))};
            }
        } catch (error) {
            return unavailable('native-copy-'+(error?.name||'failed'));
        }
        const bottomMinusTop=Object.fromEntries(probes.map(([label])=>[label,
            bands.bottom.samples[label][6].map((component,i)=>component-bands.top.samples[label][0][i])]));
        return {state:'measured',units:'8-bit Y, Cb, Cr sample codes',strideKind:'copyTo destination',
            ...metadata,bands,bottomMinusTopYCbCr:bottomMinusTop};
    }
    return {columns,frameMetadata,matchesFixtureRows,sample};
})()"""


INSTALL = """(async () => {
    const nativeYuv=__NATIVE_YUV__;
    const {default:ui}=await import('./noVNC/app/ui.js');
    const session=ui.rfb._ardHp, sink=session._sink;
    const source=sink._canvas;
    const width=source.width, height=source.height;
    const make=(w,h)=>Object.assign(document.createElement('canvas'),{width:w,height:h});
    const gray=(data,i)=>(data[i]+data[i+1]+data[i+2])/3;
    const readPixels=(image,x,y,w,h)=>{
        const scratch=make(w,h), ctx=scratch.getContext('2d',{willReadFrequently:true,colorSpace:'srgb'});
        ctx.drawImage(image,x,y,w,h,0,0,w,h);
        return ctx.getImageData(0,0,w,h).data;
    };
    const rowCode=(data,offset)=>{
        let grayCode=0;
        for(let bit=0;bit<12;bit++)if(gray(data,offset+(bit*16+7)*4)>147)grayCode|=1<<bit;
        let value=0;
        for(;grayCode;grayCode>>=1)value^=grayCode;
        return value;
    };
    const rail=(image,w,h)=>{
        const data=readPixels(image,w-216,0,192,h);
        return Array.from({length:h},(_,y)=>rowCode(data,y*192*4));
    };
    function frameSrgbBands(frame,w,visibleRows) {
        const probes=Object.entries(nativeYuv.columns(w));
        const left=Math.min(...probes.map(([,col])=>col));
        const span=Math.max(...probes.map(([,col])=>col))-left+1;
        return Object.fromEntries([['top',0],['bottom',visibleRows-7]].map(([side,y])=>{
            const pixels=readPixels(frame,left,y,span,7);
            return [side,Object.fromEntries(probes.map(([label,col])=>[label,Array.from({length:7},(_,row)=>{
                const offset=((row*span)+col-left)*4;
                return Array.from(pixels.subarray(offset,offset+3));
            })]))];
        }));
    }
    function fixtureMarker(image) {
        const data=readPixels(image,356,124,65,33);
        return [1,0,2,2,1,0].every((low,i)=>{
            const offset=4*(32*(i%3)+65*32*Math.floor(i/3));
            return [0,1,2].every(c=>c===low?data[offset+c]<90:data[offset+c]>165);
        });
    }
    const guard=()=>
        session===ui.rfb?._ardHp&&sink===session._sink&&session.state==='streaming'&&ui.rfb.viewOnly&&
        source.isConnected&&getComputedStyle(source).visibility==='visible'&&
        new URLSearchParams(location.search).get('deskClipboard')==='0'&&
        fixtureMarker(source);
    const phase=()=>{
        if (!guard()) return null;
        const data=readPixels(source,452,124,1,33);
        const top=gray(data,0), bottom=gray(data,32*4);
        if (top>200 && bottom<55) return 'moving';
        if (top<55 && bottom>200) return 'static';
        return null;
    };

    let raw={}, copies=[];
    let restore;
    function rawStart() {
        if (!guard()) throw Error('Synthetic frame guard not present');
        raw={}; copies=[];
        const collected=raw;
        let capture=null;
        const original=sink._paint;
        restore=()=>{sink._paint=original;restore=undefined;};
        sink._paint=function(frame){
            const stripe=this._stripeOf.get(frame.timestamp);
            const id=this._sourceOf.get(frame.timestamp);
            // Start a group at stripe zero, and use the same source capture
            // on both sides of every seam.
            if (Number.isInteger(stripe)&&Number.isFinite(id)&&(id===capture||(capture===null&&stripe===0))&&
                !collected[stripe]&&guard()) {
                const w=frame.displayWidth,h=frame.displayHeight,r=frame.visibleRect;
                const rows=rail(frame,w,h);
                const start=stripe*(this._stripeHeight??h), visibleRows=Math.min(h,height-start);
                if (!nativeYuv.matchesFixtureRows(rows,start,visibleRows)) {
                    return original.call(this,frame);
                }
                capture??=id;
                const entry=collected[stripe]={captureId:id,coded:[frame.codedWidth,frame.codedHeight],display:[w,h],
                    visibleRect:r?[r.x,r.y,r.width,r.height]:null,format:frame.format,
                    head:rows.slice(0,12),tail:rows.slice(-12),mid:rows[Math.floor(h/2)],
                    steps:rows.slice(1).reduce((count,y,i)=>count+(y===rows[i]+1),0),
                    frameConversionSRGB:frameSrgbBands(frame,w,visibleRows),
                    nativeYuv:{state:'pending',...nativeYuv.frameMetadata(frame)}};
                let clone;
                try {
                    clone=frame.clone();
                    copies.push(nativeYuv.sample(clone,width,start,visibleRows)
                        .then(result=>{entry.nativeYuv=result;}).finally(()=>clone.close()));
                } catch (_) {
                    clone?.close();
                    entry.nativeYuv={...entry.nativeYuv,state:'unavailable',reason:'native-frame-clone-failed'};
                }
                if(Object.keys(collected).length===session.video.stripes)restore?.();
            }
            return original.call(this,frame);
        };
    }

    function assembled(comparisonRows = []) {
        if (!guard()) throw Error('Synthetic frame guard not present');
        const rows=rail(source,width,height);
        const nonIdentity=rows.flatMap((from,y)=>from===y?[]:[[y,from]]);
        const placements=sink._stripeLayouts??sink._stripeGeometry??null;
        const stride=sink._stripeHeight??Math.ceil(height/4);
        const boundaries=[...new Set([...comparisonRows,...Array.from({length:3},(_,i)=>[(i+1)*stride,Math.floor((i+1)*height/4)]).flat()])]
            .filter(y=>y>10&&y+10<height).sort((a,b)=>a-b);
        return {stride,placements,incorrectRows:nonIdentity.length,firstIncorrect:nonIdentity.slice(0,18),
            lastIncorrect:nonIdentity.slice(-18),bottom:rows.slice(-12),nearBoundaries:boundaries.map(y=>{
                const pixels=readPixels(source,width-700,y-3,391,7);
                const column=x=>Array.from({length:7},(_,i)=>{
                    const offset=(i*391+x)*4;
                    return Array.from(pixels.subarray(offset,offset+3));
                });
                const colors=Array.from({length:4},(_,i)=>column(91+i*62));
                return {y,
                sourceRows:rows.slice(y-8,y+9),
                referenceGradient:[-3,-2,-1,0,1,2,3].map(d=>Math.round(51+153*(y+d+.5)/height)),
                gradient:column(0),
                colorGradient:column(390),
                verticalColors:Array.from({length:7},(_,i)=>colors.map(samples=>samples[i])),
                diagonal:[-3,-2,-1,0,1,2,3].map(d=>{
                    const row=rows[y+d], expected=Math.min(width-1200,1100)+Math.floor(row/2), start=expected-4;
                    const data=readPixels(source,start,y+d,9,1);
                    let index=0;
                    for(let i=1;i<9;i++)if(gray(data,i*4)>gray(data,index*4))index=i;
                    return [start+index,Math.round(gray(data,index*4))];
                })};}),
            stats:{decoder:sink.stats.decoder,stripeSizes:sink.stats.stripeSizes,decoded:sink.stats.decoded,
                   stripeSets:sink.stats.stripeSets,commits:sink.stats.commits,assembledPictures:session.stats.pictures,
                   lateStripes:sink.stats.lateStripes??null}};
    }
    function diagnostic() {
        const current=ui.rfb?._ardHp, age=value=>value===null||value===undefined?null:Math.round(performance.now()-value);
        return {sameSession:current===session,sameSink:current?._sink===sink,
            rfbConnected:!!ui.connected,encrypted:!!ui.rfb?._ardEncryptionEnabled,viewOnly:!!ui.rfb?.viewOnly,
            state:current?.state??null, reoffer:current?.reoffering()??null,recoveryCount:current?._recoveryAt?.length??null,
            codec:current?.video?.codec??null,stripes:current?.video?.stripes??null,
            codecFallback:current?.stats?.codecFallback??null,
            media:[current?.video?.width,current?.video?.height],lastMediaAgeMs:age(current?._lastMediaAt),
            lastPictureAgeMs:age(current?._lastPictureAt),lastVideoPacketAgeMs:age(current?._lastVideoPacketAt)};
    }
    window.qaSeams={guard,phase,fixtureMarker,diagnostic,rawStart,rawStop:async()=>{
        restore?.();
        await Promise.race([Promise.allSettled(copies),new Promise(resolve=>setTimeout(resolve,750))]);
        for (const value of Object.values(raw)) if (value.nativeYuv.state==='pending') {
            value.nativeYuv={...value.nativeYuv,state:'unavailable',reason:'native-copy-timed-out'};
        }
        return raw;
    },rawCount:()=>Object.keys(raw).length,assembled};
    const rect=source.getBoundingClientRect(), view=document.querySelector('#noVNC_container').getBoundingClientRect();
    const filters=[];
    for(let at=source;at;at=at.parentElement) {
        const style=getComputedStyle(at);
        if(style.filter!=='none')filters.push(style.filter);
    }
    return {media:[width,height],windowCss:[innerWidth,innerHeight],dpr:devicePixelRatio,
        overlayCss:[rect.left,rect.top,rect.width,rect.height],viewportCss:[view.left,view.top,view.width,view.height],
        canvasReadbackColorSpace:'srgb',cssFilters:filters,codec:session.video.codec,stripes:session.video.stripes};
})()""".replace('__NATIVE_YUV__', NATIVE_YUV)


def screenshot_srgb(image):
    profile = image.info.get('icc_profile')
    if profile:
        try:
            source = ImageCms.ImageCmsProfile(BytesIO(profile))
            converted = ImageCms.profileToProfile(image.convert('RGB'), source,
                                                   ImageCms.createProfile('sRGB'), outputMode='RGB')
        except (ImageCms.PyCMSError, OSError, ValueError):
            return None, {'state':'unavailable','reason':'invalid-or-unsupported-embedded-icc'}
        return converted, {'state':'normalized','source':'embedded-icc','target':'sRGB'}
    if image.info.get('srgb') in (0, 1, 2, 3):
        return image.convert('RGB'), {'state':'normalized','source':'PNG-sRGB','target':'sRGB'}
    return None, {'state':'unavailable','reason':'screenshot-has-no-declared-color-profile'}


def windows_seams(dev, fixture, state, rail):
    if not dev.js('qaSeams.guard()') or fixture.geometry()['onScreen'] != 1:
        raise RuntimeError('The synthetic window is not present for safe composition readback')
    w, h = state['media']
    origin_x, origin_y, overlay_w, overlay_h = state['overlayCss']
    sx, sy = overlay_w/w, overlay_h/h
    dpr = state['dpr']
    samples = []
    for boundary in rail['nearBoundaries']:
        middle = boundary['y']
        box, (x, y, width, height) = compositor_clip(origin_x+(w-719)*sx, origin_y+(middle-8)*sy,
                                                    origin_x+(w-24)*sx, origin_y+(middle+9)*sy, dpr)
        response = dev.call('Page.captureScreenshot', format='png', clip=box,
                            fromSurface=True, captureBeyondViewport=False)
        screenshot = Image.open(BytesIO(b64decode(response['data'], validate=True)))
        if screenshot.size != (width, height):
            raise RuntimeError('The seam screenshot dimensions did not match the requested compositor pixels')
        bitmap, color_management = screenshot_srgb(screenshot)
        image = (bitmap if bitmap is not None else screenshot).convert('L')
        xs = [floor((origin_x+(w-216+bit*16+7.5)*sx)*dpr-x) for bit in range(12)]
        rows = []
        for y_px in range(image.height):
            row = sum((image.getpixel((x_px,y_px)) > 147) << bit for bit,x_px in enumerate(xs))
            source_row = 0
            while row:
                source_row ^= row
                row >>= 1
            ideal = floor((y+y_px+.5-origin_y*dpr)/(sy*dpr))
            rows.append([ideal,source_row])
        seam_pixel = round((origin_y+middle*sy)*dpr-y)
        row_error = max(abs(expected-actual) for expected,actual in rows)
        luminance_steps = None
        authenticated = row_error <= max(3, ceil(1/(sy*dpr)))
        if bitmap is not None and authenticated:
            luminance_steps = {}
            positions = {'neutralGradient':w-700, 'smoothColorGradient':w-310}
            positions.update({f'color{i}':w-640+i*62+31 for i in range(4)})
            for label,source_x in positions.items():
                pixel_x = floor((origin_x+(source_x+.5)*sx)*dpr-x)
                if 0 <= pixel_x < bitmap.width and 3 <= seam_pixel < bitmap.height-3:
                    pix = [bitmap.getpixel((pixel_x,row_y)) for row_y in range(seam_pixel-3,seam_pixel+4)]
                    luminance_steps[label] = color_step(pix)
        samples.append({'seamAtBackingRow':middle,'clipPhysical':[image.width,image.height],
                        'projectedAndDecodedSourceRows':rows if authenticated else None,
                        'maxBackingRowError':row_error,'screenshotColor':color_management,
                        'windowColorStepsSRGB':luminance_steps})
    if not dev.js('qaSeams.guard()') or fixture.geometry()['onScreen'] != 1:
        raise RuntimeError('The fixture changed during the composition readback')
    view = state['viewportCss']
    gaps = [origin_x-view[0],origin_y-view[1],view[0]+view[2]-origin_x-overlay_w,view[1]+view[3]-origin_y-overlay_h]
    return {'seams':samples,'mediaCssMargins':[round(value,2) for value in gaps],
            'windowsPhysicalPixelsPerBackingPixel':[round(f*state['dpr'],4) for f in (sx,sy)]}


def small_text(dev, fixture, state, source):
    nonce, region, raw = fixture.text_reference()
    source_glyphs = bytes(255-b for b in reference_crop(nonce,region,raw))
    probe = Path(__file__).with_name('small_text_probe.js').read_text(encoding='utf-8')
    dev.js(f'({probe})()')
    request = json.dumps(dict(nonce=nonce, region=region, capture=True, frameSize=state['media']))
    sampled = wait_for(lambda:dev.js(f'qaReadSmallText({request})'), 6,
                       'The authenticated dark text region was not visible')
    glyphs = bytes(255-b for b in b64decode(sampled.pop('grayPixels'),validate=True))
    decoded = metrics(source_glyphs, glyphs, 255-sampled['whitePatch'], 255-sampled['blackPatch'])
    composed = composite_text(dev, fixture, nonce, region, raw, state['media'], dark=True,
                              normalize_image=screenshot_srgb)
    for point,item in zip(FONT_SIZES,decoded):
        item.pop('fontPx')
        item['macLogicalPoints'] = point
        item['sourceBackingPixels'] = round(point*source['backingScale'],3)
    for item in composed.get('fontMetrics', []):
        item['windowsPhysicalPixels'] = round(item['macLogicalPoints']*source['backingScale']*
                                              composed['windowPixelsPerMacBackingPixel'][0],3)
    return {'source':'AppKit CoreText Menlo raster with 9/11/13/15 pt white glyphs on black, two random guard strips',
            'decoded':decoded,'windowsComposed':composed,'pixelSamplesPersisted':False}


def color_step(rgb):
    def levels(rgb):
        red, green, blue = rgb
        y = .2126*red + .7152*green + .0722*blue
        return y, (blue-y)/(2*(1-.0722)), (red-y)/(2*(1-.2126))

    deltas = [[round(abs(a-b),2) for a,b in zip(levels(p),levels(q))] for p,q in zip(rgb,rgb[1:])]
    return {'deltaYCbCr':deltas[2], 'maximumAdjacentDeltaYCbCr':[max(d[i] for d in deltas[:2]+deltas[3:])
            for i in range(3)], 'rgbBefore':rgb[2], 'rgbAfter':rgb[3]}


def boundary_steps(measured):
    result = []
    for seam in measured['nearBoundaries']:
        step = {'backingRow':seam['y'],'atEncodedBoundary':seam['y'] % measured['stride'] == 0,
                'neutralGradient':color_step(seam['gradient']),
                'constantColors':[color_step(rgb) for rgb in zip(*seam['verticalColors'])],
                'diagonalXBeforeAndAfter':[seam['diagonal'][i][0] for i in (2,3)]}
        if 'colorGradient' in seam:
            step['smoothColorGradient'] = color_step(seam['colorGradient'])
        result.append(step)
    return result


def native_boundaries(frames):
    """Adjacent native YUV code steps, only for like metadata within one capture."""
    frames = {int(stripe): item for stripe,item in frames.items()}
    edges = []
    for stripe, item in sorted(frames.items()):
        following = frames.get(stripe+1)
        if following is None:
            continue
        before, after = item['nativeYuv'], following['nativeYuv']
        if before['state'] != 'measured' or after['state'] != 'measured':
            edges.append({'stripes':[stripe,stripe+1],'state':'unavailable','reason':'native-samples-unavailable'})
            continue
        tail, head = before['bands']['bottom'], after['bands']['top']
        if (item['captureId'] != following['captureId'] or before['colorSpace'] != after['colorSpace'] or
                tail['copiedSourceRows'][1]+1 != head['copiedSourceRows'][0]):
            edges.append({'stripes':[stripe,stripe+1],'state':'unavailable','reason':'incomparable-capture-or-raster'})
            continue
        edges.append({'stripes':[stripe,stripe+1],'state':'measured','seamAtBackingRow':head['copiedSourceRows'][0],
                      'deltaYCbCr':{label:[b-a for a,b in zip(values[-1],head['samples'][label][0])]
                                    for label,values in tail['samples'].items()}})
    return edges


def raw_frames(dev, stripes, *, motion=None):
    if motion:
        motion()
    dev.js('qaSeams.rawStart()')
    try:
        wait_for(lambda: dev.js('qaSeams.rawCount()') == stripes, 4 if motion else 1,
                 'The seam fixture did not emit a complete raw video capture')
    except RuntimeError:
        if motion:
            raise
    finally:
        frames = dev.js('qaSeams.rawStop()')
    return {'state':'complete' if len(frames)==stripes else 'incomplete-capture',
            'frames':frames,'nativeYuvBoundaries':native_boundaries(frames)}


def check_pointer(executable, density):
    with viewer('highperf', density, control=True, mute_audio=True, executable=executable) as (dev, pid):
        wait_for(lambda: snapshot(dev)['streaming'], 25, 'The pointer session did not stream')
        hwnd = window_handle(pid).value
        win32gui.ShowWindow(hwnd, 3)
        time.sleep(2)
        state = snapshot(dev)
        size = state['media']
        with mac_native_fixture(lifetime=25, workload='scale-probe', dev=dev) as fixture:
            geometry = fixture.scale_screen()
            if size != [int(value*geometry['backingScale']) for value in geometry['logicalPoints']]:
                raise RuntimeError('The guarded pointer target did not match the media extent')
            dev.js(INPUT)
            wait_for(lambda: fixture.text_focus() and dev.js('scaleFixtureClick()===0'), 8,
                     'The synthetic input window was not focused and visible')
            clicks = []
            for n, fraction in enumerate((.28,.73), 1):
                if not fixture.text_focus() or dev.js('scaleFixtureClick()') != n-1:
                    raise RuntimeError('Focus or video guard changed; no click sent')
                point = [round(size[0]*fraction), round(size[1]*.48)]
                css = nominal_point(dev, size, point, True)
                mapping = dev.js("(async()=>{const {default:ui}=await import('./noVNC/app/ui.js');const r=ui.rfb;"+
                                 f"const pt=r._pointerOffset({css[0]},{css[1]});"+
                                 "return {wire:r._pointerPosition(pt.x,pt.y),framebuffer:[r._fbWidth,r._fbHeight],"+
                                 "displayScale:r._display.scale,viewport:r._display._viewportLoc,"+
                                 "backing:r._ardHpPointerBacking??null}})()")
                click(dev, css)
                wait_for(lambda: dev.js(f'scaleFixtureClick()==={n}'), 3, 'No guarded click video echo')
                got = fixture.input_state()
                actual = [got['x'],got['y']]
                clicks.append({'requested':point,'received':actual,'clientPointerMapping':mapping,
                               'maxErrorPixels':max(abs(a-b) for a,b in zip(point,actual))})
            gestures = gesture_echo(dev, fixture, size)
            return {'sha256':studio_release_hash(executable),'density':density,'windowMode':'maximized',
                    'nativeDpi':c.windll.user32.GetDpiForWindow(hwnd),'source':geometry,
                    'viewport':state['viewport'],'media':size,'clicks':clicks,'gestures':gestures,
                    'pass':all(x['maxErrorPixels']<=3 for x in [*clicks,*gestures.values()])}


def run(executable, density, window_mode, idle=0):
    with viewer('highperf', density, executable=executable) as (dev, pid):
        ready = lambda: snapshot(dev)['streaming']
        wait_for(ready, 25, 'The initial test session did not stream')
        hwnd = window_handle(pid).value
        if window_mode == 'maximized':
            win32gui.ShowWindow(hwnd, 3)
        elif window_mode == 'fullscreen':
            dev.js("window.ipc.postMessage('fullscreen')")
        else:
            width, height = map(int, window_mode.split('x'))
            win32gui.SetWindowPos(hwnd, 0, 0, 0, width, height, 0x14)
            time.sleep(.2)
            _, _, client_width, client_height = win32gui.GetClientRect(hwnd)
            left, top, right, bottom = win32gui.GetWindowRect(hwnd)
            win32gui.SetWindowPos(hwnd, 0, 0, 0, right-left+width-client_width,
                                  bottom-top+height-client_height, 0x16)
        wait_for(ready, 25, 'The resized test session did not stream')
        time.sleep(2)
        with mac_native_fixture(lifetime=55+2*idle, workload='seam-probe', dev=dev) as fixture:
            source = fixture.scale_screen()
            geometry = fixture.geometry()
            _, _, w, h = win32gui.GetClientRect(hwnd)
            state = dev.js(INSTALL)
            assert state['media'] == [int(value*source['backingScale']) for value in source['logicalPoints']]
            wait_for(lambda: dev.js('qaSeams.guard()'), 8, 'The synthetic seam fixture was not visible')
            source_static = fixture.sample()
            static = dev.js('qaSeams.assembled()')
            native_static = raw_frames(dev, state['stripes'])
            def text_sample():
                try:
                    return small_text(dev, fixture, state, source)
                except RuntimeError as error:
                    return {'probeError':str(error)}

            text_initial = text_sample()
            idle_read = None
            source_idle = None
            native_idle = None
            if idle:
                time.sleep(idle)
                idle_read = dev.js('qaSeams.assembled()')
                source_idle = fixture.sample()
                native_idle = raw_frames(dev, state['stripes'])
            composite = windows_seams(dev, fixture, state, idle_read or static)
            composite['capturePhase'] = 'staticAfterIdle' if idle_read else 'static'
            text = text_sample() if idle else text_initial
            native_moving = raw_frames(dev, state['stripes'], motion=lambda: fixture.seam_motion(True))
            moving = dev.js('qaSeams.assembled()')
            fixture.seam_motion(False)
            time.sleep(.5)
            static_again = dev.js('qaSeams.assembled()')
            idle_after_motion = None
            if idle:
                time.sleep(idle)
                idle_after_motion = dev.js('qaSeams.assembled()')
            return {'sha256':studio_release_hash(executable),'density':density,'windowMode':window_mode,
                    'nativeDpi':c.windll.user32.GetDpiForWindow(hwnd),'clientPixels':[w,h],
                    'windowMaximized':bool(c.windll.user32.IsZoomed(hwnd)),
                    'source':source,'geometry':geometry,'isolationAudit':fixture.audit,
                    'viewer':state,'static':static,'staticAfterIdleSeconds':idle,
                    'staticAfterIdle':idle_read,'rawVideoFrames':native_moving['frames'],'moving':moving,'staticAfterMotion':static_again,
                    'nativeYuvStatic':native_static,'nativeYuvIdle':native_idle,
                    'nativeYuvMovingBoundaries':native_moving['nativeYuvBoundaries'],
                    'staticAfterMotionIdle':idle_after_motion,
                    'windowsComposed':composite,'darkText':text,'darkTextInitial':text_initial,
                    'sourceStaticCounter':source_static,'sourceIdleCounter':source_idle,
                    'boundaryColorSteps':{name:boundary_steps(sample) for name,sample in (
                        ('static',static),('idle',idle_read),('moving',moving),('staticAfterMotion',static_again),
                        ('staticAfterMotionIdle',idle_after_motion)) if sample}}


def idle_diagnostic(executable, report, passive_front=False):
    result = {'sha256':studio_release_hash(executable),'passive':True,'stage':'connect','samples':{}}
    def checkpoint():
        report.write_text(json.dumps(result,indent=2)+'\n',encoding='utf-8')

    checkpoint()
    try:
        with viewer('highperf','auto',mute_audio=True,executable=executable) as (dev,pid):
            wait_for(lambda:snapshot(dev)['streaming'],18,'The isolated viewer did not stream')
            win32gui.ShowWindow(window_handle(pid).value,3)
            time.sleep(2)
            result['stage'] = 'isolated-fixture'
            checkpoint()
            with mac_native_fixture(lifetime=32,workload='seam-probe',dev=dev,passive_front=passive_front) as fixture:
                result.update(isolationAudit=fixture.audit,geometry=fixture.geometry(),source=fixture.scale_screen())
                state=dev.js(INSTALL)
                result['viewer']=state
                expected=[int(point*result['source']['backingScale']) for point in result['source']['logicalPoints']]
                if state['media']!=expected:
                    raise RuntimeError('The negotiated media did not match the isolated source extent')
                checkpoint()
                wait_for(lambda:dev.js('qaSeams.phase()')=='static',6,'The isolated static pattern did not appear')
                result['sampleBeforeMotion']=dev.js('qaSeams.assembled()')
                checkpoint()
                try:
                    result['nativeMoving']=raw_frames(dev,state['stripes'],motion=lambda:fixture.seam_motion(True))
                    wait_for(lambda:dev.js('qaSeams.phase()')=='moving',3,'No moving-phase marker was received')
                    result['samples']['moving']=dev.js('qaSeams.assembled()')
                    checkpoint()
                finally:
                    fixture.seam_motion(False)
                for delay, phase in ((.4,'restInitial'),(10,'restAfterTenSeconds')):
                    time.sleep(delay)
                    diagnostic=dev.js('qaSeams.diagnostic()')
                    result[phase]={'video':diagnostic,'geometry':fixture.geometry(),'source':fixture.sample()}
                    checkpoint()
                    if not dev.js('qaSeams.guard()'):
                        if (not diagnostic['sameSession'] or not diagnostic['encrypted'] or not diagnostic['viewOnly'] or
                                diagnostic['state']!='streaming' or diagnostic['media']!=expected or
                                fixture_display_id(dev)!=fixture.audit['targetDisplay']):
                            raise RuntimeError('The fixture guard rejected the current stream')
                        state=dev.js(INSTALL)
                        wait_for(lambda:dev.js('qaSeams.guard()'),3,'The verified fixture pattern was absent after rebind')
                        result[phase]['rebound']=True
                    wait_for(lambda:dev.js('qaSeams.phase()')=='static',3,'No static-phase marker was received')
                    result[phase]['receivedPhase']='static'
                    result[phase]['confirmedSource']=fixture.sample()
                    if phase=='restAfterTenSeconds' and (result[phase]['confirmedSource']['nominalTicks'] !=
                            result['restInitial']['confirmedSource']['nominalTicks']):
                        raise RuntimeError('The Mac test pattern advanced during the static interval')
                    assembled=dev.js('qaSeams.assembled()')
                    result['samples'][phase]=assembled
                    result[phase]['boundaryColorSteps']=boundary_steps(assembled)
                    checkpoint()
                    if delay==10:
                        result['nativeStatic']=raw_frames(dev,state['stripes'])
                        result['windowsComposed']=windows_seams(dev,fixture,state,assembled)
                result['stage']='completed'
    except RuntimeError as error:
        result['probeError']=str(error)
    checkpoint()
    return result


def main():
    c.windll.user32.SetProcessDpiAwarenessContext(c.c_void_p(-4))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--density', choices=['auto', 'physical', '4k'], required=True)
    parser.add_argument('--window', choices=['maximized', '3835x2034', 'fullscreen'], default='maximized')
    parser.add_argument('--idle', type=int, default=0, choices=[0,10])
    parser.add_argument('--pointer', action='store_true', help='Check input on a disposable maximized display')
    parser.add_argument('--idle-diagnostic', action='store_true', help='Checkpoint passive max-window observations')
    parser.add_argument('--passive-front', action='store_true', help='Order a fully verified passive panel in its normal level')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    if args.idle_diagnostic:
        report=idle_diagnostic(args.exe,args.report,args.passive_front)
        print(json.dumps({'stage':report['stage'],'probeError':report.get('probeError'),'samples':list(report['samples'])}))
        if report['stage']!='completed':
            parser.exit(1,'The stationary virtual display could not be verified.\n')
        return
    report = (check_pointer(args.exe,args.density) if args.pointer else
              run(args.exe,args.density,args.window,args.idle))
    args.report.write_text(json.dumps(report, indent=2)+'\n', encoding='utf-8')
    if args.pointer:
        print(json.dumps(report))
        if not report['pass']:
            parser.exit(1, 'Guarded input did not match the source coordinates.\n')
    else:
        print(json.dumps({k:report[k] for k in ('sha256','density','windowMode','clientPixels','viewer')}))
        print('incorrect rows: static', report['static']['incorrectRows'], 'moving', report['moving']['incorrectRows'])


if __name__ == '__main__':
    main()
