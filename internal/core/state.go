package core

import (
	"fmt"
	"slices"
)

// BrokerState is an immutable pure in-memory representation of the broker's sessions
// and durable message queue. Every state transition returns a new BrokerState without
// mutating the receiver.
type BrokerState struct {
	Sessions          map[SessionId]SessionRecord
	SessionSecrets    map[SessionId]SessionSecret
	Messages          map[MessageId]MessageRecord
	ProtectedSessions map[SessionId]struct{}
	NextMessageID     int64
}

// NewBrokerState returns an empty initialized BrokerState.
func NewBrokerState() BrokerState {
	return BrokerState{
		Sessions:          map[SessionId]SessionRecord{},
		SessionSecrets:    map[SessionId]SessionSecret{},
		Messages:          map[MessageId]MessageRecord{},
		ProtectedSessions: map[SessionId]struct{}{},
		NextMessageID:     1,
	}
}

// Clone returns a deep copy of BrokerState.
func (s BrokerState) Clone() BrokerState {
	sessions := make(map[SessionId]SessionRecord, len(s.Sessions))
	for k, v := range s.Sessions {
		sessions[k] = v.Clone()
	}
	secrets := make(map[SessionId]SessionSecret, len(s.SessionSecrets))
	for k, v := range s.SessionSecrets {
		secrets[k] = v
	}
	messages := make(map[MessageId]MessageRecord, len(s.Messages))
	for k, v := range s.Messages {
		messages[k] = v.Clone()
	}
	protected := make(map[SessionId]struct{}, len(s.ProtectedSessions))
	for k := range s.ProtectedSessions {
		protected[k] = struct{}{}
	}
	nextID := s.NextMessageID
	if nextID < 1 {
		nextID = 1
	}
	return BrokerState{
		Sessions:          sessions,
		SessionSecrets:    secrets,
		Messages:          messages,
		ProtectedSessions: protected,
		NextMessageID:     nextID,
	}
}

// VerifySessionSecret verifies secret against the stored secret for sessionID in constant time.
func (s BrokerState) VerifySessionSecret(sessionID SessionId, secret SessionSecret) bool {
	stored, ok := s.SessionSecrets[sessionID]
	if !ok {
		return false
	}
	return stored.ConstantTimeEqual(secret)
}

// RegisterOutcome holds the result of Register.
type RegisterOutcome struct {
	Session            SessionRecord
	SessionSecret      SessionSecret
	Created            bool
	SupersededExisting bool
}

