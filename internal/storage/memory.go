package storage

import (
	"fmt"
	"maps"
	"slices"
	"strings"
	"sync"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// InMemoryStore is a BrokerStore backed directly by pure core.BrokerState for unit and
// differential tests.
type InMemoryStore struct {
	mu          sync.RWMutex
	state       core.BrokerState
	mcpSessions map[string]StoredMcpSession
}

var _ BrokerStore = (*InMemoryStore)(nil)

// NewInMemoryStore returns an initialized empty InMemoryStore.
func NewInMemoryStore() *InMemoryStore {
	return &InMemoryStore{
		state:       core.NewBrokerState(),
		mcpSessions: map[string]StoredMcpSession{},
	}
}

// WithProtectedSessions marks session IDs that PruneExpired must never remove.
func (s *InMemoryStore) WithProtectedSessions(sessions map[core.SessionId]struct{}) *InMemoryStore {
	s.mu.Lock()
	defer s.mu.Unlock()
	next := s.state.Clone()
	for id := range sessions {
		next.ProtectedSessions[id] = struct{}{}
	}
	s.state = next
	return s
}

// State returns a deep clone of the underlying BrokerState.
func (s *InMemoryStore) State() core.BrokerState {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.Clone()
}

func (s *InMemoryStore) HealthCheck() error {
	return nil
}

func (s *InMemoryStore) ListSessions(now core.TimestampMs, ttlSeconds uint64) ([]core.PeerSummary, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.ListSessions(now, ttlSeconds), nil
}

func (s *InMemoryStore) GetSession(sessionID core.SessionId) (*core.SessionRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	rec, ok := s.state.Sessions[sessionID]
	if !ok {
		return nil, nil
	}
	cp := rec.Clone()
	return &cp, nil
}

func (s *InMemoryStore) VerifySessionSecret(sessionID core.SessionId, secret core.SessionSecret) (bool, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.VerifySessionSecret(sessionID, secret), nil
}

func (s *InMemoryStore) Register(input core.RegisterInput) (StoredRegistration, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.Register(input)
	if err != nil {
		return StoredRegistration{}, NewDomainError(err)
	}
	s.state = next
	if outcome.Created || outcome.SupersededExisting {
		for k, stored := range s.mcpSessions {
			if stored.BoundSessionID != nil && *stored.BoundSessionID == outcome.Session.SessionID {
				delete(s.mcpSessions, k)
			}
		}
	}
	return StoredRegistration{
		Session:            outcome.Session,
		SessionSecret:      outcome.SessionSecret,
		Created:            outcome.Created,
		SupersededExisting: outcome.SupersededExisting,
	}, nil
}

func (s *InMemoryStore) MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, updated, _ := s.state.MarkSessionExited(sessionID, exitedAt)
	s.state = next
	return updated, nil
}

func (s *InMemoryStore) ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.MessageHistory(q), nil
}

func (s *InMemoryStore) GetMessage(callerSession core.SessionId, messageID core.MessageId) (core.MessageRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	msg, ok := s.state.Messages[messageID]
	if !ok {
		return core.MessageRecord{}, NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		})
	}
	if msg.FromSession != callerSession && msg.ToSession != callerSession {
		return core.MessageRecord{}, NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: callerSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", callerSession),
		})
	}
	return msg.Clone(), nil
}

func (s *InMemoryStore) SendMessage(input core.SendMessageInput) (StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.SendMessage(input)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	clearSessionExited(&next, input.FromSession, input.Now)
	s.state = next
	return StoredMessage{
		Message:      outcome.Message,
		Deduplicated: outcome.Deduplicated,
	}, nil
}

func (s *InMemoryStore) SendMessagesBatch(inputs []core.SendMessageInput) ([]StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.SendMessagesBatch(inputs)
	if err != nil {
		return nil, NewDomainError(err)
	}
	for _, in := range inputs {
		clearSessionExited(&next, in.FromSession, in.Now)
	}
	s.state = next
	out := make([]StoredMessage, len(outcome.Messages))
	for i, item := range outcome.Messages {
		out[i] = StoredMessage{
			Message:      item.Message,
			Deduplicated: item.Deduplicated,
		}
	}
	return out, nil
}

func (s *InMemoryStore) DrainUnread(sessionID core.SessionId, now core.TimestampMs, redelivery core.RedeliveryPolicy) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _ := s.state.DrainUnread(sessionID, now, redelivery)
	clearSessionExited(&next, sessionID, now)
	s.state = next
	return outcome.Delivered, nil
}

