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
import { HevcQueuePressure, NativeHevc } from './native-hevc.js';
import { HevcPlanarRenderer } from './hevc-planar.js';
import { AvcVideoPresenter } from './avc-video.js';
import { avcVideoMode } from './avc-color-pool.js';
import { extendSeq } from './seq.js';

let traceGeneration = 0;
let avcHardware = 'no-preference';
let nativeHevcAvailable = false;
let AndroidAvc;
const hevcFallback = new WeakMap();
const useCanvas2dNext = new WeakSet();
const useSharedHevcNext = new WeakSet();
const STRIPE_WAIT_MS = 36;
const STRIPE_TAIL_LIMIT_MS = 120;
const IDLE_UPDATE_WAIT_MS = 12;
const REPEATED_STRIPE_WAIT_MS = 8;
const REPEATED_STRIPE_MINIMUM = 3;
const REPEATED_STRIPE_MAX_GAP_MS = 120;
const FITTED_VIEW_POLL_MS = 120;
// Train only on acknowledged native or drawn AVC captures. Keep the ordinary deadline
// as a fallback if packet order, coverage or decoder pressure changes.
const STABLE_CAPTURES = 6;
const LATE_SPREAD_MS = 14;
// A key or button edge can affect a few captures. Pointer motion alone
// must not keep the short deadline active throughout a long drag.
const INPUT_WINDOW_MS = 140;

function stripeMask(frames) {
    let mask = 0;
    for (const index of frames.keys()) mask |= 1 << index;
    return mask;
}

// A 0,2 update can pause after 0 just as a 0,1,2,3 update can pause
// after 0,1. A different region or a hole in the pattern is not a prefix.
function isStripePrefix(frames, expected) {
    const mask = stripeMask(frames);
    const different = mask ^ expected;
    // The lowest differing bit must come after every stripe received so far.
    return (different & -different) > mask;
}

const MAX_BUFFERED_STRIPES = 64;
const CATCH_UP_AFTER_PICTURES = 24;
// Six slow draws indicate sustained loss of the ~18 ms deadline at 55 Hz.
const AVC_SLOW_DRAW_MS = 14;
const AVC_SLOW_DRAWS = 6;
const GPU_OVERLAYS = '#deskBar, #deskTools, #noVNC_control_bar, #noVNC_control_bar_handle, ' +
    '#noVNC_control_bar_hint, #noVNC_status, #noVNC_transition, .noVNC_panel.noVNC_open, [popover]:popover-open';
const GPU_UI = '#deskBar, #deskTools, #noVNC_control_bar_anchor, #noVNC_status, #noVNC_transition, .noVNC_panel, dialog, [popover], .noVNC_software_cursor';

function hasPlanarHevc4k() {
    const platform = globalThis.navigator?.userAgentData?.platform || globalThis.navigator?.platform;
    if (!['Windows', 'Win32'].includes(platform) || !NativeHevc.supportsSharedBuffers()) return false;
    let gl, renderer;
    try {
        const canvas = document.createElement('canvas');
        // Compile the real planar shader on a tiny drawing buffer and check
        // limits for the four-stripe layout without allocating 4K textures.
        canvas.width = canvas.height = 16;
        gl = canvas.getContext('webgl2', { failIfMajorPerformanceCaveat: true, alpha: false,
            antialias: false, depth: false, stencil: false, preserveDrawingBuffer: true });
        if (!gl || !(gl.getParameter(gl.MAX_TEXTURE_SIZE) >= 3840) ||
            !(gl.getParameter(gl.MAX_ARRAY_TEXTURE_LAYERS) >= 8)) return false;
        const p3 = window.matchMedia?.('(color-gamut: p3)').matches;
        renderer = HevcPlanarRenderer.create(canvas, { width: 16, height: 16, stripes: 4,
            colorSpace: p3 ? 'display-p3' : 'srgb' });
        return !!renderer;
    } catch (_) {
        return false;
    } finally {
        try { renderer?.close(); }
        catch (_) { /* The implementation may have already lost the context. */ }
        try { gl?.getExtension('WEBGL_lose_context')?.loseContext(); }
        catch (_) { /* The temporary probe canvas will be released anyway. */ }
    }
}

function coversStripes(frames, stripes) {
    for (const stripe of stripes) {
        if (!frames.has(stripe)) return false;
    }
    return true;
}

function decoderConfig(codec) {
    return {
        codec,
        optimizeForLatency: true,
        hardwareAcceleration: codec.startsWith('avc1.') ? avcHardware : 'prefer-hardware',
    };
}

