ALTER TABLE messages ADD COLUMN require_ack INTEGER NOT NULL DEFAULT 0
    CHECK (require_ack IN (0, 1));
ALTER TABLE messages ADD COLUMN ack_timeout_seconds INTEGER
    CHECK (ack_timeout_seconds IS NULL OR ack_timeout_seconds >= 1);
ALTER TABLE messages ADD COLUMN ack_deadline_at_ms INTEGER;
ALTER TABLE messages ADD COLUMN delivery_attempts INTEGER NOT NULL DEFAULT 0
    CHECK (delivery_attempts >= 0);

CREATE INDEX IF NOT EXISTS idx_messages_ack_lease_expiry
    ON messages (to_session, ack_deadline_at_ms)
    WHERE delivery_state = 'delivered' AND require_ack = 1 AND ack_state = 'unacked';
