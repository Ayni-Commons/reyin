<!--
SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
SPDX-License-Identifier: MIT OR Apache-2.0
-->

# reyin-e2e-batch-automation

End-to-end tests of batch and automation. The suite starts the daemon's parts from
outside the daemon crate and talks to them only the way a client would:

- the **real control socket** (`reyind::rpc::ControlServer`, token, `auth` first, one JSON line
  per call, 1 MiB answer bound);
- the **real webhook listener** on TCP (plaintext or TLS 1.3), with a fake shop that signs
  deliveries (the Shopify example's HMAC);
- a **TLS fake platform** on loopback with a stub resolver (the documented test seam
  `reyind::pollers::Seams`, as in `bins/reyind/tests/pollers.rs`);
- a **ZPL printer emulator** (`reyin-sim`) the test holds a handle to. Every "prints once"
  assertion counts the labels the emulator received, so it is a fact about paper, not about a
  counter of ours. The emulator outlives daemon restarts, so counts span them.

The suite never touches hardware, a real network (loopback only) or a real secret. Unix only.

## Run it

```sh
cargo test -p reyin-e2e-batch-automation
```

Linux: the same commands in a `rust:` container with `pkg-config libdbus-1-dev` installed.

## Scenarios

Binary `e2e` (`tests/e2e/`); a test is `<module>::<scenario>`, the scenario part is the plan name.

| Scenario | What it proves |
|---|---|
| `harness_cannot_pass_vacuously` | a missed delivery, a wrong expectation, a second label, a planted canary and non-uniform refusals each make the harness fail |
| `m6_signed_delivery_prints_once` | import, enable, signed delivery: one label; a resend (same body, with or without the same id header) is counted as a duplicate at the listener; an older version and an echoing platform add no run; a newer version is the positive control |
| `m6_over_cap_run_waits_for_confirm_run` | an over-cap run waits (zero labels), the cap hit quarantines the connection, `flow.confirm_run` then a released batch prints once |
| `unsigned_and_misdirected_deliveries_print_nothing` | five refusals are byte-identical; a delivery signed for another connection reaches no flow |
| `poll_and_webhook_item_prints_once` | poll first or webhook first, one run, one label |
| `resolve_run_retry_and_skip_after_restart_wait_for_a_person` | a run cut while waiting for a confirmation, then a restart: skip prints none, retry waits for a confirmation again, replays add nothing. It does not show that a retry of a print that had already started cannot print twice (see below) |
| `tls_listener_starts_and_refuses_plaintext_and_tls12` | TLS 1.3 delivery prints once; plaintext and a TLS 1.2 hello get no answer; `hooks.status` is truthful |
| `pause_stops_printing_and_records_deliveries` | the kill switch holds across a restart; resume needs `confirm` |
| `quarantine_release_roundtrip` | a quarantined connection records and drops; release needs `confirm` |
| `purge_drops_pending_and_clears_bodies` | purge drops pending rows; the body is in no file after a clean stop |
| `batch_over_socket_restart_resumes_without_double_print` | paper-out, restart, resume: the label in the printer's buffer is counted once and the unknown row is held, not resent |
| `http_request_and_notify_steps_reach_only_their_bound_destination` | host, path encoding, credential slot and notice URL come only from the connection |
| `canary_never_in_outputs_logs_database_or_journal` | secrets, a buyer value and a notice token are in no answer, log, database or journal file |
| `defaults_are_closed` | automation, batch, input directories, listener scope and TLS requirement, over `reyind::daemon::start` |
| `harness_wiring_matches_the_daemon` | the harness's wiring and `daemon::start` answer `api.info` alike (method list, features, limits only) |
| `daemon_start_signed_delivery_reaches_exactly_one_printed_job` | over `daemon::start` itself: a signed delivery makes one run, one batch and one confirmed label in the daemon's own simulator, read from the journal (weaker proof than the emulator count) |
| `non_loopback_listener_needs_tls_even_when_every_other_gate_is_met` | the TLS requirement of the bind check is the only gate left, and the refusal names it |
| `example_updated_at_string_is_a_version` | finding D-1 (fixed): the example's RFC 3339 `updated_at` is the version; a newer one is a second run and label, an older or equal one (new body, new delivery id) makes none |
| `cli_batch_run_prints_rows_times_copies_on_the_simulator` | `reyin batch run` with 3 rows and 2 copies: the plan says 6 labels; the simulator trips its paper-out fault at 6 and not at 7, so exactly 6 reached it; `--yes` is an unattended start |
| `cli_batch_refused_while_the_daemon_holds_the_lock` | exit 2, nothing started, then the same command is not refused once the daemon is stopped |
| `cli_import_bind_approve_enable_then_signed_delivery_prints_once` | `flow put` holds the flow, `approve` needs a terminal and the flow id, `enable`, a signed delivery prints once (the plan's `import` step is the next row) |
| `cli_import_then_enable_is_refused_until_approved` | CA-19 and CA-29 (risk BA-03, reyin#14): `import` only holds the flow, `enable` is refused with the approve hint, a script and a wrong answer approve nothing, the typed flow id approves, then `enable` works and a signed delivery prints once |
| `cli_over_cap_run_waits_then_confirm_run_prints_once` | an over-cap run waits with zero labels; `confirm-run` and `hooks release` need a terminal; the released batch prints five labels once |
| `cli_kill_switch_and_release_need_a_terminal` | `pause` and `quarantine` need no terminal; `resume` and `release` need the typed word, have no `--yes`, and a wrong word changes nothing |
| `cli_purge_then_pending_delivery_never_prints` | the prompt says the pending delivery will not print; the typed word drops it; a resume and a restart print nothing; the body is in no file |
| `cli_resolve_retry_after_restart` | an interrupted run: a script cannot resolve it, a wrong answer decides nothing, a typed run id retries it; five labels once, also after a restart |
| `release_checklist_has_no_silent_gaps` | the release checklist document (see below) has every line of the threat model's section 5 and no gap; `the_checklist_parser_refuses_a_document_with_a_gap` holds the parser to refusals |

## What this does not cover

- **No firmware coverage.** The emulator is not a printer; paper, ribbon and cutter behaviour are
  the maintainers' hardware checklist (not in this repository).
- A **retry of a print step that had already reached the printer** (the run cut mid-print, then
  `resolve_run` retry): the engine's crash tests cover it, this suite does not. Recorded for
  a follow-up.
- The command line is covered only through the scenarios below (`cli::`); `reyin batch` is not forwarded to the daemon, so those scenarios run it in its own process on the simulator.
- Windows (the control socket is Unix-only) and hosted CI.
- Scale and soak: see #249 (`reyin-alloc-probe`, soak tests).
- A process boundary: the daemon runs in the test process and restarts by stopping and starting
  its parts in the daemon's order.
- The daemon log capture is process-wide and at DEBUG: a leak logged at TRACE is not seen, and
  a scan also covers what other scenarios of the same process logged (stricter, not weaker). A
  failure names the needle, not the scenario. "No more labels" means none within 600 ms
  (`SETTLE`); a slower regression would pass, so do not lower it.

## Where the plan and the code differ

1. **Task 1 outcome.** The daemon cannot be started with a countable printer or the fake platform's
   trust (see below), so the suite composes the parts, with an in-process `SimProvider`, instead of
   adding a TCP emulator through the socket (the packet's first choice; the real transport
   providers would touch hardware).
2. **Over-cap runs.** `flow.confirm_run` alone does not release one: the cap hit quarantines the
   connection (FL-65), so `connection.release` comes first, and the confirmed run only queues a
   batch that `batch.release` starts.
3. **`resolve_run` retry** of an over-cap step waits for a confirmation again; it does not re-send
   (the plan said "retry reuses the step key"). The scenario is named for what it shows.
4. **Version guard.** The dedupe scenarios use an integer `revision` variant of the example, so a
   version is one number to bump. The shipped example's own RFC 3339 `updated_at` is exercised by
   `example_updated_at_string_is_a_version` (finding D-1, fixed).
5. **Delivery dedupe.** The plan implied dedupe by delivery id. For Shopify the key is the digest of
   the verified body (the id header is not signed), so "the same delivery" is the same body; a
   different body under the same id is a new delivery.
6. **Wiring.** `harness_wiring_matches_the_daemon` holds only the method list, features and limits
   of the harness to a daemon from `daemon::start`. The glue `build_dispatcher` owns (what
   `Automation::start` receives, the tick, the shutdown order) is held only by the
   `daemon_start_...` scenario, through the journal.

## Why the parts and not `daemon::start`

`reyind::daemon::start` builds its own simulator (no handle to count pages) and its production
egress client (no way to trust the fake platform), and `Seams` is not reachable through it.
`World` therefore composes the same public parts as `daemon::build_dispatcher`. That duplication
can drift; the two scenarios above catch drift in the registered methods and in the path a signed
delivery takes, not every argument. Making `build_dispatcher` take the manager and `Seams` would
remove it (a `reyind` change, not made here).

## Dependencies

`reyin-hooks` is built with `test-support` in `[dependencies]` because the library part of this
crate (`platform::seams`) uses `GuardedClient::with_test_roots`. The crate is `publish = false`,
must never be part of a release build (`scripts/build.sh` builds `-p reyind`), and
`cargo xtask release-check features` passes with it in the workspace.

## Product finding D-1 (fixed)

The shipped Shopify example reads its version from `trigger.payload.updated_at`, an RFC 3339
string. The engine's `keys_of` once accepted only integer versions, the daemon never binds the
preset field map (`bins/reyind/src/pollers.rs`, `shaper.bind(id, None, topics)`), and a wholesale
projection would drop the fields the example reads. So a newer `updated_at` never made a run
(nothing printed twice, but the example's version guard was inert). The engine now reads
a strict RFC 3339 string as UTC epoch seconds, and `example_updated_at_string_is_a_version` now
passes.

## The command line scenarios

- The scenarios run the real `reyin` binary found next to the test executable
  (`target/<profile>/reyin`). A missing binary fails the scenario with the build command
  (`cargo build -p reyin-cli --bin reyin`); it is never skipped. The suite uses whatever `reyin` binary is next to the test executable, so rebuild it after a change to the command line before running the suite alone. `cargo test --workspace`
  builds it, because the `reyin-cli` integration tests need it (recorded in the checklist).
- Everything a person has to type runs on a pseudo-terminal (the helper is a copy of the
  `reyin-cli` tests' helper); everything a script may do runs on pipes with standard input closed.
- `reyin batch` is not forwarded to the daemon. The batch scenarios run it in its own process on
  the simulator; the over-cap scenario releases the batch a flow queued over the control socket.
- **Release can wake a waiting run.** `connection.release` can wake a run that waits for a
  confirmation on its cap, and that run can hit the cap again and quarantine the connection once
  more before the confirmation arrives; the daemon then refuses the confirmation (`-32011`) and a
  person releases again. The scenarios release and confirm in a bounded loop. Whether the daemon
  should hold the wake until the confirmation is an open engine question (risk register BA-04).
- **Wording.** When the data directory path is long, `batch run` cuts its refusal message before it
  says the daemon holds the directory ("is in use by the reyin daemo..."). The scenario checks the
  start of the sentence; the cut is a wording point for the product.
- Mutants run by hand and reverted with `git checkout` (the guards of `origin.rs`, `automation.rs`,
  `hooks.rs` and `flow.rs`): accepting any typed word fails three scenarios; removing the
  terminal check in all four places (a pipe is taken as a confirmation) fails four scenarios and
  `kill_switch`, `approve`, `confirm_run` and `resolve` are among them; removing one of the
  two layers alone is not seen (each guard is redundant with the other).

