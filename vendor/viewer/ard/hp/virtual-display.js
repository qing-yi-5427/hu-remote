/*
 * High Performance mode — asking the server for a virtual display.
 *
 * Apple's viewer sends this message (type 0x1d) before SetEncodings when it
 * wants High Performance on a virtual display. The server then creates a
 * display with the modes listed, sends the video at its pixel resolution,
 * and reports its size in points. Without the message the server shares its
 * real displays.
 *
 *   0    1   0x1d
 *   1    1   0
 *   2    2   length of everything that follows
 *   4    2   1
 *   6    2   number of displays
 *   8    4   0
 *  12        one record for each display:
 *
 *   0    2   length of this record, including these two bytes
 *   2  128   name, zero padded
 * 130    4   width in millimetres  (float), at 132 points to the inch
 * 134    4   height in millimetres (float)
 * 138    4   largest width in pixels the display will ever have
 * 142    4   largest height in pixels
 * 146    6   0
 * 152    2   7
 * 154    2   number of modes
 * 156        28 bytes for each mode:
 *              4   width in pixels      4   height in pixels
 *              4   width in points      4   height in points
 *              8   refresh rate in Hz (double)
 *              4   0
 *
 * The meaning of the constants 1 and 7 is not known; they are sent as
 * observed.
 *
 * The server keeps a display it has made while a viewer of that user
 * remains, and for some seconds after. A later request changes the mode of
 * that display, but never to one wider or taller in pixels than the largest
 * size it was made with: the server then gives fewer pixels than asked, or
 * keeps the old size and sends no picture.
 */

export const MSG_VIRTUAL_DISPLAY = 0x1d;

const NAME_LENGTH = 128;
const MODE_LENGTH = 28;
const POINTS_PER_INCH = 132;

// The display Apple's viewer asks for: 1920×1080 points at 2×, with the
// alternative modes it offers.
export const DEFAULT_VIRTUAL_DISPLAY = {
    name: 'Screen Sharing Virtual Display',
    modes: [
        { pixelWidth: 3840, pixelHeight: 2160, width: 1920, height: 1080, refresh: 60 },
        { pixelWidth: 2880, pixelHeight: 1800, width: 1440, height: 900, refresh: 60 },
        { pixelWidth: 3840, pixelHeight: 2160, width: 1920, height: 1080, refresh: 60 },
        { pixelWidth: 2880, pixelHeight: 1620, width: 1440, height: 810, refresh: 60 },
        { pixelWidth: 2624, pixelHeight: 1696, width: 1312, height: 848, refresh: 60 },
    ],
};

// What a picture may hold: as many pixels as 3840 x 2160, in any shape. A
// server names its encoder's limit as pixels per second (3840 x 2160 x 60),
// not as a width and a height.
const MAX_PIXELS = 3840 * 2160;
// The room every display is made with. The message can only give it as a
// width and a height, so it is the widest and the tallest a picture may be:
// those of an 8K display. Apple's viewer states 3840 x 2160 here; a server
// (macOS 27.0.1) was seen to accept room of 7680 x 4320 and to resize a
// display to modes wider than 3840 (4056, 4428) at scale 2, all ret = YES.
// Larger than 7680 x 4320 has not been sent.
const ROOM_PIXEL_WIDTH = 7680;
const ROOM_PIXEL_HEIGHT = 4320;
// The smallest mode a server shows as asked. Below it the server's window
// server marks the mode "unsupported" and shows 800x600 at two pixels to the
// point instead. From its mode lists: at two, 960x540 and 800x600 are shown
// and 1478x480 and 672x541 are not; at one, 1478x480 is shown and 640x480 is
// not. The true limits lie somewhere between those.
const MIN_WIDTH = 800;
const MIN_HEIGHT = 480;
const MIN_HEIGHT_HIDPI = 540;

/*
 * A display of one mode: `width` × `height` points, drawn at `scale` pixels
 * to the point (2 is what Apple calls HiDPI). The size is brought within
 * the number of pixels above, keeping its shape, and the dimensions are made
 * even, as video needs. The pixels are always the points times the scale: a
 * server given a mode where they were not made a display of its own choosing.
 *
 * Its largest size is the same whatever the mode, so that a display made for
 * one size can be given any other on a later connection.
 */
