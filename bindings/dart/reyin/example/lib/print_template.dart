// Print a template with data-merge records on the in-process simulator: one label per record.
// Run it with `flutter test test/example_print_template_test.dart` (see the package README).
import 'dart:io';
import 'dart:typed_data';

import 'package:reyin/reyin.dart';

/// A key store that keeps secrets in memory only; a real app uses the platform keychain.
/// This is the minimum a real app replaces: keep it in the platform keychain, not in memory.
class MemoryKeyStore implements KeyStore {
  final Map<String, Uint8List> _slots = <String, Uint8List>{};

  @override
  Future<Uint8List?> load(String name) async => _slots[name];

  @override
  Future<void> store(String name, Uint8List secret) async => _slots[name] = secret;

  @override
  Future<void> delete(String name) async => _slots.remove(name);
}

/// A template with one variable, `name`, used in its text element.
LabelDocument helloTemplate() => LabelDocument.fromJson({
      'schemaVersion': 1,
      'id': '01JABCDEFGHJKMNPQRSTVWXYZ0',
      'name': 'Hello',
      'media': {
        'size': <String, dynamic>{'width': 50000, 'length': 30000},
        'kind': 'die-cut',
        'dpi': 'use-printer',
      },
      'variables': [
        {
          'key': 'name',
          'kind': {'type': 'text', 'maxLen': 40},
          'label': 'Name',
          'required': false,
          'default': 'world',
        },
      ],
      'elements': [
        {
          'id': 'greeting',
          'type': 'text',
          'frame': {'x': 5000, 'y': 5000, 'w': 40000, 'h': 10000},
          'text': 'Hello, {{name}}!',
        },
      ],
      'meta': {
        'created': '2026-01-01T00:00:00Z',
        'modified': '2026-01-01T00:00:00Z',
      },
    });

/// Prints [helloTemplate] with two records on the simulator and returns the finished job.
Future<JobInfo> printTemplate() async {
  final dir = Directory.systemTemp.createTempSync('reyin-dart-example-');
  final reyin = await Reyin.init(
    dataDir: dir.path,
    keyStore: MemoryKeyStore(),
    config: const ReyinConfig(simulator: true),
  );
  try {
    final printers = await reyin.discover();
    final printer = await reyin.printer(printers.first.id);
    final job = await printer.submit(
      Document.label(helloTemplate(), records: [
        {'name': 'Ada'},
        {'name': 'Grace'},
      ]),
      const PrintOptions(),
    );
    for (var attempt = 0; attempt < 120; attempt++) {
      final info = await job.info();
      if (info.state.isTerminal) return info;
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    throw StateError('the job did not finish');
  } finally {
    await reyin.dispose();
    dir.deleteSync(recursive: true);
  }
}
