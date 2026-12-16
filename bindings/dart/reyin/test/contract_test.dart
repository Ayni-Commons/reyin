// SPDX-License-Identifier: MIT OR Apache-2.0
// Cross-repository contract test: references every public contract type and member
// of the editor API (reyin_fake @ 3c22104); only the @internal wire helper is not
// referenced. It only uses the package's own imports, so a drop-in swap fails to
// compile here if a signature drifts.
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:reyin/reyin.dart';

/// Compile-time exercise of the document contract.
void exerciseDocuments() {
  final bytes = Uint8List.fromList(const [1, 2, 3]);
  final docs = <Document>[
    Document.bytes(DocumentFormat.pdf, bytes),
    Document.bytes(DocumentFormat.png, bytes),
    Document.bytes(DocumentFormat.jpeg, bytes),
    Document.bytes(DocumentFormat.zpl, bytes),
    Document.bytes(DocumentFormat.raw, bytes),
    Document.bytes(DocumentFormat.text, bytes),
    Document.file('/tmp/label.pdf'),
    Document.file('/tmp/label.png', format: DocumentFormat.png),
    Document.label(LabelDocument.fromJson(_labelJson())),
  ];
  for (final document in docs) {
    final wire = document.toWire();
    expect(wire['kind'], isA<String>());
  }
  expect(DocumentFormat.values.length, 6);

  final bytesDocument = BytesDocument(DocumentFormat.png, bytes);
  expect(bytesDocument.format, DocumentFormat.png);
  expect(bytesDocument.data, bytes);
  final fileDocument =
      FileDocument('/tmp/label.png', format: DocumentFormat.png);
  expect(fileDocument.path, '/tmp/label.png');
  expect(fileDocument.format, DocumentFormat.png);
  final labelDocument = LabelContentDocument(
    LabelDocument.fromJson(_labelJson()),
    records: const [],
    secrets: const {},
  );
  expect(labelDocument.document.id, isNotEmpty);
  expect(labelDocument.records, isEmpty);
  expect(labelDocument.secrets, isEmpty);
}

