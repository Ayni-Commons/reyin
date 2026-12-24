// SPDX-License-Identifier: MIT OR Apache-2.0
// Convert the Rust glue wire JSON to the editor-contract Dart types.
import 'dart:typed_data';

import 'package:reyin_types/reyin_types.dart' as t;

import 'api/documents.dart';
import 'api/errors.dart';
import 'api/ipp.dart';
import 'api/jobs.dart';
import 'api/printer.dart';
import 'api/preview.dart';
import 'api/qr_fit.dart';
import 'api/qr_payload.dart';
import 'api/sync.dart';
import 'api/templates.dart';

int _int(Object? value, [int fallback = 0]) {
  if (value is num) return value.toInt();
  return fallback;
}

int? _intOrNull(Object? value) => value is num ? value.toInt() : null;

String _string(Object? value, [String fallback = '']) =>
    value is String ? value : fallback;

DateTime _date(Object? value) =>
    DateTime.tryParse(value is String ? value : '')?.toLocal() ??
    DateTime.fromMillisecondsSinceEpoch(0, isUtc: true).toLocal();

List<String> _strings(Object? value) => (value as List<dynamic>? ?? const [])
    .map((item) => item as String)
    .toList(growable: false);

/// Map one printer-info wire object.
PrinterInfo printerInfoFromWire(Map<String, dynamic> json) {
  final address =
      (json['address'] as Map?)?.cast<String, dynamic>() ?? const {};
  return PrinterInfo(
    id: _string(json['id']),
    name: _string(json['name']),
    profileId: _string(json['profileId']),
    address: DeviceAddress(
      kind: _transportKind(_string(address['kind'])),
      address: _string(address['address']),
    ),
    state: _printerState(_string(json['state'])),
    needsSetup: json['needsSetup'] as bool? ?? false,
    lastSeen: json['lastSeen'] == null ? null : _date(json['lastSeen']),
  );
}

TransportKind _transportKind(String code) {
  switch (code) {
    case 'usb':
      return TransportKind.usb;
    case 'bt-classic':
      return TransportKind.bluetoothClassic;
    case 'ble':
      return TransportKind.ble;
    case 'tcp':
      return TransportKind.tcp;
    case 'ipp':
      return TransportKind.ipp;
    default:
      return TransportKind.simulator;
  }
}

PrinterState _printerState(String code) {
  switch (code) {
    case 'processing':
      return PrinterState.processing;
    case 'stopped':
      return PrinterState.stopped;
    default:
      return PrinterState.idle;
  }
}

/// Map the status reason keywords to the sealed contract reasons.
Set<PrinterStateReason> reasonsFromWire(Object? value) {
  final reasons = <PrinterStateReason>{};
  for (final keyword in _strings(value)) {
    reasons.add(switch (keyword) {
      'media-empty' => const MediaEmpty(),
      'media-needed' => const MediaNeeded(),
      'media-jam' => const MediaJam(),
      'media-low' => const MediaLow(),
      'cover-open' => const CoverOpen(),
      'marker-supply-empty' => const MarkerSupplyEmpty(),
      'marker-supply-low' => const MarkerSupplyLow(),
      'head-too-hot' => const HeadTooHot(),
      'paused' => const PausedReason(),
      'offline' => const OfflineReason(),
      'media-not-authorized' => const MediaNotAuthorized(),
      'cutter-error' => const CutterError(),
      _ => OtherReason(keyword),
    });
  }
  return reasons;
}

/// Map one printer status.
PrinterStatus statusFromWire(Map<String, dynamic> json) {
  final media = (json['media'] as Map?)?.cast<String, dynamic>();
  LoadedMedia? loaded;
  if (media != null) {
    final width = _intOrNull(media['width']);
    final length = _intOrNull(media['length']);
    final tracking = media['tracking'] as String?;
    loaded = LoadedMedia(
      size: width == null ? null : t.MediaSize(width: width, length: length),
      tracking: tracking == null
          ? null
          : t.MediaTracking.values.firstWhere(
              (value) => value.name == tracking,
              orElse: () => t.MediaTracking.gap,
            ),
    );
  }
  return PrinterStatus(
    state: _printerState(_string(json['state'])),
    reasons: reasonsFromWire(json['reasons']),
    media: loaded,
    labelsPrinted: _intOrNull(json['labelsPrinted']),
    batchRemaining: _intOrNull(json['batchRemaining']),
    pageCompleted: json['pageCompleted'] as bool? ?? false,
  );
}

