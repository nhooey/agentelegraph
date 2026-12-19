CREATE INDEX IF NOT EXISTS idx_messages_state_from_created
    ON messages (delivery_state, from_session, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_messages_state_to_created
    ON messages (delivery_state, to_session, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_messages_created_at
    ON messages (created_at_ms);
