"""Compare official Mirra MPL-2.0 and local assemblers on synthetic AVC RTP."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import random
import re
import struct
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE_URL = 'https://mirra.qust.me/licenses/HpVideoAssembler.kt'
SOURCE_SHA256 = '6a8d1c234e2ba5f07360158cc05b75217eef40b334773ddc01e5ca66afea2241'
BASE = 0x5a000010
START = re.compile(rb'\x00\x00(?:\x00)?\x01')
ANNEX = b'\0\0\0\1'

# The official file only consumes these fields. There is no private app code.
KOTLIN = """package app.macscreen.core.hp
import java.security.MessageDigest
import java.util.Base64

enum class HpCodec { HEVC, H264 }
data class RtpPacket(val ssrc: Long, val seq: Int, val ext: ByteArray, val payload: ByteArray)

private fun bytes(value: String) = Base64.getDecoder().decode(value)
fun main() {
    lateinit var assembler: HpVideoAssembler
    for (line in System.`in`.bufferedReader().lineSequence()) {
        val p = line.split(' ')
        when (p[0]) {
            "case" -> {
                println("case " + p[1])
                assembler = HpVideoAssembler(p[2].toLong(), p[3].toInt(), HpCodec.H264) { picture ->
                    val hash = MessageDigest.getInstance("SHA-256").digest(picture.data)
                        .joinToString("") { "%02x".format(it) }
                    println("au ${picture.don} ${picture.stripe} ${picture.key} ${picture.data.size} $hash")
                }
            }
            "rtp" -> assembler.push(RtpPacket(p[2].toLong(), p[3].toInt(), bytes(p[4]), bytes(p[5])), p[1].toLong())
            "tick" -> assembler.tick(p[1].toLong())
            "end" -> println("end ${assembler.emitted} ${assembler.malformed} ${assembler.skipped} ${assembler.needsKeyFrame}")
            else -> error("bad fixture command")
        }
    }
}
"""

NODE = """import { createHash } from 'node:crypto';
import { createInterface } from 'node:readline';
import { VideoAssembler } from './vendor/viewer/ard/hp/rtp-video.js';
let assembler, stopped;
for await (const line of createInterface({ input: process.stdin })) {
    const p = line.split(' ');
    switch (p[0]) {
    case 'case':
        console.log('case', p[1]);
        stopped = false;
        assembler = new VideoAssembler({
            baseSsrc: Number(p[2]), stripes: Number(p[3]), codec: 'h264',
            allowResync: Number(p[3]) === 1,
            onPicture({don, stripe, key, data}) {
                console.log('au', don, stripe, key, data.length, createHash('sha256').update(data).digest('hex'));
            },
            onStall() { stopped = true; },
        });
        break;
    case 'rtp':
        assembler.push({ ssrc: Number(p[2]), seq: Number(p[3]), extension: Buffer.from(p[4], 'base64'),
                         payload: Buffer.from(p[5], 'base64') }, Number(p[1]));
        break;
    case 'tick': assembler.tick(Number(p[1])); break;
    case 'end':
        console.log('end', assembler.stats.pictures, assembler.stats.malformed, assembler.stats.skipped, stopped);
        break;
    default: throw Error('bad fixture command');
    }
}
"""


def run(command, **kwargs):
    return subprocess.run(command, cwd=ROOT, capture_output=True, check=True, timeout=40, **kwargs).stdout


def kotlin_cli(directory, source, kotlinc, java):
    helper = directory / 'MirraBridge.kt'
    helper.write_text(KOTLIN, encoding='utf-8')
    if kotlinc:
        jar = directory / 'bridge.jar'
        run([kotlinc, str(source), str(helper), '-include-runtime', '-d', str(jar)])
        return [java, '-jar', str(jar)]
    cache = Path(os.environ.get('GRADLE_USER_HOME', Path.home() / '.gradle')) / 'caches/modules-2/files-2.1'

    def artifact(group, name, version):
        paths = sorted((cache / group / name / version).glob(f'*/{name}-{version}.jar'))
        if not paths:
            raise RuntimeError(f'Missing cached {name} {version}. Supply --kotlinc.')
        return str(paths[0])

    def kotlin(name, version='2.0.21'):
        return artifact('org.jetbrains.kotlin', 'kotlin-' + name, version)

    stdlib = kotlin('stdlib')
    annotations = artifact('org.jetbrains', 'annotations', '13.0')
    jars = [
        kotlin('compiler-embeddable'), stdlib, kotlin('script-runtime'), kotlin('reflect', '1.6.10'),
        kotlin('daemon-embeddable'), artifact('org.jetbrains.intellij.deps', 'trove4j', '1.0.20200330'),
        artifact('org.jetbrains.kotlinx', 'kotlinx-coroutines-core-jvm', '1.6.4'), annotations,
    ]
    classes = directory / 'classes'
    run([java, '-cp', os.pathsep.join(jars), 'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler',
         '-no-stdlib', '-no-reflect', '-classpath', os.pathsep.join([stdlib, annotations]),
         '-d', str(classes), str(source), str(helper)])
    return [java, '-cp', os.pathsep.join([str(classes), stdlib]), 'app.macscreen.core.hp.MirraBridgeKt']


def units_of(data):
    return [nal for nal in START.split(data)[1:] if nal]


def x264(ffmpeg, *, open_gop=False):
    options = ('open-gop=1:keyint=4:min-keyint=4:bframes=2:b-adapt=0:b-pyramid=none' if open_gop
               else 'keyint=16:min-keyint=16:bframes=0:ref=1')
    data = run([ffmpeg, '-hide_banner', '-loglevel', 'error', '-f', 'lavfi',
                '-i', 'testsrc2=size=160x96:rate=30', '-frames:v', '24', '-an', '-c:v', 'libx264',
                '-threads', '1', '-profile:v', 'main', '-preset', 'veryfast', '-qp', '22',
                '-x264-params', 'aud=1:repeat-headers=1:scenecut=0:' + options, '-f', 'h264', 'pipe:1'])
    result = []
    for nal in units_of(data):
        if nal[0] & 31 == 9:
            result.append([])
        else:
            result[-1].append(nal)
    assert len(result) == 24
    return result


def u16(value):
    return struct.pack('>H', value & 0xffff)


def avcc(sets):
    sps, pps = sets
    data = bytes([1, *sps[1:4], 0xff, 0xe1]) + u16(len(sps)) + sps + b'\1' + u16(len(pps)) + pps
    return b'\x92' + bytes(4) + struct.pack('>I4s', len(data) + 8, b'avcC') + data


def shard(units, don, *, interleaved):
    result = []
    for nal in units:
        if len(nal) <= 145 or nal[0] & 31 not in (1, 5):
            if interleaved:
                result.append(bytes([(nal[0] & 0x60) | 25]) + u16(don) + u16(len(nal)) + nal)
            else:
                result.append(nal)
            continue
        sizes = range(1, len(nal), 145)
        for part in sizes:
            start, end = part == 1, part + 145 >= len(nal)
            result.append(bytes([(nal[0] & 0x60) | (29 if interleaved else 28),
                                 (nal[0] & 31) | (0x80 if start else 0) | (0x40 if end else 0)])
                          + (u16(don) if interleaved else b'') + nal[part:part + 145])
    return result


def records(pictures, *, stripes, start=7000, config_first=True, after_wrap=False, include=None,
            stripe_sequence=None, parameter_indices=(0,)):
    seq = [0xfffe, 1000, 2000, 3000][:stripes]
    forms, groups = [], []
    for i, units in enumerate(pictures):
        don = start + i
        stripe = stripe_sequence[i] if stripe_sequence is not None else i % stripes
        sets = [nal for nal in units if nal[0] & 31 in (7, 8)]
        separate = bool(sets) and i in parameter_indices
        media = [nal for nal in units if nal not in sets] if separate else units
        payloads = shard(media, don, interleaved=stripes > 1)
        total = len(payloads) + separate
        packets = []
        for index, payload in enumerate(([avcc(sets)] if separate else []) + payloads):
            # Apple's parameter packet has its own count. The following
            # picture packet count announces both the avcC and picture parts.
            count = 1 if separate and index == 0 else total
            frame = don if stripes == 1 else 80 + i // stripes
            packets.append((BASE + stripe, seq[stripe] & 0xffff,
                            b'\x93\x11\0\1' + u16(count) + u16(frame), payload))
            seq[stripe] += 1
        if separate:
            groups.append(packets if config_first else [*reversed(packets[1:]), packets[0]])
            media = sets + media
        else:
            groups.append(list(reversed(packets)))
        forms.append({'don': don, 'stripe': stripe,
                      'hash': hashlib.sha256(b''.join(ANNEX + nal for nal in media)).hexdigest()})
    decorate = list(range(len(groups)))
    rng = random.Random(0x4d495252)
    for i in range(1, len(decorate), 4):
        block = decorate[i:i + 4]
        rng.shuffle(block)
        decorate[i:i + 4] = block
    if after_wrap:
        decorate.remove(4)
        decorate.insert(0, 4)  # observe the post-wrap DON before the first IDR
    if include is not None:
        decorate = [i for i in decorate if i in include]
    packets = [packet for i in decorate for packet in groups[i]]
    return packets, [form for i, form in enumerate(forms) if include is None or i in include]


def b64(data):
    return base64.b64encode(data).decode('ascii')


def transcript(fixtures):
    lines = []
    for name, stripes, packets, _ in fixtures:
        lines.append(f'case {name} {BASE} {stripes}')
        for i, (ssrc, seq, header, payload) in enumerate(packets):
            lines.append(f'rtp {i // 8} {ssrc} {seq} {b64(header)} {b64(payload)}')
        lines.extend((f'tick {len(packets) // 8 + 500}', 'end'))
    return ('\n'.join(lines) + '\n').encode('ascii')


def parse(output):
    results = {}
    for line in output.decode('ascii').splitlines():
        tag, *fields = line.split(' ')
        if tag == 'case':
            take = results[fields[0]] = {'pictures': []}
        elif tag == 'au':
            assert re.fullmatch('[0-9a-f]{64}', fields[4])
            take['pictures'].append({'don': int(fields[0]), 'stripe': int(fields[1]), 'key': fields[2] == 'true',
                                     'bytes': int(fields[3]), 'hash': fields[4]})
        elif tag == 'end':
            take.update(emitted=int(fields[0]), malformed=int(fields[1]), skipped=int(fields[2]),
                        noticesMissingReference=fields[3] == 'true')
        else:
            raise ValueError('Unexpected assembler runner output')
    return results


def compare(fixtures, kotlin, js):
    def norm(picture):
        return picture['don'] & 0xffff, picture['stripe'], picture['hash']

    result = {}
    for name, stripes, packets, expected in fixtures:
        left, right = kotlin[name], js[name]
        data_equal = list(map(norm, left['pictures'])) == list(map(norm, right['pictures']))
        keys_equal = [p['key'] for p in left['pictures']] == [p['key'] for p in right['pictures']]
        if name != 'missingReference':
            assert data_equal and list(map(norm, right['pictures'])) == list(map(norm, expected)), name
            assert keys_equal == (name != 'parametersWithPredicted'), name
            assert left['malformed'] == right['malformed'] == 0, name
        else:
            assert left['emitted'] == 2 and right['emitted'] == 1 and right['noticesMissingReference']
        result[name] = {
            'stripes': stripes, 'inputPackets': len(packets), 'donOrderAndAnnexBShaMatch': data_equal,
            'keyFlagsMatch': keys_equal, 'rawDonMatch': [p['don'] for p in left['pictures']] == [p['don'] for p in right['pictures']],
            'mirraPublic': left, 'hu': right,
        }
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', required=True, type=Path, help='Downloaded official MPL-2.0 file, checked by SHA-256.')
    parser.add_argument('--kotlinc', help='Kotlin CLI. Defaults to the known Gradle cache artifacts.')
    parser.add_argument('--java', default='java')
    parser.add_argument('--node', default='node')
    parser.add_argument('--ffmpeg', default='ffmpeg')
    parser.add_argument('--report', type=Path, required=True)
    args = parser.parse_args()
    original = args.source.read_bytes()
    assert hashlib.sha256(original).hexdigest() == SOURCE_SHA256, 'Official comparison source changed.'
    pictures = x264(args.ffmpeg)
    sets = [nal for nal in pictures[0] if nal[0] & 31 in (7, 8)]
    assert [nal[0] & 31 for nal in sets] == [7, 8]
    assert any(nal[0] & 31 == 5 for nal in pictures[0])
    assert not any(nal[0] & 31 in (5, 7, 8) for nal in pictures[2])
    with_predicted = list(pictures)
    with_predicted[2] = sets + with_predicted[2]
    open_gop = x264(args.ffmpeg, open_gop=True)
    intra_indices = [i for i, au in enumerate(open_gop) if any(nal[0] & 31 == 7 for nal in au)][:4]
    assert len(intra_indices) == 4 and intra_indices[0] == 0
    independent_intra = open_gop[intra_indices[1]]
    assert all(nal[0] & 31 != 5 for nal in independent_intra)
    # Keep the actual open-GOP coding order. Introduce each new SSRC on
    # that stripe's first intra access unit, next to its own avcC packet.
    stripe_sequence = [sum(index <= i for index in intra_indices) - 1 for i in range(len(open_gop))]
    fixtures = [
        ('fourStripeFuB', 4, *records(pictures, stripes=4)),
        ('fourStripeDonAndSequenceWrap', 4,
         *records(pictures, stripes=4, start=65532, config_first=False, after_wrap=True)),
        ('oneStripeFuA', 1, *records(pictures, stripes=1, config_first=False)),
        ('fourStripeEachWithAvcC', 4,
         *records(open_gop, stripes=4, stripe_sequence=stripe_sequence, parameter_indices=intra_indices)),
        ('parametersWithNonIdrIntra', 1, *records([independent_intra], stripes=1)),
        ('parametersWithPredicted', 4, *records(with_predicted, stripes=4)),
        ('missingReference', 1, *records(with_predicted, stripes=1, include={0, 2})),
    ]
    wire = transcript(fixtures)
    with tempfile.TemporaryDirectory(prefix='hu-mirra-assembler-') as folder:
        directory = Path(folder)
        source = directory / 'HpVideoAssembler.kt'
        source.write_bytes(original)
        kotlin = parse(run(kotlin_cli(directory, source, args.kotlinc, args.java), input=wire))
        js = parse(run([args.node, '--input-type=module', '-e', NODE], input=wire))
    result = {
        'source': SOURCE_URL, 'sourceSha256': SOURCE_SHA256, 'fixtureSha256': hashlib.sha256(wire).hexdigest(),
        'macConnected': False, 'syntheticOnly': True, 'sequence': compare(fixtures, kotlin, js),
    }
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
    for name, mode in result['sequence'].items():
        print(name, mode['mirraPublic']['emitted'], mode['hu']['emitted'],
              'DON+AnnexB', mode['donOrderAndAnnexBShaMatch'], 'keys', mode['keyFlagsMatch'])


if __name__ == '__main__':
    main()