func (s *InMemoryStore) DrainMatchingReply(
	toSession, fromSession core.SessionId,
	threadID *string,
	since, now core.TimestampMs,
	redelivery core.RedeliveryPolicy,
) (*core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _ := s.state.DrainMatchingReply(toSession, fromSession, threadID, since, now, redelivery)
	clearSessionExited(&next, toSession, now)
	s.state = next
	return outcome.Reply, nil
}

func (s *InMemoryStore) AckMessage(input core.AckMessageInput) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.AckMessage(input)
	if err != nil {
		return core.MessageRecord{}, NewDomainError(err)
	}
	clearSessionExited(&next, input.CallerSession, input.Now)
	s.state = next
	return outcome.Message, nil
}

func (s *InMemoryStore) RevokeMessage(fromSession core.SessionId, messageID core.MessageId, now core.TimestampMs) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.RevokeMessage(fromSession, messageID, now)
	if err != nil {
		return core.MessageRecord{}, NewDomainError(err)
	}
	clearSessionExited(&next, fromSession, now)
	s.state = next
	return outcome.Message, nil
}

func (s *InMemoryStore) Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	resp, err := query.Evaluate(s.state, q, ctx)
	if err != nil {
		return query.QueryResponse{}, NewDomainError(err)
	}
	return resp, nil
}

func (s *InMemoryStore) CallerAwareness(req query.CallerAwarenessRequest) (query.RawCallerAwareness, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return query.EvaluateCallerAwareness(s.state, req), nil
}

func (s *InMemoryStore) MarkOutboundUnreadSurfaced(fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, marked := query.MarkUnreadSurfaced(s.state, fromSession, messageIDs, now)
	s.state = next
	return marked, nil
}

func (s *InMemoryStore) ClaimResolvedOutboundUnreads(fromSession core.SessionId, now core.TimestampMs) ([]query.ResolvedOutboundSummary, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, resolved := query.ClaimResolvedOutboundUnreads(s.state, fromSession, now)
	s.state = next
	return resolved, nil
}

func (s *InMemoryStore) ClaimDueUnreadAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, claimed := claimDueAlertsInState(s.state, alerts.AlertSweepUnreadTimeout, now, limit)
	s.state = next
	return claimed, nil
}

func (s *InMemoryStore) ClaimDueAckExpiryAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, claimed := claimDueAlertsInState(s.state, alerts.AlertSweepAckExpiry, now, limit)
	s.state = next
	return claimed, nil
}

func (s *InMemoryStore) ClaimAndEnqueueDueAlerts(kind alerts.AlertSweepKind, ctx AlertSweepContext) (alerts.AlertSweepOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if ctx.Limit <= 0 {
		return alerts.AlertSweepOutcome{}, nil
	}
	cur, claimed := claimDueAlertsInState(s.state, kind, ctx.Now, ctx.Limit)
	outcome := alerts.AlertSweepOutcome{
		ClaimedCount: len(claimed),
		Enqueued:     make([]core.MessageRecord, 0, len(claimed)),
	}
	for _, original := range claimed {
		var senderPtr *core.SessionRecord
		if rec, ok := cur.Sessions[original.FromSession]; ok {
			cp := rec.Clone()
			senderPtr = &cp
		}
		_, senderHasListener := ctx.ActiveListeners[original.FromSession]
		decision := alerts.DecideUnreadAlert(original, senderPtr, senderHasListener, ctx.Now, ctx.SessionTTLSeconds)
		if !decision.Enqueue {
			outcome.Suppressed = append(outcome.Suppressed, alerts.SuppressedAlert{
				OriginalMessageID: original.ID,
				FromSession:       original.FromSession,
				ToSession:         original.ToSession,
				Reason:            decision.SuppressionReason,
			})
			continue
		}

		recipientRec, hasRecipient := cur.Sessions[original.ToSession]
		var recipientStatus *core.RecipientStatus
		if !query.IsRemoteRecipientSession(original.ToSession, original.Status.State(), hasRecipient) {
			var rPtr *core.SessionRecord
			if hasRecipient {
				cp := recipientRec.Clone()
				rPtr = &cp
			}
			_, recipientHasListener := ctx.ActiveListeners[original.ToSession]
			st := alerts.ClassifyLiveSessionStatus(rPtr, recipientHasListener, ctx.Now, ctx.SessionTTLSeconds)
			recipientStatus = &st
		}

		alertInput, err := kind.BuildInput(original, recipientStatus, ctx.Now)
		if err != nil {
			return alerts.AlertSweepOutcome{}, NewDomainError(err)
		}
		nextState, sent, _, err := cur.SendMessage(alertInput)
		if err != nil {
			return alerts.AlertSweepOutcome{}, NewDomainError(err)
		}
		cur = nextState
		if kind == alerts.AlertSweepUnreadTimeout {
			if msg, ok := cur.Messages[original.ID]; ok &&
				msg.FromSession == original.FromSession &&
				(msg.Status.IsPending() || msg.Status.IsQueuedForPeer()) &&
				msg.UnreadSurfacedAt == nil {
				ts := ctx.Now
				updated := msg.Clone()
				updated.UnreadSurfacedAt = &ts
				cur.Messages[original.ID] = updated
			}
		}
		outcome.Enqueued = append(outcome.Enqueued, sent.Message)
	}
	s.state = cur
	return outcome, nil
}

