// SPDX-License-Identifier: MIT OR Apache-2.0
// Shared JSON/base64 helpers for the glue boundary.
import 'dart:convert';
import 'dart:typed_data';

import 'api/errors.dart';

/// Decode a boundary error JSON object.
ReyinException decodeError(Object? value, {ReyinException? fallback}) {
  if (value is Map) {
    return ReyinException(
      code: ErrorCode.fromWire(value['code'] as String?),
      message: value['message'] as String? ?? 'Reyin call failed',
      retryable: value['retryable'] as bool? ?? false,
    );
  }
  return fallback ??
      const ReyinException(
        code: ErrorCode.internal,
        message: 'Reyin call failed',
      );
}

/// Read a required object member.
Map<String, dynamic> jsonMap(Object? value, [String what = 'object']) {
  if (value is Map<String, dynamic>) return value;
  if (value is Map) return value.cast<String, dynamic>();
  throw const ReyinException(
    code: ErrorCode.internal,
    message: 'Invalid JSON object',
  );
}

/// Read a required string member.
String jsonString(Object? value, String what) {
  if (value is String) return value;
  throw const ReyinException(
    code: ErrorCode.internal,
    message: 'Invalid JSON string',
  );
}

/// Read an optional integer member.
int? jsonIntOrNull(Object? value) {
  if (value is int) return value;
  if (value is num) return value.toInt();
  return null;
}

/// Decode the ABI byte encoding.
Uint8List decodeBase64(String text) => Uint8List.fromList(
      const Base64Decoder().convert(text),
    );

/// Encode the ABI byte encoding.
String encodeBase64(List<int> bytes) => const Base64Encoder().convert(bytes);
