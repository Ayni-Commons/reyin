# Services guide: IPP, sync, connector

Beyond printing, Reyin ships an IPP server, a sync client/hub and a relay connector.
This page points at the implemented surfaces and their limits.

## IPP server

The IPP server is reyin-ipp, exposed through the facade (feature ipp-server) and the
CLI serve command. It publishes each printer as a driverless IPP queue, implements
the documented IPP/2.0 subset, supports TLS/IPPS and DNS-SD, and enforces sharing
off by default with optional authentication. The physical client matrix is
run by the maintainers on real devices and has not been run yet.

    ./target/release/reyin --sim serve --bind 127.0.0.1:8631

Loopback and simulator use are verified; public binds and mDNS are not tested here.

## Sync client and hub

The sync client and hub live in reyin-sync (features sync and hub/hub-postgres).
The client keeps an encrypted local library and syncs over WebSocket; the hub is a
single embedded SQLite store (Postgres parity for SaaS). Pairing uses a QR with a
single-use 10-minute token and a 6-digit comparison code; devices get an
admin-signed roster record. The daemon runs the hub via --hub or --hub-only.

Hub access tickets accept a local JWKS file or an https:// URL with background
revalidation and key rotation; the used-ticket ledger and the operator item quota
persist across restarts; tenant hubs enforce the same ticket checks as an embedded
hub; the hub appends a hash-chained audit log with a truncation checkpoint
(unkeyed, accidental-tamper evidence) readable through the admin socket and fails
operator actions closed when the audit write fails; and the multi-tenant tenant
manager (registry, creation-ticket consumption, unregistered-workspace cleanup)
is implemented in reyin-sync. The daemon still serves one workspace, and hosted
routing/TLS termination is deployment work; no hosted service is claimed.

## Connector

The connector crate reyin-connect implements the relay codec, enrolment,
certificates/revocation (84-hour freshness), session, policy and E2E jobs with a
fake relay for tests. The daemon subcommands (reyind connect enrol|run|status) are implemented; live relay/TLS, the full operation set and test vectors and fuzzing are not implemented yet.

## Reading order


No service here is a deployed, multi-tenant or hardware-verified product; all
evidence is local simulator/loopback unless stated otherwise.
