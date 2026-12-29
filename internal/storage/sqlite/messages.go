package sqlite

import (
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"slices"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const msgCols = `id, from_session, to_session, thread_id, idempotency_key, body, metadata_json,
delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms, ack_state, ack_updated_at_ms,
ack_note, require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms,
unread_surfaced_at_ms, unread_resolved_notified_at_ms, origin_node, origin_message_id, envelope_id`

const (
	sqlSelectMessageByID = "SELECT " + msgCols + " FROM messages WHERE id = ?"

	sqlSelectMessageByIdempotency = "SELECT " + msgCols + " FROM messages WHERE from_session = ? AND idempotency_key = ? LIMIT 1"

	sqlSelectMessageByOriginEnvelope = "SELECT " + msgCols + ` FROM messages
WHERE origin_node = ?
  AND envelope_id = ?
  AND origin_node IS NOT NULL
  AND envelope_id IS NOT NULL
LIMIT 1`

	sqlSelectPendingForSession = "SELECT " + msgCols + ` FROM messages
WHERE to_session = ? AND delivery_state = 'pending'
ORDER BY id ASC`

	sqlRequeueExpiredPreStartLeases = `UPDATE messages
SET delivery_state = 'pending',
    delivered_at_ms = NULL,
    ack_state = 'unacked',
    ack_updated_at_ms = NULL,
    ack_note = NULL,
    ack_deadline_at_ms = NULL,
    ack_expiry_alert_sent_at_ms = NULL
WHERE to_session = ?
  AND delivery_state = 'delivered'
  AND require_ack = 1
  AND ack_state IN ('unacked', 'accepted')
  AND ack_deadline_at_ms IS NOT NULL
  AND ack_deadline_at_ms <= ?
  AND delivery_attempts < ?`

	sqlDrainMatchingReplyPending = "SELECT " + msgCols + ` FROM messages INDEXED BY idx_messages_target_state_id
WHERE to_session = ?
  AND delivery_state = 'pending'
  AND from_session = ?
  AND created_at_ms >= ?
  AND (? IS NULL OR thread_id = ?)
ORDER BY id ASC
LIMIT 1`

	sqlDrainMatchingReplyWithRedelivery = "SELECT " + msgCols + ` FROM messages
WHERE to_session = ?
  AND from_session = ?
  AND created_at_ms >= ?
  AND (? IS NULL OR thread_id = ?)
  AND (
      delivery_state = 'pending'
      OR (
          delivery_state = 'delivered'
          AND require_ack = 1
          AND ack_state IN ('unacked', 'accepted')
          AND ack_deadline_at_ms IS NOT NULL
          AND ack_deadline_at_ms <= ?
          AND delivery_attempts < ?
      )
  )
ORDER BY id ASC
LIMIT 1`

	sqlSelectDueUnreadAlerts = "SELECT " + msgCols + ` FROM messages INDEXED BY idx_messages_due_unread_alerts
WHERE delivery_state = 'pending'
  AND unread_alert_at_ms IS NOT NULL
  AND unread_alert_at_ms <= ?
  AND unread_alert_sent_at_ms IS NULL
ORDER BY unread_alert_at_ms ASC, id ASC
LIMIT ?`

	sqlSelectDueQueuedUnreadAlerts = "SELECT " + msgCols + ` FROM messages
WHERE delivery_state = 'queued_for_peer'
  AND unread_alert_at_ms IS NOT NULL
  AND unread_alert_at_ms <= ?
  AND unread_alert_sent_at_ms IS NULL
ORDER BY unread_alert_at_ms ASC, id ASC
LIMIT ?`

	sqlSelectDueAckExpiryAlerts = "SELECT " + msgCols + ` FROM messages INDEXED BY idx_messages_due_ack_expiry_alerts
WHERE delivery_state = 'delivered'
  AND require_ack = 1
  AND ack_state = 'started'
  AND ack_deadline_at_ms IS NOT NULL
  AND ack_deadline_at_ms <= ?
  AND ack_expiry_alert_sent_at_ms IS NULL
ORDER BY ack_deadline_at_ms ASC, id ASC
LIMIT ?`

	sqlHasPendingUnreadResolutions = `SELECT 1
FROM messages INDEXED BY idx_messages_pending_unread_resolutions
WHERE from_session = ?
  AND unread_surfaced_at_ms IS NOT NULL
  AND unread_resolved_notified_at_ms IS NULL
  AND delivery_state IN ('delivered', 'revoked')
LIMIT 1`

	sqlSelectPendingUnreadResolutions = `SELECT id, to_session, thread_id, delivery_state, created_at_ms, delivered_at_ms
FROM messages INDEXED BY idx_messages_pending_unread_resolutions
WHERE from_session = ?
  AND unread_surfaced_at_ms IS NOT NULL
  AND unread_resolved_notified_at_ms IS NULL
  AND delivery_state IN ('delivered', 'revoked')
ORDER BY id ASC`

	sqlListHistoryCallerRecent = "SELECT " + msgCols + ` FROM (
    SELECT * FROM (
        SELECT ` + msgCols + ` FROM messages
        WHERE from_session = ?1
          AND (?2 IS NULL OR thread_id = ?2)
        ORDER BY id DESC
        LIMIT ?3
    )
    UNION
    SELECT * FROM (
        SELECT ` + msgCols + ` FROM messages
        WHERE to_session = ?1
          AND (?2 IS NULL OR thread_id = ?2)
        ORDER BY id DESC
        LIMIT ?3
    )
    ORDER BY id DESC
    LIMIT ?3
)
ORDER BY id ASC`

	sqlListHistoryCallerSince = `SELECT * FROM (
    SELECT ` + msgCols + ` FROM messages
    WHERE from_session = ?1
      AND id > ?2
      AND (?3 IS NULL OR thread_id = ?3)
    ORDER BY id ASC
    LIMIT ?4
)
UNION
SELECT * FROM (
    SELECT ` + msgCols + ` FROM messages
    WHERE to_session = ?1
      AND id > ?2
      AND (?3 IS NULL OR thread_id = ?3)
    ORDER BY id ASC
    LIMIT ?4
)
ORDER BY id ASC
LIMIT ?4`

	sqlListHistoryPeerRecent = "SELECT " + msgCols + ` FROM (
    SELECT * FROM (
        SELECT ` + msgCols + ` FROM messages
        WHERE from_session = ?1
          AND to_session = ?2
          AND (?3 IS NULL OR thread_id = ?3)
        ORDER BY id DESC
        LIMIT ?4
    )
    UNION
    SELECT * FROM (
        SELECT ` + msgCols + ` FROM messages
        WHERE from_session = ?2
          AND to_session = ?1
          AND (?3 IS NULL OR thread_id = ?3)
        ORDER BY id DESC
        LIMIT ?4
    )
    ORDER BY id DESC
    LIMIT ?4
)
ORDER BY id ASC`

	sqlListHistoryPeerSince = `SELECT * FROM (
    SELECT ` + msgCols + ` FROM messages
    WHERE from_session = ?1
      AND to_session = ?2
      AND id > ?3
      AND (?4 IS NULL OR thread_id = ?4)
    ORDER BY id ASC
    LIMIT ?5
)
UNION
SELECT * FROM (
    SELECT ` + msgCols + ` FROM messages
    WHERE from_session = ?2
      AND to_session = ?1
      AND id > ?3
      AND (?4 IS NULL OR thread_id = ?4)
    ORDER BY id ASC
    LIMIT ?5
)
ORDER BY id ASC
LIMIT ?5`
)

type rowScanner interface {
	Scan(dest ...any) error
}

type rawMessageRow struct {
	id                       int64
	fromSession              string
	toSession                string
	threadID                 sql.NullString
	idempotencyKey           sql.NullString
	body                     string
	metadataJSON             string
	deliveryState            string
	createdAt                int64
	deliveredAt              sql.NullInt64
	revokedAt                sql.NullInt64
	ackState                 string
	ackUpdatedAtMs           sql.NullInt64
	ackNote                  sql.NullString
	requireAck               int64
	ackTimeoutSeconds        sql.NullInt64
	ackDeadlineAtMs          sql.NullInt64
	deliveryAttempts         int64
	unreadAlertAtMs          sql.NullInt64
	unreadAlertSentAtMs      sql.NullInt64
	ackExpiryAlertSentAtMs   sql.NullInt64
	unreadSurfacedAtMs       sql.NullInt64
	unreadResolvedNotifiedMs sql.NullInt64
	originNode               sql.NullString
	originMessageID          sql.NullInt64
	envelopeID               sql.NullString
}

func scanRawMessageRow(s rowScanner) (rawMessageRow, error) {
	var r rawMessageRow
	err := s.Scan(
		&r.id,
		&r.fromSession,
		&r.toSession,
		&r.threadID,
		&r.idempotencyKey,
		&r.body,
		&r.metadataJSON,
		&r.deliveryState,
		&r.createdAt,
		&r.deliveredAt,
		&r.revokedAt,
		&r.ackState,
		&r.ackUpdatedAtMs,
		&r.ackNote,
		&r.requireAck,
		&r.ackTimeoutSeconds,
		&r.ackDeadlineAtMs,
		&r.deliveryAttempts,
		&r.unreadAlertAtMs,
		&r.unreadAlertSentAtMs,
		&r.ackExpiryAlertSentAtMs,
		&r.unreadSurfacedAtMs,
		&r.unreadResolvedNotifiedMs,
		&r.originNode,
		&r.originMessageID,
		&r.envelopeID,
	)
	return r, err
}

func (r rawMessageRow) intoRecord() (core.MessageRecord, error) {
	id, err := core.NewMessageId(r.id)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	fromSession, err := core.ParseSessionId(r.fromSession)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	toSession, err := core.ParseSessionId(r.toSession)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	var idemKey *core.IdempotencyKey
	if r.idempotencyKey.Valid {
		k, err := core.ParseIdempotencyKey(r.idempotencyKey.String)
		if err != nil {
			return core.MessageRecord{}, storage.NewDomainError(err)
		}
		idemKey = &k
	}
	metadata := map[string]string{}
	if err := json.Unmarshal([]byte(r.metadataJSON), &metadata); err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	state, err := core.ParseDeliveryState(r.deliveryState)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	deliveredAt, err := decodeNullTimestamp(r.deliveredAt)
	if err != nil {
		return core.MessageRecord{}, err
	}
	revokedAt, err := decodeNullTimestamp(r.revokedAt)
	if err != nil {
		return core.MessageRecord{}, err
	}
	status, err := core.DeliveryStatusFromParts(state, deliveredAt, revokedAt)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	createdAt, err := core.NewTimestampMs(r.createdAt)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	ackState, err := core.ParseAckState(r.ackState)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	ackUpdatedAt, err := decodeNullTimestamp(r.ackUpdatedAtMs)
	if err != nil {
		return core.MessageRecord{}, err
	}
	ackNote, err := core.ValidateAckNote(nullStringPtr(r.ackNote))
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	var ackTimeout *uint64
	if r.ackTimeoutSeconds.Valid {
		if r.ackTimeoutSeconds.Int64 < 0 {
			return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
				Code:    core.ErrCodeInvalidAckTimeout,
				Message: fmt.Sprintf("stored ack_timeout_seconds must be non-negative (got %d)", r.ackTimeoutSeconds.Int64),
			})
		}
		v := uint64(r.ackTimeoutSeconds.Int64)
		ackTimeout, err = core.ValidateAckTimeoutSeconds(&v)
		if err != nil {
			return core.MessageRecord{}, storage.NewDomainError(err)
		}
	}
	ackDeadline, err := decodeNullTimestamp(r.ackDeadlineAtMs)
	if err != nil {
		return core.MessageRecord{}, err
	}
	if r.deliveryAttempts < 0 {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:    core.ErrCodeInvalidDeliveryState,
			Message: fmt.Sprintf("negative delivery_attempts (%d)", r.deliveryAttempts),
		})
	}
	var deliveryAttempts uint32
	if r.deliveryAttempts > math.MaxUint32 {
		deliveryAttempts = math.MaxUint32
	} else {
		deliveryAttempts = uint32(r.deliveryAttempts)
	}

	unreadAlertAt, err := decodeNullTimestamp(r.unreadAlertAtMs)
	if err != nil {
		return core.MessageRecord{}, err
	}
	unreadAlertSentAt, err := decodeNullTimestamp(r.unreadAlertSentAtMs)
	if err != nil {
		return core.MessageRecord{}, err
	}
	ackExpiryAlertSentAt, err := decodeNullTimestamp(r.ackExpiryAlertSentAtMs)
	if err != nil {
		return core.MessageRecord{}, err
	}
	unreadSurfacedAt, err := decodeNullTimestamp(r.unreadSurfacedAtMs)
	if err != nil {
		return core.MessageRecord{}, err
	}
	unreadResolvedAt, err := decodeNullTimestamp(r.unreadResolvedNotifiedMs)
	if err != nil {
		return core.MessageRecord{}, err
	}
	var originNode *core.NodeId
	if r.originNode.Valid {
		n, err := core.ParseNodeId(r.originNode.String)
		if err != nil {
			return core.MessageRecord{}, storage.NewDomainError(err)
		}
		originNode = &n
	}
	var originMsgID *core.MessageId
	if r.originMessageID.Valid {
		m, err := core.NewMessageId(r.originMessageID.Int64)
		if err != nil {
			return core.MessageRecord{}, storage.NewDomainError(err)
		}
		originMsgID = &m
	}
	var envelopeID *core.EnvelopeId
	if r.envelopeID.Valid {
		e, err := core.ParseEnvelopeId(r.envelopeID.String)
		if err != nil {
			return core.MessageRecord{}, storage.NewDomainError(err)
		}
		envelopeID = &e
	}

	return core.MessageRecord{
		ID:                       id,
		FromSession:              fromSession,
		ToSession:                toSession,
		ThreadID:                 nullStringPtr(r.threadID),
		IdempotencyKey:           idemKey,
		Body:                     r.body,
		Metadata:                 metadata,
		Status:                   status,
		CreatedAt:                createdAt,
		AckState:                 ackState,
		AckUpdatedAtMs:           ackUpdatedAt,
		AckNote:                  ackNote,
		RequireAck:               r.requireAck != 0,
		AckTimeoutSeconds:        ackTimeout,
		AckDeadlineAtMs:          ackDeadline,
		DeliveryAttempts:         deliveryAttempts,
		AckExpired:               false,
		UnreadAlertAt:            unreadAlertAt,
		UnreadAlertSentAt:        unreadAlertSentAt,
		AckExpiryAlertSentAt:     ackExpiryAlertSentAt,
		UnreadSurfacedAt:         unreadSurfacedAt,
		UnreadResolvedNotifiedAt: unreadResolvedAt,
		OriginNode:               originNode,
		OriginMessageID:          originMsgID,
		EnvelopeID:               envelopeID,
	}, nil
}

