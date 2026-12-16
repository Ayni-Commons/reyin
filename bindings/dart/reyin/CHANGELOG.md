# Changelog

## Unreleased

- `ErrorCode.closed` (`E_CLOSED`) is new: a call on a manager, printer or job after the
  manager closed fails with it instead of `ErrorCode.internal`, as in the Node.js and Python
  bindings.

- Breaking, security: `ErrorCode.insecureChannel` (`E_INSECURE_CHANNEL`) is new. `ws://` to a
  hub on a LAN or any host that is not a literal loopback address no longer connects, a hub
  with a private or self-signed certificate needs a pairing fingerprint (the operating-system
  certificate store is no longer read) and a non-loopback IPP bind address is refused.
- Security: `sync.connect` and `sync.pair` refuse plaintext `ws` to any host that is
  not a literal loopback address, refuse user information and odd host spellings,
  and refuse a pairing fingerprint combined with a plaintext hub (it was dropped
  silently before). `startIppServer` refuses a non-loopback bind address. Refusals
  carry the error code `E_INSECURE_CHANNEL`. TLS for sync is 1.3 only, with the
  bundled public roots; `SSL_CERT_FILE` and `SSL_CERT_DIR` have no effect.
- Breaking: `Templates.importTable` rejects `.xlsx` and `.xlsm` files with
  `E_UNSUPPORTED_FORMAT`. XLSX import is temporarily disabled for safety until a
  hardened reader ships; export the sheet as CSV.

## 0.1.0-alpha.1

- Full editor Dart API matching the editor contract (`reyin_fake`): Reyin.init/discover/printers/printer/events/jobs/job/startIppServer/
  sync/renderer/templates/qr/dispose, Printer info/capabilities/status/submit/
  applySettings/setMedia/activeMedia/calibrate/identify, Document.bytes/file/label,
  Job info/events/cancel/hold/release/resume, Renderer.layoutPreview, Templates
  check/form/resolve/importTable/builtins/builtin, Qr validate/parse/fit/bestFit/
  verify/toSvg/toPng, IppServerHandle queues/setShared/stop, the full SyncClient
  surface, and the KeyStore interface. test/contract_test.dart references every
  public contract type and member; test/qr_payload_test.dart covers round-trip
  equality and malformed input for every QR payload format.
- Host backends: Android USB file descriptors (duplicated, owned by Rust), BLE,
  Classic SPP and NSD (full-record TXT re-registration); iOS CoreBluetooth +
  NetService; macOS NetService registrar; the Rust transport core keeps all
  protocol logic. DNS-SD ops are routed with the nsd. prefix.
- Native fixes: dispose waits for in-flight callbacks instead of returning busy,
  Android 14 non-exported receiver registration, BLE write-without-response
  completion on Apple, arbitrary-size base64 BLE writes, Apple NSD service type
  without the domain suffix, Apple Bluetooth permission gating, host-request
  cancellation, pairing-offer URI decoding (result.uri), host-cancel JSON release.
- The whole lib/src/api tree was re-authored clean-room from reyin-core's specs and
  Rust wire shapes; the literal-source similarity check against reyin_fake reports
  zero shared non-declarative body blocks for all 12 files (before/after table in the
  spec). The QR payload serializers/parsers were written clean-room in Dart from
  docs/standards/qr-payload-formats.md;
  only public API names come from the editor contract, not implementation code from the former Flutter editor.
- Fixed QR payload correctness: ECI now set for non-ASCII, byte-length-aware Pix TLV
  parsing (accented merchant/city), EPC reference/text mutual exclusion, RFC 5545
  event serialization, floating events keep wall time in the wire form, GS1 rejects
  impossible dates, and the restored public escape/unescape/splitFields and static
  parse helpers are covered by the contract test.
- URL-shaped specialised payloads fall through to UrlPayload, IppServerHandle queues
  reflect shared state and clear after stop, and the parser/contract tests cover the
  remaining enum values and AppStore/Raw wire forms.
- Static `parse` helpers now reject short/garbage input instead of throwing, vCard
  text escapes CR/LF per RFC 6350/Rust escape_text, the contract test references every
  public enum constant, and the QR suite covers app-store/raw wire round-trips and
  engine acceptance in addition to the parseable formats.
- Re-authored the example/test in-memory key stores as independent defensive-copy
  helpers; fixed day-of-year derivation for floating events and GS1 expiry in positive
  UTC offsets, EPC single-remittance-line serialization, malformed-Pix null handling,
  iCalendar literal-backslash unescaping, full ErrorCode contract references, fake
  exception string format, and Pix field-length validation.
- Added an engine-acceptance test that sends every payload's wire form through the
  Rust `qrValidate` path and parses an event through the Rust `qrParse` path.
- The native library is built from bindings/dart/rust (reyin-dart-glue) with
  build.sh (desktop) and tool/build_mobile.sh (Android/iOS/macOS).
- Tests: nine Rust ABI tests (including the dispose/in-flight regression), Flutter
  contract/host-routing/simulator suites, and the example integration plus
  host-routing tests run on Android, iOS and macOS.
