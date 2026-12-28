ALTER TABLE messages ADD COLUMN unread_surfaced_at_ms INTEGER;
ALTER TABLE messages ADD COLUMN unread_resolved_notified_at_ms INTEGER;

CREATE INDEX IF NOT EXISTS idx_messages_pending_unread_resolutions
    ON messages (from_session, id)
    WHERE unread_surfaced_at_ms IS NOT NULL
      AND unread_resolved_notified_at_ms IS NULL
      AND delivery_state IN ('delivered', 'revoked');