func (s *InMemoryStore) PruneExpired(now core.TimestampMs, ttlSeconds uint64) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cutoff := now.SaturatingSubSecs(ttlSeconds)
	next := s.state.Clone()
	expired := make(map[core.SessionId]struct{})
	for id, session := range next.Sessions {
		if session.LastSeenAt.Int64() < cutoff.Int64() && session.Vendor.String() != "static" {
			if _, protected := next.ProtectedSessions[id]; !protected {
				expired[id] = struct{}{}
			}
		}
	}
	if len(expired) == 0 {
		return 0, nil
	}
	for id := range expired {
		delete(next.Sessions, id)
		delete(next.SessionSecrets, id)
	}
	for msgID, msg := range next.Messages {
		if _, gone := expired[msg.ToSession]; gone {
			delete(next.Messages, msgID)
		}
	}
	s.state = next
	return len(expired), nil
}

func (s *InMemoryStore) LoadMcpSession(mcpSessionID string) (*StoredMcpSession, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	stored, ok := s.mcpSessions[mcpSessionID]
	if !ok {
		return nil, nil
	}
	cp := cloneStoredMcpSession(stored)
	return &cp, nil
}

func (s *InMemoryStore) SaveMcpSession(session StoredMcpSession) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	bound := cloneSessionIDPtr(session.BoundSessionID)
	epoch := session.SessionEpoch
	if bound == nil {
		if existing, ok := s.mcpSessions[session.McpSessionID]; ok {
			bound = cloneSessionIDPtr(existing.BoundSessionID)
			epoch = existing.SessionEpoch
		}
	}
	s.mcpSessions[session.McpSessionID] = StoredMcpSession{
		McpSessionID:         session.McpSessionID,
		InitializeParamsJSON: session.InitializeParamsJSON,
		BoundSessionID:       bound,
		SessionEpoch:         epoch,
		UpdatedAtMs:          session.UpdatedAtMs,
	}
	s.pruneDetachedMcpSessionsLocked(
		session.UpdatedAtMs,
		DefaultDetachedMcpSessionTTLSeconds,
		DefaultMaxDetachedMcpSessions,
	)
	return nil
}

func (s *InMemoryStore) BindMcpSession(
	mcpSessionID string,
	boundSessionID core.SessionId,
	sessionEpoch uint64,
	updatedAtMs core.TimestampMs,
) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, ok := s.mcpSessions[mcpSessionID]
	if !ok {
		return nil
	}
	idCopy := boundSessionID
	existing.BoundSessionID = &idCopy
	existing.SessionEpoch = sessionEpoch
	existing.UpdatedAtMs = updatedAtMs
	s.mcpSessions[mcpSessionID] = existing
	return nil
}

func (s *InMemoryStore) DeleteMcpSession(mcpSessionID string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	delete(s.mcpSessions, mcpSessionID)
	return nil
}

func (s *InMemoryStore) CountMcpSessionsForBinding(sessionID core.SessionId, sessionEpoch uint64) (int, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	count := 0
	for _, stored := range s.mcpSessions {
		if stored.BoundSessionID != nil && *stored.BoundSessionID == sessionID && stored.SessionEpoch == sessionEpoch {
			count++
		}
	}
	return count, nil
}

func (s *InMemoryStore) PruneDetachedMcpSessions(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.pruneDetachedMcpSessionsLocked(now, ttlSeconds, maxDetached), nil
}