func (s *SqliteStore) ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	limit := q.EffectiveLimit()
	if limit <= 0 {
		return []core.MessageRecord{}, nil
	}
	thread := core.NormalizeOptionalText(q.ThreadID)
	caller := q.CallerSession.String()

	s.mu.Lock()
	defer s.mu.Unlock()

	var (
		rows *sql.Rows
		err  error
	)
	switch {
	case q.Peer == nil && q.SinceID == nil:
		rows, err = s.db.Query(sqlListHistoryCallerRecent, caller, strPtrArg(thread), int64(limit))
	case q.Peer == nil && q.SinceID != nil:
		rows, err = s.db.Query(sqlListHistoryCallerSince, caller, q.SinceID.Int64(), strPtrArg(thread), int64(limit))
	case q.Peer != nil && q.SinceID == nil:
		rows, err = s.db.Query(sqlListHistoryPeerRecent, caller, q.Peer.String(), strPtrArg(thread), int64(limit))
	default:
		rows, err = s.db.Query(sqlListHistoryPeerSince, caller, q.Peer.String(), q.SinceID.Int64(), strPtrArg(thread), int64(limit))
	}
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	return scanMessageRows(rows)
}

func (s *SqliteStore) GetMessage(callerSession core.SessionId, messageID core.MessageId) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	raw, err := scanRawMessageRow(s.db.QueryRow(sqlSelectMessageByID, messageID.Int64()))
	if errors.Is(err, sql.ErrNoRows) {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		})
	}
	if err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}
	rec, err := raw.intoRecord()
	if err != nil {
		return core.MessageRecord{}, err
	}
	if rec.FromSession != callerSession && rec.ToSession != callerSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: callerSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", callerSession),
		})
	}
	return rec, nil
}

