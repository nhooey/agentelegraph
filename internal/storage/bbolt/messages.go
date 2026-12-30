package bbolt

import (
	"fmt"
	"slices"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func (s *BboltStore) ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.MessageHistory(q), nil
}

func (s *BboltStore) GetMessage(callerSession core.SessionId, messageID core.MessageId) (core.MessageRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	msg, ok := s.state.Messages[messageID]
	if !ok {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		})
	}
	if msg.FromSession != callerSession && msg.ToSession != callerSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: callerSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", callerSession),
		})
	}
	return msg.Clone(), nil
}

func (s *BboltStore) SendMessage(input core.SendMessageInput) (storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.SendMessage(input)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	clearSessionExited(&next, input.FromSession, input.Now)

	var delta txDelta
	if !outcome.Deduplicated {
		delta.putMessages = []core.MessageRecord{outcome.Message}
		nextID := next.NextMessageID
		delta.nextMessageID = &nextID
	}
	if rec, ok := next.Sessions[input.FromSession]; ok {
		_, protected := next.ProtectedSessions[input.FromSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return storage.StoredMessage{}, err
	}
	s.state = next
	return storage.StoredMessage{
		Message:      outcome.Message,
		Deduplicated: outcome.Deduplicated,
	}, nil
}

func (s *BboltStore) SendMessagesBatch(inputs []core.SendMessageInput) ([]storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.SendMessagesBatch(inputs)
	if err != nil {
		return nil, storage.NewDomainError(err)
	}
	touchedSessions := make(map[core.SessionId]struct{})
	for _, in := range inputs {
		clearSessionExited(&next, in.FromSession, in.Now)
		if _, ok := next.Sessions[in.FromSession]; ok {
			touchedSessions[in.FromSession] = struct{}{}
		}
	}

	var delta txDelta
	for _, item := range outcome.Messages {
		if !item.Deduplicated {
			delta.putMessages = append(delta.putMessages, item.Message)
		}
	}
	if next.NextMessageID != s.state.NextMessageID {
		nextID := next.NextMessageID
		delta.nextMessageID = &nextID
	}
	for id := range touchedSessions {
		_, protected := next.ProtectedSessions[id]
		delta.putSessions = append(delta.putSessions, sessionWrite{
			record:    next.Sessions[id],
			protected: protected,
		})
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return nil, err
	}
	s.state = next

	out := make([]storage.StoredMessage, len(outcome.Messages))
	for i, item := range outcome.Messages {
		out[i] = storage.StoredMessage{
			Message:      item.Message,
			Deduplicated: item.Deduplicated,
		}
	}
	return out, nil
}

func (s *BboltStore) DrainUnread(sessionID core.SessionId, now core.TimestampMs, redelivery core.RedeliveryPolicy) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _ := s.state.DrainUnread(sessionID, now, redelivery)
	clearSessionExited(&next, sessionID, now)

	var delta txDelta
	if len(outcome.Delivered) > 0 {
		delta.putMessages = outcome.Delivered
	}
	if rec, ok := next.Sessions[sessionID]; ok {
		prev, hadPrev := s.state.Sessions[sessionID]
		if !hadPrev || prev.LastSeenAt != rec.LastSeenAt || (prev.ExitedAt != nil) != (rec.ExitedAt != nil) {
			_, protected := next.ProtectedSessions[sessionID]
			delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
		}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return nil, err
	}
	s.state = next
	return outcome.Delivered, nil
}

func (s *BboltStore) DrainMatchingReply(
	toSession, fromSession core.SessionId,
	threadID *string,
	since, now core.TimestampMs,
	redelivery core.RedeliveryPolicy,
) (*core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _ := s.state.DrainMatchingReply(toSession, fromSession, threadID, since, now, redelivery)
	clearSessionExited(&next, toSession, now)

	var delta txDelta
	if outcome.Reply != nil {
		delta.putMessages = []core.MessageRecord{*outcome.Reply}
	}
	if rec, ok := next.Sessions[toSession]; ok {
		prev, hadPrev := s.state.Sessions[toSession]
		if !hadPrev || prev.LastSeenAt != rec.LastSeenAt || (prev.ExitedAt != nil) != (rec.ExitedAt != nil) {
			_, protected := next.ProtectedSessions[toSession]
			delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
		}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return nil, err
	}
	s.state = next
	return outcome.Reply, nil
}

func (s *BboltStore) AckMessage(input core.AckMessageInput) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.AckMessage(input)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	clearSessionExited(&next, input.CallerSession, input.Now)

	delta := txDelta{
		putMessages: []core.MessageRecord{outcome.Message},
	}
	if rec, ok := next.Sessions[input.CallerSession]; ok {
		_, protected := next.ProtectedSessions[input.CallerSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return core.MessageRecord{}, err
	}
	s.state = next
	return outcome.Message, nil
}

