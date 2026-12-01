-- automation.db version 3: when a flow last changed.
--
-- `updated_at` (Unix seconds) is set when a revision is stored and when the flow is enabled
-- or disabled, on the current row; `flow.list` shows it. Rows from version 2 get 0, which
-- the API reads as unknown.
ALTER TABLE flow_revisions ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0 CHECK (updated_at >= 0);
