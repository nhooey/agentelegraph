ALTER TABLE messages ADD COLUMN ack_state TEXT NOT NULL DEFAULT 'unacked'
    CHECK (ack_state IN ('unacked', 'accepted', 'started', 'finished', 'failed'));
ALTER TABLE messages ADD COLUMN ack_updated_at_ms INTEGER;
ALTER TABLE messages ADD COLUMN ack_note TEXT;
