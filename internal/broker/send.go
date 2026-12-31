package broker

import (
	"context"
	"fmt"
	"log/slog"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const (
	// MaxSyncReplyWaitSeconds is the hard ceiling on synchronous wait_reply_seconds calls.
	MaxSyncReplyWaitSeconds uint64 = 300

	// SendHandoffTimeout is the bounded window send awaits an active in-process waiter drain.
	SendHandoffTimeout = 50 * time.Millisecond
)

type sendTargetKind string

const (
	sendTargetSingle   sendTargetKind = "single"
	sendTargetFiltered sendTargetKind = "filtered"
)

type resolvedSendTarget struct {
	kind          sendTargetKind
	toSession     core.SessionId
	remoteNode    *core.NodeId
	filter        query.SessionSelector
	minRecipients int
	maxRecipients int
	dryRun        bool
}

func resolveSendTarget(params SendMessageParams, localNode *core.NodeId) (resolvedSendTarget, error) {
	hasSingle := nonBlank(params.ToSession)
	hasFilter := params.ToFilter != nil

	if hasSingle && hasFilter {
		return resolvedSendTarget{}, &BrokerError{
			Kind:    ErrKindInvalidSendTarget,
			Message: "specify either `to_session` or `to_filter`, not both",
		}
	}
	if !hasSingle && !hasFilter {
		return resolvedSendTarget{}, &BrokerError{
			Kind:    ErrKindInvalidSendTarget,
			Message: "must specify either `to_session` or `to_filter`",
		}
	}
	if hasSingle {
		if params.DryRun {
			return resolvedSendTarget{}, &BrokerError{
				Kind:    ErrKindInvalidSendTarget,
				Message: "`dry_run` is only supported with `to_filter`",
			}
		}
		if params.MinRecipients != nil || params.MaxRecipients != nil {
			return resolvedSendTarget{}, &BrokerError{
				Kind:    ErrKindInvalidSendTarget,
				Message: "`min_recipients` and `max_recipients` are only supported with `to_filter`",
			}
		}
		if strings.Contains(*params.ToSession, "@") {
			addr, err := core.ParsePeerAddress(*params.ToSession)
			if err != nil {
				return resolvedSendTarget{}, wrapError(err)
			}
			addr = addr.NormalizeForLocalNode(localNode)
			return resolvedSendTarget{
				kind:       sendTargetSingle,
				toSession:  addr.Session(),
				remoteNode: addr.Node(),
			}, nil
		}
		toID, err := core.ParseSessionId(*params.ToSession)
		if err != nil {
			return resolvedSendTarget{}, wrapError(err)
		}
		return resolvedSendTarget{
			kind:      sendTargetSingle,
			toSession: toID,
		}, nil
	}

	minRec := DefaultMinRecipients
	if params.MinRecipients != nil {
		minRec = *params.MinRecipients
	}
	maxRec := DefaultMaxRecipients
	if params.MaxRecipients != nil {
		maxRec = *params.MaxRecipients
	}
	if minRec < 0 || maxRec < 1 || maxRec > MaxAllowedRecipients || minRec > maxRec {
		return resolvedSendTarget{}, &BrokerError{
			Kind:          ErrKindInvalidSendTarget,
			MinRecipients: minRec,
			MaxRecipients: maxRec,
			Message:       fmt.Sprintf("invalid recipient bounds: min_recipients=%d, max_recipients=%d (max allowed %d)", minRec, maxRec, MaxAllowedRecipients),
		}
	}
	if err := params.ToFilter.Validate(); err != nil {
		return resolvedSendTarget{}, wrapError(err)
	}
	return resolvedSendTarget{
		kind:          sendTargetFiltered,
		filter:        *params.ToFilter,
		minRecipients: minRec,
		maxRecipients: maxRec,
		dryRun:        params.DryRun,
	}, nil
}

func resolveReplyWaitDuration(requestedSeconds, maxWaitSeconds uint64) time.Duration {
	ceiling := MaxSyncReplyWaitSeconds
	if maxWaitSeconds > 0 && maxWaitSeconds < ceiling {
		ceiling = maxWaitSeconds
	}
	effective := min(requestedSeconds, ceiling)
	return time.Duration(effective) * time.Second
}

// Send dispatches a direct or filtered message, performing unified notifyLocalArrival fan-out,
// optional bounded delivery handoff, optional wait_reply_seconds, and CloudEvents emission.
func (s *BrokerService) Send(
	ctx context.Context,
	params SendMessageParams,
	bound *SessionBinding,
) (query.CommandEnvelope[SendMessageResponse], error) {
	return s.SendWithOwner(ctx, params, bound, nil)
}

// SendWithOwner dispatches a message tagging any scoped wait_reply_seconds waiter with mcpSessionID.
func (s *BrokerService) SendWithOwner(
	ctx context.Context,
	params SendMessageParams,
	bound *SessionBinding,
	mcpSessionID *string,
) (query.CommandEnvelope[SendMessageResponse], error) {
	return s.sendInner(ctx, params, bound, mcpSessionID, false)
}

// SendHTTP dispatches a message preserving structured reply bodies for HTTP/CLI callers.
func (s *BrokerService) SendHTTP(
	ctx context.Context,
	params SendMessageParams,
) (query.CommandEnvelope[SendMessageResponse], error) {
	return s.sendInner(ctx, params, nil, nil, true)
}

func (s *BrokerService) sendInner(
	ctx context.Context,
	params SendMessageParams,
	bound *SessionBinding,
	mcpSessionID *string,
	preserveReplyBody bool,
) (query.CommandEnvelope[SendMessageResponse], error) {
	if ctx == nil {
		ctx = context.Background()
	}
	fromSession, err := s.ResolveAuthorizedSession(bound, params.FromSession, params.SessionSecret)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	target, err := resolveSendTarget(params, s.localNodeID())
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	var idempotencyKey *core.IdempotencyKey
	if nonBlank(params.IdempotencyKey) {
		if target.kind == sendTargetFiltered {
			return query.CommandEnvelope[SendMessageResponse]{}, &BrokerError{
				Kind:    ErrKindInvalidSendTarget,
				Message: "`idempotency_key` is only supported with `to_session`",
			}
		}
		parsedKey, keyErr := core.ParseIdempotencyKey(*params.IdempotencyKey)
		if keyErr != nil {
			return query.CommandEnvelope[SendMessageResponse]{}, wrapError(keyErr)
		}
		idempotencyKey = &parsedKey
	}

	var waitReplyDuration *time.Duration
	if params.WaitReplySeconds != nil {
		if target.kind == sendTargetFiltered || target.dryRun {
			return query.CommandEnvelope[SendMessageResponse]{}, &BrokerError{
				Kind:    ErrKindInvalidWaitReply,
				Message: "`wait_reply_seconds` is only supported on direct `to_session` sends",
			}
		}
		if *params.WaitReplySeconds == 0 {
			return query.CommandEnvelope[SendMessageResponse]{}, &BrokerError{
				Kind:    ErrKindInvalidWaitReply,
				Message: "`wait_reply_seconds` must be >= 1",
			}
		}
		d := resolveReplyWaitDuration(*params.WaitReplySeconds, s.sessionsConfig.MaxWaitSeconds)
		waitReplyDuration = &d
	}

	if err := alerts.ValidateUserSubmission(fromSession, params.Metadata); err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}
	if _, err := core.ParseMessageBody(params.Body); err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	reqAck := false
	if params.RequireAck != nil {
		reqAck = *params.RequireAck
	}
	requireAck, ackTimeoutSeconds, err := core.ResolveAckLease(
		reqAck,
		params.AckTimeoutSeconds,
		s.messagesConfig.DefaultAckTimeoutSeconds,
	)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	now, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}
	unreadAlertAt := alerts.ResolveUnreadAlertDeadline(
		params.NotifyIfUnreadAfterSeconds,
		s.messagesConfig.DefaultUnreadAlertAfterSeconds,
		now,
	)

	if target.kind == sendTargetSingle {
		if target.remoteNode != nil {
			return s.sendFederatedMessage(
				ctx,
				fromSession,
				target.toSession,
				*target.remoteNode,
				params.ThreadID,
				idempotencyKey,
				params.Body,
				params.Metadata,
				requireAck,
				ackTimeoutSeconds,
				unreadAlertAt,
				waitReplyDuration,
				now,
				mcpSessionID,
				preserveReplyBody,
			)
		}
		return s.sendSingleMessage(
			ctx,
			fromSession,
			target.toSession,
			params.ThreadID,
			idempotencyKey,
			params.Body,
			params.Metadata,
			requireAck,
			ackTimeoutSeconds,
			unreadAlertAt,
			waitReplyDuration,
			now,
			mcpSessionID,
			preserveReplyBody,
		)
	}

	return s.sendFilteredMessage(
		ctx,
		fromSession,
		target.filter,
		target.minRecipients,
		target.maxRecipients,
		target.dryRun,
		params.ThreadID,
		params.Body,
		params.Metadata,
		requireAck,
		ackTimeoutSeconds,
		unreadAlertAt,
		now,
	)
}

