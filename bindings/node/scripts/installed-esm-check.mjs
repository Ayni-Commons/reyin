// Native ESM smoke test, run from the clean install project by
// scripts/pack-test.js. Proves the package "exports" map resolves for
// import (not only require) and that named CJS interop works.

import assert from 'node:assert';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import reyin, {
  Job,
  Manager,
  Printer,
  ReyinError,
  cliPath,
  qr,
  renderPreview,
  version,
} from 'reyin';

assert.strictEqual(typeof version(), 'string');
assert.strictEqual(typeof Manager, 'function');
assert.strictEqual(typeof Printer, 'function');
assert.strictEqual(typeof Job, 'function');
assert.strictEqual(typeof ReyinError, 'function');
assert.strictEqual(typeof qr.fit, 'function');
assert.strictEqual(typeof renderPreview, 'function');
assert.strictEqual(typeof cliPath, 'function');
assert.strictEqual(typeof reyin.version, 'function');

const error = new ReyinError('E_CLOSED', 'closed', false);
assert.strictEqual(error.code, 'E_CLOSED');

const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'reyin-esm-'));
const manager = await Manager.create({ dataDir, simulator: true });
const printers = await manager.discover({ timeoutMs: 2000 });
assert.strictEqual(printers.length, 1);
await manager.close();
console.log('esm import ok');