func (s *BboltStore) RevokeMessage(fromSession core.SessionId, messageID core.MessageId, now core.TimestampMs) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.RevokeMessage(fromSession, messageID, now)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	clearSessionExited(&next, fromSession, now)

	delta := txDelta{
		putMessages: []core.MessageRecord{outcome.Message},
	}
	if rec, ok := next.Sessions[fromSession]; ok {
		_, protected := next.ProtectedSessions[fromSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return core.MessageRecord{}, err
	}
	s.state = next
	return outcome.Message, nil
}

func (s *BboltStore) Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	resp, err := query.Evaluate(s.state, q, ctx)
	if err != nil {
		return query.QueryResponse{}, storage.NewDomainError(err)
	}
	return resp, nil
}

func (s *BboltStore) CallerAwareness(req query.CallerAwarenessRequest) (query.RawCallerAwareness, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return query.EvaluateCallerAwareness(s.state, req), nil
}

func (s *BboltStore) MarkOutboundUnreadSurfaced(fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, marked := query.MarkUnreadSurfaced(s.state, fromSession, messageIDs, now)
	if marked == 0 {
		return 0, nil
	}
	seen := make(map[core.MessageId]struct{}, marked)
	putMessages := make([]core.MessageRecord, 0, marked)
	for _, id := range messageIDs {
		if _, dup := seen[id]; dup {
			continue
		}
		prev, okPrev := s.state.Messages[id]
		cur, okCur := next.Messages[id]
		if okPrev && okCur && prev.UnreadSurfacedAt == nil && cur.UnreadSurfacedAt != nil {
			seen[id] = struct{}{}
			putMessages = append(putMessages, cur)
		}
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: putMessages}); err != nil {
		return 0, err
	}
	s.state = next
	return marked, nil
}

func (s *BboltStore) ClaimResolvedOutboundUnreads(fromSession core.SessionId, now core.TimestampMs) ([]query.ResolvedOutboundSummary, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, resolved := query.ClaimResolvedOutboundUnreads(s.state, fromSession, now)
	if len(resolved) == 0 {
		return resolved, nil
	}
	putMessages := make([]core.MessageRecord, 0, len(resolved))
	for _, item := range resolved {
		if msg, ok := next.Messages[item.MessageID]; ok {
			putMessages = append(putMessages, msg)
		}
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: putMessages}); err != nil {
		return nil, err
	}
	s.state = next
	return resolved, nil
}

func (s *BboltStore) ClaimDueUnreadAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, claimed := claimDueAlertsInState(s.state, alerts.AlertSweepUnreadTimeout, now, limit)
	if len(claimed) == 0 {
		return claimed, nil
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: claimed}); err != nil {
		return nil, err
	}
	s.state = next
	return claimed, nil
}

func (s *BboltStore) ClaimDueAckExpiryAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, claimed := claimDueAlertsInState(s.state, alerts.AlertSweepAckExpiry, now, limit)
	if len(claimed) == 0 {
		return claimed, nil
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: claimed}); err != nil {
		return nil, err
	}
	s.state = next
	return claimed, nil
}

func (s *BboltStore) ClaimAndEnqueueDueAlerts(kind alerts.AlertSweepKind, ctx storage.AlertSweepContext) (alerts.AlertSweepOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if ctx.Limit <= 0 {
		return alerts.AlertSweepOutcome{}, nil
	}
	cur, claimed := claimDueAlertsInState(s.state, kind, ctx.Now, ctx.Limit)
	if len(claimed) == 0 {
		return alerts.AlertSweepOutcome{}, nil
	}

	touchedMsgIDs := make(map[core.MessageId]struct{}, len(claimed)*2)
	for _, msg := range claimed {
		touchedMsgIDs[msg.ID] = struct{}{}
	}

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
			return alerts.AlertSweepOutcome{}, storage.NewDomainError(err)
		}
		nextState, sent, _, err := cur.SendMessage(alertInput)
		if err != nil {
			return alerts.AlertSweepOutcome{}, storage.NewDomainError(err)
		}
		cur = nextState
		touchedMsgIDs[sent.Message.ID] = struct{}{}
		if kind == alerts.AlertSweepUnreadTimeout {
			if msg, ok := cur.Messages[original.ID]; ok &&
				msg.FromSession == original.FromSession &&
				(msg.Status.IsPending() || msg.Status.IsQueuedForPeer()) &&
				msg.UnreadSurfacedAt == nil {
				ts := ctx.Now
				updated := msg.Clone()
				updated.UnreadSurfacedAt = &ts
				cur.Messages[original.ID] = updated
				touchedMsgIDs[original.ID] = struct{}{}
			}
		}
		outcome.Enqueued = append(outcome.Enqueued, sent.Message)
	}

	var delta txDelta
	delta.putMessages = make([]core.MessageRecord, 0, len(touchedMsgIDs))
	for id := range touchedMsgIDs {
		if msg, ok := cur.Messages[id]; ok {
			delta.putMessages = append(delta.putMessages, msg)
		}
	}
	if cur.NextMessageID != s.state.NextMessageID {
		nextID := cur.NextMessageID
		delta.nextMessageID = &nextID
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return alerts.AlertSweepOutcome{}, err
	}
	s.state = cur
	return outcome, nil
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
