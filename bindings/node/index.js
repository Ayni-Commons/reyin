'use strict';

// Public Node.js API for Reyin.
//
// The native addon exposes handles and one-shot calls; this file owns the
// documented contract: AsyncIterable event streams, ReyinError mapping,
// readonly info snapshots and the option shapes in index.d.ts.

const { native, cliPath } = require('./lib/native.js');
const { ReyinError, runAsync, runSync } = require('./lib/errors.js');
const { EventStream, asyncDispose } = require('./lib/events.js');

const binding = native();

const PRINT_OPTION_KEYS = new Set([
  'labelMode',
  'tearOffset',
  'mediaTracking',
  'mediaTopOffset',
  'mediaLeftOffset',
  'darknessPct',
  'resolution',
  'roll',
  'speedIpsX10',
  'mediaSize',
  'printMethod',
  'copies',
  'cutEvery',
  'dither',
  'scaling',
  'orientation',
]);

const PREVIEW_OPTION_KEYS = new Set([
  'dpi',
  'headWidthDots',
  'feedRotation',
  'language',
  'scale',
  'guides',
  'showUnprintable',
  'now',
]);

const DOCUMENT_KEYS = new Set(['path', 'bytes', 'format', 'label', 'data']);

const MANAGER_OPTION_KEYS = new Set([
  'dataDir',
  'transports',
  'simulator',
  'pdfInput',
]);

const TRANSPORT_KINDS = new Set(['usb', 'bt-classic', 'ble', 'tcp', 'sim']);

function optionError(message) {
  return new ReyinError('E_UNSUPPORTED_OPTION', message, false);
}

function invalidDocumentError(message) {
  return new ReyinError('E_INVALID_DOCUMENT', message, false);
}

function assertObject(value, what) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    throw optionError(what + ' must be an object');
  }
}

function rejectUnknownKeys(value, allowed, what) {
  assertObject(value, what);
  for (const key of Object.keys(value)) {
    if (!allowed.has(key)) {
      throw optionError('unknown ' + what + ' key `' + key + '`');
    }
  }
}

function validateManagerOptions(options) {
  rejectUnknownKeys(options, MANAGER_OPTION_KEYS, 'manager option');
  if (typeof options.dataDir !== 'string' || options.dataDir.length === 0) {
    throw optionError('dataDir must be a non-empty string');
  }
  if (options.transports !== undefined && options.transports !== null) {
    if (!Array.isArray(options.transports)) {
      throw optionError('transports must be an array of transport kinds');
    }
    for (const kind of options.transports) {
      if (typeof kind !== 'string' || !TRANSPORT_KINDS.has(kind)) {
        throw optionError(
          'unknown transport kind `' +
            String(kind) +
            '`; expected usb, bt-classic, ble, tcp or sim',
        );
      }
    }
  }
  if (
    options.simulator !== undefined &&
    options.simulator !== null &&
    typeof options.simulator !== 'boolean'
  ) {
    throw optionError('simulator must be a boolean');
  }
  if (
    options.pdfInput !== undefined &&
    options.pdfInput !== null &&
    typeof options.pdfInput !== 'boolean'
  ) {
    throw optionError('pdfInput must be a boolean');
  }
}

function validateDiscoverOptions(options) {
  if (options === undefined || options === null) {
    return 5000;
  }
  rejectUnknownKeys(options, new Set(['timeoutMs']), 'discover option');
  const timeoutMs = options.timeoutMs === undefined ? 5000 : options.timeoutMs;
  if (!Number.isInteger(timeoutMs) || timeoutMs < 0 || timeoutMs > 600000) {
    throw optionError('timeoutMs must be an integer between 0 and 600000');
  }
  return timeoutMs;
}

const LABEL_MODES = new Set([
  'tear-off',
  'peel-off',
  'cutter',
  'cutter-delayed',
  'rewind',
  'applicator',
  'kiosk',
]);
const MEDIA_TRACKINGS = new Set(['gap', 'mark', 'continuous']);
const PRINT_METHODS = new Set(['direct-thermal', 'thermal-transfer']);
const SCALINGS = new Set(['none', 'fit', 'fill', 'auto']);
const ROTATIONS = new Set([0, 90, 180, 270]);
const SIMPLE_DITHERS = new Set(['ordered', 'floyd-steinberg', 'atkinson']);
const RESOLUTION_KEYS = new Set(['x', 'y']);
const MEDIA_SIZE_KEYS = new Set(['width', 'length']);
const ROLL_INDEX_KEYS = new Set(['index']);
const DITHER_KEYS = new Set(['threshold']);
const DITHER_THRESHOLD_KEYS = new Set(['level']);

