ALTER TABLE messages ADD COLUMN ack_expiry_alert_sent_at_ms INTEGER;

UPDATE messages
SET ack_deadline_at_ms = NULL
WHERE ack_deadline_at_ms IS NOT NULL
  AND (
      ack_state IN ('finished', 'failed')
      OR delivery_state = 'revoked'
  );

DROP INDEX IF EXISTS idx_messages_ack_lease_expiry;
CREATE INDEX IF NOT EXISTS idx_messages_ack_lease_expiry
    ON messages (to_session, ack_deadline_at_ms)
    WHERE delivery_state = 'delivered'
      AND require_ack = 1
      AND ack_state IN ('unacked', 'accepted')
      AND ack_deadline_at_ms IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_messages_due_ack_expiry_alerts
    ON messages (ack_deadline_at_ms, id)
    WHERE delivery_state = 'delivered'
      AND require_ack = 1
      AND ack_state = 'started'
      AND ack_deadline_at_ms IS NOT NULL
      AND ack_expiry_alert_sent_at_ms IS NULL;