/// Compile-time exercise of the printer/job/event contract.
void exercisePrinterAndJobs() {
  const address = DeviceAddress(kind: TransportKind.usb, address: 'usb:1:2');
  const info = PrinterInfo(
    id: 'p',
    name: 'Printer',
    profileId: 'zebra',
    address: address,
    state: PrinterState.idle,
    needsSetup: true,
    lastSeen: null,
  );
  expect(info.address.kind, TransportKind.usb);
  expect(info.needsSetup, isTrue);
  expect(info.lastSeen, isNull);
  const languages = <PrintLanguage>[
    PrintLanguage.zpl,
    PrintLanguage.tspl,
    PrintLanguage.epl,
    PrintLanguage.cpcl,
    PrintLanguage.escpos,
    PrintLanguage.dymo,
    PrintLanguage.brotherQl,
    PrintLanguage.brotherPt,
    PrintLanguage.niimbot,
    PrintLanguage.catPrinter,
    PrintLanguage.ipp,
  ];
  expect(languages.toSet(), PrintLanguage.values.toSet());
  const transports = <TransportKind>[
    TransportKind.usb,
    TransportKind.bluetoothClassic,
    TransportKind.ble,
    TransportKind.tcp,
    TransportKind.simulator,
    TransportKind.ipp,
  ];
  expect(transports.toSet(), TransportKind.values.toSet());
  const printerStates = <PrinterState>[
    PrinterState.idle,
    PrinterState.processing,
    PrinterState.stopped,
  ];
  expect(printerStates.toSet(), PrinterState.values.toSet());

  final reasons = <PrinterStateReason>{
    const MediaEmpty(),
    const MediaNeeded(),
    const MediaJam(),
    const MediaLow(),
    const CoverOpen(),
    const MarkerSupplyEmpty(),
    const MarkerSupplyLow(),
    const HeadTooHot(),
    const PausedReason(),
    const OfflineReason(),
    const MediaNotAuthorized(),
    const CutterError(),
    const OtherReason('unknown'),
  };
  final status = PrinterStatus(
    state: PrinterState.processing,
    reasons: reasons,
    media: const LoadedMedia(
      size: MediaSize(width: 50000),
      tracking: MediaTracking.gap,
    ),
    labelsPrinted: 1,
    batchRemaining: 2,
    pageCompleted: true,
  );
  expect(status.reasons, isNotEmpty);

  final capabilities = Capabilities(
    resolutions: const [Dpi(x: 203, y: 203)],
    maxWidthDots: 800,
    minLengthUm: 1000,
    maxLengthUm: 100000,
    labelModes: const [LabelMode.tear_off, LabelMode.peel_off],
    mediaTracking: const [MediaTracking.gap],
    printMethods: const [PrintMethod.direct_thermal],
    darknessPct: const IntRange(min: 0, max: 100, defaultValue: 50),
    speedIpsX10: const IntRange(min: 10, max: 100, defaultValue: 40),
    tearOffset: const IntRange(min: 0, max: 10, defaultValue: 0),
    mediaOffset: null,
    rolls: const [RollMain(), RollIndex(index: 1), RollAuto()],
    features: const {Feature.cutter, Feature.gap_sensor},
    bidirectional: true,
  );
  expect(capabilities.features, isNotEmpty);

  final origins = <JobOrigin>[
    const ApiOrigin(),
    const IppOrigin(jobId: 1, user: 'u'),
    const CliOrigin(),
    const SyncOrigin(device: 'd'),
  ];
  final pauseReasons = <PauseReason>[
    PrinterPauseReason([const MediaEmpty()]),
    const OfflinePauseReason(),
    const HostRestartedPauseReason(),
    const NeedsUserPauseReason(from: 1, to: 2),
    const SecretsNotRetainedPauseReason(),
    const ExpiredPauseReason(),
    const UserHoldPauseReason(),
  ];
  expect(origins, isNotEmpty);
  expect(pauseReasons, isNotEmpty);

  final now = DateTime.now();
  final jobInfo = JobInfo(
    id: 'j',
    printerId: 'p',
    state: JobState.paused,
    title: 't',
    origin: origins.first,
    created: now,
    updated: now,
    pauseReason: pauseReasons.first,
    labelsTotal: 10,
    labelsSent: 1,
    labelsConfirmed: 1,
    error: ErrorCode.transportTimeout,
  );
  expect(jobInfo.id, 'j');
  const jobStates = <JobState>[
    JobState.pending,
    JobState.processing,
    JobState.paused,
    JobState.reconnecting,
    JobState.held,
    JobState.completed,
    JobState.canceled,
    JobState.failed,
  ];
  expect(jobStates.toSet(), JobState.values.toSet());
  expect(JobState.values.where((state) => state.isTerminal).length, 3);
  const severities = <IssueSeverity>[
    IssueSeverity.info,
    IssueSeverity.warning,
    IssueSeverity.error,
  ];
  expect(severities.toSet(), IssueSeverity.values.toSet());

  final events = <ReyinEvent>[
    PrinterAddedEvent(info),
    const PrinterRemovedEvent('p'),
    PrinterStatusEvent('p', status),
    JobQueuedEvent(jobInfo),
    JobProgressEvent(jobInfo),
    JobPausedEvent(jobInfo, const OfflinePauseReason()),
    JobResumedEvent(jobInfo),
    JobReconnectingEvent(jobInfo),
    JobCompletedEvent(jobInfo),
    JobFailedEvent(jobInfo, ErrorCode.internal),
    JobCanceledEvent(jobInfo),
  ];
  expect(events, hasLength(11));

  const config = ReyinConfig(
    autoAdvanceJobs: false,
    jobStep: Duration(seconds: 1),
    discoveryDelay: Duration(seconds: 1),
  );
  expect(config.autoAdvanceJobs, isFalse);
  expect(config.jobStep, const Duration(seconds: 1));
  expect(config.discoveryDelay, const Duration(seconds: 1));

  const error = ReyinException(
    code: ErrorCode.mediaEmpty,
    message: 'No media',
    retryable: false,
  );
  expect(error.code, ErrorCode.mediaEmpty);
  expect(error.message, 'No media');
  expect(error.retryable, isFalse);
  expect(error.toString(), contains('E_MEDIA_EMPTY'));

  final filter = JobFilter(
    printerId: 'p',
    states: const [JobState.completed],
    limit: 5,
    before: 'cursor',
  );
  expect(filter.limit, 5);
  expect(filter.before, 'cursor');
  final resumes = <ResumeFrom>[
    const ResumeFirstUnconfirmed(),
    const ResumeLabel(7),
    const ResumeSkip(),
  ];
  expect(resumes, hasLength(3));
}

