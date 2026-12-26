const interactive = target => target.closest('button, a, input, select, textarea, [role="button"]');
const TOP_DWELL_MS = 350;
const atTopEdge = event => event.clientY >= 0 && event.clientY < 2;

// WebView2 owns the child HWND under the pointer. Forward its outermost
// pixels to Windows without pressing the remote canvas or dragging the bar.
export function bindResizeBorder(send) {
    const border = document.createElement('div');
    border.id = 'deskResize';
    border.setAttribute('aria-hidden', 'true');
    for (const edge of ['nw', 'n', 'ne', 'w', 'e', 'sw', 's', 'se']) {
        const grip = document.createElement('span');
        grip.className = edge;
        grip.onpointerdown = event => {
            if (event.button !== 0 || event.isPrimary === false || document.pointerLockElement) return;
            event.preventDefault();
            event.stopPropagation();
            send('resize:' + edge);
        };
        border.append(grip);
    }
    document.body.append(border);
}

export function bindTitleBar(bar, send) {
    let pressed = null;
    bar.onpointerdown = event => {
        if (event.button !== 0 || event.isPrimary === false || interactive(event.target)) return;
        pressed = { id: event.pointerId, x: event.clientX, y: event.clientY };
        bar.setPointerCapture(pressed.id);
    };
    bar.onpointermove = event => {
        if (!pressed || event.pointerId !== pressed.id) return;
        if (!(event.buttons & 1)) {
            pressed = null;
            return;
        }
        if (Math.hypot(event.clientX - pressed.x, event.clientY - pressed.y) < 4) return;
        const { id } = pressed;
        pressed = null;
        bar.releasePointerCapture(id);
        send('drag');
    };
    const end = event => {
        if (event.pointerId === pressed?.id) pressed = null;
    };
    bar.onpointerup = end;
    bar.onpointercancel = end;
    bar.onlostpointercapture = end;
    bar.ondblclick = event => {
        if (event.button === 0 && !interactive(event.target)) send('maximize');
    };
}

export function bindFullscreenReveal(bar) {
    const root = document.documentElement;
    const fullscreen = () => root.classList.contains('deskFullscreen');
    const available = () => fullscreen() && !document.hidden && !document.pointerLockElement;
    const revealed = () => bar.classList.contains('deskBarRevealed');
    const show = () => bar.classList.add('deskBarRevealed');
    let timer = null, hovering = false, contact = null;
    const cancel = () => {
        if (timer !== null) clearTimeout(timer);
        timer = null;
    };
    const hide = () => {
        cancel();
        contact = null;
        if (revealed()) bar.classList.remove('deskBarRevealed');
    };
    const leave = () => { hovering = false; hide(); };
    const dwell = () => {
        if (timer !== null || revealed() || !available()) return;
        timer = setTimeout(() => {
            timer = null;
            if (hovering && available()) show();
        }, TOP_DWELL_MS);
    };

    // Watch the real viewport's events. There is no element intercepting
    // a mouse move or a click destined for the remote menu bar.
    const passiveCapture = {capture:true, passive:true};
    const move = event => {
        hovering = event.pointerType !== 'touch' && !event.buttons && atTopEdge(event);
        if (contact?.id === event.pointerId && (!atTopEdge(event) || Math.abs(contact.x - event.clientX) > 4)) contact = null;
        if (!available()) return hide();
        if (revealed() && event.clientY >= bar.offsetHeight) hide();
        if (hovering) dwell();
        else cancel();
    };
    document.addEventListener('pointermove', move, passiveCapture);
    document.addEventListener('pointerdown', event => {
        hovering = false;
        cancel();
        if (revealed() && event.clientY >= bar.offsetHeight) hide();
        // Touch has no hover. An intentional hold at the edge also works,
        // after release, while ordinary taps and drags remain remote input.
        contact = available() && event.button === 0 && event.isPrimary !== false && event.pointerType !== 'mouse' && atTopEdge(event)
            ? {id:event.pointerId, x:event.clientX, start:performance.now()} : null;
    }, passiveCapture);
    document.addEventListener('pointerup', event => {
        hovering = event.pointerType !== 'touch' && atTopEdge(event) && !event.buttons;
        if (contact?.id !== event.pointerId) return;
        if (available() && atTopEdge(event) && performance.now() - contact.start >= TOP_DWELL_MS) show();
        contact = null;
    }, passiveCapture);
    document.addEventListener('pointercancel', leave, passiveCapture);
    document.addEventListener('pointerout', event => {
        if (!event.relatedTarget && event.pointerType !== 'touch') leave();
    }, passiveCapture);
    document.addEventListener('wheel', cancel, passiveCapture);
    document.addEventListener('visibilitychange', leave);
    document.addEventListener('pointerlockchange', leave);
    window.addEventListener('blur', leave);
    window.addEventListener('keydown', event => {
        if (event.key !== 'F10' || !available() || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return;
        event.preventDefault();
        event.stopImmediatePropagation();
        if (!event.repeat) {
            if (revealed()) { hide(); document.querySelector('#noVNC_container canvas')?.focus(); }
            else { show(); bar.querySelector('button')?.focus(); }
        }
    }, true);

    let wasFullscreen = fullscreen();
    new MutationObserver(() => {
        const current = fullscreen();
        if (wasFullscreen === current) return;
        wasFullscreen = current;
        if (!current) hide();
        else if (hovering) dwell();
    }).observe(root, {attributes:true, attributeFilter:['class']});
}
