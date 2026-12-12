// WebView2 starts downloads asynchronously. A cancelled dialog may also emit
// an interruption. Only the first result for this exact object URL can settle it.
const pending = new Map();

export function downloadResult(url, status) {
    pending.get(url)?.(status);
}

export function save(blob, name, lifetime) {
    if (lifetime?.aborted) return Promise.resolve('cleared');
    const url = URL.createObjectURL(blob);
    return new Promise(resolve => {
        const clear = () => finish('cleared');
        const finish = result => {
            if (!pending.delete(url)) return;
            clearTimeout(timer);
            lifetime?.removeEventListener('abort', clear);
            URL.revokeObjectURL(url);
            resolve(result);
        };
        // A rejected download may never reach the native handler.
        const timer = setTimeout(() => finish('unknown'), 120_000);
        pending.set(url, finish);
        lifetime?.addEventListener('abort', clear, { once: true });
        const link = document.createElement('a');
        link.href = url;
        link.download = name;
        try {
            document.body.append(link);
            link.click();
        } catch {
            finish('failed');
        } finally {
            link.remove();
        }
    });
}
