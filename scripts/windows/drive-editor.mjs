// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0
//
// Drives the desktop editor through its web view's debugging port for the `editor` job of
// the Windows test workflow, and keeps that job's results. Node 22 standard library only
// (fetch, WebSocket, crypto, fs). The editor runs in WebView2 with --remote-debugging-port=<port>,
// from the variable WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS (an unelevated editor) or from the
// machine's policy key (an elevated one); this script talks to 127.0.0.1:<port> and nothing else.
//
//   node drive-editor.mjs start --port 9222 --out DIR    Welcome drawn, and the page's facts
//   node drive-editor.mjs move --port 9222 --out DIR     open a template, move an element
//   node drive-editor.mjs queue --port 9222 --out DIR --sim-port 9101   a Counter, 3 copies, Add to
//                                                       queue: the queue lists 3 jobs, nothing sent
//   node drive-editor.mjs print-all --port 9222 --out DIR --dump SIMDIR   press Print all (a native
//                                                       window asks; another step answers it) and
//                                                       wait for 3 jobs done and 3 pages in SIMDIR
//   node drive-editor.mjs record --out DIR PROBE pass|fail|info TEXT   a result from another step
//   node drive-editor.mjs verdict --out DIR --gating start,start-alive,move,queue,print-all,print-all-window
//                                                       the table; exit 1 when a gating probe failed
//   node drive-editor.mjs publish --out DIR [--max-bytes N] [--max-count N]   screenshots into the log
//   node drive-editor.mjs decode LOGFILE OUTDIR          screenshots back out of a downloaded log
//
// Every wait has a limit, and the whole run stops itself after --limit-s seconds (default 150).
// A probe always writes its result (DIR/results/<probe>.json) and exits 0 when it could judge;
// exit 2 means the script itself failed, and the result says so. Nothing here prints the
// environment, a path outside DIR, or any text but the built-in template's made-up sample.

import { createHash } from 'node:crypto';
import { appendFileSync, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const PROBE_NAME = /^[a-z][a-z0-9-]{0,30}$/;

function parseArgs(argv) {
  const options = { port: 9222, simPort: 9101, limitS: 150, maxBytes: 150_000, maxCount: 10, gating: [], rest: [] };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`${arg} needs a value`);
      i += 1;
      return argv[i];
    };
    if (arg === '--port') options.port = Number(next());
    else if (arg === '--out') options.out = next();
    else if (arg === '--sim-port') options.simPort = Number(next());
    else if (arg === '--dump') options.dump = next();
    // Only for trying the driver on the web build, which has no network printers: the address of
    // a print server such as `reyin-server`. The Windows job never passes it.
    else if (arg === '--server') options.server = next();
    // Likewise only for the web build, whose Print all asks with the browser's own confirm box,
    // which would stop the page: answer it yes from inside the page.
    else if (arg === '--accept-confirm') options.acceptConfirm = true;
    else if (arg === '--gating') options.gating = next().split(',').filter(Boolean);
    else if (arg === '--limit-s') options.limitS = Number(next());
    else if (arg === '--max-bytes') options.maxBytes = Number(next());
    else if (arg === '--max-count') options.maxCount = Number(next());
    else options.rest.push(arg);
  }
  for (const [flag, value] of [['--port', options.port], ['--sim-port', options.simPort]]) {
    if (!Number.isInteger(value) || value < 1024 || value > 65535) throw new Error(`bad ${flag}`);
  }
  return options;
}

// ---------------------------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------------------------

function record(out, probe, result, detail, shots = []) {
  const dir = join(out, 'results');
  mkdirSync(dir, { recursive: true });
  const entry = { probe, result, detail: String(detail).slice(0, 2000), shots, at: new Date().toISOString() };
  writeFileSync(join(dir, `${probe}.json`), JSON.stringify(entry, null, 1));
  console.log(`PROBE ${probe} ${result}: ${entry.detail}`);
  if (process.env.GITHUB_STEP_SUMMARY) {
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, `- **${probe}** ${result}: ${entry.detail.replace(/\n/g, ' ')}\n`);
  }
}

