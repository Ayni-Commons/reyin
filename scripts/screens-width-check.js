#!/usr/bin/env node
// Width check of the Batch and Automations screens. A hand-run script, not a cargo gate,
// and no pixel snapshot is claimed.
//
//   node scripts/screens-width-check.js [--chrome /usr/bin/google-chrome] [--only substring] [--dir folder] [--json out.json]
//
// It puts each golden's HTML (crates/reyin-editor-ui/tests/golden/screens/*.html), the tokens and the
// screen stylesheets into one page, loads it in headless Chrome at 1440, 1000 and 390 px wide in the
// light and the dark theme (with the shell's `data-layout` attribute for that width), and reports a
// page that scrolls sideways and a control that is cut off by the window or by an ancestor that hides
// its overflow, as scripts/ui-layout-check.js does for the web build. Exit code 1 when there is a
// violation. Needs node 22 (global WebSocket) and Chrome; no other package.
//
// The goldens are fragments of a screen, not the whole app: the toolbar, the menus and the page frame
// are not in them, so this checks the screens' own CSS, not the shell.
'use strict';
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawn } = require('child_process');
const http = require('http');

// A plain request to Chrome's local debugging port (not `fetch`, which may go through a proxy).
const putJson = (url) => new Promise((resolve, reject) => {
  const req = http.request(url, { method: 'PUT' }, (res) => {
    let data = '';
    res.on('data', (c) => { data += c; });
    res.on('end', () => { try { resolve(JSON.parse(data)); } catch (e) { reject(e); } });
  });
  req.on('error', reject);
  req.end();
});

const ROOT = path.resolve(__dirname, '..');
const UI = path.join(ROOT, 'crates/reyin-editor-ui');
const WIDTHS = [1440, 1000, 390];
const THEMES = ['light', 'dark'];
const HEIGHT = 900;
const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const at = args.indexOf(name);
  return at >= 0 ? args[at + 1] : fallback;
};
const CHROME = opt('--chrome', '/usr/bin/google-chrome');
const ONLY = opt('--only', '');
const JSON_OUT = opt('--json', '');

// The layout mode of the shell for a width (src/layout.rs: 1100, 820, 560).
const layoutOf = (w) => (w >= 1100 ? 'wide' : w >= 820 ? 'medium' : w >= 560 ? 'narrow' : 'compact');