// Register registers a new session, refreshes an authorized existing session, takes over
// an active static identity, or reclaims an expired/exited session with no active listener.
func (s BrokerState) Register(input RegisterInput) (BrokerState, RegisterOutcome, []DomainEvent, error) {
	vendor, err := ParseClientVendor(input.Vendor.String())
	if err != nil {
		return BrokerState{}, RegisterOutcome{}, nil, err
	}
	workspace, err := ParseWorkspace(input.Workspace)
	if err != nil {
		return BrokerState{}, RegisterOutcome{}, nil, err
	}
	description := NormalizeOptionalText(input.Description)
	incomingConvID, err := ValidateConversationId(input.ConversationID)
	if err != nil {
		return BrokerState{}, RegisterOutcome{}, nil, err
	}
	incomingMetadata, err := ValidateSessionMetadata(input.Metadata)
	if err != nil {
		return BrokerState{}, RegisterOutcome{}, nil, err
	}

	var existing ExistingSession
	existingRec, found := s.Sessions[input.SessionID]
	if found {
		var secretPtr *SessionSecret
		if sec, hasSec := s.SessionSecrets[input.SessionID]; hasSec {
			secCopy := sec
			secretPtr = &secCopy
		}
		existing = ExistingSession{
			Present:      true,
			RegisteredAt: existingRec.RegisteredAt,
			LastSeenAt:   existingRec.LastSeenAt,
			ExitedAt:     cloneTimestampPtr(existingRec.ExitedAt),
			Secret:       secretPtr,
			SessionEpoch: existingRec.SessionEpoch,
		}
	}

	resolution, err := ResolveRegistration(existing, input)
	if err != nil {
		return BrokerState{}, RegisterOutcome{}, nil, err
	}

	var existingConvID *string
	var existingMeta map[string]string
	if found {
		existingConvID = existingRec.ConversationID
		existingMeta = existingRec.Metadata
	}
	convID, metadata, err := ResolveSessionAttributes(
		resolution.Created,
		existingConvID,
		existingMeta,
		incomingConvID,
		incomingMetadata,
	)
	if err != nil {
		return BrokerState{}, RegisterOutcome{}, nil, err
	}

	mode := input.Mode
	if mode == "" {
		mode = RegisterModeListen
	}
	record := SessionRecord{
		SessionID:             input.SessionID,
		Vendor:                vendor,
		Workspace:             workspace.String(),
		Description:           description,
		ConversationID:        convID,
		Metadata:              metadata,
		SupportsClaudeChannel: input.SupportsClaudeChannel,
		Mode:                  mode,
		RegisteredAt:          resolution.RegisteredAt,
		LastSeenAt:            input.Now,
		ExitedAt:              nil,
		SessionEpoch:          resolution.SessionEpoch,
	}

	next := s.Clone()
	next.Sessions[record.SessionID] = record.Clone()
	next.SessionSecrets[record.SessionID] = resolution.SessionSecret
	if input.StaticIdentity != nil {
		next.ProtectedSessions[record.SessionID] = struct{}{}
	}

	eventKind := EventSessionRegistered
	switch resolution.Decision {
	case RegistrationRefreshExisting:
		eventKind = EventSessionRefreshed
	case RegistrationTakeoverExisting:
		eventKind = EventSessionTakenOver
	case RegistrationReclaimExpired:
		eventKind = EventSessionReclaimed
	}
	events := []DomainEvent{
		{
			Kind:         eventKind,
			Timestamp:    input.Now,
			SessionID:    record.SessionID,
			SessionEpoch: record.SessionEpoch,
			Vendor:       record.Vendor.String(),
			Workspace:    record.Workspace,
			Mode:         record.Mode,
		},
	}

	return next, RegisterOutcome{
		Session:            record,
		SessionSecret:      resolution.SessionSecret,
		Created:            resolution.Created,
		SupersededExisting: resolution.SupersededExisting,
	}, events, nil
}

// MarkSessionExited marks an existing session as cleanly exited at exitedAt.
func (s BrokerState) MarkSessionExited(sessionID SessionId, exitedAt TimestampMs) (BrokerState, bool, []DomainEvent) {
	next := s.Clone()
	rec, ok := next.Sessions[sessionID]
	if !ok {
		return next, false, nil
	}
	ts := exitedAt
	rec.ExitedAt = &ts
	next.Sessions[sessionID] = rec
	events := []DomainEvent{
		{
			Kind:         EventSessionExited,
			Timestamp:    exitedAt,
			SessionID:    sessionID,
			SessionEpoch: rec.SessionEpoch,
		},
	}
	return next, true, events
}

// ListSessions returns active sessions within ttlSeconds ordered deterministically by SessionId.
func (s BrokerState) ListSessions(now TimestampMs, ttlSeconds uint64) []PeerSummary {
	cutoff := now.SaturatingSubSecs(ttlSeconds)
	ids := make([]SessionId, 0, len(s.Sessions))
	for id, session := range s.Sessions {
		if session.ExitedAt == nil && session.LastSeenAt.Int64() >= cutoff.Int64() {
			ids = append(ids, id)
		}
	}
	slices.SortFunc(ids, func(a, b SessionId) int {
		if a.String() < b.String() {
			return -1
		}
		if a.String() > b.String() {
			return 1
		}
		return 0
	})

	summaries := make([]PeerSummary, 0, len(ids))
	for _, id := range ids {
		session := s.Sessions[id]
		unread := 0
		for _, msg := range s.Messages {
			if msg.ToSession == session.SessionID && msg.Status.IsPending() {
				unread++
			}
		}
		summaries = append(summaries, PeerSummary{
			SessionID:             session.SessionID,
			Vendor:                session.Vendor,
			Workspace:             session.Workspace,
			Description:           cloneStringPtr(session.Description),
			ConversationID:        cloneStringPtr(session.ConversationID),
			Metadata:              cloneStringMap(session.Metadata),
			SupportsClaudeChannel: session.SupportsClaudeChannel,
			Mode:                  session.Mode,
			RegisteredAt:          session.RegisteredAt,
			LastSeenAt:            session.LastSeenAt,
			UnreadCount:           unread,
		})
	}
	return summaries
}

