-- automation.db version 2: flow runs and their context, flow revisions, the print
-- ledger, the flow audit rows, hook deliveries and hook cursors.
--
-- A delivery body exists only while the row is `pending` and only for a signed
-- delivery (the CHECK below), so a hand-off, a drop or an expiry cannot leave a body
-- behind even if code forgets to clear it.

-- The current and the previous revision of each flow (at most two rows per flow).
-- `definition` is the canonical JSON of the flow file; it is parsed and hashed again on
-- every read. `enabled` is the flag of the flow and is kept on the current row.
CREATE TABLE flow_revisions (
    flow_id         TEXT    NOT NULL CHECK (length(flow_id) BETWEEN 1 AND 64),
    revision        INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295),
    is_current      INTEGER NOT NULL CHECK (is_current IN (0, 1)),
    enabled         INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    definition      TEXT    NOT NULL CHECK (length(CAST(definition AS BLOB)) <= 32768),
    definition_hash BLOB    NOT NULL CHECK (length(definition_hash) = 32),
    CHECK (enabled = 0 OR is_current = 1),
    PRIMARY KEY (flow_id, revision)
) WITHOUT ROWID;
CREATE UNIQUE INDEX flow_revisions_one_current ON flow_revisions (flow_id) WHERE is_current = 1;

-- One row per run. The dedupe claim of the event that started the run is the pair
-- (flow_id, dedupe_key): it is set with the row in the same transaction, it stays when the
-- run ends or fails, and retention clears it (never while the run is unfinished) before it
-- lets the row go.
CREATE TABLE flow_runs (
    run_id          TEXT    NOT NULL PRIMARY KEY CHECK (length(run_id) BETWEEN 1 AND 64),
    flow_id         TEXT    NOT NULL CHECK (length(flow_id) BETWEEN 1 AND 64),
    revision        INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295),
    definition_hash BLOB    NOT NULL CHECK (length(definition_hash) = 32),
    mode            TEXT    NOT NULL CHECK (mode IN ('live', 'dry')),
    state           TEXT    NOT NULL CHECK (state IN ('queued', 'running', 'awaiting_confirmation',
                                                      'succeeded', 'failed', 'cancelled',
                                                      'timed_out', 'interrupted')),
    state_at        INTEGER NOT NULL,
    created_at      INTEGER NOT NULL,
    started_at      INTEGER,
    ended_at        INTEGER,
    failure_step    TEXT    CHECK (failure_step IS NULL OR length(failure_step) BETWEEN 1 AND 64),
    failure_code    TEXT,
    prints          INTEGER NOT NULL DEFAULT 0 CHECK (prints BETWEEN 0 AND 4294967295),
    payload_digest  BLOB    NOT NULL CHECK (length(payload_digest) = 32),
    payload_excerpt TEXT    NOT NULL CHECK (length(CAST(payload_excerpt AS BLOB)) <= 2048),
    actor_kind      TEXT    NOT NULL CHECK (actor_kind IN ('system', 'local', 'api')),
    actor_label     TEXT    CHECK (actor_label IS NULL OR length(actor_label) BETWEEN 1 AND 32),
    batches         TEXT    NOT NULL DEFAULT '[]' CHECK (length(CAST(batches AS BLOB)) <= 32768),
    dedupe_key      TEXT    CHECK (dedupe_key IS NULL OR length(CAST(dedupe_key AS BLOB)) BETWEEN 1 AND 256),
    claimed_at      INTEGER,
    CHECK ((dedupe_key IS NULL) = (claimed_at IS NULL)),
    CHECK ((actor_kind = 'system') = (actor_label IS NULL)),
    CHECK ((failure_step IS NULL AND failure_code IS NULL) OR failure_code IS NOT NULL),
    CHECK (state IN ('succeeded', 'failed', 'cancelled', 'timed_out') OR ended_at IS NULL)
) WITHOUT ROWID;
CREATE UNIQUE INDEX flow_runs_claim ON flow_runs (flow_id, dedupe_key) WHERE dedupe_key IS NOT NULL;
CREATE INDEX flow_runs_by_flow_created ON flow_runs (flow_id, created_at, run_id);
CREATE INDEX flow_runs_by_created ON flow_runs (created_at, run_id);
CREATE INDEX flow_runs_by_state ON flow_runs (state, created_at);

CREATE TABLE flow_steps (
    run_id         TEXT    NOT NULL REFERENCES flow_runs (run_id) ON DELETE CASCADE,
    position       INTEGER NOT NULL CHECK (position BETWEEN 0 AND 49),
    step_id        TEXT    NOT NULL CHECK (length(step_id) BETWEEN 1 AND 64),
    state          TEXT    NOT NULL CHECK (state IN ('pending', 'running', 'succeeded', 'failed',
                                                     'skipped', 'cancelled', 'interrupted')),
    attempts       TEXT    NOT NULL CHECK (length(CAST(attempts AS BLOB)) <= 4096),
    output_excerpt TEXT    CHECK (output_excerpt IS NULL OR length(CAST(output_excerpt AS BLOB)) <= 2048),
    skipped_reason TEXT    CHECK (skipped_reason IS NULL
                                  OR skipped_reason IN ('condition_false', 'on_error_skip', 'run_stopped')),
    items          INTEGER CHECK (items IS NULL OR items BETWEEN 0 AND 65535),
    PRIMARY KEY (run_id, step_id),
    UNIQUE (run_id, position)
) WITHOUT ROWID;

-- What a run needs to resume. Deleted in the transaction that ends the run.
CREATE TABLE flow_run_context (
    run_id       TEXT NOT NULL PRIMARY KEY REFERENCES flow_runs (run_id) ON DELETE CASCADE,
    payload      TEXT NOT NULL CHECK (length(CAST(payload AS BLOB)) <= 1048576),
    vars_json    TEXT NOT NULL CHECK (length(CAST(vars_json AS BLOB)) <= 262144),
    outputs_json TEXT NOT NULL CHECK (length(CAST(outputs_json AS BLOB)) <= 4194304)
) WITHOUT ROWID;

