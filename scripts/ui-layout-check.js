// Layout acceptance check for the Reyin editor (design-system rule 10).
//
// It loads the editor in same-origin iframes, so the page it runs on must allow
// frames. The shipped page does not: `index.html` carries a Content-Security-Policy
// <meta> element with `frame-src 'none'`, and `dx serve --web` serves that same
// `index.html`, so it fails too. The build that works is a copy of the
// `dx build --web --release` output (the `public` folder) whose `index.html` has
// that <meta> element removed, served from any static server. Run it either by
// pasting this file into that page's console (or the built-in browser's JavaScript
// tool), or by adding `<script src="ui-layout-check.js"></script>` to the copy's
// `index.html` (with the file in the same folder). Then:
//
//   await window.reyinLayoutCheck()                 // the six audited sizes x scales 80..150
//   await window.reyinLayoutCheck({sizes:[[1000,640]], scales:[100]})
//
// For every size and interface scale it loads the editor in a same-origin iframe
// of that size, opens Design, and asserts: no two controls overlap, no control is
// clipped by the window or by an ancestor that hides overflow, and the page does
// not scroll sideways. It resolves to {checked, violations}; an empty
// `violations` list is a pass. It then repeats the check at 1024, 1280 and 1440 px wide
// (100%) with each side panel open: the Variables panel on the left, the right dock, and both.
// There the Queue and Print buttons must stay inside the toolbar. Pass `{sidePanels:false}`
// to skip those runs, or `{sizes:[...]}` to check only the sizes you name. It changes the remembered interface scale in
// localStorage and restores it at the end.
(function () {
  const SIZES = [[1920, 1080], [1440, 900], [1000, 640], [820, 640], [560, 640], [390, 844]];
  const SCALES = [80, 90, 100, 110, 125, 150];
  const PANEL_SIZES = [[1024, 768], [1280, 900], [1440, 900]];
  const PANEL_STATES = ['variables', 'right dock', 'variables + right dock'];
  const PINS_KEY = 'reyin.design-pinned-flyouts';
  const SCALE_KEY = 'reyin.ui-scale';
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const CONTROLS = 'button, input:not([type=file]), select, textarea, a[href], [role=button], label.file-open';

  function visible(el, win) {
    const r = el.getBoundingClientRect();
    if (r.width <= 1 || r.height <= 1) return null;
    const st = win.getComputedStyle(el);
    if (st.visibility === 'hidden' || st.display === 'none') return null;
    // The body of a closed <details> is laid out but never painted (content-visibility).
    const det = el.closest('details:not([open])');
    if (det && !el.closest('summary')) return null;
    return r;
  }

  function inspect(doc, label) {
    const win = doc.defaultView;
    const out = [];
    const vw = win.innerWidth;
    const vh = win.innerHeight;
    const items = [];
    const dockToggle = doc.querySelector('.right-dock-toggle');
    if (dockToggle) {
      const stage = doc.querySelector('.canvas-stage').getBoundingClientRect();
      const button = dockToggle.getBoundingClientRect();
      if (button.right > stage.right + 1 || button.left < stage.left - 1 ||
          button.top < stage.top - 1 || button.bottom > stage.bottom + 1) {
        out.push(`${label}: dock chevron is outside the canvas stage`);
      }
    }
    for (const el of doc.querySelectorAll(CONTROLS)) {
      if (el.closest('.canvas-root, dialog:not([open]), [hidden]')) continue;
      const r = visible(el, win);
      if (!r) continue;
      items.push({ el, r });
    }
    const name = (el) => (el.getAttribute('aria-label') || el.textContent || el.id || el.tagName).trim().slice(0, 28);
    // A control inside a scroll container that really scrolls is reachable.
    const scrollable = (el) => {
      for (let a = el.parentElement; a && a !== doc.documentElement; a = a.parentElement) {
        const st = win.getComputedStyle(a);
        if ((st.overflowY === 'auto' || st.overflowY === 'scroll') && a.scrollHeight > a.clientHeight + 1) return true;
      }
      return false;
    };
    for (const { el, r } of items) {
      if (scrollable(el)) continue;
      if (r.left < -1 || r.top < -1 || r.right > vw + 1 || r.bottom > vh + 1) {
        out.push(`${label}: "${name(el)}" outside the window`);
        continue;
      }
      for (let a = el.parentElement; a && a !== doc.documentElement; a = a.parentElement) {
        const st = win.getComputedStyle(a);
        const clipX = st.overflowX === 'hidden' || st.overflowX === 'clip';
        const clipY = st.overflowY === 'hidden' || st.overflowY === 'clip';
        if (!clipX && !clipY) continue;
        const ar = a.getBoundingClientRect();
        if ((clipX && (r.left < ar.left - 1 || r.right > ar.right + 1)) ||
            (clipY && (r.top < ar.top - 1 || r.bottom > ar.bottom + 1))) {
          out.push(`${label}: "${name(el)}" clipped by ${a.className || a.tagName}`);
          break;
        }
      }
    }
    for (let i = 0; i < items.length; i++) {
      for (let j = i + 1; j < items.length; j++) {
        const A = items[i], B = items[j];
        if (A.el.contains(B.el) || B.el.contains(A.el)) continue;
        const w = Math.min(A.r.right, B.r.right) - Math.max(A.r.left, B.r.left);
        const h = Math.min(A.r.bottom, B.r.bottom) - Math.max(A.r.top, B.r.top);
        if (w > 1 && h > 1) out.push(`${label}: "${name(A.el)}" overlaps "${name(B.el)}"`);
      }
    }
    if (doc.documentElement.scrollWidth > vw + 1) out.push(`${label}: page scrolls sideways`);
    return out;
  }

  async function open(w, h) {
    const f = document.createElement('iframe');
    f.style.cssText = `position:fixed;left:0;top:0;width:${w}px;height:${h}px;border:0;z-index:99999;background:#fff`;
    f.src = location.origin + '/?layout-check=' + Date.now();
    document.body.appendChild(f);
    // A page that forbids frames (the shipped policy) leaves no readable document.
    await sleep(500);
    let readable = false;
    try { readable = !!f.contentDocument; } catch (e) { /* blocked frame */ }
    if (!readable) {
      f.remove();
      throw new Error('layout check: the page forbids frames (frame-src); run it on a build without the Content-Security-Policy meta element, see the top of ui-layout-check.js');
    }
    const doc = () => f.contentDocument;
    // The old top row (.mode-row) is gone; wait for the shell and its layout mode.
    for (let i = 0; i < 100 && !(doc().querySelector('.app') && doc().documentElement.dataset.layout); i++) await sleep(100);
    // The Welcome screen opens first: the Design card closes it (same as Esc).
    // With "Don't show at startup" stored, Welcome is absent and Design may not be the open
    // screen: go Home first, then use the Design card.
    let card = doc().getElementById('welcome-card-2');
    if (!card) {
      const home = [...doc().querySelectorAll('button')].find((b) => b.getAttribute('aria-label') === 'Home' && b.getBoundingClientRect().width > 0);
      if (home) { home.click(); await sleep(300); card = doc().getElementById('welcome-card-2'); }
    }
    if (card) card.click();
    const shown = () => { const w = doc().querySelector('.design-workspace'); return !!w && !w.closest('[hidden]') && w.getBoundingClientRect().width > 0; };
    for (let i = 0; i < 30 && !(shown() && !doc().querySelector('.welcome')); i++) await sleep(100);
    await sleep(400);
    return f;
  }

  const shownButton = (doc, test) => [...doc.querySelectorAll('button')].find((b) => b.getBoundingClientRect().width > 0 && test(b));

  // Open the side panels a state names, the way a person does: the rail's Variables
  // button, and the right dock's chevron.
  // Returns what went wrong: a click that opened nothing (a pinned panel would be toggled
  // closed, for example) must not pass as "the panel is open".
  async function openPanels(doc, state, label) {
    const out = [];
    if (state.includes('variables')) {
      const v = shownButton(doc, (b) => b.textContent.trim() === 'Variables');
      if (v) v.click();
    }
    if (state.includes('right dock')) {
      const d = shownButton(doc, (b) => b.getAttribute('aria-label') === 'Expand right dock');
      if (d) d.click();
    }
    await sleep(500);
    if (state.includes('variables') && !doc.querySelector('#flyout-stack .flyout')) out.push(`${label}: the Variables panel did not open`);
    // Below the width where the right dock is docked it has no chevron and nothing to open.
    const dockable = !!doc.querySelector('.right-dock-toggle');
    if (state.includes('right dock') && dockable && !doc.querySelector('.right-stack')) out.push(`${label}: the right dock did not open`);
    return out;
  }

  // Queue and Print are the main actions: with a panel open both must be inside the toolbar.
  function mainActions(doc, label) {
    const out = [];
    const bar = doc.querySelector('.design-toolbar');
    const b = bar && bar.getBoundingClientRect();
    for (const [what, test] of [['Print', (x) => x.textContent.trim() === 'Print'], ['Print queue', (x) => (x.getAttribute('aria-label') || '').startsWith('Print queue')]]) {
      const el = bar && shownButton(bar.ownerDocument, (x) => bar.contains(x) && test(x));
      const r = el && el.getBoundingClientRect();
      if (!r) out.push(`${label}: "${what}" is not on the toolbar`);
      else if (r.right > b.right + 1 || r.left < b.left - 1) out.push(`${label}: "${what}" is outside the toolbar`);
      else if (r.right > doc.defaultView.innerWidth + 1) out.push(`${label}: "${what}" is outside the window`);
    }
    return out;
  }

  window.reyinLayoutCheck = async function (opts) {
    const sizes = (opts && opts.sizes) || SIZES;
    const scales = (opts && opts.scales) || SCALES;
    const saved = localStorage.getItem(SCALE_KEY);
    const savedPins = localStorage.getItem(PINS_KEY);
    const violations = [];
    let checked = 0;
    try {
      for (const scale of scales) {
        localStorage.setItem(SCALE_KEY, String(scale));
        for (const [w, h] of sizes) {
          const f = await open(w, h);
          const layout = f.contentDocument.documentElement.dataset.layout;
          const eff = w / (scale / 100);
          const want = eff >= 1100 ? 'wide' : eff >= 820 ? 'medium' : eff >= 560 ? 'narrow' : 'compact';
          const label = `${w}x${h} @${scale}% (${layout})`;
          const dw = f.contentDocument.querySelector('.design-workspace');
          if (!dw || dw.closest('[hidden]') || dw.getBoundingClientRect().width <= 0) {
            violations.push(`${label}: the Design workspace did not load`);
          } else {
            if (layout !== want) violations.push(`${label}: layout should be ${want}`);
            violations.push(...inspect(f.contentDocument, label));
          }
          checked += 1;
          f.remove();
        }
      }
      if (!opts || opts.sidePanels !== false) {
        localStorage.setItem(SCALE_KEY, '100');
        // No pinned panel: a pinned one starts open and the click would close it.
        localStorage.removeItem(PINS_KEY);
        for (const [w, h] of (opts && opts.sizes) || PANEL_SIZES) {
          for (const state of PANEL_STATES) {
            const f = await open(w, h);
            const label = `${w}x${h} @100% with ${state}`;
            const dw = f.contentDocument.querySelector('.design-workspace');
            if (!dw || dw.closest('[hidden]') || dw.getBoundingClientRect().width <= 0) {
              violations.push(`${label}: the Design workspace did not load`);
            } else {
              const opened = await openPanels(f.contentDocument, state, label);
              violations.push(...opened);
              if (!opened.length) violations.push(...inspect(f.contentDocument, label), ...mainActions(f.contentDocument, label));
            }
            checked += 1;
            f.remove();
          }
        }
      }
    } finally {
      if (savedPins === null) localStorage.removeItem(PINS_KEY); else localStorage.setItem(PINS_KEY, savedPins);
      if (saved === null) localStorage.removeItem(SCALE_KEY); else localStorage.setItem(SCALE_KEY, saved);
    }
    return { checked, violations };
  };
})();