// EnqueueOutcome holds the result of SendMessage.
type EnqueueOutcome struct {
	Message      MessageRecord
	Deduplicated bool
}

// SendMessage enqueues a durable message to a registered target session, or returns the
// original message when (from_session, idempotency_key) was already stored with a matching payload.
func (s BrokerState) SendMessage(input SendMessageInput) (BrokerState, EnqueueOutcome, []DomainEvent, error) {
	body, err := ParseMessageBody(input.Body)
	if err != nil {
		return BrokerState{}, EnqueueOutcome{}, nil, err
	}
	if err := ValidateMessageMetadata(input.Metadata); err != nil {
		return BrokerState{}, EnqueueOutcome{}, nil, err
	}
	threadID := NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return BrokerState{}, EnqueueOutcome{}, nil, err
	}

	if input.IdempotencyKey != nil {
		for _, existing := range s.sortedMessages() {
			if existing.FromSession == input.FromSession &&
				existing.IdempotencyKey != nil &&
				*existing.IdempotencyKey == *input.IdempotencyKey {
				if existing.MatchesIdempotentSend(input.ToSession, body, threadID, input.RequireAck, ackTimeout) {
					next := s.Clone()
					touchSessionActivity(next.Sessions, input.FromSession, input.Now)
					return next, EnqueueOutcome{
						Message:      existing.Clone(),
						Deduplicated: true,
					}, nil, nil
				}
				return BrokerState{}, EnqueueOutcome{}, nil, &DomainError{
					Code:      ErrCodeIdempotencyConflict,
					MessageID: existing.ID,
					Message: fmt.Sprintf(
						"idempotency_key %q was already used for message %s with a different recipient, thread, or body",
						*input.IdempotencyKey,
						existing.ID,
					),
				}
			}
		}
	}

	if _, ok := s.Sessions[input.ToSession]; !ok {
		return BrokerState{}, EnqueueOutcome{}, nil, newDomainError(
			ErrCodeUnknownTargetSession,
			"target session %q is not registered; call `list_sessions` to see active peers",
			input.ToSession,
		)
	}

	nextIDVal := s.NextMessageID
	if nextIDVal < 1 {
		nextIDVal = 1
	}
	id, err := NewMessageId(nextIDVal)
	if err != nil {
		return BrokerState{}, EnqueueOutcome{}, nil, err
	}

	var idemCopy *IdempotencyKey
	if input.IdempotencyKey != nil {
		k := *input.IdempotencyKey
		idemCopy = &k
	}

	msg := MessageRecord{
		ID:                id,
		FromSession:       input.FromSession,
		ToSession:         input.ToSession,
		ThreadID:          threadID,
		IdempotencyKey:    idemCopy,
		Body:              body.String(),
		Metadata:          cloneStringMap(input.Metadata),
		Status:            PendingStatus(),
		CreatedAt:         input.Now,
		AckState:          AckStateUnacked,
		RequireAck:        input.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		UnreadAlertAt:     cloneTimestampPtr(input.UnreadAlertAt),
	}

	next := s.Clone()
	next.Messages[id] = msg.Clone()
	next.NextMessageID = id.Int64() + 1
	touchSessionActivity(next.Sessions, msg.FromSession, input.Now)

	msgID := id
	events := []DomainEvent{
		{
			Kind:          EventMessageSent,
			Timestamp:     input.Now,
			FromSession:   msg.FromSession,
			ToSession:     msg.ToSession,
			MessageID:     &msgID,
			ThreadID:      cloneStringPtr(msg.ThreadID),
			DeliveryState: DeliveryStatePending,
			AckState:      AckStateUnacked,
		},
	}

	return next, EnqueueOutcome{
		Message:      msg,
		Deduplicated: false,
	}, events, nil
}

// EnqueueBatchOutcome holds the result of SendMessagesBatch.
type EnqueueBatchOutcome struct {
	Messages []EnqueueOutcome
}

