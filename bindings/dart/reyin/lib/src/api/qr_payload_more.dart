// SPDX-License-Identifier: MIT OR Apache-2.0
// Part of qr_payload.dart: contact, link, event, payment, GS1 and raw payloads
// plus the decoder and validator helpers.
part of 'qr_payload.dart';

/// A vCard payload (RFC 2426 for 3.0, RFC 6350 for 4.0).
final class VcardPayload extends QrPayload {
  /// Creates a vCard payload.
  const VcardPayload({required this.version, required this.contact});

  /// The vCard version.
  final VcardVersion version;

  /// The contact.
  final Contact contact;

  @override
  String serialize() => _vcardText(version, contact);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'vcard';
    wire['version'] = version == VcardVersion.v4 ? 'V4' : 'V3';
    wire['contact'] = contact.toRustJson();
    return wire;
  }

  /// Parses an existing code; malformed input returns null.
  static VcardPayload? parse(String text) {
    if (!text.startsWith('BEGIN:VCARD')) return null;
    return _VCardReader(text).build();
  }
}

class _VCardReader {
  _VCardReader(String raw) {
    var previous = '';
    for (final source in raw.replaceAll('\r\n', '\n').split('\n')) {
      if (source.startsWith(' ') && previous.isNotEmpty) {
        final merged = previous + source.substring(1);
        _lines.removeLast();
        _lines.add(merged);
        previous = merged;
        continue;
      }
      if (source.isNotEmpty) {
        _lines.add(source);
        previous = source;
      }
    }
  }

  final List<String> _lines = <String>[];
  var _version = VcardVersion.v3;
  var _versionSeen = false;
  var _given = '';
  var _family = '';
  final _displays = <String>[];
  final _phones = <String>[];
  final _mails = <String>[];
  final _links = <String>[];
  final _places = <String>[];
  String? _company;
  String? _role;
  String? _memo;

  VcardPayload? build() {
    for (final line in _lines) {
      final splitAt = _separatorIndex(line, 0x3a);
      if (splitAt <= 0) continue;
      final tag = line.substring(0, splitAt).split(';').first.toUpperCase();
      final value = _vcardUnescape(line.substring(splitAt + 1));
      switch (tag) {
        case 'VERSION':
          _versionSeen = true;
          _version = value.startsWith('4') ? VcardVersion.v4 : VcardVersion.v3;
        case 'N':
          final chunks = _splitFields(line.substring(splitAt + 1), 0x3b);
          if (chunks.isNotEmpty) _family = _vcardUnescape(chunks[0]);
          if (chunks.length > 1) _given = _vcardUnescape(chunks[1]);
        case 'FN':
          _displays.add(value);
        case 'ORG':
          _company = value;
        case 'TITLE':
          _role = value;
        case 'TEL':
          _phones.add(value);
        case 'EMAIL':
          _mails.add(value);
        case 'URL':
          _links.add(value);
        case 'ADR':
          _places.add(value);
        case 'NOTE':
          _memo = value;
        default:
          break;
      }
    }
    if (!_versionSeen) return null;
    _fillFromDisplayName();
    return VcardPayload(
      version: _version,
      contact: _assembleContact(),
    );
  }

  void _fillFromDisplayName() {
    if (_given.isNotEmpty || _family.isNotEmpty || _displays.isEmpty) return;
    final words = _displays.first.trim();
    final gap = words.indexOf(' ');
    if (gap < 0) {
      _family = words;
    } else {
      _given = words.substring(0, gap);
      _family = words.substring(gap + 1);
    }
  }

  Contact _assembleContact() => Contact(
        addresses: _places,
        emails: _mails,
        firstName: _given,
        lastName: _family,
        note: _memo,
        organization: _company,
        phones: _phones,
        title: _role,
        urls: _links,
      );
}

String _vcardEscape(String value) {
  final out = StringBuffer();
  for (final unit in value.codeUnits) {
    if (unit == 0x2c || unit == 0x3b || unit == 0x5c) {
      out.writeCharCode(0x5c);
      out.writeCharCode(unit);
    } else if (unit == 0x0d) {
      // Carriage returns are dropped by reyin-qr's escape_text.
    } else if (unit == 0x0a) {
      out.write('\\n');
    } else {
      out.writeCharCode(unit);
    }
  }
  return out.toString();
}

String _vcardUnescape(String value) {
  final out = StringBuffer();
  var index = 0;
  while (index < value.length) {
    final unit = value.codeUnitAt(index);
    if (unit != 0x5c) {
      out.writeCharCode(unit);
      index++;
      continue;
    }
    if (index + 1 >= value.length) break;
    final next = value.codeUnitAt(index + 1);
    if (next == 0x6e || next == 0x4e) {
      out.writeCharCode(0x0a);
    } else {
      out.writeCharCode(next);
    }
    index += 2;
  }
  return out.toString();
}

String _vcardText(VcardVersion version, Contact source) {
  String clear(String value) => _vcardEscape(value);
  final shown = (source.firstName + ' ' + source.lastName).trim();
  final display = shown.isEmpty ? (source.organization ?? '') : shown;
  final rows = <String>[];
  rows.add('BEGIN:VCARD');
  rows.add('VERSION:' + (version == VcardVersion.v4 ? '4.0' : '3.0'));
  rows.add(
      'N:' + clear(source.lastName) + ';' + clear(source.firstName) + ';;;');
  rows.add('FN:' + clear(display));
  final company = source.organization;
  if (company != null && company.isNotEmpty) rows.add('ORG:' + clear(company));
  final role = source.title;
  if (role != null && role.isNotEmpty) rows.add('TITLE:' + clear(role));
  for (final phone in source.phones) {
    rows.add('TEL:' + clear(phone));
  }
  for (final mail in source.emails) {
    rows.add('EMAIL:' + clear(mail));
  }
  for (final link in source.urls) {
    rows.add('URL:' + clear(link));
  }
  for (final place in source.addresses) {
    rows.add('ADR;TYPE=HOME:' + clear(place));
  }
  final memo = source.note;
  if (memo != null && memo.isNotEmpty) rows.add('NOTE:' + clear(memo));
  rows.add('END:VCARD');
  return rows.join('\r\n');
}

/// A MeCard payload (NTT Docomo convention).
final class MecardPayload extends QrPayload {
  /// Creates a MeCard payload.
  const MecardPayload(this.contact);

