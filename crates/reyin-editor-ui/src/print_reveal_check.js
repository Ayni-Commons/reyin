// Replays the scroll of `print_reveal.js` with no browser: node runs it from the Rust test
// `a_tap_on_the_printer_button_scrolls_the_open_list_clear_of_the_pinned_bar`.
//
//   node print_reveal_check.js <script to replay>
//
// A phone shows the Print screen 900 px tall in a scrolling page. The pinned bar starts at 600 px.
// The printer list has just opened with its top at 560 px, and the Copies row ends at 780 px. The
// list must be scrolled up by 180 px (what the bar and the row need), never past its own top, and
// the focus must stay where the person tapped.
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

function replay({ listTop, copiesBottom, barTop, sticky }) {
  const rect = (top, bottom) => ({ top, bottom });
  let scrolled = null;
  let focused = null;
  const page = {
    parentElement: null,
    overflowY: "auto",
    scrollHeight: 2000,
    clientHeight: 900,
    getBoundingClientRect: () => rect(0, 900),
    scrollBy: (options) => { scrolled = options.top; },
  };
  const element = (extra) => ({ parentElement: page, hidden: false, ...extra });
  const list = element({ id: "print-printer-panel", getBoundingClientRect: () => rect(listTop, listTop + 300) });
  const button = element({ id: "print-primary-action", disabled: false, focus() { focused = "print"; } });
  const heading = element({ id: "print-one-title", focus() { focused = "heading"; } });
  const select = element({ id: "print-printer-select", getBoundingClientRect: () => rect(listTop - 60, listTop) });
  const bar = { getBoundingClientRect: () => rect(barTop, 900) };
  const copies = { getBoundingClientRect: () => rect(copiesBottom - 40, copiesBottom) };
  const byId = { "print-primary-action": button, "print-one-title": heading, "print-printer-panel": list, "print-printer-select": select };
  const context = {
    document: {
      getElementById: (id) => byId[id] || null,
      querySelector: (selector) => (selector === ".print-one-bottom" ? bar : selector === ".print-copies-row" ? copies : null),
      scrollingElement: page,
    },
    getComputedStyle: (el) => (el === bar ? { position: sticky ? "sticky" : "static" } : { overflowY: el.overflowY || "visible" }),
    innerHeight: 900,
    // The script waits for the page to settle; the replay runs it at once.
    setTimeout: (fn) => fn(),
  };
  vm.runInNewContext(fs.readFileSync(process.argv[2], "utf8"), context);
  return { scrolled, focused };
}

const phone = replay({ listTop: 560, copiesBottom: 780, barTop: 600, sticky: true });
check(phone.scrolled === 180, "the list must scroll up by 180, scrolled " + phone.scrolled);
check(phone.focused === null, "the tap must not move the focus, focused " + phone.focused);

const tablet = replay({ listTop: 100, copiesBottom: 400, barTop: 600, sticky: false });
check(tablet.scrolled === null, "nothing hides the list, scrolled " + tablet.scrolled);

if (failures) process.exit(1);
console.log("print reveal replay: ok");
