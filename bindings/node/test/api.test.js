import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import {
  closeManagers,
  createManager,
  example,
  helloPng,
  repoRoot,
  reyin,
  take,
  tempDir,
  withTimeout,
} from './helpers.js';

afterEach(closeManagers);

describe('version', () => {
  it('reports the package version', () => {
    const pkg = JSON.parse(
      fs.readFileSync(new URL('../package.json', import.meta.url), 'utf8'),
    );
    expect(reyin.version()).toBe(pkg.version);
  });
});

describe('manager options', () => {
  it('validates options before creating the engine', async () => {
    await expect(reyin.Manager.create()).rejects.toMatchObject({
      name: 'ReyinError',
      code: 'E_UNSUPPORTED_OPTION',
    });
    await expect(reyin.Manager.create({})).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
    await expect(
      reyin.Manager.create({ dataDir: '/tmp/x', unknown: true }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    await expect(
      reyin.Manager.create({ dataDir: '/tmp/x', transports: 'usb' }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    await expect(
      reyin.Manager.create({ dataDir: '/tmp/x', transports: ['serial'] }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    await expect(
      reyin.Manager.create({
        dataDir: '/tmp/x',
        simulator: true,
        transports: ['usb'],
      }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
  });

  it('rejects a bad discover timeout', async () => {
    const manager = await createManager();
    await expect(manager.discover({ timeoutMs: -1 })).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
    await expect(manager.discover({ timeoutMs: 1.5 })).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
    await expect(manager.discover({ extra: true })).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
  });
});

describe('discovery and printer handles', () => {
  it('discovers the simulator printer and emits printer-added', async () => {
    const manager = await createManager();
    const events = manager.events();
    const printers = await manager.discover({ timeoutMs: 2000 });
    expect(printers).toHaveLength(1);
    const info = printers[0];
    expect(info).toMatchObject({
      id: expect.any(String),
      name: expect.any(String),
      profile: 'zebra-zd421-203',
      transport: 'sim',
      state: 'idle',
      needsSetup: false,
      lastSeen: expect.any(String),
    });
    expect(info.address).toContain(':');
    const added = await take(events, (event) => event.type === 'printer-added');
    expect(added.id).toBe(info.id);
  });

  it('exposes info, capabilities and status', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    expect(printer.id).toBe(printers[0].id);
    expect(printer.info).toMatchObject({ id: printers[0].id });
    expect(Object.isFrozen(printer.info)).toBe(false);

    const capabilities = printer.capabilities();
    expect(capabilities.resolutions).toEqual([{ x: 203, y: 203 }]);
    expect(capabilities.maxWidthDots).toBeGreaterThan(0);
    expect(capabilities.minLengthUm).toBeGreaterThan(0);
    expect(capabilities.maxLengthUm).toBeGreaterThanOrEqual(
      capabilities.minLengthUm,
    );
    expect(capabilities.labelModes.length).toBeGreaterThan(0);
    expect(capabilities.mediaTracking.length).toBeGreaterThan(0);
    expect(capabilities.printMethods.length).toBeGreaterThan(0);
    expect(capabilities.darknessPct).toEqual({
      min: expect.any(Number),
      max: expect.any(Number),
      default: expect.any(Number),
    });
    expect(capabilities.rolls).toEqual(expect.any(Array));
    expect(capabilities.features).toEqual(expect.any(Array));
    expect(typeof capabilities.bidirectional).toBe('boolean');

    const status = await printer.status();
    expect(['idle', 'processing', 'stopped']).toContain(status.state);
    expect(Array.isArray(status.reasons)).toBe(true);
    expect(status.pageCompleted).toBe(false);
  });

  it('delivers printer-status events in the documented shape', async () => {
    const manager = await createManager();
    const events = manager.events();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const media = example('hello-media.json');
    const png = await helloPng();
    const job = await printer.submit(
      { bytes: png, format: 'png' },
      { mediaSize: media.size },
    );
    await job.wait();
    const statusEvent = await take(
      events,
      (event) => event.type === 'printer-status',
    );
    expect(statusEvent.id).toBe(printers[0].id);
    expect(Object.keys(statusEvent.status).sort()).toEqual(
      [
        'batchRemaining',
        'labelsPrinted',
        'media',
        'pageCompleted',
        'reasons',
        'state',
      ].sort(),
    );
    expect(['idle', 'processing', 'stopped']).toContain(
      statusEvent.status.state,
    );
    expect(Array.isArray(statusEvent.status.reasons)).toBe(true);
    expect(statusEvent.status.pageCompleted).toBe(false);
    expect('raw' in statusEvent.status).toBe(false);
    if (statusEvent.status.media !== null) {
      expect(Object.keys(statusEvent.status.media).sort()).toEqual(
        ['kind', 'lengthUm', 'tracking', 'vendorCode', 'widthUm'].sort(),
      );
      expect('width' in statusEvent.status.media).toBe(false);
      expect('length' in statusEvent.status.media).toBe(false);
    }
  });

  it('maps an unknown printer to E_PRINTER_NOT_FOUND', async () => {
    const manager = await createManager();
    await expect(manager.printer('no-such-printer')).rejects.toMatchObject({
      code: 'E_PRINTER_NOT_FOUND',
      retryable: false,
    });
    await expect(manager.printer('')).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
  });
});

describe('submitting documents', () => {
  it('prints in-memory PNG bytes on the simulator', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const media = example('hello-media.json');
    const png = await helloPng();
    const job = await printer.submit(
      { bytes: png, format: 'png' },
      { mediaSize: media.size },
    );
    expect(job.id).toEqual(expect.any(String));
    const info = await job.wait();
    expect(info.state).toBe('completed');
    expect(info.labelsConfirmed).toBe(1);
    expect(info.error).toBeNull();
    expect(info.pauseReason).toBeNull();
    expect(info.origin).toEqual({ kind: 'api' });
    expect(info.created).toEqual(expect.any(String));
  });

  it('prints a PNG path', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const media = example('hello-media.json');
    const png = await helloPng();
    const file = path.join(tempDir(), 'label.png');
    fs.writeFileSync(file, png);
    const job = await printer.submit({ path: file }, { mediaSize: media.size });
    expect((await job.wait()).state).toBe('completed');
  });

  it('refuses a PDF unless pdfInput is set', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const fixture = path.join(
      repoRoot,
      'tests',
      'fixtures',
      'inputs',
      'vector_2x1in.pdf',
    );
    await expect(
      printer.submit(
        { path: fixture },
        { mediaSize: { width: 50800, length: 25400 } },
      ),
    ).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_FORMAT',
      message: expect.stringContaining('PDF input is off'),
    });
  });

  it('prints a PDF through the platform PDF backend', async () => {
    const manager = await createManager({ simulator: true, pdfInput: true });
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const fixture = path.join(
      repoRoot,
      'tests',
      'fixtures',
      'inputs',
      'vector_2x1in.pdf',
    );
    expect(fs.existsSync(fixture)).toBe(true);
    const job = await printer.submit(
      { path: fixture },
      { mediaSize: { width: 50800, length: 25400 } },
    );
    const info = await job.wait();
    expect(info.state).toBe('completed');
    expect(info.labelsConfirmed).toBe(1);
  });

  it('prints a label document with data records', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const label = example('hello-label.json');
    const media = example('hello-media.json');
    const job = await printer.submit(
      { label, data: [{ name: 'Reyin' }] },
      { mediaSize: media.size },
    );
    expect((await job.wait()).state).toBe('completed');
  });

  it('rejects unknown or malformed nested print options', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const png = await helloPng();
    const mediaSize = { width: 50000, length: 30000 };
    const bad = [
      { mediaSize: { ...mediaSize, bogus: 1 } },
      { dither: { threshold: { level: 128, bogus: 1 } } },
      { roll: { index: 1, bogus: 1 } },
      { resolution: { x: 203, y: 203, z: 1 } },
      { mediaSize: { width: 'wide' } },
      { labelMode: 'cut' },
      { orientation: 45 },
      { copies: 0 },
    ];
    for (const options of bad) {
      await expect(
        printer.submit({ bytes: png, format: 'png' }, options),
      ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    }
    const job = await printer.submit(
      { bytes: png, format: 'png' },
      {
        mediaSize,
        dither: { threshold: { level: 128 } },
        roll: 'main',
        resolution: { x: 203, y: 203 },
        orientation: 0,
        scaling: 'auto',
        labelMode: 'tear-off',
        printMethod: 'direct-thermal',
        mediaTracking: 'gap',
      },
    );
    expect((await job.wait()).state).toBe('completed');
  });

  it('rejects malformed document inputs with stable codes', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const png = await helloPng();

    await expect(printer.submit()).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
    await expect(printer.submit({})).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
    await expect(printer.submit({ bytes: png })).rejects.toMatchObject({
      code: 'E_UNSUPPORTED_OPTION',
    });
    await expect(
      printer.submit({ bytes: png, path: '/tmp/x' }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    await expect(
      printer.submit({ bytes: png, format: 'bmp' }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_FORMAT' });
    await expect(
      printer.submit({ bytes: png, format: 'png' }, { unknownKey: 1 }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    await expect(
      printer.submit({ label: { schemaVersion: 1 } }),
    ).rejects.toMatchObject({ code: 'E_INVALID_DOCUMENT' });
  });
});

describe('events', () => {
  it('streams manager events as an AsyncIterable and narrows', async () => {
    const manager = await createManager();
    const events = manager.events();
    expect(events[Symbol.asyncIterator]()).toBe(events);
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const media = example('hello-media.json');
    const png = await helloPng();
    await printer.submit({ bytes: png, format: 'png' }, { mediaSize: media.size });

    const completed = await take(
      events,
      (event) => event.type === 'job-completed',
    );
    expect(completed.job).toEqual(expect.any(String));
  });

  it('ends a job event stream at the terminal state', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const media = example('hello-media.json');
    const png = await helloPng();
    const job = await printer.submit(
      { bytes: png, format: 'png' },
      { mediaSize: media.size },
    );
    const seen = [];
    for await (const event of job.events()) {
      seen.push(event.type);
    }
    expect((await job.wait()).state).toBe('completed');
    expect(seen.every((type) => type.startsWith('job-'))).toBe(true);

    // A subscription after the terminal state finishes immediately.
    const late = [];
    for await (const event of job.events()) {
      late.push(event.type);
    }
    expect(late).toEqual([]);
  });

  it('cancels a job and delivers job-canceled', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const media = example('hello-media.json');
    const png = await helloPng();
    const job = await printer.submit(
      { bytes: png, format: 'png' },
      { mediaSize: media.size, copies: 1000 },
    );
    const events = job.events();
    await job.cancel();
    const canceled = await take(events, (event) => event.type === 'job-canceled');
    expect(canceled.job).toBe(job.id);
    expect((await job.info()).state).toBe('canceled');
  });

  it('closing the manager ends streams and invalidates child handles', async () => {
    const manager = await createManager();
    const events = manager.events();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const media = example('hello-media.json');
    const png = await helloPng();
    const job = await printer.submit(
      { bytes: png, format: 'png' },
      { mediaSize: media.size },
    );
    await job.wait();

    // A pending next() must settle when the manager closes, after buffered
    // events are drained.
    const pending = events.next();
    await manager.close();
    const ended = await withTimeout(
      (async () => {
        await pending;
        for (;;) {
          const result = await events.next();
          if (result.done) {
            return true;
          }
        }
      })(),
      5000,
      'the event stream to end',
    );
    expect(ended).toBe(true);

    for (const call of [
      () => printer.status(),
      () => printer.submit({ path: '/tmp/x' }),
      () => job.info(),
      () => job.wait(),
      () => job.cancel(),
      () => manager.discover(),
      () => manager.printer(printers[0].id),
    ]) {
      await expect(call()).rejects.toMatchObject({ code: 'E_CLOSED' });
    }
    expect(() => job.events()).toThrowError(
      expect.objectContaining({ code: 'E_CLOSED' }),
    );
    expect(() => manager.events()).toThrowError(
      expect.objectContaining({ code: 'E_CLOSED' }),
    );
    await expect(manager.close()).rejects.toMatchObject({ code: 'E_CLOSED' });
    // Cached snapshots stay readable.
    expect(printer.info.id).toBe(printers[0].id);
    expect(printer.capabilities().resolutions).toHaveLength(1);
  });

  it('can close a manager with no child handles and double close rejects', async () => {
    const manager = await createManager();
    await manager.close();
    await expect(manager.close()).rejects.toMatchObject({ code: 'E_CLOSED' });
  });

  // The deterministic close-ordering/timeout guarantee lives in the native
  // close_times_out_on_a_held_engine_and_finishes_in_the_background test; this
  // is the public-surface smoke test for the same contract.
  it('never loses shutdown when two closes race', async () => {
    const manager = await createManager();
    const printers = await manager.discover({ timeoutMs: 2000 });
    const printer = await manager.printer(printers[0].id);
    const png = await helloPng();
    const media = example('hello-media.json');
    // Give the engine an in-flight operation while close takes over.
    const submitting = printer
      .submit({ bytes: png, format: 'png' }, { mediaSize: media.size })
      .catch((error) => error);
    const [first, second] = await Promise.allSettled([
      manager.close(),
      manager.close(),
    ]);
    await submitting;
    expect(
      first.status === 'fulfilled' || second.status === 'fulfilled',
    ).toBe(true);
    for (const result of [first, second]) {
      if (result.status === 'rejected') {
        expect(result.reason).toMatchObject({ code: 'E_CLOSED' });
      }
    }
    // Shutdown really ran: child handles are closed.
    await expect(printer.status()).rejects.toMatchObject({ code: 'E_CLOSED' });
  });

  it('supports Symbol.asyncDispose', async () => {
    const manager = await createManager();
    expect(typeof manager[Symbol.asyncDispose]).toBe('function');
    await manager[Symbol.asyncDispose]();
    await expect(manager.close()).rejects.toMatchObject({ code: 'E_CLOSED' });
  });
});

describe('errors', () => {
  it('throws ReyinError with code and retryable', async () => {
    const error = new reyin.ReyinError('E_CLOSED', 'closed', false);
    expect(error).toBeInstanceOf(Error);
    expect(error.name).toBe('ReyinError');
    expect(error.code).toBe('E_CLOSED');
    expect(error.retryable).toBe(false);

    const manager = await createManager();
    const contained = await manager
      .printer('missing')
      .then(() => null)
      .catch((caught) => caught);
    expect(contained).toBeInstanceOf(reyin.ReyinError);
    expect(contained.code).toBe('E_PRINTER_NOT_FOUND');
  });
});
