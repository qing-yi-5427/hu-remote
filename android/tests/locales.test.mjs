import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';

const main = fileURLToPath(new URL('../app/src/main/', import.meta.url));
const sources = join(main, 'java', 'top', 'qyvega', 'hu');
const read = name => readFileSync(name, 'utf8');
const locales = ['zh-CN', 'zh-TW', 'en', 'ja', 'ko', 'de', 'fr', 'es'];
const rows = read(join(main, 'assets', 'strings.tsv')).trimEnd().split(/\r?\n/).map(row => row.split('\t'));
const keys = new Set(rows.map(parts => parts[0]));

test('Android catalog order matches Preferences and every field has a translation', () => {
    const block = read(join(sources, 'Preferences.kt')).match(/val languages = linkedMapOf\(([^)]*)\)/)?.[1];
    assert.ok(block);
    assert.deepEqual([...block.matchAll(/"([^"]+)"\s+to/g)].map(m => m[1]), locales);
    assert.equal(keys.size, rows.length, 'Duplicate phrase key');
    for (const [index, parts] of rows.entries()) {
        const source = parts[0];
        assert.equal(parts.length, locales.length, 'Expected eight columns on line ' + (index + 1));
        assert.match(source, /\p{Script=Han}/u);
        for (const [column, value] of parts.entries()) {
            const where = locales[column] + ' translation for ' + source;
            assert.ok(value && value === value.trim(), where);
            assert.doesNotMatch(value, /[\u0000-\u001f\ufffd]/u, where);
            if (['en','ko','de','fr','es'].includes(locales[column])) {
                assert.doesNotMatch(value, /\p{Script=Han}/u, where);
            }
            for (const literal of source.match(/Download\/Hu|PNG|JPEG|SSH|Retina|Android|Keyboard|\d+(?: MiB|K)?/g) || []) {
                assert.ok(value.includes(literal), where + ' loses ' + literal);
            }
        }
    }
});

test('every Chinese literal in Android UI sources is covered, including indirect labels', () => {
    const missing = new Set();
    for (const file of readdirSync(sources, {recursive:true}).filter(file => file.endsWith('.kt'))) {
        const kotlin = read(join(sources,file));
        // Also match strings inside interpolation, when/if branches, field hints, tab lists,
        // shortcut menus and helpers such as heading() that call t() internally.
        const strings = /(?=(?<!\\)"((?:\\.|[^"\\\r\n])*\p{Script=Han}(?:\\.|[^"\\\r\n])*)")/gu;
        for (const match of kotlin.matchAll(strings)) {
            const phrase = match[1];
            if (!keys.has(phrase)) missing.add(file + ' → ' + phrase);
        }
    }
    assert.deepEqual([...missing], []);
});

test('all Android accessibility-service labels and privacy notices are localized', () => {
    for (const locale of ['', '-zh-rCN','-zh-rTW','-ja','-ko','-de','-fr','-es']) {
        const xml = read(join(main,'res','values'+locale,'input.xml'));
        for (const key of ['hu_shortcut_service','hu_shortcut_service_description']) {
            assert.ok(xml.includes('name="' + key + '"'), key + ' missing from values' + locale);
        }
    }
});
