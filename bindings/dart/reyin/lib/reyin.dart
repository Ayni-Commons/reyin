/// Reyin Dart/Flutter API.
///
/// The full editor contract over the native Reyin engine: printers, jobs, events,
/// the exact label preview, templates, QR payloads and exports, the in-app IPP
/// server and encrypted workspace sync. Data classes for the file formats come from
/// reyin_types; the API data classes mirror the cross-repository editor contract
/// (reyin_fake @ 3c22104).
///
/// Example:
///
///     final reyin = await Reyin.init(dataDir: dir, keyStore: myKeyStore);
///     final printers = await reyin.discover();
///     final printer = await reyin.printer(printers.first.id);
///     final job = await printer.submit(
///       Document.bytes(DocumentFormat.png, pngBytes),
///       const PrintOptions(),
///     );
///     final info = await job.info();
///     await reyin.dispose();
library;

export 'package:reyin_types/reyin_types.dart';

export 'src/api/config.dart';
export 'src/api/documents.dart';
export 'src/api/errors.dart';
export 'src/api/ipp.dart';
export 'src/api/jobs.dart';
export 'src/api/printer.dart';
export 'src/api/preview.dart';
export 'src/api/qr_fit.dart';
export 'src/api/qr_payload.dart';
export 'src/api/sync.dart';
export 'src/api/templates.dart';
export 'src/impl_reyin.dart' show Job, Printer, Reyin;
export 'src/impl_services.dart' show Qr, Renderer, Templates;