  /// The contact.
  final Contact contact;

  @override
  String serialize() => _mecardText(contact);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'mecard';
    wire['contact'] = contact.toRustJson();
    return wire;
  }

  /// Parses an existing code; malformed input returns null.
  static MecardPayload? parse(String text) {
    if (!text.startsWith('MECARD:')) return null;
    return _mecardRead(text);
  }
}

const String _mecardReserved = '\\;:,';

String _mecardText(Contact source) {
  final chunks = <String>[
    'N:' +
        _scrub(source.lastName, _mecardReserved) +
        ',' +
        _scrub(source.firstName, _mecardReserved),
  ];
  void add(String key, String value) {
    chunks.add(key + ':' + _scrub(value, _mecardReserved));
  }

  final company = source.organization;
  if (company != null) add('ORG', company);
  for (final phone in source.phones) {
    add('TEL', phone);
  }
  for (final mail in source.emails) {
    add('EMAIL', mail);
  }
  for (final link in source.urls) {
    add('URL', link);
  }
  for (final place in source.addresses) {
    add('ADR', place);
  }
  final memo = source.note;
  if (memo != null) add('NOTE', memo);
  return 'MECARD:' + chunks.join(';') + ';;';
}

MecardPayload? _mecardRead(String raw) {
  final body = raw.substring('MECARD:'.length);
  final bag = _PairBag(body);
  final rawName = bag.raw('N');
  if (rawName == null) return null;
  final halves = _splitFields(rawName, 0x2c);
  final person = Contact(
    addresses: bag.values('ADR'),
    emails: bag.values('EMAIL'),
    firstName: halves.length > 1 ? _unscrub(halves[1]) : '',
    lastName: _unscrub(halves.isNotEmpty ? halves[0] : ''),
    note: bag.first('NOTE'),
    organization: bag.first('ORG'),
    phones: bag.values('TEL'),
    urls: bag.values('URL'),
  );
  return MecardPayload(person);
}

/// An email payload (RFC 6068).
final class EmailPayload extends QrPayload {
  /// Creates an email payload.
  const EmailPayload({required this.to, this.subject, this.body});

  /// The recipient address.
  final String to;

  /// The optional subject.
  final String? subject;

  /// The optional body.
  final String? body;

  @override
  String serialize() => _mailLink(to, subject, body);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'email';
    wire['body'] = body;
    wire['subject'] = subject;
    wire['to'] = to;
    return wire;
  }

  /// Parses an existing code; malformed input returns null.
  static EmailPayload? parse(String text) {
    if (!text.startsWith('mailto:')) return null;
    final parsed = Uri.tryParse(text);
    if (parsed == null || parsed.scheme != 'mailto' || parsed.path.isEmpty) {
      return null;
    }
    return _emailFrom(parsed);
  }
}

EmailPayload _emailFrom(Uri uri) {
  final body = uri.queryParameters['body'];
  final subject = uri.queryParameters['subject'];
  return EmailPayload(body: body, subject: subject, to: uri.path);
}

String _mailLink(String address, String? subject, String? body) {
  final parts = <String>[];
  if (subject != null && subject.isNotEmpty) {
    parts.add('subject=' + Uri.encodeQueryComponent(subject));
  }
  if (body != null && body.isNotEmpty) {
    parts.add('body=' + Uri.encodeQueryComponent(body));
  }
  return parts.isEmpty
      ? 'mailto:' + address
      : 'mailto:' + address + '?' + parts.join('&');
}

/// A phone number payload (RFC 3966).
final class PhonePayload extends QrPayload {
  /// Creates a phone payload.
  const PhonePayload(this.number);

  /// The phone number.
  final String number;

  @override
  String serialize() => 'tel:' + number;

  @override
  @internal
  Map<String, dynamic> toRustJson() => <String, dynamic>{
        'format': 'phone',
        'number': number,
      };

  static PhonePayload? _parse(String raw) {
    final body = raw.substring('tel:'.length);
    if (body.isEmpty) return null;
    return PhonePayload(body);
  }
}

/// An SMS payload (RFC 5724 / SMSTO).
final class SmsPayload extends QrPayload {
  /// Creates an SMS payload.
  const SmsPayload({required this.number, this.message});

  /// The phone number.
  final String number;

  /// The optional message.
  final String? message;

  @override
  String serialize() => _smsLink(number, message);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'sms';
    wire['message'] = message;
    wire['number'] = number;
    return wire;
  }

  /// Parses an existing code; malformed input returns null.
  static SmsPayload? parse(String text) {
    if (!text.startsWith('SMSTO:') && !text.startsWith('sms:')) return null;
    return _smsRead(text);
  }
}

String _smsLink(String number, String? message) {
  final text = message ?? '';
  return text.isEmpty ? 'SMSTO:' + number : 'SMSTO:' + number + ':' + text;
}

SmsPayload? _smsRead(String raw) {
  if (raw.startsWith('SMSTO:')) {
    final payload = raw.substring('SMSTO:'.length);
    final dot = payload.indexOf(':');
    if (dot < 0) return SmsPayload(number: payload);
    final text = payload.substring(dot + 1);
    return SmsPayload(
      message: text.isEmpty ? null : text,
      number: payload.substring(0, dot),
    );
  }
  final parsed = Uri.tryParse(raw);
  if (parsed == null || parsed.path.isEmpty) return null;
  final body = parsed.queryParameters['body'];
  return SmsPayload(
    message: body == null || body.isEmpty ? null : body,
    number: parsed.path,
  );
}

/// A WhatsApp click-to-chat payload.
final class WhatsappPayload extends QrPayload {
  /// Creates a WhatsApp payload.
  const WhatsappPayload({required this.number, this.message});

  /// The phone number in international format.
  final String number;

  /// The optional message.
  final String? message;

  @override
  String serialize() => _whatsappLink(number, message);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'whatsapp';
    wire['message'] = message;
    wire['number'] = number;
    return wire;
  }

  /// Parses an existing code; malformed input returns null.
  static WhatsappPayload? parse(String text) {
    if (!text.startsWith('https://wa.me/') &&
        !text.startsWith('https://api.whatsapp.com/')) {
      return null;
    }
    final parsed = Uri.tryParse(text);
    if (parsed == null || parsed.pathSegments.isEmpty) return null;
    final digits = _digitsOf(parsed.pathSegments.first);
    if (digits.isEmpty) return null;
    final queryText = parsed.queryParameters['text'];
    return WhatsappPayload(
      message: queryText == null || queryText.isEmpty ? null : queryText,
      number: digits,
    );
  }
}