/// Compile-time exercise of the preview, IPP, template and QR contract.
void exerciseServices() {
  final preview = PreviewResult(
    raster: Uint8List(8),
    widthDots: 8,
    heightDots: 8,
    dpi: 203,
    warnings: const [
      LayoutWarning(message: 'w', severity: LayoutWarningSeverity.warning),
    ],
    elementBoxes: const [
      ElementBox(
        elementId: 'e',
        xDots: 0,
        yDots: 0,
        widthDots: 1,
        heightDots: 1,
      ),
    ],
  );
  const warningSeverities = <LayoutWarningSeverity>[
    LayoutWarningSeverity.info,
    LayoutWarningSeverity.warning,
    LayoutWarningSeverity.error,
  ];
  expect(warningSeverities.toSet(), LayoutWarningSeverity.values.toSet());
  expect(preview.bytesPerRow, 1);
  expect(preview.isBlack(0, 0), isFalse);

  const form = FormSchema(fields: [
    FormField(
      key: 'name',
      kind: VariableKindText(maxLen: 10),
      label: 'Name',
      required: true,
      options: [],
    ),
  ]);
  expect(form.fields.single.isSecret, isFalse);
  final issues = <TemplateIssue>[
    const TemplateIssue(field: 'f', message: 'm'),
    const TemplateIssue(
      field: 'f',
      message: 'm',
      severity: IssueSeverity.warning,
    ),
  ];
  expect(issues, hasLength(2));
  final outcome = ResolveOutcome(
    labels: [LabelDocument.fromJson(_labelJson())],
    countersUsed: const {'counter': 1},
    countersNext: const {'counter': 2},
    containsSecrets: true,
  );
  expect(outcome.labels, hasLength(1));
  final table = ImportTable(
    headers: const ['a'],
    rows: const [
      ['1'],
    ],
    sheetNames: const ['Sheet1'],
  );
  expect(table.sheetNames, isNotEmpty);
  final info = TemplateInfo(
    id: 'builtin:shipping-4x6',
    name: 'Shipping',
    description: 'd',
    category: 'shipping',
  );
  expect(info.category, 'shipping');

  const config = IppConfig(
    name: 'Reyin',
    port: 8631,
    bindAddress: '127.0.0.1',
    adminRequiresLocalUser: true,
  );
  final queue = QueueInfo(
    name: 'q',
    printerId: 'p',
    resourcePath: '/printers/q',
    shared: config.adminRequiresLocalUser,
  );
  expect(queue.shared, isTrue);

  final encoded = EncodedPayload(data: Uint8List.fromList([1]), eciUtf8: false);
  final fit = FitRequest(
    payload: encoded,
    areaWidthDots: 100,
    areaHeightDots: 100,
    dpi: 203,
    eccMin: Ecc.m,
    minModuleUm: 400,
    version: 2,
    logo: const LogoSpec.square(1000),
    structured: const TextPayload('hello'),
  );
  expect(fit.areaWidthDots, 100);
  expect(fit.logo!.widthUm, 1000);
  expect(fit.logo!.heightUm, 1000);
  const larger = LargerAreaSuggestion(123);
  expect(larger.minSideUm, 123);
  const matrix = QrMatrix(
    version: 1,
    size: 2,
    modules: <bool>[true, false, false, true],
  );
  expect(matrix.module(0, 0), isTrue);
  expect(matrix.module(1, 0), isFalse);
  final results = <FitResult>[
    QrFits(
      version: 1,
      ecc: Ecc.m,
      moduleDots: 2,
      moduleUm: 250,
      sizeUm: 10000,
      symbol: matrix,
    ),
    const QrFitsOnlyAtL([ShorterFormatSuggestion('text')]),
    const QrTooLarge(bytesOver: 3, suggestions: [LargerAreaSuggestion(100)]),
  ];
  expect(results, hasLength(3));
  const suggestions = <Suggestion>[
    DropFieldsSuggestion(['a']),
    HigherDpiSuggestion(300),
  ];
  expect(suggestions, hasLength(2));
  const verify = VerifyResult(ok: false, failures: ['f']);
  expect(verify.ok, isFalse);
}

