// SPDX-License-Identifier: MIT OR Apache-2.0
// Structured QR payloads for the editor contract.
//
// Clean-room Dart implementation of reyin-core's own format documentation
// (docs/standards/qr-payload-formats.md). The public
// class/field/method shape is the editor contract; no implementation code from
// the former Flutter editor was used. Implementation bodies follow reyin-core's format
// specification and are organised around private codec helpers.
import 'dart:convert';
import 'dart:typed_data';

import 'package:meta/meta.dart';

import 'templates.dart';

part 'qr_payload_more.dart';

/// Wi-Fi authentication mode.
enum WifiSecurity { nopass, wep, wpa }

/// vCard version.
enum VcardVersion { v3, v4 }

/// A contact for vCard or MeCard payloads.
class Contact {
  /// Creates a contact.
  const Contact({
    required this.firstName,
    required this.lastName,
    this.organization,
    this.title,
    this.phones = const [],
    this.emails = const [],
    this.urls = const [],
    this.addresses = const [],
    this.note,
  });

  /// Given name.
  final String firstName;

  /// Family name.
  final String lastName;

  /// Organisation.
  final String? organization;

  /// Job title.
  final String? title;

  /// Phone numbers.
  final List<String> phones;

  /// Email addresses.
  final List<String> emails;

  /// Web addresses.
  final List<String> urls;

  /// Postal addresses.
  final List<String> addresses;

  /// Free-form note.
  final String? note;

  /// The reyin-qr contact object (internal plumbing).
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['first_name'] = firstName;
    wire['last_name'] = lastName;
    wire['organization'] = organization;
    wire['title'] = title;
    wire['phones'] = phones;
    wire['emails'] = emails;
    wire['urls'] = urls;
    wire['addresses'] = addresses;
    wire['note'] = note;
    return wire;
  }

  /// Build from the reyin-qr contact object (internal plumbing).
  @internal
  factory Contact.fromRustJson(Map<String, dynamic> json) => _contactFrom(json);
}

/// A calendar event for an event payload.
class CalendarEvent {
  /// Creates an event.
  const CalendarEvent({
    required this.summary,
    required this.start,
    required this.end,
    this.utc = false,
    this.location,
    this.description,
  });

  /// The event title.
  final String summary;

  /// Start time.
  final DateTime start;

  /// End time.
  final DateTime end;

  /// Whether the times are UTC (otherwise floating local time).
  final bool utc;

  /// Optional location.
  final String? location;

  /// Optional description.
  final String? description;

  /// The reyin-qr event object (internal plumbing).
  @internal
  Map<String, dynamic> toRustJson() => _calendarToWire(this);

  /// Build from the reyin-qr event object (internal plumbing).
  @internal
  factory CalendarEvent.fromRustJson(Map<String, dynamic> json) =>
      _calendarFromWire(json);
}

/// Crypto URI scheme.
enum CryptoScheme { bitcoin, ethereum }

/// The bytes of a payload, ready for encoding.
class EncodedPayload {
  /// Creates an encoded payload.
  const EncodedPayload({required this.data, this.eciUtf8 = false});

  /// The payload bytes.
  final Uint8List data;

  /// Whether the encoder must prepend ECI 26 (UTF-8).
  final bool eciUtf8;

  /// The payload length in bytes.
  int get length => data.length;
}

/// A structured QR payload; each variant serializes to the string a phone reads.
sealed class QrPayload {
  const QrPayload();

  /// Serializes the payload to the phone-readable string.
  String serialize();

  /// The payload bytes and the ECI hint.
  EncodedPayload encode() {
    final bytes = _utf8Bytes(serialize());
    return EncodedPayload(data: bytes, eciUtf8: _needsEci(bytes));
  }

  /// Validation issues; empty means valid.
  List<FieldIssue> validate() => _PayloadValidator.check(this);

  /// The reyin-qr payload object (internal plumbing, not editor API).
  @internal
  Map<String, dynamic> toRustJson();

  /// Detects the format of [text] and parses it, or returns null when malformed.
  static QrPayload? parse(String text) => _PayloadFactory.decode(text.trim());

