import 'dart:convert';
import 'dart:io';

import 'package:reyin_types/reyin_types.dart';
import 'package:test/test.dart';

Map<String, dynamic> _loadSample(String name) =>
    jsonDecode(File('test/samples/$name').readAsStringSync())
        as Map<String, dynamic>;

/// Decode → encode → decode → encode must be a fixed point.
void expectRoundTrip(
  Map<String, dynamic> sample,
  Object Function(Map<String, dynamic>) fromJson,
  Map<String, dynamic> Function(Object) toJson,
) {
  final once = fromJson(sample);
  final encoded1 = toJson(once);
  final twice = fromJson(encoded1);
  final encoded2 = toJson(twice);
  expect(encoded2, encoded1);
}

void main() {
  group('LabelDocument', () {
    final sample = _loadSample('label_document.json');

    test('QR error correction L follows the schema wire value', () {
      final raw = Map<String, dynamic>.from(
        (sample['elements'] as List)[2] as Map,
      );
      raw['ecc'] = 'L';
      final qr = QrElement.fromJson(raw);
      expect(qr.ecc, Ecc.l);
      expect(qr.toJson()['ecc'], 'L');
    });

    test('round-trips a document using every element type', () {
      expectRoundTrip(
        sample,
        LabelDocument.fromJson,
        (o) => (o as LabelDocument).toJson(),
      );
    });

    test('parses elements into their variant classes', () {
      final doc = LabelDocument.fromJson(sample);
      expect(doc.elements, hasLength(14));
      expect(doc.elements[0], isA<TextElement>());
      expect(doc.elements[1], isA<BarcodeElement>());
      expect(doc.elements[2], isA<QrElement>());
      expect(doc.elements[3], isA<Matrix2dElement>());
      expect(doc.elements[4], isA<ImageElement>());
      expect(doc.elements[5], isA<LineElement>());
      expect(doc.elements[6], isA<RectElement>());
      expect(doc.elements[7], isA<EllipseElement>());
      expect(doc.elements[8], isA<DateElement>());
      expect(doc.elements[9], isA<CounterElement>());
      expect(doc.elements[10], isA<TableElement>());
      expect(doc.elements[11], isA<GroupElement>());
      expect(doc.elements[12], isA<RawElement>());
      expect(doc.elements[13], isA<RawElement>());

      final barcode = doc.elements[1] as BarcodeElement;
      expect(barcode.symbology, Symbology1d.gs1_128);
      expect(barcode.moduleUm, 330);

      final qr = doc.elements[2] as QrElement;
      expect(qr.ecc, Ecc.h);
      expect(qr.version, 4);
      expect(qr.rotation, Rotation.r90);

      final image = doc.elements[4] as ImageElement;
      expect(image.dither, isA<DitherThreshold>());
      expect((image.dither! as DitherThreshold).threshold.level, 128);
    });

    test('parses variables into their kind classes', () {
      final doc = LabelDocument.fromJson(sample);
      expect(doc.variables, hasLength(11));
      expect(doc.variables[0].kind, isA<VariableKindText>());
      expect((doc.variables[0].kind as VariableKindText).maxLen, 80);
      expect(doc.variables[4].kind, isA<VariableKindCounter>());
      expect((doc.variables[4].kind as VariableKindCounter).pad, 6);
      expect(doc.variables[5].kind, isA<VariableKindChoice>());
      expect(doc.variables[8].kind, isA<VariableKindSecret>());
      expect((doc.variables[8].kind as VariableKindSecret).multiline, isFalse);
      expect((doc.variables[9].kind as VariableKindSecret).multiline, isTrue);
      expect(doc.variables[10].kind, isA<VariableKindQr>());
      expect(doc.variables[0].isRequired, isTrue);
      expect(doc.variables[1].defaultValue, 'Handle with care');
    });

    test('keeps the secret multiline attribute and omits its default', () {
      final doc = LabelDocument.fromJson(sample);
      final vars = doc.toJson()['variables'] as List;
      expect((vars[8] as Map)['kind'], {'type': 'secret'});
      expect((vars[9] as Map)['kind'], {'type': 'secret', 'multiline': true});
    });

    test('round-trips variables nested per the serde contract', () {
      final doc = LabelDocument.fromJson(sample);
      final json = doc.toJson();
      final variable = (json['variables'] as List).first as Map;
      // Kind fields nest under `kind`, matching reyin-model's named `kind`
      // field (`{"key": …, "kind": {"type": …}, …}` on the wire).
      expect(variable['kind'], {'type': 'text', 'maxLen': 80});
      expect(variable.containsKey('kind'), isTrue);
      expect(variable.containsKey('type'), isFalse);
      expect(variable.containsKey('maxLen'), isFalse);
    });

    test('parses length mode, repeat and print defaults', () {
      final doc = LabelDocument.fromJson(sample);
      expect(doc.lengthMode, isA<LengthModeAuto>());
      expect((doc.lengthMode as LengthModeAuto).min, 50000);
      expect(doc.repeat!.across, 2);
      expect(doc.printDefaults.darknessPct, 65);
      expect(doc.printDefaults.roll, isA<RollIndex>());
      expect((doc.printDefaults.roll! as RollIndex).index, 1);
      expect(doc.printDefaults.dither, isA<DitherOrdered>());
      expect(doc.orientation, Rotation.r90);
    });

    test('group children decode recursively', () {
      final doc = LabelDocument.fromJson(sample);
      final group = doc.elements[11] as GroupElement;
      expect(group.children, hasLength(1));
      expect(group.children.single, isA<TextElement>());
    });

    test('table rows decode to typed cells that keep their style', () {
      final doc = LabelDocument.fromJson(sample);
      final table = doc.elements[10] as TableElement;
      expect(table.rows, hasLength(1));
      final header = table.rows.single;
      expect(header, hasLength(2));
      expect(header.first, isA<TableCell>());

      final title = header[0];
      expect(title.text, 'Widget');
      expect(title.style, isNotNull);
      expect(title.style.weight, 700);
      expect(title.style.sizePt, 10.0);
      expect(title.style.align, HAlign.left);
      expect(title.valign, VAlign.top);
      expect(title.fit, TextFit.wrap);
      expect(title.invert, isFalse);

      final price = header[1];
      expect(price.text, '{{price}}');
      expect(price.valign, VAlign.middle);
      expect(price.fit, TextFit.shrink);
      expect(price.invert, isTrue);

      // Encode → decode keeps the typed cell fields intact.
      final again = LabelDocument.fromJson(doc.toJson());
      final againTitle = (again.elements[10] as TableElement).rows.single[0];
      expect(againTitle.text, 'Widget');
      expect(againTitle.style.weight, 700);
      expect(againTitle.valign, VAlign.top);
      final encodedTitle = againTitle.toJson();
      expect(encodedTitle['style']['weight'], 700);
    });

    test('raw passthrough keeps scalar and named languages', () {
      final doc = LabelDocument.fromJson(sample);
      final zpl = doc.elements[12] as RawElement;
      expect(zpl.language, isA<LanguageZpl>());
      final named = doc.elements[13] as RawElement;
      expect(named.language, isA<LanguageOther>());
      expect((named.language as LanguageOther).other, 'star-prnt');
      final other = RawElement.fromJson(<String, dynamic>{
        'type': 'raw-passthrough',
        'id': 'x',
        'frame': {'x': 0, 'y': 0, 'w': 0, 'h': 0},
        'language': {'other': 'star-prnt'},
        'data': 'd',
      });
      expect(other.language, isA<LanguageOther>());
      expect((other.language as LanguageOther).other, 'star-prnt');
      expect(other.toJson()['language'], {'other': 'star-prnt'});
    });

    test('unknown element type throws', () {
      final bad = jsonDecode(jsonEncode(sample)) as Map<String, dynamic>;
      (bad['elements'] as List).add(<String, dynamic>{
        'type': 'hologram',
        'id': 'bad',
        'frame': {'x': 0, 'y': 0, 'w': 0, 'h': 0},
      });
      expect(() => LabelDocument.fromJson(bad), throwsFormatException);
    });

    test('document with only required fields gets serde defaults', () {
      final doc = LabelDocument.fromJson(<String, dynamic>{
        'schemaVersion': 1,
        'id': '01J8PK2R0V0A1B2C3D4E5FGH6J',
        'name': 'minimal',
        'media': <String, dynamic>{
          'size': <String, dynamic>{'width': 50000},
          'kind': 'continuous',
          'dpi': 'use-printer',
        },
        'meta': <String, dynamic>{
          'created': '2026-10-31T12:00:00Z',
          'modified': '2026-10-31T12:00:00Z',
        },
      });
      expect(doc.elements, isEmpty);
      expect(doc.variables, isEmpty);
      expect(doc.orientation, Rotation.r0);
      expect(doc.margins.top, 0);
      expect(doc.lengthMode, isA<LengthModeFixed>());
      expect(doc.meta.tags, isEmpty);
      expect(doc.meta.template, isFalse);
      // Defaults are written back out (serde never skips them).
      final json = doc.toJson();
      expect(json['orientation'], 0);
      expect(json['lengthMode'], {'mode': 'fixed'});
      expect(json['margins'], {'top': 0, 'right': 0, 'bottom': 0, 'left': 0});
    });
  });

  group('MediaProfile', () {
    final sample = _loadSample('media_profile.json');

    test('round-trips', () {
      expectRoundTrip(
        sample,
        MediaProfile.fromJson,
        (o) => (o as MediaProfile).toJson(),
      );
    });

    test('parses dpi choice and options', () {
      final profile = MediaProfile.fromJson(sample);
      expect(profile.dpi, isA<DpiChoiceUsePrinter>());
      expect(profile.options.darknessPct, 50);
      expect(profile.options.roll, isA<RollMain>());
      expect(profile.options.dither, isA<DitherFloydSteinberg>());
      expect(profile.size.length, isNull);
      expect(profile.gapOrMark, isNull);
    });
  });

  group('DeviceProfile', () {
    final sample = _loadSample('device_profile.toml.json');

    test('USB identity strings and weak evidence survive serialization', () {
      final rule = UsbMatch.fromJson({
        'vid': 0x0416,
        'pid': 0x5011,
        'product': '(?i)label',
        'manufacturer': r'^Example$',
        'weak': true,
      });
      expect(rule.product, '(?i)label');
      expect(rule.manufacturer, r'^Example$');
      expect(rule.weak, isTrue);
      final restored = UsbMatch.fromJson(rule.toJson());
      expect(restored.product, rule.product);
      expect(restored.manufacturer, rule.manufacturer);
      expect(restored.weak, isTrue);
      final legacy = UsbMatch.fromJson({'vid': 1, 'pid': 2});
      expect(legacy.product, isNull);
      expect(legacy.manufacturer, isNull);
      expect(legacy.weak, isFalse);
      expect(legacy.toJson().containsKey('product'), isFalse);
      expect(legacy.toJson().containsKey('manufacturer'), isFalse);
      final productOnly = UsbMatch(vid: 1, pid: 2, product: 'label').toJson();
      expect(productOnly['product'], 'label');
      expect(productOnly.containsKey('manufacturer'), isFalse);
      final manufacturerOnly = UsbMatch(
        vid: 1,
        pid: 2,
        manufacturer: 'brand',
      ).toJson();
      expect(manufacturerOnly['manufacturer'], 'brand');
      expect(manufacturerOnly.containsKey('product'), isFalse);
    });

    test('Bluetooth choice hints default and round-trip independently', () {
      expect(MatchRules.fromJson({}).btNameHint, isEmpty);
      const hint = r'(?i)^BlueTooth Printer$';
      final rules = MatchRules.fromJson({
        'bt_name_hint': [hint],
      });
      expect(rules.btNameHint, [hint]);
      expect(rules.btName, isEmpty);
      expect(rules.bleService, isEmpty);
      expect(MatchRules.fromJson(rules.toJson()).btNameHint, [hint]);
    });

    test('round-trips with snake_case keys', () {
      expectRoundTrip(
        sample,
        DeviceProfile.fromJson,
        (o) => (o as DeviceProfile).toJson(),
      );
    });

    test('parses match rules, features and ranges', () {
      final profile = DeviceProfile.fromJson(sample);
      expect(profile.match.usb.single.vid, 2652);
      expect(profile.features, contains(Feature.cutter));
      expect(profile.features, contains(Feature.ribbon));
      expect(profile.ranges.darkness.nativeMax, 30);
      expect(profile.ranges.speedIpsX10.max, 60);
      expect(profile.media.minLengthMm, 6.35);
      expect(profile.labelModes.first, LabelMode.peel_off);
      expect(profile.rolls, [isA<RollMain>(), isA<RollAuto>()]);
    });

    test('wire keys stay snake_case', () {
      final profile = DeviceProfile.fromJson(sample);
      final json = profile.toJson();
      expect(json.containsKey('schema_version'), isTrue);
      expect(json.containsKey('driver_options'), isTrue);
      expect((json['media'] as Map).containsKey('min_length_mm'), isTrue);
      expect(
        ((json['ranges'] as Map)['darkness'] as Map).containsKey('native_max'),
        isTrue,
      );
    });

    test('missing defaulted sections fall back to serde defaults', () {
      final minimal = <String, dynamic>{
        'schema_version': 1,
        'id': 'generic-zpl',
        'vendor': 'Generic',
        'model': 'Any',
        'driver': 'zpl',
        'media': <String, dynamic>{
          'resolutions': [
            {'x': 203, 'y': 203},
          ],
          'max_width_dots': 832,
          'min_length_mm': 6.0,
          'max_length_mm': 1000.0,
        },
        'ranges': <String, dynamic>{
          'darkness': {
            'min': 0,
            'max': 100,
            'default': 50,
            'native_min': 0,
            'native_max': 30,
          },
          'speed_ips_x10': {'min': 20, 'max': 60, 'default': 20},
        },
      };
      final profile = DeviceProfile.fromJson(minimal);
      expect(profile.match.usb, isEmpty);
      expect(profile.features, isEmpty);
      expect(profile.rolls, isEmpty);
      expect(profile.transport.tcp, isNull);
      expect(profile.quirks.invertedBitmap, isFalse);
      final json = profile.toJson();
      expect(json['driver_options'], <String, dynamic>{});
      expect(json['quirks'], <String, dynamic>{
        'needs_reset_before_job': false,
        'status_only_when_idle': false,
        'inverted_bitmap': false,
        'feed_after_reload': false,
      });
    });
  });

  group('every schema has a class and a round-trip sample', () {
    final schemaDir = Directory('../../../schemas');

    test('schemas directory is reachable from the package', () {
      expect(
        schemaDir.existsSync(),
        isTrue,
        reason: 'run tests from bindings/dart/reyin_types',
      );
    });

    final schemas = schemaDir.existsSync()
        ? schemaDir
              .listSync()
              .whereType<File>()
              .where((f) => f.path.endsWith('.schema.json'))
              .toList()
        : <File>[];

    const expected = {
      'label-document.schema.json': 'LabelDocument',
      'media-profile.schema.json': 'MediaProfile',
      'device-profile.schema.json': 'DeviceProfile',
    };

    test('one checked-in schema exists per root class', () {
      expect(
        schemas.map((f) => f.uri.pathSegments.last),
        unorderedEquals(expected.keys),
      );
    });

    for (final entry in expected.entries) {
      test('${entry.key} maps to ${entry.value}', () {
        final file = schemas.firstWhere(
          (f) => f.uri.pathSegments.last == entry.key,
          orElse: () => throw StateError('missing schema ${entry.key}'),
        );
        final schema =
            jsonDecode(file.readAsStringSync()) as Map<String, dynamic>;
        expect(schema['title'], entry.value);
        expect(
          schema[r'$schema'],
          'https://json-schema.org/draft/2020-12/schema',
        );
      });
    }
  });
}
