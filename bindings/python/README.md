# reyin (Python binding)

Python 3.10+ binding for Reyin. Print labels and documents to thermal printers
from scripts, Django/FastAPI back offices and Raspberry Pi kiosks. The wheel is
an abi3 PyO3 extension (one wheel per platform, CPython 3.10+) with a typed
Python layer, asyncio and blocking facades, and a `reyin` console script.

- Asyncio API: `reyin.Manager`, `reyin.Printer`, `reyin.Job`.
- Blocking API: `reyin.sync.Manager` (same operations, no event loop).
- Typed dataclasses and `.pyi` stubs (`py.typed`), checked with `mypy --strict`.
- Structured QR payloads: `reyin.qr` (fit, SVG, PNG).
- Generated schema models: `reyin.schema` (LabelDocument, MediaProfile,
  DeviceProfile) as frozen dataclasses built from `schemas/`.
- Errors raise `reyin.ReyinError(code, message, retryable)`.
- The GIL is released during all blocking Rust work.

## Install

This is a pre-release (`0.1.0a3`); publishing it to PyPI is a maintainer step, so until it appears there, build
and install the wheel from a checkout (requires Rust and maturin):

```console
cd bindings/python
maturin build --release
python -m pip install target/wheels/reyin-*.whl
```

## Quickstart (asyncio)

```python
import asyncio
import reyin

async def main() -> None:
    async with await reyin.Manager.create(data_dir="~/.reyin") as manager:
        printers = await manager.discover(timeout=5.0)
        printer = await manager.printer(printers[0].id)
        job = await printer.submit(
            reyin.Document.png("label.png"),
            reyin.PrintOptions(copies=2, darkness_pct=70),
        )
        async for event in job.events():
            print(event)
        print((await job.wait()).state)

asyncio.run(main())
```

## Quickstart (blocking)

```python
import reyin

# pdf_input=True: PDF input is off by default (see Documents below).
manager = reyin.sync.Manager(data_dir="~/.reyin", pdf_input=True)
try:
    printer = manager.printer("zebra-zd421-xxxx")
    info = printer.print(reyin.Document.pdf("label.pdf"))
    print(info.state)
finally:
    manager.close()
```

## Simulator

`Manager.create(..., simulator=True)` and
`reyin.sync.Manager(..., simulator=True)` register one in-process ZPL printer
(`zebra-zd421-203`) for tests and demos. In simulator mode a submit without
`media_size` uses 50 x 40 mm so the examples work as written.

```console
python examples/full_api.py       # exercises the documented API on the simulator
python examples/print_template.py # a template with two data-merge records
```

## Documents

PDF input is off by default: a PDF job raises `ReyinError` (`E_UNSUPPORTED_FORMAT`)
unless the manager is created with `pdf_input=True` (also `--pdf-input` on the
`reyin` console script), because PDF is parsed with no sandbox (a known limitation).
With it on, PDF is rendered in-process by this binding; there is no worker option yet. For
untrusted PDFs use the daemon or the worker-enabled CLI/C ABI (follow-up package
`embedders-bindings`).

`reyin.Document` accepts PNG, JPEG, PDF, PWG Raster, URF, raw printer commands
and label documents:

```python
reyin.Document.png("label.png")
reyin.Document.pdf("label.pdf")
reyin.Document.bytes(png_bytes, format="png")
reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")
reyin.Document.label(reyin.schema.LabelDocument(...), data=[{"name": "A"}])
```

The schema models in `reyin.schema` are generated from the repository's
`schemas/` JSON Schema files; regenerate them with:

```console
python generate_dataclasses.py          # write python/reyin/_generated.py
python generate_dataclasses.py --check  # fail when stale (pytest does this)
```

## QR codes

```python
import reyin

fit = reyin.qr.fit(
    reyin.qr.Wifi(ssid="Office", password="secret123"), size_mm=25, dpi=203
)
if isinstance(fit, reyin.qr.Fits):
    print(fit.version, fit.ecc, fit.module_dots)
svg = reyin.qr.to_svg(reyin.qr.Url("https://example.com"))
png = reyin.qr.to_png(reyin.qr.Url("https://example.com"))
```

ECC level L is available but may not scan reliably; the default is M. `fit`
returns `Fits` or `TooLarge` with suggestions (`FitsOnlyAtL` is no longer returned).

## CLI

The wheel installs a `reyin` console script implemented over the public API:

```console
reyin version
reyin discover --timeout 5
reyin printers
reyin print label.png --format png --copies 2 --darkness 70
```

## Testing and typing

```console
python -m pip install -e ".[test]"   # pytest, pytest-asyncio, mypy
python -m pytest
python -m mypy
```

The suite runs against the simulator and covers the blocking and asyncio
facades, events (including bounded-bus overflow), QR fitting, schema models,
GIL release while Rust blocks (counter delta around the blocking call), and
interpreter/event-loop teardown. `mypy --strict` is verified with the
`>=1.10` floor (1.14.1) and a current 2.x release.

## Wheel matrix

abi3 wheels for CPython 3.10+:

| Target | Platform tag |
| --- | --- |
| x86_64-unknown-linux-gnu | manylinux2014 x86_64 |
| aarch64-unknown-linux-gnu | manylinux2014 aarch64 |
| armv7-unknown-linux-gnueabihf | linux armv7 (Raspberry Pi) |
| x86_64-unknown-linux-musl | musllinux_1_2 x86_64 |
| aarch64-unknown-linux-musl | musllinux_1_2 aarch64 |
| universal2-apple-darwin | macOS universal2 |
| x86_64-pc-windows-msvc | Windows x64 |
| aarch64-pc-windows-msvc | Windows arm64 |

`scripts/build-wheels.sh` builds the installed targets and the sdist;
`scripts/verify-wheel.sh` installs one wheel in a throwaway venv and runs the
documented-API example. Only the host target can be built without cross
toolchains.

The sdist is a source archive of the binding inside the Cargo workspace, with
maturin synthesizing the root `pyproject.toml`. The profile data is embedded
with `include_dir!("$CARGO_MANIFEST_DIR/profiles")` from
`crates/reyin-profiles/profiles`, inside the path-dependency crate that maturin
already packs, so the archive contains the data (moving the profiles there
resolved the former "missing top-level `profiles/`" limitation). A
standalone-sdist `pip install` is a release-packaging check; the wheels are
self-contained and are what a future `pip install reyin` would serve.

## Notes and limits

- The native manager owns a multi-thread Tokio runtime. Every blocking call
  detaches the GIL; the asyncio facade runs calls on worker threads.
- Cancelling an asyncio task abandons the wait but does not interrupt a call
  already inside the engine.
- Event iterators poll in 100 ms slices and close promptly when the manager
  shuts down. Streams stay bounded (the core bus holds 1024 events, and the
  asyncio bridge uses a bounded queue): a consumer that falls behind gets an
  explicit `ReyinError` ("event stream overflowed") instead of unbounded
  buffering or silent loss. An idle poll timeout is not end-of-stream, so a
  quiet printer does not lose later events. A `Job.events()` iterator for an
  already terminal job yields one synthetic terminal event and stops; the
  snapshot is re-read after subscribing (the bus has no replay), and after an
  overflow a finished job is still reported from the journal.
- PDF input is off unless `pdf_input=True`; PDF rendering then uses the built-in Rust
  renderer (`hayro`, the `reyin-pdf` default); no PDFium binary is needed or bundled in the wheel.
- No PyPI publication or real-hardware verification is part of this package's
  local verification.