/// Compile-time exercise of the QR payload hierarchy.
void exercisePayloads() {
  final payloads = <QrPayload>[
    const UrlPayload('https://example.com'),
    const TextPayload('text'),
    const WifiPayload(ssid: 's', security: WifiSecurity.wpa, password: 'p'),
    const VcardPayload(
      version: VcardVersion.v4,
      contact: Contact(firstName: 'A', lastName: 'B'),
    ),
    const MecardPayload(Contact(firstName: 'A', lastName: 'B')),
    const EmailPayload(to: 'a@b.c', subject: 's', body: 'b'),
    const PhonePayload('+1'),
    const SmsPayload(number: '+1', message: 'm'),
    const WhatsappPayload(number: '1', message: 'm'),
    const GeoPayload(lat: 1, lon: 2, query: 'q'),
    EventPayload(
      CalendarEvent(
        summary: 's',
        start: DateTime.utc(2026),
        end: DateTime.utc(2026, 1, 2),
      ),
    ),
    const PixPayload(key: 'k', name: 'n', city: 'c', amount: '1.00'),
    const EpcPayload(name: 'n', iban: 'IBAN', amount: '1.00'),
    const CryptoPayload(
      scheme: CryptoScheme.bitcoin,
      address: 'bc1',
      amount: '1',
    ),
    const AppStorePayload(ios: '1', android: 'a', fallback: 'https://x'),
    Gs1DigitalLinkPayload(
      gtin: '01',
      domain: 'id.example.com',
      expiry: DateTime.utc(2027),
    ),
    RawPayload(Uint8List.fromList(const [1, 2])),
  ];
  const wifiModes = <WifiSecurity>[
    WifiSecurity.nopass,
    WifiSecurity.wep,
    WifiSecurity.wpa,
  ];
  expect(wifiModes.toSet(), WifiSecurity.values.toSet());
  const vcardVersions = <VcardVersion>[VcardVersion.v3, VcardVersion.v4];
  expect(vcardVersions.toSet(), VcardVersion.values.toSet());
  const cryptoSchemes = <CryptoScheme>[
    CryptoScheme.bitcoin,
    CryptoScheme.ethereum,
  ];
  expect(cryptoSchemes.toSet(), CryptoScheme.values.toSet());
  expect(payloads, hasLength(17));
  expect(QrPayload.escape('a;b'), isNotEmpty);
  expect(QrPayload.unescape(QrPayload.escape('a;b,c:d"e')), 'a;b,c:d"e');
  expect(QrPayload.splitFields('a;b;c'), hasLength(3));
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
  expect(parsers, hasLength(12));
  const contact = Contact(
    firstName: 'A',
    lastName: 'B',
    organization: 'Org',
    title: 'Title',
    phones: ['1'],
    emails: ['a@b.c'],
    urls: ['https://x'],
    addresses: ['addr'],
    note: 'note',
  );
  expect(contact.organization, 'Org');
  expect(contact.phones, ['1']);
  expect(contact.emails, ['a@b.c']);
  expect(contact.urls, ['https://x']);
  expect(contact.addresses, ['addr']);
  expect(contact.note, 'note');
  const urlPayload = UrlPayload('https://example.com');
  expect(urlPayload.url, 'https://example.com');
  const wifi = WifiPayload(
    ssid: 's',
    security: WifiSecurity.wpa,
    password: 'p',
    hidden: true,
  );
  expect(wifi.hidden, isTrue);
  const pix = PixPayload(
    key: 'k',
    name: 'n',
    city: 'c',
    amount: '1.00',
    txid: 'tx',
  );
  expect(pix.txid, 'tx');
  const epc = EpcPayload(
    bic: 'BIC',
    name: 'n',
    iban: 'IBAN',
    purpose: 'GDDS',
    reference: 'ref',
  );
  expect(epc.bic, 'BIC');
  expect(epc.purpose, 'GDDS');
  expect(epc.reference, 'ref');
  final gs1 = Gs1DigitalLinkPayload(
    gtin: '01',
    domain: 'd.example',
    lot: 'LOT',
    expiry: DateTime.utc(2027),
    serial: 'SER',
  );
  expect(gs1.lot, 'LOT');
  expect(gs1.serial, 'SER');
  final event = EventPayload(
    CalendarEvent(
      summary: 's',
      start: DateTime.utc(2026),
      end: DateTime.utc(2026, 1, 2),
      location: 'here',
    ),
  );
  expect(event.event.location, 'here');
  for (final payload in payloads) {
    final text = payload.serialize();
    final encoded = payload.encode();
    expect(text, isA<String>());
    expect(encoded.data, isNotEmpty);
    expect(payload.validate(), isA<List<FieldIssue>>());
    final parsed = QrPayload.parse(text);
    expect(parsed, isNotNull,
        reason: 'round-trip ' + payload.runtimeType.toString());
  }
  expect(QrPayload.parse(''), isNull);
  expect(QrPayload.fromRustJson({'format': 'text', 'text': 'x'}),
      isA<TextPayload>());
}

