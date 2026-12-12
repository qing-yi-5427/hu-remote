import assert from 'node:assert/strict';
import test from 'node:test';
import { resolveObjectURL } from 'node:buffer';
import { save, downloadResult } from '../windows-save.js';

function downloads(t) {
    const links = [];
    globalThis.document = {
        createElement: () => ({
            click() { links.push(this); },
            remove() { this.removed = true; },
        }),
        body: { append() {} },
    };
    t.after(() => { delete globalThis.document; });
    return links;
}

test('save cancellation releases the URL and a late failure cannot consume a retry', async t => {
    const links = downloads(t);
    const data = new Blob(['你好']);
    const first = save(data, '文件.txt');
    assert.equal(links[0].download, '文件.txt');
    assert.equal(links[0].removed, true);
    assert.equal(resolveObjectURL(links[0].href).size, data.size);
    downloadResult(links[0].href, 'cancelled');
    assert.equal(await first, 'cancelled');
    assert.equal(resolveObjectURL(links[0].href), undefined);
    const second = save(data, '文件.txt');
    downloadResult(links[0].href, 'failed');
    assert.notEqual(links[1].href, links[0].href);
    downloadResult(links[1].href, 'saved');
    assert.equal(await second, 'saved');
    assert.equal(resolveObjectURL(links[1].href), undefined);
});

test('closing one panel clears only its own download and ignores late completion', async t => {
    const links = downloads(t);
    const panel = new AbortController();
    const closing = save(new Blob(), 'empty.txt', panel.signal);
    const other = save(new Blob(), 'report.json');
    panel.abort();
    downloadResult(links[0].href, 'saved');
    assert.equal(await closing, 'cleared');
    assert.equal(resolveObjectURL(links[0].href), undefined);
    assert.equal(resolveObjectURL(links[1].href).size, 0);
    downloadResult(links[1].href, 'failed');
    assert.equal(await other, 'failed');
    assert.equal(resolveObjectURL(links[1].href), undefined);
    assert.equal(await save(new Blob(), 'stale', panel.signal), 'cleared');
    assert.equal(links.length, 2);
});
