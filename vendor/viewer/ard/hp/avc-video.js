// Whole AVC frames can be displayed directly by the browser compositor.
// The track takes a reference to the decoded image without a Canvas readback.
export class AvcVideoPresenter {
    static isSupported() {
        return typeof MediaStreamTrackGenerator === 'function' && typeof MediaStream === 'function';
    }

    get ready() { return this._ready && !this._held; }

    constructor(canvas, onReady, onAccepted, onFailure) {
        this.video = document.createElement('video');
        this.video.className = canvas.className;
        this.video.muted = true;
        this.video.playsInline = true;
        this.video.disablePictureInPicture = true;
        this.video.width = canvas.width;
        this.video.height = canvas.height;
        Object.assign(this.video.style, {position: 'absolute', pointerEvents: 'none',
            visibility: 'hidden', objectFit: 'fill'});
        this._onReady = onReady;
        this._onAccepted = onAccepted;
        this._onFailure = onFailure;
        this._lastTimestamp = 0;
        this._abort = new AbortController();
        try {
            this._track = new MediaStreamTrackGenerator({kind: 'video'});
            this._writer = this._track.writable.getWriter();
            this.video.srcObject = new MediaStream([this._track]);
            canvas.insertAdjacentElement('afterend', this.video);
            this.video.addEventListener('loadeddata', () => this._publish(), {signal: this._abort.signal});
            this.video.addEventListener('error', () => this._fail(), {signal: this._abort.signal});
            this._track.addEventListener('ended', () => this._fail(), {signal: this._abort.signal});
            this._startup = setTimeout(() => this._fail(), 1000);
            // Playback resolves only when the video has enough data to play.
            // The previously displayed Canvas stays visible until that point.
            this.video.play().then(() => {
                this._playing = true;
                this._publish();
            }, () => this._fail());
        } catch (error) {
            this.close();
            throw error;
        }
    }

    offer(frame, source) {
        if (this._held) { frame.close(); return; }
        this._latest?.frame.close();
        this._latest = {frame, source};
        this._write();
    }

    _write() {
        const next = this._latest;
        if (this._held || this._writing || !next || next === this._written) return;
        this._writing = true;
        // DON is a decoder correlation token. The track needs monotonic
        // microseconds, even when decoded callbacks arrive in a burst.
        // Keep the original reference available for a Canvas fallback.
        let frame, write;
        try {
            this._lastTimestamp = Math.max(this._lastTimestamp + 1, Math.round(performance.now() * 1000));
            frame = new VideoFrame(next.frame, {timestamp: this._lastTimestamp});
            write = this._writer.write(frame);
        } catch (_) {
            frame?.close();
            this._writing = false;
            this._fail();
            return;
        }
        write.then(() => {
            if (this._held) return;
            this._written = next;
            this._publish();
        }).catch(() => this._fail()).finally(() => {
            frame.close();
            this._writing = false;
            this._write();
        });
    }

    _publish() {
        if (this._held || !this._playing || this.video.readyState < 2 ||
            !this._written || this._published === this._written) return;
        if (!this._ready) {
            if (this._written !== this._latest) return;
            if (this.video.videoWidth !== this.video.width || this.video.videoHeight !== this.video.height) {
                this._fail();
                return;
            }
            this._ready = true;
            clearTimeout(this._startup);
            // Canvas already presented this frame while the track was
            // starting, so this publication is only a handoff.
            this._published = this._written;
            this._onReady();
            return;
        }
        this._published = this._written;
        this._onAccepted(this._written.source);
    }

    _fail() {
        if (this._held) return;
        try { this._onFailure(this._ready ? this._latest : null); }
        finally { this.close(); }
    }

    hold() {
        if (this._held) return;
        // Freeze submissions without pausing or replacing the surface. The
        // Windows compositor can map paused video and Canvas to different
        // colors on HDR desktops. An already submitted write cannot be
        // withdrawn, and no queued frame is sent after this point.
        this._held = true;
        clearTimeout(this._startup);
        this._abort.abort();
        this._latest?.frame.close();
        this._latest = null;
        this._written = this._published = null;
    }

    close() {
        if (this._closed) return;
        this._closed = true;
        this.hold();
        this.video.pause();
        this._track?.stop();
        this.video.srcObject = null;
        this.video.remove();
        this._writer?.abort().catch(() => {}).finally(() => this._writer.releaseLock());
    }
}
