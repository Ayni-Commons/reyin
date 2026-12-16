// SPDX-License-Identifier: MIT OR Apache-2.0
// Concrete implementation of the editor-contract Reyin/Printer/Job API over the
// Curated JSON C ABI in bindings/dart/rust.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:meta/meta.dart';
import 'package:reyin_types/reyin_types.dart' as t;

import 'api/config.dart';
import 'api/documents.dart';
import 'api/errors.dart';
import 'api/ipp.dart';
import 'api/jobs.dart';
import 'api/printer.dart';
import 'api/sync.dart';
import 'host.dart';
import 'mapping.dart';
import 'native.dart';
import 'impl_services.dart';

/// The Reyin API: one engine, its printers and jobs.
class Reyin {
  @internal
  Reyin.internal(this._channel, this._host) {
    _channel.events.listen(_onRawEvent);
  }

  final ManagerChannel _channel;
  final PlatformHostBackend? _host;
  final List<PrinterInfo> _printers = [];
  Renderer? _renderer;
  Templates? _templates;
  Qr? _qr;
  SyncClientImpl? _sync;
  bool _closed = false;

  /// Initializes the API.
  static Future<Reyin> init({
    required String dataDir,
    required KeyStore keyStore,
    ReyinConfig? config,
  }) async {
    final simulator = config?.simulator ?? false;
    final mobile = Platform.isAndroid || Platform.isIOS;
    final wireMode = simulator ? 'simulator' : (mobile ? 'host-ble' : 'system');
    final channel = createManager(
      jsonEncode({
        'dataDir': dataDir,
        'mode': wireMode,
        'pdfInput': config?.pdfInput ?? false,
      }),
      keyStore: keyStore,
    );
    PlatformHostBackend? host;
    final useHost =
        wireMode == 'host-ble' || (wireMode == 'system' && Platform.isMacOS);
    if (useHost) {
      host = PlatformHostBackend(channel);
      channel.hostHandler = host.handle;
      channel.cancelHandler = host.cancel;
      await host.start();
    }
    return Reyin.internal(channel, host);
  }

  @internal
  Future<dynamic> invoke(String method, Map<String, dynamic> args) {
    _check();
    return _channel.call(method, args);
  }

  @internal
  dynamic invokeSync(String method, Map<String, dynamic> args) {
    _check();
    return _channel.callSync(method, args);
  }

  void _check() {
    if (_closed) {
      throw const ReyinException(
          code: ErrorCode.closed, message: 'manager is closed');
    }
  }

  void _onRawEvent(Map<String, dynamic> json) {
    // Printer add/remove events update the cache; public mapping happens in the
    // events stream so failures do not corrupt the cache.
    final type = json['type'] as String? ?? '';
    if (type == 'printer-removed') {
      final id = json['id'] as String? ?? '';
      _printers.removeWhere((printer) => printer.id == id);
    }
  }

  /// Discovers printers.
  Future<List<PrinterInfo>> discover({
    Duration timeout = const Duration(seconds: 5),
  }) async {
    final result =
        await invoke('discover', {'timeoutMs': timeout.inMilliseconds});
    final printers = (result as List<dynamic>)
        .map((value) =>
            printerInfoFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false);
    _printers
      ..clear()
      ..addAll(printers);
    return printers;
  }

  /// The discovered printers.
  List<PrinterInfo> get printers => List<PrinterInfo>.unmodifiable(_printers);

  /// A printer handle by id.
  Future<Printer> printer(String id) async {
    final result = await invoke('printer', {'id': id});
    final json = (result as Map).cast<String, dynamic>();
    final info =
        printerInfoFromWire((json['info'] as Map).cast<String, dynamic>());
    final capabilities = capabilitiesFromWire(
      (json['capabilities'] as Map).cast<String, dynamic>(),
    );
    if (!_printers.any((printer) => printer.id == id)) {
      _printers.add(info);
    }
    return Printer.internal(this, info, capabilities);
  }