-- The business-key rule: the newest version applied for (flow, business key). The row names
-- the run, and a run it names cannot be deleted.
CREATE TABLE flow_applied_versions (
    flow_id      TEXT NOT NULL CHECK (length(flow_id) BETWEEN 1 AND 64),
    business_key TEXT NOT NULL CHECK (length(CAST(business_key AS BLOB)) BETWEEN 1 AND 256),
    version      BLOB CHECK (version IS NULL OR length(version) = 8),
    run_id       TEXT NOT NULL REFERENCES flow_runs (run_id) ON DELETE RESTRICT,
    applied_at   INTEGER NOT NULL,
    PRIMARY KEY (flow_id, business_key)
) WITHOUT ROWID;
CREATE INDEX flow_applied_by_time ON flow_applied_versions (applied_at);
CREATE INDEX flow_applied_by_run ON flow_applied_versions (run_id);

-- Labels per flow and time: counts only. Negative deltas take back a reservation.
CREATE TABLE print_ledger (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    flow_id TEXT    NOT NULL CHECK (length(flow_id) BETWEEN 1 AND 64),
    at      INTEGER NOT NULL,
    delta   INTEGER NOT NULL
);
CREATE INDEX print_ledger_by_at ON print_ledger (at);
CREATE INDEX print_ledger_by_flow_at ON print_ledger (flow_id, at);

-- The flow engine's audit rows: ids, names, revisions and fixed codes only. (The chained
-- `audit_log` keeps the control API's rows; its one target column cannot carry a flow, a run
-- and a revision and cannot be pruned per flow.)
CREATE TABLE flow_audit (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    at         INTEGER NOT NULL,
    kind       TEXT    NOT NULL CHECK (length(kind) BETWEEN 1 AND 32),
    actor_kind TEXT    NOT NULL CHECK (actor_kind IN ('system', 'local', 'api')),
    actor_label TEXT   CHECK (actor_label IS NULL OR length(actor_label) BETWEEN 1 AND 32),
    flow_id    TEXT    CHECK (flow_id IS NULL OR length(flow_id) BETWEEN 1 AND 64),
    run_id     TEXT    CHECK (run_id IS NULL OR length(run_id) BETWEEN 1 AND 64),
    revision   INTEGER CHECK (revision IS NULL OR revision BETWEEN 0 AND 4294967295),
    detail     TEXT    CHECK (detail IS NULL OR length(detail) BETWEEN 1 AND 64),
    connection TEXT    CHECK (connection IS NULL OR length(connection) BETWEEN 1 AND 64),
    CHECK ((actor_kind = 'system') = (actor_label IS NULL))
);
CREATE INDEX flow_audit_by_at ON flow_audit (at);
CREATE INDEX flow_audit_by_flow ON flow_audit (flow_id, id);
CREATE INDEX flow_audit_by_run ON flow_audit (run_id, id);

-- Inbound deliveries. The dedupe key is unique while it is set; a key older than the dedupe
-- TTL is cleared from its old row and given to the new one. A body exists only while the row is
-- pending and only for a signed delivery.
CREATE TABLE hook_deliveries (
    row_id      INTEGER PRIMARY KEY AUTOINCREMENT,
    delivery_id TEXT    NOT NULL UNIQUE CHECK (length(delivery_id) BETWEEN 1 AND 64),
    connection  TEXT    NOT NULL CHECK (length(connection) BETWEEN 1 AND 64),
    topic       TEXT    NOT NULL CHECK (length(topic) BETWEEN 1 AND 128),
    upstream_id TEXT    CHECK (upstream_id IS NULL OR length(upstream_id) <= 256),
    dedupe_key  TEXT    UNIQUE CHECK (dedupe_key IS NULL OR length(CAST(dedupe_key AS BLOB)) BETWEEN 1 AND 512),
    received_at INTEGER NOT NULL,
    headers     TEXT    NOT NULL CHECK (length(CAST(headers AS BLOB)) <= 8192),
    body        BLOB    CHECK (body IS NULL OR length(body) <= 16777216),
    body_sha256 BLOB    NOT NULL CHECK (length(body_sha256) = 32),
    state       TEXT    NOT NULL CHECK (state IN ('pending', 'handed_off', 'done', 'dropped')),
    drop_reason TEXT    CHECK (drop_reason IS NULL OR drop_reason IN
                               ('disabled', 'no_flow', 'bad_payload', 'unknown_connection',
                                'operator', 'expired', 'quarantined')),
    source      TEXT    CHECK (source IS NULL OR length(source) <= 64),
    kind        TEXT    NOT NULL CHECK (kind IN ('signed', 'hint')),
    CHECK ((state = 'dropped') = (drop_reason IS NOT NULL)),
    CHECK (body IS NULL OR (state = 'pending' AND kind = 'signed'))
);
CREATE INDEX hook_deliveries_by_state ON hook_deliveries (state, row_id);
CREATE INDEX hook_deliveries_by_received ON hook_deliveries (received_at);

-- One cursor per (connection, trigger): a position in a platform's order history, never an order.
CREATE TABLE hook_cursors (
    connection   TEXT NOT NULL CHECK (length(connection) BETWEEN 1 AND 64),
    trigger_name TEXT NOT NULL CHECK (length(trigger_name) BETWEEN 1 AND 64),
    cursor       TEXT NOT NULL CHECK (length(cursor) BETWEEN 1 AND 256),
    PRIMARY KEY (connection, trigger_name)
) WITHOUT ROWID;