/// Compile-time exercise of the sync contract.
void exerciseSync() {
  const workspace = WorkspaceInfo(
    id: 'w',
    name: 'Workspace',
    deviceId: 'd',
    isAdmin: true,
  );
  expect(workspace.isAdmin, isTrue);
  const join = JoinRequest(
    deviceId: 'd',
    deviceName: 'Device',
    verificationCode: '123456',
  );
  expect(join.verificationCode, '123456');
  final meta = ItemMeta(
    id: 'i',
    kind: ItemKind.label,
    name: 'Label',
    updated: DateTime.now(),
  );
  expect(meta.revision, 1);
  const itemKinds = <ItemKind>[
    ItemKind.label,
    ItemKind.template,
    ItemKind.mediaProfile,
    ItemKind.deviceProfile,
    ItemKind.settings,
    ItemKind.asset,
    ItemKind.directory,
  ];
  expect(itemKinds.toSet(), ItemKind.values.toSet());
  final revision = Revision(
    id: 'i',
    revision: 1,
    deviceId: 'd',
    updated: DateTime.now(),
  );
  expect(revision.revision, 1);
  const directory = DirectoryEntry(
    name: 'root',
    kind: ItemKind.directory,
    itemId: 'item',
    children: [],
  );
  expect(directory.kind, ItemKind.directory);
  expect(directory.itemId, 'item');
  final syncEvents = <SyncEvent>[
    const SyncConnected(workspace),
    const SyncJoinRequested(join),
    const SyncDisconnected(),
    const SyncJoinRequested(join),
    SyncItemChanged(meta),
    const SyncDeviceRevoked('d'),
    const SyncJoinApproved('d'),
  ];
  expect(
    syncEvents.whereType<SyncJoinRequested>().first.request.deviceId,
    'd',
  );
}

