import { desktopChannel } from './media.js';
import { pseudoEncodingArdCursorPos, pseudoEncodingArdCursorAlpha } from './ard/ard-constants.js';

// Mirror sustained, single-rectangle updates. The normal canvas is always
// current, so a mixed update, an unsupported display or a resize can take it
// back without a network refresh. Never display an incomplete FBU.
const MAX_PIXELS = 2097000; // RGBA plus header fits in one 8 MiB message
const MAX_DIMENSION = 8192; // Same per-axis limit as RawSurface.
const MIN_COOLDOWN = 3000;
const STABLE_MS = 5000;
const ACK_TIMEOUT = 500;
const WARMUP_LIMIT = 2000;
const HANDOFF_MS = 50;

function placement(target) {
    const r = target.getBoundingClientRect();
    const dpr = window.devicePixelRatio;
    const [x,y,right,bottom] = [r.left,r.top,r.right,r.bottom].map(v => Math.round(v * dpr));
    if (!(right > x && bottom > y && x >= 0 && y >= 0 &&
        right <= Math.round(window.innerWidth * dpr) && bottom <= Math.round(window.innerHeight * dpr))) return;
    for (let node = target; node; node = node.parentElement) {
        const style = getComputedStyle(node);
        if (style.display === 'none' || style.visibility !== 'visible' ||
            (node !== target && style.opacity === '0')) return;
    }
    return [x,y,right - x,bottom - y];
}

