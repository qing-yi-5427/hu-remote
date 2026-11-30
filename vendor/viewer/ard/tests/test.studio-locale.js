import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { Localizer } from '../../noVNC/app/localization.js';

const supported = ['zh-CN', 'zh-TW', 'en', 'de', 'fr', 'es', 'ja', 'ko'];
const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');
const catalog = language => JSON.parse(read('../../locale/studio-' + language + '.json'));
const english = catalog('en');

test('every Studio catalog contains the same keys and translation placeholders', () => {
    const placeholders = text => [...text.matchAll(/\{([A-Za-z][A-Za-z0-9]*)\}/g)]
        .map(match => match[1]).sort();
    for (const language of supported.filter(tag => tag !== 'zh-CN')) {
        const phrases = catalog(language);
        assert.deepEqual(Object.keys(phrases), Object.keys(english), language);
        for (const [key, value] of Object.entries(phrases)) {
            assert.ok(value.trim(), language + ': ' + key);
            assert.deepEqual(placeholders(value), placeholders(key), language + ': ' + key);
        }
    }
});

test('the shared license overview uses translated usage keys in every Studio locale', () => {
    const overview = JSON.parse(read('../../licenses/overview.json'));
    for (const language of supported.filter(tag => tag !== 'zh-CN')) {
        const phrases = catalog(language);
        for (const key of ['完整许可', ...overview.map(({ usage }) => usage)]) {
            assert.ok(phrases[key]?.trim(), language + ': ' + key);
        }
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
    for (const language of supported.filter(tag => tag !== 'en')) {
        const file = '../../noVNC/app/locale/' + language.replace('-', '_') + '.json';
        const translations = JSON.parse(read(file));
        for (const phrase of phrases) assert.ok(translations[phrase], language + ': ' + phrase);
    }
});

test('explicit Studio language overrides the browser and keeps user data literal', async () => {
    globalThis.window = {navigator: {languages: ['es'], language: 'es'}};
    window.perchDeskLocale = {language: 'ja', phrases: catalog('ja'), english};
    const {language, t, upstreamLanguage, upstreamFallback} = await import('../../locale/studio.js');
    assert.equal(language, 'ja');
    const user = '剪贴板 {host} <img>';
    assert.ok(t('已登录为 {user}', {user}).includes(user));
    let requested;
    const originalFetch = globalThis.fetch;
    globalThis.fetch = async url => {
        requested = url;
        return {ok: true, json: async () => ({'Connecting...': '接続中'})};
    };
    try {
        const noVnc = new Localizer();
        await noVnc.setup(['es', 'ja'], 'noVNC/app/locale/', upstreamLanguage, upstreamFallback);
        assert.equal(requested, 'noVNC/app/locale/ja.json');
        assert.equal(noVnc.get('Connecting...'), '接続中');
        assert.equal(noVnc.get('Credentials are required'), catalog('ja')['需要输入登录凭据']);
        assert.equal(noVnc.get('Unrecognized value'), 'Unrecognized value');
    } finally {
        globalThis.fetch = originalFetch;
        delete globalThis.window;
    }
});