func (s *SqliteStore) SendMessage(input core.SendMessageInput) (storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	stored, err := insertMessageTx(tx, input)
	if err != nil {
		return storage.StoredMessage{}, err
	}
	if err := tx.Commit(); err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}
	return stored, nil
}

func (s *SqliteStore) SendMessagesBatch(inputs []core.SendMessageInput) ([]storage.StoredMessage, error) {
	if len(inputs) == 0 {
		return []storage.StoredMessage{}, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	out := make([]storage.StoredMessage, 0, len(inputs))
	for _, in := range inputs {
		stored, err := insertMessageTx(tx, in)
		if err != nil {
			return nil, err
		}
		out = append(out, stored)
	}
	if err := tx.Commit(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return out, nil
}

func insertMessageTx(tx *sql.Tx, input core.SendMessageInput) (storage.StoredMessage, error) {
	body, err := core.ParseMessageBody(input.Body)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	if err := core.ValidateMessageMetadata(input.Metadata); err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	threadID := core.NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := core.ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	metadata := input.Metadata
	if metadata == nil {
		metadata = map[string]string{}
	}
	metadataBytes, err := json.Marshal(metadata)
	if err != nil {
		return storage.StoredMessage{}, storage.NewSerializationError(err)
	}

	if input.IdempotencyKey != nil {
		raw, err := scanRawMessageRow(tx.QueryRow(
			sqlSelectMessageByIdempotency,
			input.FromSession.String(),
			input.IdempotencyKey.String(),
		))
		if err == nil {
			existing, err := raw.intoRecord()
			if err != nil {
				return storage.StoredMessage{}, err
			}
			if existing.MatchesIdempotentSend(input.ToSession, body, threadID, input.RequireAck, ackTimeout) {
				if err := touchSessionActivityTx(tx, input.FromSession, input.Now); err != nil {
					return storage.StoredMessage{}, err
				}
				return storage.StoredMessage{Message: existing, Deduplicated: true}, nil
			}
			return storage.StoredMessage{}, storage.NewDomainError(&core.DomainError{
				Code:      core.ErrCodeIdempotencyConflict,
				MessageID: existing.ID,
				Message:   fmt.Sprintf("idempotency_key %q was already used for message %s with a different recipient, thread, or body", *input.IdempotencyKey, existing.ID),
			})
		} else if !errors.Is(err, sql.ErrNoRows) {
			return storage.StoredMessage{}, storage.NewSqliteError(err)
		}
	}

	var exists int64
	err = tx.QueryRow("SELECT 1 FROM sessions WHERE session_id = ?", input.ToSession.String()).Scan(&exists)
	if errors.Is(err, sql.ErrNoRows) {
		return storage.StoredMessage{}, storage.NewDomainError(&core.DomainError{
			Code:    core.ErrCodeUnknownTargetSession,
			Message: fmt.Sprintf("target session %q is not registered; call `list_sessions` to see active peers", input.ToSession),
		})
	}
	if err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}

	res, err := tx.Exec(
		`INSERT INTO messages (
			from_session,
			to_session,
			thread_id,
			idempotency_key,
			body,
			metadata_json,
			delivery_state,
			created_at_ms,
			delivered_at_ms,
			require_ack,
			ack_timeout_seconds,
			ack_deadline_at_ms,
			delivery_attempts,
			unread_alert_at_ms,
			unread_alert_sent_at_ms
		 ) VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, NULL, ?, ?, NULL, 0, ?, NULL)`,
		input.FromSession.String(),
		input.ToSession.String(),
		strPtrArg(threadID),
		idemKeyArg(input.IdempotencyKey),
		body.String(),
		string(metadataBytes),
		input.Now.Int64(),
		boolToInt64(input.RequireAck),
		uint64PtrArg(ackTimeout),
		timestampPtrArg(input.UnreadAlertAt),
	)
	if err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}
	rowID, err := res.LastInsertId()
	if err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}
	msgID, err := core.NewMessageId(rowID)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	if err := touchSessionActivityTx(tx, input.FromSession, input.Now); err != nil {
		return storage.StoredMessage{}, err
	}

	return storage.StoredMessage{
		Message: core.MessageRecord{
			ID:                msgID,
			FromSession:       input.FromSession,
			ToSession:         input.ToSession,
			ThreadID:          threadID,
			IdempotencyKey:    input.IdempotencyKey,
			Body:              body.String(),
			Metadata:          metadata,
			Status:            core.PendingStatus(),
			CreatedAt:         input.Now,
			AckState:          core.AckStateUnacked,
			RequireAck:        input.RequireAck,
			AckTimeoutSeconds: ackTimeout,
			UnreadAlertAt:     input.UnreadAlertAt,
		},
		Deduplicated: false,
	}, nil
}

