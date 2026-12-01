const interactive = target => target.closest('button, a, input, select, textarea, [role="button"]');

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
