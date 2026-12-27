/*
 * noVNC: HTML5 VNC client
 * Copyright (C) 2019 The noVNC authors
 * Licensed under MPL 2.0 (see LICENSE.txt)
 *
 * See README.md for usage and integration instructions.
 *
 */

export default class RawDecoder {
    constructor() {
        this._lines = 0;
        // A viewer may coalesce scanlines to limit canvas uploads. Zero
        // preserves the original one-line-at-a-time behaviour.
        this.maxBlitPixels = 0;
    }

    decodeRect(x, y, width, height, sock, display, depth) {
        if ((width === 0) || (height === 0)) {
            return true;
        }

        if (this._lines === 0) {
            this._lines = height;
        }

        const pixelSize = depth == 8 ? 1 : 4;
        const bytesPerLine = width * pixelSize;
        const maxRows = Math.max(1, Math.floor(this.maxBlitPixels / width));

        while (this._lines > 0) {
            // Wait for a bounded stripe. A queue view must never survive
            // a return to the event loop (the receive buffer may move).
            const rows = Math.min(this._lines, maxRows);
            if (sock.rQwait("RAW", rows * bytesPerLine)) {
                return false;
            }

            const curY = y + (height - this._lines);

            const pixels = rows * width;
            let data = sock.rQshiftBytes(rows * bytesPerLine, false);

            // An opt-in presenter may consume a complete RGBX rectangle in
            // this call. Never expose incremental scanlines or a partial tile.
            if (this.blitComplete && depth === 24 && rows === height &&
                this.blitComplete(display, x, curY, width, height, data)) {
                this._lines = 0;
                return true;
            }

            // Convert data if needed
            if (depth == 8) {
                const newdata = new Uint8Array(pixels * 4);
                for (let i = 0; i < pixels; i++) {
                    newdata[i * 4 + 0] = ((data[i] >> 0) & 0x3) * 255 / 3;
                    newdata[i * 4 + 1] = ((data[i] >> 2) & 0x3) * 255 / 3;
                    newdata[i * 4 + 2] = ((data[i] >> 4) & 0x3) * 255 / 3;
                    newdata[i * 4 + 3] = 255;
                }
                data = newdata;
            } else {
                // Make sure the image is fully opaque
                for (let i = 0; i < pixels; i++) {
                    data[i * 4 + 3] = 255;
                }
            }

            display.blitImage(x, curY, width, rows, data, 0);
            this._lines -= rows;
        }

        return true;
    }
}
