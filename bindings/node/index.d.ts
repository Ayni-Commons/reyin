/// <reference types="node" />

// Public TypeScript declarations for the reyin npm package.
//
// Two generated sources feed this file:
//   generated/label-document.d.ts, generated/media-profile.d.ts,
//   generated/device-profile.d.ts   from schemas/*.schema.json
//   generated/native.d.ts          from the #[napi] declarations in src/lib.rs
//
// The declarations below are the ones the JavaScript wrapper owns: `AsyncIterable`
// event streams, ReyinError mapping, readonly snapshots and the option validation
// in index.js. Every exported name here exists at runtime.

import type {
  Dither,
  Dpi,
  LabelDocument,
  LabelMode,
  Language,
  MediaKind,
  MediaSize,
  MediaTracking,
  PrintMethod,
  PrintOptions,
  Roll,
  Scaling,
} from './generated/label-document';
import type { MediaProfile } from './generated/media-profile';
import type { DeviceProfile } from './generated/device-profile';

export type {
  DeviceProfile,
  Dither,
  Dpi,
  LabelDocument,
  LabelMode,
  Language,
  MediaKind,
  MediaProfile,
  MediaSize,
  MediaTracking,
  PrintMethod,
  PrintOptions,
  Roll,
  Scaling,
};

/** A transport the manager can register. */
export type TransportKind = 'usb' | 'bt-classic' | 'ble' | 'tcp' | 'sim';

/** One discovered or journaled printer. */
export interface PrinterInfo {
  /** Stable id. */
  id: string;
  /** Display name. */
  name: string;
  /** Device profile id. */
  profile: string;
  /** Last known address, `kind:address`. */
  address: string;
  /** Last known transport kind. */
  transport: TransportKind;
  /** Last known state. */
  state: PrinterState;
  /** Identification failed; the user must pick a profile. */
  needsSetup: boolean;
  /** When the device was last seen (RFC 3339), if known. */
  lastSeen: string | null;
}

/** Overall printer state. */
export type PrinterState = 'idle' | 'processing' | 'stopped';

/** An inclusive integer range with its default. */
export interface IntRange {
  min: number;
  max: number;
  default: number;
}

/** A resolution in dots per inch. */
export interface DpiInfo {
  x: number;
  y: number;
}

/** What a printer can do. */
export interface Capabilities {
  /** Supported resolutions; the first is the default. */
  resolutions: DpiInfo[];
  /** Print head width in dots. */
  maxWidthDots: number;
  /** Shortest printable label, micrometres. */
  minLengthUm: number;
  /** Longest printable label, micrometres. */
  maxLengthUm: number;
  /** Supported label modes. */
  labelModes: LabelMode[];
  /** Supported media tracking. */
  mediaTracking: MediaTracking[];
  /** Supported print methods. */
  printMethods: PrintMethod[];
  /** Darkness range in percent. */
  darknessPct: IntRange;
  /** Speed range in tenths of an inch per second. */
  speedIpsX10: IntRange;
  /** Tear-off offset range, if adjustable. */
  tearOffsetUm: IntRange | null;
  /** Media offset range, if adjustable. */
  mediaOffsetUm: IntRange | null;
  /** Selectable rolls. */
  rolls: Roll[];
  /** Hardware features, as snake_case names. */
  features: string[];
  /** Whether the link can carry replies from the printer. */
  bidirectional: boolean;
}

/** Media the printer reports as loaded. */
export interface LoadedMedia {
  /** Label width, micrometres. */
  widthUm: number | null;
  /** Label length, micrometres; absent for continuous media. */
  lengthUm: number | null;
  /** Kind of media. */
  kind: MediaKind | null;
  /** Tracking in use. */
  tracking: MediaTracking | null;
  /** Vendor code reported by the printer. */
  vendorCode: string | null;
}

/** A printer status snapshot. */
export interface PrinterStatus {
  /** Overall state. */
  state: PrinterState;
  /** IPP state-reason keywords, ordered. */
  reasons: string[];
  /** What the printer reports loaded, if it can tell. */
  media: LoadedMedia | null;
  /** Odometer, if reported. */
  labelsPrinted: number | null;
  /** Labels still to print in the current batch, if reported. */
  batchRemaining: number | null;
  /** This reply announces a finished page. */
  pageCompleted: boolean;
}

/** Job state. */
export type JobState =
  | 'pending'
  | 'processing'
  | 'paused'
  | 'reconnecting'
  | 'held'
  | 'completed'
  | 'canceled'
  | 'failed';

/** Why a job is paused. */
export type PauseReason =
  | { kind: 'printer'; reasons: string[] }
  | { kind: 'offline' }
  | { kind: 'host-restarted' }
  | { kind: 'needs-user'; doubtfulFrom: number; doubtfulTo: number }
  | { kind: 'secrets-not-retained' }
  | { kind: 'expired' }
  | { kind: 'user-hold' };