function verdict(out, gating) {
  const dir = join(out, 'results');
  const found = existsSync(dir) ? readdirSync(dir).filter((f) => f.endsWith('.json')) : [];
  const rows = found.map((f) => JSON.parse(readFileSync(join(dir, f), 'utf8'))).sort((a, b) => a.probe.localeCompare(b.probe, 'en'));
  const lines = ['| Probe | Result | Gating | Detail |', '|---|---|---|---|'];
  for (const row of rows) {
    lines.push(`| ${row.probe} | ${row.result} | ${gating.includes(row.probe) ? 'yes' : 'no'} | ${row.detail.replace(/\|/g, '/').replace(/\n/g, ' ').slice(0, 300)} |`);
  }
  // A gating probe whose step stopped before it wrote anything still gets its row.
  for (const probe of gating.filter((p) => !rows.some((row) => row.probe === p))) {
    lines.push(`| ${probe} | missing | yes | no result written: its step stopped before recording (see that step's log) |`);
  }
  const failed = gating.filter((probe) => !rows.some((row) => row.probe === probe && row.result === 'pass'));
  lines.push('', failed.length ? `Gating probes not passed: ${failed.join(', ')}` : 'Every gating probe passed.');
  const text = lines.join('\n');
  console.log(text);
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, `\n${text}\n`);
  return failed.length === 0;
}

// ---------------------------------------------------------------------------------------------
// Screenshots through the log, so the job uploads nothing: BEGIN name bytes sha256, base64 lines,
// END name.
// ---------------------------------------------------------------------------------------------

function publish(out, maxBytes, maxCount) {
  const dir = join(out, 'shots');
  const names = existsSync(dir) ? readdirSync(dir).filter((f) => /^[a-z0-9-]+\.(jpg|png)$/.test(f)).sort() : [];
  for (const [index, name] of names.entries()) {
    if (index >= maxCount) {
      console.log(`SHOT-SKIPPED ${name}: over the limit of ${maxCount} pictures`);
      continue;
    }
    const bytes = readFileSync(join(dir, name));
    if (bytes.length > maxBytes) {
      console.log(`SHOT-SKIPPED ${name}: ${bytes.length} bytes is over ${maxBytes}`);
      continue;
    }
    const sha = createHash('sha256').update(bytes).digest('hex');
    console.log(`SHOT-BEGIN ${name} ${bytes.length} ${sha}`);
    const text = bytes.toString('base64');
    for (let i = 0; i < text.length; i += 76) console.log(text.slice(i, i + 76));
    console.log(`SHOT-END ${name}`);
  }
  console.log(`published at most ${Math.min(names.length, maxCount)} of ${names.length} screenshot file(s)`);
}

// `gh run view --log` puts the job, step and time before each line; the payload is the last word.
function decode(logFile, outDir) {
  mkdirSync(outDir, { recursive: true });
  let current = null;
  let written = 0;
  for (const line of readFileSync(logFile, 'utf8').split(/\r?\n/)) {
    const begin = line.match(/SHOT-BEGIN ([a-z0-9-]+\.(?:jpg|png)) (\d+) ([0-9a-f]{64})/);
    if (begin) {
      current = { name: begin[1], size: Number(begin[2]), sha: begin[3], parts: [] };
      continue;
    }
    if (!current) continue;
    if (line.includes(`SHOT-END ${current.name}`)) {
      const bytes = Buffer.from(current.parts.join(''), 'base64');
      const sha = createHash('sha256').update(bytes).digest('hex');
      if (bytes.length !== current.size || sha !== current.sha) {
        console.log(`${current.name}: damaged (${bytes.length} bytes, want ${current.size}; hash ${sha === current.sha ? 'ok' : 'differs'})`);
      } else {
        writeFileSync(join(outDir, current.name), bytes);
        console.log(`${current.name}: ${bytes.length} bytes, sha256 ${sha}`);
        written += 1;
      }
      current = null;
      continue;
    }
    const words = line.trim().split(/\s+/);
    const last = words[words.length - 1] ?? '';
    if (/^[A-Za-z0-9+/=]+$/.test(last)) current.parts.push(last);
  }
  console.log(`decoded ${written} screenshot(s) into ${outDir}`);
  return written;
}

