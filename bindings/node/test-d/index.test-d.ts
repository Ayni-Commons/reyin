import { expectAssignable, expectError, expectType } from 'tsd';

import {
  Job,
  Manager,
  Printer,
  ReyinError,
  qr,
  renderPreview,
  version,
  type Capabilities,
  type DocumentInput,
  type ErrorCode,
  type JobInfo,
  type JobOrigin,
  type JobState,
  type LabelDocument,
  type ManagerOptions,
  type MediaProfile,
  type NodeErrorCode,
  type PauseReason,
  type PreviewOptions,
  type PrinterInfo,
  type PrinterStatus,
  type QrFitRequest,
  type QrFitResult,
  type QrPayload,
  type QrSuggestion,
  type QrSymbol,
  type ReyinEvent,
  type PrintOptions,
} from '..';

// Handles are created by the library, never with a public constructor. tsd does
// not support TS2673 in expectError, so @ts-expect-error asserts the private
// constructor; if it ever became public, the unused directive would fail tsc.
// @ts-expect-error -- private constructor
new Manager();
// @ts-expect-error -- private constructor
new Printer();
// @ts-expect-error -- private constructor
new Job();

// Version and manager lifecycle.
expectType<string>(version());
const managerOptions: ManagerOptions = { dataDir: '/tmp/reyin-node' };
expectType<Promise<Manager>>(Manager.create(managerOptions));
expectType<Promise<Manager>>(
  Manager.create({ dataDir: '/tmp/reyin-node', transports: ['usb', 'tcp'] }),
);
expectError(Manager.create({}));
expectError(Manager.create({ dataDir: '/tmp/x', transports: ['serial'] }));

declare const manager: Manager;
expectType<Promise<PrinterInfo[]>>(manager.discover());
expectType<Promise<PrinterInfo[]>>(manager.discover({ timeoutMs: 500 }));
expectError(manager.discover(500));
expectType<AsyncIterable<ReyinEvent>>(manager.events());
expectType<Promise<void>>(manager.close());
expectType<Promise<void>>(manager[Symbol.asyncDispose]());
expectError(manager.printer(1));

// Printer handles.
declare const printer: Printer;
expectType<string>(printer.id);
expectType<PrinterInfo>(printer.info);
expectType<Capabilities>(printer.capabilities());
expectType<Promise<PrinterStatus>>(printer.status());
expectType<Promise<Job>>(printer.submit({ path: '/tmp/label.png' }));
expectType<Promise<Job>>(
  printer.submit(
    { bytes: Buffer.alloc(0), format: 'png' },
    { copies: 2, mediaSize: { width: 50000, length: 30000 } },
  ),
);
declare const label: LabelDocument;
expectType<Promise<Job>>(printer.submit({ label, data: [{ name: 'Reyin' }] }));
expectError(printer.submit({ bytes: Buffer.alloc(0) }));
expectError(printer.submit({ path: 'x' }, { label_mode: 'tear-off' }));

// Job handles.
declare const job: Job;
expectType<string>(job.id);
expectType<Promise<JobInfo>>(job.info());
expectType<Promise<JobInfo>>(job.wait());
expectType<Promise<void>>(job.cancel());
expectType<AsyncIterable<ReyinEvent>>(job.events());

// Document input shapes.
expectAssignable<DocumentInput>({ path: '/tmp/x.png' });
expectAssignable<DocumentInput>({ bytes: Buffer.alloc(0), format: { raw: 'zpl' } });
expectAssignable<DocumentInput>({ label });

// Print option field names are camelCase.
const printOptions: PrintOptions = {
  labelMode: 'tear-off',
  darknessPct: 65,
  mediaTracking: 'gap',
  mediaSize: { width: 50000, length: 30000 },
  dither: 'ordered',
  scaling: 'auto',
  orientation: 90,
};
expectType<PrintOptions>(printOptions);
expectError<PrintOptions>({ labelMode: 'tear-off', unknownOption: 1 });

// Event union narrowing.
declare const event: ReyinEvent;
expectAssignable<string>(event.type);
if (event.type === 'job-progress') {
  expectType<number>(event.sent);
  expectType<number | null>(event.total);
}
if (event.type === 'job-paused') {
  expectType<PauseReason>(event.reason);
}
if (event.type === 'job-failed') {
  expectType<ErrorCode>(event.error);
}
if (event.type === 'printer-status') {
  expectType<PrinterStatus>(event.status);
}

// Job snapshot narrowing.
declare const info: JobInfo;
expectType<JobState>(info.state);
expectType<PauseReason | null>(info.pauseReason);
expectType<JobOrigin>(info.origin);
if (info.pauseReason && info.pauseReason.kind === 'needs-user') {
  expectType<number>(info.pauseReason.doubtfulFrom);
}
if (info.origin.kind === 'ipp') {
  expectType<number>(info.origin.jobId);
}

// Errors.
expectAssignable<ReyinError>(new ReyinError('E_CLOSED', 'closed', false));
declare const unknownError: unknown;
if (unknownError instanceof ReyinError) {
  expectType<NodeErrorCode>(unknownError.code);
  expectType<boolean>(unknownError.retryable);
}

// QR fitting.
const payload: QrPayload = { format: 'url', url: 'https://example.com' };
const request: QrFitRequest = {
  area: { widthDots: 300, heightDots: 300 },
  dpi: 203,
  eccMin: 'm',
};
const fit: QrFitResult = qr.fit(payload, request);
expectType<boolean>(fit.fits);
expectType<QrSuggestion[]>(fit.suggestions);
expectType<QrSymbol | null>(fit.symbol);
if (fit.symbol) {
  expectType<string>(qr.toSvg(fit.symbol));
  expectType<string>(qr.toSvg(fit.symbol, { modulePx: 4, quiet: 4 }));
}
expectError(qr.fit({ format: 'url' }, request));

// Preview.
declare const media: MediaProfile;
expectType<Promise<Buffer>>(renderPreview(label, media));
expectType<Promise<Buffer>>(
  renderPreview(label, media, { dpi: 203, scale: 2, guides: true }),
);
const previewOptions: PreviewOptions = {
  showUnprintable: true,
  feedRotation: 90,
  dpi: 300,
};
expectType<PreviewOptions>(previewOptions);
expectError(renderPreview(label, media, { unknownOption: 1 }));
