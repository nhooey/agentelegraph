package broker

import (
	"context"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
)

// Ack transitions a message's recipient acknowledgment status (accepted, started, finished, failed),
// atomically promoting a still-pending message to delivered without draining other queued messages.
func (s *BrokerService) Ack(
	ctx context.Context,
	params AckMessageParams,
	bound *SessionBinding,
) (query.CommandEnvelope[AckMessageResponse], error) {
	callerSession, err := s.ResolveAuthorizedSession(bound, params.SessionID, params.SessionSecret)
	if err != nil {
		return query.CommandEnvelope[AckMessageResponse]{}, err
	}
	messageID, err := core.NewMessageId(params.MessageID)
	if err != nil {
		return query.CommandEnvelope[AckMessageResponse]{}, wrapError(err)
	}
	now, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[AckMessageResponse]{}, wrapError(err)
	}

	s.storeMu.Lock()
	var prevAckState core.AckState = core.AckStateUnacked
	var wasPending bool
	if existing, getErr := s.store.GetMessage(callerSession, messageID); getErr == nil {
		prevAckState = existing.AckState
		wasPending = existing.Status.IsPending()
	}

	acked, err := s.store.AckMessage(core.AckMessageInput{
		CallerSession: callerSession,
		MessageID:     messageID,
		Status:        params.Status,
		Note:          params.Note,
		Now:           now,
	})
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[AckMessageResponse]{}, wrapError(err)
	}
	activeListeners := s.ActiveListeners()
	awareness, mut, err := s.takeCallerAwarenessLocked(callerSession, now, activeListeners, true)
	s.storeMu.Unlock()
	if err != nil {
		return query.CommandEnvelope[AckMessageResponse]{}, err
	}

	s.hub.NotifyDelivery(callerSession)

	if wasPending && acked.Status.IsDelivered() {
		s.emitDeliveredEvent(ctx, acked)
	}
	s.maybePublishFederatedAck(ctx, acked, params.Status, now)
	ackEnv, ackErr := s.eventBuilder.AckUpdated(eventlog.AckUpdatedInput{
		MessageID:        acked.ID.Int64(),
		FromSession:      acked.FromSession.String(),
		ToSession:        acked.ToSession.String(),
		ThreadID:         cloneStrPtr(acked.ThreadID),
		PreviousAckState: string(prevAckState),
		AckState:         string(acked.AckState),
		Note:             cloneStrPtr(acked.AckNote),
	})
	s.emitEnvelope(ctx, ackEnv, ackErr)
	s.emitAwarenessEvents(ctx, callerSession, mut)

	return query.NewCommandEnvelopeWithAwareness(
		AckMessageResponse{Message: acked},
		awareness,
	), nil
}

type archiveMessageGetter interface {
	GetMessageWithArchive(callerSession core.SessionId, messageID core.MessageId, includeArchive *bool) (core.MessageRecord, error)
}

// GetMessage non-destructively retrieves a single message's delivery and acknowledgment status
// strictly scoped to from_session or to_session.
func (s *BrokerService) GetMessage(
	callerSession *string,
	sessionSecret *string,
	messageID int64,
	bound *SessionBinding,
) (MessageStatusResponse, error) {
	return s.GetMessageWithArchive(callerSession, sessionSecret, messageID, bound, nil)
}

// GetMessageWithArchive non-destructively retrieves a single message's delivery and
// acknowledgment status strictly scoped to from_session or to_session, forwarding an
// optional per-request includeArchive override to tiered archive-capable stores.
func (s *BrokerService) GetMessageWithArchive(
	callerSession *string,
	sessionSecret *string,
	messageID int64,
	bound *SessionBinding,
	includeArchive *bool,
) (MessageStatusResponse, error) {
	resolvedCaller, err := s.ResolveAuthorizedSession(bound, callerSession, sessionSecret)
	if err != nil {
		return MessageStatusResponse{}, err
	}
	mid, err := core.NewMessageId(messageID)
	if err != nil {
		return MessageStatusResponse{}, wrapError(err)
	}
	now, err := s.clock.NowMs()
	if err != nil {
		return MessageStatusResponse{}, wrapError(err)
	}

	s.storeMu.Lock()
	var msg core.MessageRecord
	if getter, ok := s.store.(archiveMessageGetter); ok {
		msg, err = getter.GetMessageWithArchive(resolvedCaller, mid, includeArchive)
	} else {
		msg, err = s.store.GetMessage(resolvedCaller, mid)
	}
	s.storeMu.Unlock()
	if err != nil {
		return MessageStatusResponse{}, wrapError(err)
	}

	return MessageStatusResponse{Message: msg.WithAckExpired(now)}, nil
}
