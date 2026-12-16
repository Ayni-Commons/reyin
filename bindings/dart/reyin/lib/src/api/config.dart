// SPDX-License-Identifier: MIT OR Apache-2.0
// Configuration surface for the Reyin Dart binding (cross-repository contract).
import 'dart:typed_data';

/// The application's secret storage: Keychain, Keystore, DPAPI or Secret Service.
abstract interface class KeyStore {
  /// Returns the secret stored under [name], or null when it does not exist.
  Future<Uint8List?> load(String name);

  /// Persists [secret] under [name].
  Future<void> store(String name, Uint8List secret);

  /// Removes the secret stored under [name].
  Future<void> delete(String name);
}

/// Options accepted by the Reyin initializer.
class ReyinConfig {
  /// Creates a configuration.
  ///
  /// [autoAdvanceJobs], [jobStep] and [discoveryDelay] exist so editor tests can
  /// drive the fake deterministically; the real engine keeps its own job timing
  /// and ignores them. [simulator] selects the deterministic printer simulator.
  const ReyinConfig({
    this.discoveryDelay = Duration.zero,
    this.autoAdvanceJobs = true,
    // Only the fake consumes the step length; the engine schedules itself.
    this.jobStep = const Duration(milliseconds: 300),
    // Real transports are selected by the manager mode on each platform.
    this.simulator = false,
    this.pdfInput = false,
  });

  /// Fake-only: how long one simulated job step takes.
  final Duration jobStep;

  /// Fake-only: how long a discovery query pretends to search.
  final Duration discoveryDelay;

  /// Use the in-process printer simulator instead of real transports.
  final bool simulator;

  /// Accept PDF documents (print and the in-app IPP server). Off by default:
  /// PDF is parsed in the app process with no sandbox (a known limitation), so a
  /// PDF job is refused with E_UNSUPPORTED_FORMAT until this is true.
  final bool pdfInput;

  /// Fake-only: advance simulated jobs on a timer.
  final bool autoAdvanceJobs;
}
