# Automerge CRDTs and the Reyin sync protocol

| | |
| --- | --- |
| Implemented in | `reyin-sync` |
| References | [Automerge](https://automerge.org/) documentation and binary format specification; Kleppmann et al., "Local-first software" (2019); [RFC 8949](https://www.rfc-editor.org/rfc/rfc8949) (CBOR); [RFC 5869](https://www.rfc-editor.org/rfc/rfc5869) (HKDF); [RFC 7748](https://www.rfc-editor.org/rfc/rfc7748) (X25519); [RFC 8032](https://www.rfc-editor.org/rfc/rfc8032) (Ed25519); XChaCha20-Poly1305 (draft-irtf-cfrg-xchacha) |

## Why Automerge

Automerge documents are JSON-like CRDTs: concurrent edits merge deterministically without a server. Each edit is a *change* with a hash and dependencies; any set of devices that has seen the same changes has the same document. This allows end-to-end encryption, because merging happens on the clients.

## Document shapes

| Item | Automerge shape |
| --- | --- |
| Label / template | root map: scalar fields as registers; `elements` as a **list of maps with stable `id`**; text fields as Automerge `Text` for character-level merging of concurrent edits to the same string |
| Media profile, printer settings, device profile | flat maps of registers |
| Folder | map with `name`, `parent`, `order` (fractional index string) |

Conflicts on the same scalar (two devices set darkness differently offline) resolve by Automerge's deterministic winner; the losing value is kept in history and shown in the item's history view.

## Wire protocol

WebSocket (binary messages), each a CBOR map with `t` (type) and fields. These field names are authoritative:

```cbor
{ "t": "challenge", "nonce": h'32 bytes' }                                    ; hub → client, per connection
{ "t": "workspace_create", "workspace": "01J…", "record": {…}, "record_sig": h'…', "proof": h'…', "ticket": "<jwt>" }   ; creator → a hosted multi-tenant creation endpoint (outside this repository), before authentication
{ "t": "workspace_created", "workspace": "01J…" }   ; creation endpoint → creator
{ "t": "hello", "device": h'…', "ts": 1730000000, "sig": h'…' }        ; Ed25519 over ("reyin-hello" ‖ hub nonce ‖ ts)
{ "t": "push", "item": "01J…", "seq": 42, "epoch": 3, "ct": h'…', "sig": h'…' }
{ "t": "pull", "since": 1234 }
{ "t": "changes", "items": [ {"item": "01J…", "seq": 42, "epoch": 3, "device": h'…', "ct": h'…', "sig": h'…'}, … ], "cursor": 1300, "more": false }
{ "t": "blob_data", "id": h'…', "part": 0, "parts": 3, "ct": h'…' }          ; hub → client, one chunk per frame
{ "t": "dir_entries", "entries": [ {"printer_key": h'…', "ct": h'…', "lease_expires_at": 1730000060}, … ] }
{ "t": "roster_records", "records": [ {"record": {…}, "sig": h'…'}, … ] }
{ "t": "snapshot_put", "item": "01J…", "upto_cursor": 1290, "epoch": 3, "ct": h'…', "sig": h'…' }
{ "t": "snapshot_get", "item": "01J…" }                                          ; client → hub
{ "t": "snapshot_data", "item": "01J…", "device": "01J…", "upto_cursor": 1290, "epoch": 3, "ct": h'…', "sig": h'…' }
{ "t": "snapshot_ack", "item": "01J…", "upto_cursor": 1290 }                          ; client → hub after applying
{ "t": "snapshot_reject", "item": "01J…", "upto_cursor": 1290 }                     ; client → hub when it cannot apply it (skip, never ack)
{ "t": "blob_put", "id": h'…', "part": 0, "parts": 3, "ct": h'…' }   ; id = HMAC-SHA256(WK, plaintext)
{ "t": "blob_get", "id": h'…' }
{ "t": "dir_announce", "printer_key": h'…', "lease_s": 60, "ct": h'…' }
{ "t": "lease_request", "printer_key": h'…' }
{ "t": "counter_alloc", "key": h'…', "size": 100 }
{ "t": "join", "token_hash": h'…', "device": h'…', "ed25519": h'…', "x25519": h'…', "mac": h'…' }
{ "t": "join_pending", "device": h'…', "ed25519": h'…', "x25519": h'…', "mac": h'…' }        ; hub → admin
{ "t": "join_sealed", "device": h'…', "sealed": h'…', "record": {…}, "sig": h'…' }        ; sealed = nonce(24) ‖ ciphertext
{ "t": "roster_put", "record": {…}, "sig": h'…' }
{ "t": "revoke", "device": "01J…", "at": 1730000000, "sig": h'…' }   ; admin, Ed25519 over ("reyin revoke v1" ‖ device ‖ at)
{ "t": "pairing_offer", "token_hash": h'…', "expires_at": 1730000600, "sig": h'…' }   ; admin, registers a pairing token hash
{ "t": "rotation_ack", "epoch": 4 }   ; hub → admin after storing epoch+wraps atomically
{ "t": "key_rotation", "epoch": 4, "wraps": [ {"device": "01J…", "ephemeral": h'…', "ct": h'…'} ], "sig": h'…' }   ; admin, Ed25519 over ("reyin rotation v1" ‖ epoch ‖ wraps)
{ "t": "roster_list", "since": 3 }   ; client epoch; hub returns later rotations, revocations, roster, rotation_ack
{ "t": "dir_list" }
{ "t": "lease_release", "printer_key": h'…' }
{ "t": "lease_granted", "printer_key": h'…' }
{ "t": "lease_denied", "printer_key": h'…', "holder_until": 1730000060 }
{ "t": "counter_block", "key": h'…', "start": 1201, "size": 100 }
{ "t": "notify", "cursor": 1301 }
{ "t": "error", "code": "E_AUTH", "message": "…" }
```

## Cryptography

| Purpose | Construction |
| --- | --- |
| Device identity | Ed25519 key pair per device; private key in the OS keychain through the host's `KeyStore` |
| Workspace key | 32 random bytes, generated by the creating device; `key_epoch` increments on rotation |
| Per-item key | `HKDF-SHA256(ikm = WK, salt = workspace_id, info = "reyin item v1" ‖ item_id)` |
| Change encryption | XChaCha20-Poly1305, random 24-byte nonce, `AAD = item_id ‖ seq ‖ device_id ‖ key_epoch` |
| Change signature | Ed25519 over `"reyin change v1" ‖ item_id ‖ seq ‖ key_epoch ‖ ct`; verified by the hub and by every receiving device |
| Blob encryption | key = `HKDF(ikm = WK, salt = workspace_id, info = "reyin blob v1" ‖ blob_id)`; nonce random; `AAD = blob_id`; `blob_id = HMAC-SHA256(WK, plaintext)` |
| Printer directory key | `HMAC-SHA256(WK, PrinterId)` |
| Pairing | token (hub sees only its hash) + secret `s` and admin key `A` carried only in the QR; joiner MAC `HMAC-SHA256(s, "reyin pair v1" ‖ N ‖ device ‖ ed25519)`; wrapping key `HKDF(ikm = X25519, salt = s, info = "reyin pair wrap v1")`; sealed = random 24-byte nonce ‖ XChaCha20-Poly1305(WK ‖ epoch ‖ root_ed25519 ‖ roster_hash) — the root key is pinned only from this authenticated payload; 6-digit code = `u32_be(SHA-256("reyin pair code" ‖ A ‖ N)[0..4]) mod 10^6` (see reyin-sync) |
| Device roster | admin-signed device records `Ed25519(admin, "reyin device v1" ‖ record)`, chained to the workspace creator's key; devices trust public keys only from verified records |
| Workspace creation proof | `Ed25519(creator, "reyin workspace create v1" ‖ hub_nonce ‖ workspace_id ‖ record canonical bytes)`, sent with a creation ticket whose `sub` is `SHA-256(creator Ed25519 key)`; the multi-tenant endpoint verifies both before creating anything |
| Rotation wrap | `HKDF(ikm = X25519(ephemeral, roster x25519), salt = epoch, info = "reyin rotate v1")`; recipients' keys taken only from the verified roster |
| Counter keys | `HMAC-SHA256(WK, template_id ‖ counter_name)` |

Key rotation: new WK wrapped for remaining devices using roster keys only; items re-encrypted on next snapshot; old changes deleted after all devices acknowledge the snapshot.

## Ordering and cursors

The hub assigns a monotonically increasing workspace-wide cursor to each accepted change; clients pull from their last cursor. Per-item seq is client-assigned and checked for gaps per device to detect lost uploads (the hub rejects a non-consecutive sequence).

The challenge, blob_data, dir_entries and roster_records frames complete the response set: the earlier table listed the request side of those exchanges but no response. Snapshot entries carry their own signature domain (reyin snapshot sig v1 over item, upto_cursor, epoch and ciphertext) so a change signature cannot be replayed as a snapshot; snapshot_data frames carry the uploading device for verification.
