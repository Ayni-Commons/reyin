// SPDX-License-Identifier: MIT OR Apache-2.0
// QR fit, suggestion and verification values for the Reyin Dart API.
import 'package:reyin_types/reyin_types.dart';

import 'qr_payload.dart';

/// A logo reservation inside a QR symbol.
class LogoSpec {
  /// Creates a logo reservation.
  const LogoSpec({required this.widthUm, required this.heightUm});

  /// Creates a square reservation with [sideUm] sides.
  const LogoSpec.square(int sideUm)
      : heightUm = sideUm,
        widthUm = sideUm;

  /// Reserved width, in micrometres.
  final int widthUm;

  /// Reserved height, in micrometres.
  final int heightUm;
}

/// The inputs used to choose a QR version and module size.
class FitRequest {
  /// Creates a fit request.
  const FitRequest({
    required this.payload,
    required this.areaWidthDots,
    required this.areaHeightDots,
    required this.dpi,
    this.minModuleUm = 400,
    this.eccMin = Ecc.m,
    this.logo,
    this.structured,
    this.version,
  });

  /// Bytes that will be encoded.
  final EncodedPayload payload;

  /// Available width in dots, quiet zone included.
  final int areaWidthDots;

  /// Available height in dots, quiet zone included.
  final int areaHeightDots;

  /// Printer resolution the dots refer to.
  final int dpi;

  /// Smallest acceptable module, in micrometres.
  final int minModuleUm;

  /// Lowest acceptable error-correction level.
  final Ecc eccMin;

  /// Optional logo overlay.
  final LogoSpec? logo;

  /// Structured form of the payload, used for field-aware suggestions.
  final QrPayload? structured;

  /// A pinned QR version, or null to pick one.
  final int? version;
}

/// A QR symbol as a row-major module matrix.
class QrMatrix {
  /// Creates a matrix.
  const QrMatrix({
    required this.modules,
    required this.size,
    required this.version,
  });

  /// Row-major dark/light bits.
  final List<bool> modules;

  /// Side length in modules, including the quiet zone.
  final int size;

  /// QR version 1 to 40.
  final int version;

  /// Whether the module at ([x], [y]) is dark.
  bool module(int x, int y) {
    final inRange = x >= 0 && y >= 0 && x < size && y < size;
    if (!inRange) return false;
    final offset = y * size;
    return modules[offset + x];
  }
}

/// A change that can make a payload fit.
sealed class Suggestion {
  const Suggestion();
}

/// Switch to a denser payload format.
final class ShorterFormatSuggestion extends Suggestion {
  /// Creates the suggestion.
  const ShorterFormatSuggestion(this.format);

  /// The format to switch to.
  final String format;
}

/// Remove optional payload fields.
final class DropFieldsSuggestion extends Suggestion {
  /// Creates the suggestion.
  const DropFieldsSuggestion(this.fields);

  /// The fields that may be removed.
  final List<String> fields;
}

/// Enlarge the available area.
final class LargerAreaSuggestion extends Suggestion {
  /// Creates the suggestion.
  const LargerAreaSuggestion(this.minSideUm);

  /// Smallest side length that would work, in micrometres.
  final int minSideUm;
}

/// Print at a higher resolution.
final class HigherDpiSuggestion extends Suggestion {
  /// Creates the suggestion.
  const HigherDpiSuggestion(this.dpi);

  /// The resolution to try.
  final int dpi;
}

/// The outcome of a fit calculation.
sealed class FitResult {
  const FitResult();
}

/// The payload fits at the requested constraints.
final class QrFits extends FitResult {
  /// Creates a successful fit.
  const QrFits({
    required this.version,
    required this.ecc,
    required this.moduleDots,
    required this.moduleUm,
    required this.sizeUm,
    required this.symbol,
  });

  /// Chosen QR version.
  final int version;

  /// Chosen error-correction level.
  final Ecc ecc;

  /// Module size in printer dots.
  final int moduleDots;

  /// Module size in micrometres.
  final int moduleUm;

  /// Symbol side in micrometres, quiet zone included.
  final int sizeUm;

  /// The encoded matrix.
  final QrMatrix symbol;
}

/// The payload only fits with ECC L, which was not allowed.
final class QrFitsOnlyAtL extends FitResult {
  /// Creates a result.
  const QrFitsOnlyAtL(this.suggestions);

  /// Suggestions that would make it fit at the minimum ECC.
  final List<Suggestion> suggestions;
}

/// The payload does not fit any allowed symbol.
final class QrTooLarge extends FitResult {
  /// Creates a result.
  const QrTooLarge({required this.bytesOver, required this.suggestions});

  /// Bytes beyond the largest symbol's capacity.
  final int bytesOver;

  /// Suggestions that could make it fit.
  final List<Suggestion> suggestions;
}

/// The outcome of checking a rendered QR region.
class VerifyResult {
  /// Creates a verification result.
  const VerifyResult({required this.ok, this.failures = const []});

  /// Whether the rendered symbol verified.
  final bool ok;

  /// Explanations when verification failed.
  final List<String> failures;
}
