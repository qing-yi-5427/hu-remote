"""Offline checks for the guarded video's native plane and PNG diagnostics."""

from base64 import b64encode
from io import BytesIO
import json
from math import floor
import subprocess
from types import SimpleNamespace
import unittest

from PIL import Image, ImageCms, ImageDraw, ImageFont, PngImagePlugin

from hp_quality_offer import require_media, require_text
from hp_seams import INSTALL, NATIVE_YUV, native_boundaries, screenshot_srgb
from studio_scale import composite_text


class CompositorTextTests(unittest.TestCase):
    def test_fractional_css_clip_preserves_sharp_150_percent_raster(self):
        width, height = 592, 336
        nonce = 'c2aa516bf909a13b'
        image = Image.new('L', (width, height), 255)
        draw = ImageDraw.Draw(image)
        draw.rectangle((12, 24, 443, 311), fill=0)
        for band, size in enumerate((18, 22, 26, 30)):
            font = ImageFont.load_default(size=size)
            draw.text((18, 27+band*72), 'WxqGl 135 lI0 clean edges //', font=font, fill=255)
        for row, y in enumerate((8, height-16)):
            draw.rectangle((8, y, 15, y+7), fill=0)
            for bit in range(64):
                if ((int(nonce, 16) >> (63-bit)) & 1) ^ row:
                    draw.rectangle((40+8*bit, y, 47+8*bit, y+7), fill=0)

        def capture(method, *, clip, **_):
            self.assertEqual(method, 'Page.captureScreenshot')
            # WebView2 rounds origin and dimensions independently in the
            # physical raster. The test image itself is presented 1:1.
            x, y, w, h = [floor(clip[key]*1.5+.5) for key in ('x','y','width','height')]
            rect = (x-640, y-322, x-640+w, y-322+h)
            with BytesIO() as png:
                image.crop(rect).save(png, format='PNG')
                return {'data':b64encode(png.getvalue()).decode()}

        dev = SimpleNamespace(js=lambda _: [0, 1.3333333730697632, 2560, 1400, 2560, 1440, 1.5],
                              call=capture)
        fixture = SimpleNamespace(text_focus=lambda: True)
        raw = b64encode(image.tobytes()).decode()
        result = composite_text(dev, fixture, nonce, [640, 320, width, height], raw, [3840, 2100], dark=True)
        self.assertEqual(result['windowPixelsPerMacBackingPixel'], [1, 1])
        self.assertEqual(result['alignmentInWindowPixels'], [0, 0])
        self.assertEqual([band['strokeF1'] for band in result['fontMetrics']], [1]*4)
        shape = composite_text(dev, fixture, nonce, [640, 320, width, height], raw, [3840, 2100], dark=True,
                               normalize_image=screenshot_srgb)
        self.assertTrue(shape['glyphShapeOnly'])
        self.assertEqual(shape['screenshotColor']['state'], 'unavailable')
        for band in shape['fontMetrics']:
            self.assertEqual(set(band), {'macLogicalPoints', 'referenceStrokePixels', 'strokeRecall', 'strokeF1'})
            self.assertEqual(band['strokeF1'], 1)

    def test_auto_fallback_fails_comparison_and_retains_both_samples(self):
        def sample(codec, stripes, fallback=None):
            return {'viewer': {'codec': codec, 'stripes': stripes},
                    'sessionAfterSample': {'codec': codec, 'stripes': stripes,
                                           'sameSink': True, 'codecFallback': fallback}}

        reason = {'from': 'hevc', 'to': 'h264', 'reason': 'media-stopped'}
        report = {'immediate': sample('hevc', 4), 'afterTenSeconds': sample('h264', 1, reason)}
        with self.assertRaisesRegex(RuntimeError, 'Expected hevc/4 in afterTenSeconds'):
            require_media(report, ('immediate', 'afterTenSeconds'), 'hevc', 4)
        self.assertEqual(report['immediate']['viewer']['codec'], 'hevc')
        self.assertEqual(report['afterTenSeconds']['viewer']['codec'], 'h264')
        self.assertEqual(report['mediaMismatch']['afterTenSeconds']['codecFallback'], reason)
        require_media(report, ('afterTenSeconds',), 'h264', 1)

    def test_requested_text_measurement_fails_with_partial_evidence(self):
        shape = {'glyphShapeOnly': True, 'fontMetrics': [{'strokeF1': .99}]}
        report = {'immediate': {'text': {'decoded': [{'strokeF1': 1.0}], 'windowsComposed': shape}},
                  'afterTenSeconds': {'textError': 'Missing guard'}}
        with self.assertRaisesRegex(RuntimeError, 'requested text in afterTenSeconds'):
            require_text(report, ('immediate', 'afterTenSeconds'))
        self.assertEqual(report['textUnavailable'], {'afterTenSeconds': 'Missing guard'})
        self.assertEqual(report['immediate']['text']['windowsComposed'], shape)


