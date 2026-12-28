// Exercise the same ARD negotiation, video decoder, pasteboard and file-transfer
// code as the viewer against an isolated local peer. No display, account or adb.
import { test } from 'node:test';
import { deepStrictEqual, equal } from 'node:assert/strict';
import { openPeer, until } from './mac-fixture-client.mjs';

const { uploadFile, downloadFile, sendClipboardImage, receiveClipboardImage } =
    await import('../../vendor/viewer/ard/mirra-transfer.js');

for (const scenario of ['shared', 'virtual', 'reject-host', 'reject-login']) {
    const virtual = scenario === 'virtual';
    const reject = scenario.startsWith('reject-');
    const title = scenario === 'reject-host' ? 'changed host identity stops ARD before account login' :
        scenario === 'reject-login' ? 'wrong ARD credentials stop the session before client init' :
        'encrypted ' + scenario + ' screen, input and round trips';
    test(title, { timeout: 15000 }, async t => {
        const { rfb, colors, clipboard, failure, finish } = await openPeer(t, scenario);
        if (reject) {
            const stats = await finish();
            equal(stats.authenticated, false);
            equal(stats.encrypted, false);
            equal(stats.frames, 0);
            equal(stats.keys, 0);
            if (scenario === 'reject-host') {
                equal(rfb._ardHostError, 'fixture key changed');
                equal(stats.error, undefined);
                equal(stats.closed, true);
                equal(failure, undefined);
            } else {
                equal(failure, 1);
                equal(stats.error, 'wrong-test-account');
            }
            return;
        }
        deepStrictEqual([...colors.values()], [
            [239, 76, 89], [40, 184, 134], [64, 130, 234], [249, 192, 63],
        ]);
        rfb.sendKey(0xffe7, 'MetaLeft', true);
        rfb.sendKey(99, 'KeyC');
        rfb.sendKey(0xffe7, 'MetaLeft', false);
        rfb._sendMouse(300, 100, 4);
        rfb._sendMouse(300, 100, 0);
        rfb.enableClipboardSync(true);
        await until(() => clipboard.length > 0);
        equal(clipboard[0], 'Hu·回环 📋');
        rfb.forceClipboardPaste('Hu→Mac');
        rfb.requestRemoteClipboard();
        await until(() => clipboard.length > 1);
        equal(clipboard[1], 'Hu→Mac');
        const image = await receiveClipboardImage(rfb);
        equal(image.type, 'image/png');
        equal(image.size, 74);
        await sendClipboardImage(rfb, image);
        let echoed;
        rfb._perchAcceptImage = () => true;
        rfb._perchRemoteImage = blob => { echoed = blob; };
        rfb.requestRemoteClipboard();
        await until(() => !!echoed);
        equal(echoed.type, 'image/png');
        deepStrictEqual(await echoed.arrayBuffer(), await image.arrayBuffer());
        const dir = '/Users/fixture/Downloads/';
        // Finder receives Option-Command-C, even with clipboard sync disabled.
        if (virtual) rfb.enableClipboardSync(false);
        let selection;
        rfb._mirraFinderSelection = text => {
            selection = text;
            delete rfb._mirraFinderSelection;
            return true;
        };
        rfb.sendKey(0xffe9, 'AltLeft', true);
        rfb.sendKey(0xffeb, 'MetaLeft', true);
        rfb.sendKey(99, 'KeyC');
        rfb.sendKey(0xffeb, 'MetaLeft', false);
        rfb.sendKey(0xffe9, 'AltLeft', false);
        if (virtual) rfb.requestRemoteClipboard();
        await until(() => !!selection);
        equal(selection, dir + 'hu-loopback.txt');
        equal(clipboard.length, 2);
        const canned = await downloadFile(rfb, selection);
        equal(await canned.blob.text(), 'Hu Android file round-trip\n');
        const bytes = Uint8Array.from({ length: 67384 }, (_, i) => i & 255);
        const file = new File([bytes], '往返.bin');
        equal(await uploadFile(rfb, file, dir), file.name);
        const result = await downloadFile(rfb, dir + file.name);
        deepStrictEqual(new Uint8Array(await result.blob.arrayBuffer()), bytes);

        const stats = await finish();
        equal(stats.error, undefined);
        equal(stats.closed, true);
        deepStrictEqual(stats.chords, { 'cmd+c': 2, 'opt+c': 1 });
        equal(stats.finderCopies, 1);
        equal(stats.held, 0);
        equal(stats.right, 1);
        equal(stats.buttons, 0);
        equal(stats.matchingText, 1);
        equal(stats.imageToMac, 1);
        equal(stats.imageFromMac, 1);
        equal(stats.downloads.at(-1).echoed, true);
        equal(stats.uploads[0].bytes, bytes.length);
    });
}