// ---------------------------------------------------------------------------------------------
// The debugging protocol
// ---------------------------------------------------------------------------------------------

class Page {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 1;
    this.waiting = new Map();
    socket.addEventListener('message', (event) => {
      const message = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8'));
      if (!message.id || !this.waiting.has(message.id)) return;
      const { resolve, reject } = this.waiting.get(message.id);
      this.waiting.delete(message.id);
      if (message.error) reject(new Error(`${message.error.message} (${message.error.code})`));
      else resolve(message.result);
    });
  }

  static async open(port, limitMs) {
    const deadline = Date.now() + limitMs;
    let lastProblem = 'no answer';
    while (Date.now() < deadline) {
      try {
        const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(2000) });
        const targets = await response.json();
        const target = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
        if (target) {
          const url = new URL(target.webSocketDebuggerUrl);
          if (url.hostname !== '127.0.0.1' && url.hostname !== 'localhost') throw new Error('the page is not on this computer');
          const socket = new WebSocket(target.webSocketDebuggerUrl);
          await new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error('the page socket did not open in 5 s')), 5000);
            socket.addEventListener('open', () => { clearTimeout(timer); resolve(); });
            socket.addEventListener('error', () => { clearTimeout(timer); reject(new Error('the page socket failed')); });
          });
          const page = new Page(socket);
          page.url = target.url;
          return page;
        }
        lastProblem = `no page among ${targets.length} target(s)`;
      } catch (error) {
        lastProblem = error.message;
      }
      await sleep(500);
    }
    throw new Error(`no debugging page on 127.0.0.1:${port} within ${limitMs} ms (${lastProblem})`);
  }

  send(method, params = {}, limitMs = 10_000) {
    const id = this.nextId;
    this.nextId += 1;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.waiting.delete(id);
        reject(new Error(`${method} got no answer in ${limitMs} ms`));
      }, limitMs);
      this.waiting.set(id, {
        resolve: (value) => { clearTimeout(timer); resolve(value); },
        reject: (error) => { clearTimeout(timer); reject(error); },
      });
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }

  // Runs `fn` (a function's source) in the page with JSON arguments and returns its value.
  async eval(fn, ...args) {
    const expression = `(${fn})(...${JSON.stringify(args)})`;
    const answer = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (answer.exceptionDetails) {
      throw new Error(`page script failed: ${answer.exceptionDetails.exception?.description ?? answer.exceptionDetails.text}`);
    }
    return answer.result.value;
  }

  async waitFor(fn, args, limitMs, what) {
    const deadline = Date.now() + limitMs;
    while (Date.now() < deadline) {
      const value = await this.eval(fn, ...args).catch(() => null);
      if (value) return value;
      await sleep(200);
    }
    throw new Error(`${what}: not seen within ${limitMs} ms`);
  }

  close() {
    try { this.socket.close(); } catch { /* already closed */ }
  }
}

// In the page: the first visible element that matches `css` and, when given, whose text or
// aria-label contains `text`. Returns its centre in viewport pixels, after scrolling it into view.
const LOCATE = `function (css, text) {
  const wanted = text ? text.toLowerCase() : null;
  for (const el of document.querySelectorAll(css)) {
    const r0 = el.getBoundingClientRect();
    if (r0.width < 1 || r0.height < 1) continue;
    const words = ((el.getAttribute('aria-label') || '') + ' ' + (el.innerText || el.textContent || '')).toLowerCase();
    if (wanted && !words.includes(wanted)) continue;
    el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2, disabled: !!el.disabled || el.getAttribute('aria-disabled') === 'true' };
  }
  return null;
}`;

async function locate(page, css, text, limitMs = 10_000) {
  return page.waitFor(LOCATE, [css, text ?? null], limitMs, `${css}${text ? ` "${text}"` : ''}`);
}

async function mouse(page, type, x, y, buttons) {
  await page.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', buttons, clickCount: 1, pointerType: 'mouse' });
}