// SendMessagesBatch atomically enqueues a batch of messages; if any fails, caller state is unchanged.
func (s BrokerState) SendMessagesBatch(inputs []SendMessageInput) (BrokerState, EnqueueBatchOutcome, []DomainEvent, error) {
	if len(inputs) == 0 {
		return s.Clone(), EnqueueBatchOutcome{Messages: []EnqueueOutcome{}}, nil, nil
	}
	cur := s.Clone()
	outcomes := make([]EnqueueOutcome, 0, len(inputs))
	var allEvents []DomainEvent
	for _, input := range inputs {
		next, out, evs, err := cur.SendMessage(input)
		if err != nil {
			return BrokerState{}, EnqueueBatchOutcome{}, nil, err
		}
		cur = next
		outcomes = append(outcomes, out)
		allEvents = append(allEvents, evs...)
	}
	return cur, EnqueueBatchOutcome{Messages: outcomes}, allEvents, nil
}

// DeliverOutcome holds the result of DrainUnread.
type DeliverOutcome struct {
	Delivered []MessageRecord
}

// DrainUnread atomically re-queues eligible expired unacked require_ack messages (when redelivery
// is enabled) and drains all pending messages for sessionID in FIFO (MessageId ASC) order.
func (s BrokerState) DrainUnread(sessionID SessionId, now TimestampMs, redelivery RedeliveryPolicy) (BrokerState, DeliverOutcome, []DomainEvent) {
	next := s.Clone()
	delivered := []MessageRecord{}
	var events []DomainEvent

	for _, msg := range s.sortedMessages() {
		if msg.ToSession != sessionID {
			continue
		}
		candidate := msg
		if redelivery.ShouldRequeue(msg, now) {
			if requeued, ok := msg.RequeueExpired(); ok {
				candidate = requeued
				msgID := candidate.ID
				events = append(events, DomainEvent{
					Kind:            EventMessageRequeued,
					Timestamp:       now,
					FromSession:     candidate.FromSession,
					ToSession:       candidate.ToSession,
					MessageID:       &msgID,
					ThreadID:        cloneStringPtr(candidate.ThreadID),
					DeliveryState:   DeliveryStatePending,
					AckState:        candidate.AckState,
					DeliveryAttempt: candidate.DeliveryAttempts,
				})
			}
		}
		if candidate.Status.IsPending() {
			if deliveredMsg, ok := candidate.Deliver(now); ok {
				next.Messages[deliveredMsg.ID] = deliveredMsg.Clone()
				delivered = append(delivered, deliveredMsg)
				msgID := deliveredMsg.ID
				events = append(events, DomainEvent{
					Kind:            EventMessageDelivered,
					Timestamp:       now,
					FromSession:     deliveredMsg.FromSession,
					ToSession:       deliveredMsg.ToSession,
					MessageID:       &msgID,
					ThreadID:        cloneStringPtr(deliveredMsg.ThreadID),
					DeliveryState:   DeliveryStateDelivered,
					AckState:        deliveredMsg.AckState,
					DeliveryAttempt: deliveredMsg.DeliveryAttempts,
				})
			}
		} else if candidate.ID == msg.ID {
			next.Messages[candidate.ID] = candidate.Clone()
		}
	}

	touchSessionActivity(next.Sessions, sessionID, now)
	return next, DeliverOutcome{Delivered: delivered}, events
}

// ClaimReplyOutcome holds the result of DrainMatchingReply.
type ClaimReplyOutcome struct {
	Reply *MessageRecord
}

