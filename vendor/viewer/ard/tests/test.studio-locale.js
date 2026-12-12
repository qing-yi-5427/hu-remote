import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { Localizer } from '../../noVNC/app/localization.js';

const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');
const catalog = language => JSON.parse(read('../../locale/studio-' + language + '.json'));
const english = catalog('en');

test('English UI strings preserve the placeholders in the Chinese source', () => {
    const placeholders = text => [...text.matchAll(/\{([A-Za-z][A-Za-z0-9]*)\}/g)]
        .map(match => match[1]).sort();
    for (const [key, value] of Object.entries(english)) {
        assert.ok(value.trim(), key);
        assert.deepEqual(placeholders(value), placeholders(key), key);
    }
});

test('the license overview has English labels for all component descriptions', () => {
    const overview = JSON.parse(read('../../licenses/overview.json'));
    for (const key of ['完整许可', ...overview.map(({ usage }) => usage)]) {
        assert.ok(english[key]?.trim(), key);
    }
});

test('marked text, literal UI calls and upstream fallbacks use real catalog keys', () => {
    const cases = [
        ['../../ard.html', /data-studio-[a-z-]+="([^"]+)"/g],
        ['../../start.html', /data-studio-[a-z-]+="([^"]+)"/g],
        ['../../locale/studio.js', /'([^']*[\p{Script=Han}][^']*)'\]/gu],
    ];
    for (const path of [
        '../../studio.js', '../../ard.html', '../mirra-win-ui.js', '../studio-text.js',
        '../mirra-transfer.js', '../mirra-consent.js', '../ard-patch.js', '../studio-images.js',
        '../studio-licenses.js',
    ]) cases.push([path, /\bt\('([^'\n]+)'/g]);
    cases.push(['../../ard.html', /\bardSessionText\(\w+, '([^'\n]+)'/g]);
    for (const [path, pattern] of cases) {
        for (const [, key] of read(path).matchAll(pattern)) {
            assert.ok(Object.hasOwn(english, key), path + ': ' + key);
        }
    }
});

test('shipped noVNC catalogs include the visible credential and display controls', () => {
    const phrases = ['Credentials', 'Username:', 'Password:', 'Send credentials',
                     'Quality:', 'Full screen', 'Shared mode', 'Local scaling', 'Connecting...'];
    const translations = JSON.parse(read('../../noVNC/app/locale/zh_CN.json'));
    for (const phrase of phrases) assert.ok(translations[phrase], phrase);
});

test('explicit Studio language overrides the browser and keeps user data literal', async () => {
    globalThis.window = {navigator: {languages: ['es'], language: 'es'}};
    window.perchDeskLocale = {language: 'zh-CN', english: {}};
    const {language, t, upstreamLanguage, upstreamFallback} = await import('../../locale/studio.js');
    assert.equal(language, 'zh-CN');
    const user = '剪贴板 {host} <img>';
    assert.ok(t('已登录为 {user}', {user}).includes(user));
    let requested;
    const originalFetch = globalThis.fetch;
    globalThis.fetch = async url => {
        requested = url;
        return {ok: true, json: async () => ({'Connecting...': '正在连接…'})};
    };
    try {
        const noVnc = new Localizer();
        await noVnc.setup(['zh_CN'], 'noVNC/app/locale/', upstreamLanguage, upstreamFallback);
        assert.equal(requested, 'noVNC/app/locale/zh_CN.json');
        assert.equal(noVnc.get('Connecting...'), '正在连接…');
        assert.equal(noVnc.get('Credentials are required'), '需要输入登录凭据');
        assert.equal(noVnc.get('Unrecognized value'), 'Unrecognized value');
    } finally {
        globalThis.fetch = originalFetch;
        delete globalThis.window;
    }
});
