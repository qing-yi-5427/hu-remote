// Exercise the v0.3.5 diagnostics panel and its export handler with synthetic
// counters. The surrounding DOM, file picker and relay are test doubles.
import { strict as assert } from 'node:assert';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createContext, SourceTextModule, SyntheticModule } from 'node:vm';

// The source archive and shallow clones include this exact v0.3.5 module.
// Pin its contents so a future legacy edit cannot silently move the baseline.
const revision = '0dfb1360cb3dd5ba250bfcfbf1b7697fd36c419d';
const source = readFileSync(new URL('../../vendor/viewer/ard/mirra-win-ui.js', import.meta.url),
                            'utf8').replaceAll('\r\n', '\n');
assert.equal(createHash('sha256').update(source).digest('hex'),
             '15470d0b3ab1d6c23a911430b0410e86d0c2d53007fc2d26457655ae33883f91',
             'Expected the v0.3.5 diagnostics panel');

class Element extends EventTarget {
    constructor(tag) {
        super();
        this.tag = tag;
        this.isConnected = true;
        this.children = [];
    }
    setAttribute() {}
    append(...items) { this.children.push(...items); }
    replaceChildren(...items) { this.children = items; }
    close() { this.open = false; }
    showModal() { this.open = true; }
    find(label) {
        if (this.tag === 'button' && this.textContent === label) return this;
        for (const child of this.children) {
            const found = child.find(label);
            if (found) return found;
        }
    }
}

const window = Object.assign(new EventTarget(), { chrome: { webview: {} }, huAwakeStatus: 'active' });
const document = {
    body: new Element('body'), createElement: tag => new Element(tag),
    getElementById: id => new Element(id),
};
const context = createContext({
    window, document, Blob, navigator: {language: 'zh-CN'},
    fetch: async () => ({ok: false}),
});
let saved;
const nothing = () => {};
const imports = {
    '../locale/studio.js': { language: 'zh-CN', t: s => s },
    './mirra-transfer.js': {
        sendClipboardImage: nothing, receiveClipboardImage: nothing,
        uploadFile: nothing, downloadFile: nothing,
    },
    './windows-save.js': { save: (blob,name) => { saved = {blob,name}; }, downloadResult: nothing },
    './desk-controls.js': { controls: () => ({}), parseShortcut: nothing },
};
const module = new SourceTextModule(source, { context });
await module.link(key => {
    const values = imports[key];
    return new SyntheticModule(Object.keys(values), function () {
        for (const [k, v] of Object.entries(values)) this.setExport(k, v);
    }, {context});
});
await module.evaluate();
const UI = {connected: true};
module.namespace.installWindowsUi(UI, false, {});
async function capture(hp) {
    saved = null;
    UI.rfb = {
        _ardHp: hp, _ardEncryptionEnabled: true,
        ardQualityPreset: hp ? 'highperf' : 'adaptive',
        _fbWidth: hp ? 3840 : 960, _fbHeight: hp ? 2160 : 600,
    };
    window.mirraWinPanel('diagnostics');
    document.body.find('导出 JSON').dispatchEvent(new Event('click'));
    assert.equal(saved.name, '互-session.json');
    assert.equal(saved.blob.type, 'application/json');
    const result = JSON.parse(await saved.blob.text());
    delete result.time;
    return result;
}

const flow = {index:0,received:68,lost:1,missing:2,reordered:0,duplicates:0,expired:0,jitterMs:0.8};
const hp = {
    state:'streaming',video:{codec:'hevc',width:3840,height:2160,stripes:4},
    stats:{
        assemblyStalls:2,network:{audio:flow,video:[flow]},
        pipeline:{ms:1003,buffered:1,backlog:0,packets:17,malformed:0,assembled:8,
            beforeKey:1,resyncDrops:0,submitted:6,decoded:5,dropped:0,commits:3},
    },
    _audio:{stats:{frames:349,concealed:1},_sink:{running:true,playbackStats:{}}},
    _sink:{
        stats:{decoder:'nvdec-d3d11',renderer:'D3D11',decoded:102,dropped:2,stripeSets:50,
            paintedRefreshes:50,adaptiveWaits:4,inputWaits:3,guardedWaits:2,catchUps:1},
        _decoder:{transportStats:{oldestQueuedAgeMs:2}},recentInterval:()=>16.8,
    },
};
const result = {baseline:revision,standard:await capture(null),hp:await capture(hp)};
assert.equal(result.hp.inputWaits,3);
assert.equal(result.hp.commitIntervalP95Ms,16.8);
assert.equal(result.hp.network.video[0].missing,2);
assert.equal(result.standard.video,'inactive');
process.stdout.write(JSON.stringify(result)+'\n');
