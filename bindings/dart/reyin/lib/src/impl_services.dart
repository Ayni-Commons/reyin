// SPDX-License-Identifier: MIT OR Apache-2.0
// Concrete Renderer, Templates, Qr, IppServerHandle and SyncClient over the glue ABI.
import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:meta/meta.dart';
import 'package:reyin_types/reyin_types.dart' as t;

import 'api/errors.dart';
import 'api/ipp.dart';
import 'api/preview.dart';
import 'api/printer.dart';
import 'api/qr_fit.dart';
import 'api/qr_payload.dart';
import 'api/sync.dart';
import 'api/templates.dart';
import 'impl_reyin.dart';
import 'mapping.dart';

/// The label renderer: the preview is the exact print raster.
class Renderer {
  @internal
  Renderer(this._reyin);

  final Reyin _reyin;

  /// Lays out [doc] for [media] and returns the exact 1-bit preview.
  Future<PreviewResult> layoutPreview(
    t.LabelDocument doc,
    t.MediaProfile media, {
    PrinterInfo? printer,
  }) async {
    final result = await _reyin.invoke('layoutPreview', {
      'document': labelToWire(doc),
      'media': media.toJson(),
      if (printer != null) 'printer': printer.id,
    });
    final json = (result as Map).cast<String, dynamic>();
    final raster = base64Decode(json['raster'] as String? ?? '');
    return previewFromWire(json, Uint8List.fromList(raster));
  }
}

/// Template checks, forms, merges and table import.
class Templates {
  @internal
  Templates(this._reyin);

  final Reyin _reyin;

  /// Diagnostics for [template].
  List<TemplateIssue> check(t.LabelDocument template) => templateIssuesFromWire(
        _reyin
            .invokeSync('templatesCheck', {'template': labelToWire(template)}),
      );

  /// The form describing the template's variables.
  FormSchema form(t.LabelDocument template) => formSchemaFromWire(
        (_reyin.invokeSync('templatesForm', {
          'template': labelToWire(template),
        }) as Map)
            .cast<String, dynamic>(),
      );

  /// Merges [records] into labels.
  Future<ResolveOutcome> resolve(
    t.LabelDocument template,
    List<Map<String, Object?>> records, {
    Map<String, Uint8List> secrets = const {},
  }) async {
    final result = await _reyin.invoke('templatesResolve', {
      'template': labelToWire(template),
      'records': records,
      'secrets': {
        for (final entry in secrets.entries)
          entry.key: base64Encode(entry.value),
      },
    });
    return resolveOutcomeFromWire((result as Map).cast<String, dynamic>());
  }

  /// Parses a CSV table (XLSX import is temporarily disabled; export CSV).
  Future<ImportTable> importTable(
    Uint8List bytes, {
    required String fileName,
    String? sheet,
  }) async {
    final result = await _reyin.invoke('templatesImportTable', {
      'data': base64Encode(bytes),
      'fileName': fileName,
      if (sheet != null) 'sheet': sheet,
    });
    return importTableFromWire(
      (result as Map).cast<String, dynamic>(),
      fileName,
      sheet,
    );
  }

  /// The built-in template catalog.
  List<TemplateInfo> builtins() {
    final result = _reyin.invokeSync('templatesBuiltins', const {});
    return (result as List<dynamic>)
        .map((value) =>
            templateInfoFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false);
  }

  /// One built-in template by id.
  t.LabelDocument builtin(String id) {
    final result = _reyin.invokeSync('templatesBuiltin', {'id': id});
    return labelFromWire((result as Map).cast<String, dynamic>());
  }
}

/// The structured QR helpers.
class Qr {
  @internal
  Qr(this._reyin);

  final Reyin _reyin;

  /// Validation issues for [payload].
  List<FieldIssue> validate(QrPayload payload) => payload.validate();

  /// Parses [text] into a payload, or returns null.
  QrPayload? parse(String text) {
    final result = _reyin.invokeSync('qrParse', {'text': text});
    if (result == null) return null;
    return QrPayload.fromRustJson((result as Map).cast<String, dynamic>());
  }

  /// Fits [request] at the requested minimum ECC.
  FitResult fit(FitRequest request) => _fit(request, preferHigherEcc: false);

  /// Fits [request], optionally preferring a higher ECC when it still fits.
  FitResult bestFit(FitRequest request, {bool preferHigherEcc = true}) =>
      _fit(request, preferHigherEcc: preferHigherEcc);

  FitResult _fit(FitRequest request, {required bool preferHigherEcc}) {
    final encoded = request.payload;
    final result = _reyin.invokeSync(
      preferHigherEcc ? 'qrBestFit' : 'qrFit',
      {
        'data': base64Encode(encoded.data),
        'eciUtf8': encoded.eciUtf8,
        'areaWidth': request.areaWidthDots,
        'areaHeight': request.areaHeightDots,
        'dpi': {'x': request.dpi, 'y': request.dpi},
        'eccMin': request.eccMin.name,
        'minModuleUm': request.minModuleUm,
        if (request.version != null) 'version': request.version,
        if (request.logo != null)
          'logo': {
            'widthUm': request.logo!.widthUm,
            'heightUm': request.logo!.heightUm,
          },
        if (preferHigherEcc) 'preferHigherEcc': true,
      },
    );
    return fitResultFromWire((result as Map).cast<String, dynamic>());
  }