// A control that is there but disabled is waited for within the same limit, and then named as
// disabled, not as missing.
async function click(page, css, text, limitMs = 10_000) {
  const deadline = Date.now() + limitMs;
  let at = await locate(page, css, text, limitMs);
  while (at.disabled && Date.now() < deadline) {
    await sleep(500);
    at = await locate(page, css, text, Math.max(1_000, deadline - Date.now()));
  }
  if (at.disabled) throw new Error(`${css}${text ? ` "${text}"` : ''} is still disabled after ${limitMs} ms`);
  await mouse(page, 'mouseMoved', at.x, at.y, 0);
  await mouse(page, 'mousePressed', at.x, at.y, 1);
  await mouse(page, 'mouseReleased', at.x, at.y, 0);
  await sleep(300);
  return at;
}

// Replaces a text field's value the way typing does (an `input` event per insertion).
async function type(page, css, text, limitMs = 10_000) {
  await click(page, css, null, limitMs);
  await page.eval(`function (css) { const el = document.querySelector(css); el.focus(); el.select && el.select(); }`, css);
  await page.send('Input.insertText', { text });
  await sleep(200);
}

async function shot(page, out, name, clipCss) {
  const dir = join(out, 'shots');
  mkdirSync(dir, { recursive: true });
  const params = { format: 'jpeg', quality: 55 };
  if (clipCss) {
    const r = await page.eval(`function (css) { const el = document.querySelector(css); if (!el) return null;
      const b = el.getBoundingClientRect(); return { x: b.left, y: b.top, width: b.width, height: b.height }; }`, clipCss);
    if (r && r.width >= 1 && r.height >= 1) params.clip = { ...r, scale: 1 };
  }
  const { data } = await page.send('Page.captureScreenshot', params, 20_000);
  const bytes = Buffer.from(data, 'base64');
  const file = `${name}.jpg`;
  writeFileSync(join(dir, file), bytes);
  return { file, sha: createHash('sha256').update(bytes).digest('hex').slice(0, 16) };
}

// The markup of whatever a failed probe was looking at (an open dialog, else the page's body),
// with pictures dropped and spaces folded, so the log says why without a second run.
const MARKUP = `function () {
  const fold = (el) => el.outerHTML.replace(/<svg[\\s\\S]*?<\\/svg>/g, '<svg/>').replace(/\\s+/g, ' ').slice(0, 8000);
  const dialog = document.querySelector('dialog[open]');
  return dialog ? 'dialog[open]: ' + fold(dialog) : 'body: ' + fold(document.body);
}`;

// The runner's machine and account names never reach the log.
function hideNames(text) {
  let out = String(text);
  for (const [name, mark] of [[process.env.COMPUTERNAME, '<machine>'], [process.env.USERNAME, '<runner>']]) {
    if (name && name.length >= 3) out = out.split(name).join(mark);
  }
  return out;
}

async function dumpMarkup(page, probe) {
  const text = hideNames(await page.eval(MARKUP));
  console.log(`MARKUP-BEGIN ${probe} ${text.length} characters`);
  for (let i = 0; i < text.length; i += 200) console.log(text.slice(i, i + 200));
  console.log(`MARKUP-END ${probe}`);
}

// ---------------------------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------------------------

// The built-in "Return address" template on the canvas, with Design in front. A probe that runs
// after another finds it there already.
async function openReturnAddress(page) {
  // At start a sample label lies on the canvas under the Welcome screen: ask for the screen, not the label.
  if (await page.eval(`function () { return !!document.getElementById('welcome-title'); }`)) {
    await click(page, '#welcome-grid .welcome-card', 'Templates');
    await locate(page, 'section.presets-page');
    await type(page, 'input.preset-search', 'Return address');
    await click(page, 'button.primary-action', 'Use Return address');
  }
  await page.waitFor(`function () { return !document.getElementById('welcome-title') && !document.querySelector('section.presets-page'); }`, [], 15_000, 'the canvas in front');
  await locate(page, '.canvas .canvas-element', null, 15_000);
}

