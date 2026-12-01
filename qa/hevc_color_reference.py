"""Compare only source-ID-matched synthetic captures to software-decoded HEVC."""

import math
from statistics import median
import struct
import subprocess


# D65 Display P3 to linear Rec.709/sRGB.
P3_TO_SCRGB = ((1.22494018, -.22494018, 0), (-.04205695, 1.04205695, 0),
               (-.01963755, -.07863605, 1.09827360))
LUMA = (.2126, .7152, .0722)
P3 = {'color_primaries':'smpte432', 'color_transfer':'iec61966-2-1', 'color_space':'bt709',
      'color_range':'pc', 'pix_fmt':'yuv444p'}
# The earlier synthetic QA ceiling remains an additional limit.
PREVIOUS_FP16_DIFFERENCE_CEILING = .08


def p3_from_yuv(pixel):
    y, cb, cr = pixel
    y, cb, cr = y/255, (cb-128)/255, (cr-128)/255
    kr, kg, kb = LUMA
    red, blue = y + 2*(1-kr)*cr, y + 2*(1-kb)*cb
    return red, (y-kr*red-kb*blue)/kg, blue


def srgb_linear(value):
    magnitude = abs(value)
    decoded = magnitude/12.92 if magnitude <= .04045 else ((magnitude+.055)/1.055)**2.4
    return math.copysign(decoded, value)


def srgb_encoded(value):
    value = min(1.0, max(value, 0.0))
    return value*12.92 if value <= .0031308 else 1.055*value**(1/2.4)-.055


def unorm8(encoded):
    return math.floor(min(1.0, max(encoded, 0.0))*255+.5)/255


def dot(coefficients, values):
    return sum(c*v for c,v in zip(coefficients, values, strict=True))


def reference_rgb(pixel, target):
    """Predict relative linear scRGB at 1.0 nominal white, before WGC FP16 rounding."""
    p3 = p3_from_yuv(pixel)
    if target in ('webgl-p3', 'native-fp16-bounded'):
        p3 = tuple(unorm8(v) if target == 'webgl-p3' else min(1, max(v, 0)) for v in p3)
    linear = tuple(srgb_linear(v) for v in p3)
    rgb = tuple(dot(row, linear) for row in P3_TO_SCRGB)
    if target == 'srgb-unorm8':
        rgb = tuple(srgb_linear(unorm8(srgb_encoded(v))) for v in rgb)
    return rgb


def source_profiles(clip, ids):
    dons = [4*source+stripe for source in ids for stripe in range(4)]
    # The synthetic stream disables B frames. Validate the software-decoded
    # picture's own embedded DON anyway before using it as a counterpart.
    select = "+".join(f'eq(n,{don})' for don in dons)
    graph = f"[0:v]select='{select}',split[markers][colors];" +            "[markers]crop=432:1:0:42[gray];[colors]crop=16:1:516:84,pad=432:1:0:0[comb];" +            "[gray][comb]vstack=inputs=2[roi]"
    cmd = ['ffmpeg','-hide_banner','-nostdin','-loglevel','error','-threads','2','-c:v','hevc','-i',str(clip),
           '-filter_complex_threads','1','-filter_complex',graph,'-map','[roi]','-fps_mode','passthrough',
           '-threads','1','-pix_fmt','yuv444p','-f','rawvideo','pipe:1']
    result = subprocess.run(cmd, capture_output=True, timeout=30, check=True)
    profiles = {}
    plane_length = 432*2
    frame_length = 3*plane_length
    if len(result.stdout) != len(dons)*frame_length:
        raise RuntimeError('Unexpected count of software-decoded synthetic ROIs')
    for i, don in enumerate(dons):
        frame = memoryview(result.stdout)[i*frame_length:(i+1)*frame_length]
        word = sum((frame[20+32*bit] > 128) << bit for bit in range(13))
        if word != don:
            raise RuntimeError('Software decoder DON marker did not match the selected source ID')
        def yuv(offset):
            return tuple(frame[offset+p*plane_length] for p in range(3))
        profiles[don] = {'black':yuv(4),
                         'white':yuv(20+32*((don & -don).bit_length()-1)) if don else None,
                         'comb':[yuv(432+x) for x in range(16)]}
    return profiles


