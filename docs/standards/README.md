# Standards and protocols

One file per standard, protocol or format that Reyin implements. Each says what the standard is, which parts Reyin implements, how, in which crate, and how conformance is tested. Values marked **Verify** must be checked against the primary source or a captured trace before the code that depends on them is released.

| Area | Document | Crates |
| --- | --- | --- |
| Driverless printing | [ipp-core.md](ipp-core.md) — IPP/1.1, IPP/2.0, `ipps` | reyin-ipp |
| | [ipp-everywhere.md](ipp-everywhere.md) — PWG 5100.14, label attributes, client compatibility | reyin-ipp |
| | [dns-sd-mdns.md](dns-sd-mdns.md) — RFC 6762/6763 | reyin-ipp, reyin-transport-tcp, reyin-sync |
| Raster input | [pwg-raster.md](pwg-raster.md) — PWG 5102.4 | reyin-formats |
| | [apple-raster-urf.md](apple-raster-urf.md) — URF | reyin-formats |
| Other input | [png-jpeg.md](png-jpeg.md), [pdf.md](pdf.md) | reyin-formats, reyin-pdf |
| Printer languages | [zpl.md](zpl.md), [tspl.md](tspl.md), [escpos.md](escpos.md), [brother-raster.md](brother-raster.md), [dymo-labelwriter.md](dymo-labelwriter.md), [epl2.md](epl2.md), [cpcl.md](cpcl.md), [niimbot.md](niimbot.md), [cat-printer.md](cat-printer.md) | reyin-driver-* |
| Transports | [usb-printer-class.md](usb-printer-class.md), [bluetooth-spp.md](bluetooth-spp.md), [ble-gatt.md](ble-gatt.md) | reyin-transport-* |
| Symbols | [qr-code.md](qr-code.md), [barcodes.md](barcodes.md), [qr-payload-formats.md](qr-payload-formats.md) | reyin-qr, reyin-render |
| Reyin formats | [reyin-file-formats.md](reyin-file-formats.md) | reyin-model, reyin-templates |
| Sync | [automerge-sync.md](automerge-sync.md), [websocket-tls.md](websocket-tls.md) | reyin-sync |

Vendor manuals are copyrighted: link to them, never commit copies.
