// The Design toolbar's section dividers (toolbar_layout.rs). `id` names the
// toolbar and is set by the caller. A drag is drawn here, once per frame,
// by writing the two neighbouring sections' spacing straight to the page; the
// app hears about it once, when the drag ends ("<divider>,<space>"), or
// "reset" after a double-click. Keyboard resizing stays in the app.
const root = document.getElementById(id);
if (!root) return;

return new Promise(resolve => {
    const MIN = 5;
    const lifetime = new AbortController();
    const options = { signal: lifetime.signal };
    let gesture;
    // Escape gives the sections back the sizes they had before the drag. It is
    // listened for only while a drag is under way.
    function escape(event) {
        if (event.key !== 'Escape' || !gesture) return;
        event.preventDefault();
        event.stopPropagation();
        finish({ pointerId: gesture.pointer }, false);
    }

    const space = section => Math.max(MIN, Math.min(Number(section.dataset.sectionSpace) || MIN, 100 - MIN));
    const show = (section, value) => section.style.setProperty('--toolbar-section-space', value + 'px');
    // What the app last saved, for every section.
    function sync() {
        if (gesture) return;
        for (const section of root.querySelectorAll('.design-toolbar-section')) show(section, space(section));
    }
    const saved = new MutationObserver(sync);
    saved.observe(root, { attributes: true, subtree: true, attributeFilter: ['data-section-space'] });

    // The toolbar may be zoomed: find how far the divider moves on screen for
    // one unit of spacing, so the divider stays under the pointer.
    function measure(divider, section, from) {
        const before = divider.getBoundingClientRect().left;
        show(section, from + 20);
        const after = divider.getBoundingClientRect().left;
        show(section, from);
        const scale = (after - before) / 20;
        return scale > 0.05 ? scale : 1;
    }
    function draw() {
        if (!gesture) return;
        gesture.frame = 0;
        show(gesture.left, gesture.now);
        show(gesture.right, gesture.total - gesture.now);
        gesture.divider.setAttribute('aria-valuenow', gesture.now);
    }
    function finish(event, keep) {
        if (!gesture || gesture.pointer !== event.pointerId) return;
        const { divider, pointer, frame, index, now, from } = gesture;
        if (frame) cancelAnimationFrame(frame);
        if (keep) draw();
        gesture = undefined;
        document.removeEventListener('keydown', escape, true);
        divider.classList.remove('dragging');
        if (divider.hasPointerCapture?.(pointer)) divider.releasePointerCapture(pointer);
        if (keep && now !== from) {
            dioxus.send(index + ',' + now);
        } else {
            divider.setAttribute('aria-valuenow', from);
            sync();
        }
    }

    root.addEventListener('pointerdown', event => {
        const divider = event.target instanceof Element ? event.target.closest('.toolbar-divider') : null;
        if (!divider || gesture || !event.isPrimary || event.button !== 0) return;
        const left = divider.closest('.design-toolbar-section');
        const sections = [...root.querySelectorAll('.design-toolbar-section')];
        const index = sections.indexOf(left);
        const right = sections[index + 1];
        if (!left || !right) return;
        const from = space(left);
        gesture = {
            divider, left, right, index, from, now: from,
            total: from + space(right),
            pointer: event.pointerId, startX: event.clientX, frame: 0,
            scale: measure(divider, left, from),
        };
        divider.classList.add('dragging');
        document.addEventListener('keydown', escape, true);
        try { divider.setPointerCapture(event.pointerId); } catch (e) { /* the pointer is already gone */ }
        // No text selection and no focus change while dragging.
        event.preventDefault();
        divider.focus({ preventScroll: true });
    }, options);
    root.addEventListener('pointermove', event => {
        if (!gesture || gesture.pointer !== event.pointerId) return;
        const moved = Math.round((event.clientX - gesture.startX) / gesture.scale);
        const next = Math.max(MIN, Math.min(gesture.from + moved, gesture.total - MIN));
        if (next === gesture.now) return;
        gesture.now = next;
        // One write per frame, however many pointer events arrive.
        gesture.frame ||= requestAnimationFrame(draw);
    }, options);
    root.addEventListener('pointerup', event => finish(event, true), options);
    root.addEventListener('pointercancel', event => finish(event, false), options);
    root.addEventListener('lostpointercapture', event => finish(event, false), options);
    // Double-click a divider to put every section back to its default size.
    root.addEventListener('dblclick', event => {
        if (!(event.target instanceof Element) || !event.target.closest('.toolbar-divider')) return;
        event.preventDefault();
        dioxus.send('reset');
    }, options);

    // The toolbar is gone when its screen is: a slow look is enough to end
    // this script (nothing else here outlives the toolbar's own listeners).
    const alive = setInterval(() => {
        if (root.isConnected) return;
        clearInterval(alive);
        gesture = undefined;
        document.removeEventListener('keydown', escape, true);
        lifetime.abort();
        saved.disconnect();
        resolve();
    }, 3000);
    sync();
});