function screenSheets() {
  const source = fs.readFileSync(path.join(UI, 'src/screens/mod.rs'), 'utf8');
  const list = source.slice(source.indexOf('pub(crate) const CSS'));
  const names = [...list.slice(0, list.indexOf(');')).matchAll(/include_str!\("\.\.\/styles\/([^"]+)"\)/g)].map((m) => m[1]);
  return ['tokens.css', 'shell.css', ...names].map((n) => fs.readFileSync(path.join(UI, 'src/styles', n), 'utf8')).join('\n');
}

// Runs in the page: what is wrong with the layout at this width.
const CHECK = `(() => {
  const out = [];
  const doc = document;
  const vw = window.innerWidth;
  if (doc.documentElement.scrollWidth > vw + 1) out.push('the page scrolls sideways (' + doc.documentElement.scrollWidth + ' > ' + vw + ')');
  const CONTROLS = 'button, input:not([type=hidden]), select, textarea, a[href], [role=button], [role=option], [role=tab], summary';
  const name = (el) => (el.getAttribute('aria-label') || el.textContent || el.id || el.tagName).trim().replace(/\\s+/g, ' ').slice(0, 30);
  for (const el of doc.querySelectorAll(CONTROLS)) {
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    if (r.width <= 1 || r.height <= 1 || st.visibility === 'hidden' || st.display === 'none') continue;
    const det = el.closest('details:not([open])');
    if (det && !el.closest('summary')) continue;
    let reachable = false;
    let clipped = null;
    for (let a = el.parentElement; a && a !== doc.documentElement; a = a.parentElement) {
      const as = getComputedStyle(a);
      const ar = a.getBoundingClientRect();
      const scrolls = (as.overflowX === 'auto' || as.overflowX === 'scroll') && a.scrollWidth > a.clientWidth + 1;
      if (scrolls) { reachable = true; break; }
      const hides = as.overflowX === 'hidden' || as.overflowX === 'clip';
      if (hides && (r.left < ar.left - 1 || r.right > ar.right + 1)) { clipped = a; break; }
    }
    if (reachable) continue;
    if (clipped) { out.push('"' + name(el) + '" is clipped by <' + clipped.tagName.toLowerCase() + ' class="' + clipped.className + '">'); continue; }
    if (r.left < -1 || r.right > vw + 1) out.push('"' + name(el) + '" is outside the window (' + Math.round(r.left) + '..' + Math.round(r.right) + ' of ' + vw + ')');
  }
  return out;
})()`;

async function main() {
  const goldenDir = opt('--dir', path.join(UI, 'tests/golden/screens'));
  const files = fs.readdirSync(goldenDir).filter((f) => f.endsWith('.html') && f.includes(ONLY)).sort();
  const css = screenSheets();
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'screens-width-'));
  const profile = path.join(tmp, 'profile');
  const port = 9300 + Math.floor(Math.random() * 400);
  const results = [];
  const chrome = spawn(CHROME, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--hide-scrollbars',
    `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`, 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  let chromeErrors = '';
  chrome.stderr.on('data', (d) => { chromeErrors += d; });
  chrome.on('exit', (code) => { if (!results.length) console.error('Chrome exited with', code, chromeErrors.split('\n').filter((l) => !l.includes('dbus')).slice(0, 5).join('\n')); });

  try {
    let target;
    let lastError = null;
    for (let i = 0; i < 300 && !target; i++) {
      try {
        target = await putJson(`http://127.0.0.1:${port}/json/new?about:blank`);
      } catch (e) { lastError = e; await new Promise((r) => setTimeout(r, 100)); }
    }
    if (!target) throw new Error('Chrome did not start: ' + lastError);
    const ws = new WebSocket(target.webSocketDebuggerUrl);
    await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
    let id = 0;
    const pending = new Map();
    const waiters = [];
    ws.onmessage = (ev) => {
      const msg = JSON.parse(ev.data);
      if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
      else if (msg.method === 'Page.loadEventFired') waiters.splice(0).forEach((w) => w());
    };
    const send = (method, params = {}) => new Promise((resolve) => { const n = ++id; pending.set(n, resolve); ws.send(JSON.stringify({ id: n, method, params })); });
    await send('Page.enable');
    for (const file of files) {
      const body = fs.readFileSync(path.join(goldenDir, file), 'utf8');
      for (const theme of THEMES) {
        for (const width of WIDTHS) {
          const page = `<!doctype html><html data-theme="${theme}" data-layout="${layoutOf(width)}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><style>${css}</style></head><body style="margin:0;background:var(--surface-page);color:var(--text-primary)"><div class="page"><div class="screen">${body}</div></div></body></html>`;
          const pagePath = path.join(tmp, 'page.html');
          fs.writeFileSync(pagePath, page);
          await send('Emulation.setDeviceMetricsOverride', { width, height: HEIGHT, deviceScaleFactor: 1, mobile: false });
          const loaded = new Promise((r) => waiters.push(r));
          await send('Page.navigate', { url: 'file://' + pagePath });
          await loaded;
          const res = await send('Runtime.evaluate', { expression: CHECK, returnByValue: true });
          const problems = (res.result && res.result.result && res.result.result.value) || ['the check did not run'];
          results.push({ golden: file, width, theme, problems });
        }
      }
    }
    ws.close();
  } finally {
    const exited = new Promise((r) => chrome.once('exit', r));
    chrome.kill();
    await Promise.race([exited, new Promise((r) => setTimeout(r, 3000))]);
    try { fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }); } catch (_) { /* a temp folder left behind is harmless */ }
  }
  const bad = results.filter((r) => r.problems.length);
  console.log(`checked ${files.length} goldens x ${WIDTHS.length} widths x ${THEMES.length} themes = ${results.length} pages`);
  for (const r of bad) for (const p of r.problems) console.log(`${r.golden} @${r.width} ${r.theme}: ${p}`);
  console.log(`${bad.length} pages with a violation`);
  if (JSON_OUT) fs.writeFileSync(JSON_OUT, JSON.stringify(results, null, 1));
  process.exit(bad.length ? 1 : 0);
}
main().catch((e) => { console.error(e); process.exit(2); });
