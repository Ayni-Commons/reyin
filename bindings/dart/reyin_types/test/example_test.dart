import 'dart:convert';

import 'package:reyin_types/reyin_types.dart';
import 'package:test/test.dart';

/// Mirrors the example in `lib/reyin_types.dart` so it cannot rot.
void main() {
  test('crate-level example', () {
    const jsonString = '''
      {
        "schemaVersion": 1,
        "id": "01JABCDEFGHJKMNPQRSTVWXYZ0",
        "name": "demo",
        "media": {
          "size": {"width": 50000},
          "kind": "continuous",
          "dpi": "use-printer"
        },
        "meta": {
          "created": "2026-10-31T12:00:00Z",
          "modified": "2026-10-31T12:00:00Z"
        }
      }
    ''';
    final doc = LabelDocument.fromJson(
      jsonDecode(jsonString) as Map<String, dynamic>,
    );
    final roundTripped = LabelDocument.fromJson(doc.toJson());
    expect(roundTripped.media.size.width, 50000);
    expect(roundTripped.media.dpi, isA<DpiChoiceUsePrinter>());
  });
}
