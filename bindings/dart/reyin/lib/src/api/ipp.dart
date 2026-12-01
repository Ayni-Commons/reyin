// SPDX-License-Identifier: MIT OR Apache-2.0
// In-app IPP server surface for the Reyin Dart binding (contract shapes).
/// Settings for the IPP server hosted inside the app.
class IppConfig {
  /// Creates server settings.
  const IppConfig({
    this.adminRequiresLocalUser = true,
    this.bindAddress = '127.0.0.1',
    this.port = 8631,
    this.name = 'Reyin',
  });

  /// Whether admin requests must come from the local OS user.
  final bool adminRequiresLocalUser;

  /// The address the server binds to, a literal address of this device.
  ///
  /// Only loopback addresses are accepted: the in-app server speaks plaintext
  /// and has no TLS setting in this version, so any other address (including
  /// `0.0.0.0` and `::`) is refused with `E_INSECURE_CHANNEL`. Anyone on this
  /// device can connect to a loopback port (there is no peer identity).
  final String bindAddress;

  /// The listening TCP port.
  final int port;

  /// The name advertised for the service.
  final String name;
}

/// Description of one queue the server exposes.
class QueueInfo {
  /// Creates a queue description.
  const QueueInfo({
    required this.shared,
    required this.resourcePath,
    required this.printerId,
    required this.name,
  });

  /// Whether the queue is advertised beyond this device.
  final bool shared;

  /// The IPP resource path clients use.
  final String resourcePath;

  /// The printer this queue serves.
  final String printerId;

  /// The queue name.
  final String name;
}

/// A live in-app IPP server.
abstract class IppServerHandle {
  /// The queues currently exposed by the server.
  List<QueueInfo> get queues;

  /// Shares or unshares [printerId].
  // ignore: avoid_positional_boolean_parameters
  Future<void> setShared(String printerId, bool shared);

  /// Shuts the server down and releases its ports.
  Future<void> stop();
}