func (s *InMemoryStore) pruneDetachedMcpSessionsLocked(now core.TimestampMs, ttlSeconds uint64, maxDetached int) int {
	cutoff := now.SaturatingSubSecs(ttlSeconds)
	isDetached := func(stored StoredMcpSession) bool {
		if stored.BoundSessionID == nil {
			return true
		}
		session, ok := s.state.Sessions[*stored.BoundSessionID]
		if !ok {
			return true
		}
		return session.SessionEpoch != stored.SessionEpoch || session.ExitedAt != nil
	}

	removed := 0
	for key, stored := range s.mcpSessions {
		if isDetached(stored) && stored.UpdatedAtMs.Int64() < cutoff.Int64() {
			delete(s.mcpSessions, key)
			removed++
		}
	}

	type detachedEntry struct {
		updatedAt int64
		id        string
	}
	remaining := make([]detachedEntry, 0)
	for key, stored := range s.mcpSessions {
		if isDetached(stored) {
			remaining = append(remaining, detachedEntry{
				updatedAt: stored.UpdatedAtMs.Int64(),
				id:        key,
			})
		}
	}
	if maxDetached < 0 {
		maxDetached = 0
	}
	if len(remaining) > maxDetached {
		slices.SortFunc(remaining, func(a, b detachedEntry) int {
			if a.updatedAt > b.updatedAt {
				return -1
			}
			if a.updatedAt < b.updatedAt {
				return 1
			}
			return strings.Compare(b.id, a.id)
		})
		for _, entry := range remaining[maxDetached:] {
			delete(s.mcpSessions, entry.id)
			removed++
		}
	}
	return removed
}

