# QR payload formats

| | |
| --- | --- |
| Implemented in | `reyin-qr` (`Payload`) |

Each format below lists its reference, the exact string Reyin produces, and validation rules. Every serializer has a matching parser for "paste an existing code".

| Format | Reference | Output | Validation |
| --- | --- | --- | --- |
| URL | [RFC 3986](https://www.rfc-editor.org/rfc/rfc3986) | `https://…` as given (IDN hosts punycoded) | scheme required; warn on `http` |
| Text | — | UTF-8; ECI 26 when non-ASCII | length vs capacity |
| Wi-Fi | ZXing "Barcode Contents" Wi-Fi convention (de facto standard) | `WIFI:T:{WPA\|WEP\|nopass};S:{ssid};P:{pass};H:{true\|false};;` | escape `\ ; , : "` with `\`; SSID 1–32 bytes; WPA pass 8–63 chars |
| vCard 3.0 | [RFC 2426](https://www.rfc-editor.org/rfc/rfc2426) | `BEGIN:VCARD\r\nVERSION:3.0\r\nN:…\r\nFN:…\r\n…END:VCARD` | CRLF, folding at 75 octets, TEXT values escape `, ; \`; `URL` is a URI value (RFC 3986: `,`/`;` stay literal, unsafe/control/non-ASCII bytes are percent-encoded); `ADR` is structured with free text in the street component; empty URL/ADR lines are dropped |
| vCard 4.0 | [RFC 6350](https://www.rfc-editor.org/rfc/rfc6350) | as above with `VERSION:4.0` | as above (URL value type §4.2, property §6.7.8; this implementation follows RFC 3986 for URI characters rather than §3.4's comma rule) |
| MeCard | NTT Docomo MeCard convention | `MECARD:N:{last},{first};TEL:…;EMAIL:…;URL:…;ADR:…;NOTE:…;;` | escape `\ ; : ,` |
| Email | [RFC 6068](https://www.rfc-editor.org/rfc/rfc6068) | `mailto:{to}?subject=…&body=…` | percent-encoding |
| Phone | [RFC 3966](https://www.rfc-editor.org/rfc/rfc3966) | `tel:+5511…` | E.164 normalization |
| SMS | [RFC 5724](https://www.rfc-editor.org/rfc/rfc5724) / de facto `SMSTO:` | `SMSTO:{number}:{message}` (widest phone support) | E.164 |
| WhatsApp | WhatsApp click-to-chat | `https://wa.me/{digits}?text={urlencoded}` | digits only |
| Geo | [RFC 5870](https://www.rfc-editor.org/rfc/rfc5870) | `geo:{lat},{lon}?q={query}` | ranges |
| Calendar event | [RFC 5545](https://www.rfc-editor.org/rfc/rfc5545) | `BEGIN:VEVENT\r\nSUMMARY:…\r\nDTSTART:…\r\nDTEND:…\r\nLOCATION:…\r\nDESCRIPTION:…\r\nEND:VEVENT` | UTC or floating times |
| Pix | Banco Central do Brasil "Manual de Padrões para Iniciação do Pix" + EMVCo QRCPS Merchant-Presented Mode | TLV: `00 02 01`, `26` merchant account (`00` GUI `br.gov.bcb.pix`, `01` key, `02` description), `52 04 0000`, `53 03 986`, `54` amount (n1-13), `58 02 BR`, `59` name (≤ 25), `60` city (≤ 15), `62` (`05` txid, default `***`), `63 04` CRC16 | CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF) over the whole string including `6304`; key validation (CPF/CNPJ/phone/email/EVP) |
| EPC / GiroCode | European Payments Council EPC069-12 | lines: `BCD`, `002`, `1`, `SCT`, BIC, name (≤ 70), IBAN, `EUR{amount}`, purpose, reference, text, info | IBAN checksum; ≤ 331 bytes; ECC must be M per EPC guidelines |
| Bitcoin | [BIP-21](https://github.com/bitcoin/bips/blob/master/bip-0021.mediawiki) | `bitcoin:{address}?amount=…&label=…` | address checksum (bech32/base58) |
| Ethereum | [EIP-681](https://eips.ethereum.org/EIPS/eip-681) | `ethereum:{address}[@chain]?value=…` | EIP-55 checksum |
| App store | — | serializes to the smart URL (user-provided); store IDs build per-store links for two-code labels | URL validation; store ID formats |
| GS1 Digital Link | GS1 Digital Link Standard: URI Syntax | `https://{domain}/01/{gtin14}/10/{lot}?17={YYMMDD}&21={serial}` | GTIN check digit; AI value syntax |
| Raw | — | bytes as typed (text or hex) | capacity |

## Round-trip normalizations

`Payload::parse(payload.serialize())` preserves content, but a few formats normalize
deliberately; parsing a serialized payload (or a foreign code) reports the normalized
form:

- **URL**: serialized through a URL parser — a bare host gains a trailing slash
  (`https://example.com` → `https://example.com/`) and IDN hosts are punycoded.
- **Geo**: coordinates serialize with exactly six decimal places; a parsed position
  reports the rounded values.
- **GS1 Digital Link**: the resolver domain is case-insensitive (DNS); a parsed
  payload reports it lowercased.
- **Wi-Fi**: an empty `P:` field parses as no password (`None`).
- **vCard URL/ADR**: a URL's unsafe characters are percent-encoded as UTF-8 bytes on
  serialize and are not decoded on parse (an IRI comes back as its URI form); a
  free-text address is emitted in ADR's street component and parsed back by joining
  the non-empty components; empty URL/ADR values are dropped.
- **EPC / GiroCode**: a parsed remittance text is reported as `reference` (the two are
  alternatives at the same line position).

## Security notes

- Payloads are static. No redirects or tracking are added, ever.
- URL payloads are shown in full in the editor before printing (no shortened links are created).
- Wi-Fi and payment payloads are not logged; they are stored only inside the user's label documents.
