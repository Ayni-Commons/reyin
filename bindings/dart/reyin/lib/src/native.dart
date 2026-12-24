/// Native library binding: the small JSON C ABI exported by reyin-dart-glue.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

import 'api/config.dart';
import 'api/errors.dart';
import 'wire_helpers.dart';

typedef _CallbackNative = Void Function(Int32 manager, Int32 kind,
    Uint64 request, Int32 status, Pointer<Utf8> json);

typedef _ManagerNewNative = Int32 Function(Pointer<Utf8> config, IntPtr len,
    Pointer<NativeFunction<_CallbackNative>> callback, Pointer<Uint64> out);
typedef _ManagerNewDart = int Function(Pointer<Utf8> config, int len,
    Pointer<NativeFunction<_CallbackNative>> callback, Pointer<Uint64> out);
typedef _ManagerFreeNative = Int32 Function(Uint64 manager);
typedef _ManagerFreeDart = int Function(int manager);
typedef _CallNative = Int32 Function(Uint64 manager, Pointer<Utf8> method,
    IntPtr methodLen, Pointer<Utf8> args, IntPtr argsLen, Uint64 request);
typedef _CallDart = int Function(int manager, Pointer<Utf8> method,
    int methodLen, Pointer<Utf8> args, int argsLen, int request);
typedef _CallSyncNative = Int32 Function(
    Uint64 manager,
    Pointer<Utf8> method,
    IntPtr methodLen,
    Pointer<Utf8> args,
    IntPtr argsLen,
    Pointer<Pointer<Utf8>> out);
typedef _CallSyncDart = int Function(int manager, Pointer<Utf8> method,
    int methodLen, Pointer<Utf8> args, int argsLen, Pointer<Pointer<Utf8>> out);
typedef _StringFreeNative = Int32 Function(Pointer<Utf8> pointer);
typedef _StringFreeDart = int Function(Pointer<Utf8> pointer);
typedef _LastErrorNative = Pointer<Utf8> Function();
typedef _LastErrorDart = Pointer<Utf8> Function();
typedef _AbiVersionNative = Uint32 Function();
typedef _AbiVersionDart = int Function();
typedef _BleCompleteNative = Int32 Function(Uint64 manager, Uint64 request,
    Int32 status, Pointer<Utf8> json, IntPtr len);
typedef _BleCompleteDart = int Function(
    int manager, int request, int status, Pointer<Utf8> json, int len);
typedef _HostNotifyNative = Int32 Function(
    Uint64 manager, Uint64 connection, Pointer<Uint8> data, IntPtr len);
typedef _HostNotifyDart = int Function(
    int manager, int connection, Pointer<Uint8> data, int len);
typedef _HostDisconnectNative = Int32 Function(
    Uint64 manager, Uint64 connection);
typedef _HostDisconnectDart = int Function(int manager, int connection);
typedef _FdNative = Int32 Function(
    Uint64 manager, Int32 fd, Pointer<Utf8> address, IntPtr len);
typedef _FdDart = int Function(
    int manager, int fd, Pointer<Utf8> address, int len);
typedef _KeystoreReplyNative = Int32 Function(Uint64 manager, Uint64 request,
    Int32 status, Pointer<Uint8> data, IntPtr len);
typedef _KeystoreReplyDart = int Function(
    int manager, int request, int status, Pointer<Uint8> data, int len);

/// Callback kinds (mirror the Rust constants).
class CallbackKind {
  /// An async call result.
  static const int result = 0;

  /// A manager event.
  static const int event = 1;

  /// A host BLE request.
  static const int hostRequest = 2;

  /// A DNS-SD registrar request.
  static const int nsdRequest = 3;

  /// An app key-store request.
  static const int keystoreRequest = 4;

  /// A timed-out/cancelled host request.
  static const int hostCancel = 5;
}

/// Handles one host request and returns its JSON reply (an object or an array).
typedef HostRequestHandler = Future<Object> Function(
    Map<String, dynamic> request);

/// Notifies the platform that a host request timed out or was cancelled.
typedef HostCancelHandler = void Function(int requestId);