function assertInteger(value, what, min, max) {
  if (!Number.isInteger(value) || value < min || value > max) {
    throw optionError(what + ' must be an integer between ' + min + ' and ' + max);
  }
}

function assertOptionalInteger(value, what, min, max) {
  if (value === undefined || value === null) {
    return;
  }
  assertInteger(value, what, min, max);
}

function assertEnum(value, allowed, what) {
  if (!allowed.has(value)) {
    throw optionError(
      what + ' must be one of ' + [...allowed].map(String).join(', '),
    );
  }
}

function validateResolution(value) {
  rejectUnknownKeys(value, RESOLUTION_KEYS, 'resolution');
  assertInteger(value.x, 'resolution.x', 1, 65535);
  assertInteger(value.y, 'resolution.y', 1, 65535);
}

function validateRoll(value) {
  if (value === 'main' || value === 'auto') {
    return;
  }
  rejectUnknownKeys(value, ROLL_INDEX_KEYS, 'roll');
  assertInteger(value.index, 'roll.index', 0, 255);
}

function validateDither(value) {
  if (typeof value === 'string' && SIMPLE_DITHERS.has(value)) {
    return;
  }
  rejectUnknownKeys(value, DITHER_KEYS, 'dither');
  rejectUnknownKeys(value.threshold, DITHER_THRESHOLD_KEYS, 'dither.threshold');
  assertInteger(value.threshold.level, 'dither.threshold.level', 0, 255);
}

function validateMediaSize(value) {
  rejectUnknownKeys(value, MEDIA_SIZE_KEYS, 'mediaSize');
  assertInteger(value.width, 'mediaSize.width', 1, 2147483647);
  assertOptionalInteger(value.length, 'mediaSize.length', 1, 2147483647);
}

// Validate the whole PrintOptions tree, including nested objects: the core
// serde types intentionally ignore unknown keys, so the binding has to reject
// typos instead of silently printing with defaults.
function validatePrintOptions(options) {
  if (options === undefined || options === null) {
    return null;
  }
  rejectUnknownKeys(options, PRINT_OPTION_KEYS, 'print option');
  if (options.labelMode !== undefined && options.labelMode !== null) {
    assertEnum(options.labelMode, LABEL_MODES, 'labelMode');
  }
  assertOptionalInteger(options.tearOffset, 'tearOffset', -2147483648, 2147483647);
  if (options.mediaTracking !== undefined && options.mediaTracking !== null) {
    assertEnum(options.mediaTracking, MEDIA_TRACKINGS, 'mediaTracking');
  }
  assertOptionalInteger(
    options.mediaTopOffset,
    'mediaTopOffset',
    -2147483648,
    2147483647,
  );
  assertOptionalInteger(
    options.mediaLeftOffset,
    'mediaLeftOffset',
    -2147483648,
    2147483647,
  );
  assertOptionalInteger(options.darknessPct, 'darknessPct', 0, 255);
  if (options.resolution !== undefined && options.resolution !== null) {
    validateResolution(options.resolution);
  }
  if (options.roll !== undefined && options.roll !== null) {
    validateRoll(options.roll);
  }
  assertOptionalInteger(options.speedIpsX10, 'speedIpsX10', 0, 65535);
  if (options.mediaSize !== undefined && options.mediaSize !== null) {
    validateMediaSize(options.mediaSize);
  }
  if (options.printMethod !== undefined && options.printMethod !== null) {
    assertEnum(options.printMethod, PRINT_METHODS, 'printMethod');
  }
  assertOptionalInteger(options.copies, 'copies', 1, 4294967295);
  assertOptionalInteger(options.cutEvery, 'cutEvery', 0, 4294967295);
  if (options.dither !== undefined && options.dither !== null) {
    validateDither(options.dither);
  }
  if (options.scaling !== undefined && options.scaling !== null) {
    assertEnum(options.scaling, SCALINGS, 'scaling');
  }
  if (
    options.orientation !== undefined &&
    options.orientation !== null &&
    !ROTATIONS.has(options.orientation)
  ) {
    throw optionError('orientation must be 0, 90, 180 or 270');
  }
  return options;
}