String _digitsOf(String value) {
  final kept = <int>[];
  for (final unit in value.codeUnits) {
    if (unit >= 0x30 && unit <= 0x39) kept.add(unit);
  }
  return String.fromCharCodes(kept);
}

String _whatsappLink(String number, String? message) {
  final base = 'https://wa.me/' + _digitsOf(number);
  if (message == null || message.isEmpty) return base;
  return base + '?text=' + Uri.encodeQueryComponent(message);
}

/// A geographic position payload (RFC 5870).
final class GeoPayload extends QrPayload {
  /// Creates a location payload.
  const GeoPayload({required this.lat, required this.lon, this.query});

  /// Latitude in degrees.
  final double lat;

  /// Longitude in degrees.
  final double lon;

  /// An optional search query.
  final String? query;

  @override
  String serialize() => _geoLink(lat, lon, query);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'geo';
    wire['lat'] = lat;
    wire['lon'] = lon;
    wire['query'] = query;
    return wire;
  }

  /// Parses an existing code; malformed input returns null.
  static GeoPayload? parse(String text) {
    if (!text.startsWith('geo:')) return null;
    final parsed = Uri.tryParse(text);
    if (parsed == null) return null;
    final halves = parsed.path.split(',');
    if (halves.length != 2) return null;
    final latitude = double.tryParse(halves[0]);
    final longitude = double.tryParse(halves[1]);
    if (latitude == null || longitude == null) return null;
    final search = parsed.queryParameters['q'];
    return GeoPayload(
      lat: latitude,
      lon: longitude,
      query: search == null || search.isEmpty ? null : search,
    );
  }
}

String _sixPlaces(double value) => value.toStringAsFixed(6);

String _geoLink(double lat, double lon, String? query) {
  final head = 'geo:' + _sixPlaces(lat) + ',' + _sixPlaces(lon);
  if (query == null || query.isEmpty) return head;
  return head + '?q=' + Uri.encodeQueryComponent(query);
}

/// A calendar event payload (RFC 5545 VEVENT).
final class EventPayload extends QrPayload {
  /// Creates an event payload.
  const EventPayload(this.event);

  /// The event.
  final CalendarEvent event;

  @override
  String serialize() => _eventText(event);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'event';
    wire['event'] = event.toRustJson();
    return wire;
  }

  /// Parses an existing code; malformed input returns null.
  static EventPayload? parse(String text) {
    if (!text.startsWith('BEGIN:VEVENT')) return null;
    return _EventReader(text).build();
  }
}

class _EventReader {
  _EventReader(String raw) {
    for (final line in raw.replaceAll('\r\n', '\n').split('\n')) {
      final splitAt = line.indexOf(':');
      if (splitAt <= 0) continue;
      final tag = line.substring(0, splitAt).split(';').first.toUpperCase();
      final value = _icalUnescape(line.substring(splitAt + 1));
      switch (tag) {
        case 'SUMMARY':
          _title = value;
        case 'DTSTART':
          _utc = value.toUpperCase().endsWith('Z');
          _begin = _parseIcalStamp(value);
        case 'DTEND':
          _finish = _parseIcalStamp(value);
        case 'LOCATION':
          _place = value;
        case 'DESCRIPTION':
          _memo = value;
        default:
          break;
      }
    }
  }

  String? _title;
  String? _place;
  String? _memo;
  DateTime? _begin;
  DateTime? _finish;
  var _utc = false;

  EventPayload? build() {
    final title = _title;
    final begin = _begin;
    final finish = _finish;
    if (title == null || begin == null || finish == null) return null;
    return EventPayload(
      CalendarEvent(
        description: _memo,
        end: finish,
        location: _place,
        start: begin,
        summary: title,
        utc: _utc,
      ),
    );
  }
}

DateTime? _parseIcalStamp(String value) {
  final clean = value.trim();
  final shaped = clean.length == 16 || clean.length == 15
      ? clean.substring(0, 4) +
          '-' +
          clean.substring(4, 6) +
          '-' +
          clean.substring(6, 8) +
          'T' +
          clean.substring(9, 11) +
          ':' +
          clean.substring(11, 13) +
          ':' +
          clean.substring(13, 15) +
          (clean.endsWith('Z') ? 'Z' : '')
      : clean;
  return DateTime.tryParse(shaped);
}

String _icalEscape(String value) {
  final out = StringBuffer();
  for (final unit in value.codeUnits) {
    if (unit == 0x5c || unit == 0x3b || unit == 0x2c) {
      out.writeCharCode(0x5c);
      out.writeCharCode(unit);
    } else if (unit == 0x0a) {
      out.write('\\n');
    } else if (unit != 0x0d) {
      out.writeCharCode(unit);
    }
  }
  return out.toString();
}

String _icalUnescape(String value) {
  final out = StringBuffer();
  var index = 0;
  while (index < value.length) {
    final unit = value.codeUnitAt(index);
    if (unit != 0x5c) {
      out.writeCharCode(unit);
      index++;
      continue;
    }
    if (index + 1 >= value.length) {
      out.writeCharCode(0x5c);
      break;
    }
    final next = value.codeUnitAt(index + 1);
    if (next == 0x6e || next == 0x4e) {
      out.writeCharCode(0x0a);
      index += 2;
    } else if (next == 0x5c || next == 0x3b || next == 0x2c) {
      out.writeCharCode(next);
      index += 2;
    } else {
      out.writeCharCode(0x5c);
      index++;
    }
  }
  return out.toString();
}

String _eventText(CalendarEvent source) {
  final rows = <String>[
    'BEGIN:VEVENT',
    'SUMMARY:' + _icalEscape(source.summary)
  ];
  rows.add('DTSTART:' + _eventStamp(source.start, source.utc));
  rows.add('DTEND:' + _eventStamp(source.end, source.utc));
  final place = source.location;
  if (place != null && place.isNotEmpty) {
    rows.add('LOCATION:' + _icalEscape(place));
  }
  final memo = source.description;
  if (memo != null && memo.isNotEmpty) {
    rows.add('DESCRIPTION:' + _icalEscape(memo));
  }
  rows.add('END:VEVENT');
  return rows.join('\r\n');
}