/// The loaded native library.
class NativeBindings {
  NativeBindings._(DynamicLibrary library)
      : managerNew = library.lookupFunction<_ManagerNewNative, _ManagerNewDart>(
            'reyin_dart_manager_new'),
        managerFree =
            library.lookupFunction<_ManagerFreeNative, _ManagerFreeDart>(
                'reyin_dart_manager_free'),
        call =
            library.lookupFunction<_CallNative, _CallDart>('reyin_dart_call'),
        callSync = library.lookupFunction<_CallSyncNative, _CallSyncDart>(
            'reyin_dart_call_sync'),
        stringFree = library.lookupFunction<_StringFreeNative, _StringFreeDart>(
            'reyin_dart_string_free'),
        lastError = library.lookupFunction<_LastErrorNative, _LastErrorDart>(
            'reyin_dart_last_error_json'),
        abiVersion = library.lookupFunction<_AbiVersionNative, _AbiVersionDart>(
            'reyin_dart_abi_version'),
        bleComplete =
            library.lookupFunction<_BleCompleteNative, _BleCompleteDart>(
                'reyin_dart_ble_complete'),
        hostNotify = library.lookupFunction<_HostNotifyNative, _HostNotifyDart>(
            'reyin_dart_host_notify'),
        hostDisconnect =
            library.lookupFunction<_HostDisconnectNative, _HostDisconnectDart>(
                'reyin_dart_host_disconnect'),
        usbRegisterFd = library
            .lookupFunction<_FdNative, _FdDart>('reyin_dart_usb_register_fd'),
        sppRegisterFd = library
            .lookupFunction<_FdNative, _FdDart>('reyin_dart_spp_register_fd'),
        keystoreReply =
            library.lookupFunction<_KeystoreReplyNative, _KeystoreReplyDart>(
                'reyin_dart_keystore_reply');

  /// Loads the library from the platform location or an environment override.
  static NativeBindings load() {
    final explicit = Platform.environment['REYIN_DART_LIB_PATH'] ??
        Platform.environment['REYIN_FFI_PATH'];
    if (explicit != null && explicit.isNotEmpty) {
      return NativeBindings._(DynamicLibrary.open(explicit));
    }
    if (Platform.isIOS) {
      for (final candidate in <String>[
        '@rpath/reyin_dart.framework/reyin_dart',
        'reyin_dart.framework/reyin_dart',
      ]) {
        try {
          return NativeBindings._(DynamicLibrary.open(candidate));
        } catch (_) {
          continue;
        }
      }
      return NativeBindings._(DynamicLibrary.process());
    }
    if (Platform.isMacOS) {
      for (final candidate in <String>[
        '@rpath/reyin_dart.framework/reyin_dart',
        '@executable_path/../Frameworks/reyin_dart.framework/reyin_dart',
      ]) {
        try {
          return NativeBindings._(DynamicLibrary.open(candidate));
        } catch (_) {
          continue;
        }
      }
    }
    final candidates = <String>[
      if (Platform.isMacOS) 'libreyin_dart.dylib',
      if (Platform.isLinux) 'libreyin_dart.so',
      if (Platform.isAndroid) 'libreyin_dart.so',
      if (Platform.isWindows) 'reyin_dart.dll',
    ];
    for (final candidate in candidates) {
      try {
        return NativeBindings._(DynamicLibrary.open(candidate));
      } catch (_) {
        continue;
      }
    }
    throw const ReyinException(
      code: ErrorCode.unsupportedOption,
      message:
          'Reyin native library not found; build it with build.sh or set REYIN_DART_LIB_PATH',
    );
  }

  /// The shared singleton, checked against the ABI major version.
  static NativeBindings get instance {
    final bindings = _instance ??= load();
    bindings.verifyAbi();
    return bindings;
  }

  /// Reject an incompatible native library instead of failing later per call.
  void verifyAbi() {
    final version = abiVersion();
    final major = version >> 16;
    if (major != 1) {
      throw ReyinException(
        code: ErrorCode.unsupportedOption,
        message: 'Unsupported native ABI major version ' + major.toString(),
      );
    }
  }

  static NativeBindings? _instance;

