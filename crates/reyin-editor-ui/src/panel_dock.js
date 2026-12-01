const handle = document.getElementById('dock-handle-' + id);
if (!handle) return;

return new Promise(resolve => {
    let gesture;
    let hot;
    const lifetime = new AbortController();
    function targetAt({clientX, clientY}) {
        return document.elementFromPoint(clientX, clientY)?.closest('[data-dock-location]');
    }
    function highlight(target) {
        if (hot === target) return;
        hot?.classList.remove('hot');
        hot = target;
        hot?.classList.add('hot');
    }
    function finish(event, cancelled) {
        if (gesture?.id !== event.pointerId) return;
        const moved = gesture.moved;
        gesture = undefined;
        const target = moved && !cancelled ? targetAt(event) : undefined;
        highlight(undefined);
        if (moved) dioxus.send(target?.dataset.dockLocation ?? 'cancel');
    }
    document.addEventListener('keydown', event => {
        if (event.key !== 'Escape' || !gesture) return;
        event.preventDefault();
        event.stopPropagation();
        const {id: pointerId} = gesture;
        finish({pointerId}, true);
        if (handle.hasPointerCapture(pointerId)) handle.releasePointerCapture(pointerId);
    }, { capture: true, signal: lifetime.signal });
    handle.addEventListener('pointerdown', event => {
        if (!event.isPrimary || event.button !== 0 || gesture) return;
        gesture = { id: event.pointerId, x: event.clientX, y: event.clientY, moved: false };
        handle.setPointerCapture(event.pointerId);
        event.preventDefault();
    });
    handle.addEventListener('pointermove', event => {
        if (gesture?.id !== event.pointerId) return;
        if (!gesture.moved) {
            if (Math.hypot(event.clientX - gesture.x, event.clientY - gesture.y) < 4) return;
            gesture.moved = true;
            dioxus.send('start');
        }
        highlight(targetAt(event));
    });
    handle.addEventListener('pointerup', event => finish(event, false));
    handle.addEventListener('pointercancel', event => finish(event, true));
    handle.addEventListener('lostpointercapture', event => finish(event, true));
    const dispose = new MutationObserver(() => {
        if (handle.isConnected) return;
        lifetime.abort();
        highlight(undefined);
        dispose.disconnect();
        resolve();
    });
    dispose.observe(document.body, { childList: true, subtree: true });
});
