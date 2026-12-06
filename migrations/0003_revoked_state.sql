CREATE TABLE messages_v3 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    from_session TEXT NOT NULL,
    to_session TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    thread_id TEXT,
    body TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    delivery_state TEXT NOT NULL CHECK (delivery_state IN ('pending', 'delivered', 'revoked')),
    created_at_ms INTEGER NOT NULL,
    delivered_at_ms INTEGER,
    revoked_at_ms INTEGER
);

INSERT INTO messages_v3 (
    id,
    from_session,
    to_session,
    thread_id,
    body,
    metadata_json,
    delivery_state,
    created_at_ms,
    delivered_at_ms,
    revoked_at_ms
)
SELECT
    id,
    from_session,
    to_session,
    thread_id,
    body,
    metadata_json,
    delivery_state,
    created_at_ms,
    delivered_at_ms,
    NULL
FROM messages;

DROP TABLE messages;
ALTER TABLE messages_v3 RENAME TO messages;

CREATE INDEX IF NOT EXISTS idx_messages_target_state_id
    ON messages (to_session, delivery_state, id);
