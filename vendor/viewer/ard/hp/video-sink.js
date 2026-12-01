/*
 * High Performance mode — decoding and painting.
 *
 * The server sends the screen as horizontal stripes, each an HEVC picture,
 * all part of one bitstream (ARD protocol spec, Section 14.10). One
 * WebCodecs decoder takes the pictures in decoding order; each decoded
 * frame is painted into its stripe of an overlay canvas that covers
 * noVNC's own canvas. noVNC's canvas keeps handling input and the cursor.
 */

import { DEFAULT_CODEC, codecFromAnnexB } from './hevc.js';
import { AVC_PROBE_CODEC, avcCodecFromAnnexB } from './h264.js';
import { NativeAvc, hasAvcIdr } from './native-avc.js';
import { extendSeq } from './seq.js';

let avcHardware = 'no-preference';
const STRIPE_WAIT_MS = 36;
const IDLE_UPDATE_WAIT_MS = 12;

function decoderConfig(codec) {
    return {
        codec,
        optimizeForLatency: true,
        hardwareAcceleration: codec.startsWith('avc1.') ? avcHardware : 'prefer-hardware',
    };
}

/*
 * Where the overlay goes. noVNC's canvas does not always show the whole
 * framebuffer: when it clips, it shows the part `view` names, and the
 * pointer is mapped through the same numbers. The overlay holds the whole
 * picture, so it is sized and placed as the whole framebuffer would be and
 * cut down to the part the canvas shows.
 *
 * box:   the canvas on the page, CSS pixels: { left, top, width, height }
 * view:  { x, y, w, h, fbWidth, fbHeight } in framebuffer pixels, or null
 *        when not known, which is taken as the canvas showing everything
 * Returns { left, top, width, height, clip: { top, right, bottom, left } },
 * the clip measured inwards from the overlay's own edges.
 */
export function overlayGeometry(box, view) {
    const none = { top: 0, right: 0, bottom: 0, left: 0 };
    if (!view || !(view.w > 0 && view.h > 0 && view.fbWidth > 0 && view.fbHeight > 0)) {
        return { left: box.left, top: box.top, width: box.width, height: box.height, clip: none };
    }
    // CSS pixels per framebuffer pixel
    const sx = box.width / view.w;
    const sy = box.height / view.h;
    const width = view.fbWidth * sx;
    const height = view.fbHeight * sy;
    return {
        left: box.left - view.x * sx,
        top: box.top - view.y * sy,
        width,
        height,
        clip: {
            top: view.y * sy,
            right: Math.max(0, width - (view.x + view.w) * sx),
            bottom: Math.max(0, height - (view.y + view.h) * sy),
            left: view.x * sx,
        },
    };
}

function targetBox(target, parent) {
    if (!parent) return { left: target.offsetLeft, top: target.offsetTop, width: target.clientWidth, height: target.clientHeight };
    // Match the same fractional CSS rectangle noVNC uses for mouse input.
    const bounds = target.getBoundingClientRect();
    const origin = parent.getBoundingClientRect();
    return {
        left: bounds.left - origin.left - parent.clientLeft + parent.scrollLeft,
        top: bounds.top - origin.top - parent.clientTop + parent.scrollTop,
        width: bounds.width,
        height: bounds.height,
    };
}

export class VideoSink {
    // Whether this browser can decode the streams the server sends.
    static async supportedCodecs() {
        if (typeof VideoDecoder !== 'undefined') {
            try {
                const caps = await VideoDecoder.isConfigSupported({
                    ...decoderConfig(AVC_PROBE_CODEC), hardwareAcceleration: 'prefer-hardware',
                });
                avcHardware = caps.supported ? 'prefer-hardware' : 'no-preference';
            } catch { avcHardware = 'no-preference'; }
        }
        const results = await Promise.all([VideoSink.isSupported(AVC_PROBE_CODEC),VideoSink.isSupported(DEFAULT_CODEC)]);
        return ['h264','hevc'].filter((_,i)=>results[i]);
    }

    static async isSupported(codec) {
        if (codec === undefined) return (await VideoSink.supportedCodecs()).length > 0;
        if (typeof VideoDecoder === 'undefined') return false;
        try {
            const result = await VideoDecoder.isConfigSupported(decoderConfig(codec));
            return !!result.supported;
        } catch (e) {
            return false;
        }
    }

