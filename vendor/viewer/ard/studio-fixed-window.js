export const FIXED_WINDOW_DEFAULT = '2560 × 1440';

export function parseFixedWindow(text) {
    const match = /^\s*(\d{3,5})\s*[xX×*]\s*(\d{3,5})\s*$/.exec(text);
    if (!match) return null;
    const width = Number(match[1]), height = Number(match[2]);
    return width >= 640 && width <= 16384 && height >= 480 && height <= 16384 ? {width, height} : null;
}

export function fixedWindowCss(size, captionHeight, dpr, viewport) {
    // innerWidth/Height are rounded CSS pixels. Preserve the requested
    // physical pixel boundary at launch, but follow the actual WebView after
    // dragging or maximizing. The original size still drives the Mac offer.
    const top = Math.round(captionHeight * dpr);
    const initial = !viewport || (Math.abs(viewport.width - size.width / dpr) < 1 &&
        Math.abs(viewport.height - (size.height + top) / dpr) < 1);
    return {
        '--desk-fixed-width': initial ? `${size.width / dpr}px` : '100%',
        '--desk-fixed-height': initial ? `${size.height / dpr}px` : 'calc(100% - var(--desk-fixed-top))',
        '--desk-fixed-top': `${top / dpr}px`,
    };
}
