const toolbar = document.getElementById('canvas-quick-editor');
const element = toolbar?.closest('.canvas-element');
const workspace = toolbar?.closest('.workspace');
const canvas = toolbar?.closest('.canvas');
if (!toolbar || !element || !workspace || !canvas) return;

let frame;
const margin = 8;
const gap = 12;
const clamp = (value, low, high) => Math.max(low, Math.min(value, high));
function place() {
    if (!toolbar.isConnected) return;
    if (!workspace.offsetWidth) { setTimeout(schedule, 200); return; }
    const host = workspace.getBoundingClientRect();
    const selected = element.getBoundingClientRect();
    const uiScale = host.width / workspace.offsetWidth;
    const inverseZoom = clamp(Number(toolbar.dataset.inverseZoom) || 1, 0.1, 100);
    const scale = uiScale / inverseZoom;
    toolbar.style.transform = `scale(${inverseZoom})`;
    toolbar.style.maxWidth = `${clamp((host.width - 2 * margin) / uiScale, 72, 290)}px`;
    const { width, height } = toolbar.getBoundingClientRect();
    const left = clamp(selected.left, host.left + margin, host.right - width - margin);
    const top = clamp(selected.top, host.top + margin, host.bottom - height - margin);
    const candidates = [
        { x: left, y: selected.bottom + gap },
        { x: selected.right + gap, y: top },
        { x: selected.left - width - gap, y: top },
        { x: left, y: selected.top - height - 2 * gap },
    ];
    const fits = ({ x, y }) => x >= host.left && x + width <= host.right
        && y >= host.top && y + height <= host.bottom;
    // When the element fills the workspace, let its scrolling area extend below
    // the element so the controls are still reachable without covering it.
    const position = candidates.find(fits) ?? candidates[0];
    toolbar.style.left = `${(position.x - selected.left) / scale - element.clientLeft}px`;
    toolbar.style.top = `${(position.y - selected.top) / scale - element.clientTop}px`;
    toolbar.style.visibility = 'visible';
}

function schedule() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(place);
}
const resize = new ResizeObserver(schedule);
for (const node of [workspace, element, toolbar]) resize.observe(node);
const geometry = new MutationObserver(schedule);
geometry.observe(element, { attributes: true, attributeFilter: ['style'] });
geometry.observe(canvas, { attributes: true, attributeFilter: ['style'] });
geometry.observe(toolbar, { attributes: true, attributeFilter: ['data-inverse-zoom'] });
const dispose = new MutationObserver(() => {
    if (toolbar.isConnected) return;
    dispose.disconnect();
    resize.disconnect();
    geometry.disconnect();
    workspace.removeEventListener('scroll', schedule);
    cancelAnimationFrame(frame);
});
dispose.observe(document.body, { childList: true, subtree: true });
workspace.addEventListener('scroll', schedule, { passive: true });
// Place once now: a window that is not in front gets no animation frames, and the
// controls must not stay hidden until one arrives.
place();
schedule();