def matched_sources(first, second):
    by_source = [case.get('window', {}).get('syntheticColorsBySourceId', {}) for case in (first, second)]
    return {int(key):(by_source[0][key], by_source[1][key]) for key in
            sorted(by_source[0].keys() & by_source[1].keys(), key=int)}


def distribution(values):
    ordered = sorted(values)
    if not ordered or not all(math.isfinite(v) for v in ordered):
        raise RuntimeError('No finite color errors available')
    return {'samples':len(ordered), 'p50':median(ordered),
            'p95':ordered[math.ceil(len(ordered)*.95)-1], 'max':ordered[-1]}


def fp16(value):
    return struct.unpack('<e', struct.pack('<e', value))[0]


def fp16_step(value):
    exponent = math.frexp(abs(value))[1]
    return math.ldexp(1.0, max(-24, exponent-11)) if value else 2**-24


def unorm8_linear_bounds(pixel, target):
    """Linear scRGB displacement allowed by one code in each RGB8 channel."""
    if target not in ('webgl-p3', 'srgb-unorm8'):
        return (0, 0, 0)
    p3 = target == 'webgl-p3'
    if p3:
        encoded = p3_from_yuv(pixel)
    else:
        encoded = tuple(srgb_encoded(v) for v in reference_rgb(pixel, 'native-fp16'))
    encoded = tuple(unorm8(v) for v in encoded)
    center = tuple(srgb_linear(v) for v in encoded)
    lower = tuple(srgb_linear(max(0, v-1/255))-c for v,c in zip(encoded, center, strict=True))
    upper = tuple(srgb_linear(min(1, v+1/255))-c for v,c in zip(encoded, center, strict=True))
    if not p3:
        return tuple(max(-a,b) for a,b in zip(lower, upper, strict=True))
    return tuple(max(abs(sum(m*(a if m > 0 else b) for m,a,b in zip(row,lower,upper,strict=True))),
                     abs(sum(m*(b if m > 0 else a) for m,a,b in zip(row,lower,upper,strict=True))))
                 for row in P3_TO_SCRGB)


