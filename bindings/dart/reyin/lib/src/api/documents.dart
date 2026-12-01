// SPDX-License-Identifier: MIT OR Apache-2.0
// Printable payload values for the Reyin Dart API. The class names and members
// are the cross-repository contract; the wire mapping below is this binding's own.
import 'dart:typed_data';

import 'package:reyin_types/reyin_types.dart';

/// How the bytes of a [BytesDocument] are interpreted.
enum DocumentFormat {
  /// Portable document.
  pdf,

  /// Raster image in PNG.
  png,

  /// Raster image in JPEG.
  jpeg,

  /// ZPL command stream.
  zpl,

  /// Printer-native command bytes.
  raw,

  /// UTF-8 text.
  text,
}

/// A printable payload: bytes, a file or a label with merge data.
sealed class Document {
  const Document();

  /// A payload built from [data] in [format].
  factory Document.bytes(DocumentFormat format, Uint8List data) = BytesDocument;

  /// A payload read from [path], optionally with an explicit [format].
  factory Document.file(String path, {DocumentFormat? format}) = FileDocument;

  /// A label document with optional merge records and secret values.
  factory Document.label(
    LabelDocument doc, {
    List<Map<String, Object?>> records,
    Map<String, Uint8List> secrets,
  }) = LabelContentDocument;

  /// The JSON shape a real binding accepts.
  Map<String, Object?> toWire();
}

/// A document read from a file on disk.
class FileDocument extends Document {
  /// Creates a file document.
  const FileDocument(this.path, {this.format});

  /// The file path the binding reads.
  final String path;

  /// An explicit format, or null to infer it from the extension.
  final DocumentFormat? format;

  @override
  Map<String, Object?> toWire() {
    final wire = <String, Object?>{'kind': 'file', 'path': path};
    final explicit = format;
    if (explicit != null) wire['format'] = explicit.name;
    return wire;
  }
}

/// A label document plus its merge inputs.
class LabelContentDocument extends Document {
  /// Creates a label document.
  const LabelContentDocument(
    this.document, {
    this.secrets = const {},
    this.records = const [],
  });

  /// The label to render.
  final LabelDocument document;

  /// Secret variable values; never persisted.
  final Map<String, Uint8List> secrets;

  /// One record per label to merge.
  final List<Map<String, Object?>> records;

  @override
  Map<String, Object?> toWire() {
    final wire = <String, Object?>{};
    wire['kind'] = 'label';
    wire['document'] = document.toJson();
    wire['secrets'] = secrets.keys.toList(growable: false);
    wire['records'] = records;
    return wire;
  }
}

/// A document made of bytes already in memory.
class BytesDocument extends Document {
  /// Creates a byte document.
  const BytesDocument(this.format, this.data);

  /// The payload format.
  final DocumentFormat format;

  /// The payload bytes.
  final Uint8List data;

  @override
  Map<String, Object?> toWire() {
    final wire = <String, Object?>{};
    wire['kind'] = 'bytes';
    wire['format'] = format.name;
    wire['data'] = data;
    return wire;
  }
}