/// Map one capabilities object.
Capabilities capabilitiesFromWire(Map<String, dynamic> json) {
  t.IntRange range(Object? value) {
    final map = (value as Map?)?.cast<String, dynamic>() ?? const {};
    return t.IntRange(
      min: _int(map['min']),
      max: _int(map['max']),
      defaultValue: _int(map['default']),
    );
  }

  t.IntRange? optionalRange(Object? value) =>
      value == null ? null : range(value);

  return Capabilities(
    resolutions: (json['resolutions'] as List<dynamic>? ?? const [])
        .map((value) => t.Dpi.fromJson((value as Map).cast<String, dynamic>()))
        .toList(growable: false),
    maxWidthDots: _int(json['maxWidth']),
    minLengthUm: _int(json['minLength']),
    maxLengthUm: _int(json['maxLength']),
    labelModes: _strings(json['labelModes'])
        .map((name) => t.LabelMode.values.firstWhere(
              (value) => value.name == name.replaceAll('-', '_'),
              orElse: () => t.LabelMode.tear_off,
            ))
        .toList(growable: false),
    mediaTracking: _strings(json['mediaTracking'])
        .map((name) => t.MediaTracking.values.firstWhere(
              (value) => value.name == name,
              orElse: () => t.MediaTracking.gap,
            ))
        .toList(growable: false),
    printMethods: _strings(json['printMethods'])
        .map((name) => t.PrintMethod.values.firstWhere(
              (value) => value.name == name.replaceAll('-', '_'),
              orElse: () => t.PrintMethod.direct_thermal,
            ))
        .toList(growable: false),
    darknessPct: range(json['darknessPct']),
    speedIpsX10: range(json['speedIpsX10']),
    tearOffset: optionalRange(json['tearOffset']),
    mediaOffset: optionalRange(json['mediaOffset']),
    rolls: (json['rolls'] as List<dynamic>? ?? const [])
        .map(t.Roll.fromJson)
        .toList(growable: false),
    features: _strings(json['features'])
        .map((name) => t.Feature.values.firstWhere(
              (value) => value.name == name,
              orElse: () => t.Feature.status_query,
            ))
        .toSet(),
    bidirectional: json['bidirectional'] as bool? ?? false,
  );
}

/// Map one pause-reason wire object.
PauseReason? pauseReasonFromWire(Object? value) {
  if (value is! Map) return null;
  final pause = value.cast<String, dynamic>();
  return switch (_string(pause['kind'])) {
    'printer' => PrinterPauseReason(
        reasonsFromWire(pause['reasons']).toList(growable: false),
      ),
    'needs-user' => NeedsUserPauseReason(
        from: _int(pause['doubtfulFrom']),
        to: _int(pause['doubtfulTo']),
      ),
    'host-restarted' => const HostRestartedPauseReason(),
    'secrets-not-retained' => const SecretsNotRetainedPauseReason(),
    'expired' => const ExpiredPauseReason(),
    'user-hold' => const UserHoldPauseReason(),
    _ => const OfflinePauseReason(),
  };
}

