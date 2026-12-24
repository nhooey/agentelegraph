ALTER TABLE sessions ADD COLUMN session_epoch INTEGER NOT NULL DEFAULT 1;
ALTER TABLE mcp_sessions ADD COLUMN session_epoch INTEGER NOT NULL DEFAULT 1;

CREATE INDEX IF NOT EXISTS idx_mcp_sessions_bound_session_id
    ON mcp_sessions (bound_session_id)
    WHERE bound_session_id IS NOT NULL;
