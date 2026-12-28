// Android owns touch, physical keys, pointer capture and the IME. Send already mapped
// keysyms to the shared encrypted RFB path, without generating duplicate DOM events.
const COMMAND = 0xffeb;
const clamp = (n, low, high) => Math.min(high, Math.max(low, n));
const within = (n, limit) => clamp(n, 0, Math.max(0, limit - .01));
const viewport = () => ({w: window.innerWidth, h: window.innerHeight});

function writable(rfb) {
    return !!rfb?._rfbAppleARD && rfb._rfbConnectionState === 'connected' &&
        rfb._ardEncryptionEnabled && !rfb.viewOnly && !rfb._ardVirtualMediaPending;
}

// The extended ServerInit command bitmap is MSB first. Command 23 is the
// Apple input family used for both precise scrolling and trackpad gestures.
function supportsMagnify(rfb) {
    return !!(rfb?._rfbAppleARD && (rfb._ardCapabilityBitmap?.[2] & 1));
}

// The Mac needs a complete two-finger series around the magnify phases.
// Send each boundary and its enclosed event(s) in one encrypted RFB flush.
// Wire reference: OpenScreens, docs/apple-screen-sharing-notes.md, Trackpad gestures.
const BEGAN = 1, CHANGED = 2, ENDED = 4, CANCELLED = 8;
function sendMagnify(sock, {x,y}, phase, ratio) {
    const start = phase === BEGAN, finish = phase === ENDED || phase === CANCELLED;
    const bytes = new Uint8Array((start || finish ? 16 : 0) + (start && ratio !== 1 ? 72 : 36));
    const view = new DataView(bytes.buffer);
    let offset = 0;
    function header(size, version, subtype) {
        view.setUint8(offset, 23);
        view.setUint16(offset + 2, size - 4);
        view.setUint16(offset + 4, version);
        view.setUint16(offset + 6, subtype);
    }
    function series(kind) {
        header(16, 1, kind);
        view.setUint32(offset + 8, 6); // two-finger series, including for a pinch
        view.setUint16(offset + 12, x);
        view.setUint16(offset + 14, y);
        offset += 16;
    }
    function magnify(state, delta) {
        header(36, 2, 3);
        view.setFloat64(offset + 8, delta); // fractional change since previous sample
        view.setUint16(offset + 16, x);
        view.setUint16(offset + 18, y);
        // Both fields are big-endian u64. The upper halves remain zero.
        view.setUint32(offset + 24, state);
        view.setUint32(offset + 32, 4);
        offset += 36;
    }
    if (start) {
        series(1);
        magnify(BEGAN, 0);
    }
    if (!finish && ratio !== 1) magnify(CHANGED, ratio - 1);
    if (finish) {
        magnify(phase, 0);
        series(2);
    }
    if (offset) {
        sock.sQpushBytes(bytes);
        sock.flush();
    }
}

// CursorAlpha can supply a predefined ID or a custom I-beam. Only inspect the tiny
// cursor bitmap. No desktop pixels, accessibility tree, or entered text are read.
export function textCursor(rfb) {
    const id = rfb._ardCurrentCursorId;
    if (id === 1 || ['text','vertical-text'].includes(rfb._canvas?.style?.cursor)) return true;
    if (id >= 0 && id < 1000) return false;
    const {w, h, hotx, hoty, rgbaPixels: rgba} = rfb._cursorImage || {};
    if (!(w > 2 && h > 8 && w <= 128 && h <= 128 && rgba?.length === w * h * 4)) return false;
    let top = h, bottom = -1, left = w, right = -1;
    const widths = [];
    for (let y = 0; y < h; y++) {
        let from = w, to = -1;
        for (let x = 0; x < w; x++) {
            if (rgba[(y * w + x) * 4 + 3] < 128) continue;
            from = Math.min(from, x);
            to = x;
        }
        if (to < 0) continue;
        top = Math.min(top, y);
        bottom = y;
        left = Math.min(left, from);
        right = Math.max(right, to);
        widths[y] = to - from + 1;
    }
    const width = right - left + 1, height = bottom - top + 1;
    if (width < 3 || height < 9 || height < width * 1.45 ||
        Math.abs(hotx - (left + right) / 2) > width * .3 ||
        Math.abs(hoty - (top + bottom) / 2) > height * .28) return false;
    const edge = Math.ceil(height * .24);
    let head = 0, foot = 0;
    for (let y = top; y <= bottom; y++) {
        if (!widths[y]) return false;
        if (y < top + edge) head = Math.max(head, widths[y]);
        else if (y > bottom - edge) foot = Math.max(foot, widths[y]);
        else if (widths[y] > width * .65) return false;
    }
    return Math.min(head, foot) >= width * .7;
}

