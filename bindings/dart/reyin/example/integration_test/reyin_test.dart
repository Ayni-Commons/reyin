import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:reyin/reyin.dart';

class _KeyVault {
  final Map<String, Uint8List> _slots = <String, Uint8List>{};

  Uint8List? read(String name) {
    final stored = _slots[name];
    if (stored == null) return null;
    return Uint8List.fromList(stored);
  }

  void write(String name, Uint8List value) {
    _slots[name] = Uint8List.fromList(value);
  }

  void erase(String name) {
    _slots.remove(name);
  }
}

class _EphemeralKeyStore implements KeyStore {
  final _KeyVault _vault = _KeyVault();

  @override
  Future<Uint8List?> load(String name) async => _vault.read(name);

  @override
  Future<void> store(String name, Uint8List secret) async {
    _vault.write(name, secret);
  }

  @override
  Future<void> delete(String name) async {
    _vault.erase(name);
  }
}

/// A directory the app may write: the sandbox container on macOS, the temp dir
/// elsewhere.
Directory _writableDataDir() {
  if (Platform.isMacOS) {
    final home = Platform.environment['HOME'];
    if (home != null && home.isNotEmpty) {
      final directory = Directory(
        '$home${Platform.pathSeparator}Library'
        '${Platform.pathSeparator}Application Support'
        '${Platform.pathSeparator}reyin-integration',
      );
      directory.createSync(recursive: true);
      return directory;
    }
  }
  return Directory.systemTemp.createTempSync('reyin-flutter-');
}

Map<String, dynamic> _mediaJson() => {
  'schemaVersion': 1,
  'id': 'media',
  'name': 'test media',
  'kind': 'die-cut',
  'size': <String, dynamic>{'width': 50000, 'length': 30000},
  'labelsAcross': 1,
  'columnGap': 0,
  'cornerRadius': 0,
  'margins': <String, dynamic>{'top': 0, 'right': 0, 'bottom': 0, 'left': 0},
  'dpi': 'use-printer',
  'options': <String, dynamic>{},
};

LabelDocument _simpleLabel() => LabelDocument.fromJson({
  'schemaVersion': 1,
  'id': '01JABCDEFGHJKMNPQRSTVWXYZ0',
  'name': 'preview',
  'media': {
    'size': <String, dynamic>{'width': 50000, 'length': 30000},
    'kind': 'die-cut',
    'dpi': 'use-printer',
  },
  'elements': [
    {
      'id': 'title',
      'type': 'text',
      'frame': {'x': 5000, 'y': 5000, 'w': 40000, 'h': 10000},
      'text': 'Hello, label',
    },
  ],
  'meta': {
    'created': '2026-01-01T00:00:00Z',
    'modified': '2026-01-01T00:00:00Z',
  },
});

Future<JobInfo> _awaitTerminal(Job job) async {
  for (var attempt = 0; attempt < 120; attempt++) {
    final info = await job.info();
    if (info.state.isTerminal) return info;
    await Future<void>.delayed(const Duration(milliseconds: 100));
  }
  throw StateError('job did not finish');
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('the real API prints on the simulator', (tester) async {
    final data = await rootBundle.load('assets/label.png');
    final dir = _writableDataDir();
    final png = File('${dir.path}${Platform.pathSeparator}label.png');
    await png.writeAsBytes(data.buffer.asUint8List());
    final reyin = await Reyin.init(
      dataDir: dir.path,
      keyStore: _EphemeralKeyStore(),
      config: const ReyinConfig(simulator: true),
    );
    try {
      final printers = await reyin.discover();
      expect(printers, isNotEmpty);
      final printer = await reyin.printer(printers.first.id);
      expect(printer.capabilities.maxWidthDots, greaterThan(0));

      final job = await printer.submit(
        Document.bytes(DocumentFormat.png, await png.readAsBytes()),
        const PrintOptions(mediaSize: MediaSize(width: 50000, length: 40000)),
      );
      final info = await _awaitTerminal(job);
      expect(info.state, JobState.completed);

      final builtins = reyin.templates.builtins();
      expect(builtins, isNotEmpty);
      expect(
        reyin.templates.check(reyin.templates.builtin(builtins.first.id)),
        isA<List<TemplateIssue>>(),
      );
      expect(
        reyin.qr.toSvg(const TextPayload('hello'), Ecc.m),
        startsWith('<svg'),
      );

      final preview = await reyin.renderer.layoutPreview(
        _simpleLabel(),
        MediaProfile.fromJson(_mediaJson()),
      );
      expect(preview.raster, isNotEmpty);

      final server = await reyin.startIppServer(
        const IppConfig(port: 0, bindAddress: '127.0.0.1'),
      );
      expect(server.queues, isNotEmpty);
      await server.setShared(server.queues.first.printerId, false);
      await server.stop();
    } finally {
      await reyin.dispose();
      if (!Platform.isMacOS) dir.deleteSync(recursive: true);
    }
  });
}
