// Emits actual typed/serialized profiles for the JSON Schema validation gate.
import 'dart:convert';
import 'dart:io';

import 'package:reyin_types/reyin_types.dart';

void main() {
  final sample = File(
    'test/samples/device_profile.toml.json',
  ).readAsStringSync();
  final profiles = <Map<String, dynamic>>[];
  for (final strings in [
    <String, dynamic>{},
    <String, dynamic>{'product': '(?i)label'},
    <String, dynamic>{'manufacturer': r'^Example$'},
    <String, dynamic>{'product': '(?i)label', 'manufacturer': r'^Example$'},
  ]) {
    final json = jsonDecode(sample) as Map<String, dynamic>;
    json['match'] = {
      'usb': [
        {'vid': 0x0416, 'pid': 0x5011, ...strings, 'weak': true},
      ],
    };
    profiles.add(DeviceProfile.fromJson(json).toJson());
  }
  print(jsonEncode(profiles));
}