// Apple ARD's predefined CursorAlpha IDs. A captured or hidden Android pointer cannot
// show CSS cursors, so retain the hotspot and affordance in our local overlay.
const systemPointers = [
    [2,2,'M2 2L2 19L6.4 15L10 22L13.5 20.2L10 13.5L16.5 13.2Z'],
    [12,12,'M9 3H15 M12 3V21 M9 21H15'],
    [12,12,'M2 12H22 M12 2V22'],
    [12,12,'M5 11V8Q5 5 8 6Q9 3 12 5Q15 3 16 6Q19 5 20 9V15L17 20H8L3 13Q2 10 5 11Z'],
    [12,12,'M6 12L4 6Q4 4 6 4L9 9V3Q10 1 12 3L13 9L15 4Q17 2 18 5L17 10L20 8Q22 8 21 11L18 19L15 21H9L3 15Q1 12 4 11Z'],
    [9,3,'M8 13V4Q8 1 11 3L12 10Q14 8 16 10Q19 9 20 12V16L17 21H9L3 14Q2 11 5 11Z'],
    [12,12,'M5 3H19 M5 21H19 M7 3V7L17 17V21 M17 3V7L7 17V21'],
    [12,12,'M7 8C7 1 18 1 18 8Q18 11 14 13Q12 14 12 16 M12 20V21'],
    [12,12,'M21 12A9 9 0 1 0 3 12A9 9 0 1 0 21 12 M6 6L18 18'],
    [12,12,'M2 12H22 M12 2V22 M9 5L12 2L15 5 M9 19L12 22L15 19 M5 9L2 12L5 15 M19 9L22 12L19 15'],
    [12,12,'M12 3V21 M8 7L12 3L16 7 M8 17L12 21L16 17'],
    [12,12,'M3 12H21 M7 8L3 12L7 16 M17 8L21 12L17 16'],
];

class LocalCursor {
    constructor(rfb, refresh) {
        this.rfb = rfb;
        const node = document.createElement('canvas');
        node.className = 'huCursor';
        node.hidden = true;
        Object.assign(node.style, {
            position:'fixed', top:0, left:0, zIndex:65534, pointerEvents:'none',
        });
        this.node = node;
        document.body.appendChild(node);
        // The original software cursor only receives DOM pointer events. Hide its
        // canvas while the Android overlay renders the same hotspot and bitmap.
        this.original = rfb._cursor?._canvas;
        if (this.original) this.original.style.display = 'none';
        this.observer = new MutationObserver(refresh);
        this.observer.observe(rfb._canvas, {attributes:true, attributeFilter:['style','width','height']});
        if (this.original) this.observer.observe(this.original, {attributes:true, attributeFilter:['width','height']});
    }

    move(x, y) {
        const {node, rfb} = this;
        node.hidden = rfb.viewOnly || rfb._ardCursorVisible === false || !!rfb._ardHideLocalCursorInHp?.();
        if (node.hidden) return;
        const id = rfb._ardCurrentCursorId;
        if (id !== this.id || rfb._cursorImage !== this.image || !this.drawn) {
            this.id = id;
            this.image = rfb._cursorImage;
            this.drawn = true;
            this.draw();
        }
        node.style.transform = 'translate3d(' + (x - this.hotX) + 'px,' + (y - this.hotY) + 'px,0)';
    }

    draw() {
        const {node, id} = this;
        const {w, h, hotx, hoty, rgbaPixels: rgba} = this.image || {};
        if (!(id >= 0 && id < 1000) && w > 0 && h > 0 && w <= 256 && h <= 256 &&
            rgba?.length === w * h * 4 && rgba.some((v, i) => i % 4 === 3 && v > 48)) {
            const scale = Math.min(1, 30 / Math.max(w,h));
            node.width = w;
            node.height = h;
            node.style.width = w * scale + 'px';
            node.style.height = h * scale + 'px';
            this.hotX = hotx * scale;
            this.hotY = hoty * scale;
            node.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(rgba), w, h), 0, 0);
            return;
        }
        const [hotX,hotY,shape] = systemPointers[id] ?? systemPointers[0];
        node.width = node.height = 48;
        node.style.width = node.style.height = '24px';
        this.hotX = hotX;
        this.hotY = hotY;
        const c = node.getContext('2d');
        c.scale(2, 2);
        c.lineJoin = 'round';
        c.lineCap = 'round';
        const path = new Path2D(shape);
        c.strokeStyle = 'white';
        c.lineWidth = shape.endsWith('Z') ? 2.8 : 3.6;
        c.stroke(path);
        c.strokeStyle = '#111';
        c.lineWidth = 1.35;
        c.stroke(path);
        if (shape.endsWith('Z')) c.fill(path);
    }

    close() {
        this.observer.disconnect();
        this.node.remove();
        if (this.original) this.original.style.display = '';
    }
}