  /// Build from the reyin-qr payload object (internal plumbing).
  @internal
  static QrPayload? fromRustJson(Map<String, dynamic> json) =>
      _PayloadFactory.fromWire(json);

  /// Escapes the separator characters used by the Wi-Fi and MeCard formats.
  static String escape(String value) => _scrub(value, '\\;,:"');

  /// Reverses [escape].
  static String unescape(String value) => _unscrub(value);

  /// Splits a semicolon-separated field list, respecting backslash escapes.
  static List<String> splitFields(String body) => _splitFields(body, 0x3b);
}

// --- Text codec and wire helpers -------------------------------------------

Uint8List _utf8Bytes(String value) => Uint8List.fromList(utf8.encode(value));

bool _needsEci(Uint8List bytes) {
  var index = 0;
  while (index < bytes.length) {
    if (bytes[index] >= 0x80) return true;
    index++;
  }
  return false;
}

FieldIssue _issue(String path, String text) =>
    FieldIssue(field: path, message: text);

String _scrub(String value, String reserved) {
  final units = reserved.codeUnits;
  final out = StringBuffer();
  for (var index = 0; index < value.length; index++) {
    final unit = value.codeUnitAt(index);
    if (units.contains(unit)) out.writeCharCode(0x5c);
    out.writeCharCode(unit);
  }
  return out.toString();
}

String _unscrub(String value) {
  final out = StringBuffer();
  var index = 0;
  while (index < value.length) {
    final unit = value.codeUnitAt(index);
    if (unit == 0x5c) {
      index++;
      if (index >= value.length) {
        out.writeCharCode(0x5c);
        break;
      }
      out.writeCharCode(value.codeUnitAt(index));
    } else {
      out.writeCharCode(unit);
    }
    index++;
  }
  return out.toString();
}

List<String> _splitFields(String value, int separator) {
  final result = <String>[];
  final current = StringBuffer();
  var inEscape = false;
  for (var index = 0; index < value.length; index++) {
    final unit = value.codeUnitAt(index);
    if (inEscape) {
      current
        ..writeCharCode(0x5c)
        ..writeCharCode(unit);
      inEscape = false;
    } else if (unit == 0x5c) {
      inEscape = true;
    } else if (unit == separator) {
      result.add(current.toString());
      current.clear();
    } else {
      current.writeCharCode(unit);
    }
  }
  if (inEscape) current.writeCharCode(0x5c);
  result.add(current.toString());
  return result;
}

int _separatorIndex(String value, int separator) {
  var escaped = false;
  var index = 0;
  while (index < value.length) {
    final unit = value.codeUnitAt(index);
    if (escaped) {
      escaped = false;
    } else if (unit == 0x5c) {
      escaped = true;
    } else if (unit == separator) {
      return index;
    }
    index++;
  }
  return -1;
}

List<int> _calendarToTuple(DateTime input, {required bool asUtc}) {
  final stamp = asUtc ? input.toUtc() : input;
  final year = stamp.year;
  final month = stamp.month;
  final day = stamp.day;
  final dayOfYear = DateTime.utc(year, month, day)
          .difference(DateTime.utc(year, 1, 1))
          .inDays +
      1;
  return <int>[
    year,
    dayOfYear,
    stamp.hour,
    stamp.minute,
    stamp.second,
    stamp.millisecond * 1000000 + stamp.microsecond.remainder(1000) * 1000,
  ];
}

DateTime _calendarFromTuple(Object? raw) {
  if (raw is! List || raw.length < 5) return DateTime.utc(1970);
  final microseconds = raw.length > 5 ? (raw[5] as num).toInt() ~/ 1000 : 0;
  return DateTime.utc((raw[0] as num).toInt(), 1, 1).add(
    Duration(
      days: (raw[1] as num).toInt() - 1,
      hours: (raw[2] as num).toInt(),
      minutes: (raw[3] as num).toInt(),
      seconds: (raw[4] as num).toInt(),
      microseconds: microseconds,
    ),
  );
}

