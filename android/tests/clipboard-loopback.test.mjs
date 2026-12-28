// WebView input and clipboard bridge against an encrypted loopback ARD peer.
import { test } from 'node:test';
import { deepStrictEqual, equal } from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { openPeer, until } from './mac-fixture-client.mjs';
import { installInput } from '../viewer/input.js';

const source = new URL('../viewer/clipboard.js', import.meta.url);
const shared = new URL('../../vendor/viewer/', import.meta.url);
registerHooks({
    resolve(specifier, context, next) {
        if (context.parentURL === source.href && specifier.startsWith('./ard/')) {
            return { url: new URL(specifier, shared).href, shortCircuit: true };
        }
        return next(specifier, context);
    },
});
const { clipboard } = await import(source.href);

for (const scenario of ['shared', 'virtual']) {
    test(scenario + ' Cmd+C in WebView after focus loss', { timeout: 15000 }, async t => {
        const { rfb, finish } = await openPeer(t, scenario);
        const ui = { rfb, connected: true };
        const events = [];
        let focused = true;
        document.hasFocus = () => focused;
        document.hidden = false;
        window.Hu = { post: (kind, data) => events.push({ kind, ...data }) };
        rfb._ardCursorVisible = false;
        rfb._canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 960, height: 600 });
        const clip = clipboard(ui, () => true, false);
        clip.attach(rfb);
        t.after(clip.invalidate);
        installInput(ui, { beforeCopy: clip.beginCopy });
        window.huInput('start');
        events.length = 0;
        rfb.enableClipboardSync(true);
        await until(() => events.length > 0);
        deepStrictEqual(events.shift(), { kind: 'text', text: 'Hu·回环 📋', manual: false });
        clip.local({ text: 'Hu·copy-seed' });

        // A hidden WebView must not deliver even an otherwise valid foreground key.
        const command = 0xffeb, c = 99;
        const keys = [command, c];
        const hiddenId = Date.now() - 1;
        focused = false;
        document.hidden = true;
        window.huInput('keys', keys, hiddenId);
        document.hidden = false;
        deepStrictEqual(events.splice(0), [{ kind: 'copyCanceled', id: hiddenId }]);

        for (let n = 1; n <= 2; n++) {
            // The shortcut button sends both keys together. A physical keyboard
            // can deliver the modifier before the delayed letter reaches JS.
            focused = true;
            if (n === 2) window.huInput('keys', [command]);
            const id = Date.now();
            focused = false;
            window.huInput('keys', n === 1 ? keys : [c], id);
            window.huInput('release');
            deepStrictEqual(events, [{ kind: 'copyStarted', id }]);
            await until(() => events.length > 1);
            deepStrictEqual(events.splice(0), [
                { kind: 'copyStarted', id },
                { kind: 'text', text: 'Hu·copy-' + n, copyId: id },
            ]);
        }

        // No foreground grant. The chord still reaches the Mac, but there is
        // no automatic clipboard read. A manual pull also flushes the socket.
        window.huInput('keys', keys);
        window.huInput('release');
        deepStrictEqual(events, []);
        focused = true;
        clip.requestRemote();
        await until(() => events.length > 0);
        deepStrictEqual(events, [{ kind: 'text', text: 'Hu·copy-3', manual: true }]);
        const stats = await finish();
        equal(stats.error, undefined);
        equal(stats.closed, true);
        equal(stats.copySeeds, 1);
        equal(stats.copyCommands, 3);
        equal(stats.clipboardFromMac, 4); // initial sync, two missing-notification pulls, manual
        equal(stats.held, 0);
    });
}