/** Pointer coordinates are fractions of the remote desktop, independent of zoom and DPR. */
class Desktop {
    constructor(rfb, valid) {
        this.rfb = rfb;
        this.valid = valid;
        this.x = this.y = .5;
        this.buttons = this.inset = this.pan = 0;
        this.zoom = 1;
        this.inside = true;
        this.previousInterval = rfb._mouseMoveInterval;
        // InputPipe already coalesces high-rate motion and flushes before button edges.
        rfb._mouseMoveInterval = 0;
        rfb._canvas.style.flexShrink = '0';
        let width = rfb._fbWidth, height = rfb._fbHeight;
        this.resize = () => {
            this.finishMagnify(CANCELLED);
            width = rfb._fbWidth;
            height = rfb._fbHeight;
            if (this.zoom !== 1) {
                this.zoom = 1;
                this.rfb.scaleViewport = true;
                this.rfb._screen.scrollLeft = this.rfb._screen.scrollTop = 0;
            }
            this.place(true);
        };
        // DisplayInfo announces before noVNC resizes, DisplayInfo2 afterwards.
        // Compare the applied desktop size, not the reported monitor list.
        // HP changes input geometry only after its replacement picture arrives.
        const standard = () => !rfb._ardHp && !rfb._ardHpAllowed && !rfb._ardHpCompact &&
            !rfb._ardVirtualMediaPending && !rfb._ardHpPendingResize;
        const resized = () => width !== rfb._fbWidth || height !== rfb._fbHeight;
        // Standard DesktopSize (-223) updates canvas attributes without an
        // arddisplayinfo event. No observer runs for ordinary pixel writes.
        this.cursor = new LocalCursor(rfb, () => {
            if (!this.displayInfo) return;
            if (resized() && standard() && rfb._fbWidth > 0 && rfb._fbHeight > 0) return this.resize();
            this.paint();
        });
        this.displayInfo = () => {
            if (!standard()) return;
            const zoom = this.zoom, scale = rfb._display.scale;
            const {scrollLeft, scrollTop} = rfb._screen;
            queueMicrotask(() => {
                if (!this.displayInfo || !standard() || !(rfb._fbWidth > 0 && rfb._fbHeight > 0)) return;
                if (resized()) return this.resize();
                // Legacy DisplayInfo calls _resize even at the same size. It
                // forces unscaled pixels and can clamp the scroll offsets.
                if (zoom > 1 && zoom === this.zoom && scale !== 1 && rfb._display.scale === 1) {
                    rfb._display.scale = scale;
                    rfb._screen.scrollLeft = scrollLeft;
                    rfb._screen.scrollTop = scrollTop;
                    this.paint();
                }
            });
        };
        window.addEventListener('resize', this.resize);
        rfb.addEventListener('arddisplayinfo', this.displayInfo);
        rfb.addEventListener('ardhpresized', this.resize);
        this.paint();
    }

    close() {
        this.release();
        this.cursor.close();
        this.rfb._mouseMoveInterval = this.previousInterval;
        window.removeEventListener('resize', this.resize);
        this.rfb.removeEventListener('arddisplayinfo', this.displayInfo);
        this.displayInfo = null;
        this.rfb.removeEventListener('ardhpresized', this.resize);
    }

    release() {
        this.finishMagnify(CANCELLED);
        clearTimeout(this.check);
        if (this.buttons && writable(this.rfb)) {
            const {x,y} = this.point();
            this.rfb._handleMouseButton(x,y,0);
        }
        this.buttons = 0;
    }

    point() {
        const box = this.rfb._canvas.getBoundingClientRect();
        const x = within(this.x * box.width, box.width), y = within(this.y * box.height, box.height);
        return {x, y, clientX:box.left + x, clientY:box.top + y};
    }

    paint(point = this.point()) {
        this.cursor.move(point.clientX, point.clientY);
    }