// A <select> inside the element matched by `scope` whose label text contains `labelText`.
async function choose(page, scope, labelText, value) {
  const ok = await page.eval(`function (scope, labelText, value) {
    const root = document.querySelector(scope);
    if (!root) return false;
    for (const label of root.querySelectorAll('label')) {
      if (!label.textContent.includes(labelText)) continue;
      const select = label.querySelector('select');
      if (!select) continue;
      select.value = value;
      select.dispatchEvent(new Event('input', { bubbles: true }));
      select.dispatchEvent(new Event('change', { bubbles: true }));
      return select.value === value;
    }
    return false;
  }`, scope, labelText, value);
  if (!ok) throw new Error(`no "${labelText}" choice of ${value} in ${scope}`);
  await sleep(300);
}

const PANEL_OPEN = `function () { const p = document.getElementById('print-printer-panel'); return !!p && !p.hidden; }`;

// On the Print screen, the printer the queue sends to: the simulator `reyin-sim` on 127.0.0.1,
// set up by hand (the desktop finds network printers by mDNS only). The chooser starts open while
// no printer is chosen and its button toggles it, so it is pressed only when it is closed. The
// hand form is disabled while the chooser's own search runs (up to 90 s). The web build has no
// network printers: with `--server` it uses that print server instead (trying the driver only).
async function choosePrinter(page, options) {
  await locate(page, '#print-printer-select');
  if (!(await page.eval(PANEL_OPEN))) await click(page, '#print-printer-select');
  await page.waitFor(PANEL_OPEN, [], 5_000, 'the printer chooser open');
  const byHand = await page.eval(`function () { return !!document.querySelector('#print-printer-panel details[data-testid="printer-by-hand"]'); }`);
  if (!byHand) {
    if (!options.server) throw new Error('this page has no printer by hand and no --server was given');
    await click(page, '#print-printer-panel details[data-testid="print-server-toggle"] > summary');
    await page.eval(`function () { const d = document.querySelector('#print-printer-panel details[data-testid="print-server-toggle"]'); if (d) d.open = true; }`);
    await type(page, '#print-printer-panel details[data-testid="print-server-toggle"] input', options.server);
    await click(page, '#print-printer-panel button', 'Done', 5_000).catch(() => null);
    return `print server ${options.server}`;
  }
  await click(page, '#print-printer-panel details[data-testid="printer-by-hand"] > summary');
  await type(page, '#print-hand-address', '127.0.0.1', 90_000);
  await type(page, '#print-hand-port', String(options.simPort));
  await click(page, '#print-hand-next');
  const setup = 'section.printer-setup';
  await locate(page, setup, null, 10_000);
  await click(page, `${setup} button.toggle`, 'Not listed');
  await choose(page, setup, 'Command language', 'zpl');
  await choose(page, setup, 'Resolution', '203');
  // A profile row is a label around a radio button; the Resolution label holds a select instead.
  await click(page, `${setup} label:has(> input[type="radio"])`, 'zpl');
  await click(page, `${setup} button`, 'Use this profile');
  // The standalone setup closes with its primary button; a closed one has none to press.
  await click(page, 'footer.setup-foot button.primary', 'Use this printer', 5_000).catch(() => null);
  return `reyin-sim on 127.0.0.1:${options.simPort}`;
}

const QUEUE_ROWS = `function () { return [...document.querySelectorAll('#queue-sheet li.cq-item')].map((li) => ({
  title: (li.querySelector('.cq-title')?.textContent || '').trim(),
  state: (li.querySelector('.cq-pill')?.textContent || '').trim() })); }`;

