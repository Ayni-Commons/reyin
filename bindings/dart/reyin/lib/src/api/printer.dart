// SPDX-License-Identifier: MIT OR Apache-2.0
// Printer discovery, status and capability values for the Reyin Dart binding.
import 'package:reyin_types/reyin_types.dart';

/// How a printer was discovered.
enum TransportKind { usb, bluetoothClassic, ble, tcp, simulator, ipp }

/// The transport address of a discovered printer.
class DeviceAddress {
  /// Creates an address.
  const DeviceAddress({required this.address, required this.kind});

  /// The transport-specific address text.
  final String address;

  /// The kind of transport.
  final TransportKind kind;

  @override
  String toString() {
    final parts = <String>[kind.name, address];
    return parts.join(':');
  }
}

/// The state a printer reports.
enum PrinterState { idle, processing, stopped }

/// A condition that stops a printer or degrades its output.
sealed class PrinterStateReason {
  const PrinterStateReason();
}

/// The media supply is empty.
final class MediaEmpty extends PrinterStateReason {
  /// Creates the reason.
  const MediaEmpty();
}

/// The printer is waiting for media to be inserted.
final class MediaNeeded extends PrinterStateReason {
  /// Creates the reason.
  const MediaNeeded();
}

/// Media is jammed in the mechanism.
final class MediaJam extends PrinterStateReason {
  /// Creates the reason.
  const MediaJam();
}

/// The remaining media is running out.
final class MediaLow extends PrinterStateReason {
  /// Creates the reason.
  const MediaLow();
}

/// A cover or the print head is open.
final class CoverOpen extends PrinterStateReason {
  /// Creates the reason.
  const CoverOpen();
}

/// The ribbon or marker supply is exhausted.
final class MarkerSupplyEmpty extends PrinterStateReason {
  /// Creates the reason.
  const MarkerSupplyEmpty();
}

/// The ribbon or marker supply is low.
final class MarkerSupplyLow extends PrinterStateReason {
  /// Creates the reason.
  const MarkerSupplyLow();
}

/// The print head exceeded its safe temperature.
final class HeadTooHot extends PrinterStateReason {
  /// Creates the reason.
  const HeadTooHot();
}

/// The device is paused at its own panel.
final class PausedReason extends PrinterStateReason {
  /// Creates the reason.
  const PausedReason();
}

/// The printer is not reachable.
final class OfflineReason extends PrinterStateReason {
  /// Creates the reason.
  const OfflineReason();
}

/// The printer refuses the loaded media.
final class MediaNotAuthorized extends PrinterStateReason {
  /// Creates the reason.
  const MediaNotAuthorized();
}

/// The cutter reported a fault.
final class CutterError extends PrinterStateReason {
  /// Creates the reason.
  const CutterError();
}

/// A condition the binding does not name; UIs should still display the raw text.
final class OtherReason extends PrinterStateReason {
  /// Creates the reason from the device text.
  const OtherReason(this.text);

  /// The device-reported condition text.
  final String text;
}

/// The media currently loaded in a printer, when reported.
class LoadedMedia {
  /// Creates a loaded-media value.
  const LoadedMedia({this.tracking, this.size});

  /// The tracking mode currently active.
  final MediaTracking? tracking;

  /// The loaded media size, when reported.
  final MediaSize? size;
}

/// One point-in-time status reply.
class PrinterStatus {
  /// Creates a status.
  const PrinterStatus({
    required this.state,
    this.pageCompleted = false,
    this.media,
    this.reasons = const {},
    this.batchRemaining,
    this.labelsPrinted,
  });

  /// The high-level state.
  final PrinterState state;

  /// Whether a page just finished.
  final bool pageCompleted;

  /// The loaded media, if reported.
  final LoadedMedia? media;

  /// Conditions that stop or degrade printing.
  final Set<PrinterStateReason> reasons;

  /// Labels left in the current batch, if reported.
  final int? batchRemaining;

  /// Cumulative label counter, if reported.
  final int? labelsPrinted;
}

/// A command language supported by a printer.
enum PrintLanguage {
  zpl,
  tspl,
  epl,
  cpcl,
  escpos,
  dymo,
  brotherQl,
  brotherPt,
  niimbot,
  catPrinter,
  ipp,
}

/// What a connected printer can do.
class Capabilities {
  /// Creates a capability list.
  const Capabilities({
    required this.resolutions,
    required this.maxWidthDots,
    required this.minLengthUm,
    required this.maxLengthUm,
    required this.labelModes,
    required this.mediaTracking,
    required this.printMethods,
    required this.darknessPct,
    required this.speedIpsX10,
    required this.rolls,
    required this.features,
    this.bidirectional = false,
    this.mediaOffset,
    this.tearOffset,
  });

  /// Supported print resolutions.
  final List<Dpi> resolutions;

  /// Widest printable area, in dots.
  final int maxWidthDots;

  /// Shortest allowable label, in micrometres.
  final int minLengthUm;

  /// Longest allowable label, in micrometres.
  final int maxLengthUm;

  /// Supported label handling modes.
  final List<LabelMode> labelModes;

  /// Supported media tracking modes.
  final List<MediaTracking> mediaTracking;

  /// Supported print methods.
  final List<PrintMethod> printMethods;

  /// Darkness range in percent.
  final IntRange darknessPct;

  /// Speed range in inches per second times ten.
  final IntRange speedIpsX10;

  /// The rolls this printer exposes.
  final List<Roll> rolls;

  /// Driver-level feature flags.
  final Set<Feature> features;

  /// Whether the printer answers status queries.
  final bool bidirectional;

  /// Media offset range in micrometres, when adjustable.
  final IntRange? mediaOffset;

  /// Tear-off offset range in micrometres, when adjustable.
  final IntRange? tearOffset;
}

/// A printer known to the manager.
class PrinterInfo {
  /// Creates a printer description.
  const PrinterInfo({
    required this.id,
    required this.address,
    required this.name,
    required this.state,
    required this.profileId,
    this.lastSeen,
    this.needsSetup = false,
  });

  /// Stable id used by every printer call.
  final String id;

  /// Transport address.
  final DeviceAddress address;

  /// Display name.
  final String name;

  /// Last known state.
  final PrinterState state;

  /// The device profile matched to this printer.
  final String profileId;

  /// The last time the printer answered, when known.
  final DateTime? lastSeen;

  /// Whether the user still has to choose language and DPI.
  final bool needsSetup;
}
