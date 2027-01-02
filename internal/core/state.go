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

// PlanRegister validates and resolves input against s without cloning BrokerState.
func (s BrokerState) PlanRegister(input RegisterInput) (RegisterOutcome, error) {
	vendor, err := ParseClientVendor(input.Vendor.String())
	if err != nil {
		return RegisterOutcome{}, err
	}
	workspace, err := ParseWorkspace(input.Workspace)
	if err != nil {
		return RegisterOutcome{}, err
	}
	description := NormalizeOptionalText(input.Description)
	incomingConvID, err := ValidateConversationId(input.ConversationID)
	if err != nil {
		return RegisterOutcome{}, err
	}
	incomingMetadata, err := ValidateSessionMetadata(input.Metadata)
	if err != nil {
		return RegisterOutcome{}, err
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
		return RegisterOutcome{}, err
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
		return RegisterOutcome{}, err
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

	return RegisterOutcome{
		Session:            record,
		SessionSecret:      resolution.SessionSecret,
		Created:            resolution.Created,
		SupersededExisting: resolution.SupersededExisting,
	}, nil
}

// Register registers a new session, refreshes an authorized existing session, takes over
// an active static identity, or reclaims an expired/exited session with no active listener.
func (s BrokerState) Register(input RegisterInput) (BrokerState, RegisterOutcome, error) {
	outcome, err := s.PlanRegister(input)
	if err != nil {
		return BrokerState{}, RegisterOutcome{}, err
	}

	next := s.Clone()
	next.Sessions[outcome.Session.SessionID] = outcome.Session.Clone()
	next.SessionSecrets[outcome.Session.SessionID] = outcome.SessionSecret
	if input.StaticIdentity != nil {
		next.ProtectedSessions[outcome.Session.SessionID] = struct{}{}
	}
	return next, outcome, nil
}

// MarkSessionExited marks an existing session as cleanly exited at exitedAt.
func (s BrokerState) MarkSessionExited(sessionID SessionId, exitedAt TimestampMs) (BrokerState, bool) {
	next := s.Clone()
	rec, ok := next.Sessions[sessionID]
	if !ok {
		return next, false
	}
	ts := exitedAt
	rec.ExitedAt = &ts
	next.Sessions[sessionID] = rec
	return next, true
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

// PlanSendMessageWithIdempotency validates input and plans a message enqueue without
// cloning BrokerState, consulting findExisting (when non-nil and input.IdempotencyKey
// is non-nil) for indexed idempotency deduplication.
func (s BrokerState) PlanSendMessageWithIdempotency(
	input SendMessageInput,
	nextMessageID int64,
	findExisting func(from SessionId, key IdempotencyKey) (MessageRecord, bool),
) (EnqueueOutcome, error) {
	body, err := ParseMessageBody(input.Body)
	if err != nil {
		return EnqueueOutcome{}, err
	}
	if err := ValidateMessageMetadata(input.Metadata); err != nil {
		return EnqueueOutcome{}, err
	}
	threadID := NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return EnqueueOutcome{}, err
	}

	if input.IdempotencyKey != nil {
		lookup := findExisting
		if lookup == nil {
			lookup = s.findByIdempotencyKey
		}
		if existing, found := lookup(input.FromSession, *input.IdempotencyKey); found {
			if existing.MatchesIdempotentSend(input.ToSession, body, threadID, input.RequireAck, ackTimeout) {
				return EnqueueOutcome{
					Message:      existing.Clone(),
					Deduplicated: true,
				}, nil
			}
			return EnqueueOutcome{}, &DomainError{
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

	if _, ok := s.Sessions[input.ToSession]; !ok {
		return EnqueueOutcome{}, newDomainError(
			ErrCodeUnknownTargetSession,
			"target session %q is not registered; call `list_sessions` to see active peers",
			input.ToSession,
		)
	}

	nextIDVal := max(nextMessageID, 1)
	id, err := NewMessageId(nextIDVal)
	if err != nil {
		return EnqueueOutcome{}, err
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

	return EnqueueOutcome{
		Message:      msg,
		Deduplicated: false,
	}, nil
}

// SendMessage enqueues a durable message to a registered target session, or returns the
// original message when (from_session, idempotency_key) was already stored with a matching payload.
func (s BrokerState) SendMessage(input SendMessageInput) (BrokerState, EnqueueOutcome, error) {
	outcome, err := s.PlanSendMessageWithIdempotency(input, s.NextMessageID, nil)
	if err != nil {
		return BrokerState{}, EnqueueOutcome{}, err
	}

	next := s.Clone()
	if !outcome.Deduplicated {
		next.Messages[outcome.Message.ID] = outcome.Message.Clone()
		next.NextMessageID = outcome.Message.ID.Int64() + 1
	}
	touchSessionActivity(next.Sessions, input.FromSession, input.Now)
	return next, outcome, nil
}

// EnqueueBatchOutcome holds the result of SendMessagesBatch.
type EnqueueBatchOutcome struct {
	Messages []EnqueueOutcome
}

// SendMessagesBatch atomically enqueues a batch of messages; if any fails, caller state is unchanged.
func (s BrokerState) SendMessagesBatch(inputs []SendMessageInput) (BrokerState, EnqueueBatchOutcome, error) {
	if len(inputs) == 0 {
		return s.Clone(), EnqueueBatchOutcome{Messages: []EnqueueOutcome{}}, nil
	}
	cur := s.Clone()
	outcomes := make([]EnqueueOutcome, 0, len(inputs))
	for _, input := range inputs {
		out, err := cur.PlanSendMessageWithIdempotency(input, cur.NextMessageID, nil)
		if err != nil {
			return BrokerState{}, EnqueueBatchOutcome{}, err
		}
		if !out.Deduplicated {
			cur.Messages[out.Message.ID] = out.Message.Clone()
			cur.NextMessageID = out.Message.ID.Int64() + 1
		}
		touchSessionActivity(cur.Sessions, input.FromSession, input.Now)
		outcomes = append(outcomes, out)
	}
	return cur, EnqueueBatchOutcome{Messages: outcomes}, nil
}

// DeliverOutcome holds the result of DrainUnread.
type DeliverOutcome struct {
	Delivered []MessageRecord
}

// PlanDrainUnread computes all messages delivered by DrainUnread without cloning BrokerState.
func (s BrokerState) PlanDrainUnread(sessionID SessionId, now TimestampMs, redelivery RedeliveryPolicy) DeliverOutcome {
	candidates := make([]MessageRecord, 0)
	for _, msg := range s.Messages {
		if msg.ToSession != sessionID {
			continue
		}
		if msg.Status.IsPending() || redelivery.ShouldRequeue(msg, now) {
			candidates = append(candidates, msg)
		}
	}
	slices.SortFunc(candidates, compareMessagesByID)

	delivered := make([]MessageRecord, 0, len(candidates))
	for _, msg := range candidates {
		candidate := msg
		if redelivery.ShouldRequeue(msg, now) {
			if requeued, ok := msg.RequeueExpired(); ok {
				candidate = requeued
			}
		}
		if candidate.Status.IsPending() {
			if deliveredMsg, ok := candidate.Deliver(now); ok {
				delivered = append(delivered, deliveredMsg)
			}
		}
	}
	return DeliverOutcome{Delivered: delivered}
}

// DrainUnread atomically re-queues eligible expired unacked require_ack messages (when redelivery
// is enabled) and drains all pending messages for sessionID in FIFO (MessageId ASC) order.
func (s BrokerState) DrainUnread(sessionID SessionId, now TimestampMs, redelivery RedeliveryPolicy) (BrokerState, DeliverOutcome) {
	outcome := s.PlanDrainUnread(sessionID, now, redelivery)
	next := s.Clone()
	for _, msg := range outcome.Delivered {
		next.Messages[msg.ID] = msg.Clone()
	}
	touchSessionActivity(next.Sessions, sessionID, now)
	return next, outcome
}

// ClaimReplyOutcome holds the result of DrainMatchingReply.
type ClaimReplyOutcome struct {
	Reply *MessageRecord
}

// PlanDrainMatchingReply finds and transitions the earliest matching reply without cloning BrokerState.
func (s BrokerState) PlanDrainMatchingReply(
	toSession, fromSession SessionId,
	threadID *string,
	since, now TimestampMs,
	redelivery RedeliveryPolicy,
) ClaimReplyOutcome {
	expectedThread := NormalizeOptionalText(threadID)

	var best MessageRecord
	found := false
	for _, msg := range s.Messages {
		if msg.ToSession != toSession || msg.FromSession != fromSession || msg.CreatedAt.Int64() < since.Int64() {
			continue
		}
		if expectedThread != nil && (msg.ThreadID == nil || *msg.ThreadID != *expectedThread) {
			continue
		}
		if !msg.Status.IsPending() && !redelivery.ShouldRequeue(msg, now) {
			continue
		}
		if !found || msg.ID.Int64() < best.ID.Int64() {
			best = msg
			found = true
		}
	}
	if !found {
		return ClaimReplyOutcome{Reply: nil}
	}

	candidate := best
	if !candidate.Status.IsPending() {
		requeued, ok := candidate.RequeueExpired()
		if !ok {
			return ClaimReplyOutcome{Reply: nil}
		}
		candidate = requeued
	}
	deliveredMsg, ok := candidate.Deliver(now)
	if !ok {
		return ClaimReplyOutcome{Reply: nil}
	}
	replyCopy := deliveredMsg
	return ClaimReplyOutcome{Reply: &replyCopy}
}

// DrainMatchingReply atomically claims the earliest pending (or eligible expired require_ack)
// message addressed to toSession from fromSession created at or after since.
func (s BrokerState) DrainMatchingReply(
	toSession, fromSession SessionId,
	threadID *string,
	since, now TimestampMs,
	redelivery RedeliveryPolicy,
) (BrokerState, ClaimReplyOutcome) {
	outcome := s.PlanDrainMatchingReply(toSession, fromSession, threadID, since, now, redelivery)
	next := s.Clone()
	if outcome.Reply != nil {
		next.Messages[outcome.Reply.ID] = outcome.Reply.Clone()
	}
	touchSessionActivity(next.Sessions, toSession, now)
	return next, outcome
}

// RevokeOutcome holds the result of RevokeMessage.
type RevokeOutcome struct {
	Message MessageRecord
}

// PlanRevokeMessage validates and computes the revoked MessageRecord without cloning BrokerState.
func (s BrokerState) PlanRevokeMessage(fromSession SessionId, messageID MessageId, now TimestampMs) (RevokeOutcome, error) {
	existing, ok := s.Messages[messageID]
	if !ok {
		return RevokeOutcome{}, &DomainError{
			Code:      ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		}
	}
	if existing.FromSession != fromSession {
		return RevokeOutcome{}, unauthorizedSessionError(fromSession)
	}
	status, ok := existing.Status.Revoke(now)
	if !ok {
		return RevokeOutcome{}, &DomainError{
			Code:      ErrCodeMessageNotRevocable,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s cannot be revoked because its state is %q", messageID, existing.Status.State()),
		}
	}

	revoked := existing.Clone()
	revoked.Status = status
	revoked.AckDeadlineAtMs = nil
	revoked.AckExpired = false
	return RevokeOutcome{Message: revoked}, nil
}

// RevokeMessage revokes a pending or queued_for_peer outbound message sent by fromSession.
func (s BrokerState) RevokeMessage(fromSession SessionId, messageID MessageId, now TimestampMs) (BrokerState, RevokeOutcome, error) {
	outcome, err := s.PlanRevokeMessage(fromSession, messageID, now)
	if err != nil {
		return BrokerState{}, RevokeOutcome{}, err
	}

	next := s.Clone()
	next.Messages[messageID] = outcome.Message.Clone()
	touchSessionActivity(next.Sessions, fromSession, now)
	return next, outcome, nil
}

// AckOutcome holds the result of AckMessage.
type AckOutcome struct {
	Message MessageRecord
}

// PlanAckMessage validates and computes the acknowledged MessageRecord without cloning BrokerState.
func (s BrokerState) PlanAckMessage(input AckMessageInput) (AckOutcome, error) {
	ackNote, err := ValidateAckNote(input.Note)
	if err != nil {
		return AckOutcome{}, err
	}
	existing, ok := s.Messages[input.MessageID]
	if !ok {
		return AckOutcome{}, &DomainError{
			Code:      ErrCodeUnknownMessage,
			MessageID: input.MessageID,
			Message:   fmt.Sprintf("message %s was not found", input.MessageID),
		}
	}
	if existing.ToSession != input.CallerSession {
		return AckOutcome{}, &DomainError{
			Code:      ErrCodeUnauthorizedAck,
			MessageID: input.MessageID,
			SessionID: input.CallerSession,
			Message:   fmt.Sprintf("session %q is not the recipient of message %s and cannot acknowledge it", input.CallerSession, input.MessageID),
		}
	}
	nextAckState, err := ValidateAckTransition(existing.Status.State(), existing.AckState, input.Status, input.MessageID)
	if err != nil {
		return AckOutcome{}, err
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
	return AckOutcome{Message: updated}, nil
}

// AckMessage transitions a message's recipient acknowledgment status (accepted, started, finished, failed).
// If the message is still Pending, atomically promotes it to Delivered{at: now} and increments DeliveryAttempts.
func (s BrokerState) AckMessage(input AckMessageInput) (BrokerState, AckOutcome, error) {
	outcome, err := s.PlanAckMessage(input)
	if err != nil {
		return BrokerState{}, AckOutcome{}, err
	}

	next := s.Clone()
	next.Messages[input.MessageID] = outcome.Message.Clone()
	touchSessionActivity(next.Sessions, input.CallerSession, input.Now)
	return next, outcome, nil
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

func (s BrokerState) findByIdempotencyKey(from SessionId, key IdempotencyKey) (MessageRecord, bool) {
	var best MessageRecord
	found := false
	for _, msg := range s.Messages {
		if msg.FromSession == from && msg.IdempotencyKey != nil && *msg.IdempotencyKey == key {
			if !found || msg.ID.Int64() < best.ID.Int64() {
				best = msg
				found = true
			}
		}
	}
	return best, found
}

func (s BrokerState) sortedMessages() []MessageRecord {
	out := make([]MessageRecord, 0, len(s.Messages))
	for _, msg := range s.Messages {
		out = append(out, msg)
	}
	slices.SortFunc(out, compareMessagesByID)
	return out
}

func compareMessagesByID(a, b MessageRecord) int {
	if a.ID.Int64() < b.ID.Int64() {
		return -1
	}
	if a.ID.Int64() > b.ID.Int64() {
		return 1
	}
	return 0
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