    // adjustNothing avoids a spurious virtual-display resize on every IME animation.
    // Translate only the local viewport to reveal the focused line above the keyboard.
    setInset(fraction) {
        this.inset = clamp(fraction, 0, .95);
        this.place(true);
    }

    place(force) {
        const screen = this.rfb._screen;
        const {w,h} = viewport();
        const {clientX, clientY} = this.point();
        const covered = this.inset * h;
        let changed = force;
        if (this.zoom > 1) {
            // Follow the trackpad pointer beyond the visible part of a zoomed viewport.
            const dx = clientX - clamp(clientX, 3, w - 3);
            const dy = clientY + this.pan - clamp(clientY + this.pan, 3, h - 3);
            if (dx || dy) {
                screen.scrollLeft += dx;
                screen.scrollTop += dy;
                changed = true;
            }
        }
        const box = this.rfb._canvas.getBoundingClientRect();
        const top = box.top + this.pan;
        const visible = h - covered;
        const y = top + within(this.y * box.height, box.height);
        const margin = Math.min(48, visible * .18);
        // With a landscape Mac desktop on a portrait phone there's often
        // enough letterbox space to keep the whole picture above the IME.
        // Larger desktops follow the cursor without exposing empty margins.
        let offset = this.pan;
        if (this.zoom === 1 && covered > 0 && box.height > 0 && box.height <= visible) {
            offset = top - (visible - box.height) / 2;
        } else {
            offset = clamp(offset, y - (visible - margin), y - margin);
            if (this.zoom === 1 && covered > 0 && box.height > visible) {
                offset = clamp(offset, top, top + box.height - visible);
            }
        }
        offset = Math.round(clamp(offset, 0, covered));
        if (this.pan !== offset) {
            this.pan = offset;
            screen.style.transform = offset ? 'translateY(-' + offset + 'px)' : '';
            changed = true;
        }
        if (changed) window.dispatchEvent(new Event('huviewport'));
        this.paint();
    }

    move(dx, dy, relative) {
        const {w,h} = viewport();
        const box = this.rfb._canvas.getBoundingClientRect();
        if (!box.width || !box.height) return;
        const x = (relative ? this.x * box.width : -box.left) + dx * w;
        const y = (relative ? this.y * box.height : -box.top) + dy * h;
        this.inside = relative || (x >= 0 && x <= box.width && y >= 0 && y <= box.height);
        this.x = clamp(x / box.width, 0, 1);
        this.y = clamp(y / box.height, 0, 1);
        if (relative && (this.zoom > 1 || this.inset)) this.place(false);
        const point = this.point();
        this.rfb._handleMouseMove(point.x, point.y);
        this.paint(point);
    }

    button(mask) {
        if (mask === this.buttons || (mask && !this.inside && !this.buttons)) return;
        const {x,y} = this.point();
        const previous = this.buttons;
        this.buttons = mask;
        this.rfb._handleMouseButton(x, y, mask);
        if (mask === 1) this.press = {x,y,time:performance.now()};
        if (previous === 1 && !mask && this.press &&
            performance.now() - this.press.time < 450 && Math.hypot(this.press.x-x, this.press.y-y) < 8) {
            clearTimeout(this.check);
            // Wait for the remote cursor-shape response. Hover alone never opens the IME.
            this.check = setTimeout(() => {
                if (this.valid() && !this.buttons) window.Hu?.keyboard(textCursor(this.rfb));
            }, 180);
        }
    }

    wheel(dx, dy) {
        if (!this.inside) return;
        const {clientX,clientY} = this.point();
        this.rfb._handleWheel({
            clientX, clientY, deltaX:dx, deltaY:dy, deltaMode:0,
            stopPropagation(){}, preventDefault(){},
        });
    }

    magnify(phase, ratio) {
        const rfb = this.rfb;
        if (phase === ENDED || phase === CANCELLED) return this.finishMagnify(phase);
        if (!supportsMagnify(rfb) || rfb._ardHpPendingResize || this.buttons || !this.inside) {
            return this.finishMagnify(CANCELLED);
        }
        if (phase === BEGAN) {
            this.finishMagnify(CANCELLED);
            const {x,y} = this.point();
            // Reuse the mouse mapping, including Retina and virtual-display
            // scaling. Keep the original cursor location until both fingers lift.
            const point = rfb._pointerPosition(x,y);
            if (![point.x,point.y].every(v => Number.isFinite(v) && v >= 0 && v < 65536)) return;
            this.magnifyAnchor = point;
        }
        if (this.magnifyAnchor) sendMagnify(rfb._sock, this.magnifyAnchor, phase, ratio);
    }