func (s *InMemoryStore) RecordFederatedOutbound(input RecordFederatedOutboundInput) (StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	body, err := core.ParseMessageBody(input.Body)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	if err := core.ValidateMessageMetadata(input.Metadata); err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	threadID := core.NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := core.ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}

	if input.IdempotencyKey != nil {
		for _, existing := range sortedStateMessages(s.state) {
			if existing.FromSession == input.FromSession &&
				existing.IdempotencyKey != nil &&
				*existing.IdempotencyKey == *input.IdempotencyKey {
				if existing.MatchesIdempotentSend(input.ToSession, body, threadID, input.RequireAck, ackTimeout) {
					next := s.state.Clone()
					clearSessionExited(&next, input.FromSession, input.Now)
					s.state = next
					return StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
				}
				return StoredMessage{}, NewDomainError(&core.DomainError{
					Code:      core.ErrCodeIdempotencyConflict,
					MessageID: existing.ID,
					Message:   fmt.Sprintf("idempotency_key %q was already used for message %s with a different recipient, thread, or body", *input.IdempotencyKey, existing.ID),
				})
			}
		}
	}

	if existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID); found {
		return StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	next := s.state.Clone()
	nextIDVal := max(next.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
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
		Metadata:          cloneMetadata(input.Metadata),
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
	s.state = next
	return StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (s *InMemoryStore) PromoteFederatedOutboundToPending(originNode core.NodeId, envelopeID core.EnvelopeId) (FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, found := findMessageByOriginEnvelope(s.state, originNode, envelopeID)
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if !existing.Status.IsQueuedForPeer() {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	nextStatus, ok := existing.Status.ConfirmPeerIngest()
	if !ok {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = nextStatus
	updated.AckDeadlineAtMs = nil
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	s.state = next
	return FederatedStateOutcome{Status: FederatedStateApplied, Message: &updated}, nil
}

func (s *InMemoryStore) IngestFederatedMessage(input IngestFederatedMessageInput) (StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	body, err := core.ParseMessageBody(input.Body)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	if err := core.ValidateMessageMetadata(input.Metadata); err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	threadID := core.NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := core.ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}

	if existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID); found {
		return StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	if _, ok := s.state.Sessions[input.ToSession]; !ok {
		return StoredMessage{}, NewDomainError(&core.DomainError{
			Code:    core.ErrCodeUnknownTargetSession,
			Message: fmt.Sprintf("target session %q is not registered; call `list_sessions` to see active peers", input.ToSession),
		})
	}

	next := s.state.Clone()
	nextIDVal := max(next.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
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
		Metadata:          cloneMetadata(input.Metadata),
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
	s.state = next
	return StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (s *InMemoryStore) ApplyFederatedDeliveryReceipt(input ApplyFederatedDeliveryReceiptInput) (FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := ValidateFederatedRemoteNodeRequired(input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if err := ValidateFederatedRemoteNode(existing, input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	if existing.Status.IsDelivered() {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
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
	s.state = next
	return FederatedStateOutcome{Status: FederatedStateApplied, Message: &updated}, nil
}

func (s *InMemoryStore) ApplyFederatedAck(input ApplyFederatedAckInput) (FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := ValidateFederatedRemoteNodeRequired(input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if err := ValidateFederatedRemoteNode(existing, input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	ackNote, err := core.ValidateAckNote(input.AckNote)
	if err != nil {
		return FederatedStateOutcome{}, NewDomainError(err)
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
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}

	if !advancedDelivery && existing.AckState == nextAckState {
		staleTimestamp := existing.AckUpdatedAtMs != nil && input.UpdatedAt.Int64() < existing.AckUpdatedAtMs.Int64()
		exactDuplicate := existing.AckUpdatedAtMs != nil &&
			existing.AckUpdatedAtMs.Int64() == input.UpdatedAt.Int64() &&
			stringPtrEqual(existing.AckNote, ackNote)
		if staleTimestamp || exactDuplicate {
			cp := existing.Clone()
			return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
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
	s.state = next
	return FederatedStateOutcome{
		Status:           FederatedStateApplied,
		Message:          &updated,
		PreviousAckState: prevAckState,
	}, nil
}

func (s *InMemoryStore) ApplyFederatedRevoke(input ApplyFederatedRevokeInput) (FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if existing.Status.IsRevoked() || existing.Status.IsDelivered() {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	revokedStatus, ok := existing.Status.Revoke(input.RevokedAt)
	if !ok {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = revokedStatus
	updated.AckDeadlineAtMs = nil
	updated.AckExpired = false
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	s.state = next
	return FederatedStateOutcome{Status: FederatedStateApplied, Message: &updated}, nil
}

func claimDueAlertsInState(
	state core.BrokerState,
	kind alerts.AlertSweepKind,
	now core.TimestampMs,
	limit int,
) (core.BrokerState, []core.MessageRecord) {
	if limit <= 0 {
		return state.Clone(), []core.MessageRecord{}
	}
	candidates := make([]core.MessageRecord, 0)
	for _, msg := range state.Messages {
		switch kind {
		case alerts.AlertSweepUnreadTimeout:
			if (msg.Status.IsPending() || msg.Status.IsQueuedForPeer()) &&
				msg.UnreadAlertAt != nil &&
				msg.UnreadAlertAt.Int64() <= now.Int64() &&
				msg.UnreadAlertSentAt == nil {
				candidates = append(candidates, msg)
			}
		case alerts.AlertSweepAckExpiry:
			if msg.Status.IsDelivered() &&
				msg.RequireAck &&
				msg.AckState == core.AckStateStarted &&
				msg.AckDeadlineAtMs != nil &&
				msg.AckDeadlineAtMs.Int64() <= now.Int64() &&
				msg.AckExpiryAlertSentAt == nil {
				candidates = append(candidates, msg)
			}
		}
	}

	slices.SortFunc(candidates, func(a, b core.MessageRecord) int {
		var ta, tb int64
		if kind == alerts.AlertSweepUnreadTimeout {
			ta, tb = a.UnreadAlertAt.Int64(), b.UnreadAlertAt.Int64()
		} else {
			ta, tb = a.AckDeadlineAtMs.Int64(), b.AckDeadlineAtMs.Int64()
		}
		if ta < tb {
			return -1
		}
		if ta > tb {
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
	if len(candidates) > limit {
		candidates = candidates[:limit]
	}

	next := state.Clone()
	claimed := make([]core.MessageRecord, 0, len(candidates))
	for _, msg := range candidates {
		updated := msg.Clone()
		ts := now
		if kind == alerts.AlertSweepUnreadTimeout {
			updated.UnreadAlertSentAt = &ts
		} else {
			updated.AckExpiryAlertSentAt = &ts
		}
		next.Messages[updated.ID] = updated.Clone()
		claimed = append(claimed, updated)
	}
	return next, claimed
}

func clearSessionExited(state *core.BrokerState, sessionID core.SessionId, now core.TimestampMs) {
	rec, ok := state.Sessions[sessionID]
	if !ok {
		return
	}
	if now.Int64() > rec.LastSeenAt.Int64() {
		rec.LastSeenAt = now
	}
	rec.ExitedAt = nil
	state.Sessions[sessionID] = rec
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

func cloneStoredMcpSession(s StoredMcpSession) StoredMcpSession {
	out := s
	out.BoundSessionID = cloneSessionIDPtr(s.BoundSessionID)
	return out
}

func cloneSessionIDPtr(p *core.SessionId) *core.SessionId {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneMetadata(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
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
