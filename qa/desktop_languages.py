"""Verify the native language preference and capture the empty home page."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


TAGS = ('zh-CN', 'en')
CAPTURE = {'zh-CN', 'en'}


def launch(executable, data, output, language=None, screenshot=False, size='740x530', scale='1.5'):
    env = dict(os.environ, LOCALAPPDATA=str(data), MACDESK_QA_SECONDS='0.8',
               MACDESK_QA_WINDOW=size, MACDESK_QA_EFFECTIVE_DPI=scale)
    env.pop('MACDESK_QA_SELECT_LANGUAGE', None)
    env.pop('MACDESK_QA_SCREENSHOT', None)
    if language:
        env['MACDESK_QA_SELECT_LANGUAGE'] = language
    if screenshot:
        env['MACDESK_QA_SCREENSHOT'] = '1'
    subprocess.run([str(executable), '--qa-dir', str(output)], env=env, check=True, timeout=20)
    return json.loads((output / 'metrics.json').read_text(encoding='utf-8'))


def verify(executable, output):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='perchdesk-language-qa-') as scratch:
        scratch = Path(scratch)
        data = scratch / 'appdata'
        preference = data / 'PerchDesk' / 'language.json'
        default = launch(executable, data, scratch / 'default')['language']
        assert default == 'zh-CN'
        assert not preference.exists()
        checks = []
        for tag in TAGS[1:] + TAGS[:1]:
            selected = launch(executable, data, scratch / f'select-{tag}', tag)
            saved = json.loads(preference.read_text(encoding='utf-8'))
            restarted = launch(executable, data, scratch / f'restart-{tag}', screenshot=tag in CAPTURE)
            assert selected['language'] == saved == restarted['language'] == tag
            assert restarted['home_language_available'] and restarted['home_connect_available'], restarted
            if tag in CAPTURE:
                assert restarted['window_pixels'] == [1110, 795], restarted
                shutil.copyfile(scratch / f'restart-{tag}' / 'capture.png', output / f'home-{tag}.png')
            checks.append({'tag': tag, 'selected': selected['language'], 'saved': saved,
                           'restarted': restarted['language'], 'windowPixels': restarted['window_pixels'],
                           'languageAvailable': restarted['home_language_available'],
                           'connectAvailable': restarted['home_connect_available']})
        assert not preference.with_name('profiles.json').exists()
        migrated = {}
        for legacy, expected in [('zh-TW', 'zh-CN'), ('fr', 'en')]:
            preference.write_text(json.dumps(legacy), encoding='utf-8')
            actual = launch(executable, data, scratch / f'migrate-{legacy}')['language']
            assert actual == expected, (legacy, actual)
            migrated[legacy] = actual
        report = {'default': default, 'homeSizePoints': [740, 530], 'scale': 1.5,
                  'checks': checks, 'legacyPreferences': migrated}
        (output / 'preferences.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
        print(json.dumps(report))


def capture_default_home(executable, output):
    output.mkdir(parents=True, exist_ok=True)
    # On the 150% Windows test screen, the native window is sized before the
    # effective egui scale is applied. Use 670×435 startup points for 100%.
    setups = (('100-percent', '670x435', '1', [1005, 653]),
              ('150-percent', '1000x650', '1.5', [1500, 975]),
              ('small-150-percent', '740x530', '1.5', [1110, 795]))
    with tempfile.TemporaryDirectory(prefix='perchdesk-home-qa-') as scratch:
        scratch = Path(scratch)
        for caption, size, scale, expected_pixels in setups:
            capture = scratch / caption
            state = launch(executable, scratch / 'appdata', capture, screenshot=True, size=size, scale=scale)
            assert state['language'] == 'zh-CN'
            assert state['home_language_available'] and state['home_connect_available'], state
            assert state['window_pixels'] == expected_pixels, state
            shutil.copyfile(capture / 'capture.png', output / f'home-{caption}.png')
            shutil.copyfile(capture / 'metrics.json', output / f'home-{caption}.json')
            print(caption, state['window_pixels'])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, default=Path('target/debug/hu-remote.exe'))
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--default-home', type=Path)
    args = parser.parse_args()
    verify(args.exe.resolve(strict=True), args.output.resolve())
    if args.default_home:
        capture_default_home(args.exe.resolve(strict=True), args.default_home.resolve())