/// Map one job snapshot.
JobInfo jobInfoFromWire(Map<String, dynamic> json) {
  final pauseReason = pauseReasonFromWire(json['pauseReason']);
  final origin = (json['origin'] as Map?)?.cast<String, dynamic>() ?? const {};
  final jobOrigin = switch (_string(origin['kind'])) {
    'ipp' => IppOrigin(
        jobId: _int(origin['jobId']),
        user: origin['user'] as String?,
      ),
    'cli' => const CliOrigin(),
    'sync' => SyncOrigin(device: _string(origin['device'])),
    _ => const ApiOrigin(),
  };
  return JobInfo(
    id: _string(json['id']),
    printerId: _string(json['printer']),
    state: _jobState(_string(json['state'])),
    title: _string(json['title']),
    origin: jobOrigin,
    created: _date(json['created']),
    updated: _date(json['updated']),
    pauseReason: pauseReason,
    labelsTotal: _intOrNull(json['labelsTotal']),
    labelsSent: _int(json['labelsSent']),
    labelsConfirmed: _int(json['labelsConfirmed']),
    error: json['error'] == null
        ? null
        : ErrorCode.fromWire(json['error'] as String?),
  );
}

JobState _jobState(String code) => JobState.values.firstWhere(
      (value) => value.name == code,
      orElse: () => JobState.pending,
    );

/// The wire filter object.
Map<String, dynamic> jobFilterToWire(JobFilter filter) => {
      if (filter.printerId != null) 'printer': filter.printerId,
      'states':
          filter.states.map((state) => state.name).toList(growable: false),
      'limit': filter.limit,
      if (filter.before != null) 'before': filter.before,
    };

/// The wire resume request.
Map<String, dynamic> resumeToWire(ResumeFrom from) => switch (from) {
      ResumeFirstUnconfirmed() => const {'from': 'first-unconfirmed'},
      ResumeSkip() => const {'from': 'skip'},
      ResumeLabel(:final label) => {
          'from': {'label': label},
        },
    };

/// A label document with QR payload objects replaced by their reyin-qr JSON.
Map<String, dynamic> labelToWire(t.LabelDocument document) =>
    (_deepToWire(document.toJson()) as Map).cast<String, dynamic>();

Object? _deepToWire(Object? value) {
  if (value is QrPayload) return value.toRustJson();
  if (value is Map) {
    return {
      for (final entry in value.entries)
        entry.key.toString(): _deepToWire(entry.value),
    };
  }
  if (value is List) return value.map(_deepToWire).toList(growable: false);
  return value;
}

/// Convert a label-document wire object back, restoring QR payload classes.
t.LabelDocument labelFromWire(Map<String, dynamic> json) {
  final copy = Map<String, dynamic>.from(json);
  copy['elements'] = _elementsFromWire(copy['elements']);
  return t.LabelDocument.fromJson(copy);
}

List<Object?> _elementsFromWire(Object? value) {
  final elements = value as List<dynamic>? ?? const [];
  return elements.map((element) {
    if (element is! Map) return element;
    final map = element.cast<String, dynamic>();
    if (map['type'] == 'qr' && map['payload'] is Map) {
      map['payload'] = QrPayload.fromRustJson(
        (map['payload'] as Map).cast<String, dynamic>(),
      );
    }
    if (map['type'] == 'group') {
      map['children'] = _elementsFromWire(map['children']);
    }
    return map;
  }).toList(growable: false);
}

/// Map one renderer preview.
PreviewResult previewFromWire(Map<String, dynamic> json, Uint8List raster) {
  final dpi = (json['dpi'] as Map?)?.cast<String, dynamic>() ?? const {};
  return PreviewResult(
    raster: raster,
    widthDots: _int(json['widthDots']),
    heightDots: _int(json['heightDots']),
    dpi: _int(dpi['x'], 203),
    warnings: (json['warnings'] as List<dynamic>? ?? const [])
        .map(
            (value) => _warningFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false),
    elementBoxes:
        (json['elementBoxes'] as List<dynamic>? ?? const []).map((value) {
      final box = (value as Map).cast<String, dynamic>();
      return ElementBox(
        elementId: _string(box['id']),
        xDots: _int(box['x']),
        yDots: _int(box['y']),
        widthDots: _int(box['w']),
        heightDots: _int(box['h']),
      );
    }).toList(growable: false),
  );
}

