// Run by `focus_result_heading` (status.rs): a fixed script, no text from a label or a file reaches it.
// Focus the result heading, then scroll the nearest scrolling ancestor just enough to show the
// whole result above the pinned Print bar of a phone; a result taller than that starts at the top.
setTimeout(() => {
  const title = document.getElementById('print-result-title');
  if (!title) return;
  title.focus({ preventScroll: true });
  const block = title.closest('.result-block');
  let sc = block.parentElement;
  while (sc && !(/(auto|scroll)/.test(getComputedStyle(sc).overflowY) && sc.scrollHeight > sc.clientHeight)) sc = sc.parentElement;
  const bar = document.querySelector('.screen:not([hidden]) .print-one-bottom');
  const sticky = bar && getComputedStyle(bar).position === 'sticky';
  const floor = sticky ? bar.getBoundingClientRect().top : (sc ? sc.getBoundingClientRect().bottom : window.innerHeight);
  const ceiling = sc ? Math.max(0, sc.getBoundingClientRect().top) : 0;
  const box = block.getBoundingClientRect();
  const fromTop = box.top - ceiling - 8;
  const by = Math.min(fromTop, Math.max(0, box.bottom - floor + 8));
  (sc || document.scrollingElement).scrollBy({ top: by });
}, 50);
