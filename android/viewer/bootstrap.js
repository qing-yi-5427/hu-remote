// Loaded only from the signed APK. Port is origin-scoped by WebViewCompat.
(() => {
    'use strict';
    const post = (kind, data = {}) => window.HuPort.postMessage(JSON.stringify({ ...data, kind }));
    window.Hu = {
        post,
        keyboard: show => post('keyboard', {show}),
        benchmark: value => post('benchmark', {value}),
    };
    window.ipc = { postMessage: event => post('status', {event}) };
    window.addEventListener('error', e => {
        // Do not forward raw exceptions, URLs or remote data into reports.
        if (e instanceof ErrorEvent) post('scriptError');
    });
    window.addEventListener('unhandledrejection', () => post('scriptError'));
})();
