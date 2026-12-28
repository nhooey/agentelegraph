CREATE TABLE messages_v17 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    from_session TEXT NOT NULL,
    to_session TEXT NOT NULL,
    thread_id TEXT,
    body TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    delivery_state TEXT NOT NULL
        CHECK (delivery_state IN ('queued_for_peer', 'pending', 'delivered', 'revoked')),
    created_at_ms INTEGER NOT NULL,
    delivered_at_ms INTEGER,
    revoked_at_ms INTEGER,
    idempotency_key TEXT,
    ack_state TEXT NOT NULL DEFAULT 'unacked'
        CHECK (ack_state IN ('unacked', 'accepted', 'started', 'finished', 'failed')),
    ack_updated_at_ms INTEGER,
    ack_note TEXT,
    require_ack INTEGER NOT NULL DEFAULT 0
        CHECK (require_ack IN (0, 1)),
    ack_timeout_seconds INTEGER
        CHECK (ack_timeout_seconds IS NULL OR ack_timeout_seconds >= 1),
    ack_deadline_at_ms INTEGER,
    delivery_attempts INTEGER NOT NULL DEFAULT 0
        CHECK (delivery_attempts >= 0),
    unread_alert_at_ms INTEGER,
    unread_alert_sent_at_ms INTEGER,
    ack_expiry_alert_sent_at_ms INTEGER,
    unread_surfaced_at_ms INTEGER,
    unread_resolved_notified_at_ms INTEGER,
    origin_node TEXT,
    origin_message_id INTEGER
        CHECK (origin_message_id IS NULL OR origin_message_id >= 1),
    envelope_id TEXT
);

INSERT INTO messages_v17 (
    id,
    from_session,
    to_session,
    thread_id,
    body,
    metadata_json,
    delivery_state,
    created_at_ms,
    delivered_at_ms,
    revoked_at_ms,
    idempotency_key,
    ack_state,
    ack_updated_at_ms,
    ack_note,
    require_ack,
    ack_timeout_seconds,
    ack_deadline_at_ms,
    delivery_attempts,
    unread_alert_at_ms,
    unread_alert_sent_at_ms,
    ack_expiry_alert_sent_at_ms,
    unread_surfaced_at_ms,
    unread_resolved_notified_at_ms,
    origin_node,
    origin_message_id,
    envelope_id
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
    revoked_at_ms,
    idempotency_key,
    ack_state,
    ack_updated_at_ms,
    ack_note,
    require_ack,
    ack_timeout_seconds,
    ack_deadline_at_ms,
    delivery_attempts,
    unread_alert_at_ms,
    unread_alert_sent_at_ms,
    ack_expiry_alert_sent_at_ms,
    unread_surfaced_at_ms,
    unread_resolved_notified_at_ms,
    NULL,
    NULL,
    NULL
FROM messages;

DROP TABLE messages;
ALTER TABLE messages_v17 RENAME TO messages;

CREATE INDEX IF NOT EXISTS idx_messages_target_state_id
    ON messages (to_session, delivery_state, id);

CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_sender_idempotency
    ON messages (from_session, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_messages_from_id
    ON messages (from_session, id);

CREATE INDEX IF NOT EXISTS idx_messages_to_id
    ON messages (to_session, id);

CREATE INDEX IF NOT EXISTS idx_messages_created_at
    ON messages (created_at_ms);

CREATE INDEX IF NOT EXISTS idx_messages_state_from_created
    ON messages (delivery_state, from_session, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_messages_state_to_created
    ON messages (delivery_state, to_session, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_messages_due_unread_alerts
    ON messages (unread_alert_at_ms, id)
    WHERE delivery_state = 'pending'
      AND unread_alert_at_ms IS NOT NULL
      AND unread_alert_sent_at_ms IS NULL;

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

CREATE INDEX IF NOT EXISTS idx_messages_pending_unread_resolutions
    ON messages (from_session, id)
    WHERE unread_surfaced_at_ms IS NOT NULL
      AND unread_resolved_notified_at_ms IS NULL
      AND delivery_state IN ('delivered', 'revoked');

CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_origin_envelope
    ON messages (origin_node, envelope_id)
    WHERE origin_node IS NOT NULL AND envelope_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS federation_outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    envelope_kind TEXT NOT NULL
        CHECK (envelope_kind IN ('message', 'delivery_receipt', 'ack', 'revoke')),
    target_node TEXT NOT NULL,
    next_hop_node TEXT NOT NULL,
    origin_node TEXT NOT NULL,
    origin_message_id INTEGER
        CHECK (origin_message_id IS NULL OR origin_message_id >= 1),
    envelope_id TEXT NOT NULL,
    local_message_id INTEGER
        CHECK (local_message_id IS NULL OR local_message_id >= 1),
    payload_json TEXT NOT NULL,
    state TEXT NOT NULL
        CHECK (state IN ('pending', 'relayed', 'delivered', 'cancelled', 'dead_letter')),
    attempts INTEGER NOT NULL DEFAULT 0
        CHECK (attempts >= 0),
    next_attempt_at_ms INTEGER NOT NULL,
    last_error TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_federation_outbox_claim
    ON federation_outbox (next_hop_node, state, next_attempt_at_ms, id);

CREATE INDEX IF NOT EXISTS idx_federation_outbox_pending_due
    ON federation_outbox (next_attempt_at_ms, id)
    WHERE state = 'pending';

CREATE INDEX IF NOT EXISTS idx_federation_outbox_relay_pull
    ON federation_outbox (target_node, id)
    WHERE state = 'pending';

CREATE INDEX IF NOT EXISTS idx_federation_outbox_local_message
    ON federation_outbox (local_message_id)
    WHERE local_message_id IS NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS idx_federation_outbox_dedup
    ON federation_outbox (origin_node, envelope_id, envelope_kind, target_node);
