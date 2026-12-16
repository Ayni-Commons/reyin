// Keeps every typed character in the mobile app's text fields (iOS and Android builds; MO-3b).
//
// Why characters were lost: the native app (dioxus-desktop 0.7 in the system web view) hands
// each `input` event to Rust synchronously, but sends the page edits a render produces back over
// a WebSocket, so they land a little later. A controlled field (`value: "{text}"`) re-renders
// with the text of keystroke n; when that edit arrives after keystroke n+1 is already in the
// field, the framework writes the older text over it (`setAttributeInner` sets `node.value`
// whenever it differs). The next keystroke then builds on the older text and a character is
// gone. The web build applies edits in the same task as the event, so it never sees this.
//
// What this does: per field it keeps the texts the field reported in its `input` events that
// have not come back yet, oldest first. The renders answer those events in the same order, so a
// write of one of those texts that is not the newest is the late answer to an earlier keystroke:
// it is ignored, and it and every older text are taken off the list (they can no longer come
// back). Any other write (a reset, a clamp or a value Rust chose) goes through and empties the
// list; so does leaving the field, and texts older than a second are dropped.
//
// What it cannot tell apart: the framework skips a write when the field already shows the text,
// so an answer that changed nothing is never seen and its text stays on the list. A deliberate
// write, within a second, of a text the person typed earlier whose own answer was skipped that
// way is therefore taken for a late answer and ignored. A write of the seed text, of an empty
// field the person did not type, or of any text after the list moved past it goes through.
//
// Installed by the mobile app only, after the policy and before the framework's loader
// (`page::mobile_head`). The replay test `input_echo_guard_check.js` drives it through the same
// event and edit order.
(function (win) {
  "use strict";
  // A late answer arrives within one render round trip; a second is far beyond that.
  var WINDOW_MS = 1000;
  // Bounds the memory a field can hold when its answers never come back (each one a no-op).
  var KEEP = 64;
  var waiting = new WeakMap();

  function now() {
    return win.performance.now();
  }

  function isField(node) {
    return node instanceof win.HTMLInputElement || node instanceof win.HTMLTextAreaElement;
  }

  function recent(node) {
    var list = waiting.get(node);
    if (!list) return [];
    var since = now() - WINDOW_MS;
    return list.filter(function (entry) {
      return entry.at >= since;
    });
  }

  function guard(proto) {
    var native = Object.getOwnPropertyDescriptor(proto, "value");
    if (!native || !native.get || !native.set) return;
    Object.defineProperty(proto, "value", {
      configurable: true,
      enumerable: native.enumerable,
      get: function () {
        return native.get.call(this);
      },
      set: function (next) {
        var list = recent(this);
        var text = String(next);
        // The oldest text still waiting that this write matches; the newest is not an echo.
        for (var i = 0; i < list.length - 1; i++) {
          if (list[i].text === text) {
            waiting.set(this, list.slice(i + 1));
            return;
          }
        }
        waiting.delete(this);
        native.set.call(this, next);
      },
    });
  }

  guard(win.HTMLInputElement.prototype);
  guard(win.HTMLTextAreaElement.prototype);

  // Capture phase on the document: recorded before the framework's own listener sends the event.
  win.document.addEventListener(
    "input",
    function (event) {
      var node = event.target;
      if (!isField(node)) return;
      var list = recent(node);
      list.push({ text: node.value, at: now() });
      if (list.length > KEEP) list.shift();
      waiting.set(node, list);
    },
    true
  );
  win.document.addEventListener(
    "focusout",
    function (event) {
      if (isField(event.target)) waiting.delete(event.target);
    },
    true
  );
})(window);
