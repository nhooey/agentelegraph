ALTER TABLE messages ADD COLUMN idempotency_key TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_sender_idempotency
    ON messages (from_session, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