// DrainMatchingReply atomically claims the earliest pending (or eligible expired require_ack)
// message addressed to toSession from fromSession created at or after since.
func (s BrokerState) DrainMatchingReply(
	toSession, fromSession SessionId,
	threadID *string,
	since, now TimestampMs,
	redelivery RedeliveryPolicy,
) (BrokerState, ClaimReplyOutcome, []DomainEvent) {
	expectedThread := NormalizeOptionalText(threadID)
	next := s.Clone()
	var events []DomainEvent

	for _, msg := range s.sortedMessages() {
		if msg.ToSession != toSession || msg.FromSession != fromSession || msg.CreatedAt.Int64() < since.Int64() {
			continue
		}
		if expectedThread != nil && (msg.ThreadID == nil || *msg.ThreadID != *expectedThread) {
			continue
		}
		if !msg.Status.IsPending() && !redelivery.ShouldRequeue(msg, now) {
			continue
		}
		candidate := msg
		if !candidate.Status.IsPending() {
			requeued, ok := candidate.RequeueExpired()
			if !ok {
				continue
			}
			candidate = requeued
			msgID := candidate.ID
			events = append(events, DomainEvent{
				Kind:            EventMessageRequeued,
				Timestamp:       now,
				FromSession:     candidate.FromSession,
				ToSession:       candidate.ToSession,
				MessageID:       &msgID,
				ThreadID:        cloneStringPtr(candidate.ThreadID),
				DeliveryState:   DeliveryStatePending,
				AckState:        candidate.AckState,
				DeliveryAttempt: candidate.DeliveryAttempts,
			})
		}
		deliveredMsg, ok := candidate.Deliver(now)
		if !ok {
			continue
		}
		next.Messages[deliveredMsg.ID] = deliveredMsg.Clone()
		touchSessionActivity(next.Sessions, toSession, now)
		msgID := deliveredMsg.ID
		events = append(events, DomainEvent{
			Kind:            EventMessageDelivered,
			Timestamp:       now,
			FromSession:     deliveredMsg.FromSession,
			ToSession:       deliveredMsg.ToSession,
			MessageID:       &msgID,
			ThreadID:        cloneStringPtr(deliveredMsg.ThreadID),
			DeliveryState:   DeliveryStateDelivered,
			AckState:        deliveredMsg.AckState,
			DeliveryAttempt: deliveredMsg.DeliveryAttempts,
		})
		replyCopy := deliveredMsg
		return next, ClaimReplyOutcome{Reply: &replyCopy}, events
	}

	touchSessionActivity(next.Sessions, toSession, now)
	return next, ClaimReplyOutcome{Reply: nil}, nil
}

// RevokeOutcome holds the result of RevokeMessage.
type RevokeOutcome struct {
	Message MessageRecord
}

// RevokeMessage revokes a pending or queued_for_peer outbound message sent by fromSession.
func (s BrokerState) RevokeMessage(fromSession SessionId, messageID MessageId, now TimestampMs) (BrokerState, RevokeOutcome, []DomainEvent, error) {
	existing, ok := s.Messages[messageID]
	if !ok {
		return BrokerState{}, RevokeOutcome{}, nil, &DomainError{
			Code:      ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		}
	}
	if existing.FromSession != fromSession {
		return BrokerState{}, RevokeOutcome{}, nil, unauthorizedSessionError(fromSession)
	}
	status, ok := existing.Status.Revoke(now)
	if !ok {
		return BrokerState{}, RevokeOutcome{}, nil, &DomainError{
			Code:      ErrCodeMessageNotRevocable,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s cannot be revoked because its state is %q", messageID, existing.Status.State()),
		}
	}

	revoked := existing.Clone()
	revoked.Status = status
	revoked.AckDeadlineAtMs = nil
	revoked.AckExpired = false

	next := s.Clone()
	next.Messages[messageID] = revoked.Clone()
	touchSessionActivity(next.Sessions, fromSession, now)

	msgID := messageID
	events := []DomainEvent{
		{
			Kind:          EventMessageRevoked,
			Timestamp:     now,
			FromSession:   revoked.FromSession,
			ToSession:     revoked.ToSession,
			MessageID:     &msgID,
			ThreadID:      cloneStringPtr(revoked.ThreadID),
			DeliveryState: DeliveryStateRevoked,
			AckState:      revoked.AckState,
		},
	}

	return next, RevokeOutcome{Message: revoked}, events, nil
}

// AckOutcome holds the result of AckMessage.
type AckOutcome struct {
	Message MessageRecord
}

