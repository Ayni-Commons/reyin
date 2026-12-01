-- automation.db version 1: API idempotency and the audit log.

CREATE TABLE api_idempotency (
    method      TEXT    NOT NULL CHECK (length(method) BETWEEN 1 AND 64),
    key         TEXT    NOT NULL CHECK (length(key) BETWEEN 16 AND 128),
    fingerprint TEXT    NOT NULL CHECK (length(fingerprint) = 64),
    state       TEXT    NOT NULL CHECK (state IN ('in_progress', 'done')),
    result_json TEXT    CHECK (result_json IS NULL
                               OR length(CAST(result_json AS BLOB)) <= 16384),
    created_at  INTEGER NOT NULL,
    CHECK ((state = 'done') = (result_json IS NOT NULL)),
    PRIMARY KEY (method, key)
) WITHOUT ROWID;
CREATE INDEX api_idempotency_by_created ON api_idempotency (created_at);

-- Append-only, hash-chained. Rows are never updated; rows are deleted only
-- through the retention prune, which first moves audit_meta past them.
CREATE TABLE audit_log (
    seq       INTEGER PRIMARY KEY AUTOINCREMENT,
    at        INTEGER NOT NULL,
    method    TEXT    NOT NULL CHECK (length(method) BETWEEN 1 AND 64),
    actor     TEXT    NOT NULL CHECK (length(actor) BETWEEN 1 AND 64),
    target    TEXT    NOT NULL CHECK (length(target) <= 128),
    result    TEXT    NOT NULL CHECK (length(result) BETWEEN 1 AND 64),
    prev_hash BLOB    NOT NULL CHECK (length(prev_hash) = 32),
    hash      BLOB    NOT NULL CHECK (length(hash) = 32)
);

CREATE TABLE audit_meta (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    pruned_through INTEGER NOT NULL,
    pruned_hash    BLOB    NOT NULL CHECK (length(pruned_hash) = 32)
);
INSERT INTO audit_meta (id, pruned_through, pruned_hash)
VALUES (1, 0, zeroblob(32));

CREATE TRIGGER audit_log_no_update BEFORE UPDATE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;

CREATE TRIGGER audit_log_delete_only_pruned BEFORE DELETE ON audit_log
WHEN OLD.seq > (SELECT pruned_through FROM audit_meta WHERE id = 1)
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;

-- The retention checkpoint decides which rows may be deleted, so it is
-- guarded too: it never goes back, never disappears, must carry the hash of
-- the row it names, and may pass only rows that are at least a day older than
-- the newest row, or rows beyond the 100000-row cap. (86400 and 100000 match
-- MIN_AUDIT_RETENTION_SECS and MAX_AUDIT_ROWS; a test keeps them in step.)
CREATE TRIGGER audit_meta_no_insert BEFORE INSERT ON audit_meta
BEGIN
    SELECT RAISE(ABORT, 'audit_meta is fixed');
END;

CREATE TRIGGER audit_meta_no_delete BEFORE DELETE ON audit_meta
BEGIN
    SELECT RAISE(ABORT, 'audit_meta is fixed');
END;

CREATE TRIGGER audit_meta_guarded_update BEFORE UPDATE ON audit_meta
WHEN NEW.id <> OLD.id
  OR NEW.pruned_through <= OLD.pruned_through
  OR NEW.pruned_hash IS NOT (SELECT hash FROM audit_log WHERE seq = NEW.pruned_through)
  OR NOT (
       (SELECT MAX(at) FROM audit_log WHERE seq <= NEW.pruned_through)
         <= (SELECT MAX(at) FROM audit_log) - 86400
       OR (SELECT MAX(seq) FROM audit_log) - NEW.pruned_through >= 100000
     )
BEGIN
    SELECT RAISE(ABORT, 'audit_meta checkpoint may only move forward over old rows');
END;