class NativeColorProbeTests(unittest.TestCase):
    def test_probe_parses_and_rejects_mismatched_fixture_rows(self):
        probe = """
import {equal} from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {Script} from 'node:vm';
const {source, helper}=JSON.parse(readFileSync(0,'utf8'));
new Script(source);
const yuv=new Script(helper).runInNewContext();
const rows=Array.from({length:528},(_,row)=>1056+row);
equal(yuv.matchesFixtureRows(rows,1056,528),true);
equal(yuv.matchesFixtureRows(rows,528,528),false);
rows[264]=0;
equal(yuv.matchesFixtureRows(rows,1056,528),false);
"""
        subprocess.run(['node', '--input-type=module', '--eval', probe],
                       input=json.dumps({'source': INSTALL, 'helper': NATIVE_YUV}), text=True, check=True)

    def test_phase_marker_and_seam_columns_on_the_active_canvas(self):
        probe = """
import {deepStrictEqual, equal} from 'node:assert/strict';
import {readFileSync} from 'node:fs';
const code=JSON.parse(readFileSync(0,'utf8')).replace("await import('./noVNC/app/ui.js')", "({default:testUi})");
const width=3840,height=2100, rect={left:0,top:0,width,height};
const source={width,height,isConnected:true,getBoundingClientRect:()=>rect};
const sink={_canvas:source,_stripeHeight:528,stats:{}};
const session={_sink:sink,state:'streaming',stats:{},video:{stripes:4}};
const testUi={rfb:{_ardHp:session,viewOnly:true}};
let mode='static';
function pixel(x,y) {
    if(y===124 || y===156){
        const col=(x-356)/32, row=(y-124)/32;
        if(Number.isInteger(col)&&col>=0&&col<3){
            const low=[1,0,2,2,1,0][row*3+col];
            return [0,1,2].map(c=>c===low?12:240);
        }
        if(x===452) return Array(3).fill(mode==='unknown'?128:((mode==='moving')===(row===0)?240:12));
    }
    return [x%251,y%251,(x+y)%251];
}
globalThis.window=globalThis;
Object.assign(globalThis,{innerWidth:width,innerHeight:height,devicePixelRatio:1,location:{search:'?deskClipboard=0'},
    getComputedStyle:()=>({filter:'none',visibility:'visible'}),document:{
        querySelector:selector=>selector==='#noVNC_container'?source:null,
        createElement:()=>({getContext:()=>{let x,y;return {drawImage:(_,sx,sy)=>{x=sx;y=sy;},
            getImageData:(_,__,w,h)=>({data:Uint8Array.from({length:w*h*4},(_,i)=>
                i%4===3?255:pixel(x+((i>>2)%w),y+Math.floor((i>>2)/w))[i%4])})};}})
    }});
await eval(code);
for(const test of ['moving','static','unknown']){
    mode=test; equal(qaSeams.phase(),mode==='unknown'?null:mode);
}
const edge=qaSeams.assembled().nearBoundaries.find(({y})=>y===528);
for(let i=0;i<7;i++){
    const y=edge.y+i-3;
    deepStrictEqual(edge.gradient[i],pixel(width-700,y));
    deepStrictEqual(edge.colorGradient[i],pixel(width-310,y));
    deepStrictEqual(edge.verticalColors[i],Array.from({length:4},(_,c)=>pixel(width-609+c*62,y)));
}
source.isConnected=false;
equal(qaSeams.phase(),null);
"""
        subprocess.run(['node', '--input-type=module', '--eval', probe],
                       input=json.dumps(INSTALL), text=True, check=True)

    def test_cropped_padded_i420_and_nv12_video_frames(self):
        test = """
import {deepStrictEqual, equal, ok} from 'node:assert/strict';
const yuv=__HELPER__;
const luma=(x,y)=>(3*x+7*y)%256;
const cb=(x,y)=>50+x%40+y;
const cr=(x,y)=>160-x%30-y;

for (const format of ['I420','NV12']) {
    const width=800, visible={x:8,y:4,width,height:22};
    const layout=rect=>{
        const y={offset:13,stride:rect.width+18};
        const uv={offset:y.offset+y.stride*rect.height+5,stride:(format==='NV12'?rect.width:rect.width/2)+12};
        return format==='NV12'?[y,uv]:[y,uv,{offset:uv.offset+uv.stride*rect.height/2+7,stride:uv.stride+4}];
    };
    let copies=0;
    const frame={format,codedWidth:816,codedHeight:32,codedRect:{x:0,y:0,width:816,height:32},
        visibleRect:visible,displayWidth:width,displayHeight:visible.height,
        colorSpace:{primaries:'bt709',transfer:'bt709',matrix:'bt709',fullRange:false},
        allocationSize({rect}) { const plane=layout(rect).at(-1); return plane.offset+plane.stride*rect.height/2; },
        async copyTo(bytes,{rect,...options}) {
            equal(options.format,undefined);
            ok(rect.x%2===0 && rect.y%2===0 && rect.width%2===0 && rect.height%2===0);
            const [y,u,v]=layout(rect);
            bytes.fill(233);
            for(let row=0;row<rect.height;row++)for(let col=0;col<rect.width;col++) {
                bytes[y.offset+row*y.stride+col]=luma(rect.x+col,rect.y+row);
            }
            for(let row=0;row<rect.height/2;row++)for(let col=0;col<rect.width/2;col++) {
                const x=rect.x/2+col, y=rect.y/2+row;
                const at=u.offset+row*u.stride+(format==='NV12'?2*col:col);
                bytes[at]=cb(x,y);
                bytes[format==='NV12'?at+1:v.offset+row*v.stride+col]=cr(x,y);
            }
            copies++;
            return layout(rect);
        }};
    const result=await yuv.sample(frame,width,544,20);
    equal(copies,2);
    equal(result.state,'measured');
    equal(result.format,format);
    equal(result.colorSpace.fullRange,false);
    deepStrictEqual(result.codedRect,[0,0,816,32]);
    deepStrictEqual(result.visibleRect,[8,4,800,22]);
    deepStrictEqual(result.bands.top.copiedSourceRows,[544,550]);
    deepStrictEqual(result.bands.bottom.copiedSourceRows,[557,563]);
    for (const [label,col] of Object.entries(yuv.columns(width))) {
        const x=visible.x+col;
        const expected=(y)=>[luma(x,y),cb(Math.floor(x/2),Math.floor(y/2)),cr(Math.floor(x/2),Math.floor(y/2))];
        deepStrictEqual(result.bands.top.samples[label][0],expected(4));
        deepStrictEqual(result.bands.bottom.samples[label][6],expected(23));
    }
    const opaque=await yuv.sample({...frame,format:null},width,544,20);
    equal(opaque.reason,'native-format-unavailable');
    equal(copies,2);
}
""".replace('__HELPER__', NATIVE_YUV)
        subprocess.run(['node', '--input-type=module', '-'], input=test, text=True, check=True)

    def test_native_boundary_requires_comparable_source_metadata(self):
        def item(capture, start, end, value, matrix='bt709'):
            return {'captureId': capture, 'nativeYuv': {
                'state':'measured','colorSpace':{'matrix':matrix}, 'bands': {
                    'top':{'copiedSourceRows':[start,start+6],'samples':{'color0':[value]}},
                    'bottom':{'copiedSourceRows':[end-6,end],'samples':{'color0':[value]}},
                },
            }}

        first = item(8, 0, 527, [37, 164, 81])
        same_capture = item(8, 528, 1055, [38, 159, 83])
        incompatible = item(8, 1056, 1583, [38, 159, 83], matrix='bt470bg')
        records = native_boundaries({'0':first, '1':same_capture, '2':incompatible})
        self.assertEqual(records[0]['deltaYCbCr'], {'color0':[1,-5,2]})
        self.assertEqual(records[1]['state'], 'unavailable')


