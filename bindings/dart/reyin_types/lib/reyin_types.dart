/// Data classes for the Reyin file formats.
///
/// Generated from the JSON Schemas in `schemas/`; see `tool/generate.dart`
/// in this package and the format rules in
/// `docs/standards/reyin-file-formats.md`.
///
/// ```dart
/// import 'dart:convert';
/// import 'package:reyin_types/reyin_types.dart';
///
/// void main() {
///   const jsonString = '''
///     {
///       "schemaVersion": 1,
///       "id": "01JABCDEFGHJKMNPQRSTVWXYZ0",
///       "name": "demo",
///       "media": {
///         "size": {"width": 50000},
///         "kind": "continuous",
///         "dpi": "use-printer"
///       },
///       "meta": {
///         "created": "2026-10-31T12:00:00Z",
///         "modified": "2026-10-31T12:00:00Z"
///       }
///     }
///   ''';
///   final doc = LabelDocument.fromJson(
///     jsonDecode(jsonString) as Map<String, dynamic>,
///   );
///   final roundTripped = LabelDocument.fromJson(doc.toJson());
///   assert(roundTripped.media.size.width == 50000);
/// }
/// ```
library;

export 'src/generated/types.dart';
