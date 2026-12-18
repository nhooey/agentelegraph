CREATE INDEX IF NOT EXISTS idx_messages_from_id
    ON messages (from_session, id);

CREATE INDEX IF NOT EXISTS idx_messages_to_id
    ON messages (to_session, id);

CREATE INDEX IF NOT EXISTS idx_messages_created_at
    ON messages (created_at_ms);