/// Compile-time exercise of the manager classes. Never invoked at runtime.
void exerciseManager(
    Reyin reyin,
    Printer printer,
    Job job,
    Renderer renderer,
    Templates templates,
    Qr qr,
    IppServerHandle ipp,
    SyncClient sync,
    KeyStore keyStore,
    ReyinConfig config) {
  keyStore.load('n');
  keyStore.store('n', Uint8List(0));
  keyStore.delete('n');
  expect(config.simulator, isFalse);
  reyin.discover();
  expect(reyin.printers, isA<List<PrinterInfo>>());
  reyin.printer('p');
  expect(reyin.events, isA<Stream<ReyinEvent>>());
  reyin.jobs(const JobFilter());
  reyin.job('j');
  reyin.startIppServer(const IppConfig());
  expect(reyin.sync, anyOf(isNull, isA<SyncClient>()));
  expect(reyin.renderer, isA<Renderer>());
  expect(reyin.templates, isA<Templates>());
  expect(reyin.qr, isA<Qr>());
  reyin.dispose();
  expect(printer.info, isA<PrinterInfo>());
  expect(printer.capabilities, isA<Capabilities>());
  printer.status();
  printer.submit(
      Document.bytes(DocumentFormat.png, Uint8List(0)), const PrintOptions());
  printer.applySettings(const PrintOptions());
  printer.setMedia(const RollMain(), MediaProfile.fromJson(_mediaJson()));
  expect(printer.activeMedia(const RollMain()),
      anyOf(isNull, isA<MediaProfile>()));
  printer.calibrate();
  printer.identify();
  expect(job.id, isA<String>());
  job.info();
  expect(job.events, isA<Stream<ReyinEvent>>());
  job.cancel();
  job.hold();
  job.release();
  job.resume(const ResumeFirstUnconfirmed());
  renderer.layoutPreview(
    LabelDocument.fromJson(_labelJson()),
    MediaProfile.fromJson(_mediaJson()),
  );
  templates.check(LabelDocument.fromJson(_labelJson()));
  templates.form(LabelDocument.fromJson(_labelJson()));
  templates.resolve(LabelDocument.fromJson(_labelJson()), const []);
  templates.importTable(Uint8List(0), fileName: 'a.csv');
  expect(templates.builtins(), isA<List<TemplateInfo>>());
  templates.builtin('builtin:shipping-4x6');
  expect(qr.validate(const TextPayload('x')), isA<List<FieldIssue>>());
  expect(qr.parse('text'), isA<QrPayload?>());
  qr.fit(FitRequest(
    payload: EncodedPayload(data: Uint8List(0)),
    areaWidthDots: 10,
    areaHeightDots: 10,
    dpi: 203,
  ));
  qr.bestFit(FitRequest(
    payload: EncodedPayload(data: Uint8List(0)),
    areaWidthDots: 10,
    areaHeightDots: 10,
    dpi: 203,
  ));
  qr.verify(
    LabelDocument.fromJson(_labelJson()),
    'qr',
    MediaProfile.fromJson(_mediaJson()),
  );
  qr.toSvg(const TextPayload('x'), Ecc.m);
  qr.toPng(const TextPayload('x'), Ecc.m, dpi: 203, moduleMm: 1);
  expect(ipp.queues, isA<List<QueueInfo>>());
  ipp.setShared('p', true);
  ipp.stop();
  sync.connect(Uri.parse('wss://hub'));
  sync.pair(Uri.parse('reyin-pair:v1'));
  expect(sync.verificationCode, isA<String?>());
  sync.createPairingOffer();
  expect(sync.pendingJoins, isA<List<JoinRequest>>());
  sync.approveJoin(const JoinRequest(
    deviceId: 'd',
    deviceName: 'D',
    verificationCode: '1',
  ));
  sync.rejectJoin(const JoinRequest(
    deviceId: 'd',
    deviceName: 'D',
    verificationCode: '1',
  ));
  sync.revokeDevice('d');
  expect(sync.items(), isA<List<ItemMeta>>());
  sync.get<LabelDocument>('i');
  sync.put(LabelDocument.fromJson(_labelJson()));
  expect(sync.history('i'), isA<List<Revision>>());
  sync.restore('i', '1');
  expect(sync.directory, isA<List<DirectoryEntry>>());
  expect(sync.events, isA<Stream<SyncEvent>>());
}