String _eventStamp(DateTime when, bool universal) {
  final stamp = universal ? when.toUtc() : when;
  String two(int number) => number.toString().padLeft(2, '0');
  final ymd =
      stamp.year.toString().padLeft(4, '0') + two(stamp.month) + two(stamp.day);
  final hms = two(stamp.hour) + two(stamp.minute) + two(stamp.second);
  return ymd + 'T' + hms + (universal ? 'Z' : '');
}

/// A key/value multimap for the semicolon-separated formats.
class _PairBag {
  _PairBag(String body) {
    for (final chunk in _splitFields(body, 0x3b)) {
      final splitAt = _separatorIndex(chunk, 0x3a);
      if (splitAt <= 0) continue;
      final key = chunk.substring(0, splitAt);
      final value = chunk.substring(splitAt + 1);
      _rawValues.putIfAbsent(key, () => <String>[]).add(value);
    }
  }

  final Map<String, List<String>> _rawValues = <String, List<String>>{};

  String? raw(String key) {
    final values = _rawValues[key];
    return values == null || values.isEmpty ? null : values.first;
  }

  String? first(String key) {
    final value = raw(key);
    return value == null ? null : _unscrub(value);
  }

  List<String> values(String key) {
    final found = _rawValues[key];
    if (found == null) return const <String>[];
    return <String>[for (final value in found) _unscrub(value)];
  }
}

/// A Pix static payload (EMV QRCPS merchant-presented mode).
final class PixPayload extends QrPayload {
  /// Creates a Pix payload.
  const PixPayload({
    required this.key,
    required this.name,
    required this.city,
    this.amount,
    this.txid,
    this.description,
  });

  /// The Pix key.
  final String key;

  /// The receiver name.
  final String name;

  /// The receiver city.
  final String city;

  /// The optional amount as decimal text.
  final String? amount;

  /// The optional transaction id.
  final String? txid;

  /// The optional description.
  final String? description;

  @override
  String serialize() => _pixText(
        key: key,
        name: name,
        city: city,
        amount: amount,
        txid: txid,
        description: description,
      );

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'pix';
    wire['amount'] = amount;
    wire['city'] = city;
    wire['description'] = description;
    wire['key'] = key;
    wire['name'] = name;
    wire['txid'] = txid;
    return wire;
  }

  @override
  List<FieldIssue> validate() => _pixIssues(this);

  /// Parses an existing code; malformed input returns null.
  static PixPayload? parse(String text) {
    if (!text.startsWith('000201')) return null;
    return _pixRead(text);
  }
}

String _emv(String tag, String value) {
  final length = utf8.encode(value).length;
  if (length > 99) {
    throw ArgumentError.value(value, tag, 'Pix field is longer than 99 bytes');
  }
  return tag + length.toString().padLeft(2, '0') + value;
}

String _pixText({
  required String key,
  required String name,
  required String city,
  String? amount,
  String? txid,
  String? description,
}) {
  final merchant = <String>[
    _emv('00', 'br.gov.bcb.pix'),
    _emv('01', key),
  ];
  if (description != null && description.isNotEmpty) {
    merchant.add(_emv('02', description));
  }
  final chunks = <String>[
    _emv('00', '01'),
    _emv('26', merchant.join()),
    _emv('52', '0000'),
    _emv('53', '986'),
  ];
  if (amount != null && amount.isNotEmpty) chunks.add(_emv('54', amount));
  chunks.add(_emv('58', 'BR'));
  chunks.add(_emv('59', name));
  chunks.add(_emv('60', city));
  chunks.add(_emv('62', _emv('05', txid ?? '***')));
  final body = chunks.join() + '6304';
  return body + _crcCode(body);
}

List<FieldIssue> _pixIssues(PixPayload source) {
  final issues = <FieldIssue>[];
  void tooLong(String field, String? value) {
    if (value != null && utf8.encode(value).length > 99) {
      issues.add(_issue(field, 'The field must be at most 99 bytes.'));
    }
  }

  tooLong('key', source.key);
  tooLong('name', source.name);
  tooLong('city', source.city);
  tooLong('amount', source.amount);
  tooLong('txid', source.txid);
  tooLong('description', source.description);
  if (source.key.isEmpty) issues.add(_issue('key', 'Enter the Pix key.'));
  final nameLength = source.name.runes.length;
  if (nameLength < 1 || nameLength > 25) {
    issues.add(_issue('name', 'The receiver name must be 1 to 25 characters.'));
  }
  final cityLength = source.city.runes.length;
  if (cityLength < 1 || cityLength > 15) {
    issues.add(_issue('city', 'The receiver city must be 1 to 15 characters.'));
  }
  final txid = source.txid;
  if (txid != null && txid.length > 25) {
    issues.add(
      _issue('txid', 'The transaction id must be at most 25 characters.'),
    );
  }
  return issues;
}

Map<String, String> _emvFields(String text) {
  final bytes = utf8.encode(text);
  final table = <String, String>{};
  var cursor = 0;
  try {
    while (cursor + 4 <= bytes.length) {
      final tag = utf8.decode(bytes.sublist(cursor, cursor + 2));
      final lengthText = utf8.decode(bytes.sublist(cursor + 2, cursor + 4));
      final length = int.tryParse(lengthText);
      if (length == null) return const <String, String>{};
      final start = cursor + 4;
      final end = start + length;
      if (end > bytes.length) return const <String, String>{};
      table[tag] = utf8.decode(bytes.sublist(start, end));
      cursor = end;
    }
  } on FormatException {
    return const <String, String>{};
  }
  return table;
}

PixPayload? _pixRead(String raw) {
  final root = _emvFields(raw);
  final merchant = _emvFields(root['26'] ?? '');
  final key = merchant['01'] ?? '';
  if (key.isEmpty) return null;
  final name = root['59'];
  final city = root['60'];
  if (name == null || city == null) return null;
  final extra = _emvFields(root['62'] ?? '');
  final amount = root['54'];
  final txid = extra['05'];
  final normalizedTxid =
      txid == null || txid.isEmpty || txid == '***' ? null : txid;
  final description = merchant['02'];
  return PixPayload(
    amount: amount == null || amount.isEmpty ? null : amount,
    city: city,
    description:
        description == null || description.isEmpty ? null : description,
    key: key,
    name: name,
    txid: normalizedTxid,
  );
}