  /// The event bus.
  Stream<ReyinEvent> get events => _channel.events
      .asyncMap(_mapEvent)
      .where((event) => event != null)
      .cast<ReyinEvent>();

  /// Raw sync event JSON (mapped by SyncClientImpl).
  @internal
  Stream<Map<String, dynamic>> get syncEvents => _channel.syncEvents;

  /// Jobs matching [filter].
  Future<List<JobInfo>> jobs(JobFilter filter) async {
    final result = await invoke('jobs', {'filter': jobFilterToWire(filter)});
    return (result as List<dynamic>)
        .map((value) => jobInfoFromWire((value as Map).cast<String, dynamic>()))
        .toList(growable: false);
  }

  /// A job handle by id.
  Future<Job> job(String id) async {
    final result = await invoke('jobInfo', {'id': id});
    final info = jobInfoFromWire((result as Map).cast<String, dynamic>());
    return Job.internal(this, info.id, info.printerId);
  }

  /// Starts the in-app IPP server.
  Future<IppServerHandle> startIppServer(IppConfig config) async {
    final result = await invoke('ippStart', {
      'bind': [config.bindAddress + ':' + config.port.toString()],
      'hostname': config.bindAddress,
      'nameTemplate': config.name + ' {model}',
      'webUi': true,
      'dnsSdHost': _host != null,
    });
    final json = (result as Map).cast<String, dynamic>();
    return IppServerHandleImpl(
      this,
      queuesFromWire(json['queues']),
    );
  }

  /// The sync client, when a workspace is open.
  SyncClient? get sync => _sync ??= SyncClientImpl(this);

  /// The label renderer.
  Renderer get renderer => _renderer ??= Renderer(this);

  /// The template helpers.
  Templates get templates => _templates ??= Templates(this);

  /// The QR helpers.
  Qr get qr => _qr ??= Qr(this);

  /// Releases the engine. Waits for in-flight calls before shutting down.
  Future<void> dispose() async {
    if (_closed) return;
    await _host?.stop();
    await _channel.settlePending();
    final status = _channel.free();
    if (status != 0) {
      throw NativeBindings.instance.takeLastError();
    }
    _closed = true;
  }

  Future<ReyinEvent?> _mapEvent(Map<String, dynamic> json) async {
    final type = json['type'] as String? ?? '';
    switch (type) {
      case 'printer-added':
        final id = json['id'] as String? ?? '';
        final info = await _printerInfo(id);
        return info == null ? null : PrinterAddedEvent(info);
      case 'printer-removed':
        return PrinterRemovedEvent(json['id'] as String? ?? '');
      case 'printer-status':
        return PrinterStatusEvent(
          json['id'] as String? ?? '',
          statusFromWire((json['status'] as Map).cast<String, dynamic>()),
        );
      default:
        final jobId = json['job'] as String?;
        if (jobId == null) return null;
        final info = await _jobInfo(jobId);
        if (info == null) return null;
        switch (type) {
          case 'job-queued':
            return JobQueuedEvent(info);
          case 'job-progress':
            return JobProgressEvent(info);
          case 'job-paused':
            return JobPausedEvent(
              info,
              pauseReasonFromWire(json['reason']) ?? const OfflinePauseReason(),
            );
          case 'job-resumed':
            return JobResumedEvent(info);
          case 'job-reconnecting':
            return JobReconnectingEvent(info);
          case 'job-completed':
            return JobCompletedEvent(info);
          case 'job-failed':
            return JobFailedEvent(
              info,
              ErrorCode.fromWire(json['error'] as String?),
            );
          case 'job-canceled':
            return JobCanceledEvent(info);
          default:
            return null;
        }
    }
  }