func (s *SqliteStore) DrainUnread(sessionID core.SessionId, now core.TimestampMs, redelivery core.RedeliveryPolicy) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	if redelivery.RedeliverOnAckTimeout && redelivery.MaxDeliveryAttempts > 0 {
		if _, err := tx.Exec(
			sqlRequeueExpiredPreStartLeases,
			sessionID.String(),
			now.Int64(),
			int64(redelivery.MaxDeliveryAttempts),
		); err != nil {
			return nil, storage.NewSqliteError(err)
		}
	}

	rows, err := tx.Query(sqlSelectPendingForSession, sessionID.String())
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	pending, err := scanMessageRows(rows)
	_ = rows.Close()
	if err != nil {
		return nil, err
	}

	delivered := make([]core.MessageRecord, 0, len(pending))
	for _, msg := range pending {
		d, ok := msg.Deliver(now)
		if !ok {
			return nil, storage.NewDomainError(&core.DomainError{
				Code:    core.ErrCodeInvalidDeliveryState,
				Message: fmt.Sprintf("invalid delivery state: %q", msg.Status.State()),
			})
		}
		delivered = append(delivered, d)
	}

	if len(delivered) > 0 {
		stmt, err := tx.Prepare(
			`UPDATE messages
			 SET delivery_state = 'delivered',
			     delivered_at_ms = ?,
			     ack_deadline_at_ms = ?,
			     delivery_attempts = ?
			 WHERE id = ? AND delivery_state = 'pending'`,
		)
		if err != nil {
			return nil, storage.NewSqliteError(err)
		}
		for _, msg := range delivered {
			if _, err := stmt.Exec(
				now.Int64(),
				timestampPtrArg(msg.AckDeadlineAtMs),
				int64(msg.DeliveryAttempts),
				msg.ID.Int64(),
			); err != nil {
				_ = stmt.Close()
				return nil, storage.NewSqliteError(err)
			}
		}
		_ = stmt.Close()
	}

	if err := touchSessionActivityTx(tx, sessionID, now); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return delivered, nil
}

