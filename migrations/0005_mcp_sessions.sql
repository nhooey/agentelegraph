CREATE TABLE IF NOT EXISTS mcp_sessions (
    mcp_session_id TEXT PRIMARY KEY,
    initialize_params_json TEXT NOT NULL,
    bound_session_id TEXT,
    updated_at_ms INTEGER NOT NULL
);