export function rawSurface(rfb) {
    const display = rfb._display;
    const target = display?._target;
    if (!window.Hu?.nativeRaw || !target || typeof window.HuMedia?.postMessage !== 'function' ||
        !display.blitCompleteRaw || typeof ResizeObserver !== 'function' || typeof MutationObserver !== 'function') return;

    // Ask the parser for the encoding of complete, single-rectangle FBUs only.
    rfb._FBU.singleEncoding = null;
    const pending = [];
    let channel, box, resize, mask, events, timer, patch;
    // A different remote resolution can still fit the same physical box.
    let seedWidth, seedHeight;
    const sameSize = () => target.width === seedWidth && target.height === seedHeight;
    let last = -Infinity, streak = 0, sent = 0, ack = 0, progress = 0;
    let closed = false, visible = false, started = 0, warmingSince = 0;
    let retryAt = 0, cooldown = MIN_COOLDOWN;
    const eligible = () => !document.hidden && rfb._ardEncryptionEnabled === true &&
        rfb._rfbConnectionState === 'connected' && !rfb._ardVirtualMediaPending &&
        !rfb._ardHp && !rfb._ardHpAllowed && !rfb._ardHpCompact &&
        target.width === rfb._fbWidth && target.height === rfb._fbHeight &&
        // A later display change can bring the same session back in range.
        target.width <= MAX_DIMENSION && target.height <= MAX_DIMENSION &&
        target.width * target.height <= MAX_PIXELS &&
        (!channel || sameSize()) &&
        !display._clipViewport && !display.pending();

    function release() {
        clearTimeout(timer);
        events?.abort();
        resize?.disconnect();
        mask?.disconnect();
        timer = events = resize = mask = patch = null;
        pending.length = sent = ack = streak = 0;
        visible = false;
        try { channel?.close(); } catch { /* the document may already be detached */ }
        channel = null;
    }

    function close() {
        closed = true;
        delete rfb._FBU.singleEncoding;
        release();
    }

    function pause() {
        // A resize, pan or mixed update can be transient. Avoid allocating
        // repeated full snapshots for rapidly alternating desktop encodings.
        const now = performance.now();
        if (visible && now - started >= STABLE_MS) cooldown = MIN_COOLDOWN;
        retryAt = now + cooldown;
        cooldown = Math.min(60000, cooldown * 2);
        release();
    }

    function changed() {
        if (!channel) return;
        const now = eligible() && placement(target);
        if (!now || now.some((v,i) => v !== box[i])) pause();
    }

    function watch() {
        timer = null;
        if (!channel || (visible && ack === sent)) return;
        // A hidden plane can keep swapping while the WebView is still
        // settling after a resize. Distinguish that from one stuck swap.
        // Give live progress a bounded warmup without revealing stale pixels.
        const now = performance.now();
        const remaining = progress + ACK_TIMEOUT - now;
        const left = visible ? remaining : Math.min(remaining, started + WARMUP_LIMIT - now);
        if (left > 0) timer = setTimeout(watch, Math.ceil(left));
        else if (ack === sent || remaining > 0) pause();
        else close();
    }

    function submit({x,y,image,updated}) {
        // A second queued EGL swap can add another entire refresh interval.
        // Keep the next patch replaceable until the outstanding swap finishes.
        if (sent !== ack) {
            const {width,height,data} = image;
            // A button highlight can arrive between two updates to a window.
            // Only drop pixels covered by the new opaque patch. Keep the
            // remaining regions in order, including partially covered ones.
            let reuse;
            for (let i = pending.length - 1; i >= 0; i--) {
                const old = pending[i];
                if (x > old.x || y > old.y || x + width < old.x + old.image.width ||
                    y + height < old.y + old.image.height) continue;
                if (old.image.data.length === data.length) reuse = old.image;
                pending.splice(i,1);
            }
            if (pending.length >= 2) return pause();
            if (reuse) reuse.data.set(data);
            pending.push({x,y,updated,image:reuse || {width,height,data:data.slice()}});
            return;
        }
        if (sent === ack) progress = performance.now();
        if (!visible) warmingSince = updated;
        if (!timer) timer = setTimeout(watch, ACK_TIMEOUT);
        channel.patch(++sent, x, y, image);
    }

    function receive(op, args) {
        if (closed) return;
        if (op === 5 && args.length === 1 && args[0] === 2) return pause();
        if (op !== 14 || args.length !== 1 || args[0] !== ack + 1 || ack >= sent) return close();
        // A swap can finish before the resize observer retires this texture.
        if (!sameSize()) return pause();
        progress = performance.now();
        try {
            // Do not unveil an uninitialized plane, even if a tab was hidden
            // or the keyboard moved the viewport while EGL was starting.
            ack++;
            // At 60 Hz a new patch can arrive during every round trip. Once
            // two incremental swaps have finished, allow one newer patch in
            // flight, but never reveal stale work or a local backlog.
            const recent = !visible && ack >= 3 && progress - warmingSince <= HANDOFF_MS;
            if (pending.length) submit(pending.shift());
            if (!visible && ack >= 2 && (ack === sent || (recent && ack + 1 === sent && !pending.length))) {
                changed();
                if (!channel) return;
                channel.show();
                visible = true;
            }
        } catch { close(); }
    }

    function start() {
        box = placement(target);
        if (!box) return pause();
        // The backing canvas can have translucent gaps which were already
        // blended on screen. Seed only from the actual, fully opaque viewport.
        const image = display._targetCtx.getImageData(0, 0, target.width, target.height);
        if (image.width !== target.width || image.height !== target.height) return close();
        for (let i = 3; i < image.data.length; i += 4) {
            if (image.data[i] !== 255) return pause();
        }
        events = new AbortController();
        const {signal} = events;
        window.addEventListener('resize', changed, {signal});
        window.addEventListener('huviewport', changed, {signal});
        window.addEventListener('pagehide', close, {signal});
        document.addEventListener('visibilitychange', changed, {signal});
        document.addEventListener('scroll', changed, {signal, capture:true});
        resize = new ResizeObserver(changed);
        resize.observe(target);
        mask = new MutationObserver(changed);
        for (let node = target; node; node = node.parentElement) {
            mask.observe(node, {attributes:true, attributeFilter:['class','style','width','height']});
        }
        seedWidth = image.width;
        seedHeight = image.height;
        channel = desktopChannel(target, receive);
        channel.open(box);
        started = performance.now();
        submit({x:0, y:0, image, updated:started});
    }

    return {
        get visible() { return !closed && visible; },
        // Borrowed only until the synchronous end of this single-rect update.
        tile(x,y,image) { if (!closed) patch = {x,y,image}; },
        complete(now) {
            if (closed) return;
            const next = patch;
            patch = null;
            // ARD cursor-only messages update the separate pointer overlay.
            // Neither count them as desktop motion nor break a run of RAW
            // patches. Mixed updates and unknown metadata still fall back.
            const {totalRects, singleEncoding} = rfb._FBU;
            if (!next && totalRects === 1 && rfb._rfbAppleARD &&
                (singleEncoding === pseudoEncodingArdCursorPos || singleEncoding === pseudoEncodingArdCursorAlpha) &&
                eligible()) return changed();
            if (now < retryAt || !next || totalRects !== 1 || !eligible()) {
                if (channel) pause();
                streak = 0;
                return;
            }
            try {
                if (channel) {
                    next.updated = now;
                    return submit(next);
                }
                // Avoid readback and a new layer for sporadic desktop changes.
                streak = now - last <= 65 ? streak + 1 : 1;
                last = now;
                if (streak === 8) start();
            } catch { close(); }
        },
        close,
    };
}
