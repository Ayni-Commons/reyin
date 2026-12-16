"""Exercise the documented reyin Python API against the in-process simulator.

Run from a checkout (or a wheel installed next to one)::

    python examples/full_api.py

It prints one line per API area and finishes with "full python API ok".
"""

from __future__ import annotations

import asyncio
import pathlib
import tempfile

import reyin

ROOT = pathlib.Path(__file__).resolve().parents[3]
FIXTURES = ROOT / "tests" / "fixtures" / "inputs"
PNG_FIXTURE = FIXTURES / "gradient_400x300.png"


def show(name: str, value: object) -> None:
    print(f"{name}: {value}")


def media_profile() -> reyin.schema.MediaProfile:
    """A 50 x 40 mm die-cut media profile for the simulator."""
    return reyin.schema.MediaProfile(
        schema_version=1,
        id="example-50x40",
        name="Example 50x40",
        kind="die-cut",
        size=reyin.schema.MediaSize(width=50_000, length=40_000),
        labels_across=1,
        column_gap=0,
        corner_radius=0,
        margins=reyin.schema.Margins(top=0, right=0, bottom=0, left=0),
        dpi="use-printer",
        options=reyin.schema.PrintOptions(),
    )


def label_document() -> reyin.schema.LabelDocument:
    """A minimal valid label document (empty page)."""
    return reyin.schema.LabelDocument(
        schema_version=1,
        id="01ARZ3NDEKTSV4RRFFQ69G5FAV",
        name="Full API example",
        media=reyin.schema.LabelMedia(
            size=reyin.schema.MediaSize(width=50_000, length=40_000),
            kind="die-cut",
            dpi="use-printer",
        ),
        meta=reyin.schema.DocumentMeta(
            created="2026-01-01T00:00:00Z",
            modified="2026-01-01T00:00:00Z",
        ),
    )


async def async_demo(data_dir: pathlib.Path, scratch: pathlib.Path) -> None:
    # pdf_input=True: this demo prints a trusted PDF fixture; PDF input is off
    # by default (the PDF renderer has no sandbox).
    manager = await reyin.Manager.create(data_dir, simulator=True, pdf_input=True)
    try:
        show("version", reyin.version())

        printers = await manager.discover(timeout=1.0)
        show("discover", [printer.id for printer in printers])
        if not printers:
            raise SystemExit("the simulator discovered no printer")

        printer = await manager.printer(printers[0].id)
        info = await printer.info()
        show("printer.info", f"{info.id} {info.name} profile={info.profile_id}")
        status = await printer.status()
        show("printer.status", status.state)
        capabilities = await printer.capabilities()
        show(
            "printer.capabilities",
            f"resolutions={[f'{dpi.x}x{dpi.y}' for dpi in capabilities.resolutions]} "
            f"features={list(capabilities.features)}",
        )

        await printer.set_media(media_profile())
        active = await printer.active_media()
        show("printer.set_media/active_media", None if active is None else active.get("name"))
        await printer.apply_settings(
            reyin.PrintOptions(copies=1, media_size=reyin.MediaSize(50_000, 40_000))
        )
        show("printer.apply_settings", "ok")
        show("printer.calibrate", await printer.calibrate())
        await printer.identify()
        show("printer.identify", "ok")

        options = reyin.PrintOptions(
            copies=1,
            darkness_pct=70,
            media_size=reyin.MediaSize(width_um=50_000, length_um=40_000),
        )
        job = await printer.submit(reyin.Document.png(PNG_FIXTURE), options)
        show("job.id", job.id)

        events: list[reyin.ReyinEvent] = []
        async for event in job.events():
            events.append(event)
        show("job.events", [event.type for event in events])

        finished = await job.wait()
        show("job.wait", f"{finished.state} sent={finished.labels_sent}")

        listed = await manager.jobs()
        show("manager.jobs", [item.id for item in listed])
        show("manager.job_info", (await manager.job_info(job.id)).state)

        held = await printer.submit(reyin.Document.png(PNG_FIXTURE), hold=True)
        show("job.hold", (await held.info()).state)
        await held.release()
        show("job.release", (await held.wait()).state)

        cancelled = await printer.submit(reyin.Document.png(PNG_FIXTURE))
        await cancelled.cancel()
        show("job.cancel", (await cancelled.wait()).state)

        resume_target = await printer.submit(reyin.Document.png(PNG_FIXTURE), hold=True)
        try:
            await resume_target.resume()
        except reyin.ReyinError as error:
            show("job.resume", error.code)
        await resume_target.release()
        show("job.resume/wait", (await resume_target.wait()).state)

        label_job = await printer.submit(reyin.Document.label(label_document()))
        show("document.label", (await label_job.wait()).state)

        raw_file = scratch / "raw.zpl"
        raw_file.write_bytes(b"^XA^XZ")
        documents = {
            "document.png": reyin.Document.png(PNG_FIXTURE),
            "document.jpeg": reyin.Document.jpeg(FIXTURES / "gradient_400x300.jpg"),
            "document.pdf": reyin.Document.pdf(FIXTURES / "vector_2x1in.pdf"),
            "document.pwg": reyin.Document.pwg(FIXTURES / "black1_203dpi_2x1in.pwg"),
            "document.urf": reyin.Document.urf(FIXTURES / "sgray8_300dpi_2x1in.urf"),
            "document.detect": reyin.Document.detect(PNG_FIXTURE),
            "document.bytes": reyin.Document.bytes(PNG_FIXTURE.read_bytes()),
            "document.raw": reyin.Document.raw(raw_file, language="zpl"),
            "document.raw_bytes": reyin.Document.raw_bytes(b"^XA^XZ", language="zpl"),
        }
        for name, document in documents.items():
            result = await printer.print(document, reyin.PrintOptions(copies=1))
            show(name, f"{result.state} error={result.error}")

        rendered = await printer.print(
            reyin.Document.png(PNG_FIXTURE), reyin.PrintOptions(copies=1)
        )
        show("printer.print", rendered.state)
    finally:
        await manager.close()


def sync_demo(data_dir: pathlib.Path) -> None:
    with reyin.sync.Manager(data_dir, simulator=True) as manager:
        printers = manager.discover(timeout=1.0)
        printer = manager.printer(printers[0].id)
        info = printer.print(reyin.Document.png(PNG_FIXTURE))
        show("sync.print", info.state)
        show("sync.capabilities", len(printer.capabilities().resolutions))


def qr_demo() -> None:
    payload = reyin.qr.Wifi(ssid="Office", password="secret123")
    fit = reyin.qr.fit(payload, size_mm=25, dpi=203)
    if not isinstance(fit, reyin.qr.Fits):
        raise SystemExit(f"expected a fit, got {fit!r}")
    show(
        "qr.fit",
        f"version={fit.version} ecc={fit.ecc} module={fit.module_dots}dots",
    )
    show("qr.to_svg", len(reyin.qr.to_svg(reyin.qr.Url("https://example.com"))))
    show("qr.to_png", len(reyin.qr.to_png(reyin.qr.Url("https://example.com"))))


def error_demo(data_dir: pathlib.Path) -> None:
    manager = reyin.sync.Manager(data_dir, simulator=True)
    try:
        try:
            manager.printer("no-such-printer")
        except reyin.ReyinError as error:
            show("reyin_error", f"{error.code} retryable={error.retryable}")
    finally:
        manager.close()


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="reyin-python-example-") as scratch:
        root = pathlib.Path(scratch)
        asyncio.run(async_demo(root / "async", root))
        sync_demo(root / "sync")
        error_demo(root / "errors")
    qr_demo()
    print("full python API ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
