// Test-only Windows clipboard boundary. This file is never embedded in Studio.
async ({ windowsPng, macPng, receiveOnly }) => {
    const bridge = window.chrome?.webview;
    const originalPost = bridge?.postMessage?.bind(bridge);
    if (!originalPost || !window.perchDeskClipboardResult) throw new Error('Clipboard IPC unavailable');

    const { default: ui } = await import('./noVNC/app/ui.js');
    const rfb = ui.rfb;
    const button = document.getElementById('noVNC_clipboard_sync_button');
    if (!rfb?._ardEncryptionEnabled || !button || button.disabled || button.classList.contains('noVNC_selected')) {
        throw new Error('Expected an encrypted session with clipboard synchronization off');
    }
    const png = value => Uint8Array.from(atob(value), ch => ch.charCodeAt(0));
    const windows = png(windowsPng);
    const mac = png(macPng);
    const evidence = {
        localPolls: 0, textWritesIntercepted: 0, existingImageIgnored: 0, busyResponses: 0,
        localImageReads: 0, matchedMacImageWrites: 0, otherImageWrites: 0,
        clipboardPacketsSent: 0, lastClipboardSendSession: null, remoteRequests: 0,
        serverMessages: { 20: 0, 25: 0, 31: 0, 32: 0 }, stateChanges: {},
    };
    let sequence = 1;
    const post = value => {
        if (typeof value !== 'string' || !value.startsWith('text-clipboard:')) return originalPost(value);
        const message = JSON.parse(value.slice('text-clipboard:'.length));
        if (message.kind === 'read') {
            evidence.localPolls++;
            queueMicrotask(() => window.perchDeskClipboardResult({ id: message.id, text: null, image: sequence, sequence }));
        } else {
            evidence.textWritesIntercepted++;
        }
    };
    bridge.postMessage = post;
    if (bridge.postMessage !== post) throw new Error('Clipboard IPC could not be safely isolated');

    const originalFetch = window.fetch.bind(window);
    window.fetch = async (input, options) => {
        const url = new URL(input instanceof Request ? input.url : input, document.baseURI);
        if (url.origin !== location.origin || !url.pathname.endsWith('/clipboard-image')) return originalFetch(input, options);
        if (options?.method !== 'POST') return new Response(null, { status: 405 });
        if (!options.body) {
            const expected = Number(new Headers(options.headers).get('X-Perch-Clipboard-Sequence'));
            if (expected !== sequence) return new Response(null, { status: 409 });
            if (sequence === 1 || sequence === 3) {
                evidence.existingImageIgnored++;
                return new Response(null, { status: 204 });
            }
            if (!evidence.busyResponses) {
                evidence.busyResponses++;
                return new Response(null, { status: 503 });
            }
            evidence.localImageReads++;
            return new Response(windows, { headers: { 'Content-Type': 'image/png' } });
        }

        const received = new Uint8Array(await options.body.arrayBuffer());
        if (received.length === mac.length && received.every((value, index) => value === mac[index])) {
            evidence.matchedMacImageWrites++;
            sequence = 3;
            return new Response(null, { status: 204 });
        }
        evidence.otherImageWrites++;
        return new Response(null, { status: 409 });
    };

    const socket = rfb._sock;
    const push = socket.sQpushBytes.bind(socket);
    socket.sQpushBytes = bytes => {
        if (bytes.length >= 16 && bytes[0] === 31) {
            const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            if (data.getUint32(12) === bytes.length - 16) {
                evidence.clipboardPacketsSent++;
                evidence.lastClipboardSendSession = data.getUint32(4);
            }
        }
        return push(bytes);
    };
    const request = rfb.requestRemoteClipboard.bind(rfb);
    rfb.requestRemoteClipboard = () => { evidence.remoteRequests++; return request(); };
    const normal = rfb._normalMsg.bind(rfb);
    rfb._normalMsg = () => {
        const kind = rfb._FBU.rects === 0 && socket.rQlen() ? (rfb._ardPendingMsgType ?? socket.rQpeek8()) : null;
        const done = normal();
        if (done && Object.hasOwn(evidence.serverMessages, kind)) evidence.serverMessages[kind]++;
        return done;
    };
    const stateChange = rfb._ardHandleStateChange.bind(rfb);
    rfb._ardHandleStateChange = () => {
        const header = socket.rQlen() >= 7 ? socket.rQpeekBytes(7) : null;
        const status = header ? (header[5] << 8) | header[6] : null;
        const done = stateChange();
        if (done && status !== null && status < 16) evidence.stateChanges[status] = (evidence.stateChanges[status] || 0) + 1;
        return done;
    };
    window.perchDeskImageFixture = {
        evidence,
        copyWindowsFixture() {
            if (receiveOnly) throw new Error('This fixture is read-only on the Mac');
            sequence = 2;
        },
    };
    return true;
};