func (s *SqliteStore) DrainMatchingReply(
	toSession, fromSession core.SessionId,
	threadID *string,
	since, now core.TimestampMs,
	redelivery core.RedeliveryPolicy,
) (*core.MessageRecord, error) {
	expectedThread := core.NormalizeOptionalText(threadID)
	redeliveryEnabled := redelivery.RedeliverOnAckTimeout && redelivery.MaxDeliveryAttempts > 0

	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	var raw rawMessageRow
	if redeliveryEnabled {
		raw, err = scanRawMessageRow(tx.QueryRow(
			sqlDrainMatchingReplyWithRedelivery,
			toSession.String(),
			fromSession.String(),
			since.Int64(),
			strPtrArg(expectedThread),
			strPtrArg(expectedThread),
			now.Int64(),
			int64(redelivery.MaxDeliveryAttempts),
		))
	} else {
		raw, err = scanRawMessageRow(tx.QueryRow(
			sqlDrainMatchingReplyPending,
			toSession.String(),
			fromSession.String(),
			since.Int64(),
			strPtrArg(expectedThread),
			strPtrArg(expectedThread),
		))
	}
	if errors.Is(err, sql.ErrNoRows) {
		if err := touchSessionActivityTx(tx, toSession, now); err != nil {
			return nil, err
		}
		if err := tx.Commit(); err != nil {
			return nil, storage.NewSqliteError(err)
		}
		return nil, nil
	}
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}

	rec, err := raw.intoRecord()
	if err != nil {
		return nil, err
	}
	candidate := rec
	if !candidate.Status.IsPending() {
		requeued, ok := candidate.RequeueExpired()
		if !ok {
			return nil, storage.NewDomainError(&core.DomainError{
				Code:    core.ErrCodeInvalidDeliveryState,
				Message: fmt.Sprintf("invalid delivery state: %q", candidate.Status.State()),
			})
		}
		candidate = requeued
	}
	delivered, ok := candidate.Deliver(now)
	if !ok {
		return nil, storage.NewDomainError(&core.DomainError{
			Code:    core.ErrCodeInvalidDeliveryState,
			Message: fmt.Sprintf("invalid delivery state: %q", candidate.Status.State()),
		})
	}

	if _, err := tx.Exec(
		`UPDATE messages
		 SET delivery_state = 'delivered',
		     delivered_at_ms = ?,
		     ack_state = ?,
		     ack_updated_at_ms = ?,
		     ack_note = ?,
		     ack_deadline_at_ms = ?,
		     delivery_attempts = ?,
		     ack_expiry_alert_sent_at_ms = ?
		 WHERE id = ?`,
		now.Int64(),
		string(delivered.AckState),
		timestampPtrArg(delivered.AckUpdatedAtMs),
		strPtrArg(delivered.AckNote),
		timestampPtrArg(delivered.AckDeadlineAtMs),
		int64(delivered.DeliveryAttempts),
		timestampPtrArg(delivered.AckExpiryAlertSentAt),
		delivered.ID.Int64(),
	); err != nil {
		return nil, storage.NewSqliteError(err)
	}

	if err := touchSessionActivityTx(tx, toSession, now); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return &delivered, nil
}