export function virtualDisplayFor({ width, height, scale = 2 }) {
    if (!(width > 0 && height > 0 && scale > 0)) throw new Error('virtual display: bad size');
    const even = v => Math.max(2, Math.round(v / 2) * 2);
    const within = (w, h) => even(w * scale) * even(h * scale) <= MAX_PIXELS &&
                             even(w * scale) <= ROOM_PIXEL_WIDTH && even(h * scale) <= ROOM_PIXEL_HEIGHT;
    // Not smaller than the smallest; then not more than the most, which wins
    const minHeight = scale > 1 ? MIN_HEIGHT_HIDPI : MIN_HEIGHT;
    const grow = Math.max(1, MIN_WIDTH / width, minHeight / height);
    const pw = width * grow * scale;
    const ph = height * grow * scale;
    const fit = Math.min(1, Math.sqrt(MAX_PIXELS / (pw * ph)), ROOM_PIXEL_WIDTH / pw, ROOM_PIXEL_HEIGHT / ph);
    let w = even(width * grow * fit);
    let h = even(height * grow * fit);
    // Rounding to even numbers can take it just past
    while (!within(w, h) && (w > 2 || h > 2)) {
        if (w >= h) w -= 2; else h -= 2;
    }
    const pixelWidth = even(w * scale);
    const pixelHeight = even(h * scale);
    return {
        name: DEFAULT_VIRTUAL_DISPLAY.name,
        largest: { pixelWidth: ROOM_PIXEL_WIDTH, pixelHeight: ROOM_PIXEL_HEIGHT },
        modes: [{ pixelWidth, pixelHeight, width: w, height: h, refresh: 60 }],
    };
}

/*
 * What a person asks for, as text: "1920x1080" (points, at 2 pixels to the
 * point), "2560x1440@1" (with the scale), "window" (the size given as
 * `viewport`: { width, height }, at one pixel to the point), "window@2"
 * (that size at two), or "window@auto" (logical size, with a scale chosen
 * from `viewport.dpr`). `viewport.physical` opts into physical pixels at 1×.
 *
 * "window" asks for one pixel to the point whatever the screen, because
 * that is the request servers have honoured every time; at two they have
 * also halved the size or not answered.
 */
export function parseDisplayRequest(text, viewport) {
    const display = parseRequestedMode(text, viewport);
    if (display && /^window@auto$/i.test(text) && globalThis.window?.Hu && window.huAutoDisplay) {
        return window.huAutoDisplay(display);
    }
    return display;
}

function parseRequestedMode(text, viewport) {
    if (typeof text !== 'string') return null;
    const w = /^window(?:@([12]|auto|logical))?$/i.exec(text);
    if (w) {
        if (!viewport || !Number.isFinite(viewport.width) || !Number.isFinite(viewport.height) ||
            Math.round(viewport.width) < 1 || Math.round(viewport.height) < 1) return null;
        const factor = viewport.physical && (w[1] === '1' || !w[1]) ? viewport.dpr || 1 : 1;
        const width = Math.round(viewport.width * factor);
        const height = Math.round(viewport.height * factor);
        const preset = w[1]?.toLowerCase();
        if (preset === 'auto' || preset === 'logical') {
            // At high DPI a large 1x desktop would be enlarged by Windows.
            // Keep Retina at the encoder limit, unless matching the full
            // logical workspace was explicitly requested.
            const highDpi = viewport.dpr >= 1.125;
            let scale = highDpi ? 2 : 1;
            if (highDpi) {
                const retina = virtualDisplayFor({ width, height, scale }).modes[0];
                if (retina.width < width - 1 || retina.height < height - 1) {
                    if (preset === 'logical') {
                        scale = 1;
                    } else {
                        // Once the 2x desktop exceeds the encoder budget, fit
                        // it to this monitor as well. A maximized window then
                        // avoids resampling a near-4K picture by a few percent.
                        const physicalW = viewport.width * viewport.dpr;
                        const physicalH = viewport.height * viewport.dpr;
                        const screenW = Math.max(physicalW, (viewport.screenWidth || Infinity) * viewport.dpr);
                        const screenH = Math.max(physicalH, (viewport.screenHeight || Infinity) * viewport.dpr);
                        const fit = Math.min(1, screenW / retina.pixelWidth, screenH / retina.pixelHeight);
                        // A Retina mode has even Mac dimensions and therefore
                        // needs multiples of four backing pixels. If only small
                        // window borders differ, choose pixels that fit exactly.
                        const nearNative = Math.abs(retina.pixelWidth * fit - physicalW) <= 16 &&
                                           Math.abs(retina.pixelHeight * fit - physicalH) <= 16;
                        const points = pixels => Math.max(2, Math.floor(pixels / 4) * 2);
                        return {
                            width: points(nearNative ? physicalW : retina.pixelWidth * fit),
                            height: points(nearNative ? physicalH : retina.pixelHeight * fit),
                            scale, highDpi, nativePixels: nearNative,
                        };
                    }
                }
            }
            return { width, height, scale, highDpi };
        }
        return { width, height, scale: Number(w[1] || 1) };
    }
    const m = /^(\d{3,5})x(\d{3,5})(?:@([12]))?$/i.exec(text);
    if (!m) return null;
    return { width: Number(m[1]), height: Number(m[2]), scale: m[3] ? Number(m[3]) : 2 };
}