func (s *BrokerService) sendSingleMessage(
	ctx context.Context,
	fromSession core.SessionId,
	toSession core.SessionId,
	threadID *string,
	idempotencyKey *core.IdempotencyKey,
	body string,
	metadata map[string]string,
	requireAck bool,
	ackTimeoutSeconds *uint64,
	unreadAlertAt *core.TimestampMs,
	waitReplyDuration *time.Duration,
	now core.TimestampMs,
	mcpSessionID *string,
	preserveReplyBody bool,
) (query.CommandEnvelope[SendMessageResponse], error) {
	if err := core.EvaluateDirectSend(s.policy, s.identityRoles, fromSession, toSession); err != nil {
		env, bErr := s.eventBuilder.PolicyDenied(eventlog.PolicyDeniedData{
			Action:      "send",
			FromSession: fromSession.String(),
			TargetKind:  "session",
			ReasonCode:  "policy_denied",
			DeniedCount: 1,
		})
		s.emitEnvelope(ctx, env, bErr)
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	s.storeMu.Lock()
	// Cold-start seeding for configured permanent identities with wake_command.
	if err := s.seedDormantStaticIdentityLocked(toSession, now); err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	stored, err := s.store.SendMessage(core.SendMessageInput{
		FromSession:       fromSession,
		ToSession:         toSession,
		ThreadID:          threadID,
		IdempotencyKey:    idempotencyKey,
		Body:              body,
		Metadata:          metadata,
		RequireAck:        requireAck,
		AckTimeoutSeconds: ackTimeoutSeconds,
		UnreadAlertAt:     unreadAlertAt,
		Now:               now,
	})
	if err != nil {
		if core.HasErrorCode(err, core.ErrCodeUnknownTargetSession) {
			peers, _ := s.store.ListSessions(now, s.sessionsConfig.TTLSeconds)
			s.storeMu.Unlock()
			var active []core.SessionId
			for _, p := range peers {
				if !s.policy.IsEnforced() || core.EvaluateDirectSend(s.policy, s.identityRoles, fromSession, p.SessionID) == nil {
					active = append(active, p.SessionID)
				}
			}
			return query.CommandEnvelope[SendMessageResponse]{}, newUnknownTargetError(toSession, active)
		}
		s.storeMu.Unlock()
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	recipientLastSeenAt := now
	recipientExited := false
	if rec, getErr := s.store.GetSession(toSession); getErr == nil && rec != nil {
		recipientLastSeenAt = rec.LastSeenAt
		recipientExited = rec.ExitedAt != nil
	}

	var handoff *pendingDeliveryHandoff
	if !stored.Deduplicated && waitReplyDuration == nil && s.hub.HasMatchingWaiter(toSession, fromSession, stored.Message.ThreadID) {
		handoff = &pendingDeliveryHandoff{
			deliveryIndex: 0,
			messageID:     stored.Message.ID,
			guard:         s.hub.SubscribeDelivery(toSession),
		}
	}
	s.storeMu.Unlock()

	msg := stored.Message
	deduplicated := stored.Deduplicated

	// Emit message.sent CloudEvent after commit.
	sentEnv, sentErr := s.eventBuilder.MessageSent(eventlog.MessageSentInput{
		MessageID:         msg.ID.Int64(),
		FromSession:       msg.FromSession.String(),
		ToSession:         msg.ToSession.String(),
		ThreadID:          cloneStrPtr(msg.ThreadID),
		RequireAck:        msg.RequireAck,
		AckTimeoutSeconds: cloneUint64Ptr(msg.AckTimeoutSeconds),
		Deduplicated:      deduplicated,
		Body:              msg.Body,
	})
	s.emitEnvelope(ctx, sentEnv, sentErr)

	// Register scoped reply waiter BEFORE waking the recipient so an immediate reply routes directly.
	var replyWaiter *ReplyWaiterGuard
	if waitReplyDuration != nil {
		replyWaiter = s.hub.RegisterReplyWaiterWithOwner(msg.FromSession, msg.ToSession, msg.ThreadID, mcpSessionID)
	}

	arrival := s.notifyLocalArrival(ctx, msg, LocalArrivalContext{
		Deduplicated:           deduplicated,
		HadMatchingWaiter:      handoff != nil,
		RecipientLastSeenAt:    recipientLastSeenAt,
		RecipientExitedOrStale: recipientExited,
		EffectiveTTLSeconds:    s.sessionsConfig.TTLSeconds,
		Now:                    now,
	})

	if handoff != nil {
		if arrival.WokeWaiter() {
			refreshed := make(map[int]core.MessageRecord, 1)
			if err := s.awaitDeliveryHandoff(ctx, msg.FromSession, []pendingDeliveryHandoff{*handoff}, refreshed); err != nil {
				return query.CommandEnvelope[SendMessageResponse]{}, err
			}
			if updated, ok := refreshed[0]; ok {
				msg = updated
			}
		} else {
			handoff.guard.Close()
		}
	}

	pushedViaClaude := arrival.PushedViaClaudeChannel()
	recipientStatus := arrival.RecipientStatus
	recipientWarning := display.FormatRecipientWarning(msg.ToSession.String(), recipientStatus, recipientLastSeenAt, now, s.display)

	echoRendered, err := s.echoRenderedFor(&msg.FromSession)
	if err != nil {
		if replyWaiter != nil {
			replyWaiter.Close()
		}
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}
	var outboundRendered *string
	if echoRendered {
		base := display.FormatOutboundConfirmationWithState(
			s.display.OutboundPrefix,
			msg.ToSession.String(),
			msg.ThreadID,
			msg.ID.Int64(),
			msg.Status.State(),
			s.display,
			display.MarkdownTarget(),
		)
		if recipientWarning != nil {
			base = base + "\n\n" + *recipientWarning
		}
		outboundRendered = &base
	}

	replyOutcome, err := s.awaitScopedReply(ctx, msg, waitReplyDuration, replyWaiter)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	cancelled := replyOutcome.kind == replyOutcomeCancelled || ctx.Err() != nil || s.IsShuttingDown()
	replyItem, replyTimedOut, rendered, err := s.formatReplyOutcome(replyOutcome, echoRendered, outboundRendered, preserveReplyBody)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	awarenessNow, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}
	var awareness *query.CallerAwareness
	if !cancelled {
		activeListeners := s.ActiveListeners()
		s.storeMu.Lock()
		if !deduplicated && msg.Status.IsPending() {
			if refreshed, getErr := s.store.GetMessage(msg.FromSession, msg.ID); getErr == nil {
				msg = refreshed
			}
		}
		var mut awarenessMutationEvents
		awareness, mut, err = s.takeCallerAwarenessLocked(msg.FromSession, awarenessNow, activeListeners, true)
		s.storeMu.Unlock()
		if err != nil {
			return query.CommandEnvelope[SendMessageResponse]{}, err
		}
		s.emitAwarenessEvents(ctx, msg.FromSession, mut)
	}

	rendered = s.attachAwarenessFooter(rendered, awareness)
	summary := SentMessageSummaryFromRecord(msg)

	return query.NewCommandEnvelopeWithAwareness(
		SendMessageResponse{
			Message:                &summary,
			PushedViaClaudeChannel: &pushedViaClaude,
			RecipientStatus:        &recipientStatus,
			RecipientLastSeenAt:    &recipientLastSeenAt,
			RecipientWarning:       recipientWarning,
			DryRun:                 false,
			Deduplicated:           deduplicated,
			Reply:                  replyItem,
			ReplyTimedOut:          replyTimedOut,
			EchoRendered:           echoRendered,
			Rendered:               rendered,
		},
		awareness,
	), nil
}

// Revoke revokes a pending message previously sent by the authorized caller.
func (s *BrokerService) Revoke(
	ctx context.Context,
	params RevokeMessageParams,
	bound *SessionBinding,
) (query.CommandEnvelope[RevokeMessageResponse], error) {
	fromSession, err := s.ResolveAuthorizedSession(bound, params.FromSession, params.SessionSecret)
	if err != nil {
		return query.CommandEnvelope[RevokeMessageResponse]{}, err
	}
	messageID, err := core.NewMessageId(params.MessageID)
	if err != nil {
		return query.CommandEnvelope[RevokeMessageResponse]{}, wrapError(err)
	}
	now, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[RevokeMessageResponse]{}, wrapError(err)
	}

	s.storeMu.Lock()
	prevState := core.DeliveryStatePending
	if existing, getErr := s.store.GetMessage(fromSession, messageID); getErr == nil {
		prevState = existing.Status.State()
	}
	revoked, err := s.store.RevokeMessage(fromSession, messageID, now)
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[RevokeMessageResponse]{}, wrapError(err)
	}
	activeListeners := s.ActiveListeners()
	awareness, mut, err := s.takeCallerAwarenessLocked(fromSession, now, activeListeners, true)
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[RevokeMessageResponse]{}, err
	}
	rec, getErr := s.store.GetSession(fromSession)
	s.storeMu.Unlock()
	if getErr != nil {
		return query.CommandEnvelope[RevokeMessageResponse]{}, wrapError(getErr)
	}

	remoteRevokeQueued := false
	if fed := s.Federation(); fed != nil && revoked.OriginNode != nil && revoked.EnvelopeID != nil && *revoked.OriginNode == fed.LocalNode() {
		switch prevState {
		case core.DeliveryStateQueuedForPeer:
			// Pre-handoff local revoke: cancel the buffered FED_OUT entry via DeleteMsg.
			if _, cancelErr := fed.CancelLocalOutbound(ctx, *revoked.EnvelopeID); cancelErr != nil {
				slog.Warn("failed to delete pre-handoff FED_OUT entry on local revoke", "envelope_id", revoked.EnvelopeID.String(), "error", cancelErr)
			}
		case core.DeliveryStatePending:
			// Post-handoff revoke: publish a remote revoke tombstone to the destination node.
			if addr, parseErr := core.ParsePeerAddress(revoked.ToSession.String()); parseErr == nil && addr.Node() != nil {
				if pubErr := fed.PublishRevoke(ctx, *addr.Node(), *revoked.EnvelopeID, now); pubErr != nil {
					slog.Warn("failed to publish remote revoke tombstone", "target_node", addr.Node().String(), "envelope_id", revoked.EnvelopeID.String(), "error", pubErr)
				} else {
					remoteRevokeQueued = true
				}
			}
		}
	}

	// Emit message.revoked CloudEvent after commit.
	revEnv, revErr := s.eventBuilder.MessageRevoked(eventlog.MessageRevokedData{
		MessageID:     revoked.ID.Int64(),
		FromSession:   revoked.FromSession.String(),
		ToSession:     revoked.ToSession.String(),
		ThreadID:      cloneStrPtr(revoked.ThreadID),
		PreviousState: string(prevState),
	})
	s.emitEnvelope(ctx, revEnv, revErr)
	s.emitAwarenessEvents(ctx, fromSession, mut)

	echoRendered := true
	if rec != nil {
		echoRendered = s.shouldEchoRenderedForVendor(rec.Vendor)
	}
	var rendered *string
	if echoRendered {
		card := display.BuildRevokeCardWithRemote(revoked.ToSession.String(), revoked.ID.Int64(), remoteRevokeQueued, s.display)
		r := display.RenderMarkdown(card, s.display, nil)
		rendered = &r
	}
	rendered = s.attachAwarenessFooter(rendered, awareness)

	return query.NewCommandEnvelopeWithAwareness(
		RevokeMessageResponse{
			Message:            revoked,
			RemoteRevokeQueued: remoteRevokeQueued,
			EchoRendered:       echoRendered,
			Rendered:           rendered,
		},
		awareness,
	), nil
}

// Keep storage import referenced when needed in future extensions.
var _ storage.BrokerStore = nil