String _crcCode(String body) {
  var crc = 0xffff;
  for (final octet in utf8.encode(body)) {
    crc ^= octet << 8;
    var bit = 0;
    while (bit < 8) {
      crc = ((crc & 0x8000) != 0)
          ? (((crc << 1) ^ 0x1021) & 0xffff)
          : ((crc << 1) & 0xffff);
      bit++;
    }
  }
  return crc.toRadixString(16).toUpperCase().padLeft(4, '0');
}

/// An EPC069-12 credit-transfer payload ("GiroCode").
final class EpcPayload extends QrPayload {
  /// Creates an EPC payload.
  const EpcPayload({
    required this.name,
    required this.iban,
    this.bic,
    this.amount,
    this.purpose,
    this.reference,
    this.text,
  });

  /// The optional BIC.
  final String? bic;

  /// The account holder name.
  final String name;

  /// The IBAN.
  final String iban;

  /// The optional amount as decimal text.
  final String? amount;

  /// The optional purpose code.
  final String? purpose;

  /// The optional reference.
  final String? reference;

  /// The optional remittance text.
  final String? text;

  @override
  String serialize() => _epcText(this);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final hasReference = reference != null && reference!.isNotEmpty;
    final hasText = text != null && text!.isNotEmpty;
    if (hasReference && hasText) {
      throw ArgumentError('EPC payloads carry a reference or a text, not both');
    }
    final wire = <String, dynamic>{};
    wire['format'] = 'epc';
    wire['amount'] = amount;
    wire['bic'] = bic;
    wire['iban'] = iban;
    wire['name'] = name;
    wire['purpose'] = purpose;
    wire['reference'] = reference;
    wire['text'] = text;
    return wire;
  }

  @override
  List<FieldIssue> validate() => _epcIssues(this);

  /// Parses an existing code; malformed input returns null.
  static EpcPayload? parse(String text) {
    if (!text.startsWith('BCD')) return null;
    return _epcRead(text);
  }
}

String _epcText(EpcPayload source) {
  final reference = source.reference;
  final text = source.text;
  final hasReference = reference != null && reference.isNotEmpty;
  final hasText = text != null && text.isNotEmpty;
  if (hasReference && hasText) {
    throw ArgumentError('EPC payloads carry a reference or a text, not both');
  }
  final remittance = (reference != null && reference.isNotEmpty)
      ? reference
      : ((text != null && text.isNotEmpty) ? text : '');
  final money = _epcMoney(source.amount);
  final purpose = source.purpose;
  final bic = source.bic;
  final rows = <String>[
    'BCD',
    '002',
    '1',
    'SCT',
    bic == null || bic.isEmpty ? '' : bic,
    source.name,
    source.iban,
    money,
    purpose == null || purpose.isEmpty ? '' : purpose,
    remittance,
  ];
  while (rows.isNotEmpty && rows.last.isEmpty) {
    rows.removeLast();
  }
  return rows.join('\n');
}

String _epcMoney(String? amount) {
  if (amount == null || amount.isEmpty) return '';
  final parsed = double.tryParse(amount);
  if (parsed == null) return 'EUR' + amount;
  return 'EUR' + parsed.toStringAsFixed(2);
}

List<FieldIssue> _epcIssues(EpcPayload source) {
  final issues = <FieldIssue>[];
  final hasReference = source.reference != null && source.reference!.isNotEmpty;
  final hasText = source.text != null && source.text!.isNotEmpty;
  if (hasReference && hasText) {
    issues.add(_issue(
      'reference',
      'Use either a structured reference or a remittance text, not both.',
    ));
  }
  final ibanLength = source.iban.length;
  if (ibanLength < 15 || ibanLength > 34) {
    issues.add(
      _issue('iban', 'Enter a valid IBAN (15 to 34 characters).'),
    );
  }
  if (source.name.isEmpty || source.name.length > 70) {
    issues.add(
      _issue('name', 'The account holder must be 1 to 70 characters.'),
    );
  }
  return issues;
}

EpcPayload? _epcRead(String raw) {
  final rows = raw.replaceAll('\r\n', '\n').split('\n');
  if (rows.length < 7 || rows.first != 'BCD') return null;
  String? cell(int position) {
    if (position >= rows.length) return null;
    final value = rows[position];
    return value.isEmpty ? null : value;
  }

  final moneyLine = cell(7);
  String? money;
  if (moneyLine != null) {
    money = moneyLine.toUpperCase().startsWith('EUR')
        ? moneyLine.substring(3)
        : moneyLine;
    if (money.isEmpty) money = null;
  }
  return EpcPayload(
    amount: money,
    bic: cell(4),
    iban: rows[6],
    name: rows[5],
    purpose: cell(8),
    reference: cell(9),
    text: cell(10),
  );
}

/// A cryptocurrency payment payload (BIP-21 / EIP-681).
final class CryptoPayload extends QrPayload {
  /// Creates a crypto payload.
  const CryptoPayload({
    required this.scheme,
    required this.address,
    this.amount,
    this.label,
  });

  /// The URI scheme.
  final CryptoScheme scheme;

  /// The address.
  final String address;

  /// The optional amount.
  final String? amount;

  /// The optional label.
  final String? label;

  @override
  String serialize() => _cryptoText(this);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'crypto';
    wire['address'] = address;
    wire['amount'] = amount;
    wire['label'] = label;
    wire['scheme'] = scheme == CryptoScheme.bitcoin ? 'bitcoin' : 'ethereum';
    return wire;
  }

  @override
  List<FieldIssue> validate() => _cryptoIssues(this);

  /// Parses an existing code; malformed input returns null.
  static CryptoPayload? parse(String text) {
    final lower = text.toLowerCase();
    if (!lower.startsWith('bitcoin:') && !lower.startsWith('ethereum:')) {
      return null;
    }
    return _cryptoRead(text);
  }
}