function validateDocumentInput(document) {
  rejectUnknownKeys(document, DOCUMENT_KEYS, 'document');
  const variants = ['path', 'bytes', 'label'].filter(
    (key) => document[key] !== undefined && document[key] !== null,
  );
  if (variants.length !== 1) {
    throw optionError('document must set exactly one of path, bytes or label');
  }
  if (variants[0] === 'path') {
    if (typeof document.path !== 'string' || document.path.length === 0) {
      throw optionError('document.path must be a non-empty string');
    }
  }
  if (variants[0] === 'bytes') {
    if (!(document.bytes instanceof Uint8Array)) {
      throw optionError('document.bytes must be a Buffer or Uint8Array');
    }
    if (document.format === undefined || document.format === null) {
      throw optionError('document.bytes requires a format');
    }
  }
  if (variants[0] === 'label') {
    assertObject(document.label, 'document.label');
    if (document.data !== undefined && document.data !== null) {
      if (!Array.isArray(document.data)) {
        throw optionError('document.data must be an array of records');
      }
      document.data.forEach((record, index) => {
        assertObject(record, 'document.data[' + index + ']');
      });
    }
  }
  return document;
}

function validatePreviewOptions(options) {
  if (options === undefined || options === null) {
    return null;
  }
  rejectUnknownKeys(options, PREVIEW_OPTION_KEYS, 'preview option');
  if (
    options.scale !== undefined &&
    (!Number.isInteger(options.scale) || options.scale < 1 || options.scale > 255)
  ) {
    throw optionError('scale must be an integer between 1 and 255');
  }
  if (
    options.dpi !== undefined &&
    (!Number.isInteger(options.dpi) || options.dpi < 1 || options.dpi > 65535)
  ) {
    throw optionError('dpi must be an integer between 1 and 65535');
  }
  return options;
}

function normalizeIntRange(range) {
  return range
    ? { min: range.min, max: range.max, default: range.default }
    : null;
}

function normalizePrinterInfo(info) {
  return { ...info, lastSeen: info.lastSeen ?? null };
}

function normalizeCapabilities(capabilities) {
  return {
    ...capabilities,
    tearOffsetUm: normalizeIntRange(capabilities.tearOffsetUm),
    mediaOffsetUm: normalizeIntRange(capabilities.mediaOffsetUm),
  };
}

function normalizeLoadedMedia(media) {
  return {
    widthUm: media.widthUm ?? null,
    lengthUm: media.lengthUm ?? null,
    kind: media.kind ?? null,
    tracking: media.tracking ?? null,
    vendorCode: media.vendorCode ?? null,
  };
}

function normalizeStatus(status) {
  return {
    ...status,
    media: status.media ? normalizeLoadedMedia(status.media) : null,
    labelsPrinted: status.labelsPrinted ?? null,
    batchRemaining: status.batchRemaining ?? null,
  };
}

function normalizeJobInfo(info) {
  return {
    ...info,
    pauseReason: info.pauseReason ?? null,
    labelsTotal: info.labelsTotal ?? null,
    error: info.error ?? null,
  };
}

/** The public manager handle. */
class Manager {
  #handle;
  #closed = false;

  constructor(handle) {
    this.#handle = handle;
  }

  /**
   * Create a manager. Use transports on a machine with printers, or the
   * simulator: true test convenience.
   * @param {{ dataDir: string, transports?: string[], simulator?: boolean, pdfInput?: boolean }} options
   * @returns {Promise<Manager>}
   */
  static async create(options) {
    validateManagerOptions(options);
    const handle = await runAsync(() =>
      binding.Manager.create({
        dataDir: options.dataDir,
        transportKinds: options.transports ?? undefined,
        simulator: options.simulator ?? undefined,
        pdfInput: options.pdfInput ?? undefined,
      }),
    );
    return new Manager(handle);
  }