def compare_colors(shared, native, clip, stream, native_source='extended'):
    if not shared.get('window') or not native.get('window'):
        return {'status':'no-authenticated-window'}
    if shared.get('captureFormat') != 'FP16 scRGB' or native.get('captureFormat') != 'FP16 scRGB':
        return {'status':'reference-unavailable-for-untagged-BGRA8-capture'}
    if any(stream.get(key) != value for key,value in P3.items()):
        return {'status':'unsupported-fixture-CICP'}
    webgl = shared['dense'].get('webglTarget')
    if not webgl or webgl['rgbBits'] != [8,8,8] or webgl['colorSpace'] not in ('display-p3','srgb'):
        return {'status':'unexpected-WebGL-target', 'webglTarget':webgl}
    native_target = 'native-fp16-bounded' if native_source == 'bounded' else 'native-fp16'
    targets = ('webgl-p3' if webgl['colorSpace'] == 'display-p3' else 'srgb-unorm8',
               native_target if native['dense']['wide'] else 'srgb-unorm8')
    matched = matched_sources(shared, native)
    if not matched:
        return {'status':'no-common-authenticated-source-ids'}
    profiles = source_profiles(clip, sorted(matched))

    # Recover each path's effective SDR white from its neutral marker, using
    # the decoder's actual black and white codes and the known target storage.
    scales = [[], []]
    for source, displays in matched.items():
        for stripe in range(4):
            ref = profiles[4*source+stripe]
            if ref['white'] is None:
                continue
            for target, display, scale in zip(targets, displays, scales, strict=True):
                diff = dot(LUMA, display['white'][stripe]) - dot(LUMA, display['black'][stripe])
                expected = (
                    dot(LUMA, reference_rgb(ref['white'], target))
                    - dot(LUMA, reference_rgb(ref['black'], target))
                )
                if expected > .5 and diff > .25:
                    scale.append(diff/expected)
    if not all(scales):
        return {'status':'no-paired-neutral-reference'}
    white = tuple(median(scale) for scale in scales)
    errors = {label:[] for label in ('betweenRaw','betweenRelative','sharedVsSoftwareRelative',
                                    'nativeVsSoftwareRelative','deltaResidualRelative',
                                    'nativeExtendedP3VsSoftwareRelative','nativeBoundedP3VsSoftwareRelative')}
    model_bound_failures = [0, 0]
    gamut_classes = {'encodedP3ComponentsOutsideUnit':0, 'samplesOutsideEncodedP3':0,
                     'betweenInsideEncodedP3':[], 'betweenOutsideEncodedP3':[]}
    worst = {'errorRaw':-1}
    for source, displays in matched.items():
        for stripe in range(4):
            ref = profiles[4*source+stripe]
            for x, yuv in enumerate(ref['comb']):
                swrgb = [reference_rgb(yuv, target) for target in targets]
                native_extended = reference_rgb(yuv, 'native-fp16')
                native_bounded = reference_rgb(yuv, 'native-fp16-bounded')
                unorm_bounds = tuple(unorm8_linear_bounds(yuv, target) for target in targets)
                a, b = displays[0]['comb'][stripe][x], displays[1]['comb'][stripe][x]
                overrange = sum(not 0 <= v <= 1 for v in p3_from_yuv(yuv))
                gamut_classes['encodedP3ComponentsOutsideUnit'] += overrange
                gamut_classes['samplesOutsideEncodedP3'] += bool(overrange)
                group = ('betweenOutsideEncodedP3' if overrange else 'betweenInsideEncodedP3')
                for c in range(3):
                    relative_a, relative_b = a[c]/white[0], b[c]/white[1]
                    target_a, target_b = (fp16(w*s[c])/w for w,s in zip(white,swrgb,strict=True))
                    for index, actual in enumerate((a[c], b[c])):
                        gain = white[index]
                        linear_rgb = swrgb[index][c]
                        expected_color = gain*linear_rgb
                        # One capture/surface FP16 round trip, one quantum
                        # of inferred white, and one RGB8 storage code
                        # where the target actually uses 8-bit channels.
                        bound = (fp16_step(expected_color) + abs(linear_rgb)*fp16_step(gain)
                                 + gain*unorm_bounds[index][c])
                        model_bound_failures[index] += abs(actual-expected_color) > bound
                    raw = abs(b[c]-a[c])
                    errors['betweenRaw'].append(raw)
                    errors['betweenRelative'].append(abs(relative_b-relative_a))
                    errors['sharedVsSoftwareRelative'].append(abs(relative_a-target_a))
                    errors['nativeVsSoftwareRelative'].append(abs(relative_b-target_b))
                    errors['deltaResidualRelative'].append(abs((relative_b-relative_a)-(target_b-target_a)))
                    errors['nativeExtendedP3VsSoftwareRelative'].append(abs(relative_b-native_extended[c]))
                    errors['nativeBoundedP3VsSoftwareRelative'].append(abs(relative_b-native_bounded[c]))
                    gamut_classes[group].append(abs(relative_b-relative_a))
                    if raw > worst['errorRaw']:
                        worst = {'errorRaw':raw,'sourceId':source,'stripe':stripe,'sourceX':516+x,
                                 'sourceYWithinStripe':84,'rgbChannel':'RGB'[c], 'softwareYUV':yuv,
                                 'p3InputBeforeTransfer':p3_from_yuv(yuv),
                                 'sharedObserved':a[c],'nativeObserved':b[c],
                                 'sharedModel':fp16(white[0]*swrgb[0][c]),
                                 'nativeModel':fp16(white[1]*swrgb[1][c])}
    for key in ('betweenInsideEncodedP3','betweenOutsideEncodedP3'):
        values = gamut_classes[key]
        gamut_classes[key] = distribution(values) if values else None
    return {'status':'measured','format':'RGBA16F scRGB','matchedSourceIds':list(matched),
            'nativeSourcePolicy':native_source,
            'targets':targets,'webglTarget':webgl,'relativeWhiteScale':{'shared':white[0],'native':white[1]},
            'neutralCalibrationCounts':[len(scale) for scale in scales],
            'captureChromaGuardFailures':[sum(not d[i]['chromaGuard'] for d in matched.values()) for i in range(2)],
            'colorErrors':{key:distribution(values) for key,values in errors.items()},
            'modelStorageBoundFailures':dict(zip(('shared','native'), model_bound_failures, strict=True)),
            'comparisonWithinPreviousFp16Ceiling':worst['errorRaw'] <= PREVIOUS_FP16_DIFFERENCE_CEILING,
            'acceptancePass':not any(model_bound_failures) and worst['errorRaw'] <= PREVIOUS_FP16_DIFFERENCE_CEILING,
            'gamutClasses':gamut_classes,'worstRawChannel':worst}
