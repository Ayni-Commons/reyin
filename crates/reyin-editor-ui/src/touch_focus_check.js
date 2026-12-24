// Replays the keyboard handling of `touch_focus.js` with no browser: node runs it from the Rust test
// `a_text_box_in_a_drawer_is_scrolled_above_the_keyboard`.
//
//   node touch_focus_check.js <path of touch_focus.js>
//
// A phone shows a drawer 900 px tall; its keyboard leaves the top 500 px free (the visual viewport).
// A box at 600 to 640 px inside the drawer body must be scrolled above 488 px, the keyboard's height
// must be on the root while it has the focus, and it must be dropped when it loses the focus.
"use strict";
const fs = require("fs");
const vm = require("vm");

let failures = 0;
function check(ok, what) {
  if (!ok) {
    failures += 1;
    console.error("FAIL: " + what);
  }
}
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

function run(extra = {}) {
  const handlers = {};
  const root = {
    attrs: {},
    props: {},
    setAttribute(k, v) { this.attrs[k] = v; },
    getAttribute(k) { return this.attrs[k] ?? null; },
    style: {
      setProperty(k, v) { root.props[k] = v; },
      removeProperty(k) { delete root.props[k]; },
    },
  };
  const sheet = { nodeType: 1, tagName: "DIALOG", classes: ["sheet"], parentElement: null };
  const body = {
    nodeType: 1, tagName: "DIV", classes: ["sheet-body"], parentElement: sheet,
    overflowY: "auto", scrollHeight: 1400, clientHeight: 900, scrollTop: 0,
  };
  const input = {
    nodeType: 1, tagName: "INPUT", type: "text", isContentEditable: false, parentElement: body,
    isConnected: true, top: 600, height: 40,
    getBoundingClientRect() {
      const top = this.top - body.scrollTop;
      return { top, bottom: top + this.height };
    },
    scrollIntoView() { check(false, "the scroll box must be used, not scrollIntoView"); },
    closest(selector) {
      for (let n = this; n; n = n.parentElement) {
        if (selector.split(",").some((s) => n.classes?.includes(s.trim().replace(/^\./, "")) || n.tagName.toLowerCase() === s.trim())) return n;
      }
      return null;
    },
  };
  const doc = {
    documentElement: root,
    body: { nodeType: 1, tagName: "BODY" },
    activeElement: null,
    addEventListener(type, fn) { (handlers[type] ||= []).push(fn); },
    querySelectorAll() { return extra.menus || []; },
  };
  const vvHandlers = [];
  const win = {
    document: doc,
    innerHeight: 900,
    scrollX: 0,
    scrollY: 0,
    scrolledTo: null,
    visualViewport: { offsetTop: 0, height: 900, addEventListener(t, fn) { vvHandlers.push(fn); } },
    getComputedStyle(el) { return { overflowY: el.overflowY || "visible" }; },
    scrollTo(x, y) { win.scrolledTo = [x, y]; },
    setTimeout, clearTimeout,
  };
  win.window = win;
  const source = fs.readFileSync(process.argv[2], "utf8");
  vm.runInNewContext(source, win);
  return { handlers, vvHandlers, root, body, input, doc, win, ...extra };
}

(async () => {
  const page = run();
  const { handlers, root, body, input, doc, win } = page;
  const fire = (type, target) => (handlers[type] || []).forEach((fn) => fn({ target }));
  win.visualViewport.height = 500; // the keyboard is up
  doc.activeElement = input;
  fire("focusin", input);
  await sleep(900);
  const bottom = input.getBoundingClientRect().bottom;
  check(bottom <= 500 - 12, "the box must end above the keyboard, ends at " + bottom);
  check(body.scrollTop > 0, "the drawer body must have been scrolled");
  check(root.props["--kb-inset"] === "400px", "the keyboard height is on the root: " + root.props["--kb-inset"]);

  // The keyboard closes: the inset is dropped.
  win.visualViewport.height = 900;
  doc.activeElement = null;
  fire("focusout", input);
  await sleep(200);
  check(!("--kb-inset" in root.props), "the inset must be dropped after the focus leaves");

  // A mouse user (desktop browser, a trackpad on a tablet) is left alone.
  const mouse = run();
  mouse.root.setAttribute("data-input", "mouse");
  mouse.win.visualViewport.height = 500;
  mouse.doc.activeElement = mouse.input;
  (mouse.handlers.focusin || []).forEach((fn) => fn({ target: mouse.input }));
  await sleep(300);
  check(mouse.body.scrollTop === 0, "a mouse user's drawer must not be scrolled");

  // A tap outside an open toolbar menu presses the menu's own button: the Fit menu is a `details`
  // whose button is its `summary`, the others have a button with `aria-expanded`.
  const inside = {};
  const outside = {};
  const menu = (open) => {
    const trigger = { clicks: 0, click() { this.clicks += 1; } };
    return {
      trigger,
      contains: (node) => node === inside,
      querySelector: (selector) => (open && selector.includes(":scope[open] > summary") ? trigger : null),
    };
  };
  const fit = menu(true);
  const shut = menu(false);
  const taps = run({ menus: [fit, shut] });
  const tap = (target) => taps.handlers.pointerdown.forEach((fn) => fn({ target, pointerType: "touch" }));
  tap(inside);
  check(fit.trigger.clicks === 0, "a tap inside the Fit menu must leave it open");
  tap(outside);
  check(fit.trigger.clicks === 1, "a tap outside must close the open Fit menu, clicks " + fit.trigger.clicks);
  check(shut.trigger.clicks === 0, "a closed menu has nothing to close");

  if (failures) process.exit(1);
  console.log("touch focus replay: ok");
})();