LayoutWarning _warningFromWire(Map<String, dynamic> json) {
  final element = json['element'] as String?;
  final type = _string(json['type']);
  final message = switch (type) {
    'outside-safe-area' =>
      'Element ' + (element ?? '') + ' is outside the safe area.',
    'outside-head' =>
      'Element ' + (element ?? '') + ' extends past the print head.',
    'text-cut-off' => 'Text in ' +
        (element ?? '') +
        ' runs past the label edge and is cut off.',
    'text-shrunk' => 'Text in ' +
        (element ?? '') +
        ' was shrunk to ' +
        (json['toPt']?.toString() ?? '') +
        ' pt.',
    'barcode-module-rounded' => 'Barcode module in ' +
        (element ?? '') +
        ' was rounded to ' +
        (json['toDots']?.toString() ?? '') +
        ' dots.',
    'quiet-zone-overlap' => 'The quiet zone of ' +
        (element ?? '') +
        ' overlaps ' +
        (json['other'] ?? '') +
        '.',
    'qr-low-error-correction' => 'The QR code in ' +
        (element ?? '') +
        ' uses error correction ' +
        (json['used'] ?? '').toString().toUpperCase() +
        '; it may not scan.',
    'qr-dense' => 'The QR code in ' +
        (element ?? '') +
        ' has small modules (' +
        (json['moduleDots']?.toString() ?? '') +
        ' dots); it may not scan from a thermal printer.',
    'missing-glyph' => 'Text in ' +
        (element ?? '') +
        ' uses a character the current font set cannot draw.',
    _ => 'Layout warning.',
  };
  return LayoutWarning(
    message: message,
    severity: type.startsWith('outside') || type == 'text-cut-off'
        ? LayoutWarningSeverity.error
        : LayoutWarningSeverity.warning,
    elementId: element,
  );
}

/// Map template-check findings.
List<TemplateIssue> templateIssuesFromWire(Object? value) =>
    (value as List<dynamic>? ?? const []).map((item) {
      final json = (item as Map).cast<String, dynamic>();
      return TemplateIssue(
        field: _string(json['path']),
        message: _string(json['message']),
        severity: _issueSeverity(_string(json['severity'])),
      );
    }).toList(growable: false);

IssueSeverity _issueSeverity(String code) => switch (code) {
      'info' => IssueSeverity.info,
      'warning' => IssueSeverity.warning,
      _ => IssueSeverity.error,
    };

/// Map the generated form schema.
FormSchema formSchemaFromWire(Map<String, dynamic> json) => FormSchema(
      fields: (json['fields'] as List<dynamic>? ?? const []).map((item) {
        final field = (item as Map).cast<String, dynamic>();
        final kind =
            (field['kind'] as Map?)?.cast<String, dynamic>() ?? const {};
        return FormField(
          key: _string(field['key']),
          kind: variableKindFromWire(kind),
          label: _string(field['label']),
          required: field['required'] as bool? ?? false,
          defaultValue: field['default'],
          options: _strings(kind['options']),
        );
      }).toList(growable: false),
    );

/// Map one reyin-model variable kind.
t.VariableKind variableKindFromWire(Map<String, dynamic> json) {
  final type = _string(json['type']);
  switch (type) {
    case 'text':
      return t.VariableKindText(maxLen: _intOrNull(json['maxLen']));
    case 'multiline':
      return t.VariableKindMultiline(maxLen: _intOrNull(json['maxLen']));
    case 'number':
      return t.VariableKindNumber(pattern: json['pattern'] as String?);
    case 'date':
      return t.VariableKindDate(rule: json['rule'] as String?);
    case 'counter':
      return t.VariableKindCounter(
        start: _int(json['start']),
        step: _int(json['step']),
        pad: _int(json['pad']),
      );
    case 'choice':
      return t.VariableKindChoice(options: _strings(json['options']));
    case 'boolean':
      return const t.VariableKindBoolean();
    case 'image':
      return const t.VariableKindImage();
    case 'secret':
      return t.VariableKindSecret(
          multiline: json['multiline'] as bool? ?? false);
    default:
      return const t.VariableKindQr();
  }
}

