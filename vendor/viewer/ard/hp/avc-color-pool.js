// Restrict the fast browser route to the SDR color encodings we can
// display correctly on an sRGB target. P3 YUV needs color-managed conversion
// before it enters the Windows video compositor.
export function avcVideoMode(color, target) {
    if (target !== 'srgb' || !color || color.matrix !== 'bt709') return null;
    if (color.primaries === 'bt709' && typeof color.fullRange === 'boolean' &&
        (color.transfer === 'iec61966-2-1' || color.transfer === 'bt709')) return 'bt709';
    if (color.primaries === 'smpte432' && color.transfer === 'iec61966-2-1' && color.fullRange === true &&
        typeof Worker === 'function' && typeof OffscreenCanvas === 'function') return 'p3-srgb';
    return null;
}

export class AvcColorWorkers {
    constructor(accept, fail) {
        this._accept = accept;
        this._fail = fail;
        this._slots = [];
        try {
            for (let i = 0; i < 3; ++i) {
                const worker = new Worker(new URL('./avc-color-worker.js', import.meta.url));
                const slot = {worker};
                this._slots.push(slot);
                worker.onmessage = ({data}) => this._receive(slot, data);
                worker.onerror = event => {
                    event.preventDefault?.();
                    this._failed();
                };
                worker.onmessageerror = () => this._failed();
            }
        } catch (error) {
            this.close();
            throw error;
        }
    }

    offer(frame, source, sequence) {
        if (this._closed) { frame.close(); return; }
        this._pending?.frame.close();
        this._pending = {frame, source, sequence};
        this._schedule();
    }

    _schedule() {
        const slot = this._slots.find(candidate => !candidate.job);
        if (!slot || !this._pending) return;
        const {frame, source, sequence} = this._pending;
        this._pending = null;
        slot.job = {source, sequence};
        slot.timeout = setTimeout(() => this._failed(), 750);
        try {
            slot.worker.postMessage({frame, sequence}, [frame]);
        } catch (_) {
            frame.close();
            this._failed();
        }
    }

    _receive(slot, {frame, sequence}) {
        if (this._closed) { frame?.close(); return; }
        const job = slot.job;
        clearTimeout(slot.timeout);
        slot.job = null;
        if (!frame || job?.sequence !== sequence) {
            frame?.close();
            this._failed();
            return;
        }
        this._accept(frame, job.source, sequence);
        this._schedule();
    }

    _failed() {
        if (this._closed) return;
        this.close();
        this._fail();
    }

    close() {
        if (this._closed) return;
        this._closed = true;
        this._pending?.frame.close();
        this._pending = null;
        for (const slot of this._slots) {
            clearTimeout(slot.timeout);
            slot.worker.terminate();
            slot.job = null;
        }
        this._slots.length = 0;
    }
}