  final _ManagerNewDart managerNew;
  final _ManagerFreeDart managerFree;
  final _CallDart call;
  final _CallSyncDart callSync;
  final _StringFreeDart stringFree;
  final _LastErrorDart lastError;
  final _AbiVersionDart abiVersion;
  final _BleCompleteDart bleComplete;
  final _HostNotifyDart hostNotify;
  final _HostDisconnectDart hostDisconnect;
  final _FdDart usbRegisterFd;
  final _FdDart sppRegisterFd;
  final _KeystoreReplyDart keystoreReply;

  /// The current thread's last boundary error.
  ReyinException takeLastError() {
    final pointer = lastError();
    if (pointer == nullptr) {
      return const ReyinException(
        code: ErrorCode.internal,
        message: 'no boundary error',
      );
    }
    final text = pointer.toDartString();
    try {
      return decodeError(jsonDecode(text));
    } catch (_) {
      return const ReyinException(
        code: ErrorCode.internal,
        message: 'malformed boundary error',
      );
    }
  }
}

/// One live manager: request completers, events and host/keystore handlers.
class ManagerChannel {
  ManagerChannel(this.id, this.native);

  /// Manager token.
  final int id;

  /// The native bindings.
  final NativeBindings native;

  /// Handles BLE/NSD requests from Rust.
  HostRequestHandler? hostHandler;

  /// Notifies the platform about cancelled host requests.
  HostCancelHandler? cancelHandler;

  /// The app key store used by sync.
  KeyStore? keyStore;

  final Map<int, Completer<dynamic>> _pending = {};
  final StreamController<Map<String, dynamic>> _events =
      StreamController<Map<String, dynamic>>.broadcast();
  final StreamController<Map<String, dynamic>> _syncEvents =
      StreamController<Map<String, dynamic>>.broadcast();
  int _nextRequest = 1;

  /// Raw manager event JSON (mapped by the public API layer).
  Stream<Map<String, dynamic>> get events => _events.stream;

  /// Raw sync event JSON (mapped by the public API layer).
  Stream<Map<String, dynamic>> get syncEvents => _syncEvents.stream;

  /// Run one asynchronous method.
  Future<dynamic> call(String method, Map<String, dynamic> args) {
    final request = _nextRequest++;
    final completer = Completer<dynamic>();
    _pending[request] = completer;
    final methodPointer = method.toNativeUtf8();
    final argsPointer = jsonEncode(args).toNativeUtf8();
    try {
      final status = native.call(id, methodPointer, method.length, argsPointer,
          argsPointer.length, request);
      if (status != 0) {
        _pending.remove(request);
        completer.completeError(native.takeLastError());
      }
    } finally {
      malloc.free(methodPointer);
      malloc.free(argsPointer);
    }
    return completer.future;
  }

  /// Run one synchronous method.
  dynamic callSync(String method, Map<String, dynamic> args) {
    final methodPointer = method.toNativeUtf8();
    final argsPointer = jsonEncode(args).toNativeUtf8();
    final out = calloc<Pointer<Utf8>>();
    try {
      final status = native.callSync(id, methodPointer, method.length,
          argsPointer, argsPointer.length, out);
      if (status != 0) throw native.takeLastError();
      final pointer = out.value;
      if (pointer == nullptr) {
        throw const ReyinException(
          code: ErrorCode.internal,
          message: 'empty native result',
        );
      }
      final text = pointer.toDartString();
      native.stringFree(pointer);
      return jsonDecode(text);
    } finally {
      malloc.free(methodPointer);
      malloc.free(argsPointer);
      calloc.free(out);
    }
  }

  /// Dispatch one callback from Rust.
  void handleCallback(int kind, int request, int status, Pointer<Utf8> json) {
    switch (kind) {
      case CallbackKind.result:
        _complete(request, status, json);
      case CallbackKind.event:
        _event(json);
      case CallbackKind.hostRequest:
        _hostRequest(request, json);
      case CallbackKind.nsdRequest:
        _nsdRequest(request, json);
      case CallbackKind.keystoreRequest:
        _keystoreRequest(request, json);
      case CallbackKind.hostCancel:
        // H8: the cancel callback still carries an owned JSON allocation.
        if (json != nullptr) native.stringFree(json);
        cancelHandler?.call(request);
    }
  }

