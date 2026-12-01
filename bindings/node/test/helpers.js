import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const here = path.dirname(fileURLToPath(import.meta.url));

/** The public package surface under test. */
export const reyin = require('../index.js');
/** The package root (bindings/node). */
export const root = path.resolve(here, '..');
/** The repository root. */
export const repoRoot = path.resolve(root, '..', '..');

const managers = new Set();

/** A fresh data directory per manager. */
export function tempDir(prefix = 'reyin-vitest-') {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

/** Load one of the example label/media JSON files. */
export function example(name) {
  return JSON.parse(fs.readFileSync(path.join(root, 'examples', name), 'utf8'));
}

/** Create a manager and remember it for teardown. */
export async function createManager(options = { simulator: true }) {
  const manager = await reyin.Manager.create({ dataDir: tempDir(), ...options });
  managers.add(manager);
  return manager;
}

/** Close every manager created through createManager. */
export async function closeManagers() {
  for (const manager of managers) {
    try {
      await manager.close();
    } catch (error) {
      if (error.code !== 'E_CLOSED') {
        throw error;
      }
    }
  }
  managers.clear();
}

/** Reject if the promise does not settle in time. */
export async function withTimeout(promise, timeoutMs, label) {
  let timer;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = setTimeout(
          () => reject(new Error('timed out: ' + label)),
          timeoutMs,
        );
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

/** Pull events until predicate matches, then close the stream. */
export async function take(stream, predicate, timeoutMs = 10000) {
  const iterator = stream[Symbol.asyncIterator]();
  const deadline = Date.now() + timeoutMs;
  try {
    for (;;) {
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        throw new Error('timed out waiting for a matching event');
      }
      const result = await withTimeout(
        iterator.next(),
        remaining,
        'the next event',
      );
      if (result.done) {
        throw new Error('event stream ended before a matching event');
      }
      if (predicate(result.value)) {
        return result.value;
      }
    }
  } finally {
    await iterator.return();
  }
}

/** Render the bundled hello label to a PNG Buffer. */
export async function helloPng(options = { dpi: 203 }) {
  return reyin.renderPreview(
    example('hello-label.json'),
    example('hello-media.json'),
    options,
  );
}