/// Map the resolve outcome.
ResolveOutcome resolveOutcomeFromWire(Map<String, dynamic> json) {
  final counters = <String, int>{};
  final countersJson = json['countersNext'];
  if (countersJson is Map) {
    for (final entry in countersJson.entries) {
      counters[entry.key.toString()] = _int(entry.value);
    }
  }
  final used = <String, int>{};
  for (final row in json['countersUsed'] as List<dynamic>? ?? const []) {
    final pair = row as List<dynamic>;
    used[pair[0] as String] = _int(pair[1]);
  }
  return ResolveOutcome(
    labels: (json['labels'] as List<dynamic>? ?? const [])
        .map((value) => labelFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false),
    countersUsed: used,
    countersNext: counters,
    containsSecrets: json['containsSecrets'] as bool? ?? false,
  );
}

/// Map an imported table.
ImportTable importTableFromWire(
  Map<String, dynamic> json,
  String fileName,
  String? sheet,
) {
  final lower = fileName.toLowerCase();
  final xlsx = lower.endsWith('.xlsx') || lower.endsWith('.xlsm');
  return ImportTable(
    headers: _strings(json['headers']),
    rows: (json['rows'] as List<dynamic>? ?? const [])
        .map(_strings)
        .toList(growable: false),
    sheetNames: xlsx ? [sheet ?? 'Sheet1'] : const [],
  );
}

/// Map one built-in template entry.
TemplateInfo templateInfoFromWire(Map<String, dynamic> json) {
  final id = _string(json['id']);
  String category = 'general';
  if (id.contains('shipping')) {
    category = 'shipping';
  } else if (id.contains('wifi') || id.contains('password')) {
    category = 'network';
  } else if (id.contains('product') || id.contains('price')) {
    category = 'retail';
  }
  return TemplateInfo(
    id: id,
    name: _string(json['name']),
    description: _string(json['description']),
    category: category,
  );
}

/// Map one QR fit result.
FitResult fitResultFromWire(Map<String, dynamic> json) {
  final kind = _string(json['kind']);
  final suggestions = (json['suggestions'] as List<dynamic>? ?? const [])
      .map((value) =>
          _suggestionFromWire((value as Map).cast<String, dynamic>()))
      .toList(growable: false);
  if (kind == 'fits') {
    final symbol =
        (json['symbol'] as Map?)?.cast<String, dynamic>() ?? const {};
    return QrFits(
      version: _int(json['version']),
      ecc: _ecc(_string(json['ecc'])),
      moduleDots: _int(json['moduleDots']),
      moduleUm: _int(json['moduleUm']),
      sizeUm: _int(json['sizeUm']),
      symbol: QrMatrix(
        version: _int(symbol['version']),
        size: _int(symbol['size']),
        modules: (symbol['modules'] as List<dynamic>? ?? const [])
            .map((value) => value == true)
            .toList(growable: false),
      ),
    );
  }
  if (kind == 'fitsOnlyAtL') return QrFitsOnlyAtL(suggestions);
  return QrTooLarge(
    bytesOver: _int(json['bytesOver']),
    suggestions: suggestions,
  );
}

t.Ecc _ecc(String code) => switch (code) {
      'l' => t.Ecc.l,
      'q' => t.Ecc.q,
      'h' => t.Ecc.h,
      _ => t.Ecc.m,
    };

Suggestion _suggestionFromWire(Map<String, dynamic> json) {
  switch (_string(json['kind'])) {
    case 'shorterFormat':
      return ShorterFormatSuggestion(_string(json['format']));
    case 'dropFields':
      return DropFieldsSuggestion(_strings(json['fields']));
    case 'largerArea':
      return LargerAreaSuggestion(_int(json['minSideUm']));
    default:
      return HigherDpiSuggestion(_int(json['dpi']));
  }
}