func (s *SqliteStore) AckMessage(input core.AckMessageInput) (core.MessageRecord, error) {
	ackNote, err := core.ValidateAckNote(input.Note)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	raw, err := scanRawMessageRow(tx.QueryRow(sqlSelectMessageByID, input.MessageID.Int64()))
	if errors.Is(err, sql.ErrNoRows) {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnknownMessage,
			MessageID: input.MessageID,
			Message:   fmt.Sprintf("message %s was not found", input.MessageID),
		})
	}
	if err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}

	rec, err := raw.intoRecord()
	if err != nil {
		return core.MessageRecord{}, err
	}
	if rec.ToSession != input.CallerSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedAck,
			MessageID: input.MessageID,
			SessionID: input.CallerSession,
			Message:   fmt.Sprintf("session %q is not the recipient of message %s and cannot acknowledge it", input.CallerSession, input.MessageID),
		})
	}
	nextAckState, err := core.ValidateAckTransition(rec.Status.State(), rec.AckState, input.Status, input.MessageID)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}

	nextStatus := rec.Status
	nextAttempts := rec.DeliveryAttempts
	if rec.Status.IsPending() {
		nextStatus = core.DeliveredStatus(input.Now)
		if nextAttempts < math.MaxUint32 {
			nextAttempts++
		}
	}
	ackDeadline := core.NextAckDeadlineOnAck(nextStatus.State(), rec.RequireAck, rec.AckTimeoutSeconds, nextAckState, input.Now)
	ackExpiryAlertSent := rec.AckExpiryAlertSentAt
	if !nextAckState.IsTerminal() {
		ackExpiryAlertSent = nil
	}

	if _, err := tx.Exec(
		`UPDATE messages
		 SET delivery_state = ?,
		     delivered_at_ms = ?,
		     delivery_attempts = ?,
		     ack_state = ?,
		     ack_updated_at_ms = ?,
		     ack_note = ?,
		     ack_deadline_at_ms = ?,
		     ack_expiry_alert_sent_at_ms = ?
		 WHERE id = ?`,
		string(nextStatus.State()),
		timestampPtrArg(nextStatus.DeliveredAt()),
		int64(nextAttempts),
		string(nextAckState),
		input.Now.Int64(),
		strPtrArg(ackNote),
		timestampPtrArg(ackDeadline),
		timestampPtrArg(ackExpiryAlertSent),
		input.MessageID.Int64(),
	); err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}

	if err := touchSessionActivityTx(tx, input.CallerSession, input.Now); err != nil {
		return core.MessageRecord{}, err
	}
	if err := tx.Commit(); err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}

	updated := rec.Clone()
	updated.Status = nextStatus
	updated.DeliveryAttempts = nextAttempts
	updated.AckState = nextAckState
	ts := input.Now
	updated.AckUpdatedAtMs = &ts
	updated.AckNote = ackNote
	updated.AckDeadlineAtMs = ackDeadline
	updated.AckExpired = false
	updated.AckExpiryAlertSentAt = ackExpiryAlertSent
	return updated, nil
}

func (s *SqliteStore) RevokeMessage(fromSession core.SessionId, messageID core.MessageId, now core.TimestampMs) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	raw, err := scanRawMessageRow(tx.QueryRow(sqlSelectMessageByID, messageID.Int64()))
	if errors.Is(err, sql.ErrNoRows) {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		})
	}
	if err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}
	existing, err := raw.intoRecord()
	if err != nil {
		return core.MessageRecord{}, err
	}
	if existing.FromSession != fromSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: fromSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", fromSession),
		})
	}
	revokedStatus, ok := existing.Status.Revoke(now)
	if !ok {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeMessageNotRevocable,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s cannot be revoked because its state is %q", messageID, existing.Status.State()),
		})
	}

	if _, err := tx.Exec(
		`UPDATE messages
		 SET delivery_state = 'revoked',
		     revoked_at_ms = ?,
		     ack_deadline_at_ms = NULL
		 WHERE id = ? AND delivery_state IN ('queued_for_peer', 'pending')`,
		now.Int64(),
		messageID.Int64(),
	); err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}

	if err := touchSessionActivityTx(tx, fromSession, now); err != nil {
		return core.MessageRecord{}, err
	}
	if err := tx.Commit(); err != nil {
		return core.MessageRecord{}, storage.NewSqliteError(err)
	}

	revoked := existing.Clone()
	revoked.Status = revokedStatus
	revoked.AckDeadlineAtMs = nil
	revoked.AckExpired = false
	return revoked, nil
}

