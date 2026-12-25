// Some Mac apps paint a second pointer into a full-display overlay. It is
// ordinary video even when Apple omits the system cursor from the capture.
// Learn its silhouette from what *left* a previous hotspot, then require
// the same contrasting shape at a different hotspot. Never mask video.
const SIDE = 64;
const ORIGIN = 22;
const SETTLE = 115;
const RECHECK = 450;
const EXPIRY = 4000;

function silhouette(before, after) {
    let left = SIDE, top = SIDE, right = 0, bottom = 0;
    const points = [];
    let changed = 0;
    for (let i = 0; i < before.length; i++) {
        const value = before[i];
        if (Math.abs(value - after[i]) < 50) continue;
        const x = i % SIDE, y = Math.floor(i / SIDE);
        if (x < 4 || y < 4 || x >= SIDE - 4 || y >= SIDE - 4) return null;
        left = Math.min(left, x);
        right = Math.max(right, x);
        top = Math.min(top, y);
        bottom = Math.max(bottom, y);
        changed++;
        if (value <= 80 || value >= 175) points.push(value <= 80 ? -i : i);
    }
    const width = right - left + 1, height = bottom - top + 1;
    if (left > ORIGIN + 4 || top > ORIGIN + 4 || right < ORIGIN - 4 || bottom < ORIGIN - 4 ||
        width < 4 || height < 9 || width > 38 || height > 44 ||
        changed > width * height * 0.84 || points.length < 24 || points.length < changed * 0.55) return null;
    return points;
}

function matches(points, picture) {
    // A dark silhouette alone could equally be a blank dark background.
    // Also require sharp opposite edges, allowing for video compression
    // and a few pixels of rounding between logical and backing coordinates.
    const minimum = Math.ceil(points.length * 0.78);
    for (let dy = -2; dy <= 2; dy++) {
        for (let dx = -2; dx <= 2; dx++) {
            let hits = 0, edges = 0;
            for (let j = 0; j < points.length; j++) {
                if (hits + points.length - j < minimum) break;
                const p = points[j], k = Math.abs(p) + dy * SIDE + dx;
                const v = picture[k];
                if (p < 0 ? v > 100 : v < 155) continue;
                hits++;
                if (Math.abs(v - picture[k - 1]) > 90 || Math.abs(v - picture[k + 1]) > 90 ||
                    Math.abs(v - picture[k - SIDE]) > 90 || Math.abs(v - picture[k + SIDE]) > 90) edges++;
            }
            if (hits >= minimum && edges >= Math.max(9, points.length * 0.08)) return true;
        }
    }
    return false;
}

export class CursorOverlay {
    constructor(read, refresh) {
        this.read = read;
        this.refresh = refresh;
        this.hidden = false;
    }

    move(x, y, dragging = false) {
        if (this.closed || (this.point?.x === x && this.point.y === y)) return;
        if (this.timer && this.checked === this.point) {
            clearTimeout(this.timer);
            this.timer = null;
        }
        this.point = {x, y};
        this.moved = Date.now();
        if (dragging) this.lastDrag = this.moved;
        // One timer per movement burst. No readback on the input path.
        if (!this.timer && !this.busy) this._schedule(SETTLE);
    }

    close() {
        this.closed = true;
        clearTimeout(this.timer);
        this.previous = this.shape = this.point = null;
        this.hidden = false;
    }

    _schedule(ms) {
        this.timer = setTimeout(() => this._check(), ms);
    }

    _showLocal() {
        this.shape = null;
        this.missed = false;
        if (this.hidden) {
            this.hidden = false;
            this.refresh();
        }
    }

    async _check() {
        this.timer = null;
        if (this.closed) return;
        const now = Date.now();
        if (this.previous && now - this.previous.time >= EXPIRY) this.previous = null;
        // Don't switch back halfway through a long drag. Recheck on a
        // pause, even if the button is still down. Otherwise fail open
        // if continuous motion has prevented confirmation for too long.
        if (this.hidden && now - Math.max(this.confirmed, this.lastDrag ?? 0) > 2400) this._showLocal();
        const delay = SETTLE - (now - this.moved);
        if (delay > 0) {
            this._schedule(Math.min(delay, SETTLE));
            return;
        }
        const point = this.point;
        if (!this.hidden && this.checked === point) {
            this.previous = null;
            return;
        }
        this.busy = true;
        const read = p => this.read(p.x - ORIGIN, p.y - ORIGIN);
        try {
            const picture = await read(point);
            if (this.point !== point) return;
            this.checked = point;
            if (picture?.length !== SIDE * SIDE) {
                this._showLocal();
                this.previous = null;
                return;
            }
            const previous = this.previous;
            const movedAway = previous && Math.max(Math.abs(point.x - previous.x),
                Math.abs(point.y - previous.y)) >= SIDE;
            let shape = this.shape;
            let found = shape && matches(shape, picture);
            if (!found && movedAway) {
                const cleared = await read(previous);
                if (this.point !== point) return;
                shape = cleared?.length === picture.length ? silhouette(previous.picture, cleared) : null;
                found = shape && matches(shape, picture);
            }
            if (movedAway || !previous || this.hidden) {
                this.previous = {...point, time:now, picture};
            }
            if (found) {
                this.shape = shape;
                this.confirmed = now;
                this.missed = false;
                if (!this.hidden) {
                    this.hidden = true;
                    this.refresh();
                }
            } else if (this.hidden) {
                if (this.missed) this._showLocal();
                else this.missed = true;
            }
        } catch {
            this.previous = null;
            this._showLocal();
        } finally {
            this.busy = false;
            if (!this.closed) {
                if (this.point !== point || this.missed) this._schedule(SETTLE);
                else if (this.hidden) this._schedule(RECHECK);
                else if (this.previous) this._schedule(EXPIRY);
            }
        }
    }
}
