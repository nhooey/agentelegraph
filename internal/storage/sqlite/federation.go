package sqlite

import (
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func (s *SqliteStore) RecordFederatedOutbound(input storage.RecordFederatedOutboundInput) (storage.StoredMessage, error) {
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

	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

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
				if err := tx.Commit(); err != nil {
					return storage.StoredMessage{}, storage.NewSqliteError(err)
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

	raw, err := scanRawMessageRow(tx.QueryRow(
		sqlSelectMessageByOriginEnvelope,
		input.OriginNode.String(),
		input.EnvelopeID.String(),
	))
	if err == nil {
		existing, err := raw.intoRecord()
		if err != nil {
			return storage.StoredMessage{}, err
		}
		if err := tx.Commit(); err != nil {
			return storage.StoredMessage{}, storage.NewSqliteError(err)
		}
		return storage.StoredMessage{Message: existing, Deduplicated: true}, nil
	} else if !errors.Is(err, sql.ErrNoRows) {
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
			unread_alert_sent_at_ms,
			origin_node,
			origin_message_id,
			envelope_id
		 ) VALUES (?, ?, ?, ?, ?, ?, 'queued_for_peer', ?, NULL, ?, ?, NULL, 0, ?, NULL, ?, NULL, ?)`,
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
		input.OriginNode.String(),
		input.EnvelopeID.String(),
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
	if err := tx.Commit(); err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}

	originNode := input.OriginNode
	envelopeID := input.EnvelopeID
	return storage.StoredMessage{
		Message: core.MessageRecord{
			ID:                msgID,
			FromSession:       input.FromSession,
			ToSession:         input.ToSession,
			ThreadID:          threadID,
			IdempotencyKey:    input.IdempotencyKey,
			Body:              body.String(),
			Metadata:          metadata,
			Status:            core.QueuedForPeerStatus(),
			CreatedAt:         input.Now,
			AckState:          core.AckStateUnacked,
			RequireAck:        input.RequireAck,
			AckTimeoutSeconds: ackTimeout,
			UnreadAlertAt:     input.UnreadAlertAt,
			OriginNode:        &originNode,
			EnvelopeID:        &envelopeID,
		},
		Deduplicated: false,
	}, nil
}

func (s *SqliteStore) PromoteFederatedOutboundToPending(originNode core.NodeId, envelopeID core.EnvelopeId) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	raw, err := scanRawMessageRow(tx.QueryRow(
		sqlSelectMessageByOriginEnvelope,
		originNode.String(),
		envelopeID.String(),
	))
	if errors.Is(err, sql.ErrNoRows) {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	existing, err := raw.intoRecord()
	if err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	if !existing.Status.IsQueuedForPeer() {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{
			Status:  storage.FederatedStateAlreadyApplied,
			Message: &existing,
		}, nil
	}

	if _, err := tx.Exec(
		`UPDATE messages
		 SET delivery_state = 'pending',
		     ack_deadline_at_ms = NULL
		 WHERE id = ? AND delivery_state = 'queued_for_peer'`,
		existing.ID.Int64(),
	); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	if err := tx.Commit(); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	updated := existing.Clone()
	updated.Status = core.PendingStatus()
	updated.AckDeadlineAtMs = nil
	return storage.FederatedStateOutcome{
		Status:  storage.FederatedStateApplied,
		Message: &updated,
	}, nil
}

func (s *SqliteStore) IngestFederatedMessage(input storage.IngestFederatedMessageInput) (storage.StoredMessage, error) {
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

	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	raw, err := scanRawMessageRow(tx.QueryRow(
		sqlSelectMessageByOriginEnvelope,
		input.OriginNode.String(),
		input.EnvelopeID.String(),
	))
	if err == nil {
		existing, err := raw.intoRecord()
		if err != nil {
			return storage.StoredMessage{}, err
		}
		if err := tx.Commit(); err != nil {
			return storage.StoredMessage{}, storage.NewSqliteError(err)
		}
		return storage.StoredMessage{Message: existing, Deduplicated: true}, nil
	} else if !errors.Is(err, sql.ErrNoRows) {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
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

	var originMsgArg any
	if input.OriginMessageID != nil {
		originMsgArg = input.OriginMessageID.Int64()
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
			unread_alert_sent_at_ms,
			origin_node,
			origin_message_id,
			envelope_id
		 ) VALUES (?, ?, ?, NULL, ?, ?, 'pending', ?, NULL, ?, ?, NULL, 0, NULL, NULL, ?, ?, ?)`,
		input.FromSession.String(),
		input.ToSession.String(),
		strPtrArg(threadID),
		body.String(),
		string(metadataBytes),
		input.Now.Int64(),
		boolToInt64(input.RequireAck),
		uint64PtrArg(ackTimeout),
		input.OriginNode.String(),
		originMsgArg,
		input.EnvelopeID.String(),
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
	if err := tx.Commit(); err != nil {
		return storage.StoredMessage{}, storage.NewSqliteError(err)
	}

	originNode := input.OriginNode
	envelopeID := input.EnvelopeID
	return storage.StoredMessage{
		Message: core.MessageRecord{
			ID:                msgID,
			FromSession:       input.FromSession,
			ToSession:         input.ToSession,
			ThreadID:          threadID,
			Body:              body.String(),
			Metadata:          metadata,
			Status:            core.PendingStatus(),
			CreatedAt:         input.Now,
			AckState:          core.AckStateUnacked,
			RequireAck:        input.RequireAck,
			AckTimeoutSeconds: ackTimeout,
			OriginNode:        &originNode,
			OriginMessageID:   input.OriginMessageID,
			EnvelopeID:        &envelopeID,
		},
		Deduplicated: false,
	}, nil
}

func (s *SqliteStore) ApplyFederatedDeliveryReceipt(input storage.ApplyFederatedDeliveryReceiptInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	raw, err := scanRawMessageRow(tx.QueryRow(
		sqlSelectMessageByOriginEnvelope,
		input.OriginNode.String(),
		input.EnvelopeID.String(),
	))
	if errors.Is(err, sql.ErrNoRows) {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	existing, err := raw.intoRecord()
	if err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	if existing.Status.IsDelivered() {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{
			Status:  storage.FederatedStateAlreadyApplied,
			Message: &existing,
		}, nil
	}

	ackDeadline := core.NextAckDeadlineOnAck(
		core.DeliveryStateDelivered,
		existing.RequireAck,
		existing.AckTimeoutSeconds,
		existing.AckState,
		input.DeliveredAt,
	)
	attempts := max(existing.DeliveryAttempts, 1)

	if _, err := tx.Exec(
		`UPDATE messages
		 SET delivery_state = 'delivered',
		     delivered_at_ms = ?,
		     revoked_at_ms = NULL,
		     ack_deadline_at_ms = ?,
		     delivery_attempts = ?
		 WHERE id = ?`,
		input.DeliveredAt.Int64(),
		timestampPtrArg(ackDeadline),
		int64(attempts),
		existing.ID.Int64(),
	); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	if err := tx.Commit(); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	updated := existing.Clone()
	updated.Status = core.DeliveredStatus(input.DeliveredAt)
	updated.DeliveryAttempts = attempts
	updated.AckDeadlineAtMs = ackDeadline
	updated.AckExpired = false
	return storage.FederatedStateOutcome{
		Status:  storage.FederatedStateApplied,
		Message: &updated,
	}, nil
}

func (s *SqliteStore) ApplyFederatedAck(input storage.ApplyFederatedAckInput) (storage.FederatedStateOutcome, error) {
	ackNote, err := core.ValidateAckNote(input.AckNote)
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewDomainError(err)
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	raw, err := scanRawMessageRow(tx.QueryRow(
		sqlSelectMessageByOriginEnvelope,
		input.OriginNode.String(),
		input.EnvelopeID.String(),
	))
	if errors.Is(err, sql.ErrNoRows) {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	existing, err := raw.intoRecord()
	if err != nil {
		return storage.FederatedStateOutcome{}, err
	}

	deliveredStatus := existing.Status
	attempts := existing.DeliveryAttempts
	advancedDelivery := false
	if !existing.Status.IsDelivered() {
		at := input.UpdatedAt
		if input.DeliveredAt != nil {
			at = *input.DeliveredAt
		}
		deliveredStatus = core.DeliveredStatus(at)
		attempts = max(attempts, 1)
		advancedDelivery = true
	}

	nextAckState, err := core.ValidateAckTransition(deliveredStatus.State(), existing.AckState, input.AckStatus, existing.ID)
	if err != nil {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{
			Status:  storage.FederatedStateAlreadyApplied,
			Message: &existing,
		}, nil
	}

	if !advancedDelivery && existing.AckState == nextAckState {
		staleTimestamp := existing.AckUpdatedAtMs != nil && input.UpdatedAt.Int64() < existing.AckUpdatedAtMs.Int64()
		exactDuplicate := existing.AckUpdatedAtMs != nil &&
			existing.AckUpdatedAtMs.Int64() == input.UpdatedAt.Int64() &&
			nullStrPtrEqual(existing.AckNote, ackNote)
		if staleTimestamp || exactDuplicate {
			if err := tx.Commit(); err != nil {
				return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
			}
			return storage.FederatedStateOutcome{
				Status:  storage.FederatedStateAlreadyApplied,
				Message: &existing,
			}, nil
		}
	}

	ackDeadline := core.NextAckDeadlineOnAck(
		deliveredStatus.State(),
		existing.RequireAck,
		existing.AckTimeoutSeconds,
		nextAckState,
		input.UpdatedAt,
	)
	ackExpiryAlertSent := existing.AckExpiryAlertSentAt
	if !nextAckState.IsTerminal() {
		ackExpiryAlertSent = nil
	}

	if _, err := tx.Exec(
		`UPDATE messages
		 SET delivery_state = 'delivered',
		     delivered_at_ms = ?,
		     revoked_at_ms = NULL,
		     delivery_attempts = ?,
		     ack_state = ?,
		     ack_updated_at_ms = ?,
		     ack_note = ?,
		     ack_deadline_at_ms = ?,
		     ack_expiry_alert_sent_at_ms = ?
		 WHERE id = ?`,
		timestampPtrArg(deliveredStatus.DeliveredAt()),
		int64(attempts),
		string(nextAckState),
		input.UpdatedAt.Int64(),
		strPtrArg(ackNote),
		timestampPtrArg(ackDeadline),
		timestampPtrArg(ackExpiryAlertSent),
		existing.ID.Int64(),
	); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	if err := tx.Commit(); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	updated := existing.Clone()
	updated.Status = deliveredStatus
	updated.DeliveryAttempts = attempts
	updated.AckState = nextAckState
	ts := input.UpdatedAt
	updated.AckUpdatedAtMs = &ts
	updated.AckNote = ackNote
	updated.AckDeadlineAtMs = ackDeadline
	updated.AckExpired = false
	updated.AckExpiryAlertSentAt = ackExpiryAlertSent
	return storage.FederatedStateOutcome{
		Status:  storage.FederatedStateApplied,
		Message: &updated,
	}, nil
}

func (s *SqliteStore) ApplyFederatedRevoke(input storage.ApplyFederatedRevokeInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	raw, err := scanRawMessageRow(tx.QueryRow(
		sqlSelectMessageByOriginEnvelope,
		input.OriginNode.String(),
		input.EnvelopeID.String(),
	))
	if errors.Is(err, sql.ErrNoRows) {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	existing, err := raw.intoRecord()
	if err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	if existing.Status.IsRevoked() || existing.Status.IsDelivered() {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{
			Status:  storage.FederatedStateAlreadyApplied,
			Message: &existing,
		}, nil
	}
	revokedStatus, ok := existing.Status.Revoke(input.RevokedAt)
	if !ok {
		if err := tx.Commit(); err != nil {
			return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
		}
		return storage.FederatedStateOutcome{
			Status:  storage.FederatedStateAlreadyApplied,
			Message: &existing,
		}, nil
	}

	if _, err := tx.Exec(
		`UPDATE messages
		 SET delivery_state = 'revoked',
		     revoked_at_ms = ?,
		     ack_deadline_at_ms = NULL
		 WHERE id = ? AND delivery_state IN ('queued_for_peer', 'pending')`,
		input.RevokedAt.Int64(),
		existing.ID.Int64(),
	); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}
	if err := tx.Commit(); err != nil {
		return storage.FederatedStateOutcome{}, storage.NewSqliteError(err)
	}

	updated := existing.Clone()
	updated.Status = revokedStatus
	updated.AckDeadlineAtMs = nil
	updated.AckExpired = false
	return storage.FederatedStateOutcome{
		Status:  storage.FederatedStateApplied,
		Message: &updated,
	}, nil
}

func nullStrPtrEqual(a, b *string) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}