  /// Verifies the QR element in a resolved label.
  Future<VerifyResult> verify(
    t.LabelDocument resolved,
    String elementId,
    t.MediaProfile media,
  ) async {
    final result = await _reyin.invoke('qrVerify', {
      'document': labelToWire(resolved),
      'elementId': elementId,
      'media': media.toJson(),
    });
    return verifyResultFromWire((result as Map).cast<String, dynamic>());
  }

  /// Renders [payload] as an SVG.
  String toSvg(
    QrPayload payload,
    t.Ecc ecc, {
    double modulePx = 4,
    int quiet = 4,
  }) {
    final encoded = payload.encode();
    final result = _reyin.invokeSync('qrSvg', {
      'data': base64Encode(encoded.data),
      'eciUtf8': encoded.eciUtf8,
      'ecc': ecc.name,
      'modulePx': modulePx,
      'quiet': quiet,
    });
    return result as String;
  }

  /// Renders [payload] as a 1-bit PNG.
  Uint8List toPng(
    QrPayload payload,
    t.Ecc ecc, {
    required int dpi,
    required double moduleMm,
  }) {
    final encoded = payload.encode();
    final result = _reyin.invokeSync('qrPng', {
      'data': base64Encode(encoded.data),
      'eciUtf8': encoded.eciUtf8,
      'ecc': ecc.name,
      'dpi': dpi,
      'moduleMm': moduleMm,
    });
    return Uint8List.fromList(
      base64Decode(((result as Map)['png'] as String?) ?? ''),
    );
  }
}

/// A running in-app IPP server.
class IppServerHandleImpl implements IppServerHandle {
  @internal
  IppServerHandleImpl(this._reyin, List<QueueInfo> queues)
      : _baseQueues = List<QueueInfo>.of(queues);

  final Reyin _reyin;
  final List<QueueInfo> _baseQueues;
  final Map<String, bool> _sharing = <String, bool>{};
  var _stopped = false;

  @override
  List<QueueInfo> get queues {
    if (_stopped) return const <QueueInfo>[];
    return List<QueueInfo>.unmodifiable(<QueueInfo>[
      for (final queue in _baseQueues)
        QueueInfo(
          name: queue.name,
          printerId: queue.printerId,
          resourcePath: queue.resourcePath,
          shared: _sharing[queue.printerId] ?? queue.shared,
        ),
    ]);
  }

  @override
  Future<void> setShared(String printerId, bool shared) async {
    await _reyin.invoke('ippSetShared', {
      'printerId': printerId,
      'shared': shared,
    });
    _sharing[printerId] = shared;
  }

  @override
  Future<void> stop() async {
    if (_stopped) return;
    await _reyin.invoke('ippStop', const {});
    _stopped = true;
    _baseQueues.clear();
    _sharing.clear();
  }
}

/// The sync client for one workspace.
class SyncClientImpl implements SyncClient {
  @internal
  SyncClientImpl(this._reyin) {
    _reyin.syncEvents.listen(_onSyncEvent);
  }

  final Reyin _reyin;
  final StreamController<SyncEvent> _events =
      StreamController<SyncEvent>.broadcast(sync: true);
  final Set<String> _seenJoins = {};
  WorkspaceInfo? _workspace;

  @override
  Future<void> connect(Uri hub) async {
    final result = await _reyin.invoke('syncConnect', {'hub': hub.toString()});
    _workspace = workspaceFromWire((result as Map).cast<String, dynamic>());
    _events.add(SyncConnected(_workspace!));
    _reportSkippedItems();
    _refreshJoins();
  }

  @override
  Future<WorkspaceInfo> pair(Uri pairingUri) async {
    final result = await _reyin.invoke('syncPair', {
      'pairingUri': pairingUri.toString(),
    });
    _workspace = workspaceFromWire((result as Map).cast<String, dynamic>());
    _events.add(SyncConnected(_workspace!));
    _reportSkippedItems();
    _refreshJoins();
    return _workspace!;
  }

  @override
  String? get verificationCode =>
      _reyin.invokeSync('syncVerificationCode', const {}) as String?;

  @override
  Future<Uri> createPairingOffer() async {
    final result = await _reyin.invoke('syncOffer', const {});
    return Uri.parse(((result as Map)['uri'] as String?) ?? '');
  }

  @override
  List<JoinRequest> get pendingJoins => _pendingJoins();

  List<JoinRequest> _pendingJoins() {
    final result = _reyin.invokeSync('syncPendingJoins', const {});
    return (result as List<dynamic>)
        .map((value) => joinFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false);
  }

