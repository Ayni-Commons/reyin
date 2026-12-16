const toolbar = document.getElementById('canvas-quick-editor');
const element = toolbar?.closest('.canvas-element');
const workspace = toolbar?.closest('.workspace');
const canvas = toolbar?.closest('.canvas');
if (!toolbar || !element || !workspace || !canvas) return;

let frame;
const margin = 8;
const gap = 12;
const clamp = (value, low, high) => Math.max(low, Math.min(value, high));
// The rulers stick over the workspace: the popover belongs in the area they leave
// free, so it flips below the element when there is no room above.
function freeArea() {
    const edge = (selector, side) => {
        const ruler = workspace.querySelector(selector);
        return ruler ? ruler.getBoundingClientRect()[side] : null;
    };
    return freeAreaOf(workspace.getBoundingClientRect(), edge('.canvas-ruler-h', 'bottom'), edge('.canvas-ruler-v', 'right'));
}
function place() {
    if (!toolbar.isConnected) return;
    if (!workspace.offsetWidth) { setTimeout(schedule, 200); return; }
    const host = freeArea();
    const selected = element.getBoundingClientRect();
    const uiScale = workspace.getBoundingClientRect().width / workspace.offsetWidth;
    const inverseZoom = clamp(Number(toolbar.dataset.inverseZoom) || 1, 0.1, 100);
    const scale = uiScale / inverseZoom;
    toolbar.style.transform = `scale(${inverseZoom})`;
    toolbar.style.maxWidth = `${clamp((host.width - 2 * margin) / uiScale, 72, 290)}px`;
    const { width, height } = toolbar.getBoundingClientRect();
    const spots = spotsAround(selected, host, width, height, gap, margin,
        ['below', 'right', 'left', 'above'], 2 * gap);
    // When the element fills the workspace, let its scrolling area extend below
    // the element so the controls are still reachable without covering it.
    const position = pickSpot(spots, host, width, height, 0);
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