  void _complete(int request, int status, Pointer<Utf8> json) {
    final completer = _pending.remove(request);
    if (completer == null) return;
    final text = json == nullptr ? '' : json.toDartString();
    if (json != nullptr) native.stringFree(json);
    if (status != 0) {
      try {
        completer.completeError(decodeError(jsonDecode(text)));
      } catch (_) {
        completer.completeError(const ReyinException(
          code: ErrorCode.internal,
          message: 'call failed',
        ));
      }
      return;
    }
    if (text.isEmpty) {
      completer.complete(null);
      return;
    }
    try {
      completer.complete(jsonDecode(text));
    } catch (_) {
      completer.completeError(const ReyinException(
        code: ErrorCode.internal,
        message: 'invalid result JSON',
      ));
    }
  }

  void _event(Pointer<Utf8> json) {
    if (json == nullptr) return;
    final text = json.toDartString();
    native.stringFree(json);
    try {
      final value = jsonDecode(text);
      if (value is Map) {
        final map = value.cast<String, dynamic>();
        final type = map['type'] as String? ?? '';
        if (_syncEventTypes.contains(type)) {
          if (!_syncEvents.isClosed) _syncEvents.add(map);
        } else if (!_events.isClosed) {
          _events.add(map);
        }
      }
    } catch (_) {
      // Malformed events are dropped; the ABI never sends partial JSON.
    }
  }

  Future<void> _hostRequest(int request, Pointer<Utf8> json) async {
    await _platformRequest(request, json, CallbackKind.hostRequest);
  }

  Future<void> _nsdRequest(int request, Pointer<Utf8> json) async {
    await _platformRequest(request, json, CallbackKind.nsdRequest);
  }

  Future<void> _platformRequest(
      int request, Pointer<Utf8> json, int kind) async {
    final requestText = json == nullptr ? '' : json.toDartString();
    if (json != nullptr) native.stringFree(json);
    var status = 5;
    var reply = '{}';
    try {
      final handler = hostHandler;
      if (handler == null) {
        throw const ReyinException(
          code: ErrorCode.unsupportedOption,
          message: 'no host backend registered',
        );
      }
      final value =
          requestText.isEmpty ? <String, dynamic>{} : jsonDecode(requestText);
      final result = await handler(jsonMap(value, 'host request'));
      reply = jsonEncode(result);
      status = 0;
    } on ReyinException catch (error) {
      status = _statusFor(error);
      reply = jsonEncode({
        'code': error.code,
        'message': error.message,
        'retryable': error.retryable,
      });
    } catch (_) {
      status = 5;
      reply = jsonEncode(const {
        'code': 'E_INTERNAL',
        'message': 'host backend failed',
        'retryable': false,
      });
    }
    _completeHost(request, status, reply);
  }

  void _completeHost(int request, int status, String reply) {
    final pointer = reply.toNativeUtf8();
    try {
      native.bleComplete(
          id, request, status, pointer, utf8.encode(reply).length);
    } finally {
      malloc.free(pointer);
    }
  }

  static int _statusFor(ReyinException error) {
    switch (error.code) {
      case ErrorCode.transportTimeout:
        return 1;
      case ErrorCode.transportGone:
        return 2;
      case ErrorCode.transportBusy:
        return 3;
      case ErrorCode.permissionRequired:
        return 4;
      default:
        return 5;
    }
  }

  Future<void> _keystoreRequest(int request, Pointer<Utf8> json) async {
    final requestText = json == nullptr ? '' : json.toDartString();
    if (json != nullptr) native.stringFree(json);
    final store = keyStore;
    if (store == null) {
      _keystoreReply(request, 2, Uint8List(0));
      return;
    }
    try {
      final value =
          requestText.isEmpty ? <String, dynamic>{} : jsonDecode(requestText);
      final requestJson = jsonMap(value, 'key store request');
      final name = jsonString(requestJson['name'], 'key store name');
      switch (requestJson['op']) {
        case 'load':
          final secret = await store.load(name);
          _keystoreReply(
              request, secret == null ? 1 : 0, secret ?? Uint8List(0));
        case 'store':
          final secret =
              decodeBase64(jsonString(requestJson['secret'], 'secret'));
          await store.store(name, secret);
          _keystoreReply(request, 0, Uint8List(0));
        case 'delete':
          await store.delete(name);
          _keystoreReply(request, 0, Uint8List(0));
        default:
          _keystoreReply(request, 2, Uint8List(0));
      }
    } catch (_) {
      _keystoreReply(request, 2, Uint8List(0));
    }
  }

