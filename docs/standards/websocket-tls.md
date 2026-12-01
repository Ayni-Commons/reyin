# WebSocket and TLS

| | |
| --- | --- |
| Implemented in | `reyin-sync` (WebSocket over TLS), `reyin-ipp` (IPPS) |
| References | [RFC 6455](https://www.rfc-editor.org/rfc/rfc6455) (WebSocket), [RFC 8446](https://www.rfc-editor.org/rfc/rfc8446) (TLS 1.3), [RFC 5246](https://www.rfc-editor.org/rfc/rfc5246) (TLS 1.2), [RFC 9325](https://www.rfc-editor.org/rfc/rfc9325) / BCP 195 (TLS recommendations) |

## TLS policy

| Item | Policy |
| --- | --- |
| Library | `rustls` (no OpenSSL) |
| Versions | TLS 1.3 preferred; TLS 1.2 allowed for IPP clients that need it (older Windows/Android), with ECDHE + AEAD suites only |
| Certificates (IPP) | self-signed per host by default (`rcgen`, ECDSA P-256, 10-year validity, SAN = hostname, `.local` name and IPs); user-provided cert supported |
| Certificates (hub) | publicly trusted (ACME via the reverse proxy) for internet-facing hubs; self-signed with fingerprint pinning for LAN hubs: the pairing QR carries the certificate's SHA-256 fingerprint in its `fp` parameter |
| Pinning | sync clients pin the hub certificate fingerprint learned at pairing when the hub is self-signed |

## WebSocket profile

- Path `/sync`, subprotocol `reyin-sync.v1`.
- Binary frames only; one CBOR message per frame; max frame 8 MiB.
- Ping every 30 s; close after five minutes without inbound traffic.
- `permessage-deflate` disabled (ciphertext does not compress, and compression on encrypted data adds risk).

## Sync hub endpoint

The sync hub uses the same one-port policy: every WebSocket connection must use
the path `/sync` and offer the `reyin-sync.v1` subprotocol; the server
selects it in the handshake response and rejects other paths or missing
subprotocols during the upgrade. One binary CBOR frame is one WebSocket message,
bounded at 8 MiB (see the limits in the `reyin-sync` source). The hub can terminate TLS
itself (self-signed certificate pinned by the pairing fingerprint) or run behind
an operator-managed TLS terminator; the client always uses `wss://` for a
remote hub and `ws://` only for loopback.
