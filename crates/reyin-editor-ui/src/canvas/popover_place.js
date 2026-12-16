// Placement of a popover beside its element, shared by the quick tools and the
// text palette. Plain functions on plain rectangles ({ left, top, right, bottom }),
// so tests can run them on fake rectangles.
function clampTo(value, low, high) {
    return Math.max(low, Math.min(value, high));
}
// The rulers stick over the top and left of the workspace. The free area is what
// they leave: `topEdge` is the bottom of the top ruler and `leftEdge` the right of
// the left ruler (null when there is none).
function freeAreaOf(area, topEdge, leftEdge) {
    const left = leftEdge === null ? area.left : Math.max(area.left, leftEdge);
    const top = topEdge === null ? area.top : Math.max(area.top, topEdge);
    return { left, top, right: area.right, bottom: area.bottom, width: area.right - left, height: area.bottom - top };
}
// The places a popover of `width` x `height` may go, in the order of `order`
// (names among below, right, left, above). Its position along the element is
// clamped into the free area.
function spotsAround(anchor, host, width, height, gap, margin, order, aboveGap = gap) {
    const x = clampTo(anchor.left, host.left + margin, host.right - width - margin);
    const y = clampTo(anchor.top, host.top + margin, host.bottom - height - margin);
    const all = {
        below: { x, y: anchor.bottom + gap },
        right: { x: anchor.right + gap, y },
        left: { x: anchor.left - width - gap, y },
        above: { x, y: anchor.top - height - aboveGap },
    };
    return order.map((name) => all[name]);
}
// The first spot that lies wholly inside the free area; when none does, the
// spot at `fallback` (the area scrolls to it).
function pickSpot(spots, host, width, height, fallback) {
    const fits = ({ x, y }) => x >= host.left && x + width <= host.right
        && y >= host.top && y + height <= host.bottom;
    return spots.find(fits) ?? spots[fallback];
}