/** Where a job came from. */
export type JobOrigin =
  | { kind: 'api' }
  | { kind: 'ipp'; jobId: number; user: string | null }
  | { kind: 'cli' }
  | { kind: 'sync'; device: string };

/** A job's public snapshot. */
export interface JobInfo {
  /** Job id. */
  id: string;
  /** Owning printer. */
  printer: string;
  /** Current state. */
  state: JobState;
  /** Why the job is paused, if it is. */
  pauseReason: PauseReason | null;
  /** Human-readable title. */
  title: string;
  /** Where the job came from. */
  origin: JobOrigin;
  /** Total labels, if known. */
  labelsTotal: number | null;
  /** Labels written to the printer. */
  labelsSent: number;
  /** Labels confirmed printed. */
  labelsConfirmed: number;
  /** Stable error code, if the job failed. */
  error: ErrorCode | null;
  /** Creation time (RFC 3339). */
  created: string;
  /** Last update (RFC 3339). */
  updated: string;
}

/** Stable error codes shared with the rest of the stack. */
export type ErrorCode =
  | 'E_MEDIA_EMPTY'
  | 'E_COVER_OPEN'
  | 'E_RIBBON_OUT'
  | 'E_PRINTER_OFFLINE'
  | 'E_PRINTER_NOT_FOUND'
  | 'E_JOB_NOT_FOUND'
  | 'E_TRANSPORT_TIMEOUT'
  | 'E_TRANSPORT_GONE'
  | 'E_TRANSPORT_BUSY'
  | 'E_TRANSPORT_PIPE'
  | 'E_PERMISSION_REQUIRED'
  | 'E_UNSUPPORTED_OPTION'
  | 'E_UNSUPPORTED_FORMAT'
  | 'E_INVALID_DOCUMENT'
  | 'E_DOCUMENT_TOO_LARGE'
  | 'E_QR_DOES_NOT_FIT'
  | 'E_QR_VERIFY_FAILED'
  | 'E_PROFILE_NOT_FOUND'
  | 'E_DRIVER_NOT_FOUND'
  | 'E_JOURNAL'
  | 'E_SYNC'
  | 'E_AUTH'
  | 'E_INTERNAL'
  | 'E_INSECURE_CHANNEL';

/** Error codes the Node.js binding adds for handle lifetime misuse. */
export type NodeErrorCode = ErrorCode | 'E_CLOSED';

/** The error every rejected promise and thrown call reports. */
export class ReyinError extends Error {
  readonly code: NodeErrorCode;
  readonly retryable: boolean;
  constructor(
    code: NodeErrorCode,
    message: string,
    retryable: boolean,
    options?: { cause?: unknown },
  );
}

/** A live engine event. */
export type ReyinEvent =
  | { type: 'printer-added'; id: string }
  | { type: 'printer-removed'; id: string }
  | { type: 'printer-status'; id: string; status: PrinterStatus }
  | { type: 'job-queued'; job: string; printer: string }
  | {
      type: 'job-progress';
      job: string;
      sent: number;
      confirmed: number;
      total: number | null;
    }
  | { type: 'job-paused'; job: string; reason: PauseReason }
  | { type: 'job-resumed'; job: string }
  | { type: 'job-reconnecting'; job: string }
  | { type: 'job-completed'; job: string }
  | { type: 'job-failed'; job: string; error: ErrorCode }
  | { type: 'job-canceled'; job: string };

/** One job submission. */
export type DocumentInput =
  | { path: string; format?: DocumentFormat }
  | { bytes: Buffer; format: DocumentFormat }
  | { label: LabelDocument; data?: Record<string, unknown>[] };

/**
 * A printer command language.
 *
 * `pdf` submission is off unless the manager was created with `pdfInput: true`
 * (a known limitation: the PDF renderer has no sandbox); then macOS/iOS use the system CoreGraphics renderer and
 * other platforms hayro. Without it the submit fails with
 * `E_UNSUPPORTED_FORMAT`.
 */
export type DocumentFormat =
  | 'png'
  | 'jpeg'
  | 'pwg-raster'
  | 'urf'
  | 'pdf'
  | 'label'
  | { raw: Language };

/** Manager creation options. */
export interface ManagerOptions {
  /** Directory for the journal and spool. */
  dataDir: string;
  /** Transport kinds to register (all enabled kinds when omitted). */
  transports?: TransportKind[];
  /** Test/CI convenience: an in-process ZPL simulator instead of real transports. */
  simulator?: boolean;
  /**
   * Accept PDF documents. Off by default: PDF is parsed in this process with
   * no sandbox (a known limitation), so a PDF job is refused with
   * `E_UNSUPPORTED_FORMAT` until this is true.
   */
  pdfInput?: boolean;
}