class ScreenshotColorTests(unittest.TestCase):
    def test_known_png_srgb_and_embedded_profile(self):
        image = Image.new('RGB', (3, 2), (43, 91, 204))
        srgb = ImageCms.ImageCmsProfile(ImageCms.createProfile('sRGB')).tobytes()
        metadata = PngImagePlugin.PngInfo()
        metadata.add(b'sRGB', b'\x00')
        for options, source in [({'icc_profile':srgb}, 'embedded-icc'), ({'pnginfo':metadata}, 'PNG-sRGB')]:
            with self.subTest(source=source):
                buffer = BytesIO()
                image.save(buffer, 'PNG', **options)
                result, report = screenshot_srgb(Image.open(BytesIO(buffer.getvalue())))
                self.assertEqual(report['source'], source)
                self.assertEqual(result.getpixel((0,0)), (43, 91, 204))

    def test_unknown_or_broken_profile_never_yields_cross_layer_rgb(self):
        image = Image.new('RGB', (3, 2))
        result, report = screenshot_srgb(image)
        self.assertIsNone(result)
        self.assertEqual(report['state'], 'unavailable')
        image.info['icc_profile'] = b'invalid'
        result, report = screenshot_srgb(image)
        self.assertIsNone(result)
        self.assertEqual(report['reason'], 'invalid-or-unsupported-embedded-icc')


if __name__ == '__main__':
    unittest.main()