String _cryptoText(CryptoPayload source) {
  final bitcoin = source.scheme == CryptoScheme.bitcoin;
  final scheme = bitcoin ? 'bitcoin' : 'ethereum';
  final parts = <String>[];
  final money = source.amount;
  if (money != null && money.isNotEmpty) {
    parts.add(
        (bitcoin ? 'amount=' : 'value=') + Uri.encodeQueryComponent(money));
  }
  final label = source.label;
  if (bitcoin && label != null && label.isNotEmpty) {
    parts.add('label=' + Uri.encodeQueryComponent(label));
  }
  final base = scheme + ':' + source.address;
  return parts.isEmpty ? base : base + '?' + parts.join('&');
}

List<FieldIssue> _cryptoIssues(CryptoPayload source) {
  if (source.address.isEmpty) {
    return <FieldIssue>[_issue('address', 'Enter the address.')];
  }
  return const <FieldIssue>[];
}

CryptoPayload? _cryptoRead(String raw) {
  final parsed = Uri.tryParse(raw);
  if (parsed == null || parsed.path.isEmpty) return null;
  final scheme = parsed.scheme.toLowerCase() == 'ethereum'
      ? CryptoScheme.ethereum
      : CryptoScheme.bitcoin;
  final amount =
      parsed.queryParameters['amount'] ?? parsed.queryParameters['value'];
  final label = parsed.queryParameters['label'];
  return CryptoPayload(
    address: parsed.path,
    amount: amount == null || amount.isEmpty ? null : amount,
    label: label == null || label.isEmpty ? null : label,
    scheme: scheme,
  );
}

/// An app-store link payload.
final class AppStorePayload extends QrPayload {
  /// Creates an app-store payload.
  const AppStorePayload({required this.fallback, this.ios, this.android});

  /// The iOS store id or URL.
  final String? ios;

  /// The Android package name or URL.
  final String? android;

  /// The URL a phone without the app opens.
  final String fallback;

  @override
  String serialize() => fallback;

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'app-store';
    wire['android'] = android;
    wire['fallback'] = fallback;
    wire['ios'] = ios;
    return wire;
  }

  @override
  List<FieldIssue> validate() => _linkIssues(
        value: fallback,
        path: 'fallback',
        hint: 'Enter the fallback URL.',
        schemeRequired: true,
      );
}

/// A GS1 Digital Link payload.
final class Gs1DigitalLinkPayload extends QrPayload {
  /// Creates a GS1 Digital Link payload.
  const Gs1DigitalLinkPayload({
    required this.gtin,
    required this.domain,
    this.lot,
    this.expiry,
    this.serial,
  });

  /// The GTIN.
  final String gtin;

  /// The resolver domain.
  final String domain;

  /// The optional lot.
  final String? lot;

  /// The optional serial number.
  final String? serial;

  /// The optional expiry date.
  final DateTime? expiry;

  @override
  String serialize() => _gs1Text(this);

  @override
  @internal
  Map<String, dynamic> toRustJson() {
    final wire = <String, dynamic>{};
    wire['format'] = 'gs1-digital-link';
    wire['domain'] = domain;
    wire['expiry'] = expiry == null ? null : _dateAsTuple(expiry!);
    wire['gtin'] = gtin;
    wire['lot'] = lot;
    wire['serial'] = serial;
    return wire;
  }

  @override
  List<FieldIssue> validate() => _gs1Issues(this);

  /// Parses an existing code; malformed input returns null.
  static Gs1DigitalLinkPayload? parse(String text) {
    if (!text.startsWith('https://') && !text.startsWith('http://'))
      return null;
    return _gs1Read(text);
  }
}

String _gs1Expiry(DateTime date) {
  final year = (date.year % 100).toString().padLeft(2, '0');
  final month = date.month.toString().padLeft(2, '0');
  final day = date.day.toString().padLeft(2, '0');
  return year + month + day;
}

String _gs1Text(Gs1DigitalLinkPayload source) {
  final builder = StringBuffer('https://')
    ..write(source.domain.toLowerCase())
    ..write('/01/')
    ..write(Uri.encodeComponent(source.gtin));
  final lot = source.lot;
  if (lot != null && lot.isNotEmpty) {
    builder
      ..write('/10/')
      ..write(Uri.encodeComponent(lot));
  }
  final pairs = <String>[];
  if (source.expiry != null) pairs.add('17=' + _gs1Expiry(source.expiry!));
  final serial = source.serial;
  if (serial != null && serial.isNotEmpty) {
    pairs.add('21=' + Uri.encodeQueryComponent(serial));
  }
  if (pairs.isNotEmpty) {
    builder
      ..write('?')
      ..write(pairs.join('&'));
  }
  return builder.toString();
}

List<FieldIssue> _gs1Issues(Gs1DigitalLinkPayload source) {
  final issues = <FieldIssue>[];
  if (source.gtin.isEmpty) issues.add(_issue('gtin', 'Enter the GTIN.'));
  if (source.domain.isEmpty) {
    issues.add(_issue('domain', 'Enter the resolver domain.'));
  }
  return issues;
}

Gs1DigitalLinkPayload? _gs1Read(String raw) {
  final parsed = Uri.tryParse(raw);
  if (parsed == null || parsed.host.isEmpty) return null;
  final segments = parsed.pathSegments;
  if (segments.length < 2 || segments.first != '01') return null;
  final lot = segments.length >= 4 && segments[2] == '10' ? segments[3] : null;
  final expiryText = parsed.queryParameters['17'];
  final serial = parsed.queryParameters['21'];
  final expiry = expiryText == null ? null : _gs1Date(expiryText);
  if (expiryText != null && expiry == null) return null;
  return Gs1DigitalLinkPayload(
    domain: parsed.host.toLowerCase(),
    expiry: expiry,
    gtin: segments[1],
    lot: lot == null || lot.isEmpty ? null : lot,
    serial: serial == null || serial.isEmpty ? null : serial,
  );
}

DateTime? _gs1Date(String text) {
  final String yearText;
  final String monthText;
  final String dayText;
  var shortYear = false;
  if (text.length == 6) {
    yearText = text.substring(0, 2);
    monthText = text.substring(2, 4);
    dayText = text.substring(4, 6);
    shortYear = true;
  } else if (text.length == 8) {
    yearText = text.substring(0, 4);
    monthText = text.substring(4, 6);
    dayText = text.substring(6, 8);
  } else {
    return null;
  }
  final year = int.tryParse(yearText);
  final month = int.tryParse(monthText);
  final day = int.tryParse(dayText);
  if (year == null || month == null || day == null) return null;
  final fullYear = shortYear ? 2000 + year : year;
  final candidate = DateTime.utc(fullYear, month, day);
  if (candidate.month != month || candidate.day != day) return null;
  return candidate;
}

