import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { licenseIndex, licenseOverview, openStudioLicenses, searchLicenses } from '../studio-licenses.js';

const notice = 'Copyright © 2025 <Contributor>';
const text = 'First paragraph\n\nSecond paragraph with <literal text>.';
const first = { name: 'Sample codec', version: '1.2.0', license: 'MIT', source: 'https://example.test/codec', notice, text };
const second = { name: 'Sample renderer', version: '2.1', license: 'Apache-2.0', source: '', notice: '', text };
const overview = JSON.parse(readFileSync(new URL('../../licenses/overview.json', import.meta.url), 'utf8'));

test('shared license overview contains six concise components with names, uses and licenses', () => {
    assert.equal(licenseOverview(overview).length, 6);
    assert.throws(() => licenseOverview([{ name: 'test', usage: '', license: 'MIT' }]), /Invalid license overview/);
    const mirra = overview.find(entry => entry.name.startsWith('Mirra'));
    assert.equal(mirra.license, 'MPL-2.0');
    assert.equal(mirra.usage, '公开代码仅用于 H.264 RTP 组帧与参数集处理');
});

test('embedded catalog contract requires each license and notice field to contain text', () => {
    assert.throws(() => licenseIndex({ entries: [first] }), /Invalid license catalog/);
    assert.throws(() => licenseIndex([null]), /Invalid license catalog/);
    assert.throws(() => licenseIndex([{ ...first, notice: null }]), /Invalid license catalog/);
    assert.equal(licenseIndex([first])[0].entry.notice, notice);
    assert.equal(licenseIndex([first])[0].entry.text, text);
});

test('license search matches component, version, license, and source across whitespace', () => {
    const index = licenseIndex([first, second]);
    const matches = value => searchLicenses(index, value).map(({ entry }) => entry.name);
    assert.deepEqual(matches('ＳＡＭＰＬＥ  mit'), [first.name]);
    assert.deepEqual(matches('example.test 1.2.0'), [first.name]);
    assert.deepEqual(matches('Apache-2.0'), [second.name]);
    assert.deepEqual(matches('codec Apache-2.0'), []);
    assert.deepEqual(matches(''), [first.name, second.name]);
});

test('license dialog loads the overview first and returns through details, list, and overview', async context => {
    const originals = { document: globalThis.document, fetch: globalThis.fetch };
    context.after(() => {
        if (originals.document === undefined) delete globalThis.document;
        else globalThis.document = originals.document;
        globalThis.fetch = originals.fetch;
    });
    class Element extends EventTarget {
        constructor(tag) {
            super();
            this.tag = tag;
            this.children = [];
            this.classList = { toggle() {} };
        }
        append(...nodes) { this.children.push(...nodes); }
        replaceChildren(...nodes) { this.children = nodes; }
        setAttribute() {}
        focus() { globalThis.document.activeElement = this; }
        showModal() { this.open = true; }
        close() { this.open = false; }
    }
    globalThis.document = {
        createElement: tag => new Element(tag),
        createTextNode: textContent => ({ textContent }),
        body: new Element('body'),
    };
    function find(node, matches) {
        if (matches(node)) return node;
        for (const child of node.children ?? []) {
            const result = find(child, matches);
            if (result) return result;
        }
    }
    function click(node) { node.dispatchEvent(new Event('click')); }
    const poll = () => new Promise(resolve => setImmediate(resolve));
    const requested = [];
    globalThis.fetch = async url => {
        const name = url.pathname.split('/').at(-1);
        requested.push(name);
        return { ok: true, json: async () => name === 'overview.json' ? overview : [first, second] };
    };

    const opener = new Element('button');
    openStudioLicenses(opener);
    await poll();
    assert.deepEqual(requested, ['overview.json']);
    const dialog = find(document.body, node => node.tag === 'dialog');
    const content = find(dialog, node => node.className === 'deskLicenseContent');
    const title = find(dialog, node => node.tag === 'h2');
    const summary = find(dialog, node => node.className === 'deskLicenseOverview');
    const searchLabel = find(dialog, node => node.className === 'deskLicenseSearch');
    const search = searchLabel.children[0];
    const back = find(dialog, node => node.tag === 'button' && node.textContent === '返回');
    const full = find(dialog, node => node.tag === 'button' && node.textContent === '完整许可');
    assert.ok(dialog.open);
    assert.ok(searchLabel.hidden);
    assert.equal(summary.children.length, 6);
    assert.equal(document.activeElement, title);

    click(full);
    await poll();
    assert.deepEqual(requested, ['overview.json', 'catalog.json']);
    assert.equal(document.activeElement, search);
    search.value = 'Sample codec';
    search.dispatchEvent(new Event('input'));
    const row = find(dialog, node => node.className === 'deskLicenseEntry');
    assert.equal(row.children[0].textContent, first.name);
    content.scrollTop = 73;
    click(row);
    assert.equal(title.textContent, first.name);
    assert.equal(document.activeElement, title);
    assert.ok(find(dialog, node => node.tag === 'pre' && node.textContent === text));

    const esc = () => dialog.dispatchEvent(Object.assign(new Event('keydown', { cancelable: true }), { key: 'Escape' }));
    assert.equal(esc(), false);
    assert.equal(search.value, 'Sample codec');
    assert.equal(content.scrollTop, 73);
    assert.equal(document.activeElement, row);
    assert.equal(esc(), false);
    assert.ok(searchLabel.hidden);
    assert.equal(document.activeElement, full);
    click(back);
    assert.equal(dialog.open, false);
    assert.equal(document.activeElement, opener);
});