const PROBES = {
  // The editor started and drew Welcome; the page's size and scale.
  async start(page, options) {
    await page.waitFor(`function () { const t = document.getElementById('welcome-title'); return t && t.textContent.includes('Welcome to Reyin'); }`, [], 30_000, 'the Welcome title');
    const facts = await page.eval(`function () { return { w: innerWidth, h: innerHeight, dpr: devicePixelRatio,
      screen: screen.width + 'x' + screen.height, cards: [...document.querySelectorAll('#welcome-grid .welcome-card')].map((c) => c.getAttribute('aria-label')),
      scrollsX: document.documentElement.scrollWidth > innerWidth, scrollsY: document.documentElement.scrollHeight > innerHeight }; }`);
    const s = await shot(page, options.out, 'start-welcome');
    return ['pass', `Welcome drawn; page ${facts.w}x${facts.h} at ${facts.dpr}x on a ${facts.screen} screen; scrolls sideways ${facts.scrollsX}, down ${facts.scrollsY}; cards: ${facts.cards.join(' / ')}`, [s.file]];
  },

  // The built-in "Return address" template opened from Templates, and its first element dragged
  // 40 pixels to the right: the element's position and the canvas picture must both change.
  async move(page, options) {
    await openReturnAddress(page);
    const frame = '.canvas-frame';
    const at = await locate(page, '.canvas .canvas-element', null, 15_000);
    const before = await shot(page, options.out, 'move-canvas-before', frame);
    const left = await page.eval(`function () { return document.querySelector('.canvas .canvas-element').style.left; }`);
    await mouse(page, 'mouseMoved', at.x, at.y, 0);
    await mouse(page, 'mousePressed', at.x, at.y, 1);
    for (let step = 1; step <= 8; step += 1) {
      await mouse(page, 'mouseMoved', at.x + step * 5, at.y, 1);
      await sleep(30);
    }
    await mouse(page, 'mouseReleased', at.x + 40, at.y, 0);
    await sleep(500);
    const after = await page.eval(`function () { const el = document.querySelector('.canvas .canvas-element.selected') || document.querySelector('.canvas .canvas-element');
      return { left: el.style.left, selected: el.classList.contains('selected') }; }`);
    const shotAfter = await shot(page, options.out, 'move-canvas-after', frame);
    const changed = before.sha !== shotAfter.sha;
    const moved = after.left !== left;
    return [changed && moved && after.selected ? 'pass' : 'fail', `element left ${left} -> ${after.left}, selected ${after.selected}; canvas picture ${changed ? 'changed' : 'unchanged'}`, [before.file, shotAfter.file]];
  },

  // A Counter added to the "Return address" template, 3 copies, Add to queue: the page says the
  // 3 copies are queued as 3 separate items and the queue drawer lists exactly 3 jobs. Nothing is
  // sent: Print all is the next probe's.
  async queue(page, options) {
    await openReturnAddress(page);
    const elements = `function () { return document.querySelectorAll('.canvas .canvas-element').length; }`;
    const before = await page.eval(elements);
    await click(page, '#rail-insert-counter');
    await page.waitFor(`function (n) { return document.querySelectorAll('.canvas .canvas-element').length > n; }`, [before], 5_000, 'a Counter on the canvas');
    await click(page, 'button.print-action');
    const printer = await choosePrinter(page, options);
    for (let step = 0; step < 2; step += 1) await click(page, 'button.step-button', 'Increase Copies');
    await page.waitFor(`function () { const c = document.getElementById('print-copies-control'); return !!c && c.value === '3'; }`, [], 5_000, 'Copies at 3');
    const caption = await page.waitFor(`function () { const m = document.body.innerText.match(/Counter numbers \\S+ to \\S+/); return m ? m[0] : ''; }`, [], 5_000, 'the Counter numbers under Copies');
    await click(page, '#print-add-queue');
    const note = await page.waitFor(`function () { const n = document.querySelector('.print-queue-note'); const t = n ? n.textContent.trim() : ''; return t.startsWith('Added to the queue') || t.length > 0 ? t : ''; }`, [], 20_000, 'the sentence after Add to queue');
    await click(page, '#print-view-queue');
    await locate(page, '#queue-sheet li.cq-item', null, 10_000);
    const rows = await page.eval(QUEUE_ROWS);
    const drawer = await shot(page, options.out, 'queue-drawer');
    const separate = note.includes('queued as 3 separate items');
    const waiting = rows.length === 3 && rows.every((row) => row.state === 'Waiting');
    const detail = `${printer}; ${caption}; note: ${note}; ${rows.length} job(s) listed: ${rows.map((row) => `${row.title} [${row.state}]`).join(' / ')}`;
    return [separate && waiting ? 'pass' : 'fail', detail, [drawer.file]];
  },

  // Print all in the open queue. On the desktop a window of the operating system ("Print the
  // queue?") asks first and the page can not answer it: the job's own step presses Confirm while
  // this waits. Then all 3 jobs must be Done and, with --dump, the simulator must have written
  // 3 pages.
  async 'print-all'(page, options) {
    const pages = () => (options.dump && existsSync(options.dump) ? readdirSync(options.dump).filter((f) => f.endsWith('.png')).length : 0);
    const pagesBefore = pages();
    if (!(await page.eval(`function () { const d = document.getElementById('queue-sheet'); return !!d && d.open; }`))) {
      await click(page, '#print-view-queue');
    }
    await locate(page, '#queue-sheet li.cq-item', null, 10_000);
    if (options.acceptConfirm) await page.eval(`function () { window.confirm = () => true; }`);
    await click(page, '#cq-print-all');
    let rows = [];
    const deadline = Date.now() + 100_000;
    while (Date.now() < deadline) {
      rows = await page.eval(QUEUE_ROWS).catch(() => rows);
      if (rows.length === 3 && rows.every((row) => row.state === 'Done' || row.state === 'Failed')) break;
      await sleep(500);
    }
    const done = rows.length === 3 && rows.every((row) => row.state === 'Done');
    const written = options.dump ? await (async () => {
      const until = Date.now() + 30_000;
      while (pages() - pagesBefore < 3 && Date.now() < until) await sleep(500);
      return pages() - pagesBefore;
    })() : null;
    const shown = await shot(page, options.out, 'queue-after-print-all');
    const detail = `jobs: ${rows.map((row) => row.state).join(' / ') || 'none listed'}; simulator pages written: ${written ?? 'not checked'}`;
    return [done && (written === null || written === 3) ? 'pass' : 'fail', detail, [shown.file]];
  },
};