    finishMagnify(phase) {
        const anchor = this.magnifyAnchor;
        this.magnifyAnchor = null;
        if (anchor && writable(this.rfb)) sendMagnify(this.rfb._sock, anchor, phase, 1);
    }

    zoomAtPointer(ratio) {
        // A captured pad reports hardware contact locations, unrelated to screen coordinates.
        const {clientX, clientY} = this.point(), {w, h} = viewport();
        if (w > 0 && h > 0) this.pinch(clientX / w, clientY / h, clientX / w, clientY / h, ratio);
    }

    pinch(x, y, nextX, nextY, ratio) {
        const rfb = this.rfb, screen = rfb._screen;
        const {w,h} = viewport();
        const before = rfb._canvas.getBoundingClientRect();
        if (!before.width || !before.height || ratio <= 0) return;
        const fx = (x * w - before.left) / before.width, fy = (y * h - before.top) / before.height;
        const zoom = clamp(this.zoom * ratio, 1, 6);
        if (zoom === 1) {
            if (this.zoom === 1) return;
            rfb.scaleViewport = true;
            screen.scrollLeft = screen.scrollTop = 0;
        } else {
            const scale = rfb._display.scale * zoom / this.zoom;
            if (this.zoom === 1) rfb.scaleViewport = false;
            rfb._display.scale = scale;
            const after = rfb._canvas.getBoundingClientRect();
            screen.scrollLeft += fx * after.width + after.left - nextX * w;
            screen.scrollTop += fy * after.height + after.top - nextY * h;
        }
        this.zoom = zoom;
        window.dispatchEvent(new Event('huviewport'));
        this.paint();
    }
}