Map<String, dynamic> _labelJson() => {
      'schemaVersion': 1,
      'id': '01JABCDEFGHJKMNPQRSTVWXYZ0',
      'name': 'label',
      'media': {
        'size': {'width': 50000, 'length': 30000},
        'kind': 'die-cut',
        'dpi': 'use-printer',
      },
      'meta': {
        'created': '2026-01-01T00:00:00Z',
        'modified': '2026-01-01T00:00:00Z',
      },
    };

Map<String, dynamic> _mediaJson() => {
      'schemaVersion': 1,
      'id': 'media',
      'name': 'media',
      'kind': 'die-cut',
      'size': {'width': 50000, 'length': 30000},
      'labelsAcross': 1,
      'columnGap': 0,
      'cornerRadius': 0,
      'margins': {'top': 0, 'right': 0, 'bottom': 0, 'left': 0},
      'dpi': 'use-printer',
      'options': {},
    };

void main() {
  test('contract declarations compile and payloads round-trip', () {
    exerciseDocuments();
    exercisePrinterAndJobs();
    exerciseServices();
    exercisePayloads();
    exerciseSync();
    expect(Reyin.init, isNotNull);
    expect(ErrorCode.values, hasLength(25));
    const codes = <ErrorCode>[
      ErrorCode.mediaEmpty,
      ErrorCode.coverOpen,
      ErrorCode.ribbonOut,
      ErrorCode.printerOffline,
      ErrorCode.printerNotFound,
      ErrorCode.jobNotFound,
      ErrorCode.transportTimeout,
      ErrorCode.transportGone,
      ErrorCode.transportBusy,
      ErrorCode.transportPipe,
      ErrorCode.permissionRequired,
      ErrorCode.unsupportedOption,
      ErrorCode.unsupportedFormat,
      ErrorCode.invalidDocument,
      ErrorCode.documentTooLarge,
      ErrorCode.qrDoesNotFit,
      ErrorCode.qrVerifyFailed,
      ErrorCode.profileNotFound,
      ErrorCode.driverNotFound,
      ErrorCode.journal,
      ErrorCode.sync,
      ErrorCode.auth,
      ErrorCode.internal,
      ErrorCode.insecureChannel,
      ErrorCode.closed,
    ];
    expect(codes.toSet(), ErrorCode.values.toSet());
    for (final code in ErrorCode.values) {
      expect(code.code, startsWith('E_'));
    }
    expect(ErrorCode.fromWire('E_QR_DOES_NOT_FIT'), ErrorCode.qrDoesNotFit);
  });

  test('a channel refusal keeps its own error code (CH-12)', () {
    // The glue returns E_INSECURE_CHANNEL for sync.connect, sync.pair and the
    // IPP bind; it must not collapse into E_INTERNAL.
    expect(
      ErrorCode.fromWire('E_INSECURE_CHANNEL'),
      ErrorCode.insecureChannel,
    );
    expect(ErrorCode.insecureChannel.code, 'E_INSECURE_CHANNEL');
    expect(ErrorCode.fromWire('E_NOT_A_CODE'), ErrorCode.internal);
  });

  test('a closed handle keeps its own error code', () {
    // The glue returns E_CLOSED for any call after the manager closed; it must
    // not collapse into E_INTERNAL.
    expect(ErrorCode.fromWire('E_CLOSED'), ErrorCode.closed);
    expect(ErrorCode.closed.code, 'E_CLOSED');
  });
}
