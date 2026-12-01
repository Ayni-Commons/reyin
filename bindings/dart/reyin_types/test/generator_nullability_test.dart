import 'dart:convert';
import 'dart:io';

import 'package:test/test.dart';

void main() {
  test(
    'generated serializers distinguish omission from explicit wire null',
    () {
      final root = Directory.current;
      final scratch = Directory.systemTemp.createTempSync('reyin-nullability-');
      try {
        final schemas = Directory('${scratch.path}/schemas')..createSync();
        File('${schemas.path}/fixture.schema.json').writeAsStringSync(
          jsonEncode({
            'title': 'NullabilityFixture',
            'type': 'object',
            'required': ['requiredText'],
            'additionalProperties': false,
            r'$defs': {
              'Hint': {
                'title': 'Hint',
                'type': 'string',
                'enum': ['a', 'b'],
              },
            },
            'properties': {
              'requiredText': {'type': 'string'},
              'omitted': {'type': 'string'},
              'constrained': {
                'type': 'string',
                'anyOf': [
                  {'type': 'string'},
                  {'type': 'null'},
                ],
              },
              'explicitNull': {
                'anyOf': [
                  {'type': 'string'},
                  {'type': 'null'},
                ],
              },
              'jsonValue': <String, Object?>{},
              'hint': {r'$ref': r'#/$defs/Hint'},
            },
          }),
        );
        final generated = Directory('${scratch.path}/lib/src/generated')
          ..createSync(recursive: true);
        final pubspec = File('${root.path}/pubspec.yaml').readAsStringSync();
        File('${scratch.path}/pubspec.yaml').writeAsStringSync(
          pubspec.replaceFirst(
            'name: reyin_types',
            'name: reyin_codegen_fixture',
          ),
        );
        File(
          '${root.path}/pubspec.lock',
        ).copySync('${scratch.path}/pubspec.lock');

        String run(List<String> args, Directory cwd) {
          final result = Process.runSync(
            Platform.resolvedExecutable,
            args,
            workingDirectory: cwd.path,
          );
          expect(
            result.exitCode,
            0,
            reason: '${args.join(' ')}\n${result.stdout}\n${result.stderr}',
          );
          return result.stdout.toString();
        }

        run([
          'run',
          '${root.path}/tool/generate.dart',
          '--schemas',
          schemas.path,
          '--out',
          '${generated.path}/types.dart',
        ], root);
        run(['pub', 'get', '--offline'], scratch);
        run(['run', 'build_runner', 'build'], scratch);
        Directory('${scratch.path}/bin').createSync();
        File('${scratch.path}/bin/check.dart').writeAsStringSync('''
import 'dart:convert';
import '../lib/src/generated/types.dart';
void main() {
  final empty = const NullabilityFixture(requiredText: 'required').toJson();
  final full = const NullabilityFixture(requiredText: 'required', omitted: 'value', constrained: 'value', explicitNull: 'value', jsonValue: 'value', hint: Hint.a).toJson();
  print(jsonEncode([empty, full]));
}
''');
        final encoded =
            jsonDecode(run(['run', 'bin/check.dart'], scratch)) as List;
        expect(encoded[0], {
          'requiredText': 'required',
          'explicitNull': null,
          'jsonValue': null,
        });
        expect(encoded[1], {
          'requiredText': 'required',
          'omitted': 'value',
          'constrained': 'value',
          'explicitNull': 'value',
          'jsonValue': 'value',
          'hint': 'a',
        });
      } finally {
        scratch.deleteSync(recursive: true);
      }
    },
    timeout: const Timeout(Duration(minutes: 3)),
  );
}