  #requireOpen() {
    if (this.#closed) {
      throw new ReyinError('E_CLOSED', 'manager is closed', false);
    }
    return this.#handle;
  }

  /**
   * Discover printers once.
   * @param {{ timeoutMs?: number }} [options]
   * @returns {Promise<object[]>}
   */
  async discover(options) {
    const timeoutMs = validateDiscoverOptions(options);
    const printers = await runAsync(() =>
      this.#requireOpen().discover(timeoutMs),
    );
    return printers.map(normalizePrinterInfo);
  }

  /**
   * A printer handle by id.
   * @param {string} id
   * @returns {Promise<Printer>}
   */
  async printer(id) {
    if (typeof id !== 'string' || id.length === 0) {
      throw optionError('printer id must be a non-empty string');
    }
    const handle = await runAsync(() => this.#requireOpen().printer(id));
    return new Printer(handle);
  }

  /** Live engine events. @returns {AsyncIterable<object>} */
  events() {
    return new EventStream(runSync(() => this.#requireOpen().events()));
  }

  /**
   * Stop the engine. Printer and job handles reject with E_CLOSED afterwards; a
   * second close also rejects with E_CLOSED.
   * @returns {Promise<void>}
   */
  async close() {
    if (this.#closed) {
      throw new ReyinError('E_CLOSED', 'manager is already closed', false);
    }
    await runAsync(() => this.#handle.close());
    this.#closed = true;
  }

  async [asyncDispose]() {
    if (!this.#closed) {
      await this.close();
    }
  }
}

/** A printer handle. */
class Printer {
  #handle;

  constructor(handle) {
    this.#handle = handle;
  }

  /** @returns {string} */
  get id() {
    return this.#handle.id;
  }

  /** Snapshot taken when the handle was created. @returns {object} */
  get info() {
    return normalizePrinterInfo(this.#handle.info);
  }

  /** @returns {object} */
  capabilities() {
    return normalizeCapabilities(this.#handle.capabilities());
  }

  /** @returns {Promise<object>} */
  async status() {
    const status = await runAsync(() => this.#handle.status());
    return normalizeStatus(status);
  }

  /**
   * Submit a document.
   * @param {object} document
   * @param {object} [options]
   * @returns {Promise<Job>}
   */
  async submit(document, options) {
    const checked = validateDocumentInput(document);
    const printOptions = validatePrintOptions(options);
    const handle = await runAsync(() =>
      this.#handle.submit(checked, printOptions ?? undefined),
    );
    return new Job(handle);
  }
}

/** A submitted job. */
class Job {
  #handle;

  constructor(handle) {
    this.#handle = handle;
  }

  /** @returns {string} */
  get id() {
    return this.#handle.id;
  }

  /** @returns {Promise<object>} */
  async info() {
    return normalizeJobInfo(await runAsync(() => this.#handle.info()));
  }

  /** @returns {AsyncIterable<object>} */
  events() {
    return new EventStream(runSync(() => this.#handle.events()));
  }

  /** @returns {Promise<void>} */
  async cancel() {
    await runAsync(() => this.#handle.cancel());
  }

  /** @returns {Promise<object>} */
  async wait() {
    return normalizeJobInfo(await runAsync(() => this.#handle.wait()));
  }
}

/** The QR namespace: fitting and stand-alone SVG export. */
const qr = {
  /**
   * @param {object} payload
   * @param {object} request
   * @returns {object}
   */
  fit(payload, request) {
    if (
      payload === null ||
      typeof payload !== 'object' ||
      Array.isArray(payload)
    ) {
      throw invalidDocumentError('QR payload must be an object');
    }
    assertObject(request, 'QR fit request');
    return runSync(() => binding.qrFit(payload, request));
  },

  /**
   * @param {object} symbol
   * @param {{ modulePx?: number, quiet?: number }} [options]
   * @returns {string}
   */
  toSvg(symbol, options) {
    if (!symbol || typeof symbol.toSvg !== 'function') {
      throw optionError('toSvg needs a symbol from qr.fit()');
    }
    const settings = options === undefined || options === null ? {} : options;
    rejectUnknownKeys(settings, new Set(['modulePx', 'quiet']), 'toSvg option');
    const modulePx = settings.modulePx ?? 4;
    if (
      typeof modulePx !== 'number' ||
      !Number.isFinite(modulePx) ||
      modulePx <= 0
    ) {
      throw optionError('modulePx must be a positive finite number');
    }
    const quiet = settings.quiet ?? 4;
    if (!Number.isInteger(quiet) || quiet < 0 || quiet > 255) {
      throw optionError('quiet must be an integer between 0 and 255');
    }
    return runSync(() => symbol.toSvg(modulePx, quiet));
  },
};

/**
 * Render a label document to the exact print raster as a PNG.
 * @param {object} doc
 * @param {object} media
 * @param {object} [options]
 * @returns {Promise<Buffer>}
 */
async function renderPreview(doc, media, options) {
  for (const [value, what] of [
    [doc, 'label document'],
    [media, 'media profile'],
  ]) {
    if (value === null || typeof value !== 'object' || Array.isArray(value)) {
      throw invalidDocumentError(what + ' must be an object');
    }
  }
  const previewOptions = validatePreviewOptions(options);
  return runAsync(() =>
    binding.renderPreview(doc, media, previewOptions ?? undefined),
  );
}

/** The binding version. @returns {string} */
function version() {
  return binding.version();
}

module.exports = {
  Job,
  Manager,
  Printer,
  ReyinError,
  cliPath,
  qr,
  renderPreview,
  version,
};
