// SPDX-License-Identifier: MIT OR Apache-2.0
// Exact label-preview values returned by the Reyin renderer.
import 'dart:typed_data';

/// How serious a layout warning is.
enum LayoutWarningSeverity { info, warning, error }

/// The position of one element inside the preview raster, in printer dots.
class ElementBox {
  /// Creates a box.
  const ElementBox({
    required this.widthDots,
    required this.heightDots,
    required this.xDots,
    required this.yDots,
    required this.elementId,
  });

  /// Width of the element, in dots.
  final int widthDots;

  /// Height of the element, in dots.
  final int heightDots;

  /// Left edge, in dots.
  final int xDots;

  /// Top edge, in dots.
  final int yDots;

  /// The element id from the label document.
  final String elementId;
}

/// A layout problem reported while rendering.
class LayoutWarning {
  /// Creates a warning.
  const LayoutWarning({
    required this.message,
    this.elementId,
    this.severity = LayoutWarningSeverity.warning,
  });

  /// The text shown to the user.
  final String message;

  /// The element involved, if any.
  final String? elementId;

  /// How serious the problem is.
  final LayoutWarningSeverity severity;
}

/// The exact 1-bit preview: packed raster plus layout metadata.
class PreviewResult {
  /// Creates a preview.
  const PreviewResult({
    required this.heightDots,
    required this.widthDots,
    required this.raster,
    required this.dpi,
    this.elementBoxes = const [],
    this.warnings = const [],
  });

  /// Raster height, in dots.
  final int heightDots;

  /// Raster width, in dots.
  final int widthDots;

  /// Packed rows, most significant bit first; set bits are black.
  final Uint8List raster;

  /// Resolution the raster was produced for.
  final int dpi;

  /// Where each element landed.
  final List<ElementBox> elementBoxes;

  /// Non-fatal layout problems.
  final List<LayoutWarning> warnings;

  /// The number of bytes in one packed raster row.
  int get bytesPerRow {
    final wholeBytes = widthDots ~/ 8;
    final hasPartialByte = widthDots % 8 != 0;
    return hasPartialByte ? wholeBytes + 1 : wholeBytes;
  }

  /// Whether the dot at ([x], [y]) is black.
  bool isBlack(int x, int y) {
    final inside = x >= 0 && y >= 0 && x < widthDots && y < heightDots;
    if (!inside) return false;
    final row = y * bytesPerRow;
    final byte = row + (x >> 3);
    final bit = 7 - (x & 7);
    return ((raster[byte] >> bit) & 1) != 0;
  }
}
