// Replays fast typing against `input_echo_guard.js` in the event and edit order of the mobile app,
// with no browser: node runs it from the Rust test `the_echo_guard_keeps_every_typed_character`.
//
//   node input_echo_guard_check.js <path of input_echo_guard.js>
//
// The model, from dioxus-desktop 0.7.10 and dioxus-interpreter-js 0.7.10:
// * a keystroke changes the field natively (no `value` setter), then fires `input`;
// * the framework hands the event to Rust synchronously (`handleVirtualdomEventSync`), Rust's
//   handler stores the field's text, and the render's edit arrives `lag` ms later, in order (one
//   WebSocket);
// * the edit is applied as `setAttributeInner` does: `if (node.value !== v) node.value = v`.
// The same replay runs without the guard first and must lose characters, so the replay is known
// to reproduce the fault it checks.
"use strict";
const fs = require("fs");
const vm = require("vm");

const source = fs.readFileSync(process.argv[2], "utf8");
let failures = 0;
function check(ok, what) {
  if (!ok) {
    failures += 1;
    console.error("FAIL: " + what);
  }
}

function makePage(withGuard) {
  const clock = { t: 0 };
  const listeners = { input: [], focusout: [] };
  class HTMLElement {}
  class HTMLInputElement extends HTMLElement {
    constructor() {
      super();
      this._text = "";
    }
  }
  class HTMLTextAreaElement extends HTMLInputElement {}
  for (const proto of [HTMLInputElement.prototype, HTMLTextAreaElement.prototype]) {
    Object.defineProperty(proto, "value", {
      configurable: true,
      enumerable: true,
      get() {
        return this._text;
      },
      set(v) {
        this._text = String(v);
      },
    });
  }
  const document = {
    addEventListener(name, fn) {
      if (listeners[name]) listeners[name].push(fn);
    },
  };
  const win = {
    HTMLInputElement,
    HTMLTextAreaElement,
    document,
    performance: { now: () => clock.t },
  };
  if (withGuard) vm.runInNewContext(source, { window: win });
  const fire = (name, target) => listeners[name].forEach((fn) => fn({ target }));
  return { clock, win, fire };
}

// A tiny event loop: tasks run in time order, ties in the order they were queued.
function run(page, field, steps, lagOf) {
  const tasks = [];
  let order = 0;
  const at = (t, fn) => tasks.push({ t, n: order++, fn });
  const rust = { text: field.value };
  let lastEdit = 0;
  for (const step of steps) {
    at(step.t, () => {
      step.apply(field);
      page.fire("input", field);
      rust.text = field.value; // the synchronous event: Rust's handler stores the text
      const shown = rust.text; // the render's `value` attribute
      lastEdit = Math.max(lastEdit, page.clock.t + lagOf());
      at(lastEdit, () => {
        if (field.value !== shown) field.value = shown; // setAttributeInner
      });
    });
  }
  while (tasks.length) {
    tasks.sort((a, b) => a.t - b.t || a.n - b.n);
    const task = tasks.shift();
    page.clock.t = task.t;
    task.fn();
  }
  return rust.text;
}

function typing(text, every, start = 0) {
  return [...text].map((ch, i) => ({ t: start + i * every, apply: (f) => (f._text += ch) }));
}

function seeded(seed) {
  let s = seed;
  return () => {
    s = (s * 1103515245 + 12345) & 0x7fffffff;
    return s / 0x7fffffff;
  };
}

const TEXT = "The quick brown fox jumps over the lazy dog 0123456789 Reyin label 40x40 mm";

for (const [name, every, lagOf] of [
  ["fixed lag between keystrokes", 25, () => 40],
  ["random lag up to three keystrokes", 20, ((r) => () => Math.floor(r() * 60))(seeded(7))],
]) {
  // Without the guard the replay must lose characters, or it is not replaying the fault.
  {
    const page = makePage(false);
    const field = new page.win.HTMLInputElement();
    const kept = run(page, field, typing(TEXT, every), lagOf);
    check(field.value !== TEXT, name + ": the replay without the guard lost nothing");
    check(kept === field.value, name + ": without the guard Rust and the field differ");
  }
  {
    const page = makePage(true);
    const field = new page.win.HTMLTextAreaElement();
    const kept = run(page, field, typing(TEXT, every), lagOf);
    check(field.value === TEXT, name + ": field kept " + JSON.stringify(field.value));
    check(kept === TEXT, name + ": Rust kept " + JSON.stringify(kept));
  }
}

// Backspaces typed fast are kept too.
{
  const page = makePage(true);
  const field = new page.win.HTMLInputElement();
  const steps = typing("abcdef", 20).concat(
    [0, 1, 2].map((i) => ({ t: 120 + i * 20, apply: (f) => (f._text = f._text.slice(0, -1)) })),
    typing("XYZ", 20, 180)
  );
  const kept = run(page, field, steps, () => 35);
  check(field.value === "abcXYZ" && kept === "abcXYZ", "backspaces: " + field.value);
}

// A write of a text the field never reported (a reset, a clamp) goes through.
{
  const page = makePage(true);
  const field = new page.win.HTMLInputElement();
  run(page, field, typing("12345", 20), () => 5);
  field.value = "99";
  check(field.value === "99", "a reset was ignored");
}

// A text typed twice while answers are late ("a", "ab", "a", "ac", then "d") is matched oldest
// first, so the late answer "ab" is still recognised after the first late "a" and the "d" typed
// next lands on "ac".
{
  const page = makePage(true);
  const field = new page.win.HTMLInputElement();
  const set = (text) => (f) => (f._text = text);
  const steps = ["a", "ab", "a", "ac"]
    .map((text, i) => ({ t: i * 20, apply: set(text) }))
    .concat(typing("d", 20, 90));
  const kept = run(page, field, steps, () => 60);
  check(field.value === "acd" && kept === "acd", "repeated texts: " + field.value);
}

// A deliberate revert to an earlier typed text goes through once the late answers came back,
// within the second: the answers took their texts off the list.
{
  const page = makePage(true);
  const field = new page.win.HTMLInputElement();
  const kept = run(page, field, typing("abc", 25), () => 40);
  check(field.value === "abc" && kept === "abc", "revert setup: " + field.value);
  field.value = "ab";
  check(field.value === "ab", "a deliberate revert to an earlier text was ignored");
}

// Clearing the field goes through after the person backspaced to empty and typed again.
{
  const page = makePage(true);
  const field = new page.win.HTMLInputElement();
  const steps = typing("a", 25).concat(
    [{ t: 25, apply: (f) => (f._text = "") }],
    typing("b", 25, 50)
  );
  const kept = run(page, field, steps, () => 40);
  check(field.value === "b" && kept === "b", "clear setup: " + field.value);
  field.value = "";
  check(field.value === "", "clearing to empty after a backspace was ignored");
}

// After the history window, or after leaving the field, an earlier text is written again.
{
  const page = makePage(true);
  const field = new page.win.HTMLInputElement();
  run(page, field, typing("ab", 20), () => 5);
  page.clock.t += 5000;
  field.value = "a";
  check(field.value === "a", "an old text was still treated as an echo after the window");
  run(page, field, typing("bc", 20, page.clock.t), () => 5);
  page.fire("focusout", field);
  field.value = "ab";
  check(field.value === "ab", "leaving the field did not forget its history");
}

if (failures) process.exit(1);
console.log("input echo guard: all replays kept every character");
