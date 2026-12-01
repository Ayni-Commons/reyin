-- automation.db version 4: a stored revision is approved only when a person approved it, and
-- the approval is tied to the content it was given for.
--
-- `approved_hash` is the approval hash (lowercase hex of the capability summary hash, 64
-- characters) that `flow.approve_import` recorded; it is shown, never compared.
-- `approved_content_hash` is the content hash (SHA-256 of the canonical definition with its
-- revision set to 0, 32 bytes) of the document that was approved. A row is approved only when
-- its own definition has that content hash; NULL means never approved. `flow.set_enabled(true)`
-- refuses a current row that is not approved. A newer revision copies both columns only when
-- its content hash equals the approved one (a change of the revision number and of `meta`
-- alone); any other content has no marker. Rows from version 3 have no record of how they came
-- in: they get NULL and every enabled one is disabled, so a flow runs again only after the
-- ordinary import and approval. Runs that were already started when the file is upgraded are
-- not touched (see the notes of the control API, CA-29).
ALTER TABLE flow_revisions ADD COLUMN approved_hash TEXT CHECK (approved_hash IS NULL OR length(approved_hash) = 64);
ALTER TABLE flow_revisions ADD COLUMN approved_content_hash BLOB CHECK (approved_content_hash IS NULL OR length(approved_content_hash) = 32);
UPDATE flow_revisions SET enabled = 0 WHERE approved_content_hash IS NULL AND enabled = 1;