/// Map a QR verification result.
VerifyResult verifyResultFromWire(Map<String, dynamic> json) {
  final ok = json['ok'] as bool? ?? false;
  final failure = (json['failure'] as Map?)?.cast<String, dynamic>();
  if (ok || failure == null) return VerifyResult(ok: ok);
  final variant = _string(failure['variant']);
  final message = failure['kind'] == 'undecodable'
      ? 'The rendered symbol does not decode (' + variant + ').'
      : 'The rendered symbol decodes to different content (' + variant + ').';
  return VerifyResult(ok: false, failures: [message]);
}

/// Map IPP queue descriptions.
List<QueueInfo> queuesFromWire(Object? value) =>
    (value as List<dynamic>? ?? const []).map((item) {
      final json = (item as Map).cast<String, dynamic>();
      final slug = _string(json['slug']);
      return QueueInfo(
        name: _string(json['name']),
        printerId: _string(json['id']),
        resourcePath: '/printers/' + slug,
        shared: json['shared'] as bool? ?? false,
      );
    }).toList(growable: false);

/// Map sync workspace information.
WorkspaceInfo workspaceFromWire(Map<String, dynamic> json) => WorkspaceInfo(
      id: _string(json['id']),
      name: _string(json['name'], 'Reyin workspace'),
      deviceId: _string(json['deviceId']),
      isAdmin: json['isAdmin'] as bool? ?? false,
    );

/// Map one pending join.
JoinRequest joinFromWire(Map<String, dynamic> json) => JoinRequest(
      deviceId: _string(json['deviceId']),
      deviceName: _string(json['deviceName']),
      verificationCode: _string(json['verificationCode']),
    );

ItemKind _itemKind(String code) => switch (code) {
      'template' => ItemKind.template,
      'media' => ItemKind.mediaProfile,
      'device-profile' => ItemKind.deviceProfile,
      'printer-settings' => ItemKind.settings,
      'folder' => ItemKind.directory,
      'asset' => ItemKind.asset,
      _ => ItemKind.label,
    };

/// The wire keyword of a contract item kind.
String itemKindToWire(ItemKind kind) => switch (kind) {
      ItemKind.label => 'label',
      ItemKind.template => 'template',
      ItemKind.mediaProfile => 'media',
      ItemKind.deviceProfile => 'device-profile',
      ItemKind.settings => 'printer-settings',
      ItemKind.asset => 'asset',
      ItemKind.directory => 'folder',
    };

/// Map one item metadata object.
ItemMeta itemMetaFromWire(Map<String, dynamic> json) => ItemMeta(
      id: _string(json['id']),
      kind: _itemKind(_string(json['kind'])),
      name: _string(json['name']),
      updated: _date(json['updated']),
      revision: _int(json['revision'], 1),
      containsSecrets: json['containsSecrets'] as bool? ?? false,
    );

/// Map one revision.
Revision revisionFromWire(Map<String, dynamic> json) => Revision(
      id: _string(json['id']),
      revision: _int(json['revision']),
      deviceId: _string(json['deviceId']),
      updated: _date(json['updated']),
    );

/// Map one directory entry.
DirectoryEntry directoryEntryFromWire(Map<String, dynamic> json) =>
    DirectoryEntry(
      name: _string(json['name']),
      kind: _itemKind(_string(json['kind'])),
      itemId: json['itemId'] as String?,
      children: (json['children'] as List<dynamic>? ?? const [])
          .map((value) =>
              directoryEntryFromWire((value as Map).cast<String, dynamic>()))
          .toList(growable: false),
    );

/// The runtime format tag of a document for the glue ABI.
String? documentFormatWire(DocumentFormat format) => switch (format) {
      DocumentFormat.pdf => 'pdf',
      DocumentFormat.png => 'png',
      DocumentFormat.jpeg => 'jpeg',
      DocumentFormat.zpl => 'zpl',
      DocumentFormat.raw => 'raw',
      DocumentFormat.text => null,
    };