Map<String, dynamic> _calendarToWire(CalendarEvent event) => <String, dynamic>{
      'summary': event.summary,
      'start': _calendarToTuple(event.start, asUtc: event.utc),
      'end': _calendarToTuple(event.end, asUtc: event.utc),
      'utc': event.utc,
      'location': event.location,
      'description': event.description,
    };

CalendarEvent _calendarFromWire(Map<String, dynamic> wire) => CalendarEvent(
      summary: wire['summary'] as String? ?? '',
      start: _calendarFromTuple(wire['start']),
      end: _calendarFromTuple(wire['end']),
      utc: wire['utc'] as bool? ?? false,
      location: wire['location'] as String?,
      description: wire['description'] as String?,
    );

List<String> _stringList(Object? value) {
  if (value is! List) return const <String>[];
  final out = <String>[];
  for (final item in value) {
    if (item is String) out.add(item);
  }
  return out;
}

Contact _contactFrom(Map<String, dynamic> wire) => Contact(
      firstName: wire['first_name'] as String? ?? '',
      lastName: wire['last_name'] as String? ?? '',
      organization: wire['organization'] as String?,
      title: wire['title'] as String?,
      phones: _stringList(wire['phones']),
      emails: _stringList(wire['emails']),
      urls: _stringList(wire['urls']),
      addresses: _stringList(wire['addresses']),
      note: wire['note'] as String?,
    );

List<FieldIssue> _linkIssues({
  required String value,
  required String path,
  required String hint,
  required bool schemeRequired,
}) {
  final issues = <FieldIssue>[];
  final parsed = Uri.tryParse(value);
  final valid = parsed != null && (!schemeRequired || parsed.scheme.isNotEmpty);
  if (!valid) issues.add(_issue(path, hint));
  return issues;
}

/// A URL payload.
final class UrlPayload extends QrPayload {
  /// Creates a URL payload.
  const UrlPayload(this.url);

  /// The URL.
  final String url;

  @override
  String serialize() => url;

  @override
  @internal
  Map<String, dynamic> toRustJson() => <String, dynamic>{
        'format': 'url',
        'url': url,
      };

  @override
  List<FieldIssue> validate() => _linkIssues(
        value: url,
        path: 'url',
        hint: 'Enter a URL with a scheme.',
        schemeRequired: true,
      );
}

/// A plain text payload.
final class TextPayload extends QrPayload {
  /// Creates a text payload.
  const TextPayload(this.text);

  /// The text.
  final String text;

  @override
  String serialize() => text;

  @override
  @internal
  Map<String, dynamic> toRustJson() => <String, dynamic>{
        'format': 'text',
        'text': text,
      };
}

/// A Wi-Fi network payload (ZXing Wi-Fi convention).
final class WifiPayload extends QrPayload {
  /// Creates a Wi-Fi payload.
  const WifiPayload({
    required this.ssid,
    required this.security,
    this.password,
    this.hidden = false,
  });

  /// The network name.
  final String ssid;

  /// The security mode.
  final WifiSecurity security;

  /// The password, for WEP/WPA.
  final String? password;

  /// Whether the network is hidden.
  final bool hidden;

  /// Parses a Wi-Fi join string; malformed input returns null.
  static WifiPayload? parse(String text) {
    if (!text.startsWith('WIFI:')) return null;
    final payload = _wifiRead(text);
    return payload is WifiPayload ? payload : null;
  }

  static const String _reserved = '\\;,:"';

  String get _securityCode => switch (security) {
        WifiSecurity.nopass => 'nopass',
        WifiSecurity.wep => 'WEP',
        WifiSecurity.wpa => 'WPA',
      };

  @override
  String serialize() {
    final parts = <String>[
      'T:' + _securityCode,
      'S:' + _scrub(ssid, _reserved),
      'P:' + _scrub(password ?? '', _reserved),
      'H:' + (hidden ? 'true' : 'false'),
    ];
    return 'WIFI:' + parts.join(';') + ';;';
  }

  @override
  @internal
  Map<String, dynamic> toRustJson() => <String, dynamic>{
        'format': 'wifi',
        'ssid': ssid,
        'security': security.name,
        'password': password,
        'hidden': hidden,
      };
}
