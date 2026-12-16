// SPDX-License-Identifier: MIT OR Apache-2.0
// Stability contract for the errors surfaced by the Reyin Dart binding.
// The enum names and wire strings are the cross-repository editor contract; the
// implementation below is written for this binding.
import 'package:meta/meta.dart' as meta;

/// Stable failure codes used by every Reyin call.
enum ErrorCode {
  /// The printer reports no media.
  mediaEmpty('E_MEDIA_EMPTY'),

  /// A cover or door is open.
  coverOpen('E_COVER_OPEN'),

  /// The ribbon is exhausted.
  ribbonOut('E_RIBBON_OUT'),

  /// The device is not reachable.
  printerOffline('E_PRINTER_OFFLINE'),

  /// No printer has this id.
  printerNotFound('E_PRINTER_NOT_FOUND'),

  /// No job has this id.
  jobNotFound('E_JOB_NOT_FOUND'),

  /// The link did not answer in time.
  transportTimeout('E_TRANSPORT_TIMEOUT'),

  /// The link disappeared.
  transportGone('E_TRANSPORT_GONE'),

  /// The link is still finishing previous work.
  transportBusy('E_TRANSPORT_BUSY'),

  /// The link reported a broken pipe.
  transportPipe('E_TRANSPORT_PIPE'),

  /// The OS has not granted a required permission.
  permissionRequired('E_PERMISSION_REQUIRED'),

  /// The device rejected an option.
  unsupportedOption('E_UNSUPPORTED_OPTION'),

  /// The payload format cannot be printed by this binding.
  unsupportedFormat('E_UNSUPPORTED_FORMAT'),

  /// The payload is malformed.
  invalidDocument('E_INVALID_DOCUMENT'),

  /// The payload exceeds a size limit.
  documentTooLarge('E_DOCUMENT_TOO_LARGE'),

  /// The QR payload cannot fit the requested area.
  qrDoesNotFit('E_QR_DOES_NOT_FIT'),

  /// A rendered QR code failed verification.
  qrVerifyFailed('E_QR_VERIFY_FAILED'),

  /// The media profile id is not installed.
  profileNotFound('E_PROFILE_NOT_FOUND'),

  /// The driver id is not installed.
  driverNotFound('E_DRIVER_NOT_FOUND'),

  /// The job journal could not be read or written.
  journal('E_JOURNAL'),

  /// Workspace sync failed.
  sync('E_SYNC'),

  /// Authentication failed.
  auth('E_AUTH'),

  /// An unexpected internal failure.
  internal('E_INTERNAL'),

  /// A channel was refused by the channel policy: plaintext to a host that is
  /// not a literal loopback address, a certificate pin with a plaintext URL, or
  /// an endpoint that is not accepted (user information, odd host spelling).
  insecureChannel('E_INSECURE_CHANNEL'),

  /// The manager, printer or job handle was used after the manager closed.
  closed('E_CLOSED');

  const ErrorCode(this.code);

  /// The stable string carried over the wire.
  final String code;

  /// Converts a wire string back to its code; unknown values become [internal].
  @meta.internal
  static ErrorCode fromWire(String? wireCode) {
    final known = <String, ErrorCode>{
      for (final value in ErrorCode.values) value.code: value,
    };
    return known[wireCode] ?? ErrorCode.internal;
  }
}

/// The failure value returned by the Reyin API.
class ReyinException implements Exception {
  /// Creates an exception carrying a stable [code].
  const ReyinException({
    required this.code,
    required this.message,
    this.retryable = false,
  });

  /// The stable failure code.
  final ErrorCode code;

  /// A human-readable explanation that never contains secrets.
  final String message;

  /// Whether an identical call may succeed when repeated.
  final bool retryable;

  /// The code and message in one debug line.
  @override
  String toString() {
    final label = code.code;
    return 'ReyinException: ' + label + ': ' + message;
  }
}