List<int> _dateAsTuple(DateTime date) {
  final dayOfYear = DateTime.utc(date.year, date.month, date.day)
          .difference(DateTime.utc(date.year, 1, 1))
          .inDays +
      1;
  return <int>[date.year, dayOfYear];
}

DateTime _dateFromTuple(Object? value) {
  if (value is List && value.length >= 2) {
    return DateTime.utc((value[0] as num).toInt(), 1, 1)
        .add(Duration(days: (value[1] as num).toInt() - 1));
  }
  return DateTime.utc(1970);
}

/// A raw byte payload.
final class RawPayload extends QrPayload {
  /// Creates a raw payload.
  const RawPayload(this.data);

  /// The raw bytes.
  final Uint8List data;

  @override
  String serialize() {
    try {
      return utf8.decode(data, allowMalformed: true);
    } on FormatException {
      return '';
    }
  }

  @override
  EncodedPayload encode() {
    final copy = Uint8List.fromList(data);
    return EncodedPayload(data: copy, eciUtf8: _needsEci(copy));
  }

  @override
  @internal
  Map<String, dynamic> toRustJson() => <String, dynamic>{
        'format': 'raw',
        'data': data.toList(growable: false),
      };
}

/// Centralised validation keeps subclass surfaces free of duplicated checks.
class _PayloadValidator {
  static List<FieldIssue> check(QrPayload subject) {
    switch (subject) {
      case UrlPayload():
        return _linkIssues(
          value: subject.url,
          path: 'url',
          hint: 'Enter a URL with a scheme.',
          schemeRequired: true,
        );
      case WifiPayload():
        return _wifiProblem(subject);
      case VcardPayload():
        return _contactProblem(subject.contact);
      case MecardPayload():
        return _contactProblem(subject.contact);
      case EmailPayload():
        return _emailProblem(subject.to);
      case PhonePayload():
        return _textProblem(
          subject.number,
          'number',
          'Enter a phone number.',
        );
      case WhatsappPayload():
        return _digitsProblem(subject.number);
      case GeoPayload():
        return _geoProblem(subject.lat, subject.lon);
      case EventPayload():
        return _eventProblem(subject.event);
      case CryptoPayload():
        return _cryptoIssues(subject);
      case PixPayload():
        return _pixIssues(subject);
      case EpcPayload():
        return _epcIssues(subject);
      case AppStorePayload():
        return _linkIssues(
          value: subject.fallback,
          path: 'fallback',
          hint: 'Enter the fallback URL.',
          schemeRequired: true,
        );
      case Gs1DigitalLinkPayload():
        return _gs1Issues(subject);
      default:
        return const <FieldIssue>[];
    }
  }
}

List<FieldIssue> _wifiProblem(WifiPayload source) {
  final issues = <FieldIssue>[];
  final bytes = utf8.encode(source.ssid).length;
  if (bytes < 1 || bytes > 32) {
    issues.add(_issue('ssid', 'The network name must be 1 to 32 bytes.'));
  }
  final open = source.security == WifiSecurity.nopass;
  final secret = source.password;
  if (!open && (secret == null || secret.isEmpty)) {
    issues.add(_issue('password', 'Enter the network password.'));
  }
  return issues;
}

List<FieldIssue> _contactProblem(Contact source) {
  if (source.lastName.isEmpty && source.firstName.isEmpty) {
    return <FieldIssue>[_issue('contact', 'Enter a name.')];
  }
  return const <FieldIssue>[];
}

List<FieldIssue> _emailProblem(String address) {
  if (!address.contains('@')) {
    return <FieldIssue>[_issue('to', 'Enter an email address.')];
  }
  return const <FieldIssue>[];
}

List<FieldIssue> _textProblem(String value, String path, String hint) {
  if (value.isEmpty) return <FieldIssue>[_issue(path, hint)];
  return const <FieldIssue>[];
}

List<FieldIssue> _digitsProblem(String value) {
  if (_digitsOf(value).isEmpty) {
    return <FieldIssue>[_issue('number', 'Enter a phone number.')];
  }
  return const <FieldIssue>[];
}

List<FieldIssue> _geoProblem(double latitude, double longitude) {
  final issues = <FieldIssue>[];
  if (latitude < -90 || latitude > 90) {
    issues.add(_issue('lat', 'Latitude must be -90 to 90.'));
  }
  if (longitude < -180 || longitude > 180) {
    issues.add(_issue('lon', 'Longitude must be -180 to 180.'));
  }
  return issues;
}

List<FieldIssue> _eventProblem(CalendarEvent source) {
  final issues = <FieldIssue>[];
  if (source.summary.isEmpty) {
    issues.add(_issue('summary', 'Enter an event title.'));
  }
  if (!source.end.isAfter(source.start)) {
    issues.add(_issue('end', 'The end must be after the start.'));
  }
  return issues;
}

/// The single place that maps a text payload to its format and back from the wire.
class _PayloadFactory {
  static QrPayload? decode(String text) {
    if (text.isEmpty) return null;
    for (final rule in _rules) {
      if (!rule.matches(text)) continue;
      final parsed = rule.read(text);
      if (parsed != null) return parsed;
      // Malformed specialised URL forms still fall through to a plain URL, like
      // the editor's fake: the link itself is valid even if the payload kind is not.
      if (text.startsWith('https://') || text.startsWith('http://')) {
        return UrlPayload(text);
      }
      return null;
    }
    return TextPayload(text);
  }