    /*
     * target:  the canvas to cover (noVNC's)
     * view():  optional; the part of the framebuffer the canvas shows, as
     *          overlayGeometry takes it
     * width, height:  picture size from the server's answer
     * beforeReveal(): apply the new input geometry immediately before display
     * waitForFullPicture: reveal the canvas only after all stripes paint
     * onFirstFrame(): this canvas became visible
     * onFirstPicture(): a whole first picture has been painted and made visible
     * stripes:  how many stripes make one picture
     * onError(reason):  the decoder failed; the sink is unusable afterwards
     */
    constructor({ target, view, width, height, stripes, waitForFullPicture, beforeReveal, onFirstFrame, onFirstPicture, onError }) {
        this._target = target;
        this._view = view || (() => null);
        this._viewKey = '';
        this._waitForFullPicture = waitForFullPicture;
        this._beforeReveal = beforeReveal;
        this._onFirstFrame = onFirstFrame || (() => {});
        this._onFirstPicture = onFirstPicture || (() => {});
        this._stripes = stripes || 1;
        this._firstStripes = new Set();
        this._fullShown = false;
        this._onError = onError || (() => {});
        this._stripeOf = new Map();     // chunk timestamp (don) → stripe
        this._sourceOf = new Map();     // DON → Mac source frame (common to dirty stripes)
        this._latestSource = null;
        this._latestStripe = Array(this._stripes).fill(null);
        this._decoder = null;
        this._stripeDraws = Array(this._stripes).fill(0);
        this._painted = false;
        this._closed = false;
        this._holding = false;
        this.stats = { submitted: 0, decoded: 0, dropped: 0, lateStripes: 0, stripeSets: 0, paintedRefreshes: 0, commits: 0,
            stripeDraws: this._stripeDraws };
        this._pending = new Map();
        this._pendingSource = null;
        this._presentTimer = null;
        this._lastOutputAt = null;

        this._canvas = document.createElement('canvas');
        this._canvas.width = width;
        this._canvas.height = height;
        this._canvas.className = 'noVNC_ard_hp_overlay';
        Object.assign(this._canvas.style, {
            position: 'absolute',
            pointerEvents: 'none',
            visibility: 'hidden',
        });
        const wide = window.matchMedia?.('(color-gamut: p3)').matches;
        this._ctx = this._canvas.getContext('2d', { alpha: false, colorSpace: wide ? 'display-p3' : 'srgb' });
        target.insertAdjacentElement('afterend', this._canvas);

        this._align = this._align.bind(this);
        this._observer = new ResizeObserver(this._align);
        this._observer.observe(target);
        if (target.parentElement) this._observer.observe(target.parentElement);
        window.addEventListener('resize', this._align);
        this._align();

        // Panning a clipped view changes what the canvas shows without
        // changing its size, and nothing announces it: look once a frame.
        this._watch = () => {
            if (this._closed) return;
            if (this._lastRefresh !== this.stats.commits) {
                if (this.stats.commits) this.stats.paintedRefreshes++;
                this._lastRefresh = this.stats.commits;
            }
            if (this._viewKey !== this._currentViewKey()) this._align();
            this._watchId = requestAnimationFrame(this._watch);
        };
        this._watchId = requestAnimationFrame(this._watch);
    }

    _currentViewKey() {
        const v = this._view();
        return v ? [v.x, v.y, v.w, v.h, v.fbWidth, v.fbHeight, v.scale, v.left, v.top].join() : '';
    }

    // Keep the picture exactly where noVNC would draw the same pixels.
    _align() {
        const t = this._target;
        this._viewKey = this._currentViewKey();
        const g = overlayGeometry(targetBox(t, this._canvas.offsetParent), this._view());
        const c = g.clip;
        Object.assign(this._canvas.style, {
            left: g.left + 'px',
            top: g.top + 'px',
            width: g.width + 'px',
            height: g.height + 'px',
            clipPath: (c.top || c.right || c.bottom || c.left)
                ? `inset(${c.top}px ${c.right}px ${c.bottom}px ${c.left}px)` : 'none',
        });
    }

    _configure(codec) {
        const decoder = new VideoDecoder({
            output: frame => this._paint(frame),
            error: (e) => {
                this._decoderFailed('decoder: ' + (e && e.message ? e.message : e));
            },
        });
        try { decoder.configure(decoderConfig(codec)); } catch (err) { if (decoder.state !== 'closed') decoder.close(); throw err; }
        return decoder;
    }