  void _refreshJoins() {
    for (final request in _pendingJoins()) {
      if (_seenJoins.add(request.deviceId)) {
        _events.add(SyncJoinRequested(request));
      }
    }
  }

  @override
  Future<void> approveJoin(JoinRequest request) async {
    await _reyin.invoke('syncApproveJoin', {'device': request.deviceId});
    _seenJoins.remove(request.deviceId);
    _events.add(SyncJoinApproved(request.deviceId));
    _refreshJoins();
  }

  @override
  Future<void> rejectJoin(JoinRequest request) async {
    await _reyin.invoke('syncRejectJoin', {'device': request.deviceId});
    _seenJoins.remove(request.deviceId);
  }

  @override
  Future<void> revokeDevice(String deviceId) async {
    await _reyin.invoke('syncRevokeDevice', {'deviceId': deviceId});
    _events.add(SyncDeviceRevoked(deviceId));
  }

  @override
  List<ItemMeta> items({ItemKind? kind}) {
    final result = _reyin.invokeSync('syncItems', {
      if (kind != null) 'kind': itemKindToWire(kind),
    });
    return (result as List<dynamic>)
        .map(
            (value) => itemMetaFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false);
  }

  @override
  Future<T> get<T>(String id) async {
    final kind = _kindForType(T);
    final result = await _reyin.invoke('syncGet', {
      'kind': itemKindToWire(kind),
      'id': id,
    });
    final json = (result as Map).cast<String, dynamic>();
    if (T == t.LabelDocument) return labelFromWire(json) as T;
    if (T == t.MediaProfile) return t.MediaProfile.fromJson(json) as T;
    if (T == t.DeviceProfile) return t.DeviceProfile.fromJson(json) as T;
    throw ReyinException(
      code: ErrorCode.unsupportedOption,
      message: 'Unsupported sync item type ' + T.toString(),
    );
  }

  @override
  Future<void> put(Object item) async {
    final kind = _kindForRuntimeType(item.runtimeType);
    final Map<String, dynamic> json;
    if (item is t.LabelDocument) {
      json = labelToWire(item);
    } else if (item is t.MediaProfile) {
      json = item.toJson();
    } else if (item is t.DeviceProfile) {
      json = item.toJson();
    } else {
      throw ReyinException(
        code: ErrorCode.unsupportedOption,
        message: 'Unsupported sync item type ' + item.runtimeType.toString(),
      );
    }
    final id = json['id'] as String? ?? '';
    await _reyin.invoke('syncPut', {
      'kind': itemKindToWire(kind),
      'id': id,
      'item': json,
    });
  }

  @override
  List<Revision> history(String id) {
    final result = _reyin.invokeSync('syncHistory', {'id': id});
    return (result as List<dynamic>)
        .map(
            (value) => revisionFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false);
  }

  @override
  Future<void> restore(String id, String revisionId) async {
    await _reyin.invoke('syncRestore', {
      'id': id,
      'revisionId': revisionId,
    });
  }

  @override
  List<DirectoryEntry> get directory {
    final result = _reyin.invokeSync('syncDirectory', const {});
    return (result as List<dynamic>)
        .map((value) =>
            directoryEntryFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false);
  }

  @override
  Stream<SyncEvent> get events => _events.stream;

  /// Tells listeners which stored items could not be loaded.
  void _reportSkippedItems() {
    final ids = _reyin.invokeSync('syncSkippedItems', const {});
    for (final id in (ids as List<dynamic>).cast<String>()) {
      _events.add(SyncItemSkipped(id));
    }
  }

  void _onSyncEvent(Map<String, dynamic> json) {
    final type = json['type'] as String? ?? '';
    switch (type) {
      case 'local-change':
        final id = json['item'] as String? ?? '';
        ItemMeta? meta;
        try {
          final matches = items().where((item) => item.id == id).toList();
          meta = matches.isEmpty ? null : matches.first;
        } catch (_) {
          meta = null;
        }
        _events.add(SyncItemChanged(
          meta ??
              ItemMeta(
                id: id,
                kind: ItemKind.label,
                name: id,
                updated: DateTime.now().toUtc(),
              ),
        ));
      case 'remote-changes':
        // Pulls do not expose changed item ids; clients refresh via items().
        break;
      case 'roster-changed':
        break;
      case 'rejected-frame':
        break;
    }
  }

  static ItemKind _kindForType(Type type) {
    if (type == t.LabelDocument) return ItemKind.label;
    if (type == t.MediaProfile) return ItemKind.mediaProfile;
    if (type == t.DeviceProfile) return ItemKind.deviceProfile;
    throw ReyinException(
      code: ErrorCode.unsupportedOption,
      message: 'Unsupported sync item type ' + type.toString(),
    );
  }

  static ItemKind _kindForRuntimeType(Type type) => _kindForType(type);
}