export function fixedWindowDisplay(size, dpr, screen) {
    let request = parseDisplayRequest('window@auto', {
        width: size.width / dpr, height: size.height / dpr, dpr,
        screenWidth: screen.width, screenHeight: screen.height,
    });
    if (!request) return null;
    let mode = virtualDisplayFor(request).modes[0];

    // The native Windows HEVC paths accept up to 4096×2304, even if a
    // wider or taller picture would otherwise fit the encoder area budget.
    const maxWidth = 4096, maxHeight = 2304;
    const fit = Math.min(1, maxWidth / mode.pixelWidth, maxHeight / mode.pixelHeight);
    if (fit < 1) {
        const pixelsWide = mode.pixelWidth * fit, pixelsHigh = mode.pixelHeight * fit;
        const retina = request.scale === 2 && pixelsWide >= 2 * MIN_WIDTH && pixelsHigh >= 2 * MIN_HEIGHT_HIDPI;
        const scale = retina ? 2 : 1;
        const evenPoints = pixels => Math.floor(pixels / scale / 2) * 2;
        request = {...request, scale, width: Math.max(MIN_WIDTH, evenPoints(pixelsWide)),
            height: Math.max(retina ? MIN_HEIGHT_HIDPI : MIN_HEIGHT, evenPoints(pixelsHigh))};
        mode = virtualDisplayFor(request).modes[0];
    }
    if (mode.width * size.height === mode.height * size.width) return request;

    // Use a nearby even mode with the exact aspect when possible. A slight
    // difference in the Mac's aspect otherwise leaves a one-pixel border.
    let divisor = size.width, remainder = size.height;
    while (remainder) [divisor, remainder] = [remainder, divisor % remainder];
    const stepWidth = 2 * size.width / divisor, stepHeight = 2 * size.height / divisor;
    const steps = Math.round(Math.min(mode.width / stepWidth, mode.height / stepHeight));
    const width = stepWidth * steps, height = stepHeight * steps;
    if (Math.abs(width - mode.width) > mode.width * 0.01 || Math.abs(height - mode.height) > mode.height * 0.01) return request;
    const exact = {...request, width, height};
    const legal = virtualDisplayFor(exact).modes[0];
    return legal.width === width && legal.height === height && legal.pixelWidth <= maxWidth && legal.pixelHeight <= maxHeight
        ? exact : request;
}

// Compare what ARD would actually get, including dimension/area caps and
// video rounding. Scale changes matter even if the window has not moved.
export function windowModeChanged(previous, next, minimumChange) {
    if (!next) return false;
    if (!previous) return true;
    if (previous.scale !== next.scale &&
        (previous.highDpi === undefined || previous.highDpi !== next.highDpi)) return true;
    const before = virtualDisplayFor(previous).modes[0];
    const after = virtualDisplayFor(next).modes[0];
    if (next.nativePixels) return before.pixelWidth !== after.pixelWidth || before.pixelHeight !== after.pixelHeight;
    return Math.abs(after.width - before.width) >= minimumChange ||
           Math.abs(after.height - before.height) >= minimumChange;
}

