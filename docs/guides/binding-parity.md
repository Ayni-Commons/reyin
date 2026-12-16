# Binding parity

Which public operation each language binding offers, and the error codes they share. The C ABI
(the C application binary interface: the functions a C program links to, declared in
`crates/reyin-ffi/include/reyin.h`), Node.js (`bindings/node/index.d.ts`), Python
(`bindings/python/python/reyin`) and Dart (`bindings/dart/reyin/lib`) all sit on the same
engine; this page says where they differ. The [bindings guide](bindings.md) shows how to use
each one.

Two tests keep this page true:

- `crates/reyin-ffi/tests/binding_parity.rs` reads the operations table: every name in a cell must
  be declared in that binding's surface, and the Node.js and Dart error code lists must match the
  error code table below.
- `status::tests::parity_page_lists_the_abi_statuses` in `crates/reyin-ffi/src/status.rs` checks
  the C status column against the number each code gets in the C library.

## Error codes

Every binding reports the same stable code strings. C returns the status number and puts the code
string in `reyin_last_error_json()`; Node.js sets `ReyinError.code` (type `ErrorCode`); Python sets
`ReyinError.code` (a plain string); Dart sets `ReyinException.code` (enum `ErrorCode`).

| Code | C status | Dart enum value |
| --- | --- | --- |
| `E_MEDIA_EMPTY` | 1 | `mediaEmpty` |
| `E_COVER_OPEN` | 2 | `coverOpen` |
| `E_RIBBON_OUT` | 3 | `ribbonOut` |
| `E_PRINTER_OFFLINE` | 4 | `printerOffline` |
| `E_PRINTER_NOT_FOUND` | 5 | `printerNotFound` |
| `E_JOB_NOT_FOUND` | 6 | `jobNotFound` |
| `E_TRANSPORT_TIMEOUT` | 7 | `transportTimeout` |
| `E_TRANSPORT_GONE` | 8 | `transportGone` |
| `E_TRANSPORT_BUSY` | 9 | `transportBusy` |
| `E_TRANSPORT_PIPE` | 10 | `transportPipe` |
| `E_PERMISSION_REQUIRED` | 11 | `permissionRequired` |
| `E_UNSUPPORTED_OPTION` | 12 | `unsupportedOption` |
| `E_UNSUPPORTED_FORMAT` | 13 | `unsupportedFormat` |
| `E_INVALID_DOCUMENT` | 14 | `invalidDocument` |
| `E_DOCUMENT_TOO_LARGE` | 15 | `documentTooLarge` |
| `E_QR_DOES_NOT_FIT` | 16 | `qrDoesNotFit` |
| `E_QR_VERIFY_FAILED` | 17 | `qrVerifyFailed` |
| `E_PROFILE_NOT_FOUND` | 18 | `profileNotFound` |
| `E_DRIVER_NOT_FOUND` | 19 | `driverNotFound` |
| `E_JOURNAL` | 20 | `journal` |
| `E_SYNC` | 21 | `sync` |
| `E_AUTH` | 22 | `auth` |
| `E_INTERNAL` | 23 | `internal` |
| `E_INSECURE_CHANNEL` | 24 | `insecureChannel` |
| `E_CLOSED` (binding level, no C status) | - | `closed` |

The engine's registry (its full list of error codes) has more: batch, hook, flow, control API,
egress, upstream and secret codes. They belong to the daemon and automation surfaces; no binding operation returns them
today. The C ABI reports any of them as status 23 with the code `E_INTERNAL`, and Dart maps an
unknown code string to `ErrorCode.internal`; Node.js and Python would pass the string through
unchanged (follow-up 3).

### A handle used after close

A handle is the object or token a binding gives back for a manager, printer or job. After the
manager is closed, Node.js, Python and Dart report the same code, `E_CLOSED`, with the message "manager is closed". C does not yet (follow-up 2):

| Binding | Code |
| --- | --- |
| C | `E_INVALID_DOCUMENT` (a freed or stale token is an invalid handle) |
| Node.js | `E_CLOSED`, a binding-level code (type `NodeErrorCode`) |
| Python | `E_CLOSED` with the message "manager is closed" |
| Dart | `E_CLOSED`, enum value `ErrorCode.closed` |