  Future<PrinterInfo?> _printerInfo(String id) async {
    final cached = _printers.where((printer) => printer.id == id);
    if (cached.isNotEmpty) return cached.first;
    try {
      final result = await invoke('printer', {'id': id});
      final json = (result as Map).cast<String, dynamic>();
      final info =
          printerInfoFromWire((json['info'] as Map).cast<String, dynamic>());
      _printers.add(info);
      return info;
    } catch (_) {
      return null;
    }
  }

  Future<JobInfo?> _jobInfo(String id) async {
    try {
      final result = await invoke('jobInfo', {'id': id});
      return jobInfoFromWire((result as Map).cast<String, dynamic>());
    } catch (_) {
      return null;
    }
  }
}

/// A printer handle.
class Printer {
  @internal
  Printer.internal(this._reyin, this.info, this.capabilities);

  final Reyin _reyin;

  /// Identity, profile and state of the printer.
  final PrinterInfo info;

  /// The printer's capabilities.
  final Capabilities capabilities;

  Future<dynamic> _call(String method,
          [Map<String, dynamic> args = const {}]) =>
      _reyin.invoke(method, {'printer': info.id, ...args});

  /// The current status.
  Future<PrinterStatus> status() async {
    final result = await _call('printerStatus');
    return statusFromWire((result as Map).cast<String, dynamic>());
  }

  /// Submits [document] and returns the job.
  Future<Job> submit(
    Document document,
    t.PrintOptions options, {
    String? title,
    bool reprintSafe = false,
  }) async {
    final documentJson = await _documentJson(document);
    final result = await _call('submit', {
      'document': documentJson,
      'options': options.toJson(),
      if (title != null) 'title': title,
      'reprintSafe': reprintSafe,
    });
    final jobId = ((result as Map)['jobId'] as String?) ?? '';
    if (jobId.isEmpty) {
      throw const ReyinException(
        code: ErrorCode.internal,
        message: 'The engine returned no job id.',
      );
    }
    return Job.internal(_reyin, jobId, info.id);
  }

  /// Applies [options] to the printer.
  ///
  /// The real engine validates complete options, so partial settings are layered
  /// over the currently assigned main-roll media profile (the fake stores partial
  /// options). Without an assigned media the printer has no size to validate
  /// against; callers set media first.
  Future<void> applySettings(t.PrintOptions options) async {
    final merged = <String, dynamic>{};
    final media = activeMedia(const t.RollMain());
    if (media != null) {
      final mediaJson = media.toJson();
      final mediaOptions = mediaJson['options'];
      if (mediaOptions is Map) {
        merged.addAll(mediaOptions.cast<String, dynamic>());
      }
      final size = mediaJson['size'];
      if (size is Map) merged['mediaSize'] = size;
    }
    for (final entry in options.toJson().entries) {
      // json_serializable emits explicit nulls; do not overwrite media defaults.
      if (entry.value != null) merged[entry.key] = entry.value;
    }
    await _call('printerApplySettings', {'options': merged});
  }

  /// Assigns [media] to [roll].
  Future<void> setMedia(t.Roll roll, t.MediaProfile media) async {
    await _call('printerSetMedia', {
      'roll': _rollWire(roll),
      'media': media.toJson(),
    });
  }

  /// The media assigned to [roll], when set.
  t.MediaProfile? activeMedia(t.Roll roll) {
    final result = _reyin.invokeSync('printerActiveMedia', {
      'printer': info.id,
      'roll': _rollWire(roll),
    });
    if (result == null) return null;
    return t.MediaProfile.fromJson((result as Map).cast<String, dynamic>());
  }

  /// Calibrates the media sensor; returns the measured length in micrometres.
  Future<double?> calibrate() async {
    final result = await _call('printerCalibrate');
    final value = (result as Map)['measuredLength'];
    return value is num ? value.toDouble() : null;
  }

  /// Runs printer identification.
  Future<void> identify() async {
    await _call('printerIdentify');
  }

