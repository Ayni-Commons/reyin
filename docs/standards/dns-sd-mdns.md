# DNS-SD and mDNS (RFC 6762, RFC 6763)

| | |
| --- | --- |
| Implemented in | `reyin-ipp` (advertise), `reyin-transport-tcp` (browse), `reyin-sync` (hub discovery) |
| References | [RFC 6762](https://www.rfc-editor.org/rfc/rfc6762) Multicast DNS, [RFC 6763](https://www.rfc-editor.org/rfc/rfc6763) DNS-Based Service Discovery, Bonjour Printing Specification (Apple), PWG 5100.14 (its DNS-SD requirements section) |

## What it is

mDNS resolves names and records on the local link with multicast on `224.0.0.251` / `ff02::fb`, UDP port 5353. DNS-SD describes services with PTR (browse), SRV (host and port) and TXT (key/value metadata) records.

## Services Reyin registers

| Service type | Subtypes | Purpose |
| --- | --- | --- |
| `_ipp._tcp` | `_print`, `_universal` | IPP queue (plain) |
| `_ipps._tcp` | `_print`, `_universal` | IPP queue (TLS) |
| `_reyin-sync._tcp` | — | sync hub on the LAN (TXT: `v=1`, `ws=/sync`, `tls=1`) |

Instance name: `{printer-name}` (≤ 63 bytes UTF-8), with automatic conflict renaming (`… (2)`).

## IPP TXT keys

| Key | Value |
| --- | --- |
| `txtvers` | `1` |
| `qtotal` | `1` |
| `rp` | resource path without leading slash, e.g. `ipp/print/zd421-1234` |
| `ty` | make and model |
| `product` | `(model)` in parentheses |
| `note` | printer location |
| `adminurl` | web UI URL |
| `priority` | `50` |
| `pdl` | `application/pdf,image/pwg-raster,image/urf,image/jpeg,image/png` |
| `URF` | `V1.4,W8,SRGB24,RS{dpi list separated by -}` (**Verify** flag set against AirPrint clients) |
| `UUID` | `printer-uuid` without `urn:uuid:` |
| `Color` | `F` |
| `Duplex` | `F` |
| `kind` | `label` |
| `TLS` | `1.3` (only on `_ipps._tcp`) |

TXT records must stay under 1300 bytes in total; Reyin truncates `note` first.

## Platform backends

| Platform | Backend |
| --- | --- |
| Linux, Windows, macOS (when no Bonjour conflict) | `mdns-sd` (pure Rust responder) |
| macOS, iOS (preferred) | system `dns_sd` (DNSServiceRegister) through `DnsSdRegistrar` |
| Android | `NsdManager` through `DnsSdRegistrar` |
| Linux with Avahi running | Avahi D-Bus registrar (avoids two responders on port 5353) — feature `avahi` |

Rule: never run a second responder when the OS already has one; detect Avahi/Bonjour and use it.

## Testing

- Browse from `avahi-browse`, `dns-sd -B` and Android's NSD in the interop job.
- TXT size and conflict-renaming unit tests.
