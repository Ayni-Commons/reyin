# Python guide

For an app developer or script author who prints from Python 3.10 or later. The package is `reyin` in
`bindings/python` (one abi3 wheel per platform, typed, with an asyncio and a blocking interface). It is not
on PyPI yet: you build the wheel from this repository. What each language offers is in
[binding parity](binding-parity.md).

Commands below were run on 2026-12-11 on an Apple-silicon Mac (macOS, Rust 1.99.1); the short result is in the table next to each one.

## Install

You need Python 3.10+, the Rust toolchain and `maturin` (`pip install maturin`, in a virtual environment; the `python` command below is the one in that environment). The wheel is written under the cargo target folder (`target/wheels/` unless `CARGO_TARGET_DIR` is set).

| Command | Result |
| --- | --- |
| `cd bindings/python` | Ran: ok |
| `maturin build --release` | Ran: about 1.5 minutes after the engine was built; wrote `reyin-0.1.0a2-cp310-abi3-macosx_11_0_arm64.whl`. |
| `python -m pip install target/wheels/reyin-*.whl` | Ran: installed in a virtual environment. |

## First print to the simulator

| Command | Result |
| --- | --- |
| `python examples/full_api.py` | Ran: ended with `full python API ok` (jobs `completed`, `reyin_error: E_PRINTER_NOT_FOUND`). |
| `python examples/print_template.py` | Ran: `template-print: 2 labels completed`. |

The same, blocking (no event loop):

~~~python
import reyin

manager = reyin.sync.Manager(data_dir="/tmp/reyin", simulator=True)
try:
    printer = manager.printer(manager.discover(timeout=5.0)[0].id)
    info = printer.print(reyin.Document.png("label.png"), reyin.PrintOptions(copies=2))
    print(info.state)                 # completed
finally:
    manager.close()
~~~

With asyncio, use `reyin.Manager.create(...)` as an async context manager and `await` each call; `job.events()`
is an async iterator. In simulator mode a submit without `media_size` uses 50 x 40 mm.

## Errors

Every failure raises `reyin.ReyinError` with `code`, `message` and `retryable`. The codes are the ones in the
[error codes table](binding-parity.md#error-codes).

~~~python
try:
    printer.print(reyin.Document.pdf("label.pdf"))
except reyin.ReyinError as error:
    if error.code == "E_UNSUPPORTED_FORMAT":
        ...   # PDF input is off: create the manager with pdf_input=True
    else:
        raise
~~~

A closed manager raises `E_CLOSED` with the message "manager is closed", the same code as the Node.js and
Dart bindings.

## Limits

- PDF input is off by default and is parsed in your process with no sandbox (AR-1).
- Python has no preview call; cancelling an asyncio task stops waiting but does not stop a call already in the engine.
- Not published on PyPI; the source archive only builds inside this repository; no physical printer was tried.

Next: the package README (`bindings/python/README.md`) for QR codes, schema models and typing, and
[binding parity](binding-parity.md).