// ARD virtual-screen input addresses backing pixels. noVNC can temporarily
// lay out the same picture in points until a DisplayInfo2 arrives with the
// backing size, so convert from the viewport's current coordinate space.
export function virtualPointerPosition(x, y, scale, view, backing) {
    if (!(scale > 0 && view.fbWidth > 0 && view.fbHeight > 0)) return { x: 0, y: 0 };
    const edge = (value, origin, length, extent, limit) => {
        const pixelsPerUnit = limit / extent;
        return Math.min(limit - 1, Math.ceil((origin + length) * pixelsPerUnit) - 1,
                        Math.max(Math.floor(origin * pixelsPerUnit), Math.floor((origin + value / scale) * pixelsPerUnit)));
    };
    return {
        x: edge(x, view.x, view.w, view.fbWidth, backing.width),
        y: edge(y, view.y, view.h, view.fbHeight, backing.height),
    };
}

// Near a one-to-one fit, keep the decoded pixels sharp by showing them at
// their exact physical size. Stay inside the viewport and snap centering
// to whole device pixels only where that still fits.
export function nativeVideoFit(screen, view, backing, scale, dpr) {
    const { width, height } = backing;
    if (!(scale > 0 && dpr > 0) || view.x !== 0 || view.y !== 0 ||
        view.w !== view.fbWidth || view.h !== view.fbHeight || width * view.h !== height * view.w ||
        width > screen.width * dpr || height > screen.height * dpr ||
        Math.abs(view.w * scale * dpr - width) > 4 || Math.abs(view.h * scale * dpr - height) > 4) return null;

    const margin = (origin, space, content) => {
        const first = origin * dpr;
        const last = first + space * dpr - content;
        const min = Math.ceil(first);
        const max = Math.floor(last);
        if (min > max) return null;
        const centered = Math.round((first + last) / 2);
        return (Math.max(min, Math.min(max, centered)) - first) / dpr;
    };
    return {
        scale: width / (view.w * dpr),
        left: margin(screen.left, screen.width, width),
        top: margin(screen.top, screen.height, height),
    };
}

function displayRecord(display) {
    const modes = display.modes;
    if (!modes || modes.length === 0) throw new Error('virtual display: no modes');
    const name = Array.from(display.name, c => c.charCodeAt(0));
    if (name.length >= NAME_LENGTH || name.some(c => c > 0x7e || c < 0x20)) {
        throw new Error('virtual display: bad name');
    }

    const length = 2 + NAME_LENGTH + 26 + modes.length * MODE_LENGTH;
    const record = new Uint8Array(length);
    const view = new DataView(record.buffer);
    const first = modes[0];
    // `largest` is optional; without it, the largest of the modes
    const largest = display.largest || { pixelWidth: 0, pixelHeight: 0 };
    const maxWidth = Math.max(largest.pixelWidth, ...modes.map(m => m.pixelWidth));
    const maxHeight = Math.max(largest.pixelHeight, ...modes.map(m => m.pixelHeight));

    view.setUint16(0, length);
    record.set(name, 2);
    let o = 2 + NAME_LENGTH;
    view.setFloat32(o, first.width * 25.4 / POINTS_PER_INCH);
    view.setFloat32(o + 4, first.height * 25.4 / POINTS_PER_INCH);
    view.setUint32(o + 8, maxWidth);
    view.setUint32(o + 12, maxHeight);
    view.setUint16(o + 22, 7);
    view.setUint16(o + 24, modes.length);
    o += 26;
    for (const m of modes) {
        view.setUint32(o, m.pixelWidth);
        view.setUint32(o + 4, m.pixelHeight);
        view.setUint32(o + 8, m.width);
        view.setUint32(o + 12, m.height);
        view.setFloat64(o + 16, m.refresh);
        o += MODE_LENGTH;
    }
    return record;
}

// The whole message, for one or more virtual displays.
export function buildVirtualDisplayMessage(displays = [DEFAULT_VIRTUAL_DISPLAY]) {
    const records = displays.map(displayRecord);
    const body = records.reduce((n, r) => n + r.length, 0);
    const msg = new Uint8Array(12 + body);
    const view = new DataView(msg.buffer);
    msg[0] = MSG_VIRTUAL_DISPLAY;
    view.setUint16(2, msg.length - 4);
    view.setUint16(4, 1);
    view.setUint16(6, displays.length);
    let o = 12;
    for (const r of records) {
        msg.set(r, o);
        o += r.length;
    }
    return msg;
}
