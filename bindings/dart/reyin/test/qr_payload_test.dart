import 'dart:typed_data';

import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:reyin/reyin.dart';
import 'package:reyin/src/native.dart';

Map<String, dynamic> _json(QrPayload payload) => payload.toRustJson();

void expectRoundTrip(QrPayload payload) {
  final text = payload.serialize();
  final parsed = QrPayload.parse(text);
  expect(parsed, isNotNull, reason: 'parse ' + payload.runtimeType.toString());
  expect(parsed.runtimeType, payload.runtimeType);
  expect(parsed!.serialize(), text);
  expect(_json(parsed), equals(_json(payload)));
}

List<QrPayload> samplePayloads() => <QrPayload>[
      const UrlPayload('https://example.com/labels?q=1'),
      const TextPayload('hello, world'),
      const WifiPayload(
        ssid: 'Cafe;Guest',
        security: WifiSecurity.wpa,
        password: 'p:a,ss"word',
        hidden: true,
      ),
      const WifiPayload(ssid: 'Open', security: WifiSecurity.nopass),
      const VcardPayload(
        version: VcardVersion.v4,
        contact: Contact(
          firstName: 'Ada',
          lastName: 'Lovelace',
          organization: 'Analytical Engine',
          title: 'Programmer',
          phones: ['+5511999999999'],
          emails: ['ada@example.com'],
          urls: ['https://example.com/ada'],
          addresses: ['12 Bridge Street'],
          note: 'First programmer',
        ),
      ),
      const MecardPayload(
        Contact(
          firstName: 'Grace',
          lastName: 'Hopper',
          phones: ['+15551234567'],
          emails: ['grace@example.com'],
          urls: ['https://example.com/grace'],
          addresses: ['1 Navy Way'],
        ),
      ),
      const EmailPayload(
        to: 'labels@example.com',
        subject: 'Label order',
        body: 'Please print 2 labels',
      ),
      const PhonePayload('+5511987654321'),
      const SmsPayload(number: '+5511987654321', message: 'On my way'),
      const WhatsappPayload(number: '5511987654321', message: 'Ola'),
      const GeoPayload(lat: -23.550520, lon: -46.633308, query: 'Praca'),
      EventPayload(
        CalendarEvent(
          summary: 'Print review',
          start: DateTime.utc(2026, 3, 1, 9, 30),
          end: DateTime.utc(2026, 3, 1, 10, 0),
          utc: true,
          location: 'Studio',
          description: 'Check colours',
        ),
      ),
      const PixPayload(
        key: 'ada@example.com',
        name: 'Ada Lovelace',
        city: 'LONDON',
        amount: '12.50',
        txid: 'REYIN123',
        description: 'Invoice 1',
      ),
      const EpcPayload(
        bic: 'BNPAFRPP',
        name: 'Ada Lovelace',
        iban: 'FR7630006000011234567890189',
        amount: '12.50',
        purpose: 'GDDS',
        reference: 'INV-1',
      ),
      const CryptoPayload(
        scheme: CryptoScheme.bitcoin,
        address: 'bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq',
        amount: '0.001',
        label: 'Donation',
      ),
      const CryptoPayload(
        scheme: CryptoScheme.ethereum,
        address: '0x0000000000000000000000000000000000000000',
        amount: '1000',
      ),
      Gs1DigitalLinkPayload(
        gtin: '09501101530003',
        domain: 'id.example.com',
        lot: 'LOT-1',
        expiry: DateTime.utc(2027, 1, 31),
        serial: 'SER-42',
      ),
    ];