// AckMessage transitions a message's recipient acknowledgment status (accepted, started, finished, failed).
// If the message is still Pending, atomically promotes it to Delivered{at: now} and increments DeliveryAttempts.
func (s BrokerState) AckMessage(input AckMessageInput) (BrokerState, AckOutcome, []DomainEvent, error) {
	ackNote, err := ValidateAckNote(input.Note)
	if err != nil {
		return BrokerState{}, AckOutcome{}, nil, err
	}
	existing, ok := s.Messages[input.MessageID]
	if !ok {
		return BrokerState{}, AckOutcome{}, nil, &DomainError{
			Code:      ErrCodeUnknownMessage,
			MessageID: input.MessageID,
			Message:   fmt.Sprintf("message %s was not found", input.MessageID),
		}
	}
	if existing.ToSession != input.CallerSession {
		return BrokerState{}, AckOutcome{}, nil, &DomainError{
			Code:      ErrCodeUnauthorizedAck,
			MessageID: input.MessageID,
			SessionID: input.CallerSession,
			Message:   fmt.Sprintf("session %q is not the recipient of message %s and cannot acknowledge it", input.CallerSession, input.MessageID),
		}
	}
	nextAckState, err := ValidateAckTransition(existing.Status.State(), existing.AckState, input.Status, input.MessageID)
	if err != nil {
		return BrokerState{}, AckOutcome{}, nil, err
	}

	nextStatus := existing.Status
	nextAttempts := existing.DeliveryAttempts
	if existing.Status.IsPending() {
		nextStatus = DeliveredStatus(input.Now)
		nextAttempts++
	}
	ackDeadline := NextAckDeadlineOnAck(nextStatus.State(), existing.RequireAck, existing.AckTimeoutSeconds, nextAckState, input.Now)

	updated := existing.Clone()
	updated.Status = nextStatus
	updated.DeliveryAttempts = nextAttempts
	updated.AckState = nextAckState
	ts := input.Now
	updated.AckUpdatedAtMs = &ts
	updated.AckNote = ackNote
	updated.AckDeadlineAtMs = ackDeadline
	updated.AckExpired = false
	if !nextAckState.IsTerminal() {
		updated.AckExpiryAlertSentAt = nil
	}

	next := s.Clone()
	next.Messages[input.MessageID] = updated.Clone()
	touchSessionActivity(next.Sessions, input.CallerSession, input.Now)

	msgID := input.MessageID
	events := []DomainEvent{
		{
			Kind:            EventAckUpdated,
			Timestamp:       input.Now,
			FromSession:     updated.FromSession,
			ToSession:       updated.ToSession,
			MessageID:       &msgID,
			ThreadID:        cloneStringPtr(updated.ThreadID),
			DeliveryState:   updated.Status.State(),
			AckState:        updated.AckState,
			AckNote:         cloneStringPtr(updated.AckNote),
			DeliveryAttempt: updated.DeliveryAttempts,
		},
	}

	return next, AckOutcome{Message: updated}, events, nil
}

// MessageHistory returns non-destructive conversation history scoped to query.CallerSession,
// ordered deterministically by MessageId ASC.
func (s BrokerState) MessageHistory(query MessageHistoryQuery) []MessageRecord {
	normalizedThread := NormalizeOptionalText(query.ThreadID)
	limit := query.EffectiveLimit()
	matched := make([]MessageRecord, 0)
	for _, msg := range s.sortedMessages() {
		if query.SinceID != nil && msg.ID.Int64() <= query.SinceID.Int64() {
			continue
		}
		if query.MatchesScopeAndFilters(msg, normalizedThread) {
			matched = append(matched, msg.Clone())
		}
	}
	if len(matched) <= limit {
		return matched
	}
	if query.SinceID != nil {
		return matched[:limit]
	}
	return matched[len(matched)-limit:]
}

func (s BrokerState) sortedMessages() []MessageRecord {
	out := make([]MessageRecord, 0, len(s.Messages))
	for _, msg := range s.Messages {
		out = append(out, msg)
	}
	slices.SortFunc(out, func(a, b MessageRecord) int {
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

func touchSessionActivity(sessions map[SessionId]SessionRecord, sessionID SessionId, now TimestampMs) {
	rec, ok := sessions[sessionID]
	if !ok {
		return
	}
	if now.Int64() > rec.LastSeenAt.Int64() {
		rec.LastSeenAt = now
		sessions[sessionID] = rec
	}
}
