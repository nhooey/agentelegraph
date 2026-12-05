CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    session_id TEXT PRIMARY KEY,
    vendor TEXT NOT NULL,
    workspace TEXT NOT NULL,
    description TEXT,
    supports_claude_channel INTEGER NOT NULL DEFAULT 0,
    registered_at_ms INTEGER NOT NULL,
    last_seen_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    from_session TEXT NOT NULL,
    to_session TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    thread_id TEXT,
    body TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    delivery_state TEXT NOT NULL CHECK (delivery_state IN ('pending', 'delivered')),
    created_at_ms INTEGER NOT NULL,
    delivered_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_messages_target_state_id
    ON messages (to_session, delivery_state, id);
