// Run by `focus_print_screen` (print_tab.rs), before `print_reveal.js`: a fixed script, no text from
// a label or a file reaches it. Focus Print when it can act, else the screen's heading.
setTimeout(() => {
  const b = document.getElementById('print-primary-action');
  if (b && !b.disabled) { b.focus(); } else { document.getElementById('print-one-title')?.focus(); }
}, 80);
