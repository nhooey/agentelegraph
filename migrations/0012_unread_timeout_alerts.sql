ALTER TABLE messages ADD COLUMN unread_alert_at_ms INTEGER;
ALTER TABLE messages ADD COLUMN unread_alert_sent_at_ms INTEGER;

CREATE INDEX IF NOT EXISTS idx_messages_due_unread_alerts
    ON messages (unread_alert_at_ms, id)
    WHERE delivery_state = 'pending'
      AND unread_alert_at_ms IS NOT NULL
      AND unread_alert_sent_at_ms IS NULL;
