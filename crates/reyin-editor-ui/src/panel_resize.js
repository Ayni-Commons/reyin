// Drag the separator `handle` to resize the panel `panel`. While moving, the width
// is set on the page's CSS variable `cssVar` (no Rust render per move); when the drag
// ends the final width in CSS pixels is sent. `sign` is 1 when moving right makes the
// panel wider (the left panel) and -1 when it makes it narrower. The limits are the
// separator's `aria-valuemin` and `aria-valuemax`, read when the drag starts.
const handle = document.getElementById(handleId);
const panel = document.getElementById(panelId);
if (!handle || !panel) return;

let drag;
handle.addEventListener('pointerdown', event => {
    if (!event.isPrimary || event.button !== 0 || drag) return;
    // The shell is zoomed by the interface scale: a CSS pixel is `zoom` screen pixels.
    const zoom = panel.getBoundingClientRect().width / panel.offsetWidth || 1;
    drag = {
        id: event.pointerId, x: event.clientX, width: panel.offsetWidth, zoom,
        min: Number(handle.getAttribute('aria-valuemin')),
        max: Number(handle.getAttribute('aria-valuemax')),
    };
    handle.setPointerCapture(event.pointerId);
    event.preventDefault();
});
handle.addEventListener('pointermove', event => {
    if (drag?.id !== event.pointerId) return;
    const wanted = drag.width + sign * (event.clientX - drag.x) / drag.zoom;
    drag.last = Math.min(drag.max, Math.max(drag.min, Math.round(wanted)));
    handle.closest('.app').style.setProperty(cssVar, drag.last + 'px');
});
function end(event) {
    if (drag?.id !== event.pointerId) return;
    const last = drag.last;
    drag = undefined;
    if (last !== undefined) dioxus.send(last);
}
handle.addEventListener('pointerup', end);
handle.addEventListener('pointercancel', end);
handle.addEventListener('lostpointercapture', end);
return new Promise(resolve => {
    // Finish when the handle leaves the page. The whole body is watched because the
    // handle's parent can be removed with it; the callback is one cheap check.
    const gone = new MutationObserver(() => {
        if (handle.isConnected) return;
        gone.disconnect();
        resolve();
    });
    gone.observe(document.body, { childList: true, subtree: true });
});