/** Options for {@link Manager.discover}. */
export interface DiscoverOptions {
  /** Discovery timeout; default 5000 ms. */
  timeoutMs?: number;
}

/**
 * A manager handle.
 *
 * {@link Manager.close} stops the engine immediately; printer and job handles
 * reject with `E_CLOSED` afterwards. Event streams end when the manager closes.
 */
export class Manager {
  private constructor();
  /** Create a manager and start its discovery task. */
  static create(options: ManagerOptions): Promise<Manager>;
  /** Discover printers once. */
  discover(options?: DiscoverOptions): Promise<PrinterInfo[]>;
  /** A printer handle by id. */
  printer(id: string): Promise<Printer>;
  /** Live engine events. Stop iterating (or call `return`) to close the stream. */
  events(): AsyncIterable<ReyinEvent>;
  /**
   * Stop the engine. Printer and job handles reject with `E_CLOSED` afterwards.
   * A second close waits for the shutdown already in progress and then rejects
   * with `E_CLOSED`. The call waits up to five seconds for in-flight operations;
   * on timeout it rejects with `E_INTERNAL` while shutdown continues in the
   * background.
   */
  close(): Promise<void>;
  /** Same as {@link Manager.close}, for `await using`. */
  [Symbol.asyncDispose](): Promise<void>;
}

/** A printer handle. */
export class Printer {
  private constructor();
  /** The stable printer id. */
  readonly id: string;
  /** Snapshot taken when the handle was created; use {@link Printer.status} for live state. */
  readonly info: PrinterInfo;
  /** What this printer can do. */
  capabilities(): Capabilities;
  /** Live status, or the last known one if the link is down. */
  status(): Promise<PrinterStatus>;
  /** Submit a document. */
  submit(document: DocumentInput, options?: PrintOptions): Promise<Job>;
}

/** A submitted job. */
export class Job {
  private constructor();
  /** The job id. */
  readonly id: string;
  /** The current snapshot. */
  info(): Promise<JobInfo>;
  /** Events for this job only. */
  events(): AsyncIterable<ReyinEvent>;
  /** Cancel the job. */
  cancel(): Promise<void>;
  /** Wait until the job reaches a terminal state. */
  wait(): Promise<JobInfo>;
}

/** Options for {@link renderPreview}. */
export interface PreviewOptions {
  /** Rendering resolution; default 203, or the media profile's fixed resolution. */
  dpi?: number;
  /** Printable head width in dots; default the label width in dots. */
  headWidthDots?: number;
  /** Rotation applied by the printer's feed path; default 0. */
  feedRotation?: Rotation;
  /** Driver language for raw-passthrough elements; default `zpl`. */
  language?: Language;
  /** Integer preview upscale; default 1. */
  scale?: number;
  /** Draw safe-area guides; default false. */
  guides?: boolean;
  /** Shade the region the head cannot print; default false. */
  showUnprintable?: boolean;
  /** Pinned render time (RFC 3339); default now. */
  now?: string;
}

/** A clockwise rotation in degrees. */
export type Rotation = 0 | 90 | 180 | 270;

/**
 * Render a label document to the exact print raster as a PNG.
 *
 * Options are resolved against the disclosed preview capability envelope (all
 * label modes, gap/mark/continuous tracking, both print methods; darkness
 * 0..100, speed 10..100, no offset adjustment, main/auto rolls, continuous stock
 * up to 1 m). Documents whose printDefaults exceed that envelope reject with
 * `E_UNSUPPORTED_OPTION`; documents that reference image assets are rejected
 * until the shared asset-input contract lands. The preview never silently drops
 * content.
 */
export function renderPreview(
  doc: LabelDocument,
  media: MediaProfile,
  options?: PreviewOptions,
): Promise<Buffer>;

/** A structured QR payload (see docs/standards/qr-payload-formats.md). */
export type QrPayload =
  | { format: 'url'; url: string }
  | { format: 'text'; text: string }
  | {
      format: 'wifi';
      ssid: string;
      security: 'nopass' | 'wep' | 'wpa';
      password?: string | null;
      hidden: boolean;
    }
  | { format: 'vcard'; version: 'V3' | 'V4'; contact: QrContact }
  | { format: 'mecard'; contact: QrContact }
  | { format: 'email'; to: string; subject?: string | null; body?: string | null }
  | { format: 'phone'; number: string }
  | { format: 'sms'; number: string; message?: string | null }
  | { format: 'whatsapp'; number: string; message?: string | null }
  | { format: 'geo'; lat: number; lon: number; query?: string | null }
  | { format: 'event'; event: QrCalendarEvent }
  | {
      format: 'pix';
      key: string;
      name: string;
      city: string;
      amount?: string | number | null;
      txid?: string | null;
      description?: string | null;
    }
  | {
      format: 'epc';
      bic?: string | null;
      name: string;
      iban: string;
      amount?: string | number | null;
      purpose?: string | null;
      reference?: string | null;
      text?: string | null;
    }
  | {
      format: 'crypto';
      scheme: 'bitcoin' | 'ethereum';
      address: string;
      amount?: string | number | null;
      label?: string | null;
    }
  | {
      format: 'app-store';
      ios?: string | null;
      android?: string | null;
      fallback: string;
    }
  | {
      format: 'gs1-digital-link';
      gtin: string;
      lot?: string | null;
      expiry?: string | null;
      serial?: string | null;
      domain: string;
    }
  | { format: 'raw'; data: number[] };