func (s *SqliteStore) MarkOutboundUnreadSurfaced(fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (int, error) {
	if len(messageIDs) == 0 {
		return 0, nil
	}
	unique := make(map[core.MessageId]struct{}, len(messageIDs))
	for _, id := range messageIDs {
		unique[id] = struct{}{}
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	stmt, err := tx.Prepare(
		`UPDATE messages
		 SET unread_surfaced_at_ms = ?
		 WHERE id = ?
		   AND from_session = ?
		   AND delivery_state IN ('queued_for_peer', 'pending')
		   AND unread_surfaced_at_ms IS NULL`,
	)
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	defer func() { _ = stmt.Close() }()

	marked := 0
	for id := range unique {
		res, err := stmt.Exec(now.Int64(), id.Int64(), fromSession.String())
		if err != nil {
			return 0, storage.NewSqliteError(err)
		}
		n, err := res.RowsAffected()
		if err != nil {
			return 0, storage.NewSqliteError(err)
		}
		marked += int(n)
	}
	if err := tx.Commit(); err != nil {
		return 0, storage.NewSqliteError(err)
	}
	return marked, nil
}

func (s *SqliteStore) ClaimResolvedOutboundUnreads(fromSession core.SessionId, now core.TimestampMs) ([]query.ResolvedOutboundSummary, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	var probe int64
	err := s.db.QueryRow(sqlHasPendingUnreadResolutions, fromSession.String()).Scan(&probe)
	if errors.Is(err, sql.ErrNoRows) {
		return []query.ResolvedOutboundSummary{}, nil
	}
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}

	tx, err := s.beginImmediate()
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	rows, err := tx.Query(sqlSelectPendingUnreadResolutions, fromSession.String())
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	resolved := []query.ResolvedOutboundSummary{}
	for rows.Next() {
		var (
			rawID         int64
			rawTo         string
			threadID      sql.NullString
			deliveryState string
			createdAtMs   int64
			deliveredAtMs sql.NullInt64
		)
		if err := rows.Scan(&rawID, &rawTo, &threadID, &deliveryState, &createdAtMs, &deliveredAtMs); err != nil {
			_ = rows.Close()
			return nil, storage.NewSqliteError(err)
		}
		msgID, err := core.NewMessageId(rawID)
		if err != nil {
			_ = rows.Close()
			return nil, storage.NewDomainError(err)
		}
		toSession, err := core.ParseSessionId(rawTo)
		if err != nil {
			_ = rows.Close()
			return nil, storage.NewDomainError(err)
		}
		createdAt, err := core.NewTimestampMs(createdAtMs)
		if err != nil {
			_ = rows.Close()
			return nil, storage.NewDomainError(err)
		}
		st, err := core.ParseDeliveryState(deliveryState)
		if err != nil {
			_ = rows.Close()
			return nil, storage.NewDomainError(err)
		}

		var item query.ResolvedOutboundSummary
		switch st {
		case core.DeliveryStateDelivered:
			if !deliveredAtMs.Valid {
				_ = rows.Close()
				return nil, storage.NewDomainError(&core.DomainError{
					Code:    core.ErrCodeInvalidDeliveryState,
					Message: "delivered without delivered_at",
				})
			}
			deliveredAt, err := core.NewTimestampMs(deliveredAtMs.Int64)
			if err != nil {
				_ = rows.Close()
				return nil, storage.NewDomainError(err)
			}
			waited := core.ElapsedMsSince(deliveredAt, createdAt) / 1_000
			item = query.ResolvedOutboundSummary{
				MessageID:     msgID,
				ToSession:     toSession,
				ThreadID:      nullStringPtr(threadID),
				State:         query.ResolvedOutboundDelivered,
				WaitedSeconds: &waited,
			}
		case core.DeliveryStateRevoked:
			item = query.ResolvedOutboundSummary{
				MessageID:     msgID,
				ToSession:     toSession,
				ThreadID:      nullStringPtr(threadID),
				State:         query.ResolvedOutboundRevoked,
				WaitedSeconds: nil,
			}
		default:
			_ = rows.Close()
			return nil, storage.NewDomainError(&core.DomainError{
				Code:    core.ErrCodeInvalidDeliveryState,
				Message: fmt.Sprintf("invalid resolved delivery state %q", st),
			})
		}
		resolved = append(resolved, item)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return nil, storage.NewSqliteError(err)
	}
	_ = rows.Close()

	if len(resolved) > 0 {
		stmt, err := tx.Prepare(
			`UPDATE messages
			 SET unread_resolved_notified_at_ms = ?
			 WHERE id = ?
			   AND from_session = ?
			   AND unread_surfaced_at_ms IS NOT NULL
			   AND unread_resolved_notified_at_ms IS NULL
			   AND delivery_state IN ('delivered', 'revoked')`,
		)
		if err != nil {
			return nil, storage.NewSqliteError(err)
		}
		for _, item := range resolved {
			if _, err := stmt.Exec(now.Int64(), item.MessageID.Int64(), fromSession.String()); err != nil {
				_ = stmt.Close()
				return nil, storage.NewSqliteError(err)
			}
		}
		_ = stmt.Close()
	}

	if err := tx.Commit(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return resolved, nil
}

func (s *SqliteStore) ClaimDueUnreadAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	if limit <= 0 {
		return []core.MessageRecord{}, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	claimed, err := claimDueAlertsTx(tx, alerts.AlertSweepUnreadTimeout, now, limit)
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return claimed, nil
}

func (s *SqliteStore) ClaimDueAckExpiryAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	if limit <= 0 {
		return []core.MessageRecord{}, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	claimed, err := claimDueAlertsTx(tx, alerts.AlertSweepAckExpiry, now, limit)
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return claimed, nil
}

func (s *SqliteStore) ClaimAndEnqueueDueAlerts(kind alerts.AlertSweepKind, ctx storage.AlertSweepContext) (alerts.AlertSweepOutcome, error) {
	if ctx.Limit <= 0 {
		return alerts.AlertSweepOutcome{}, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return alerts.AlertSweepOutcome{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	claimed, err := claimDueAlertsTx(tx, kind, ctx.Now, ctx.Limit)
	if err != nil {
		return alerts.AlertSweepOutcome{}, err
	}

	outcome := alerts.AlertSweepOutcome{
		ClaimedCount: len(claimed),
		Enqueued:     make([]core.MessageRecord, 0, len(claimed)),
	}
	for _, original := range claimed {
		sender, err := getSessionInQueryRower(tx, original.FromSession)
		if err != nil {
			return alerts.AlertSweepOutcome{}, err
		}
		_, senderHasListener := ctx.ActiveListeners[original.FromSession]
		decision := alerts.DecideUnreadAlert(original, sender, senderHasListener, ctx.Now, ctx.SessionTTLSeconds)
		if !decision.Enqueue {
			outcome.Suppressed = append(outcome.Suppressed, alerts.SuppressedAlert{
				OriginalMessageID: original.ID,
				FromSession:       original.FromSession,
				ToSession:         original.ToSession,
				Reason:            decision.SuppressionReason,
			})
			continue
		}

		recipient, err := getSessionInQueryRower(tx, original.ToSession)
		if err != nil {
			return alerts.AlertSweepOutcome{}, err
		}
		var recipientStatus *core.RecipientStatus
		if !query.IsRemoteRecipientSession(original.ToSession, original.Status.State(), recipient != nil) {
			_, recipientHasListener := ctx.ActiveListeners[original.ToSession]
			st := alerts.ClassifyLiveSessionStatus(recipient, recipientHasListener, ctx.Now, ctx.SessionTTLSeconds)
			recipientStatus = &st
		}

		alertInput, err := kind.BuildInput(original, recipientStatus, ctx.Now)
		if err != nil {
			return alerts.AlertSweepOutcome{}, storage.NewDomainError(err)
		}
		stored, err := insertMessageTx(tx, alertInput)
		if err != nil {
			return alerts.AlertSweepOutcome{}, err
		}
		if kind == alerts.AlertSweepUnreadTimeout {
			if _, err := tx.Exec(
				`UPDATE messages
				 SET unread_surfaced_at_ms = ?
				 WHERE id = ?
				   AND from_session = ?
				   AND delivery_state IN ('queued_for_peer', 'pending')
				   AND unread_surfaced_at_ms IS NULL`,
				ctx.Now.Int64(),
				original.ID.Int64(),
				original.FromSession.String(),
			); err != nil {
				return alerts.AlertSweepOutcome{}, storage.NewSqliteError(err)
			}
		}
		outcome.Enqueued = append(outcome.Enqueued, stored.Message)
	}

	if err := tx.Commit(); err != nil {
		return alerts.AlertSweepOutcome{}, storage.NewSqliteError(err)
	}
	return outcome, nil
}

func claimDueAlertsTx(tx *sql.Tx, kind alerts.AlertSweepKind, now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	var due []core.MessageRecord
	switch kind {
	case alerts.AlertSweepUnreadTimeout:
		rows, err := tx.Query(sqlSelectDueUnreadAlerts, now.Int64(), int64(limit))
		if err != nil {
			return nil, storage.NewSqliteError(err)
		}
		pendingDue, err := scanMessageRows(rows)
		_ = rows.Close()
		if err != nil {
			return nil, err
		}
		qRows, err := tx.Query(sqlSelectDueQueuedUnreadAlerts, now.Int64(), int64(limit))
		if err != nil {
			return nil, storage.NewSqliteError(err)
		}
		queuedDue, err := scanMessageRows(qRows)
		_ = qRows.Close()
		if err != nil {
			return nil, err
		}
		due = append(due, pendingDue...)
		due = append(due, queuedDue...)
		slices.SortFunc(due, func(a, b core.MessageRecord) int {
			if a.UnreadAlertAt.Int64() < b.UnreadAlertAt.Int64() {
				return -1
			}
			if a.UnreadAlertAt.Int64() > b.UnreadAlertAt.Int64() {
				return 1
			}
			if a.ID.Int64() < b.ID.Int64() {
				return -1
			}
			if a.ID.Int64() > b.ID.Int64() {
				return 1
			}
			return 0
		})
		if len(due) > limit {
			due = due[:limit]
		}
	case alerts.AlertSweepAckExpiry:
		rows, err := tx.Query(sqlSelectDueAckExpiryAlerts, now.Int64(), int64(limit))
		if err != nil {
			return nil, storage.NewSqliteError(err)
		}
		ackDue, err := scanMessageRows(rows)
		_ = rows.Close()
		if err != nil {
			return nil, err
		}
		due = ackDue
	default:
		return nil, storage.NewDomainError(&core.DomainError{
			Code:    core.ErrCodeInvalidMessageMetadata,
			Message: fmt.Sprintf("unknown alert sweep kind %q", kind),
		})
	}

	if len(due) == 0 {
		return []core.MessageRecord{}, nil
	}

	var updateSQL string
	if kind == alerts.AlertSweepUnreadTimeout {
		updateSQL = `UPDATE messages
			 SET unread_alert_sent_at_ms = ?
			 WHERE id = ?
			   AND delivery_state IN ('queued_for_peer', 'pending')
			   AND unread_alert_sent_at_ms IS NULL`
	} else {
		updateSQL = `UPDATE messages
			 SET ack_expiry_alert_sent_at_ms = ?
			 WHERE id = ?
			   AND delivery_state = 'delivered'
			   AND require_ack = 1
			   AND ack_state = 'started'
			   AND ack_expiry_alert_sent_at_ms IS NULL`
	}
	stmt, err := tx.Prepare(updateSQL)
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = stmt.Close() }()

	claimed := make([]core.MessageRecord, 0, len(due))
	for _, msg := range due {
		if _, err := stmt.Exec(now.Int64(), msg.ID.Int64()); err != nil {
			return nil, storage.NewSqliteError(err)
		}
		updated := msg.Clone()
		ts := now
		if kind == alerts.AlertSweepUnreadTimeout {
			updated.UnreadAlertSentAt = &ts
		} else {
			updated.AckExpiryAlertSentAt = &ts
		}
		claimed = append(claimed, updated)
	}
	return claimed, nil
}

func scanMessageRows(rows *sql.Rows) ([]core.MessageRecord, error) {
	out := []core.MessageRecord{}
	for rows.Next() {
		raw, err := scanRawMessageRow(rows)
		if err != nil {
			return nil, storage.NewSqliteError(err)
		}
		rec, err := raw.intoRecord()
		if err != nil {
			return nil, err
		}
		out = append(out, rec)
	}
	if err := rows.Err(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return out, nil
}

func decodeNullTimestamp(ns sql.NullInt64) (*core.TimestampMs, error) {
	if !ns.Valid {
		return nil, nil
	}
	ts, err := core.NewTimestampMs(ns.Int64)
	if err != nil {
		return nil, storage.NewDomainError(err)
	}
	return &ts, nil
}

func timestampPtrArg(p *core.TimestampMs) any {
	if p == nil {
		return nil
	}
	return p.Int64()
}

func uint64PtrArg(p *uint64) any {
	if p == nil {
		return nil
	}
	if *p > math.MaxInt64 {
		return int64(math.MaxInt64)
	}
	return int64(*p)
}

func idemKeyArg(k *core.IdempotencyKey) any {
	if k == nil {
		return nil
	}
	return k.String()
}
