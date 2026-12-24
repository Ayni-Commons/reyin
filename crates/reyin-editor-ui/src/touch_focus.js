// Tells the style sheet when the last input was a touch (the mobile app, iOS and Android builds).
//
// The web view of a phone shows the focus ring on a heading or button that the app focuses by
// itself (a new screen's heading, Print) or that was just tapped, so a ring stays on screen after
// a tap. The ring is for keyboard users: this sets `data-input="touch"` on the page root while the
// last input was a finger or pen, and `data-input="keys"` as soon as a key is pressed (a keyboard
// attached to a tablet), so the style sheet can hide the ring after a touch only. Nothing is
// removed for the keyboard, and desktop and the browser build do not load this script.
(function (doc) {
  "use strict";
  var root = doc.documentElement;
  // A phone starts as touch; a key press (a keyboard on a tablet) switches to the keyboard.
  root.setAttribute("data-input", "touch");
  doc.addEventListener("pointerdown", function (e) {
    // Any pointerType but "mouse" (touch, pen, or an unknown one) counts as touch.
    root.setAttribute("data-input", e.pointerType === "mouse" ? "mouse" : "touch");
  }, true);
  // The Panels, More and Fit menus close on any tap outside them. The narrow layouts hide
  // the click-catching backdrop so the next tap reaches its control, so this closes an open menu by
  // pressing its own trigger (the summary of the Fit menu), which keeps one owner of the open
  // state. A tap on the other menu's button still opens that menu, and a tap on the menu's own
  // button or rows is left alone.
  doc.addEventListener("pointerdown", function (e) {
    var menus = doc.querySelectorAll(".design-panels-menu, .toolbar-more, .zoom-menu");
    for (var i = 0; i < menus.length; i++) {
      var trigger = menus[i].querySelector(':scope > button[aria-expanded="true"], :scope[open] > summary');
      if (trigger && !menus[i].contains(e.target)) { trigger.click(); }
    }
  }, true);
  // A mouse or trackpad moving over the page gets hover before its first click (an iPad with a trackpad).
  doc.addEventListener("pointermove", function (e) {
    if (e.pointerType === "mouse") { root.setAttribute("data-input", "mouse"); }
  }, true);
  // The on-screen keyboard. It covers the lower part of the page without resizing
  // the layout, so a box in a drawer or dialog can sit behind it while the person types. While a
  // text box inside a drawer or dialog has the focus (after a touch), the root carries the keyboard's
  // height in `--kb-inset` (the drawer body pads its end by it, so there is room to scroll) and the
  // box is scrolled into the part of the page the keyboard leaves free. When the box loses the
  // focus the inset is dropped.
  var vv = window.visualViewport;
  function editable(el) {
    if (!el || el.nodeType !== 1) { return false; }
    if (el.tagName === "TEXTAREA" || el.tagName === "SELECT" || el.isContentEditable) { return true; }
    return el.tagName === "INPUT" && !/^(checkbox|radio|button|submit|reset|range|color|file|image)$/.test(el.type);
  }
  function scroller(el) {
    for (var p = el.parentElement; p && p !== doc.body; p = p.parentElement) {
      var y = window.getComputedStyle(p).overflowY;
      if ((y === "auto" || y === "scroll") && p.scrollHeight > p.clientHeight) { return p; }
    }
    return null;
  }
  function freeBottom() { return vv ? vv.offsetTop + vv.height : window.innerHeight; }
  function reveal(el) {
    if (!el.isConnected || doc.activeElement !== el) { return; }
    var covered = Math.max(0, window.innerHeight - freeBottom());
    root.style.setProperty("--kb-inset", covered + "px");
    var margin = 12;
    var top = vv ? vv.offsetTop : 0;
    var r = el.getBoundingClientRect();
    var delta = 0;
    if (r.bottom > freeBottom() - margin) { delta = r.bottom - (freeBottom() - margin); }
    else if (r.top < top + margin) { delta = r.top - (top + margin); }
    if (delta === 0) { return; }
    var box = scroller(el);
    if (box) { box.scrollTop += delta; } else { el.scrollIntoView({ block: "nearest" }); }
  }
  var focused = null;
  function inDrawer(el) { return !!el.closest(".sheet, dialog") && root.getAttribute("data-input") === "touch"; }
  doc.addEventListener("focusin", function (e) {
    var el = e.target;
    if (!editable(el) || !inDrawer(el)) { return; }
    focused = el;
    // The keyboard takes a moment to slide up; check again as it settles.
    [0, 120, 350, 700].forEach(function (ms) { setTimeout(function () { reveal(el); }, ms); });
  });
  doc.addEventListener("focusout", function (e) {
    if (e.target !== focused) { return; }
    focused = null;
    setTimeout(function () {
      if (focused) { return; }
      root.style.removeProperty("--kb-inset");
    }, 60);
  });
  if (vv) {
    vv.addEventListener("resize", function () { if (focused) { reveal(focused); } });
  }
  doc.addEventListener("keydown", function () {
    root.setAttribute("data-input", "keys");
  }, true);
})(document);
