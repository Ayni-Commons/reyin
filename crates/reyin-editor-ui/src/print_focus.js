// Run by `focus_print_screen` (print_tab.rs): a fixed script, no text from a label or a file reaches it.
// Focus Print when it can act, else the screen's heading; then scroll the nearest scrolling ancestor
// up by just enough that the Printer section (the open chooser, when there is one) and the Copies
// row clear the pinned bar of a phone, or the foot of the column that scrolls on a tablet, never
// past the section's own top (MO-5L, L2; MO5-L2, RL4C-N4).
setTimeout(() => {
  const b = document.getElementById('print-primary-action');
  if (b && !b.disabled) { b.focus(); } else { document.getElementById('print-one-title')?.focus(); }
  const p = document.getElementById('print-printer-panel');
  const open = p && !p.hidden;
  const target = open ? p : document.getElementById('print-printer-select');
  if (!target) return;
  let sc = target.parentElement;
  while (sc && !(/(auto|scroll)/.test(getComputedStyle(sc).overflowY) && sc.scrollHeight > sc.clientHeight)) sc = sc.parentElement;
  const bar = document.querySelector('.print-one-bottom');
  const sticky = bar && getComputedStyle(bar).position === 'sticky';
  const floor = sticky ? bar.getBoundingClientRect().top : (sc ? sc.getBoundingClientRect().bottom : window.innerHeight);
  const ceiling = sc ? sc.getBoundingClientRect().top : 0;
  const copies = document.querySelector('.print-copies-row');
  const end = copies ? copies.getBoundingClientRect().bottom : target.getBoundingClientRect().bottom;
  const over = end - floor;
  if (over > 0) {
    (sc || document.scrollingElement).scrollBy({ top: Math.max(0, Math.min(over, target.getBoundingClientRect().top - ceiling - 8)) });
  }
}, 80);
