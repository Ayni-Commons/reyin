import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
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

Map<String, dynamic> mediaJson() => {
      'schemaVersion': 1,
      'id': 'media',
      'name': 'test media',
      'kind': 'die-cut',
      'size': <String, dynamic>{'width': 50000, 'length': 30000},
      'labelsAcross': 1,
      'columnGap': 0,
      'cornerRadius': 0,
      'margins': <String, dynamic>{
        'top': 0,
        'right': 0,
        'bottom': 0,
        'left': 0
      },
      'dpi': 'use-printer',
      'options': <String, dynamic>{},
    };

LabelDocument simpleLabel({QrPayload? qr}) => LabelDocument.fromJson({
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
          'frame': {'x': 5000, 'y': 2000, 'w': 40000, 'h': 8000},
          'text': 'Hello, label',
        },
        if (qr != null)
          {
            'id': 'qr',
            'type': 'qr',
            // 16 mm: the 0.4 mm module floor needs at least 116 dots (a
            // 21-module symbol plus its quiet zone) at 203 dpi.
            'frame': {'x': 5000, 'y': 11000, 'w': 16000, 'h': 16000},
            'payload': qr,
            'minModuleUm': 400,
          },
      ],
      'meta': {
        'created': '2026-01-01T00:00:00Z',
        'modified': '2026-01-01T00:00:00Z',
      },
    });

Future<JobInfo> awaitTerminal(Job job) async {
  for (var attempt = 0; attempt < 120; attempt++) {
    final info = await job.info();
    if (info.state.isTerminal) return info;
    await Future<void>.delayed(const Duration(milliseconds: 100));
  }
  throw StateError('job did not finish');
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('simulator exercises the full real API', () async {
    final png = File(Directory.current.path +
        '/../../../tests/fixtures/inputs/gradient_400x300.png');
    expect(png.existsSync(), isTrue, reason: 'PNG fixture at ' + png.path);

    final dir = Directory.systemTemp.createTempSync('reyin-dart-');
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
      expect(printer.capabilities.resolutions, isNotEmpty);
      expect(printer.info.id, printers.first.id);
      final status = await printer.status();
      expect(status.state, isNotNull);

      // Settings and media surface (media first: the engine validates against it).
      final media = MediaProfile.fromJson(mediaJson());
      await printer.setMedia(const RollMain(), media);
      expect(printer.activeMedia(const RollMain()), isNotNull);
      await printer.applySettings(const PrintOptions(darknessPct: 60));
      await printer.identify();
      expect(await printer.calibrate(), anyOf(isNull, isA<double>()));
      expect(printer.activeMedia(const RollAuto()), isNull);

      // Job surface plus the mapped event stream.
      final events = <ReyinEvent>[];
      final subscription = reyin.events.listen(events.add);
      final job = await printer.submit(
        Document.bytes(DocumentFormat.png, await png.readAsBytes()),
        const PrintOptions(mediaSize: MediaSize(width: 50000, length: 40000)),
        title: 'dart smoke',
      );
      expect(job.id, isNotEmpty);
      expect(job.printerId, printer.info.id);
      final info = await awaitTerminal(job);
      expect(info.state, JobState.completed);
      await Future<void>.delayed(const Duration(milliseconds: 200));
      await subscription.cancel();
      expect(events.whereType<JobCompletedEvent>(), isNotEmpty);
      expect(events.whereType<JobQueuedEvent>(), isNotEmpty);
      expect((await job.info()).state, JobState.completed);

      final jobs = await reyin.jobs(const JobFilter(limit: 10));
      expect(jobs, isNotEmpty);
      final resolved = await reyin.job(job.id);
      expect(resolved.id, job.id);

      // Templates.
      final builtins = reyin.templates.builtins();
      expect(builtins, isNotEmpty);
      expect(builtins.first.category, isNotEmpty);
      final template = reyin.templates.builtin(builtins.first.id);
      expect(reyin.templates.check(template), isA<List<TemplateIssue>>());
      final form = reyin.templates.form(template);
      expect(form.fields, isNotNull);
      final outcome = await reyin.templates.resolve(template, const []);
      expect(outcome.labels, isA<List<LabelDocument>>());
      final table = await reyin.templates.importTable(
        Uint8List.fromList(utf8.encode('name,address\nAda,12 Way\n')),
        fileName: 'people.csv',
      );
      expect(table.headers, ['name', 'address']);
      expect(table.rows.single.first, 'Ada');

      // QR surface.
      const payload = TextPayload('https://example.com/labels');
      expect(reyin.qr.validate(payload), isEmpty);
      final parsed = reyin.qr.parse('https://example.com/labels');
      expect(parsed, isA<UrlPayload>());
      final fit = reyin.qr.fit(FitRequest(
        payload: payload.encode(),
        areaWidthDots: 400,
        areaHeightDots: 400,
        dpi: 203,
      ));
      expect(fit, isA<QrFits>());
      expect((fit as QrFits).symbol.size, greaterThan(0));
      expect(reyin.qr.toSvg(payload, Ecc.m), startsWith('<svg'));
      final pngBytes = reyin.qr.toPng(payload, Ecc.m, dpi: 300, moduleMm: 1);
      expect(pngBytes.take(4), [0x89, 0x50, 0x4E, 0x47]);

      // Renderer.
      final preview = await reyin.renderer.layoutPreview(
        simpleLabel(),
        MediaProfile.fromJson(mediaJson()),
      );
      expect(preview.widthDots, greaterThan(0));
      expect(preview.heightDots, greaterThan(0));
      expect(preview.raster, isNotEmpty);
      expect(preview.elementBoxes.where((box) => box.elementId == 'title'),
          isNotEmpty);

      // QR verification on a rendered label.
      final qrLabel = simpleLabel(qr: const TextPayload('hello'));
      final verify = await reyin.qr.verify(
        qrLabel,
        'qr',
        MediaProfile.fromJson(mediaJson()),
      );
      expect(verify.ok, isTrue, reason: verify.failures.join('; '));

      // IPP server (no shared queues on the desktop simulator path).
      final server = await reyin.startIppServer(
        const IppConfig(port: 0, bindAddress: '127.0.0.1'),
      );
      expect(server.queues, isNotEmpty);
      final queue = server.queues.first;
      expect(queue.resourcePath, startsWith('/printers/'));
      expect(queue.shared, isFalse);
      await server.setShared(queue.printerId, true);
      expect(server.queues.first.shared, isTrue);
      await server.setShared(queue.printerId, false);
      expect(server.queues.first.shared, isFalse);
      await server.stop();
      expect(server.queues, isEmpty);

      // Sync surface without a workspace.
      expect(reyin.sync, isNotNull);
      expect(reyin.sync!.verificationCode, isNull);
      expect(() => reyin.sync!.items(), throwsA(isA<ReyinException>()));
      expect(() => reyin.sync!.pendingJoins, throwsA(isA<ReyinException>()));

      // H1: dispose right after a completed call must not race the callback.
      for (var attempt = 0; attempt < 10; attempt++) {
        final raceDir = Directory.systemTemp.createTempSync('reyin-race-');
        final other = await Reyin.init(
          dataDir: raceDir.path,
          keyStore: _EphemeralKeyStore(),
          config: const ReyinConfig(simulator: true),
        );
        final pending = other.discover();
        await other.dispose();
        await pending;
        raceDir.deleteSync(recursive: true);
      }
    } finally {
      await reyin.dispose();
      dir.deleteSync(recursive: true);
    }
  });
}