  void _keystoreReply(int request, int status, Uint8List data) {
    final pointer = data.isEmpty ? nullptr : malloc<Uint8>(data.length);
    try {
      if (pointer != nullptr) pointer.asTypedList(data.length).setAll(0, data);
      native.keystoreReply(id, request, status, pointer, data.length);
    } finally {
      if (pointer != nullptr) malloc.free(pointer);
    }
  }

  /// Inject one BLE notification packet.
  void hostNotify(int connection, Uint8List data) {
    final pointer = data.isEmpty ? nullptr : malloc<Uint8>(data.length);
    try {
      if (pointer != nullptr) pointer.asTypedList(data.length).setAll(0, data);
      native.hostNotify(id, connection, pointer, data.length);
    } finally {
      if (pointer != nullptr) malloc.free(pointer);
    }
  }

  /// Inject the link-down event for a connection.
  void hostDisconnect(int connection) => native.hostDisconnect(id, connection);

  /// Register an Android USB descriptor.
  void registerUsbFd(int fd, String address) =>
      _registerFd(native.usbRegisterFd, fd, address);

  /// Register an Android Bluetooth Classic descriptor.
  void registerSppFd(int fd, String address) =>
      _registerFd(native.sppRegisterFd, fd, address);

  void _registerFd(_FdDart function, int fd, String address) {
    final pointer = address.toNativeUtf8();
    try {
      final status = function(id, fd, pointer, utf8.encode(address).length);
      if (status != 0) throw native.takeLastError();
    } finally {
      malloc.free(pointer);
    }
  }

  /// Let queued callbacks settle before the native manager is released.
  ///
  /// The Rust side emits the result callback before dropping its in-flight guard,
  /// so a dispose issued right after a call must drain the Dart callback queue;
  /// otherwise free would fail the still-pending future as closed.
  Future<void> settlePending() async {
    final futures =
        _pending.values.map((completer) => completer.future).toList();
    if (futures.isEmpty) return;
    await Future.wait(
        futures.map((future) => future.catchError((Object _) => null)));
  }

  /// Release the manager; fails while calls are in flight.
  int free() {
    final status = native.managerFree(id);
    if (status == 0) {
      _managers.remove(id);
      for (final completer in _pending.values) {
        completer.completeError(const ReyinException(
          code: ErrorCode.closed,
          message: 'manager is closed',
        ));
      }
      _pending.clear();
      if (!_events.isClosed) _events.close();
      if (!_syncEvents.isClosed) _syncEvents.close();
    }
    return status;
  }
}

const Set<String> _syncEventTypes = {
  'local-change',
  'remote-changes',
  'roster-changed',
  'rejected-frame',
};

final Map<int, ManagerChannel> _managers = {};

NativeCallable<_CallbackNative>? _callable;

void _dispatch(
    int manager, int kind, int request, int status, Pointer<Utf8> json) {
  final channel = _managers[manager];
  if (channel == null) {
    // The callback JSON is owned by the receiver; an unknown manager (raced with
    // dispose) must still release it.
    if (json != nullptr) NativeBindings.instance.stringFree(json);
    return;
  }
  channel.handleCallback(kind, request, status, json);
}

/// Create and register a manager channel from config JSON.
ManagerChannel createManager(String configJson, {KeyStore? keyStore}) {
  final native = NativeBindings.instance;
  final callable = _callable ??= NativeCallable<_CallbackNative>.listener(
    (int manager, int kind, int request, int status, Pointer<Utf8> json) =>
        _dispatch(manager, kind, request, status, json),
  );
  final configBytes = utf8.encode(configJson).length;
  final configPointer = configJson.toNativeUtf8();
  final out = calloc<Uint64>();
  try {
    final status = native.managerNew(
        configPointer, configBytes, callable.nativeFunction, out);
    if (status != 0) throw native.takeLastError();
    final id = out.value;
    final channel = ManagerChannel(id, native)..keyStore = keyStore;
    _managers[id] = channel;
    return channel;
  } finally {
    malloc.free(configPointer);
    calloc.free(out);
  }
}
