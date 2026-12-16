// Drag a dialog by its header (ui/dialog.rs). Installed once for the page and
// attached to the document, so every header marked data-dialog-drag works, whenever it mounts.
// The dialog is the closest [data-dialog-root]; it stays inside the closest
// [data-dialog-bounds], or the window when there is none. Only the CSS
// `translate` of the dialog changes, so a fresh dialog always opens centred.
// A dialog that can move is marked data-dialog-movable (the grab cursor). A finger
// moves it the same way: the header has touch-action: none (shell.css), so the
// browser does not take the touch for a scroll.
//
// The three functions under "Geometry" are pure and are mirrored, with tests,
// in ui/dialog.rs (`geometry`): change both together.
(() => {
    if (window.__reyinDialogDrag) {
        // Run again when a dialog opens: mark the new one.
        window.__reyinDialogDrag.refresh();
        return;
    }
    // How much of the header always stays in view, in CSS pixels.
    const KEEP = 96;
    const CONTROLS = 'button, a, input, select, textarea, label, summary, [role="button"], [contenteditable]';
    let drag;

    // ---- Geometry (pure; mirrored in ui/dialog.rs) --------------------------
    // Whether a dialog of `size` leaves no room to move inside `box`.
    function fills(size, box) {
        return size.width >= box.right - box.left - 1 && size.height >= box.bottom - box.top - 1;
    }
    // The offset nearest to (x, y) that keeps the header `head` reachable in
    // `box`: all of it vertically, and KEEP pixels of it horizontally. `head`
    // is where the header is now, at the offset `at` (with its zoom `scale`).
    function clampOffset(head, box, at, x, y) {
        const keep = Math.min(KEEP, head.width);
        const left = head.left + (x - at.x) * at.scale;
        const top = head.top + (y - at.y) * at.scale;
        const lowLeft = box.left + keep - head.width;
        const highLeft = Math.max(lowLeft, box.right - keep);
        const lowTop = box.top;
        const highTop = Math.max(lowTop, box.bottom - head.height);
        const nextLeft = Math.max(lowLeft, Math.min(left, highLeft));
        const nextTop = Math.max(lowTop, Math.min(top, highTop));
        return [x + (nextLeft - left) / at.scale, y + (nextTop - top) / at.scale];
    }
    // Whether `rect` lies wholly inside `box` (a pixel of slack).
    function inside(rect, box) {
        return rect.left >= box.left - 1 && rect.top >= box.top - 1
            && rect.right <= box.right + 1 && rect.bottom <= box.bottom + 1;
    }
    // -------------------------------------------------------------------------

    function bounds(root) {
        const box = root.closest('[data-dialog-bounds]');
        if (box) return box.getBoundingClientRect();
        return { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight };
    }
    function state(root) {
        return root.__reyinDrag ??= { x: 0, y: 0, scale: 1 };
    }
    function moved(root) {
        const at = root.__reyinDrag;
        return !!at && (at.x !== 0 || at.y !== 0);
    }
    function place(root, x, y) {
        const at = state(root);
        at.x = x;
        at.y = y;
        root.style.translate = x || y ? `${x}px ${y}px` : '';
    }
    // The page may be zoomed, so one translate pixel is not always one pointer pixel.
    function measure(root) {
        const at = state(root);
        const before = root.getBoundingClientRect().left;
        root.style.translate = `${at.x + 100}px ${at.y}px`;
        const after = root.getBoundingClientRect().left;
        place(root, at.x, at.y);
        const scale = (after - before) / 100;
        at.scale = scale > 0.05 ? scale : 1;
    }
    function limit(root, head, x, y) {
        return clampOffset(head.getBoundingClientRect(), bounds(root), state(root), x, y);
    }
    // Mark the dialogs that can move, and put back one that no longer can: a
    // dialog that fills its area (the narrow layouts) has nowhere to go, and a
    // place it was given in a larger window could hide its header.
    function refresh() {
        for (const root of document.querySelectorAll('[data-dialog-root]')) {
            const head = root.querySelector('[data-dialog-drag]');
            if (!head) continue;
            const full = fills(root.getBoundingClientRect(), bounds(root));
            if (full && moved(root)) {
                place(root, 0, 0);
            } else if (moved(root)) {
                place(root, ...limit(root, head, state(root).x, state(root).y));
            }
            root.toggleAttribute('data-dialog-movable', !full);
        }
    }
    function finish(event) {
        if (!drag || (event && event.pointerId !== undefined && drag.pointer !== event.pointerId)) return;
        const { root, head, pointer, frame } = drag;
        drag = undefined;
        if (frame) cancelAnimationFrame(frame);
        root.classList.remove('dialog-dragging');
        if (head.isConnected && head.hasPointerCapture?.(pointer)) head.releasePointerCapture(pointer);
    }

    document.addEventListener('pointerdown', event => {
        // A dialog that closed in the middle of a drag leaves nothing to finish.
        if (drag && !drag.root.isConnected) finish();
        if (drag || !event.isPrimary || event.button !== 0) return;
        const target = event.target instanceof Element ? event.target : null;
        const head = target?.closest('[data-dialog-drag]');
        if (!head || target.closest(CONTROLS)) return;
        const root = head.closest('[data-dialog-root]');
        if (!root) return;
        // Nowhere to go, unless it was moved before and must be able to come back.
        if (!moved(root) && fills(root.getBoundingClientRect(), bounds(root))) return;
        measure(root);
        const at = state(root);
        drag = {
            root, head, pointer: event.pointerId,
            startX: event.clientX, startY: event.clientY,
            fromX: at.x, fromY: at.y, moved: false, frame: 0, next: null,
        };
        try { head.setPointerCapture(event.pointerId); } catch (e) { /* the pointer is already gone */ }
    }, true);
    document.addEventListener('pointermove', event => {
        if (!drag || drag.pointer !== event.pointerId) return;
        // The button was let go where no event told us, or the dialog is gone.
        if (event.buttons === 0 || !drag.root.isConnected) {
            finish();
            return;
        }
        const dx = event.clientX - drag.startX;
        const dy = event.clientY - drag.startY;
        if (!drag.moved) {
            if (Math.hypot(dx, dy) < 3) return;
            drag.moved = true;
            drag.root.classList.add('dialog-dragging');
        }
        event.preventDefault();
        const scale = state(drag.root).scale;
        drag.next = [drag.fromX + dx / scale, drag.fromY + dy / scale];
        // One write per frame, however many pointer events arrive.
        drag.frame ||= requestAnimationFrame(() => {
            if (!drag) return;
            drag.frame = 0;
            const [x, y] = limit(drag.root, drag.head, ...drag.next);
            place(drag.root, x, y);
        });
    }, true);
    document.addEventListener('pointerup', finish, true);
    document.addEventListener('pointercancel', finish, true);
    document.addEventListener('lostpointercapture', finish, true);
    window.addEventListener('blur', () => finish());
    // Double-click the header to put the dialog back in the middle.
    document.addEventListener('dblclick', event => {
        const target = event.target instanceof Element ? event.target : null;
        const head = target?.closest('[data-dialog-drag]');
        if (!head || target.closest(CONTROLS)) return;
        const root = head.closest('[data-dialog-root]');
        if (root) place(root, 0, 0);
    }, true);
    // Only the header is held in view, so the keyboard could reach a control of
    // a moved dialog that is off screen: bring the dialog back to the middle.
    // Keyboard focus only: a click on a control that is partly off screen must
    // land on it, not on where it was before the dialog jumped.
    document.addEventListener('focusin', event => {
        if (drag || !(event.target instanceof Element)) return;
        const root = event.target.closest('[data-dialog-root]');
        if (!root || !moved(root) || !event.target.matches(':focus-visible')) return;
        if (!inside(event.target.getBoundingClientRect(), bounds(root))) place(root, 0, 0);
    }, true);
    // A smaller window must not leave a moved dialog out of reach.
    window.addEventListener('resize', refresh);
    window.__reyinDialogDrag = { refresh };
    refresh();
})();