export function installInput(UI, {beforePaste, afterCopy, beforeCopy} = {}) {
    let rfb, desktop, pending, timeout, epoch = 0;
    const held = new Set();
    const copies = new Set();
    const valid = () => UI.connected && rfb === UI.rfb && writable(rfb) && !document.hidden;

    function release() {
        epoch++;
        clearTimeout(timeout);
        if (pending) for (const item of pending.queue) {
            if (item.issuedAt !== undefined) beforeCopy?.(rfb, item.issuedAt, false);
        }
        pending = null;
        desktop?.release();
        if (writable(rfb)) {
            for (const sym of [...held].reverse()) rfb.sendKey(sym, '', false);
        }
        held.clear();
        copies.clear();
    }

    function attach() {
        if (rfb === UI.rfb || !UI.rfb) return;
        release();
        desktop?.close();
        rfb = UI.rfb;
        desktop = new Desktop(rfb, valid);
        window.Hu?.post?.('trackpad', {magnify:supportsMagnify(rfb)});
        const current = rfb;
        current.addEventListener('disconnect', () => {
            if (rfb !== current) return;
            release();
            desktop.close();
            desktop = rfb = null;
        }, {once:true});
    }

    function sendKey(key) {
        const sym = Math.abs(key), down = key > 0;
        if (down) held.add(sym);
        else if (!held.delete(sym)) return;
        rfb.sendKey(sym, '', down);
        if (!down && copies.delete(sym)) afterCopy?.(rfb);
    }

    // Keep a registration with its original key batch across a pending paste.
    // Charge each key against the queue limit, even in a large native batch.
    function enqueue(item) {
        const size = item.kind === 'keys' ? item.keys.length : 1;
        if (!size) return false;
        if (pending.size + size > 4096) {
            release();
            return false;
        }
        pending.size += size;
        if (item.kind !== 'keys') pending.pointer = true;
        pending.queue.push(item);
        return true;
    }

    function pointer(kind, a, b, c, d, e) {
        // Do not replay a pinch from a paste queue after its target has changed.
        if (kind === 'magnify') {
            if (pending) return desktop.finishMagnify(CANCELLED);
            return desktop.magnify(a,b);
        }
        if (kind !== 'move') desktop.finishMagnify(CANCELLED);
        // A click while a paste awaits acknowledgement must not move Mac focus ahead of
        // the paste. Hover can still update immediately until a click, drag or scroll.
        if (pending && (kind !== 'move' || desktop.buttons || pending.pointer)) {
            const queue = pending.queue, last = queue[queue.length - 1];
            if (kind === 'move' && last?.kind === kind && last.c === c) {
                last.a = c ? last.a + a : a;
                last.b = c ? last.b + b : b;
            } else enqueue({kind,a,b,c,d,e});
            return;
        }
        switch (kind) {
            case 'move': desktop.move(a,b,c); break;
            case 'button': desktop.button(a); break;
            case 'wheel': desktop.wheel(a,b); break;
            case 'pinch': desktop.pinch(a,b,c,d,e); break;
            case 'zoomAtPointer': desktop.zoomAtPointer(a); break;
        }
    }

    function dispatchKeys(keys, issuedAt) {
        const accepted = desktop && valid() && Array.isArray(keys) && keys.length <= 1024 &&
            keys.every(n => Number.isInteger(n) && n && Math.abs(n) <= 0x0110ffff) && send(keys, issuedAt);
        if (!accepted && issuedAt !== undefined) beforeCopy?.(rfb, issuedAt, false);
    }

    function send(keys, issuedAt) {
        if (pending) return enqueue({kind:'keys', keys:keys.slice(), issuedAt});
        let matched = false;
        for (let i = 0; i < keys.length; i++) {
            const key = keys[i];
            const command = (held.has(COMMAND) || held.has(COMMAND+1)) &&
                !held.has(0xffe3) && !held.has(0xffe4) && !held.has(0xffe9) && !held.has(0xffea);
            const copyKey = key === 99 || key === 120;
            if (command && copyKey &&
                !held.has(0xffe1) && !held.has(0xffe2) && !held.has(key)) {
                // Arm clipboard observation before the Mac can answer. A window switch
                // may release held keys without delivering the physical C/X key-up.
                copies.add(key);
                beforeCopy?.(rfb, issuedAt);
                matched = true;
                issuedAt = undefined;
            } else if (copyKey && issuedAt !== undefined) {
                // Blur released Cmd between physical key batches. Never type
                // the copy/cut letter into the remote document on its own.
                continue;
            }
            if (command && key === 118 && beforePaste) {
                // Preserve Cmd+V ordering while the last clipboard write is acknowledged.
                // A release, disconnect, rejection or timeout must never paste stale text.
                const token = epoch;
                pending = {queue:[], size:0, pointer:false};
                const deferred = enqueue({kind:'keys', keys:keys.slice(i + 1), issuedAt});
                const finish = ok => {
                    if (token !== epoch) return;
                    clearTimeout(timeout);
                    if (!valid()) return release();
                    const rest = pending.queue;
                    pending = null;
                    if (ok !== false) sendKey(key);
                    for (const item of rest) {
                        // A second Cmd+V may start while replaying this queue.
                        if (pending) enqueue(item);
                        else if (item.kind === 'keys') dispatchKeys(item.keys, item.issuedAt);
                        else pointer(item.kind,item.a,item.b,item.c,item.d,item.e);
                    }
                };
                timeout = setTimeout(release, 5000);
                Promise.resolve().then(() => token === epoch && valid() && beforePaste(rfb))
                    .then(finish, () => finish(false));
                return matched || deferred;
            }
            sendKey(key);
        }
        return matched;
    }

    window.huInput = (kind, ...args) => {
        if (kind === 'start') return attach();
        if (kind === 'release') return release();
        if (kind === 'keys') return dispatchKeys(args[0],args[1]);
        if (!desktop || rfb !== UI.rfb) return;
        if (kind === 'inset' && Number.isFinite(args[0])) return desktop.setInset(args[0]);
        if (!valid()) {
            if (kind === 'magnify') desktop.finishMagnify(CANCELLED);
            return;
        }
        const [a,b,c,d,e] = args;
        switch (kind) {
            case 'move':
                if (Number.isFinite(a) && Number.isFinite(b)) pointer(kind,a,b,c === true);
                break;
            case 'button':
                if (Number.isInteger(a) && a >= 0 && a <= 7) pointer(kind,a);
                break;
            case 'wheel':
                if (Number.isFinite(a) && Number.isFinite(b)) pointer(kind,a,b);
                break;
            case 'magnify':
                if ([BEGAN,CHANGED,ENDED,CANCELLED].includes(a) &&
                    Number.isFinite(b) && b > 0) pointer(kind,a,b);
                break;
            case 'pinch':
                if ([a,b,c,d,e].every(Number.isFinite)) pointer(kind,a,b,c,d,e);
                break;
            case 'zoomAtPointer':
                if (Number.isFinite(a) && a > 0) pointer(kind,a);
                break;
        }
    };
    window.addEventListener('blur', release);
    document.addEventListener('visibilitychange', () => { if (document.hidden) release(); });
    // Changing viewOnly does not itself change the canvas or move the mouse.
    return () => { if (rfb === UI.rfb) desktop?.paint(); };
}