  Future<Map<String, dynamic>> _documentJson(Document document) async {
    switch (document) {
      case BytesDocument():
        return _bytesJson(document.format, document.data);
      case FileDocument():
        final bytes = await File(document.path).readAsBytes();
        final format = document.format ?? _inferFormat(document.path);
        return _bytesJson(format, bytes);
      case LabelContentDocument():
        return {
          'label': labelToWire(document.document),
          'records': document.records,
          'secrets': {
            for (final entry in document.secrets.entries)
              entry.key: base64Encode(entry.value),
          },
        };
    }
  }

  Map<String, dynamic> _bytesJson(DocumentFormat format, Uint8List data) {
    final wire = documentFormatWire(format);
    if (wire == null) {
      throw const ReyinException(
        code: ErrorCode.unsupportedFormat,
        message:
            'Plain text documents are not supported; use a label document.',
      );
    }
    return {'format': wire, 'data': base64Encode(data)};
  }

  DocumentFormat _inferFormat(String path) {
    final lower = path.toLowerCase();
    if (lower.endsWith('.pdf')) return DocumentFormat.pdf;
    if (lower.endsWith('.png')) return DocumentFormat.png;
    if (lower.endsWith('.jpg') || lower.endsWith('.jpeg')) {
      return DocumentFormat.jpeg;
    }
    if (lower.endsWith('.zpl')) return DocumentFormat.zpl;
    return DocumentFormat.raw;
  }

  String _rollWire(t.Roll roll) {
    if (roll is t.RollIndex) return 'index-' + roll.index.toString();
    if (roll is t.RollAuto) return 'auto';
    return 'main';
  }
}

/// A submitted job.
class Job {
  @internal
  Job.internal(this._reyin, this.id, this.printerId);

  final Reyin _reyin;

  /// The job id.
  final String id;

  /// The owning printer id (internal plumbing, not part of the editor contract).
  @internal
  final String printerId;

  Future<dynamic> _call(String method,
          [Map<String, dynamic> args = const {}]) =>
      _reyin.invoke(method, {'id': id, ...args});

  /// The latest snapshot.
  Future<JobInfo> info() async {
    final result = await _call('jobInfo');
    return jobInfoFromWire((result as Map).cast<String, dynamic>());
  }

  /// Events for this job.
  Stream<ReyinEvent> get events =>
      _reyin.events.where((event) => jobIdOfEvent(event) == id);

  /// Requests cancellation.
  Future<void> cancel() async {
    await _call('jobCancel');
  }

  /// Puts the job on hold.
  Future<void> hold() async {
    await _call('jobHold');
  }

  /// Releases a user hold.
  Future<void> release() async {
    await _call('jobRelease');
  }

  /// Resumes the job from [from].
  Future<void> resume(ResumeFrom from) async {
    await _call('jobResume', {'from': resumeToWire(from)});
  }
}

/// Extracts the job id carried by a job event.
///
/// The type-keyed table keeps [Job.events] independent of event-class details and
/// returns null for events that do not carry a job.
@internal
String? jobIdOfEvent(ReyinEvent event) {
  final accessor = _jobEventAccessors[event.runtimeType];
  if (accessor == null) return null;
  return accessor(event).id;
}

final Map<Type, JobInfo Function(ReyinEvent)> _jobEventAccessors =
    <Type, JobInfo Function(ReyinEvent)>{
  JobQueuedEvent: (ReyinEvent event) => (event as JobQueuedEvent).job,
  JobProgressEvent: (ReyinEvent event) => (event as JobProgressEvent).job,
  JobPausedEvent: (ReyinEvent event) => (event as JobPausedEvent).job,
  JobResumedEvent: (ReyinEvent event) => (event as JobResumedEvent).job,
  JobReconnectingEvent: (ReyinEvent event) =>
      (event as JobReconnectingEvent).job,
  JobCompletedEvent: (ReyinEvent event) => (event as JobCompletedEvent).job,
  JobFailedEvent: (ReyinEvent event) => (event as JobFailedEvent).job,
  JobCanceledEvent: (ReyinEvent event) => (event as JobCanceledEvent).job,
};
