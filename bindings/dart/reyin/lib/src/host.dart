/// Platform host backend: bridges Rust host hooks to the Android/iOS/macOS plugin.
///
/// Rust sends bounded JSON requests (BLE scan/connect/GATT/write/read, DNS-SD
/// register) through the manager callback; this class forwards them to the native
/// plugin over a method channel and sends completion back. Android USB/SPP descriptors
/// arrive from the plugin as channel calls and are registered with the Rust providers.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';

import 'api/errors.dart';
import 'wire_helpers.dart';
import 'native.dart';

/// The method channel used for platform-host requests.
const MethodChannel hostChannel = MethodChannel('dev.reyin.reyin/host');

/// The method channel the plugin uses to push native events (notifications, fds).
const MethodChannel hostEventsChannel =
    MethodChannel('dev.reyin.reyin/host_events');

/// The platform host backend bound to one manager channel.
class PlatformHostBackend {
  PlatformHostBackend(this._channel);

  final ManagerChannel _channel;
  bool _started = false;

  /// Whether this platform uses a native host backend.
  static bool get isHostPlatform =>
      Platform.isAndroid || Platform.isIOS || Platform.isMacOS;

  /// Start the native host and register for native events.
  Future<void> start() async {
    if (_started || !isHostPlatform) return;
    _started = true;
    hostEventsChannel.setMethodCallHandler(_onNativeEvent);
    try {
      await hostChannel.invokeMethod<Object?>('host.start');
    } on MissingPluginException {
      // A host build without the native plugin: host BLE requests will report
      // E_UNSUPPORTED_OPTION and simulator/desktop flows are unaffected.
      _started = false;
    }
  }

  /// Stop the native host (best effort).
  Future<void> stop() async {
    if (!_started) return;
    _started = false;
    hostEventsChannel.setMethodCallHandler(null);
    try {
      await hostChannel.invokeMethod<Object?>('host.stop');
    } on MissingPluginException {
      // Nothing to stop.
    }
  }

  /// Ask the platform to abandon an operation whose Rust request timed out.
  Future<void> cancel(int requestId) async {
    if (!isHostPlatform) return;
    try {
      await hostChannel.invokeMethod<Object?>(
        'host.cancel',
        <String, dynamic>{'requestId': requestId},
      );
    } on MissingPluginException {
      // No native host: nothing to cancel.
    } on PlatformException {
      // Best effort.
    }
  }

  /// Handle one request from Rust and return its JSON reply: an object, or an
  /// array for a scan or a GATT discovery.
  Future<Object> handle(Map<String, dynamic> request) async {
    final op = request['op'] as String? ?? '';
    if (op.startsWith('nsd.')) {
      return _nsd(op, request);
    }
    return _ble(op, request);
  }

  Future<Object> _ble(String op, Map<String, dynamic> request) async {
    try {
      final result = await hostChannel.invokeMethod<Object?>(
        'ble.' + op,
        _encode(request),
      );
      // Rust wants an array back from scan and discover: keep a list as it is.
      if (result is List) return result;
      if (result is Map) return result.cast<String, dynamic>();
      return <String, dynamic>{};
    } on PlatformException catch (error) {
      throw ReyinException(
        code: ErrorCode.fromWire(error.code),
        message: error.message ?? 'native BLE operation failed',
      );
    }
  }

  Future<Map<String, dynamic>> _nsd(
      String op, Map<String, dynamic> request) async {
    try {
      final result = await hostChannel.invokeMethod<Object?>(
        op,
        _encode(request),
      );
      if (result is Map) return result.cast<String, dynamic>();
      return <String, dynamic>{};
    } on PlatformException catch (error) {
      throw ReyinException(
        code: ErrorCode.fromWire(error.code),
        message: error.message ?? 'native DNS-SD operation failed',
      );
    }
  }

  Map<String, dynamic> _encode(Map<String, dynamic> request) {
    // Keep the ABI shape: BLE writes carry base64 strings and both native
    // platforms decode them, which keeps arbitrary chunk sizes intact.
    return request;
  }

  Future<void> _onNativeEvent(MethodCall call) async {
    final arguments = call.arguments;
    final json = arguments is Map
        ? arguments.cast<String, dynamic>()
        : <String, dynamic>{};
    switch (call.method) {
      case 'ble.notify':
        final connection = jsonIntOrNull(json['connection']);
        final data = json['data'];
        if (connection != null && data is String) {
          _channel.hostNotify(connection, decodeBase64(data));
        }
      case 'ble.disconnect':
        final connection = jsonIntOrNull(json['connection']);
        if (connection != null) _channel.hostDisconnect(connection);
      case 'usb.fd':
        final fd = jsonIntOrNull(json['fd']);
        final address = json['address'];
        if (fd != null && address is String) {
          _channel.registerUsbFd(fd, address);
        }
      case 'spp.fd':
        final fd = jsonIntOrNull(json['fd']);
        final address = json['address'];
        if (fd != null && address is String) {
          _channel.registerSppFd(fd, address);
        }
    }
  }

  /// Ask the native plugin for a foreground service (long jobs / in-app IPP).
  static Future<void> foregroundServiceStart(String notification) async {
    if (!Platform.isAndroid) return;
    await hostChannel.invokeMethod<Object?>(
      'service.start',
      <String, dynamic>{'notification': notification},
    );
  }

  /// Stop the foreground service.
  static Future<void> foregroundServiceStop() async {
    if (!Platform.isAndroid) return;
    await hostChannel.invokeMethod<Object?>('service.stop');
  }
}

/// Marker JSON encoder used by the channel layer (keeps the codec explicit).
String encodeHostJson(Map<String, dynamic> value) => jsonEncode(value);