/** A contact for vCard and MeCard payloads. */
export interface QrContact {
  first_name: string;
  last_name: string;
  organization?: string | null;
  title?: string | null;
  phones: string[];
  emails: string[];
  urls: string[];
  addresses: string[];
  note?: string | null;
}

/** A calendar event for the `event` payload. */
export interface QrCalendarEvent {
  summary: string;
  start: string;
  end: string;
  utc: boolean;
  location?: string | null;
  description?: string | null;
}

/** An area in dots. */
export interface QrArea {
  widthDots: number;
  heightDots: number;
}

/** A logo overlay to reserve in a fitted symbol. */
export interface QrLogoSpec {
  widthUm: number;
  heightUm: number;
}

/** A QR fit request. */
export interface QrFitRequest {
  /** Available area in dots; includes the quiet zone in the footprint. */
  area: QrArea;
  /** Resolution: a single number or per-axis dots per inch. */
  dpi: number | { x: number; y: number };
  /** Requested ECC level. Default `m`; `l` gives the smallest symbol but may not scan reliably. */
  eccMin?: 'l' | 'm' | 'q' | 'h';
  /** Minimum module size in micrometres; default 400 (the floor). */
  minModuleUm?: number;
  /** Pin the symbol version (1-40). */
  version?: number;
  /** A logo to overlay; forces ECC Q or H. */
  logo?: QrLogoSpec;
  /** The structured payload, for field-aware fit suggestions. */
  structured?: QrPayload;
}

/** How to make a payload fit. */
export type QrSuggestion =
  | { kind: 'shorter-format'; format: string }
  | { kind: 'drop-fields'; fields: string[] }
  | { kind: 'larger-area'; minSideUm: number }
  | { kind: 'higher-dpi'; dpi: number };

/** A fitted QR symbol. */
export interface QrSymbol {
  /** Symbol version (1-40). */
  readonly version: number;
  /** Modules per side. */
  readonly size: number;
  /** Row-major module list (true = dark). */
  readonly modules: boolean[];
  /**
   * Render the symbol as an SVG string.
   * `modulePx` must be a positive finite number; `quiet` an integer 0..255.
   */
  toSvg(modulePx?: number, quiet?: number): string;
}

/** The outcome of a QR fit. */
export interface QrFitResult {
  /** Whether the payload fits. */
  readonly fits: boolean;
  /** `too-large` when it does not fit (a fit at level L is a fit, #75). */
  readonly reason: 'too-large' | null;
  /** Symbol version, when it fits. */
  readonly version: number | null;
  /** ECC level (`l`, `m`, `q` or `h`), when it fits. */
  readonly ecc: 'l' | 'm' | 'q' | 'h' | null;
  /** Module size in dots, when it fits. */
  readonly moduleDots: number | null;
  /** Module size in micrometres, when it fits. */
  readonly moduleUm: number | null;
  /** Symbol side including the quiet zone, micrometres, when it fits. */
  readonly sizeUm: number | null;
  /** The encoded symbol, when it fits. */
  readonly symbol: QrSymbol | null;
  /** Bytes over the version-40 capacity, when it is too large. */
  readonly bytesOver: number | null;
  /** How to make the payload fit. */
  readonly suggestions: QrSuggestion[];
}

/** Options for {@link qr.toSvg}. */
export interface QrToSvgOptions {
  /** Module size in pixels; default 4. */
  modulePx?: number;
  /** Quiet zone in modules; default 4. */
  quiet?: number;
}

/** The QR namespace: fitting and stand-alone SVG export. */
export interface QrNamespace {
  /** Fit a payload to an area; a payload that fits only at ECC L comes back at L. */
  fit(payload: QrPayload, request: QrFitRequest): QrFitResult;
  /** Render a fitted symbol as SVG (options are validated). */
  toSvg(symbol: QrSymbol, options?: QrToSvgOptions): string;
}

/** QR fitting and SVG export. */
export const qr: QrNamespace;

/** The binding version. */
export function version(): string;

/** Absolute path to the bundled CLI binary, or null when it is not installed. */
export function cliPath(): string | null;