function avcStartupCodec(data) {
    const codec = avcCodecFromAnnexB(data);
    if (!codec) return null;
    // A fresh Annex B decoder needs the PPS referenced by the first slice too.
    for (let i = 0; i + 3 < data.length; i++) {
        if (!data[i] && !data[i + 1] && data[i + 2] === 1 && (data[i + 3] & 31) === 8) return codec;
    }
    return null;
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

// DComp uses physical WebView client pixels. Round rectangle edges once so
// that fractional DPI and negative/clipped framebuffer origins stay aligned.
export function nativeOverlayPlacement(target, view, viewport, overlays = []) {
    const {width, height, dpr} = viewport;
    if (![width, height, dpr].every(value => value > 0 && Number.isFinite(value))) return null;
    const g = overlayGeometry(target, view), c = g.clip;
    const bounds = [g.left + c.left, g.top + c.top, g.left + g.width - c.right, g.top + g.height - c.bottom];
    const clipped = [Math.max(0, bounds[0]), Math.max(0, bounds[1]), Math.min(width, bounds[2]), Math.min(height, bounds[3])];
    const pixels = ([left, top, right, bottom], outward = false) => {
        const start = [left, top].map(value => (outward ? Math.floor : Math.round)(value * dpr));
        const end = [right, bottom].map(value => (outward ? Math.ceil : Math.round)(value * dpr));
        return [start[0], start[1], end[0] - start[0], end[1] - start[1]];
    };
    if (!clipped.every(Number.isFinite)) return null;
    const image = pixels([g.left, g.top, g.left + g.width, g.top + g.height]);
    const clip = pixels(clipped);
    if (image[2] <= 0 || image[3] <= 0 || clip[2] <= 0 || clip[3] <= 0) return null;
    const exclusions = [];
    let roundedMenu = [];
    for (const {left, top, right, bottom, radius = 0} of overlays) {
        const box = [Math.max(clipped[0], left), Math.max(clipped[1], top), Math.min(clipped[2], right), Math.min(clipped[3], bottom)];
        if (box[2] > box[0] && box[3] > box[1]) {
            if (radius > 0 && roundedMenu.length === 0) {
                // Preserve the uncut arc and subpixel geometry. Native placement
                // exposes only the opaque menu, including at fractional DPI.
                roundedMenu = [left, top, right, bottom, radius].map(value => Math.round(value * dpr * 256));
                continue;
            }
            const [leftPx, topPx, widthPx, heightPx] = pixels(box, true);
            const x = Math.max(leftPx, clip[0]), y = Math.max(topPx, clip[1]);
            const w = Math.min(leftPx + widthPx, clip[0] + clip[2]) - x;
            const h = Math.min(topPx + heightPx, clip[1] + clip[3]) - y;
            if (w <= 0 || h <= 0) continue;
            if (exclusions.length === 8) return null;
            exclusions.push([x, y, w, h]);
        }
    }
    return [...image, ...clip, ...exclusions.flat(), ...roundedMenu];
}

export class VideoSink {
    static prepareHevc(gpuOptions = null, initial = false) {
        return nativeHevcAvailable ? NativeHevc.prepare(gpuOptions, initial) : null;
    }
    static prepareAvc(geometry, initial = false) {
        return NativeHevc.prepare({...geometry, avc:true}, initial);
    }
    static nativePresentationAllowed(target) {
        return NativeHevc.nativePresentationEnabled() && !useSharedHevcNext.has(target);
    }

    static async _probeAvc() {
        if (typeof VideoDecoder === 'undefined') return false;
        try {
            const caps = await VideoDecoder.isConfigSupported({
                ...decoderConfig(AVC_PROBE_CODEC), hardwareAcceleration: 'prefer-hardware',
            });
            if (caps.supported) {
                avcHardware = 'prefer-hardware';
                return true;
            }
        } catch { /* Older runtimes may reject the hardware preference. */ }
        avcHardware = 'no-preference';
        return VideoSink.isSupported(AVC_PROBE_CODEC);
    }

    // Explicit desktop AVC sessions never wait for an unused HEVC decoder.
    static async codecCapabilities({ allowNativeHevc = true, checkAutoHevc = true, avcOnly = false } = {}) {
        const android = !!globalThis.window?.Hu;
        // The Android package has MediaCodec and a binary WebMessage port.
        // No desktop decoder endpoints exist on its private relay.
        if (android && window.HuMedia) {
            try { ({AndroidAvc} = await import('../../media.js')); }
            catch { /* WebCodecs is still usable. */ }
        }
        const [avc, webHevc, localHevc] = await Promise.all([
            VideoSink._probeAvc(),
            !avcOnly && VideoSink.isSupported(DEFAULT_CODEC),
            !android && !avcOnly && allowNativeHevc && NativeHevc.isSupported(),
        ]);
        nativeHevcAvailable = localHevc;
        return { codecs: [(avc || (android && AndroidAvc?.available())) && 'h264', (webHevc || localHevc) && 'hevc'].filter(Boolean),
            preferNativeHevc: localHevc && checkAutoHevc && hasPlanarHevc4k() };
    }

    static async supportedCodecs({ allowNativeHevc = true } = {}) {
        return (await VideoSink.codecCapabilities({ allowNativeHevc, checkAutoHevc: false })).codecs;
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
     * beforeReveal(): approve the route and apply input geometry before display
     * waitForFullPicture: reveal the canvas only after all stripes paint
     * onFirstFrame(): this canvas became visible
     * onFirstPicture(): a whole first picture has been painted and made visible
     * allowNativeAvc: permit native AVC startup without an IDR
     * stripes:  how many stripes make one picture
     * blocksSparse(frame, includeFuture): the assembler still owes needed work,
     *   or any pending work when checking an expedited sparse capture
     * onError(reason):  the decoder failed; the sink is unusable afterwards
     */
    constructor({ target, view, width, height, stripes, waitForFullPicture, beforeReveal, onDpiChange, onFirstFrame, onFirstPicture,
                  onError, blocksSparse, requestAvcRefresh, allowNativeAvc = true, preparedNative = null, allowNativePresentation = true }) {
        this._target = target;
        this._view = view || (() => null);
        this._lastView = null;
        this._dpr = window.devicePixelRatio;
        this._onDpiChange = onDpiChange;
        this._waitForFullPicture = waitForFullPicture;
        this._beforeReveal = beforeReveal;
        this._onFirstFrame = onFirstFrame || (() => {});
        this._onFirstPicture = onFirstPicture || (() => {});
        this._stripes = stripes || 1;
        this._blocksSparse = blocksSparse;
        this._firstStripes = new Set();
        this._fullShown = false;
        this._onError = onError || (() => {});
        this._stripeOf = new Map();     // chunk timestamp (don) → stripe
        this._sourceOf = new Map();     // DON → Mac source frame (common to dirty stripes)
        this._latestSource = null;
        this._latestStripe = Array(this._stripes).fill(null);
        this._latestStripeDon = Array(this._stripes).fill(null);
        this._decoder = null;
        this._allowNativeAvc = allowNativeAvc && !window.Hu;
        this._androidAvc = !!window.Hu && !!AndroidAvc?.available(target);
        this.avcPrefix = this._androidAvc ? AndroidAvc.packetPrefix : 0;
        this._requestAvcRefresh = requestAvcRefresh;
        this._allowAvcVideo = this._stripes === 1 && !!window.ipc && AvcVideoPresenter.isSupported();
        this._avcSlowDraws = 0;
        this._preparedNative = preparedNative;
        this._awaitingAvcIdr = false;
        this._stripeDraws = Array(this._stripes).fill(0);
        this._painted = false;
        this._closed = false;
        this._holding = false;
        this.stats = { submitted: 0, decoded: 0, dropped: 0, lateStripes: 0, stripeSets: 0, paintedRefreshes: 0, commits: 0,
            renderer: 'Canvas 2D', stripeDraws: this._stripeDraws };
        this._captures = new Map();     // source → decoded stripes awaiting presentation
        if (window.huStripeTrace === true) this.enableStripeTrace();
        this._bufferedStripes = 0;
        this._pending = new Map();
        this._pendingSource = null;
        this._lastOutputAt = null;
        this._stableCaptures = 0;
        this._spreadMs = 0;
        this._guardUntil = 0;
        this._inputUntil = 0;
        this._lastMask = this._maskRun = 0;
        this._sparseRun = null;
        this._lastPresentedCapture = null;
        this._catchUpSource = null;
        this._minimumSource = null;

        this._canvas = document.createElement('canvas');
        this._canvas.width = width;
        this._canvas.height = height;
        this._canvas.className = 'noVNC_ard_hp_overlay';
        Object.assign(this._canvas.style, {
            position: 'absolute',
            pointerEvents: 'none',
            visibility: 'hidden',
        });
        this._wideGamut = window.matchMedia?.('(color-gamut: p3)');
        const wide = this._wideGamut?.matches;
        this._canvasOptions = { alpha: false, colorSpace: wide ? 'display-p3' : 'srgb' };
        this._allowGpu = allowNativePresentation && VideoSink.nativePresentationAllowed(target);
        // Native presentation uses the DOM canvas for geometry only. Do
        // not provision a second 4K raster until a canvas path draws.
        this._ctx = null;
        target.insertAdjacentElement('afterend', this._canvas);

        this._align = this._align.bind(this);
        this._observer = new ResizeObserver(this._align);
        this._observer.observe(target);
        if (target.parentElement) this._observer.observe(target.parentElement);
        window.addEventListener('resize', this._align);
        if (window.Hu) window.addEventListener('huviewport', this._align);
        this._align();

        // Panning a clipped view changes what the canvas shows without
        // changing its size, and nothing announces it: look once a frame.
        this._recentCommits = [];
        this._requestWatch = () => {
            if (this._closed || this._watchId != null) return;
            clearTimeout(this._layoutCheck);
            this._layoutCheck = null;
            this._watchId = requestAnimationFrame(this._watch);
        };
        this._watch = () => {
            this._watchId = null;
            if (this._closed) return;
            if (this._lastRefresh !== this.stats.commits) {
                if (this.stats.commits) {
                    this.stats.paintedRefreshes++;
                    this._recentCommits.push(performance.now());
                    if (this._recentCommits.length > 2400) this._recentCommits.splice(0, 600);
                }
                this._lastRefresh = this.stats.commits;
            }
            if (this._viewChanged()) this._align();
            else if (this._gpuLayoutDirty || this._gpuTransitions?.size) {
                for (const element of this._gpuTransitions) if (!element.isConnected) this._gpuTransitions.delete(element);
                this._placeGpu();
            }
            const view = this._lastView;
            // Keep WebView's frame clock running between AVC outputs. Under
            // CPU contention, repeatedly restarting it after each canvas
            // commit can starve media delivery. A fitted, idle view needs
            // only the slow DPI check and wakes on its very next commit.
            const idleAvc = this._avcWebCodecs && !this.backlog &&
                (this._lastOutputAt === null || performance.now() - this._lastOutputAt >= FITTED_VIEW_POLL_MS);
            if ((this._decoder?.nativePresentation || idleAvc) &&
                this._fullShown && !this._gpuTransitions?.size &&
                !this._gpuLayoutDirty && view && view.w >= view.fbWidth && view.h >= view.fbHeight) {
                clearTimeout(this._layoutCheck);
                this._layoutCheck = setTimeout(this._requestWatch, FITTED_VIEW_POLL_MS);
            } else this._requestWatch();
        };
        this._requestWatch();
    }

    recentInterval() {
        const since = performance.now() - 10000;
        const frames = this._recentCommits.filter(t => t >= since);
        if (frames.length < 3) return null;
        const gaps = frames.slice(1).map((t,i) => t-frames[i]).sort((a,b) => a-b);
        return +gaps[Math.ceil(gaps.length*0.95)-1].toFixed(1);
    }

    _viewChanged() {
        if (window.devicePixelRatio !== this._dpr) return true;
        const before = this._lastView, now = this._view();
        if (!before || !now) return !!before !== !!now;
        return before.x !== now.x || before.y !== now.y || before.w !== now.w || before.h !== now.h ||
            before.fbWidth !== now.fbWidth || before.fbHeight !== now.fbHeight || before.scale !== now.scale ||
            before.left !== now.left || before.top !== now.top;
    }

    // Keep the picture exactly where noVNC would draw the same pixels.
    _align() {
        const t = this._target;
        const dpr = window.devicePixelRatio;
        if (this._dpr !== dpr) {
            this._dpr = dpr;
            this._onDpiChange?.(dpr);
        }
        const view = this._view();
        this._lastView = view ? {...view} : null;
        this._requestWatch?.();
        const g = overlayGeometry(targetBox(t, this._canvas.offsetParent), view);
        const c = g.clip;
        const position = {
            left: g.left + 'px',
            top: g.top + 'px',
            width: g.width + 'px',
            height: g.height + 'px',
            clipPath: (c.top || c.right || c.bottom || c.left)
                ? `inset(${c.top}px ${c.right}px ${c.bottom}px ${c.left}px)` : 'none',
        };
        Object.assign(this._canvas.style, position);
        if (this._videoPresenter) Object.assign(this._videoPresenter.video.style, position);
        this._placeGpu();
    }

    _watchGpuLayout() {
        const mark = () => {
            this._gpuLayoutDirty = true;
            if (this._androidAvc) this._decoder?.resetRecovery?.();
            this._requestWatch();
            // A newly shown browser can still have its animation frames
            // throttled. Do not let that strand the first placement.
            if (this._nativeRevealing) this._placeGpu();
        };
        const transition = event => {
            if (!event.target.closest?.(GPU_UI)) return;
            const key = event.target;
            if (event.type === 'transitionrun') this._gpuTransitions.add(key);
            else this._gpuTransitions.delete(key);
            mark();
        };
        const gamut = window.matchMedia?.('(color-gamut: p3)');
        const colorChanged = () => {
            if (!this._decoder?.nativePresentation) return;
            // Android composes full pictures in the window's color space.
            // A split renderer needs a fresh EGL surface on a new display.
            if (this._androidAvc && this._gpuAvc) {
                if (this._fullShown && this._stripes > 1) this._decoderFailed('display color gamut changed', 'gpu-pressure');
            } else this._nativePresentationFailed('display color gamut changed');
        };
        const abort = new AbortController(), signal = abort.signal;
        this._gpuTransitions = new Set();
        this._gpuLayoutAbort = abort;
        window.addEventListener('scroll', mark, {capture:true, passive:true, signal});
        document.addEventListener('visibilitychange', () => this._placeGpu(), {signal});
        for (const name of ['transitionrun', 'transitionend', 'transitioncancel']) {
            document.addEventListener(name, transition, {signal});
        }
        gamut?.addEventListener?.('change', colorChanged, {signal});
        this._gpuUiObserver = new MutationObserver(records => {
            if (records.some(({target, addedNodes, removedNodes}) => target === document.body ||
                target === document.documentElement || target === this._target ||
                (target !== this._canvas && target.contains?.(this._canvas)) ||
                target.closest?.(GPU_UI) ||
                [...addedNodes, ...removedNodes].some(node => node.matches?.(GPU_UI) || node.querySelector?.(GPU_UI)))) mark();
        });
        this._gpuUiObserver.observe(document.documentElement, {subtree:true, attributes:true, childList:true,
            attributeFilter:['class','open','hidden','style']});
    }

    _placeGpu(recheck = false) {
        this._gpuLayoutDirty = false;
        const decoder = this._decoder?.nativePresentation ? this._decoder : this._heldGpu;
        if (!decoder || !this._painted) return;
        const android = AndroidAvc && decoder instanceof AndroidAvc;
        // Android places the video below the WebView and its cursor.
        const softwareCursor = !android && document.querySelector('.noVNC_software_cursor');
        if (this._decoder === decoder && softwareCursor?.width > 0 && softwareCursor.height > 0 &&
            getComputedStyle(softwareCursor).visibility === 'visible') {
            this._nativePresentationFailed('software cursor requires shared presentation');
            return;
        }
        const target = this._target.getBoundingClientRect();
        const viewport = {width:window.innerWidth, height:window.innerHeight, dpr:window.devicePixelRatio};
        let rect = null, overlays = [];
        let disposition = document.hidden ? 'document hidden' : !android && document.querySelector('dialog[open]') ? 'dialog open' : 'viewport';
        let maskedBy;
        // The classic framebuffer and this overlay are siblings. Virtual
        // login deliberately leaves the classic canvas transparent while
        // authenticated high-performance media is visible above it.
        for (let parent = this._canvas.parentElement ?? this._target.parentElement;
             disposition === 'viewport' && parent; parent = parent.parentElement) {
            const style = getComputedStyle(parent);
            if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse' || style.opacity === '0') {
                disposition = 'video container hidden';
                maskedBy = parent.id || parent.localName;
            }
        }
        if (disposition === 'viewport') {
            overlays = android ? [] : [...document.querySelectorAll(GPU_OVERLAYS)].filter(element => {
                const style = getComputedStyle(element);
                return style.display !== 'none' && style.visibility === 'visible' && Number(style.opacity) > 0;
            });
            rect = nativeOverlayPlacement(target, this._view(), viewport, overlays.map(element => {
                const bounds = element.getBoundingClientRect();
                if (element.id !== 'deskTools') return bounds;
                const radius = getComputedStyle(element).borderRadius;
                if (!/^\d+(?:\.\d+)?px$/.test(radius)) return bounds;
                const {left, top, right, bottom} = bounds;
                return {left, top, right, bottom, radius:parseFloat(radius)};
            }));
            if (!rect) disposition = 'no valid viewport';
        }
        const key = rect?.join() ?? 'hidden';
        const layout = this.stats.nativeLayout;
        if (layout && (layout.latest?.disposition !== disposition || this._gpuPlacementKey !== key || recheck)) {
            const snapshot = {timeMs:performance.now(), disposition, maskedBy, target:[target.left, target.top, target.width, target.height],
                viewport:[viewport.width, viewport.height, viewport.dpr], rect,
                overlays:overlays.slice(0, 12).map(element => element.id || element.localName)};
            layout.initial ??= snapshot;
            layout.latest = snapshot;
        }
        if (this._gpuPlacementKey !== key || (recheck && rect)) {
            const placement = decoder.placeGpu(rect);
            if (placement) {
                this._gpuPlacementKey = key;
                this._gpuPlacementId = placement;
                if (layout) layout.requested = placement;
            }
        }
    }

    _configure(codec) {
        const decoder = new VideoDecoder({
            output: frame => {
                if (this._decoder === decoder) this._paint(frame);
                else frame.close();
            },
            error: (e) => {
                if (this._decoder === decoder) this._decoderFailed('decoder: ' + (e && e.message ? e.message : e));
            },
        });
        const config = decoderConfig(codec);
        if (window.Hu) {
            // Some Android WebViews install their default 1280x720 surface
            // when the Annex B configuration omits the coded dimensions.
            config.codedWidth = this._canvas.width;
            config.codedHeight = this._stripes === 1 ? this._canvas.height :
                Math.ceil(this._canvas.height / this._stripes / 16) * 16;
        }
        try { decoder.configure(config); } catch (err) { if (decoder.state !== 'closed') decoder.close(); throw err; }
        this._avcWebCodecs = codec.startsWith('avc1.');
        return decoder;
    }

    _configureNative(Decoder) {
        const android = Decoder === AndroidAvc;
        if (Decoder === NativeHevc && !this._gpuAvc) this._useCanvas2d = useCanvas2dNext.delete(this._target);
        const gpu = android || (Decoder === NativeHevc && this._allowGpu) ? {
            avc: !!this._gpuAvc,
            width: this._canvas.width, height: this._canvas.height, stripes: this._stripes,
            wide: this._canvasOptions.colorSpace === 'display-p3',
            presented: (count, resume) => {
                if (this._decoder !== decoder) return;
                this.stats.nativePresented = count;
                const commit = this._gpuAcks.shift();
                const catchingUp = this._catchUpSource !== null;
                this._picturePresented(commit.source, commit.fullPicture, commit.stripes, commit.trace);
                if (resume || (catchingUp && this._catchUpSource === null)) {
                    this._flushCaptures();
                } else if (this._gpuAcks.length === 0 && this._captures.size === 1) {
                    // Retry an expired short wait when the preceding native
                    // commit no longer blocks it. Assembly still decides
                    // whether the stripe is safe to present on its own.
                    const capture = this._captures.get(this._latestSource);
                    if (capture?.shortWaited && !capture.waited && capture.frames.size === 1) {
                        this._flushCaptures();
                    }
                }
            },
            placed: (count, visible) => {
                const layout = this.stats.nativeLayout;
                const current = this._decoder === decoder && this._gpuPlacementId === count;
                layout.acknowledgement = {count, visible, current, timeMs:performance.now()};
                layout.firstAcknowledgement ??= layout.acknowledgement;
                if (visible && current) layout.firstVisibleAcknowledgement ??= layout.acknowledgement;
                if (!current || !this._nativeRevealing) return;
                if (!visible || this._gpuPlacementKey === 'hidden') {
                    // Try again once if the initial native tree was not yet
                    // attached. Further layout changes and the session's
                    // first-picture deadline cover persistent invisibility.
                    if (this._gpuPlacementKey !== 'hidden' && !this._nativeRevealing.rechecked) {
                        this._nativeRevealing.rechecked = true;
                        this._placeGpu(true);
                    }
                    return;
                }
                const fullPicture = this._nativeRevealing.fullPicture;
                this._nativeRevealing = null;
                this._onFirstFrame();
                this._confirmFullPicture(fullPicture);
            },
        } : undefined;
        if (android && this._stripes === 1) {
            gpu.recoveryPlacement = (source, don, first) => {
                const ack = this.stats.nativeLayout?.acknowledgement;
                if (this._decoder !== decoder || !this._gpuAvc || !this._fullShown || !this._painted ||
                    !this._hasCompleteSurface() || this._holding || this._nativeRevealing ||
                    this._gpuLayoutDirty || this._gpuTransitions?.size || document.hidden ||
                    !ack?.visible || !ack.current || ack.count !== this._gpuPlacementId ||
                    this._gpuPlacementKey === 'hidden' || source !== this._latestSource ||
                    this._stripeOf.get(don) !== 0 || (this._minimumSource !== null && this._minimumSource > first) ||
                    (this._catchUpSource !== null && this._catchUpSource !== first)) return null;
                return ack.count;
            };
        }
        const output = frame => {
            if (this._decoder === decoder) this._paint(frame);
            else frame.close();
        };
        const referenceOnly = (timestamp, burst) => {
            if (this._decoder !== decoder) return;
            this._sourceOf.delete(timestamp);
            this._stripeOf.delete(timestamp);
            this.stats.decoded++;
            this.stats.referenceOnly = (this.stats.referenceOnly || 0) + 1;
            if (android && burst === true) this.stats.burstReferenceOnly = (this.stats.burstReferenceOnly || 0) + 1;
            this._flushCaptures();
        };
        const decoder = android ? new Decoder(output, gpu, this._target, this.stats, (reason, transient, surfaceLost) => {
            if (this._decoder !== decoder) return;
            if (surfaceLost && this._retryAndroidTexture(reason)) return;
            if (transient && this._fullShown) this._decoderFailed(reason, 'gpu-pressure');
            else this._nativePresentationFailed(reason);
        }, referenceOnly) : new Decoder(output, timestamp => {
            if (this._decoder !== decoder) return;
            const stripe = this._stripeOf.get(timestamp);
            const source = this._sourceOf.get(timestamp);
            this._stripeOf.delete(timestamp);
            this._sourceOf.delete(timestamp);
            this.stats.dropped++;
            if (this._painted && this._newerStripe(stripe, source, timestamp)) {
                this._decoderFailed('the native decoder skipped a submitted stripe');
            } else this._flushCaptures();
        }, (reason, stage) => {
            if (this._decoder !== decoder) return;
            // Try the browser on the next HEVC sink for this canvas. This
            // fallback belongs to one replacement, not the driver's probe.
            if (Decoder === NativeHevc) {
                if (stage === 'pressure' && this._fullShown) {
                    this._decoderFailed(reason, 'gpu-pressure');
                    return this._heldGpu === decoder;
                }
                if (this._gpuAvc || stage === 'presentation' || stage === 'pressure') {
                    this._nativePresentationFailed(reason);
                    return;
                }
                if (stage === 'staging') useCanvas2dNext.add(this._target);
                else hevcFallback.set(this._target, reason);
            }
            this._decoderFailed(reason);
        }, Decoder === NativeHevc ? sample => this._stageHevc(sample) : undefined, this._preparedNative,
        referenceOnly, gpu);
        if (Decoder === NativeHevc) this._preparedNative = null;
        if (decoder.nativePresentation) {
            this._gpuAcks = [];
            this.stats.nativeLayout = {};
            this.stats.renderer = android ? 'TextureView' : this._gpuAvc ? 'D3D11 NV12' : 'D3D11 I444';
            this._watchGpuLayout();
        }
        return decoder;
    }

    _nativePresentationFailed(reason) {
        if (this._gpuAvc) {
            this._decoderFailed('native AVC presentation: ' + String(reason).replaceAll('HEVC', 'AVC'), 'presentation');
        } else {
            useSharedHevcNext.add(this._target);
            this._decoderFailed('native HEVC presentation: ' + reason, 'presentation');
        }
    }

    _retryAndroidTexture(reason) {
        if (!this._androidAvc || !this._gpuAvc || this._fullShown || this._closed || this._holding ||
            !this._decoder?.retryWithTexture?.()) return false;
        // Consume the ordinary bounded recovery budget without disabling
        // MediaCodec for the same-size replacement's single texture attempt.
        this._decoderFailed(reason, 'gpu-pressure');
        return true;
    }

    nativePresentationTimeout() {
        if (!this._decoder?.nativePresentation || this._fullShown) return false;
        const layout = this.stats.nativeLayout;
        const state = layout?.latest?.disposition ?? 'awaiting decoded picture';
        const reason = 'the first picture did not reach the visible native surface (' + state + ')';
        if (!this._retryAndroidTexture(reason)) this._nativePresentationFailed(reason);
        return true;
    }

    _stageHevc(sample) {
        if (!this._planar && !this._useCanvas2d && !this._painted) {
            // A canvas cannot change context types. Keep the ordinary canvas
            // available until this runtime accepts its first planar upload.
            const canvas = this._canvas.cloneNode?.(false);
            const renderer = canvas && HevcPlanarRenderer.create(canvas, {
                width: canvas.width, height: canvas.height, stripes: this._stripes,
                colorSpace: this._canvasOptions.colorSpace,
            });
            if (renderer) {
                let first;
                try { first = renderer.stage(sample); }
                catch (error) { renderer.close(); throw error; }
                if (first) {
                    this._canvas.replaceWith(canvas);
                    this._canvas = canvas;
                    this._ctx = null;
                    this._planar = renderer;
                    this.stats.renderer = 'WebGL2 I444';
                    canvas.addEventListener('webglcontextlost', () => {
                        if (!this._closed && !this._holding) this._planarFailed('WebGL context lost');
                    }, { once: true });
                    return first;
                }
                renderer.close();
            }
            this._useCanvas2d = true;
        }
        if (!this._planar) {
            this.stats.renderer = 'Canvas 2D';
            return null;
        }
        const stripe = this._planar.stage(sample);
        if (!stripe) throw new Error('could not stage decoded HEVC stripe');
        return stripe;
    }

    _planarFailed(reason) {
        useCanvas2dNext.add(this._target);
        this._decoderFailed(reason);
    }

    _upgradeAvc(codec) {
        // A visible canvas must keep its whole native picture until every
        // WebCodecs stripe has been drawn. The staging raster is never shown.
        let replacement = null;
        if (this._painted) {
            const canvas = document.createElement('canvas');
            canvas.width = this._canvas.width;
            canvas.height = this._canvas.height;
            const context = canvas.getContext('2d', this._canvasOptions);
            if (!context) throw new Error('could not stage WebCodecs output');
            replacement = { canvas, context };
        }
        const decoder = this._configure(codec);
        this._discardDecoderOutput();
        this._stripeHeight = null;
        this._firstStripes.clear();
        this._decoderReplacement = replacement;
        this._decoder = decoder;
        this.stats.decoder = 'WebCodecs';
        return decoder;
    }

    // QA only. All times are JS monotonic milliseconds. A native ACK is
    // the arrival of the callback here, not display scanout or a GPU clock.
    enableStripeTrace() {
        this.stripeTrace = {generation:++traceGeneration, arrivals:new Map(), rows:[]};
    }

    stripeSnapshot() {
        const {generation, rows, arrivals} = this.stripeTrace;
        const waits = rows.filter(r => r.submitAt != null).map(r => r.submitAt - r.firstDecodedAt).sort((a,b)=>a-b);
        const now = performance.now();
        let oldest = now;
        for (const source of this._sourceOf.values()) oldest = Math.min(oldest, arrivals.get(source) ?? now);
        for (const c of this._captures.values()) oldest = Math.min(oldest, c.started);
        const timedOut = rows.filter(r => r.tailTimeout).length;
        return {generation, samples:waits.length, p50:waits[Math.ceil(waits.length/2)-1] ?? null,
            p95:waits[Math.ceil(waits.length*0.95)-1] ?? null, oldestUnsubmittedMs:now-oldest,
            timedOut, timeoutRatio:rows.length ? timedOut/rows.length : 0,
            recent:rows.slice(-16).map(row => ({...row}))};
    }

    // Android may identify another complete output already in this reply.
    // Compare the extended capture numbers, never the token or the DON order.
    _supersededInReply(source, nextDon) {
        if (!this._androidAvc || !this._gpuAvc || this._stripes !== 1 || !this._fullShown ||
            this._nativeRevealing || this._holding || this._captures.size || this._gpuLayoutDirty ||
            this._gpuTransitions?.size || document.hidden) return false;
        const ack = this.stats.nativeLayout?.acknowledgement;
        if (!ack?.visible || !ack.current || ack.count !== this._gpuPlacementId || this._gpuPlacementKey === 'hidden') return false;
        const newer = this._sourceOf.get(nextDon);
        if (!(newer > source) || this._stripeOf.get(nextDon) !== 0 || !this._newerStripe(0, newer, nextDon)) return false;
        // Another part of the same capture could still block the replacement.
        for (const [don, capture] of this._sourceOf) if (capture === newer && don !== nextDon) return false;
        return true;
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
        if (stripe === 0 && frame.nextReadyDon !== undefined && this._supersededInReply(source, frame.nextReadyDon)) {
            try { frame.close(); }
            catch { return this._nativePresentationFailed('could not release obsolete AVC output'); }
            this.stats.supersededOutputs = (this.stats.supersededOutputs || 0) + 1;
            return;
        }
        if (this._minimumSource !== null && source < this._minimumSource) {
            this.stats.supersededOutputs = (this.stats.supersededOutputs || 0) + 1;
            frame.close();
            this._flushCaptures();
            return;
        }
        this._stripeDraws[stripe]++;
        // Counts one unit per stripe. Multiple completed sets can land
        // within one compositor interval. Neither counter measures scanout.
        if (this._stripeDraws[stripe] === this.stats.stripeSets + 1 &&
            this._stripeDraws.every(count => count > this.stats.stripeSets)) this.stats.stripeSets++;
        const previousFrame = this._captures.get(source)?.frames.get(stripe);
        if (!this._newerStripe(stripe, source, frame.timestamp) || previousFrame?.timestamp > frame.timestamp) {
            this.stats.lateStripes++;
            this.guardSparse();
            frame.close();
            this._flushCaptures();
            return;
        }
        const now = performance.now();
        const outputGap = this._lastOutputAt === null ? Infinity : now - this._lastOutputAt;
        const afterIdle = this._hasCompleteSurface() && !this._captures.size && outputGap >= STRIPE_WAIT_MS;
        this._lastOutputAt = now;

        // Decode order can interleave captures. Retain stripes by the Apple
        // capture ID until every already-submitted stripe in the update arrives.
        let capture = this._captures.get(source);
        if (!capture) {
            capture = { frames: new Map(), timer: null, waited: false, shortWaited: false,
                started: now, spread: 0 };
            if (this.stripeTrace) {
                const {arrivals, rows} = this.stripeTrace;
                const previous = rows.findLast(r => r.source === source);
                capture.trace = {source, firstAt:arrivals.get(source) ?? now, firstDecodedAt:now,
                    lateAfterSubmitMs:previous?.submitAt == null ? null : now - previous.submitAt};
                arrivals.delete(source);
                rows.push(capture.trace);
                if (rows.length > 128) rows.shift();
            }
            this._captures.set(source, capture);
            if (this._stripes > 1) this._waitForStripes(capture, source, stripe, afterIdle, outputGap);
        } else {
            capture.spread = now - capture.started;
            if (capture.spread >= LATE_SPREAD_MS) this.guardSparse();
        }
        if (previousFrame) previousFrame.close();
        else this._bufferedStripes++;
        capture.frames.set(stripe, frame);
        if (capture.trace) {
            capture.trace.mask = stripeMask(capture.frames);
            capture.trace.lastDecodedAt = now;
        }
        if (capture.recheck && capture.frames.size < this._stripes) capture.recheck();
        this._flushCaptures();
        if (this._bufferedStripes > Math.max(MAX_BUFFERED_STRIPES, this._stripes)) {
            this._decoderFailed('too many decoded stripes waiting for a complete capture');
        }
    }

    _waitForStripes(capture, source, stripe, afterIdle, outputGap) {
        const start = capture.started;
        // Native AVC can decode each stripe before the Mac even starts
        // sending the next one. Following a full desktop, an empty queue
        // is not evidence of a partial update. Do not shorten the initial
        // probe, even for a desktop that has just resumed after an idle gap.
        const fullMask = (1 << this._stripes) - 1;
        const expectFullAvc = this._gpuAvc && this._lastMask === fullMask;
        const normalWait = afterIdle && !expectFullAvc ? IDLE_UPDATE_WAIT_MS : STRIPE_WAIT_MS;
        const repeating = this._sparseRun?.count >= REPEATED_STRIPE_MINIMUM &&
            this._continuesSparseRun(source, stripe, start, 2);
        const native = this._decoder?.nativePresentation;
        // An interruption can leave the top of a scrolling desktop or
        // just the first of two recurring regions. Snapshot the expected
        // set before a late output invalidates the timing history.
        const expectedMask = native && this._fullShown && this._stripes === 4 &&
            outputGap <= REPEATED_STRIPE_MAX_GAP_MS &&
            ((!afterIdle && this._lastMask === fullMask) || this._maskRun >= 2) ? this._lastMask : 0;
        const trained = this._fullShown && this._blocksSparse &&
            this._stableCaptures >= STABLE_CAPTURES && start >= this._guardUntil;
        const adaptive = native && trained && !expectFullAvc;
        const ordinary = adaptive ? (repeating ? 4 : afterIdle ? 8 : Math.max(16, Math.ceil(this._spreadMs + 7))) :
            (repeating ? REPEATED_STRIPE_WAIT_MS : normalWait);
        // During input, probe a repeating partial update earlier. A missing
        // expected region, a new region or a late ACK retains the normal
        // path, including its original deadline, for the current capture.
        const interactive = trained && start < this._inputUntil && (native || this._canvasAvc()) &&
            this._maskRun >= 2 && this._lastMask !== fullMask;
        // Only tighten a confirmed multi-stripe pattern. A lone stripe
        // changing into a larger region must still get its full guard time.
        const repeatedGroup = this._maskRun >= 3 && (this._lastMask & (this._lastMask - 1)) !== 0;
        const inputWait = repeatedGroup ? Math.max(4, Math.ceil(this._spreadMs + 3)) :
            Math.max(6, Math.ceil(this._spreadMs + 5));
        const delay = interactive ? Math.min(ordinary, inputWait) : ordinary;
        if (capture.trace) Object.assign(capture.trace, {expectedMask, ordinaryAt:start+ordinary});
        const check = deadline => {
            capture.timer = null;
            capture.recheck = null;
            const now = performance.now();
            const elapsed = Math.max(deadline, now - start);
            if (capture.trace) {
                capture.trace.checkAt = now;
                if (deadline === STRIPE_TAIL_LIMIT_MS) capture.trace.tailTimeout = true;
            }
            if (expectedMask && elapsed >= ordinary && elapsed < STRIPE_TAIL_LIMIT_MS &&
                isStripePrefix(capture.frames, expectedMask)) {
                if (capture.trace) {
                    capture.trace.tailReason = 'incomplete-expected-mask';
                    capture.trace.tailAt ??= now;
                }
                // A later capture or all four stripes still flush immediately.
                // Retry a partial set on new output, with the original clock.
                capture.recheck = () => {
                    clearTimeout(capture.timer);
                    check(ordinary);
                };
                capture.timer = setTimeout(() => check(STRIPE_TAIL_LIMIT_MS), Math.ceil(STRIPE_TAIL_LIMIT_MS - elapsed));
                return;
            }
            if (elapsed >= normalWait) {
                capture.waited = true;
            } else if (repeating && elapsed >= REPEATED_STRIPE_WAIT_MS) {
                capture.shortWaited = true;
            } else if ((elapsed >= ordinary || (now < this._inputUntil && this._maskRun >= 2 &&
                stripeMask(capture.frames) === this._lastMask)) &&
                this._canExpedite(source, now) && !this._sourceOf.size &&
                !this._blocksSparse(source & 0xffff, true) &&
                (!repeating || (capture.frames.size === 1 && this._continuesSparseRun(source, stripe, now)))) {
                this._flushCaptures(capture);
                if (this._captures.get(source) !== capture) {
                    if (elapsed < ordinary) this.stats.inputWaits = (this.stats.inputWaits || 0) + 1;
                    this.stats.adaptiveWaits = (this.stats.adaptiveWaits || 0) + 1;
                    return;
                }
            }
            if (capture.waited || capture.shortWaited) this._flushCaptures();
            if (!capture.waited && this._captures.get(source) === capture) {
                this.stats.guardedWaits = (this.stats.guardedWaits || 0) + 1;
                const fallback = repeating && !capture.shortWaited ? REPEATED_STRIPE_WAIT_MS : normalWait;
                const next = elapsed < ordinary ? Math.min(ordinary, fallback) : fallback;
                capture.timer = setTimeout(() => check(next), Math.max(1, Math.ceil(next - elapsed)));
            }
        };
        capture.timer = setTimeout(() => check(delay), delay);
    }

    noteInput() {
        if (!this._closed && !this._holding && this._stripes > 1) {
            this._inputUntil = performance.now() + INPUT_WINDOW_MS;
        } else if (this._androidAvc && this.stats.renderer === 'SurfaceView') {
            // Wake on the first picture responding to a key or button edge.
            this._surfaceCommitAt = null;
            this._decoder?.resetRecovery?.();
        }
    }

    _canvasAvc() {
        return this._avcWebCodecs && this._stripes > 1 && !this._decoderReplacement && !this._videoPresenter;
    }

    guardSparse() {
        this._inputUntil = 0;
        this._lastMask = this._maskRun = 0;
        this._stableCaptures = 0;
        this._guardUntil = performance.now() + 500;
    }

    _canExpedite(source, now) {
        const native = this._decoder?.nativePresentation;
        return (native || (now < this._inputUntil && this._canvasAvc() && this.backlog === 0)) &&
            this._fullShown && this._blocksSparse &&
            this._stableCaptures >= STABLE_CAPTURES && now >= this._guardUntil &&
            source === this._lastPresentedCapture + 1 && source === this._latestSource &&
            this._captures.size === 1 && !this._gpuAcks?.length && this._catchUpSource === null &&
            this.backlog <= this._stripes && !this._holding && !this._nativeRevealing;
    }

    _newerStripe(stripe, source, don) {
        const shown = this._latestStripe[stripe];
        return shown === null || source > shown || (source === shown && don > this._latestStripeDon[stripe]);
    }

    _takeCapture(source, capture) {
        clearTimeout(capture.timer);
        this._captures.delete(source);
        this._bufferedStripes -= capture.frames.size;
        return capture.frames;
    }

    _hasCompleteSurface() {
        // Native commits are FIFO on one socket. A complete queued commit
        // establishes the base for later sparse work even while hidden.
        return this._decoder?.nativePresentation ? this._firstStripes.size === this._stripes : this._fullShown;
    }

    _continuesSparseRun(source, stripe, now, maxAhead = 1) {
        const run = this._sparseRun;
        return run && stripe === run.stripe && source > run.source && source <= run.source + maxAhead &&
            now - run.at <= REPEATED_STRIPE_MAX_GAP_MS;
    }

    _awaitingThrough(source) {
        if (!this._sourceOf.size) return false;
        for (const pending of this._sourceOf.values()) {
            if (pending <= source) return true;
        }
        return false;
    }

    _flushCaptures(expedited = null) {
        if (this._closed || this._holding || !this._stripeHeight || !this._captures.size ||
            this._decoder?.presentationBlocked) return;
        // A busy decoder often has later captures in flight. They cannot
        // change eligibility for the lone decoded capture. Keep the full
        // dependency scan for duplicate or out-of-order decoder outputs.
        if (this._captures.size === 1) {
            let source = this._latestSource;
            let capture = this._captures.get(source);
            if (!capture) {
                source = this._captures.keys().next().value;
                capture = this._captures.get(source);
            }
            if (capture.frames.size < this._stripes && !capture.waited &&
                !capture.shortWaited && capture !== expedited) return;
            if (capture.frames.size === this._stripes && !this._awaitingThrough(source)) {
                this._presentCapture(source, capture);
                return;
            }
        }
        const awaiting = new Map();
        for (const [don, source] of this._sourceOf) {
            const stripe = this._stripeOf.get(don);
            if (!this._newerStripe(stripe, source, don)) continue;
            const decoded = this._captures.get(source)?.frames.get(stripe);
            if (decoded && decoded.timestamp > don) continue;
            if (!awaiting.has(source)) awaiting.set(source, new Set());
            awaiting.get(source).add(stripe);
        }
        const sources = [...this._captures.keys()].sort((a, b) => a - b);
        const owedSources = [...awaiting.keys()];
        const ready = (source, index) => {
            if (awaiting.has(source)) return false;
            const capture = this._captures.get(source);
            if (capture.frames.size === this._stripes) return true;
            if (!capture.waited && capture !== expedited && index === sources.length - 1) {
                // The RTP count closes one stripe, not the Mac's desktop
                // capture. Soften the wait only on a known repeating region
                // with a visible base and no decoder or assembler work owed.
                if (!capture.shortWaited || sources.length !== 1 || capture.frames.size !== 1 ||
                    !this._fullShown || this._catchUpSource !== null || this._gpuAcks?.length ||
                    source !== this._latestSource || awaiting.size ||
                    this._sparseRun?.count < REPEATED_STRIPE_MINIMUM ||
                    !this._continuesSparseRun(source, capture.frames.keys().next().value, performance.now())) return false;
                return Boolean(this._blocksSparse) && !this._blocksSparse(source & 0xffff, true);
            }
            // A whole capture can establish the base during this pass when
            // using a synchronous canvas presenter.
            if (this._decoder instanceof NativeHevc && (!this._hasCompleteSurface() || this._catchUpSource !== null)) return false;
            return !this._blocksSparse?.(source & 0xffff);
        };
        let supersededThrough = -Infinity;
        for (let i = 0; i < sources.length && !this._holding; i++) {
            let source = sources[i];
            const owesOlderStripe = owedSources.some(older => older > supersededThrough && older < source);
            if (owesOlderStripe || !ready(source, i)) {
                // A later update can replace an older one only if it draws
                // every region we still owe, including already decoded rows.
                const replacement = sources.findLastIndex((later, index) => {
                    if (index < i || !ready(later, index)) return false;
                    const frames = this._captures.get(later).frames;
                    if (frames.size === this._stripes) return true;
                    for (let previous = i; previous < index; previous++) {
                        if (!coversStripes(frames, this._captures.get(sources[previous]).frames.keys())) return false;
                    }
                    for (const [older, stripes] of awaiting) {
                        if (older > supersededThrough && older < later && !coversStripes(frames, stripes)) return false;
                    }
                    return true;
                });
                if (replacement === -1) return;
                for (; i < replacement; i++) {
                    const obsolete = sources[i];
                    for (const frame of this._takeCapture(obsolete, this._captures.get(obsolete)).values()) frame.close();
                }
                source = supersededThrough = sources[i];
            }
            this._presentCapture(source, this._captures.get(source));
            if (this._decoder?.presentationBlocked) return;
        }
    }

    _presentCapture(source, capture) {
        if (this._decoder?.nativePresentation || this._canvasAvc()) {
            const mask = stripeMask(capture.frames);
            this._maskRun = mask === this._lastMask ? Math.min(3, this._maskRun + 1) : 1;
            this._lastMask = mask;
            this._spreadMs = Math.max(this._spreadMs * 0.93, Math.min(LATE_SPREAD_MS, capture.spread));
        }
        this._pending = this._takeCapture(source, capture);
        this._pendingSource = source;
        this._present(capture.trace);
    }

    assemblyProgress() {
        this._flushCaptures();
    }

    _present(trace) {
        if (this._closed || this._holding || !this._pending.size) return;
        const native = this._decoder?.nativePresentation;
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
        const source = this._pendingSource;
        const nativeStripes = native ? [...this._pending.keys()] : null;
        let video = false;
        try {
            if (native) {
                const stripes = Array.from(this._pending, ([stripe, frame]) => ({ stripe, frame }));
                if (!this._decoder.presentGpu(stripes, this._stripeHeight)) throw new Error('native surface is unavailable');
            } else if (this._planar) {
                const stripes = Array.from(this._pending, ([stripe, frame]) => ({ stripe, frame }));
                if (!this._planar.render(stripes, this._stripeHeight)) throw new Error('incomplete HEVC surface');
            } else {
                video = this._presentCanvasOrVideo(source);
            }
        } catch (error) {
            const reason = 'could not draw decoded stripe: ' + error.message;
            if (native) this._nativePresentationFailed(reason);
            else if (this._planar) this._planarFailed(reason);
            else this._decoderFailed(reason);
            return;
        }
        for (const [stripe, frame] of this._pending) {
            this._pending.delete(stripe);
            this._latestStripe[stripe] = this._pendingSource;
            this._latestStripeDon[stripe] = frame.timestamp;
            frame.close();
            this._firstStripes.add(stripe);
        }
        const fullPicture = this._firstStripes.size >= this._stripes;
        if (trace) trace.submitAt = performance.now();
        if (this._holding || video) return;
        if (native) {
            const ack = {source, fullPicture, stripes:nativeStripes};
            if (trace) ack.trace = trace;
            this._gpuAcks.push(ack);
            return;
        }
        if (this._decoderReplacement) {
            if (!fullPicture) return;
            try {
                this._ctx.drawImage(this._decoderReplacement.canvas, 0, 0);
            } catch (error) {
                this._decoderFailed('could not present WebCodecs output: ' + error.message);
                return;
            }
            this._decoderReplacement.canvas.width = 0;
            this._decoderReplacement = null;
        }
        this._picturePresented(source, fullPicture);
    }

    _presentCanvasOrVideo(source) {
        const frame = this._pending.get(0);
        // CSS clipping of the viewport is shared by both surfaces. A codec
        // visible raster that itself needs cropping still uses Canvas.
        const wholeAvc = this._allowAvcVideo && this._avcWebCodecs && !this._decoderReplacement && frame &&
            frame.displayWidth === this._canvas.width && frame.displayHeight === this._canvas.height &&
            frame.visibleRect?.width === frame.displayWidth && frame.visibleRect?.height === frame.displayHeight;
        const videoMode = wholeAvc && !this._wideGamut?.matches && avcVideoMode(frame.colorSpace,this._canvasOptions.colorSpace);
        if (videoMode && !this._videoPresenter && this._avcSlowDraws >= AVC_SLOW_DRAWS && this._fullShown) {
            this._startAvcVideo(videoMode);
        }
        if (this._videoPresenter) {
            if (this._videoPresenter.mode === videoMode) {
                const presenter = this._videoPresenter;
                const controlsPresentation = presenter.controlsPresentation;
                presenter.offer(frame.clone(), source);
                // The track may need a second frame to start playback. Keep
                // the Canvas current even if this is the final update.
                if (controlsPresentation) return true;
            } else {
                this._restoreAvcCanvas();
            }
        }
        const start = videoMode ? performance.now() : 0;
        for (const [stripe, picture] of this._pending) this._drawStripe(picture, stripe);
        this._avcSlowDraws = videoMode && performance.now() - start >= AVC_SLOW_DRAW_MS ? this._avcSlowDraws + 1 : 0;
        return false;
    }

    _startAvcVideo(mode) {
        try {
            const presenter = new AvcVideoPresenter(this._canvas, mode, () => {
                presenter.video.style.visibility = 'visible';
                this._canvas.style.visibility = 'hidden';
                this.stats.renderer = 'Video compositor';
            }, source => {
                this._picturePresented(source, true);
            }, latest => this._restoreAvcCanvas(latest));
            this._videoPresenter = presenter;
            this._align();
        } catch (_) {
            this._allowAvcVideo = false;
        }
    }

    _restoreAvcCanvas(latest) {
        const presenter = this._videoPresenter;
        this._videoPresenter = null;
        this._allowAvcVideo = false;
        try {
            if (latest) this._drawStripe(latest.frame, 0);
            this._canvas.style.visibility = 'visible';
            this.stats.renderer = 'Canvas 2D';
            if (latest) this._picturePresented(latest.source, true);
        } catch (error) {
            this._decoderFailed('could not restore Canvas output: ' + error.message);
        } finally {
            presenter?.close();
        }
    }

    // A fitted SurfaceView presents independently of WebView. Keep its
    // existing DPI poll deadline through a burst of consecutive pictures.
    // Explicit viewport, visibility and layout events still wake immediately.
    _canUseSurfacePoll(source) {
        const now = performance.now();
        const gap = now - (this._surfaceCommitAt ?? -Infinity);
        this._surfaceCommitAt = now;
        if (gap >= FITTED_VIEW_POLL_MS || this._layoutCheck == null || !this._fullShown ||
            this._holding || this._nativeRevealing || this._gpuLayoutDirty || this._gpuTransitions?.size ||
            this._catchUpSource !== null || this._lastPresentedCapture === null ||
            source !== this._lastPresentedCapture + 1 || document.hidden) return false;
        const layout = this.stats.nativeLayout;
        const ack = layout?.acknowledgement, rect = layout?.latest?.rect;
        // Zoom and IME panning can clip an otherwise full framebuffer.
        return ack?.visible && ack.current && ack.count === this._gpuPlacementId && rect?.length === 8 &&
            rect[0] === rect[4] && rect[1] === rect[5] && rect[2] === rect[6] && rect[3] === rect[7];
    }

    _picturePresented(source, fullPicture, nativeStripes, trace) {
        if (trace) trace.nativeAckAt = performance.now();
        this.stats.commits++;
        // Count all commits. paintedRefreshes counts only observed WebView
        // refreshes, while Android reports native surface updates separately.
        const poll = this._androidAvc && this._gpuAvc && this._stripes === 1 && nativeStripes && fullPicture &&
            this._decoder?.nativePresentation && this.stats.renderer === 'SurfaceView' && this._canUseSurfacePoll(source);
        if (!poll) this._requestWatch();
        const newNativeCapture = nativeStripes && (this._lastPresentedCapture === null || source > this._lastPresentedCapture);
        if (nativeStripes || this._canvasAvc()) {
            if (this._lastPresentedCapture !== null && source <= this._lastPresentedCapture) this.guardSparse();
            else {
                // A gap or a desktop rebuild invalidates the timing history.
                this._stableCaptures = this._fullShown && source === this._lastPresentedCapture + 1 &&
                    this._catchUpSource === null ? Math.min(STABLE_CAPTURES, this._stableCaptures + 1) : 0;
                this._lastPresentedCapture = source;
            }
        }
        if (newNativeCapture && nativeStripes.length === 1 && this._stripes > 1 && this._fullShown && this._catchUpSource === null) {
            const [stripe] = nativeStripes;
            const at = performance.now();
            const count = this._continuesSparseRun(source, stripe, at) ? this._sparseRun.count + 1 : 1;
            this._sparseRun = {source, stripe, at, count};
        } else {
            this._sparseRun = null;
        }
        if (fullPicture && this._nativeRevealing) this._nativeRevealing.fullPicture = true;
        if (this._catchUpSource !== null && source >= this._catchUpSource) this._catchUpSource = null;
        if (!this._painted && (!this._waitForFullPicture || fullPicture)) {
            this._pendingReveal = {fullPicture, native: !!nativeStripes};
            this.revealPendingPicture();
            return;
        }
        if (this._painted && !this._nativeRevealing) this._confirmFullPicture(fullPicture);
    }

    get waitingForReveal() { return !!this._pendingReveal; }

    revealPendingPicture() {
        const picture = this._pendingReveal;
        if (!picture || this._closed || this._holding || this._beforeReveal?.() === false) return;
        this._pendingReveal = null;
        this._painted = true;
        // Present above the held canvas before it is disposed next frame.
        this._canvas.parentElement?.append(this._canvas);
        if (picture.native) this._nativeRevealing = {fullPicture:picture.fullPicture};
        this._align();
        if (picture.native) return;
        this._canvas.style.visibility = 'visible';
        this._onFirstFrame();
        this._confirmFullPicture(picture.fullPicture);
    }

    _confirmFullPicture(fullPicture) {
        if (!this._fullShown && fullPicture) {
            this._fullShown = true;
            this._hevcFallbackReason = undefined;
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
        const context = this._decoderReplacement?.context ??
            (this._ctx ??= this._canvas.getContext('2d', this._canvasOptions));
        if (!context) throw new Error('canvas rendering is unavailable');
        if (width === frame.displayWidth && height === frame.displayHeight &&
            width === pixelWidth && height === pixelHeight) {
            context.drawImage(frame, 0, top);
            return;
        }
        // A VideoFrame's Canvas source coordinates already address its
        // visible rectangle, scaled to the declared display size. Preserve
        // the raster dimensions of ARD and never copy codec padding.
        context.drawImage(frame, 0, 0, width * frame.displayWidth / pixelWidth,
                          height * frame.displayHeight / pixelHeight, 0, top, width, height);
    }

    _catchUpHevc(decoder, source) {
        const android = AndroidAvc && decoder instanceof AndroidAvc;
        const striped = android && this._stripes > 1;
        if (!this._hasCompleteSurface() || this._catchUpSource !== null || source !== this._latestSource ||
            decoder.processingQueueSize < (android ? 5 * this._stripes : CATCH_UP_AFTER_PICTURES)) return;
        // A group of fresh packets is common on a fast LAN. Allow it to
        // drain normally unless the queue already holds about 13 captures.
        const queued = decoder.processingQueueSize;
        const age = queued < 52 ? decoder.transportStats.oldestQueuedAgeMs : Infinity;
        if (age < (android ? 80 : 110)) return;
        // With five single-band pictures pending, jumping to the newest
        // skips four consecutive display opportunities. Keep the next
        // complete picture after one or two skips. A queue of 12 pictures
        // or 200 ms (12 periods at 60 Hz) still calls for a full catch-up.
        const single = android && this._stripes === 1 && queued < 12 && age < 200;
        if (single || (striped && queued < 64)) {
            // In sustained overload, jumping all the way to the newest
            // capture on every ACK can starve the display. Keep a steady
            // cadence by skipping one or two complete desktops at a time.
            const masks = new Map();
            for (const [don, frame] of this._sourceOf) {
                masks.set(frame, (masks.get(frame) || 0) | (1 << this._stripeOf.get(don)));
            }
            const ordered = [...masks.keys()].sort((a, b) => a - b);
            const skip = queued < 8 * this._stripes ? 1 : 2;
            source = ordered.find((frame, i) => i >= skip && masks.get(frame) === (1 << this._stripes) - 1) ?? source;
        }
        const covered = new Set(this._captures.get(source)?.frames.keys());
        const obsolete = [];
        for (const [don, capture] of this._sourceOf) {
            if (capture === source) covered.add(this._stripeOf.get(don));
            else if (capture < source) obsolete.push(don);
        }
        // Only a known whole future desktop may replace older dirty updates.
        // Every AU still reaches the single ordered codec reference chain.
        if (covered.size !== this._stripes || !decoder.omitDisplay(obsolete).size) return;
        this.guardSparse();
        this._catchUpSource = this._minimumSource = source;
        this.stats.catchUps = (this.stats.catchUps || 0) + 1;
        for (const [capture, group] of this._captures) {
            if (capture >= source) continue;
            for (const frame of this._takeCapture(capture, group).values()) frame.close();
        }
    }

    // One picture from the assembler: { don, stripe, key, data }.
    push(picture, owned = false) {
        if (this._closed || this._holding) return;
        try {
            const avc = picture.codec === 'h264';
            const idr = avc && picture.key && hasAvcIdr(picture.data);
            // The striping of the network transport does not split the codec
            // reference chain. Apple starts the ordered stream with one IDR
            // followed by non-IDR intra/inter pictures from other SSRCs.
            let decoder = this._decoder;
            if (idr && decoder instanceof NativeAvc) {
                const codec = avcStartupCodec(picture.data);
                if (codec) decoder = this._upgradeAvc(codec);
            } else if (!decoder) {
                // Decoding can only start at a key picture, which carries
                // the parameter sets that name the codec.
                if (!picture.key) {
                    if (avc) this.stats.waitingForIdr = (this.stats.waitingForIdr || 0) + 1;
                    this.stats.dropped++;
                    return;
                }
                const codec = avc ? avcStartupCodec(picture.data) : codecFromAnnexB(picture.data) || DEFAULT_CODEC;
                if (!codec) { this.stats.dropped++; return; }
                if (avc && idr && this._androidAvc) {
                    this._gpuAvc = true;
                    decoder = this._configureNative(AndroidAvc);
                } else if (avc && !idr) {
                    if (!this._allowNativeAvc || !window.ipc) {
                        this.stats.waitingForIdr = (this.stats.waitingForIdr || 0) + 1;
                        this._awaitingAvcIdr = true;
                        this.stats.dropped++;
                        return;
                    }
                    decoder = this._configureNative(NativeAvc);
                } else if (!avc) {
                    // The RTP assembler leaves HEVC implicit and marks only AVC.
                    this._hevcFallbackReason = hevcFallback.get(this._target);
                    hevcFallback.delete(this._target);
                    decoder = nativeHevcAvailable && !this._hevcFallbackReason ?
                        this._configureNative(NativeHevc) : this._configure(codec);
                } else {
                    // Never open a cold native AVC socket from the first IDR.
                    // A late driver, resize or changed display goes directly
                    // to WebCodecs with the very same compressed picture.
                    this._gpuAvc = this._allowGpu && NativeHevc.matchesAvc(this._preparedNative, {
                        width:this._canvas.width, height:this._canvas.height, stripes:this._stripes,
                        wide:this._canvasOptions.colorSpace === 'display-p3',
                    });
                    decoder = this._gpuAvc ? this._configureNative(NativeHevc) : this._configure(codec);
                }
                this.stats.decoder = AndroidAvc && decoder instanceof AndroidAvc ? 'MediaCodec' :
                    decoder instanceof NativeAvc ? 'OpenH264' :
                    decoder instanceof NativeHevc ? 'NVDEC' : 'WebCodecs';
                this._preparedNative?.close();
                this._preparedNative = null;
                this._decoder = decoder;
                this._awaitingAvcIdr = false;
            }
            this._stripeOf.set(picture.don, picture.stripe);
            const reference = this._latestSource ?? picture.frame;
            const source = extendSeq(reference, picture.frame);
            this._latestSource = Math.max(reference, source);
            if (this.stripeTrace && !this._captures.has(source)) {
                const {arrivals} = this.stripeTrace;
                const at = picture.firstAt ?? performance.now();
                arrivals.set(source, Math.min(arrivals.get(source) ?? at, at));
                if (arrivals.size > 128) arrivals.delete(arrivals.keys().next().value);
            }
            this._sourceOf.set(picture.don, source);
            if (decoder instanceof NativeAvc || decoder instanceof NativeHevc || (AndroidAvc && decoder instanceof AndroidAvc)) {
                const submittedAt = decoder.submit(picture, owned);
                this.stats.submitted++;
                if (!(decoder instanceof NativeAvc)) this._catchUpHevc(decoder, source);
                if (this._stripes === 1 && AndroidAvc && decoder instanceof AndroidAvc) {
                    decoder.recoverBurst(source, picture.don, submittedAt);
                }
                return;
            }
            const chunk = {
                type: (avc ? idr : picture.key) ? 'key' : 'delta',
                timestamp: picture.don,
                data: picture.data,
            };
            // Only the assembler's private Annex B allocation can be
            // transferred. Shared packets and caller-owned views stay intact.
            const bytes = picture.data;
            if (avc && owned && bytes?.buffer instanceof ArrayBuffer &&
                bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
                chunk.transfer = [bytes.buffer];
            }
            decoder.decode(new EncodedVideoChunk(chunk));
            this.stats.submitted++;
        } catch (e) {
            if (this._androidAvc && this._fullShown && e.cause === 'gpu-pressure') this._decoderFailed(e.message, 'gpu-pressure');
            else if (this._decoder?.nativePresentation && (!this._fullShown || this._androidAvc)) this._nativePresentationFailed('decode: ' + e.message);
            else this._decoderFailed('decode: ' + e.message, e instanceof HevcQueuePressure ? 'gpu-pressure' : undefined);
        }
    }

    // Unfinished decoder work. Native decoders report when they are holding a
    // decoded picture for ordering. Such a tail may need future input, so the
    // session's media/picture watchdogs and the decoder's pending limit still apply.
    get backlog() {
        if (this._decoder instanceof NativeAvc || this._decoder instanceof NativeHevc || (AndroidAvc && this._decoder instanceof AndroidAvc)) {
            return this._decoder.processingQueueSize + (this._gpuAcks?.length ?? 0);
        }
        // WebCodecs dequeues work when it hands it to the codec. The codec
        // may still owe all those output frames, even with an empty queue.
        return Math.max(this._stripeOf.size, this._decoder?.decodeQueueSize || 0);
    }

    get holding() { return this._holding; }

    // Always inspect the decoded picture, never the overlaid local cursor
    // or another window. Coordinates are in backing pixels on both paths.
    cursorPatch(x, y) {
        if (!this._fullShown || this._closed || this._holding || this._nativeRevealing ||
            this._decoderReplacement || x < 0 || y < 0 ||
            x + 64 > this._canvas.width || y + 64 > this._canvas.height) return null;
        if (this._decoder?.nativePresentation) return this._decoder.cursorPatch(x, y);
        const source = this._videoPresenter?.controlsPresentation ? this._videoPresenter.video : this._canvas;
        const scratch = new OffscreenCanvas(64, 64).getContext('2d', {willReadFrequently:true});
        scratch.drawImage(source, x, y, 64, 64, 0, 0, 64, 64);
        const rgba = scratch.getImageData(0, 0, 64, 64).data;
        const luma = new Uint8Array(4096);
        for (let i = 0, j = 0; i < luma.length; i++, j += 4) {
            luma[i] = (54 * rgba[j] + 183 * rgba[j + 1] + 19 * rgba[j + 2]) >> 8;
        }
        return luma;
    }
    get awaitingAvcIdr() { return this._awaitingAvcIdr && !this._holding; }
    get decoderSwitchPending() { return Boolean(this._decoderReplacement); }

    _decoderFailed(reason, kind = 'decoder') {
        if (this._closed || this._holding) return;
        // A bad opening group may fail before WebCodecs outputs anything.
        // Retire its decoder and accept only a fresh IDR. Keep the same
        // negotiated stream, audio, framebuffer and first-picture deadline.
        if (kind === 'decoder' && this._avcWebCodecs && !this._allowNativeAvc && this._stripes === 4 &&
            this.stats.submitted > 0 && this.stats.decoded === 0 && this._requestAvcRefresh?.()) {
            this._requestAvcRefresh = null;
            this._discardDecoderOutput();
            this._latestSource = null;
            this._awaitingAvcIdr = true;
            return;
        }
        this.holdPicture();
        if (this._gpuAvc && kind === 'decoder') kind = 'presentation';
        if (this._androidAvc && this._gpuAvc && kind === 'presentation') AndroidAvc.disable(this._target);
        const first = this._hevcFallbackReason;
        this._onError(first ? first + ' (WebCodecs fallback: ' + reason + ')' : reason, kind);
    }

    // Keep the displayed canvas during recovery. No delayed output from
    // the broken prediction chain may change it after this point.
    holdPicture() {
        if (this._holding) return;
        this._holding = true;
        const presenter = this._videoPresenter;
        if (presenter?.ready) {
            presenter.hold();
        } else if (presenter) {
            // A track still warming up has never replaced the visible Canvas.
            presenter.close();
            this._videoPresenter = null;
        }
        this._preparedNative?.close();
        this._preparedNative = null;
        if (this._decoderReplacement) this._decoderReplacement.canvas.width = 0;
        this._decoderReplacement = null;
        this._discardDecoderOutput(true);
    }

    _discardDecoderOutput(keepNativePicture = false) {
        if (this.stripeTrace) this.enableStripeTrace();
        this._sparseRun = null;
        this._lastPresentedCapture = null;
        this._inputUntil = 0;
        this._lastMask = this._maskRun = 0;
        this._stableCaptures = 0;
        this._spreadMs = 0;
        for (const [source, capture] of this._captures) {
            for (const frame of this._takeCapture(source, capture).values()) frame.close();
        }
        for (const frame of this._pending.values()) frame.close();
        this._pending.clear();
        this._stripeOf.clear();
        this._sourceOf.clear();
        const decoder = this._decoder;
        this._decoder = null;
        if (this._gpuAcks) this._gpuAcks.length = 0;
        this._nativeRevealing = null;
        this._pendingReveal = null;
        if (decoder && decoder.state !== 'closed') {
            if (keepNativePicture && this._fullShown && decoder.nativePresentation) {
                decoder.holdGpu();
                this._heldGpu = decoder;
            } else decoder.close();
        }
    }

    close() {
        if (this._closed) return;
        this._closed = true;
        this.holdPicture();
        this._heldGpu?.close();
        this._heldGpu = null;
        this._gpuLayoutAbort?.abort();
        this._gpuUiObserver?.disconnect();
        this._observer.disconnect();
        window.removeEventListener('resize', this._align);
        if (window.Hu) window.removeEventListener('huviewport', this._align);
        clearTimeout(this._layoutCheck);
        if (this._watchId != null) cancelAnimationFrame(this._watchId);
        this._canvas.remove();
        this._videoPresenter?.close();
        this._videoPresenter = null;
        this._planar?.close();
        // A held frame remains intact until the new sink has taken over.
        // Release its backing store now, even if a late callback holds us.
        this._canvas.width = this._canvas.height = 0;
        this._ctx = this._planar = null;
    }
}
