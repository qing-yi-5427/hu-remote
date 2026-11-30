import assert from 'node:assert/strict';
import test from 'node:test';
import { licenseIndex, searchLicenses } from '../studio-licenses.js';

const notice = 'Copyright © 2025 <Contributor>';
const text = 'First paragraph\n\nSecond paragraph with <literal text>.';
const first = { name: 'Sample codec', version: '1.2.0', license: 'MIT', source: 'https://example.test/codec', notice, text };
const second = { name: 'Sample renderer', version: '2.1', license: 'Apache-2.0', source: '', notice: '', text };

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