  static final List<_PayloadRule> _rules = <_PayloadRule>[
    _PayloadRule(_prefix('WIFI:'), _wifiRead),
    _PayloadRule(_prefix('BEGIN:VCARD'), VcardPayload.parse),
    _PayloadRule(_prefix('MECARD:'), MecardPayload.parse),
    _PayloadRule(_prefix('mailto:'), EmailPayload.parse),
    _PayloadRule(_prefix('tel:'), PhonePayload._parse),
    _PayloadRule(_prefix('SMSTO:'), SmsPayload.parse),
    _PayloadRule(_prefix('sms:'), SmsPayload.parse),
    _PayloadRule(_prefix('https://wa.me/'), WhatsappPayload.parse),
    _PayloadRule(_prefix('https://api.whatsapp.com/'), WhatsappPayload.parse),
    _PayloadRule(_prefix('geo:'), GeoPayload.parse),
    _PayloadRule(_prefix('BEGIN:VEVENT'), EventPayload.parse),
    _PayloadRule(_prefix('000201'), PixPayload.parse),
    _PayloadRule(_prefix('BCD'), EpcPayload.parse),
    _PayloadRule(_prefix('bitcoin:'), CryptoPayload.parse),
    _PayloadRule(_prefix('ethereum:'), CryptoPayload.parse),
    _PayloadRule(_looksLikeGs1, Gs1DigitalLinkPayload.parse),
    _PayloadRule(_prefix('https://'), _urlRead),
    _PayloadRule(_prefix('http://'), _urlRead),
  ];

  static QrPayload? fromWire(Map<String, dynamic> wire) {
    final kind = wire['format'];
    switch (kind) {
      case 'url':
        return UrlPayload(wire['url'] as String? ?? '');
      case 'text':
        return TextPayload(wire['text'] as String? ?? '');
      case 'wifi':
        return WifiPayload(
          hidden: wire['hidden'] as bool? ?? false,
          password: wire['password'] as String?,
          security: _wifiKind(wire['security']),
          ssid: wire['ssid'] as String? ?? '',
        );
      case 'vcard':
        return VcardPayload(
          contact: _wireContact(wire['contact']),
          version: wire['version'] == 'V4' ? VcardVersion.v4 : VcardVersion.v3,
        );
      case 'mecard':
        return MecardPayload(_wireContact(wire['contact']));
      case 'email':
        return EmailPayload(
          body: wire['body'] as String?,
          subject: wire['subject'] as String?,
          to: wire['to'] as String? ?? '',
        );
      case 'phone':
        return PhonePayload(wire['number'] as String? ?? '');
      case 'sms':
        return SmsPayload(
          message: wire['message'] as String?,
          number: wire['number'] as String? ?? '',
        );
      case 'whatsapp':
        return WhatsappPayload(
          message: wire['message'] as String?,
          number: wire['number'] as String? ?? '',
        );
      case 'geo':
        return GeoPayload(
          lat: (wire['lat'] as num?)?.toDouble() ?? 0,
          lon: (wire['lon'] as num?)?.toDouble() ?? 0,
          query: wire['query'] as String?,
        );
      case 'event':
        return EventPayload(_wireEvent(wire['event']));
      case 'pix':
        return PixPayload(
          amount: _wireAmount(wire['amount']),
          city: wire['city'] as String? ?? '',
          description: wire['description'] as String?,
          key: wire['key'] as String? ?? '',
          name: wire['name'] as String? ?? '',
          txid: wire['txid'] as String?,
        );
      case 'epc':
        return EpcPayload(
          amount: _wireAmount(wire['amount']),
          bic: wire['bic'] as String?,
          iban: wire['iban'] as String? ?? '',
          name: wire['name'] as String? ?? '',
          purpose: wire['purpose'] as String?,
          reference: wire['reference'] as String?,
          text: wire['text'] as String?,
        );
      case 'crypto':
        return CryptoPayload(
          address: wire['address'] as String? ?? '',
          amount: _wireAmount(wire['amount']),
          label: wire['label'] as String?,
          scheme: wire['scheme'] == 'ethereum'
              ? CryptoScheme.ethereum
              : CryptoScheme.bitcoin,
        );
      case 'app-store':
        return AppStorePayload(
          android: wire['android'] as String?,
          fallback: wire['fallback'] as String? ?? '',
          ios: wire['ios'] as String?,
        );
      case 'gs1-digital-link':
        return Gs1DigitalLinkPayload(
          domain: wire['domain'] as String? ?? '',
          expiry:
              wire['expiry'] == null ? null : _dateFromTuple(wire['expiry']),
          gtin: wire['gtin'] as String? ?? '',
          lot: wire['lot'] as String?,
          serial: wire['serial'] as String?,
        );
      case 'raw':
        return RawPayload(_wireBytes(wire['data']));
      default:
        return null;
    }
  }
}

class _PayloadRule {
  const _PayloadRule(this.matches, this.read);

  final bool Function(String) matches;
  final QrPayload? Function(String) read;
}

bool Function(String) _prefix(String head) =>
    (String text) => text.startsWith(head);

bool _looksLikeGs1(String text) {
  if (!text.startsWith('https://')) return false;
  final parsed = Uri.tryParse(text);
  final segments = parsed?.pathSegments ?? const <String>[];
  return segments.length >= 2 && segments.first == '01';
}

QrPayload _urlRead(String text) => UrlPayload(text);

QrPayload? _wifiRead(String text) {
  final bag = _PairBag(text.substring('WIFI:'.length));
  final ssid = bag.first('S');
  if (ssid == null || ssid.isEmpty) return null;
  final mode = (bag.first('T') ?? '').toUpperCase();
  final password = bag.first('P');
  return WifiPayload(
    hidden: (bag.first('H') ?? '').toLowerCase() == 'true',
    password: password == null || password.isEmpty ? null : password,
    security: switch (mode) {
      'WEP' => WifiSecurity.wep,
      'NOPASS' => WifiSecurity.nopass,
      _ => WifiSecurity.wpa,
    },
    ssid: ssid,
  );
}

WifiSecurity _wifiKind(Object? value) => switch (value) {
      'nopass' => WifiSecurity.nopass,
      'wep' => WifiSecurity.wep,
      _ => WifiSecurity.wpa,
    };

Map<String, dynamic> _wireObject(Object? value) =>
    value is Map ? value.cast<String, dynamic>() : <String, dynamic>{};

Contact _wireContact(Object? value) => _contactFrom(_wireObject(value));

CalendarEvent _wireEvent(Object? value) =>
    _calendarFromWire(_wireObject(value));

String? _wireAmount(Object? value) {
  if (value == null) return null;
  final text = value is String ? value : value.toString();
  return text.isEmpty ? null : text;
}

Uint8List _wireBytes(Object? value) {
  if (value is! List) return Uint8List(0);
  final bytes = <int>[];
  for (final item in value) {
    if (item is num) bytes.add(item.toInt());
  }
  return Uint8List.fromList(bytes);
}
