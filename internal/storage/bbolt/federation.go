package bbolt

import (
	"fmt"
	"slices"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func (s *BboltStore) RecordFederatedOutbound(input storage.RecordFederatedOutboundInput) (storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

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

	if input.IdempotencyKey != nil {
		for _, existing := range sortedStateMessages(s.state) {
			if existing.FromSession == input.FromSession &&
				existing.IdempotencyKey != nil &&
				*existing.IdempotencyKey == *input.IdempotencyKey {
				if existing.MatchesIdempotentSend(input.ToSession, body, threadID, input.RequireAck, ackTimeout) {
					next := s.state.Clone()
					clearSessionExited(&next, input.FromSession, input.Now)
					var delta txDelta
					if rec, ok := next.Sessions[input.FromSession]; ok {
						_, protected := next.ProtectedSessions[input.FromSession]
						delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
					}
					if err := s.commitDeltaLocked(delta); err != nil {
						return storage.StoredMessage{}, err
					}
					s.state = next
					return storage.StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
				}
				return storage.StoredMessage{}, storage.NewDomainError(&core.DomainError{
					Code:      core.ErrCodeIdempotencyConflict,
					MessageID: existing.ID,
					Message:   fmt.Sprintf("idempotency_key %q was already used for message %s with a different recipient, thread, or body", *input.IdempotencyKey, existing.ID),
				})
			}
		}
	}

	if existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID); found {
		return storage.StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	next := s.state.Clone()
	nextIDVal := max(next.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}

	originNode := input.OriginNode
	envelopeID := input.EnvelopeID
	var idemCopy *core.IdempotencyKey
	if input.IdempotencyKey != nil {
		k := *input.IdempotencyKey
		idemCopy = &k
	}
	var unreadAlertCopy *core.TimestampMs
	if input.UnreadAlertAt != nil {
		t := *input.UnreadAlertAt
		unreadAlertCopy = &t
	}

	msg := core.MessageRecord{
		ID:                id,
		FromSession:       input.FromSession,
		ToSession:         input.ToSession,
		ThreadID:          threadID,
		IdempotencyKey:    idemCopy,
		Body:              body.String(),
		Metadata:          cloneStringMap(input.Metadata),
		Status:            core.QueuedForPeerStatus(),
		CreatedAt:         input.Now,
		AckState:          core.AckStateUnacked,
		RequireAck:        input.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		UnreadAlertAt:     unreadAlertCopy,
		OriginNode:        &originNode,
		EnvelopeID:        &envelopeID,
	}
	next.Messages[id] = msg.Clone()
	next.NextMessageID = id.Int64() + 1
	clearSessionExited(&next, input.FromSession, input.Now)

	nextID := next.NextMessageID
	delta := txDelta{
		putMessages:   []core.MessageRecord{msg},
		nextMessageID: &nextID,
	}
	if rec, ok := next.Sessions[input.FromSession]; ok {
		_, protected := next.ProtectedSessions[input.FromSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return storage.StoredMessage{}, err
	}
	s.state = next
	return storage.StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (s *BboltStore) PromoteFederatedOutboundToPending(originNode core.NodeId, envelopeID core.EnvelopeId) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, found := findMessageByOriginEnvelope(s.state, originNode, envelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if !existing.Status.IsQueuedForPeer() {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	nextStatus, ok := existing.Status.ConfirmPeerIngest()
	if !ok {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = nextStatus
	updated.AckDeadlineAtMs = nil
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{Status: storage.FederatedStateApplied, Message: &updated}, nil
}

func (s *BboltStore) IngestFederatedMessage(input storage.IngestFederatedMessageInput) (storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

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

	if existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID); found {
		return storage.StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	if _, ok := s.state.Sessions[input.ToSession]; !ok {
		return storage.StoredMessage{}, storage.NewDomainError(&core.DomainError{
			Code:    core.ErrCodeUnknownTargetSession,
			Message: fmt.Sprintf("target session %q is not registered; call `list_sessions` to see active peers", input.ToSession),
		})
	}

	next := s.state.Clone()
	nextIDVal := max(next.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}

	originNode := input.OriginNode
	envelopeID := input.EnvelopeID
	var originMsgID *core.MessageId
	if input.OriginMessageID != nil {
		m := *input.OriginMessageID
		originMsgID = &m
	}

	msg := core.MessageRecord{
		ID:                id,
		FromSession:       input.FromSession,
		ToSession:         input.ToSession,
		ThreadID:          threadID,
		Body:              body.String(),
		Metadata:          cloneStringMap(input.Metadata),
		Status:            core.PendingStatus(),
		CreatedAt:         input.Now,
		AckState:          core.AckStateUnacked,
		RequireAck:        input.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		OriginNode:        &originNode,
		OriginMessageID:   originMsgID,
		EnvelopeID:        &envelopeID,
	}
	next.Messages[id] = msg.Clone()
	next.NextMessageID = id.Int64() + 1

	nextID := next.NextMessageID
	if err := s.commitDeltaLocked(txDelta{
		putMessages:   []core.MessageRecord{msg},
		nextMessageID: &nextID,
	}); err != nil {
		return storage.StoredMessage{}, err
	}
	s.state = next
	return storage.StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (s *BboltStore) ApplyFederatedDeliveryReceipt(input storage.ApplyFederatedDeliveryReceiptInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := storage.ValidateFederatedRemoteNodeRequired(input.RemoteNode); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if err := storage.ValidateFederatedRemoteNode(existing, input.RemoteNode); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	if existing.Status.IsDelivered() {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = core.DeliveredStatus(input.DeliveredAt)
	if updated.DeliveryAttempts < 1 {
		updated.DeliveryAttempts = 1
	}
	updated.AckDeadlineAtMs = core.NextAckDeadlineOnAck(
		core.DeliveryStateDelivered,
		updated.RequireAck,
		updated.AckTimeoutSeconds,
		updated.AckState,
		input.DeliveredAt,
	)
	updated.AckExpired = false
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{Status: storage.FederatedStateApplied, Message: &updated}, nil
}

func (s *BboltStore) ApplyFederatedAck(input storage.ApplyFederatedAckInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := storage.ValidateFederatedRemoteNodeRequired(input.RemoteNode); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if err := storage.ValidateFederatedRemoteNode(existing, input.RemoteNode); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	ackNote, err := core.ValidateAckNote(input.AckNote)
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewDomainError(err)
	}
	prevAckState := existing.AckState

	deliveredStatus := existing.Status
	attempts := existing.DeliveryAttempts
	advancedDelivery := false
	if !existing.Status.IsDelivered() {
		at := input.UpdatedAt
		if input.DeliveredAt != nil {
			at = *input.DeliveredAt
		}
		deliveredStatus = core.DeliveredStatus(at)
		if attempts < 1 {
			attempts = 1
		}
		advancedDelivery = true
	}

	nextAckState, err := core.ValidateAckTransition(deliveredStatus.State(), existing.AckState, input.AckStatus, existing.ID)
	if err != nil {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}

	if !advancedDelivery && existing.AckState == nextAckState {
		staleTimestamp := existing.AckUpdatedAtMs != nil && input.UpdatedAt.Int64() < existing.AckUpdatedAtMs.Int64()
		exactDuplicate := existing.AckUpdatedAtMs != nil &&
			existing.AckUpdatedAtMs.Int64() == input.UpdatedAt.Int64() &&
			stringPtrEqual(existing.AckNote, ackNote)
		if staleTimestamp || exactDuplicate {
			cp := existing.Clone()
			return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
		}
	}

	ackDeadline := core.NextAckDeadlineOnAck(
		deliveredStatus.State(),
		existing.RequireAck,
		existing.AckTimeoutSeconds,
		nextAckState,
		input.UpdatedAt,
	)
	updated := existing.Clone()
	updated.Status = deliveredStatus
	updated.DeliveryAttempts = attempts
	updated.AckState = nextAckState
	ts := input.UpdatedAt
	updated.AckUpdatedAtMs = &ts
	updated.AckNote = ackNote
	updated.AckDeadlineAtMs = ackDeadline
	updated.AckExpired = false
	if !nextAckState.IsTerminal() {
		updated.AckExpiryAlertSentAt = nil
	}

	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{
		Status:           storage.FederatedStateApplied,
		Message:          &updated,
		PreviousAckState: prevAckState,
	}, nil
}

func (s *BboltStore) ApplyFederatedRevoke(input storage.ApplyFederatedRevokeInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if existing.Status.IsRevoked() || existing.Status.IsDelivered() {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	revokedStatus, ok := existing.Status.Revoke(input.RevokedAt)
	if !ok {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = revokedStatus
	updated.AckDeadlineAtMs = nil
	updated.AckExpired = false
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{Status: storage.FederatedStateApplied, Message: &updated}, nil
}

func sortedStateMessages(state core.BrokerState) []core.MessageRecord {
	out := make([]core.MessageRecord, 0, len(state.Messages))
	for _, msg := range state.Messages {
		out = append(out, msg)
	}
	slices.SortFunc(out, func(a, b core.MessageRecord) int {
		if a.ID.Int64() < b.ID.Int64() {
			return -1
		}
		if a.ID.Int64() > b.ID.Int64() {
			return 1
		}
		return 0
	})
	return out
}

func findMessageByOriginEnvelope(state core.BrokerState, originNode core.NodeId, envelopeID core.EnvelopeId) (core.MessageRecord, bool) {
	for _, msg := range sortedStateMessages(state) {
		if msg.OriginNode != nil && *msg.OriginNode == originNode &&
			msg.EnvelopeID != nil && *msg.EnvelopeID == envelopeID {
			return msg, true
		}
	}
	return core.MessageRecord{}, false
}

func stringPtrEqual(a, b *string) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}