## Operations

A dash means the binding does not offer the operation. C offers most calls in a blocking form
(`_sync`), a callback form and a length-taking form (`_n`); the table names the callback or only
form. Python offers each call twice: on the `async` classes (for asyncio, Python's event loop) and
on the blocking classes in `reyin.sync`.

| Operation | C | Node.js | Python | Dart |
| --- | --- | --- | --- | --- |
| Create the engine | `reyin_manager_new` | `Manager.create` | `Manager.create` | `Reyin.init` |
| Close the engine | `reyin_manager_free` | `close` | `close` | `dispose` |
| Engine events | `reyin_manager_subscribe` | `events` | `events` | `events` |
| Discover printers | `reyin_manager_discover` | `discover` | `discover` | `discover` |
| Known printers | `reyin_manager_printers_sync` | — | `printers` | `printers` |
| Add a printer by address | `reyin_manager_add_manual_sync` | — | — | — |
| Forget a printer | `reyin_manager_forget_sync` | — | — | — |
| Open a printer | `reyin_manager_printer` | `printer` | `printer` | `printer` |
| List jobs | `reyin_manager_jobs` | — | `jobs` | `jobs` |
| Open a job by id | `reyin_manager_job` | — | `job` | `job` |
| Printer info | — | — | `info` | `info` |
| Printer capabilities | `reyin_printer_capabilities_json` | `capabilities` | `capabilities` | `capabilities` |
| Printer status | `reyin_printer_status` | `status` | `status` | `status` |
| Loaded media profile | — | — | `active_media` | — |
| Set the media profile | `reyin_printer_set_media` | — | `set_media` | `setMedia` |
| Apply print settings | `reyin_printer_apply_settings` | — | `apply_settings` | `applySettings` |
| Calibrate | `reyin_printer_calibrate` | — | `calibrate` | `calibrate` |
| Identify the printer | `reyin_printer_identify` | — | `identify` | `identify` |
| Submit a document | `reyin_printer_submit` | `submit` | `submit` | `submit` |
| Submit and wait | `reyin_printer_print` | — | `print` | — |
| Job info | `reyin_job_info_json` | `info` | `info` | `info` |
| Wait for a job | `reyin_job_wait` | `wait` | `wait` | — |
| Job events | — | `events` | `events` | `events` |
| Cancel a job | `reyin_job_cancel` | `cancel` | `cancel` | `cancel` |
| Hold a job | `reyin_job_hold` | — | `hold` | `hold` |
| Release a held job | `reyin_job_release` | — | `release` | `release` |
| Resume a paused job | `reyin_job_resume` | — | `resume` | `resume` |
| Render a preview | — | `renderPreview` | — | `layoutPreview` |
| Fit a QR code | — | `fit` | `fit` | `fit` |
| QR code as SVG | — | `toSvg` | `to_svg` | `toSvg` |
| QR code as PNG | — | — | `to_png` | `toPng` |
| Version | `reyin_abi_version` | `version` | `version` | — |

Dart alone also offers templates, the IPP server, workspace sync, QR verification and parsing,
and the mobile host bridges; C alone lets the host app supply Bluetooth LE through a vtable (a
table of callback functions, `reyin_ble_host_register`). These
are left out of the table on purpose: they are platform features, not gaps.

## Follow-ups

1. **Node.js manager and job calls.** Node.js lacks known printers, jobs, open a job by id, hold,
   release, resume, set media, apply settings, calibrate and identify. Each is a native method, a
   typing and a test; together they are larger than a parity fix.
2. **One code for a closed handle in C** (Low, risk DEF-23). Node.js, Python and Dart report
   `E_CLOSED`; C still reports `E_INVALID_DOCUMENT` because a freed token looks like a bad one,
   and `E_CLOSED` has no C status number. Giving it one changes the C ABI, so it needs a design
   decision.
3. **Codes outside the typed list** (Low, risk DEF-24). Node.js would pass such a code through
   outside its `ErrorCode` type; no Node.js call returns one today.
4. **Smaller gaps.** Dart has no job wait or version; C and Node.js have no printer info or loaded
   media; Python has no preview; Node.js and Dart have no submit-and-wait; C has no QR calls.
