import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { describe, expect, it } from 'vitest';

import {
  closeManagers,
  helloPng,
  root,
  tempDir,
} from './helpers.js';

const require = createRequire(import.meta.url);
const loader = require('../lib/native.js');
const errors = require('../lib/errors.js');
const { EventStream } = require('../lib/events.js');

describe('platform package loader', () => {
  it('maps supported platforms and refuses Intel macOS', () => {
    expect(loader.platformKey('darwin', 'arm64')).toBe('darwin-arm64');
    expect(loader.platformKey('darwin', 'x64')).toBeNull();
    expect(loader.platformKey('linux', 'x64', true)).toBe('linux-x64-gnu');
    expect(loader.platformKey('linux', 'arm64', true)).toBe('linux-arm64-gnu');
    expect(loader.platformKey('linux', 'x64', false)).toBeNull();
    expect(loader.platformKey('win32', 'x64')).toBe('win32-x64-msvc');
    expect(loader.platformKey('win32', 'arm64')).toBe('win32-arm64-msvc');
    expect(loader.platformKey('freebsd', 'x64')).toBeNull();
  });

  it('names the bundled executable per platform', () => {
    expect(loader.executableName('darwin')).toBe('reyin');
    expect(loader.executableName('linux')).toBe('reyin');
    expect(loader.executableName('win32')).toBe('reyin.exe');
  });

  it('loads the locally built addon', () => {
    const loaded = loader.load();
    expect(loaded.binding.version()).toBe(loader.native().version());
    expect(typeof loaded.cli).toBe('string');
    expect(fs.existsSync(loaded.cli)).toBe(true);
  });
});

describe('error mapping', () => {
  it('turns the native error prefix into ReyinError', () => {
    const mapped = errors.toReyinError(
      new Error('E_MEDIA_EMPTY\x1ftrue\x1fout of labels'),
    );
    expect(mapped).toBeInstanceOf(errors.ReyinError);
    expect(mapped.code).toBe('E_MEDIA_EMPTY');
    expect(mapped.retryable).toBe(true);
    expect(mapped.message).toBe('out of labels');
  });

  it('falls back to E_INTERNAL and preserves existing ReyinErrors', () => {
    const fallback = errors.toReyinError(new Error('plain failure'));
    expect(fallback.code).toBe('E_INTERNAL');
    expect(fallback.retryable).toBe(false);
    const original = new errors.ReyinError('E_CLOSED', 'closed', false);
    expect(errors.toReyinError(original)).toBe(original);
  });

  it('maps thrown and rejected native calls', async () => {
    expect(() => errors.runSync(() => {
      throw new Error('E_UNSUPPORTED_OPTION\x1ffalse\x1fbad option');
    })).toThrowError(expect.objectContaining({ code: 'E_UNSUPPORTED_OPTION' }));
    await expect(
      errors.runAsync(async () => {
        throw new Error('E_JOURNAL\x1ffalse\x1fjournal failure');
      }),
    ).rejects.toMatchObject({ code: 'E_JOURNAL' });
  });
});

describe('EventStream', () => {
  function fakeQueue(events) {
    let index = 0;
    const state = { closed: false };
    return {
      state,
      async next() {
        if (index < events.length) {
          return events[index++];
        }
        return null;
      },
      close() {
        state.closed = true;
      },
    };
  }

  it('implements the async iterator protocol', async () => {
    const queue = fakeQueue([{ type: 'one' }, { type: 'two' }]);
    const stream = new EventStream(queue);
    expect(stream[Symbol.asyncIterator]()).toBe(stream);
    expect(await stream.next()).toEqual({
      done: false,
      value: { type: 'one' },
    });
    expect(await stream.next()).toEqual({
      done: false,
      value: { type: 'two' },
    });
    expect(await stream.next()).toEqual({ done: true, value: undefined });
    expect(await stream.next()).toEqual({ done: true, value: undefined });
  });

  it('closes the native queue when the consumer breaks', async () => {
    const queue = fakeQueue([{ type: 'one' }, { type: 'two' }]);
    const stream = new EventStream(queue);
    for await (const event of stream) {
      expect(event.type).toBe('one');
      break;
    }
    expect(queue.state.closed).toBe(true);
    expect(await stream.next()).toEqual({ done: true, value: undefined });
  });
});

describe('bundled CLI', () => {
  const skip = !fs.existsSync(path.join(root, 'native', 'reyin_node.node'));

  it('reports its version', () => {
    if (skip) return;
    const result = spawnSync(
      process.execPath,
      [path.join(root, 'bin', 'reyin.js'), '--version'],
      { encoding: 'utf8' },
    );
    expect(result.status).toBe(0);
    expect(result.stdout.trim()).toMatch(/^reyin \d+\.\d+\.\d+/);
  });

  it('prints on the simulator', async () => {
    if (skip) return;
    const png = await helloPng();
    const directory = tempDir('reyin-cli-');
    const file = path.join(directory, 'label.png');
    fs.writeFileSync(file, png);
    const result = spawnSync(
      process.execPath,
      [
        path.join(root, 'bin', 'reyin.js'),
        '--sim',
        '--data-dir',
        directory,
        '--json',
        'print',
        '--media',
        '2x1',
        '--wait',
        file,
      ],
      { encoding: 'utf8', timeout: 30000 },
    );
    expect(result.status).toBe(0);
    const output = JSON.parse(result.stdout);
    expect(output).toHaveLength(1);
    expect(output[0].state).toBe('completed');
    expect(output[0].labels_confirmed).toBe(1);
  });
});
