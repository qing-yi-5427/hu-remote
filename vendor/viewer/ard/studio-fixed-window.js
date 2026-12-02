export const FIXED_WINDOW_DEFAULT = '2560 × 1440';

export function parseFixedWindow(text) {
    const match = /^\s*(\d{3,5})\s*[xX×*]\s*(\d{3,5})\s*$/.exec(text);
    if (!match) return null;
    const width = Number(match[1]), height = Number(match[2]);
    return width >= 640 && width <= 16384 && height >= 480 && height <= 16384 ? {width, height} : null;
}

export function fixedWindowCss(size, captionHeight, dpr) {
    // CSS layout can have fractional dimensions at Windows DPI settings.
    // Use the same rounded physical caption boundary as the host HWND.
    return {
        '--desk-fixed-width': `${size.width / dpr}px`,
        '--desk-fixed-height': `${size.height / dpr}px`,
        '--desk-fixed-top': `${Math.round(captionHeight * dpr) / dpr}px`,
    };
}
