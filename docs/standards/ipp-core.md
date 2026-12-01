# IPP/1.1 and IPP/2.0 core (RFC 8010, RFC 8011, RFC 7472)

| | |
| --- | --- |
| Implemented in | `reyin-ipp` |
| References | [RFC 8010](https://www.rfc-editor.org/rfc/rfc8010) (encoding and transport), [RFC 8011](https://www.rfc-editor.org/rfc/rfc8011) (model and semantics), [RFC 7472](https://www.rfc-editor.org/rfc/rfc7472) (`ipps` URI scheme), [RFC 2817](https://www.rfc-editor.org/rfc/rfc2817) (HTTP Upgrade to TLS), PWG 5100.12 (IPP/2.0, 2.1, 2.2), [IANA IPP registry](https://www.iana.org/assignments/ipp-registrations/) |
| Status | In progress (codec and server implemented; streaming, PWG conformance and some operations are not implemented yet) |

## What it is

The Internet Printing Protocol is a request/response protocol carried in HTTP POST bodies (`Content-Type: application/ipp`). Each message is a binary header, attribute groups, an end tag, and (for some requests) document data.

## Message encoding (RFC 8010 §3)

```text
version-number      2 bytes  (major, minor): 0x02 0x00 for IPP/2.0 (accept 1.1 too)
operation-id / status-code   2 bytes, big-endian
request-id          4 bytes, big-endian, echoed in the response
attribute groups    delimiter tag (1 byte) followed by attributes
end-of-attributes   0x03
data                remaining bytes (document)
```

Attribute: `value-tag (1) | name-length (2) | name | value-length (2) | value`; additional values of the same attribute repeat with `name-length = 0`. Collections use `begCollection (0x34)`, `memberAttrName (0x4A)` and `endCollection (0x37)`.

| Delimiter tag | Group |
| --- | --- |
| 0x01 | operation-attributes |
| 0x02 | job-attributes |
| 0x03 | end-of-attributes |
| 0x04 | printer-attributes |
| 0x05 | unsupported-attributes |
| 0x06 | subscription-attributes |
| 0x07 | event-notification-attributes |

| Value tag | Type | Value tag | Type |
| --- | --- | --- | --- |
| 0x10 | unsupported (out-of-band) | 0x35 | textWithLanguage |
| 0x12 | unknown | 0x36 | nameWithLanguage |
| 0x13 | no-value | 0x37 | endCollection |
| 0x21 | integer | 0x41 | textWithoutLanguage |
| 0x22 | boolean | 0x42 | nameWithoutLanguage |
| 0x23 | enum | 0x44 | keyword |
| 0x30 | octetString | 0x45 | uri |
| 0x31 | dateTime (11 bytes, RFC 2579) | 0x46 | uriScheme |
| 0x32 | resolution (x int32, y int32, units int8: 3 = dpi) | 0x47 | charset |
| 0x33 | rangeOfInteger | 0x48 | naturalLanguage |
| 0x34 | begCollection | 0x49 | mimeMediaType |
| | | 0x4A | memberAttrName |

## Operations used by Reyin

Implemented operations: Print-Job, Validate-Job, Create-Job, Send-Document, Close-Job, Cancel-Job, Cancel-My-Jobs, Get-Job-Attributes, Get-Jobs, Get-Printer-Attributes, Identify-Printer, Create-Printer-Subscriptions, Create-Job-Subscriptions, Cancel-Subscription and Get-Notifications. Hold-Job and Release-Job were added later. The table below is the full target set; Set-Job-Attributes and Set-Printer-Attributes remain deferred and return operation-not-supported.

| Operation | ID |
| --- | --- |
| Print-Job | 0x0002 |
| Validate-Job | 0x0004 |
| Create-Job | 0x0005 |
| Send-Document | 0x0006 |
| Cancel-Job | 0x0008 |
| Get-Job-Attributes | 0x0009 |
| Get-Jobs | 0x000A |
| Get-Printer-Attributes | 0x000B |
| Hold-Job | 0x000C |
| Release-Job | 0x000D |
| Set-Printer-Attributes | 0x0013 |
| Set-Job-Attributes | 0x0014 |
| Create-Printer-Subscriptions | 0x0016 |
| Create-Job-Subscriptions | 0x0017 |
| Get-Notifications | 0x001C |
| Cancel-My-Jobs | 0x0039 |
| Close-Job | 0x003B |
| Identify-Printer | 0x003C |

Print-URI, Send-URI and Restart-Job are not supported (`server-error-operation-not-supported`, 0x0501).

## Status codes (selection)

| Code | Name |
| --- | --- |
| 0x0000 | successful-ok |
| 0x0001 | successful-ok-ignored-or-substituted-attributes |
| 0x0400 | client-error-bad-request |
| 0x0401 | client-error-forbidden |
| 0x0402 | client-error-not-authenticated |
| 0x0406 | client-error-not-found |
| 0x0409 | client-error-request-entity-too-large |
| 0x040A | client-error-document-format-not-supported |
| 0x040B | client-error-attributes-or-values-not-supported |
| 0x040D | client-error-conflicting-attributes |
| 0x0500 | server-error-internal-error |
| 0x0501 | server-error-operation-not-supported |
| 0x0502 | server-error-service-unavailable |
| 0x0503 | server-error-version-not-supported |
| 0x0507 | server-error-busy |

**Verify** the remaining codes Reyin returns (e.g. multiple-document-jobs-not-supported, job-canceled) against the IANA registry while implementing.

## Required operation attributes

Every request starts with `attributes-charset` (`utf-8`) and `attributes-natural-language` (`en`), then `printer-uri` (or `job-uri`/`job-id`), then `requesting-user-name` when the client sends one. Responses mirror charset and language. Reyin rejects requests whose first two attributes are not these (`client-error-bad-request`).

## HTTP and TLS

- HTTP/1.1, `POST` to the printer's resource path; `Expect: 100-continue` honoured; chunked request bodies accepted.
- default port 631; ipps (RFC 7472) on the same port via TLS. RFC 2817 Upgrade is not implemented; modern clients use ipps on the same port.
- Reyin sniffs the first byte of a connection (0x16 = TLS ClientHello) to serve TLS and plain HTTP on one port.

## How Reyin implements it

- Codec: a bounded parser that reads the header and attributes into an owned Request and returns the document offset. The HTTP layer currently buffers the remaining body up to max_document_bytes and hands it to the handler (a buffered shim; streaming is a later refinement).
- Limits: 64 KiB of attributes, 4096 attributes, collection depth 8, value length 32 KiB; violations → `client-error-request-entity-too-large` or `bad-request`.
- Unknown attributes are ignored for Get-Printer-Attributes. For job creation the applied template attributes are `copies`, `orientation-requested`, `media` (keyword/name, or a `media-col` whose `media-size` matches an advertised stock; `media-col` wins when both are present) `print-quality` (draft/normal/high select the lowest/default/highest advertised
resolution) and `print-scaling` (auto/auto-fit/fit/fill/none; auto and auto-fit are the same
downscale-only fit, so PWG 5100.13 §6.2.5's auto fill-on-zero-margin case and its
`ipp-attribute-fidelity=true` scale-up clause are not implemented): an unsupported value with `ipp-attribute-fidelity=true` is `client-error-attributes-or-values-not-supported` (0x040B) with the offending attribute in the Unsupported Attributes group, and with fidelity off it is substituted (status 0x0001) with the supplied attribute echoed in that group. Other template attributes remain advertised-not-applied.

## Conformance testing

- Codec round-trip tests plus fuzzing; captured client requests are not part of the test suite yet.
- A hand-written local ipptool subset runs as an opt-in gate. The PWG ipp-1.1/ipp-2.0/ipp-everywhere suites are not vendored or run yet.
- Fuzzing of the request parser.
