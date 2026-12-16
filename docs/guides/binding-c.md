# C ABI guide

For an app developer who links Reyin from C, C++ or any language with a C foreign-function interface. The
library is `reyin-ffi`. You get the engine's manager, printer and job calls through one header,
`crates/reyin-ffi/include/reyin.h`. Nothing here is published: you build the library from this repository.
What each language offers is in [binding parity](binding-parity.md).

Commands below were run on 2026-12-11 on an Apple-silicon Mac (macOS, Rust 1.99.1); the short result is in the table next to each one.

## Install

You need Rust (the repository pins the version in `rust-toolchain.toml`) and a C compiler.

| Command | Result |
| --- | --- |
| `cargo build -p reyin-ffi --features sim` | Ran: finished with no error and wrote `libreyin_ffi.dylib` under `target/debug/` (`.so` or `.dll` on other systems), with the in-process simulator. Use `--features system` for real USB, Bluetooth and TCP printers, `--features host-ble` for `"mode":"host-ble"`, and `--features sim,pdf-worker` before the `pdf_worker` setting works (without it the config is refused). |

## First print to the simulator

The shipped example, `crates/reyin-ffi/examples/print_template.c`, prints a template with two records. The
script `scripts/run-c-harness.sh` builds the library, compiles the example and a smoke test, and runs both:

| Command | Result |
| --- | --- |
| `scripts/run-c-harness.sh` | Ran: printed `simulator C ABI: 3 labels confirmed; stale handles rejected` and `template-print: 2 labels completed`. It uses `CARGO_TARGET_DIR` when you set it. |

The calls in that example, in order. Every function returns a status number; 0 is success, and the output
comes back through the last argument.

~~~c
#include "reyin.h"

ReyinManager *manager = NULL;
reyin_manager_new("{\"data_dir\":\"/tmp/reyin\",\"mode\":\"simulator\"}", &manager);

char *printers = NULL;                               /* JSON list of printers */
reyin_manager_discover_sync(manager, 100, &printers);
/* ... read an "id" from the JSON ... */
reyin_string_free(printers);                         /* every returned string is freed once */

ReyinPrinter *printer = NULL;
reyin_manager_printer(manager, id, &printer);
ReyinJob *job = NULL;
reyin_printer_submit_sync(printer, descriptor_json, NULL, 0, "{\"copies\":1}", &job);
char *result = NULL;
reyin_job_wait_sync(job, &result);                   /* JSON with "state":"completed" */
reyin_string_free(result);

reyin_job_free(job);                                 /* free handles before the manager */
reyin_printer_free(printer);
reyin_manager_free(manager);
~~~

The `mode` is `"simulator"` for tests, `"system"` for real printers (needs the `system` feature) or
`"host-ble"` when the host app supplies Bluetooth. Add `"pdf_input": true` to accept PDF; it is off by
default. Each call also has a callback form and a length-taking form (`_n`); see the header.

## Errors

A call that fails returns a status number from 1 to 24. Right after it, `reyin_last_error_json()` returns the
stable code string (for example `E_PRINTER_NOT_FOUND`), a message and whether a retry may help. The
status-to-code table is the [error codes table](binding-parity.md#error-codes). Codes the engine has but the
binding does not name come back as status 23, `E_INTERNAL`. A freed or stale handle returns
`E_INVALID_DOCUMENT`. Free every returned string with `reyin_string_free`, exactly once.

## Limits

- The header offers no QR calls and no printer info or loaded-media call ([parity](binding-parity.md#follow-ups)).
- Not published; no physical printer was tried. The simulator is the only evidence.
- PDF is off by default and, in this ABI, can run in a worker child (`pdf_worker` in the config).

Next: [Node.js](binding-node.md), [Python](binding-python.md), [Dart and Flutter](binding-dart.md),
[binding parity](binding-parity.md).
