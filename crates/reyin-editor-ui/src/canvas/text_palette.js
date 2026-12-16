return (() => {
    const editor = document.getElementById('canvas-text-edit');
    const palette = document.getElementById('canvas-text-palette');
    // The layer that draws the styled parts behind the box; absent when it is off.
    const mirror = document.getElementById('canvas-text-mirror');
    const box = editor?.closest('.canvas-text-editor');
    const workspace = editor?.closest('.workspace');
    const canvas = editor?.closest('.canvas');
    if (!editor || !palette || !box || !workspace || !canvas) return;

    const options = { block: 'nearest', inline: 'nearest' };
    const margin = 8;
    const gap = 8;
    // WebKit can blur the textarea when a palette button is clicked, without
    // transferring focus to the button. End the session only on a real exit.
    let resolve;
    const done = new Promise(complete => { resolve = complete; });
    const lifetime = new AbortController();
    const capture = { capture: true, signal: lifetime.signal };
    function outside(event) {
        if (box.isConnected && !box.contains(event.target)) {
            lifetime.abort();
            dioxus.send({ t: 'end' });
        }
    }
    document.addEventListener('pointerdown', outside, capture);
    document.addEventListener('focusin', outside, capture);
    // The box owns the selection. Every change is reported once, as UTF-16 offsets,
    // so a style button knows which part of the text it acts on. The length of the
    // text goes with it: a caret that moved because of typing is told from one that
    // was moved, whichever arrives first, the new text or this report.
    let selStart = -1;
    let selEnd = -1;
    function report() {
        if (lifetime.signal.aborted || !editor.isConnected) return;
        const s = editor.selectionStart;
        const e = editor.selectionEnd;
        if (s === selStart && e === selEnd) return;
        selStart = s;
        selEnd = e;
        dioxus.send({ t: 'sel', s, e, n: editor.value.length });
    }
    for (const type of ['select', 'keyup', 'pointerup', 'input', 'focus']) {
        editor.addEventListener(type, report, { signal: lifetime.signal });
    }
    // A drag that ends outside the box, and a selection changed without a key or a
    // pointer (the context menu's Select all).
    document.addEventListener('pointerup', report, capture);
    document.addEventListener('selectionchange', () => {
        if (document.activeElement === editor) report();
    }, { signal: lifetime.signal });
    // Cmd+B, I, U on a Mac and Ctrl+B, I, U elsewhere format the selection, in the
    // typing box only. An input method that is composing keeps its keys; a held key
    // acts once; with Alt or Shift, or with the other of Cmd and Ctrl (Ctrl+B moves
    // the caret on a Mac), the key belongs to someone else.
    const mac = /Mac|iPhone|iPad|iPod/.test(navigator.platform || navigator.userAgent || '');
    editor.addEventListener('keydown', (event) => {
        if (event.isComposing || event.repeat || event.altKey || event.shiftKey) return;
        if (mac ? !(event.metaKey && !event.ctrlKey) : !(event.ctrlKey && !event.metaKey)) return;
        const k = String(event.key).toLowerCase();
        if (k !== 'b' && k !== 'i' && k !== 'u') return;
        event.preventDefault();
        report();
        dioxus.send({ t: 'fmt', k, s: editor.selectionStart, e: editor.selectionEnd });
    }, { signal: lifetime.signal });
    // Pressing a palette button with the pointer must not take the focus, or the
    // selection it formats would stop showing.
    palette.addEventListener('mousedown', (event) => {
        if (event.target instanceof Element && event.target.closest('button')) {
            event.preventDefault();
        }
    }, { signal: lifetime.signal });
    box.addEventListener('click', (event) => {
        const button = event.target instanceof Element
            && palette.contains(event.target) && event.target.closest('button');
        // A button pressed with the pointer gives the caret back with the same
        // selection; one pressed from the keyboard keeps the focus.
        const pointer = Boolean(button) && event.detail > 0;
        const s = selStart;
        const e = selEnd;
        // A timer, not an animation frame: the caret must come back even when the
        // window gets no frames.
        setTimeout(() => {
            if (lifetime.signal.aborted || !editor.isConnected) return;
            const active = document.activeElement;
            if (active === document.body || (pointer && active !== editor)) {
                editor.focus({ preventScroll: true });
            }
            if (pointer && s >= 0 && document.activeElement === editor
                && (editor.selectionStart !== s || editor.selectionEnd !== e)) {
                editor.setSelectionRange(s, e);
                report();
            }
        }, 0);
    }, { signal: lifetime.signal });
    // A choice from a list leaves the focus on the list: give the caret back, so
    // typing and Enter keep working.
    // Only after a choice made with the pointer: someone walking a list with the arrow
    // keys keeps the focus on the list.
    let pointerChoice = false;
    palette.addEventListener('pointerdown', () => { pointerChoice = true; }, { signal: lifetime.signal });
    palette.addEventListener('keydown', () => { pointerChoice = false; }, { signal: lifetime.signal });
    palette.addEventListener('change', (event) => {
        if (pointerChoice && event.target instanceof HTMLSelectElement) {
            setTimeout(() => {
                if (!lifetime.signal.aborted && editor.isConnected) {
                    editor.focus({ preventScroll: true });
                }
            }, 0);
        }
    }, { signal: lifetime.signal });
    if (document.activeElement !== editor) editor.focus({ preventScroll: true });
    report();
    let first = true;
    let frame;
    const bounded = (value, low, high) => Math.max(low, Math.min(Number(value) || low, high));
    // The box can scroll to its caret; the styled parts behind it follow.
    function follow() {
        if (!mirror) return;
        mirror.scrollTop = editor.scrollTop;
        mirror.scrollLeft = editor.scrollLeft;
    }
    editor.addEventListener('scroll', follow, { signal: lifetime.signal });
    editor.addEventListener('input', follow, { signal: lifetime.signal });
    // The layer is drawn again after each change of the draft, later than the input
    // event: follow once more when its content has changed.
    const redrawn = new MutationObserver(follow);
    if (mirror) redrawn.observe(mirror, { childList: true, subtree: true, characterData: true });
    function applyFormatting() {
        const data = editor.dataset;
        // The label prints with its own bundled fonts, which the page does not have:
        // the typing box shows the fixed-width family as a fixed-width font and every
        // other choice in the interface font, never a font the label would not print.
        const family = (data.font || '').trim().toLowerCase() === 'noto sans mono'
            ? '"Noto Sans Mono", ui-monospace, Menlo, Consolas, monospace' : '';
        // Canvas pixels are printer dots: a point is dpi / 72 of them.
        const size = (bounded(data.pointSize, 1, 2048) * bounded(data.pxPerPt, 0.5, 200)) + 'px';
        const lineHeight = String(bounded(data.lineSpacing, 0.5, 5));
        const align = ['left', 'center', 'right', 'justify'].includes(data.align) ? data.align : 'left';
        const weight = bounded(data.fontWeight, 100, 900);
        // The layer behind the box breaks its lines where the box does only with the
        // same font, size, line height, alignment and weight.
        for (const target of [editor, mirror]) {
            if (!target) continue;
            target.style.fontFamily = family;
            target.style.fontSize = size;
            target.style.lineHeight = lineHeight;
            target.style.textAlign = align;
            target.style.fontWeight = weight;
        }
        editor.style.fontStyle = data.italic === 'true' ? 'italic' : 'normal';
        editor.style.textDecoration = [
            data.underline === 'true' ? 'underline' : '',
            data.strikethrough === 'true' ? 'line-through' : '',
        ].filter(Boolean).join(' ') || 'none';
        palette.style.transform = 'scale(' + bounded(box.dataset.inverseZoom, 0.1, 4) + ')';
    }
    // The rulers stick over the workspace: the palette belongs in the area they leave
    // free, so it flips below the element when there is no room above.
    function freeArea() {
        const edge = (selector, side) => {
            const ruler = workspace.querySelector(selector);
            return ruler ? ruler.getBoundingClientRect()[side] : null;
        };
        return freeAreaOf(workspace.getBoundingClientRect(), edge('.canvas-ruler-h', 'bottom'), edge('.canvas-ruler-v', 'right'));
    }
    function place() {
        if (!editor.isConnected || !palette.isConnected) return;
        applyFormatting();
        follow();
        const edit = editor.getBoundingClientRect();
        const host = freeArea();
        const scale = editor.offsetWidth ? edit.width / editor.offsetWidth : 1;
        const inverseZoom = bounded(box.dataset.inverseZoom, 0.1, 4);
        const uiScale = scale * inverseZoom;
        palette.style.maxWidth = Math.min(290, Math.max(120, (host.width - 2 * margin) / uiScale)) + 'px';
        const { width, height } = palette.getBoundingClientRect();
        const spots = spotsAround(edit, host, width, height, gap, margin,
            ['above', 'below', 'right', 'left']);
        const rect = pickSpot(spots, host, width, height, 1);
        const fitsHost = rect.x >= host.left && rect.y >= host.top
            && rect.x + width <= host.right && rect.y + height <= host.bottom;
        palette.style.left = ((rect.x - edit.left) / scale) + 'px';
        palette.style.top = ((rect.y - edit.top) / scale) + 'px';
        palette.style.visibility = 'visible';
        if (first && !fitsHost) {
            first = false;
            palette.scrollIntoView(options);
        }
        first = false;
    }
    function schedule() {
        cancelAnimationFrame(frame);
        frame = requestAnimationFrame(place);
    }
    const resize = new ResizeObserver(schedule);
    for (const element of [editor, palette, workspace]) resize.observe(element);
    const zoom = new MutationObserver(schedule);
    zoom.observe(canvas, { attributes: true, attributeFilter: ['style'] });
    zoom.observe(box, {
        attributes: true, subtree: true,
        attributeFilter: ['data-inverse-zoom', 'data-font', 'data-point-size', 'data-px-per-pt',
            'data-line-spacing', 'data-align',
            'data-font-weight', 'data-italic', 'data-underline', 'data-strikethrough'],
    });
    const dispose = new MutationObserver(() => {
        if (!editor.isConnected || !palette.isConnected) {
            lifetime.abort();
            resolve();
            resize.disconnect();
            zoom.disconnect();
            redrawn.disconnect();
            dispose.disconnect();
            workspace.removeEventListener('scroll', schedule);
            cancelAnimationFrame(frame);
        }
    });
    dispose.observe(document.body, { childList: true, subtree: true });
    workspace.addEventListener('scroll', schedule, { passive: true });
    // Place once now: a window that is not in front gets no animation frames, and the
    // controls must not stay hidden until one arrives.
    place();
    schedule();
    return done;
})()