// ---------------------------------------------------------------------------------------------

async function main() {
  const [command, ...argv] = process.argv.slice(2);
  const options = parseArgs(argv);
  const watchdog = setTimeout(() => {
    if (options.out && PROBES[command]) record(options.out, command, 'fail', `the driver stopped itself after ${options.limitS} s`);
    process.exit(2);
  }, options.limitS * 1000);
  watchdog.unref();

  if (command === 'decode') {
    const [logFile, outDir] = options.rest;
    process.exit(decode(logFile, outDir) > 0 ? 0 : 1);
  }
  if (!options.out) throw new Error('--out is required');
  if (command === 'record') {
    const [probe, result, ...words] = options.rest;
    if (!PROBE_NAME.test(probe ?? '') || !['pass', 'fail', 'info'].includes(result)) throw new Error('record PROBE pass|fail|info TEXT');
    record(options.out, probe, result, words.join(' '));
    return;
  }
  if (command === 'verdict') process.exit(verdict(options.out, options.gating) ? 0 : 1);
  if (command === 'publish') return publish(options.out, options.maxBytes, options.maxCount);
  const probe = PROBES[command];
  if (!probe) throw new Error(`unknown command ${command}`);
  let page;
  try {
    page = await Page.open(options.port, 30_000);
    await page.send('Page.enable');
    await page.send('Runtime.enable');
    const [result, detail, shots] = await probe(page, options);
    record(options.out, command, result, detail, shots);
  } catch (error) {
    let file;
    if (page) file = await shot(page, options.out, `${command}-at-failure`).then((s) => s.file).catch(() => undefined);
    if (page) await dumpMarkup(page, command).catch((e) => console.log(`MARKUP ${command}: none (${e.message})`));
    record(options.out, command, 'fail', `driver: ${hideNames(error.message)}`, file ? [file] : []);
  } finally {
    if (page) page.close();
  }
}

main().then(() => process.exit(0), (error) => {
  console.error(`drive-editor.mjs: ${error.message}`);
  process.exit(2);
});
