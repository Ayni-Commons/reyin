import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:reyin/src/api/errors.dart';
import 'package:reyin/src/host.dart';
import 'package:reyin/src/native.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('host bridge routes DNS-SD ops with the nsd prefix (C2)', () async {
    final dir = Directory.systemTemp.createTempSync('reyin-host-');
    final channel = createManager(
      jsonEncode({'dataDir': dir.path, 'mode': 'simulator'}),
    );
    final backend = PlatformHostBackend(channel);
    final calls = <MethodCall>[];
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(hostChannel, (call) async {
      calls.add(call);
      return <String, dynamic>{};
    });
    try {
      await backend.handle({
        'op': 'nsd.register',
        'registrationId': 1,
        'instance': 'Reyin',
        'serviceType': '_ipp._tcp.local.',
        'subtypes': ['_print'],
        'port': 8631,
        'txt': [
          ['ty', 'Reyin'],
        ],
      });
      expect(calls.single.method, 'nsd.register');
      expect(calls.single.arguments['instance'], 'Reyin');

      await backend
          .handle({'op': 'nsd.update', 'registrationId': 1, 'txt': []});
      expect(calls.last.method, 'nsd.update');

      await backend.handle({'op': 'nsd.unregister', 'registrationId': 1});
      expect(calls.last.method, 'nsd.unregister');

      await backend.handle({
        'op': 'scan',
        'services': ['0000ff00-0000-1000-8000-00805f9b34fb'],
        'timeoutMs': 10,
      });
      expect(calls.last.method, 'ble.scan');

      // H5: the BLE write payload stays base64; the platform decodes it.
      final bytes =
          Uint8List.fromList(List<int>.generate(400, (index) => index & 0xff));
      await backend.handle({
        'op': 'write',
        'connection': 1,
        'characteristic': '0000ff01-0000-1000-8000-00805f9b34fb',
        'data': base64Encode(bytes),
        'withResponse': true,
      });
      expect(calls.last.method, 'ble.write');
      expect(calls.last.arguments['data'], isA<String>());
      expect(calls.last.arguments['data'], base64Encode(bytes));

      await backend.cancel(7);
      expect(calls.last.method, 'host.cancel');
    } finally {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(hostChannel, null);
      channel.free();
      dir.deleteSync(recursive: true);
    }
  });

  test('cancel is delivered while a registration result is still pending',
      () async {
    final dir = Directory.systemTemp.createTempSync('reyin-host-');
    final channel = createManager(
      jsonEncode({'dataDir': dir.path, 'mode': 'simulator'}),
    );
    final backend = PlatformHostBackend(channel);
    final calls = <MethodCall>[];
    final started = Completer<void>();
    final registration = Completer<Object?>();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(hostChannel, (call) async {
      calls.add(call);
      if (call.method == 'nsd.register') {
        started.complete();
        return registration.future;
      }
      if (call.method == 'host.cancel') {
        // Simulates the platform cancelAll path: the pending platform result is
        // completed so the Dart host request can settle.
        if (!registration.isCompleted) {
          registration.completeError(
            PlatformException(code: 'E_TRANSPORT_TIMEOUT'),
          );
        }
      }
      return <String, dynamic>{};
    });
    try {
      final pending = backend.handle({
        'op': 'nsd.register',
        'registrationId': 2,
        'instance': 'Reyin',
        'serviceType': '_ipp._tcp.local.',
        'subtypes': <String>[],
        'port': 8631,
        'txt': <List<String>>[],
      });
      await started.future;
      final settled = expectLater(pending, throwsA(isA<ReyinException>()));
      await backend.cancel(2);
      expect(calls.last.method, 'host.cancel');
      expect(registration.isCompleted, isTrue,
          reason: 'the platform must settle the pending result on cancel');
      await settled;
    } finally {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(hostChannel, null);
      channel.free();
      dir.deleteSync(recursive: true);
    }
  });

  test('list replies to scan and discover reach Rust as arrays', () async {
    final dir = Directory.systemTemp.createTempSync('reyin-host-');
    final channel = createManager(
      jsonEncode({'dataDir': dir.path, 'mode': 'simulator'}),
    );
    final backend = PlatformHostBackend(channel);
    final peripherals = [
      {'id': 'AA:BB', 'name': 'Label', 'rssi': -40, 'services': <String>[]},
    ];
    final services = [
      {'uuid': '0000ff00-0000-1000-8000-00805f9b34fb', 'characteristics': []},
    ];
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(hostChannel, (call) async {
      return switch (call.method) {
        'ble.scan' => peripherals,
        'ble.discover' => services,
        _ => <String, dynamic>{},
      };
    });
    try {
      final found = await backend.handle({'op': 'scan', 'timeoutMs': 10});
      expect(jsonDecode(jsonEncode(found)), peripherals);
      final gatt = await backend.handle({'op': 'discover', 'connection': 1});
      expect(jsonDecode(jsonEncode(gatt)), services);
      // A map reply (connect, write) still passes through unchanged.
      expect(await backend.handle({'op': 'connect', 'deviceId': 'x'}), isEmpty);
    } finally {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(hostChannel, null);
      channel.free();
      dir.deleteSync(recursive: true);
    }
  });
}