    _paint(frame) {
        const stripe = this._stripeOf.get(frame.timestamp);
        const source = this._sourceOf.get(frame.timestamp);
        this._sourceOf.delete(frame.timestamp);
        this._stripeOf.delete(frame.timestamp);
        if (stripe === undefined || this._closed) {
            frame.close();
            return;
        }
        // The final stripe can have a shorter visible raster. Its height
        // cannot establish the starting rows of the other stripes.
        if (!this._stripeHeight && (stripe < this._stripes - 1 || this._stripes === 1)) {
            this._stripeHeight = frame.visibleRect?.height ?? frame.displayHeight;
        }
        if (!this.stats.stripeSizes) this.stats.stripeSizes = [];
        const previous = this.stats.stripeSizes[stripe];
        if (!previous || previous[0] !== frame.displayWidth || previous[1] !== frame.displayHeight) {
            this.stats.stripeSizes[stripe] = [frame.displayWidth, frame.displayHeight];
        }
        this.stats.decoded++;
        this._stripeDraws[stripe]++;
        // Counts one unit per stripe. Multiple completed sets can land
        // within one compositor interval. Neither counter measures scanout.
        if (this._stripeDraws[stripe] === this.stats.stripeSets + 1 &&
            this._stripeDraws.every(count => count > this.stats.stripeSets)) this.stats.stripeSets++;
        if (this._latestStripe[stripe] !== null && source < this._latestStripe[stripe]) {
            this.stats.lateStripes++;
            frame.close();
            return;
        }
        this._latestStripe[stripe] = source;
        const now = performance.now();
        const afterIdle = this._fullShown && !this._pending.size && this._lastOutputAt !== null &&
            now - this._lastOutputAt >= STRIPE_WAIT_MS;
        this._lastOutputAt = now;
        // Every SSRC from the same capture has the same Apple extension
        // frame ID, while each coded stripe has its own DON. Counts can
        // drift permanently when a region stays still. Use the capture ID.
        if (this._pending.size && (source !== this._pendingSource || this._pending.has(stripe))) {
            this._present();
            if (this._holding) {
                frame.close();
                return;
            }
        }
        this._pendingSource = source;
        // A final stripe arriving before the stride is known stays pending.
        this._pending.get(stripe)?.close();
        this._pending.set(stripe, frame);
        if (this._pending.size === this._stripes) this._present();
        else if (this._presentTimer === null) {
            // Typing and caret updates often touch a single stripe after
            // an idle interval. Give its neighbours a short chance to join.
            const delay = afterIdle ? IDLE_UPDATE_WAIT_MS : STRIPE_WAIT_MS;
            this._presentTimer = setTimeout(() => {
                this._presentTimer = null;
                // A queued stripe from this capture is a known part of the
                // update. A busy decoder can return it after the dirty-region
                // deadline. Keep this group together until that output arrives.
                this._presentIfDecoded();
            }, delay);
        }
    }

    _presentIfDecoded() {
        for (const capture of this._sourceOf.values()) {
            if (capture === this._pendingSource) return;
        }
        this._present();
    }

    _present() {
        clearTimeout(this._presentTimer);
        this._presentTimer = null;
        if (this._closed || !this._pending.size || !this._stripeHeight) return;
        // Every stripe spans the desktop width. A short interior stripe
        // would leave rows from the previous picture in the canvas.
        for (const [stripe, frame] of this._pending) {
            const rows = this._canvas.height - stripe * this._stripeHeight;
            const needed = stripe === this._stripes - 1 ? rows : this._stripeHeight;
            const width = frame.visibleRect?.width ?? frame.displayWidth;
            const height = frame.visibleRect?.height ?? frame.displayHeight;
            if (needed <= 0 || needed > rows || needed > this._stripeHeight ||
                height < needed || width < this._canvas.width) {
                this._decoderFailed('decoded stripe does not cover the negotiated desktop');
                return;
            }
        }
        for (const [stripe, frame] of this._pending) {
            try {
                this._drawStripe(frame, stripe);
            } catch (error) {
                this._decoderFailed('could not draw decoded stripe: ' + error.message);
                return;
            }
            this._pending.delete(stripe);
            frame.close();
            this._firstStripes.add(stripe);
        }
        this.stats.commits++;
        const fullPicture = this._firstStripes.size >= this._stripes;
        if (!this._painted && (!this._waitForFullPicture || fullPicture)) {
            this._painted = true;
            this._beforeReveal?.();
            // Present above the held canvas before it is disposed next frame.
            this._canvas.parentElement?.append(this._canvas);
            this._align();
            this._canvas.style.visibility = 'visible';
            this._onFirstFrame();
        }
        if (!this._fullShown && fullPicture) {
            this._fullShown = true;
            // Commit before yielding to the compositor. A hidden view may
            // pause animation frames even when the decoder has finished.
            this._onFirstPicture();
        }
    }