void main() {
  test('every payload round-trips through serialize and parse', () {
    for (final payload in samplePayloads()) {
      expectRoundTrip(payload);
    }
  });

  test('GS1 expiry serializes as YYMMDD and round-trips', () {
    final payload = Gs1DigitalLinkPayload(
      gtin: '09501101530003',
      domain: 'id.example.com',
      expiry: DateTime.utc(2027, 1, 31),
    );
    final text = payload.serialize();
    expect(text, contains('17=270131'));
    final parsed = QrPayload.parse(text);
    expect(parsed, isA<Gs1DigitalLinkPayload>());
    expect(
        (parsed! as Gs1DigitalLinkPayload).expiry, DateTime.utc(2027, 1, 31));
    expect(_json(parsed), equals(_json(payload)));
  });

  test('malformed payloads return null instead of throwing', () {
    const malformed = <String>[
      'BCD',
      'BEGIN:VCARD',
      'WIFI:T:WPA;;',
      'geo:not,a,position',
      'geo:1',
      'tel:',
      '000201',
      'MECARD:N',
      'BEGIN:VEVENT\nSUMMARY:missing times\nEND:VEVENT',
    ];
    for (final text in malformed) {
      expect(() => QrPayload.parse(text), returnsNormally, reason: text);
      expect(QrPayload.parse(text), isNull, reason: text);
    }
  });

  test('EPC accepts a minimal 7-line payload without a RangeError', () {
    const minimal = 'BCD\n002\n1\nSCT\nBIC\nName\nIBAN';
    final parsed = QrPayload.parse(minimal);
    expect(parsed, isA<EpcPayload>());
    expect((parsed! as EpcPayload).amount, isNull);
  });

  test('app-store payload keeps its wire shape', () {
    const payload = AppStorePayload(
      ios: '12345',
      android: 'com.example.app',
      fallback: 'https://example.com/app',
    );
    expect(payload.serialize(), 'https://example.com/app');
    expect(payload.validate(), isEmpty);
    expect(_json(payload)['format'], 'app-store');
  });

  test('ECI flag is set for non-ASCII payloads only', () {
    expect(const TextPayload('hello').encode().eciUtf8, isFalse);
    expect(const TextPayload('cafe\u0301').encode().eciUtf8, isTrue);
    expect(const TextPayload('caf\u00e9').encode().eciUtf8, isTrue);
  });

  test('Pix TLV parsing is UTF-8 byte-length aware', () {
    const payload = PixPayload(
      key: 'ada@example.com',
      name: 'Jos\u00e9',
      city: 'S\u00e3o Paulo',
      amount: '1.00',
    );
    final parsed = QrPayload.parse(payload.serialize());
    expect(parsed, isA<PixPayload>());
    expect((parsed! as PixPayload).name, 'Jos\u00e9');
    expect((parsed as PixPayload).city, 'S\u00e3o Paulo');
    expect(_json(parsed), equals(_json(payload)));
  });

  test('event payload serializes in the RFC 5545 format the engine parses', () {
    final payload = EventPayload(
      CalendarEvent(
        summary: 'Design; review, done',
        start: DateTime.utc(2026, 3, 1, 9, 30),
        end: DateTime.utc(2026, 3, 1, 10, 0),
        utc: true,
        location: 'Studio, 1st floor',
      ),
    );
    final text = payload.serialize();
    expect(RegExp(r'DTSTART:\d{8}T\d{6}Z').hasMatch(text), isTrue,
        reason: text);
    expect(text, contains('SUMMARY:Design\\; review\\, done'));
    final parsed = QrPayload.parse(text);
    expect(parsed, isA<EventPayload>());
    expect((parsed! as EventPayload).event.summary, 'Design; review, done');
  });

  test('floating events keep their wall time in the wire form', () {
    final floating = DateTime(2026, 3, 1, 9, 30);
    final payload = EventPayload(
      CalendarEvent(
        summary: 'Floating',
        start: floating,
        end: floating.add(const Duration(minutes: 30)),
      ),
    );
    final wire = payload.toRustJson();
    final start = (wire['event'] as Map)['start'] as List<dynamic>;
    expect(start[2], 9);
    expect(start[3], 30);
    final text = payload.serialize();
    expect(text, contains('DTSTART:20260301T093000'));
    expect(text, isNot(contains('T093000Z')));
  });

  test('EPC reference and text are mutually exclusive', () {
    const payload = EpcPayload(
      name: 'Ada',
      iban: 'FR7630006000011234567890189',
      reference: 'INV-1',
      text: 'Invoice one',
    );
    expect(payload.validate(), isNotEmpty);
    expect(() => payload.toRustJson(), throwsArgumentError);
  });

  test('GS1 rejects impossible dates and falls through to a URL', () {
    // The GS1 parser itself refuses the impossible date.
    expect(
      Gs1DigitalLinkPayload.parse(
        'https://id.example.com/01/09501101530003?17=271331',
      ),
      isNull,
    );
    expect(
      Gs1DigitalLinkPayload.parse(
        'https://id.example.com/01/09501101530003?17=270231',
      ),
      isNull,
    );
    // QrPayload.parse treats the string as a normal URL, matching the fake.
    expect(
      QrPayload.parse('https://id.example.com/01/09501101530003?17=271331'),
      isA<UrlPayload>(),
    );
    expect(
      QrPayload.parse('https://id.example.com/01/09501101530003?17=270231'),
      isA<UrlPayload>(),
    );
    final valid =
        QrPayload.parse('https://id.example.com/01/09501101530003?17=270131');
    expect(valid, isA<Gs1DigitalLinkPayload>());
    expect((valid! as Gs1DigitalLinkPayload).expiry, DateTime.utc(2027, 1, 31));
  });

  test('the public escaping helpers round-trip', () {
    const raw = 'a;b,c:d"e\\f';
    final escaped = QrPayload.escape(raw);
    expect(QrPayload.unescape(escaped), raw);
    final fields = QrPayload.splitFields('a\\;b;c');
    expect(fields, hasLength(2));
    expect(QrPayload.unescape(fields.first), 'a;b');
  });

  test('every payload wire form is accepted by the Rust engine', () {
    final dir = Directory.systemTemp.createTempSync('reyin-payload-');
    final channel = createManager(
      jsonEncode({'dataDir': dir.path, 'mode': 'simulator'}),
    );
    try {
      final wirePayloads = <QrPayload>[
        ...samplePayloads(),
        const AppStorePayload(
          ios: '12345',
          android: 'com.example.app',
          fallback: 'https://example.com/app',
        ),
        RawPayload(Uint8List.fromList(const [0x41, 0x42])),
      ];
      for (final payload in wirePayloads) {
        final issues = channel.callSync('qrValidate', {
          'payload': payload.toRustJson(),
        });
        expect(issues, isA<List<dynamic>>(),
            reason: payload.runtimeType.toString());
        for (final issue in issues as List<dynamic>) {
          final map = (issue as Map).cast<String, dynamic>();
          expect(map['severity'], isNot('error'),
              reason: payload.runtimeType.toString());
        }
      }
      final eventText = EventPayload(
        CalendarEvent(
          summary: 'Engine event',
          start: DateTime.utc(2026, 3, 1, 9, 30),
          end: DateTime.utc(2026, 3, 1, 10),
          utc: true,
        ),
      ).serialize();
      final parsed = channel.callSync('qrParse', {'text': eventText});
      expect((parsed as Map)['format'], 'event');
    } finally {
      channel.free();
      dir.deleteSync(recursive: true);
    }
  });

  test('calendar and GS1 dates use the local Y/M/D for day-of-year', () {
    int dayOfYear(int year, int month, int day) =>
        DateTime.utc(year, month, day)
            .difference(DateTime.utc(year, 1, 1))
            .inDays +
        1;
    final expectedMarchFirst = dayOfYear(2026, 3, 1);
    final expectedJanuaryEnd = dayOfYear(2027, 1, 31);
    expect(expectedMarchFirst, 60);
    expect(expectedJanuaryEnd, 31);
    // Local 00:30 under a positive offset: the UTC instant is the previous day in
    // some zones, so the wire must use the local calendar date fields.
    final floating = DateTime(2026, 3, 1, 0, 30);
    final event = EventPayload(
      CalendarEvent(
        summary: 'Local date',
        start: floating,
        end: floating.add(const Duration(hours: 1)),
      ),
    );
    final start = (event.toRustJson()['event'] as Map)['start'] as List;
    expect(start[1], expectedMarchFirst);
    expect(start[0], 2026);
    expect(start[2], 0);
    expect(start[3], 30);
    // Local midnight GS1 expiry must stay on its calendar day.
    final gs1 = Gs1DigitalLinkPayload(
      gtin: '09501101530003',
      domain: 'id.example.com',
      expiry: DateTime(2027, 1, 31),
    );
    final expiry = gs1.toRustJson()['expiry'] as List;
    expect(expiry[1], expectedJanuaryEnd);
    expect(expiry[0], 2027);
  });

  test('URL-shaped inputs fall through to UrlPayload', () {
    final whatsapp = QrPayload.parse(
      'https://api.whatsapp.com/send?phone=123',
    );
    expect(whatsapp, isA<UrlPayload>());
    expect((whatsapp! as UrlPayload).url,
        'https://api.whatsapp.com/send?phone=123');
    final gs1WithBadDate =
        QrPayload.parse('https://id.example.com/01/09501101530003?17=271331');
    expect(gs1WithBadDate, isA<UrlPayload>());
  });

  test('EPC uses the Rust single-remittance-line layout', () {
    const reference = EpcPayload(
      bic: 'BNPAFRPP',
      name: 'Ada Lovelace',
      iban: 'FR7630006000011234567890189',
      amount: '12.50',
      purpose: 'GDDS',
      reference: 'INV-1',
    );
    expect(
      reference.serialize(),
      'BCD\n002\n1\nSCT\nBNPAFRPP\nAda Lovelace\n'
      'FR7630006000011234567890189\nEUR12.50\nGDDS\nINV-1',
    );
    const text = EpcPayload(
      name: 'Ada',
      iban: 'FR7630006000011234567890189',
      text: 'Invoice one',
    );
    expect(
      text.serialize(),
      'BCD\n002\n1\nSCT\n\nAda\nFR7630006000011234567890189\n\n\nInvoice one',
    );
    final parsed = QrPayload.parse(text.serialize());
    expect(parsed, isA<EpcPayload>());
    expect((parsed! as EpcPayload).reference, 'Invoice one');
    expect((parsed as EpcPayload).text, isNull);
    const both = EpcPayload(
      name: 'Ada',
      iban: 'FR7630006000011234567890189',
      reference: 'INV-1',
      text: 'Invoice one',
    );
    expect(() => both.serialize(), throwsArgumentError);
  });

  test('malformed Pix input returns null instead of throwing', () {
    expect(() => QrPayload.parse('0002012601\u00e9'), returnsNormally);
    expect(QrPayload.parse('0002012601\u00e9'), isNull);
  });

  test('iCalendar escaping preserves literal backslash-n and newline escapes',
      () {
    const literal = r'literal \n slot';
    final literalEvent = EventPayload(
      CalendarEvent(
        summary: literal,
        start: DateTime.utc(2026, 3, 1, 9),
        end: DateTime.utc(2026, 3, 1, 10),
        utc: true,
      ),
    );
    final literalParsed = QrPayload.parse(literalEvent.serialize());
    expect((literalParsed! as EventPayload).event.summary, literal);
    final newlineEvent = EventPayload(
      CalendarEvent(
        summary: 'first\nsecond',
        start: DateTime.utc(2026, 3, 1, 9),
        end: DateTime.utc(2026, 3, 1, 10),
        utc: true,
      ),
    );
    final newlineParsed = QrPayload.parse(newlineEvent.serialize());
    expect((newlineParsed! as EventPayload).event.summary, 'first\nsecond');
  });

  test('Pix validate flags fields that cannot fit one EMV field', () {
    final oversized = PixPayload(
      key: List.filled(100, 'x').join(),
      name: 'Ada',
      city: 'London',
    );
    expect(oversized.validate(), isNotEmpty);
    expect(() => oversized.serialize(), throwsArgumentError);
  });

  test('public static parsers return null on short or garbage input', () {
    final parsers = <QrPayload? Function(String)>[
      WifiPayload.parse,
      VcardPayload.parse,
      MecardPayload.parse,
      EmailPayload.parse,
      SmsPayload.parse,
      WhatsappPayload.parse,
      GeoPayload.parse,
      EventPayload.parse,
      PixPayload.parse,
      EpcPayload.parse,
      CryptoPayload.parse,
      Gs1DigitalLinkPayload.parse,
    ];
    for (final parse in parsers) {
      for (final bad in <String>['', 'x', 'WIFI', 'MECARD:', '000201', 'BCD']) {
        expect(() => parse(bad), returnsNormally, reason: bad);
        expect(parse(bad), isNull, reason: bad);
      }
    }
  });

  test('vCard text escapes CR/LF and round-trips a newline note', () {
    const payload = VcardPayload(
      version: VcardVersion.v4,
      contact: Contact(
        firstName: 'Ada',
        lastName: 'Lovelace',
        note: 'first\nsecond',
      ),
    );
    final text = payload.serialize();
    expect(text, contains(r'NOTE:first\nsecond'));
    expect(text.split('NOTE:').last.split('\r\n').first, isNot(contains('\n')));
    final parsed = QrPayload.parse(text);
    expect(parsed, isA<VcardPayload>());
    expect((parsed! as VcardPayload).contact.note, 'first\nsecond');
  });

  test('app-store and raw payloads round-trip through their wire form', () {
    const app = AppStorePayload(
      ios: '12345',
      android: 'com.example.app',
      fallback: 'https://example.com/app',
    );
    final appBack = QrPayload.fromRustJson(app.toRustJson());
    expect(appBack, isA<AppStorePayload>());
    expect(appBack!.toRustJson(), app.toRustJson());
    final raw = RawPayload(Uint8List.fromList(const [0x41, 0x00, 0x42]));
    final rawBack = QrPayload.fromRustJson(raw.toRustJson());
    expect(rawBack, isA<RawPayload>());
    expect((rawBack! as RawPayload).data, raw.data);
  });

  test('raw bytes keep their value and ECI hint', () {
    final payload = RawPayload(Uint8List.fromList(const [0x00, 0xff, 0x41]));
    expect(payload.encode().data, payload.data);
    expect(payload.encode().eciUtf8, isTrue);
    expect(_json(payload)['data'], [0, 255, 65]);
  });
}