    _drawStripe(frame, stripe) {
        const top = stripe * this._stripeHeight;
        const visible = frame.visibleRect;
        const pixelWidth = visible?.width ?? frame.displayWidth;
        const pixelHeight = visible?.height ?? frame.displayHeight;
        // 4K uses four 544-row rasters. The first three have valid pixels
        // throughout, and only the last raster extends past row 2159.
        const width = Math.min(pixelWidth, this._canvas.width);
        const height = Math.min(pixelHeight, this._stripeHeight, this._canvas.height - top);
        if (!(width > 0 && height > 0)) return;
        if (width === frame.displayWidth && height === frame.displayHeight &&
            width === pixelWidth && height === pixelHeight) {
            this._ctx.drawImage(frame, 0, top);
            return;
        }
        // A VideoFrame's Canvas source coordinates already address its
        // visible rectangle, scaled to the declared display size. Preserve
        // the raster dimensions of ARD and never copy codec padding.
        this._ctx.drawImage(frame, 0, 0, width * frame.displayWidth / pixelWidth,
                            height * frame.displayHeight / pixelHeight, 0, top, width, height);
    }

    // One picture from the assembler: { don, stripe, key, data }.
    push(picture) {
        if (this._closed || this._holding) return;
        try {
            const avc = picture.codec === 'h264';
            // The striping of the network transport does not split the codec
            // reference chain. Apple starts the ordered stream with one IDR
            // followed by non-IDR intra/inter pictures from other SSRCs.
            let decoder = this._decoder;
            if (!decoder) {
                // Decoding can only start at a key picture, which carries
                // the parameter sets that name the codec.
                if (!picture.key) {
                    this.stats.dropped++;
                    return;
                }
                const codec = avc ? avcCodecFromAnnexB(picture.data) : codecFromAnnexB(picture.data) || DEFAULT_CODEC;
                if (!codec) { this.stats.dropped++; return; }
                if (avc && window.ipc && !hasAvcIdr(picture.data)) {
                    decoder = new NativeAvc(frame => this._paint(frame), timestamp => {
                        this._stripeOf.delete(timestamp);
                        this._sourceOf.delete(timestamp);
                        this.stats.dropped++;
                        if (this._pending.size && this._presentTimer === null) this._presentIfDecoded();
                    }, reason => this._decoderFailed(reason));
                } else {
                    decoder = this._configure(codec);
                }
                this.stats.decoder = decoder instanceof NativeAvc ? 'OpenH264' : 'WebCodecs';
                this._decoder=decoder;
            }
            this._stripeOf.set(picture.don, picture.stripe);
            const reference = this._latestSource ?? picture.frame;
            const source = extendSeq(reference, picture.frame);
            this._latestSource = Math.max(reference, source);
            this._sourceOf.set(picture.don, source);
            if (decoder instanceof NativeAvc) {
                decoder.submit(picture);
                this.stats.submitted++;
                return;
            }
            decoder.decode(new EncodedVideoChunk({
                type: (avc ? picture.key && hasAvcIdr(picture.data) : picture.key) ? 'key' : 'delta',
                timestamp: picture.don,
                data: picture.data,
            }));
            this.stats.submitted++;
        } catch (e) {
            this._decoderFailed('decode: ' + e.message);
        }
    }

    // Unfinished decoder work. Native AVC reports when it is only holding a
    // decoded picture for ordering. Such a tail may need future input, so the
    // session's media/picture watchdogs and the decoder's pending limit still apply.
    get backlog() {
        if (this._decoder instanceof NativeAvc) return this._decoder.processingQueueSize;
        // WebCodecs dequeues work when it hands it to the codec. The codec
        // may still owe all those output frames, even with an empty queue.
        return Math.max(this._stripeOf.size, this._decoder?.decodeQueueSize || 0);
    }

    get holding() { return this._holding; }

    _decoderFailed(reason) {
        if (this._closed || this._holding) return;
        this.holdPicture();
        this._onError(reason);
    }

    // Keep the displayed canvas during recovery. No delayed output from
    // the broken prediction chain may change it after this point.
    holdPicture() {
        this._holding = true;
        clearTimeout(this._presentTimer);
        this._presentTimer = null;
        for (const frame of this._pending.values()) frame.close();
        this._pending.clear();
        this._stripeOf.clear();
        this._sourceOf.clear();
        if (this._decoder && this._decoder.state !== 'closed') this._decoder.close();
        this._decoder = null;
    }

    close() {
        if (this._closed) return;
        this._closed = true;
        this.holdPicture();
        this._observer.disconnect();
        window.removeEventListener('resize', this._align);
        cancelAnimationFrame(this._watchId);
        this._canvas.remove();
    }
}
