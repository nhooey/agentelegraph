package broker

import (
	"context"
	"fmt"
	"log/slog"
	"slices"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/channels"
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

// LocalArrivalContext carries recipient metadata for notifyLocalArrival fan-out.
type LocalArrivalContext struct {
	Deduplicated           bool
	HadMatchingWaiter      bool
	RecipientLastSeenAt    core.TimestampMs
	RecipientExitedOrStale bool
	EffectiveTTLSeconds    uint64
	Now                    core.TimestampMs
}

// LocalArrivalOutcome reports the result of unified notifyLocalArrival fan-out.
type LocalArrivalOutcome struct {
	WokeReplyWaiter   bool
	WokeGeneralWaiter bool
	PushOutcome       channels.PushOutcome
	HasListener       bool
	WakeStatus        *WakeDispatchStatus
	RecipientStatus   core.RecipientStatus
}

// WokeWaiter reports whether either a scoped reply waiter or a general waiter was woken.
func (o LocalArrivalOutcome) WokeWaiter() bool {
	return o.WokeReplyWaiter || o.WokeGeneralWaiter
}

// PushedViaClaudeChannel reports whether the message was pushed over Claude MCP Channels.
func (o LocalArrivalOutcome) PushedViaClaudeChannel() bool {
	return o.PushOutcome.PushedViaClaudeChannel()
}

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

func checkRecipientCountGuard(matched []core.SessionId, minRec, maxRec int) error {
	count := len(matched)
	if count < minRec || count > maxRec {
		return &BrokerError{
			Kind:          ErrKindRecipientCountGuard,
			MatchedCount:  count,
			MinRecipients: minRec,
			MaxRecipients: maxRec,
			Message:       fmt.Sprintf("recipient count guard failed: matched %d sessions (allowed %d..=%d)", count, minRec, maxRec),
		}
	}
	return nil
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

// notifyLocalArrival fans out a newly persisted local message across WakeupHub,
// PushChannelRegistry, and WakeRunner, returning the structured arrival outcome.
func (s *BrokerService) notifyLocalArrival(
	ctx context.Context,
	msg core.MessageRecord,
	arrivalCtx LocalArrivalContext,
) LocalArrivalOutcome {
	toSession := msg.ToSession
	hadWaiter := s.hub.HasActiveWaiter(toSession)

	var wokeReply, wokeGeneral bool
	pushOutcome := channels.NoSubscriberOutcome()

	if !arrivalCtx.Deduplicated {
		wokeReply = s.hub.NotifyReplyWaiters(toSession, msg.FromSession, msg.ThreadID)
		if !wokeReply {
			wokeGeneral = s.hub.Notify(toSession)
			pushOutcome = s.channels.PushMessage(ctx, msg)
		}
	}

	hasListener := arrivalCtx.HadMatchingWaiter ||
		hadWaiter ||
		wokeReply ||
		wokeGeneral ||
		pushOutcome.IsPushed() ||
		s.channels.HasSubscriber(toSession)

	var wakeStatus *WakeDispatchStatus
	if !arrivalCtx.Deduplicated {
		st := s.maybeWakeRecipient(msg, hasListener, arrivalCtx.Now)
		wakeStatus = &st
	}

	var recipientStatus core.RecipientStatus
	if !hasListener && arrivalCtx.RecipientExitedOrStale {
		recipientStatus = core.RecipientStatusStale
	} else {
		recipientStatus = core.ClassifyRecipientStatus(
			hasListener,
			arrivalCtx.RecipientLastSeenAt,
			arrivalCtx.Now,
			arrivalCtx.EffectiveTTLSeconds,
		)
	}

	return LocalArrivalOutcome{
		WokeReplyWaiter:   wokeReply,
		WokeGeneralWaiter: wokeGeneral,
		PushOutcome:       pushOutcome,
		HasListener:       hasListener,
		WakeStatus:        wakeStatus,
		RecipientStatus:   recipientStatus,
	}
}

func (s *BrokerService) maybeWakeRecipient(
	msg core.MessageRecord,
	hasActiveListener bool,
	now core.TimestampMs,
) WakeDispatchStatus {
	var wakeCfg *ResolvedWakeConfig
	var targetSecretEnv *string
	if id, ok := s.staticIdentities[msg.ToSession]; ok {
		wakeCfg = id.Wake
		targetSecretEnv = id.SecretEnv
	}
	return s.wakeRunner.MaybeWakeWithSecretEnv(msg, wakeCfg, targetSecretEnv, hasActiveListener, now)
}

type pendingDeliveryHandoff struct {
	deliveryIndex int
	messageID     core.MessageId
	guard         *DeliveryGuard
}

func (s *BrokerService) awaitDeliveryHandoff(
	ctx context.Context,
	fromSession core.SessionId,
	pending []pendingDeliveryHandoff,
	refreshed map[int]core.MessageRecord,
) error {
	if len(pending) == 0 {
		return nil
	}
	defer func() {
		for _, item := range pending {
			item.guard.Close()
		}
	}()

	timer := time.NewTimer(SendHandoffTimeout)
	defer timer.Stop()

	for len(pending) > 0 {
		// Subscribe to the current broadcast channel BEFORE checking storage so a
		// NotifyDelivery firing between Unlock and select cannot be missed.
		ch := pending[0].guard.NotifyCh()

		s.storeMu.Lock()
		remaining := pending[:0]
		for _, item := range pending {
			rec, err := s.store.GetMessage(fromSession, item.messageID)
			if err != nil {
				s.storeMu.Unlock()
				return wrapError(err)
			}
			if !rec.Status.IsPending() {
				refreshed[item.deliveryIndex] = rec
				item.guard.Close()
			} else {
				remaining = append(remaining, item)
			}
		}
		pending = remaining
		s.storeMu.Unlock()
		if len(pending) == 0 {
			return nil
		}

		select {
		case <-s.shutdownCtx.Done():
			return nil
		case <-ctx.Done():
			return nil
		case <-timer.C:
			return nil
		case <-ch:
		}
	}
	return nil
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

type replyOutcomeKind int

const (
	replyOutcomeNotRequested replyOutcomeKind = iota
	replyOutcomeReceived
	replyOutcomeTimedOut
	replyOutcomeCancelled
)

type replyWaitOutcome struct {
	kind  replyOutcomeKind
	reply *core.MessageRecord
}

func (s *BrokerService) awaitScopedReply(
	ctx context.Context,
	msg core.MessageRecord,
	waitDur *time.Duration,
	replyWaiter *ReplyWaiterGuard,
) (replyWaitOutcome, error) {
	if waitDur == nil || replyWaiter == nil {
		return replyWaitOutcome{kind: replyOutcomeNotRequested}, nil
	}

	timer := time.NewTimer(*waitDur)
	defer timer.Stop()
	heartbeat := time.NewTicker(waitHeartbeatInterval(s.sessionsConfig.TTLSeconds))
	defer heartbeat.Stop()

	var outcome replyWaitOutcome
	for {
		if s.IsShuttingDown() || ctx.Err() != nil || replyWaiter.IsCancelled() {
			outcome = replyWaitOutcome{kind: replyOutcomeCancelled}
			break
		}

		drainNow, err := s.clock.NowMs()
		if err != nil {
			replyWaiter.Close()
			return replyWaitOutcome{}, wrapError(err)
		}

		s.storeMu.Lock()
		if s.IsShuttingDown() || ctx.Err() != nil || replyWaiter.IsCancelled() {
			s.storeMu.Unlock()
			outcome = replyWaitOutcome{kind: replyOutcomeCancelled}
			break
		}
		claimed, err := s.store.DrainMatchingReply(
			msg.FromSession,
			msg.ToSession,
			msg.ThreadID,
			msg.CreatedAt,
			drainNow,
			s.redeliveryPolicy(),
		)
		s.storeMu.Unlock()
		if err != nil {
			replyWaiter.Close()
			return replyWaitOutcome{}, wrapError(err)
		}
		if claimed != nil {
			s.hub.NotifyDelivery(claimed.ToSession)
			s.emitDeliveredEvent(ctx, *claimed)
			s.maybePublishFederatedDeliveryReceipt(ctx, *claimed)
			outcome = replyWaitOutcome{kind: replyOutcomeReceived, reply: claimed}
			break
		}

		select {
		case <-s.shutdownCtx.Done():
			outcome = replyWaitOutcome{kind: replyOutcomeCancelled}
		case <-ctx.Done():
			outcome = replyWaitOutcome{kind: replyOutcomeCancelled}
		case <-replyWaiter.CancelCh():
			outcome = replyWaitOutcome{kind: replyOutcomeCancelled}
		case <-timer.C:
			outcome = replyWaitOutcome{kind: replyOutcomeTimedOut}
		case <-replyWaiter.NotifyCh():
			continue
		case <-heartbeat.C:
			continue
		}
		break
	}

	replyWaiter.Close()

	if outcome.kind != replyOutcomeReceived {
		anotherReplyWaiter := s.hub.NotifyReplyWaiters(msg.FromSession, msg.ToSession, msg.ThreadID)
		if !anotherReplyWaiter {
			s.hub.Notify(msg.FromSession)
			if s.channels.HasSubscriber(msg.FromSession) {
				expectedThread := core.NormalizeOptionalText(msg.ThreadID)
				peer := msg.ToSession
				s.storeMu.Lock()
				candidates, err := s.store.ListMessages(core.MessageHistoryQuery{
					CallerSession: msg.FromSession,
					Peer:          &peer,
					ThreadID:      expectedThread,
					Limit:         core.MaxHistoryLimit,
				})
				s.storeMu.Unlock()
				if err == nil {
					var unclaimed []core.MessageRecord
					for _, c := range candidates {
						if c.ToSession == msg.FromSession &&
							c.FromSession == msg.ToSession &&
							c.Status.IsPending() &&
							c.CreatedAt.Int64() >= msg.CreatedAt.Int64() {
							if expectedThread == nil {
								unclaimed = append(unclaimed, c)
							} else if norm := core.NormalizeOptionalText(c.ThreadID); norm != nil && *norm == *expectedThread {
								unclaimed = append(unclaimed, c)
							}
						}
					}
					slices.SortFunc(unclaimed, func(a, b core.MessageRecord) int {
						if a.ID.Int64() < b.ID.Int64() {
							return -1
						}
						if a.ID.Int64() > b.ID.Int64() {
							return 1
						}
						return 0
					})
					for _, u := range unclaimed {
						s.channels.PushMessage(ctx, u)
					}
				}
			}
		}
	}

	return outcome, nil
}

func (s *BrokerService) formatReplyOutcome(
	outcome replyWaitOutcome,
	echoRendered bool,
	outboundRendered *string,
	preserveReplyBody bool,
) (*WaitMessageItem, bool, *string, error) {
	switch outcome.kind {
	case replyOutcomeNotRequested:
		return nil, false, outboundRendered, nil
	case replyOutcomeTimedOut:
		return nil, true, outboundRendered, nil
	case replyOutcomeCancelled:
		return nil, false, outboundRendered, nil
	case replyOutcomeReceived:
		rec := *outcome.reply
		if echoRendered {
			replyNow, err := s.clock.NowMs()
			if err != nil {
				return nil, false, nil, wrapError(err)
			}
			replyCard := display.FormatInboundMessageWithStyle(rec, replyNow, s.display, display.MarkdownTarget(), nil)
			combined := replyCard
			if outboundRendered != nil {
				combined = *outboundRendered + "\n\n" + replyCard
			}
			var item WaitMessageItem
			if preserveReplyBody {
				item = WaitMessageItemWithBody(rec)
			} else {
				item = WaitMessageItemMetadataOnly(rec)
			}
			return &item, false, &combined, nil
		}
		item := WaitMessageItemWithBody(rec)
		return &item, false, nil, nil
	default:
		return nil, false, outboundRendered, nil
	}
}

func (s *BrokerService) sendFilteredMessage(
	ctx context.Context,
	fromSession core.SessionId,
	filter query.SessionSelector,
	minRecipients int,
	maxRecipients int,
	dryRun bool,
	threadID *string,
	body string,
	metadata map[string]string,
	requireAck bool,
	ackTimeoutSeconds *uint64,
	unreadAlertAt *core.TimestampMs,
	now core.TimestampMs,
) (query.CommandEnvelope[SendMessageResponse], error) {
	effectiveTTL := s.sessionsConfig.TTLSeconds
	if filter.TTLSeconds != nil {
		effectiveTTL = *filter.TTLSeconds
	}
	activeListeners := s.ActiveListeners()
	limit := query.MaxQueryLimit
	filterCopy := filter
	selectorQuery := query.Query{
		View:     query.QueryViewSessions,
		Sessions: &filterCopy,
		Limit:    &limit,
	}
	qctx := query.NewStorageQueryContext(now, s.sessionsConfig.TTLSeconds).
		WithCaller(&fromSession).
		WithDefaultExcludeSelf(true).
		WithActiveListeners(activeListeners)

	type enqueuedItem struct {
		msg           core.MessageRecord
		lastSeenAt    core.TimestampMs
		initialStatus core.RecipientStatus
		handoff       *pendingDeliveryHandoff
	}

	s.storeMu.Lock()
	resp, err := s.store.Query(selectorQuery, qctx)
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	matchedRows := resp.Sessions
	matchedIDs := make([]core.SessionId, len(matchedRows))
	for i, row := range matchedRows {
		matchedIDs[i] = row.SessionID
	}

	// Atomic broadcast ACL check BEFORE count guard, dry_run, or writes.
	if err := core.EvaluateBroadcastSend(s.policy, s.identityRoles, fromSession, matchedIDs); err != nil {
		s.storeMu.Unlock()
		env, bErr := s.eventBuilder.PolicyDenied(eventlog.PolicyDeniedData{
			Action:      "broadcast",
			FromSession: fromSession.String(),
			TargetKind:  "filter",
			ReasonCode:  "policy_denied",
			DeniedCount: max(len(matchedIDs), 1),
		})
		s.emitEnvelope(ctx, env, bErr)
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	if err := checkRecipientCountGuard(matchedIDs, minRecipients, maxRecipients); err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	var enqueued []enqueuedItem
	var dryRunAwareness *query.CallerAwareness
	var dryRunMut awarenessMutationEvents

	if dryRun {
		dryRunAwareness, dryRunMut, err = s.takeCallerAwarenessLocked(fromSession, now, activeListeners, true)
		if err != nil {
			s.storeMu.Unlock()
			return query.CommandEnvelope[SendMessageResponse]{}, err
		}
	} else {
		batchInputs := make([]core.SendMessageInput, len(matchedRows))
		for i, row := range matchedRows {
			batchInputs[i] = core.SendMessageInput{
				FromSession:       fromSession,
				ToSession:         row.SessionID,
				ThreadID:          threadID,
				Body:              body,
				Metadata:          metadata,
				RequireAck:        requireAck,
				AckTimeoutSeconds: ackTimeoutSeconds,
				UnreadAlertAt:     unreadAlertAt,
				Now:               now,
			}
		}
		storedBatch, batchErr := s.store.SendMessagesBatch(batchInputs)
		if batchErr != nil {
			s.storeMu.Unlock()
			return query.CommandEnvelope[SendMessageResponse]{}, wrapError(batchErr)
		}
		enqueued = make([]enqueuedItem, len(storedBatch))
		for i, st := range storedBatch {
			var handoff *pendingDeliveryHandoff
			if s.hub.HasMatchingWaiter(st.Message.ToSession, st.Message.FromSession, st.Message.ThreadID) {
				handoff = &pendingDeliveryHandoff{
					deliveryIndex: i,
					messageID:     st.Message.ID,
					guard:         s.hub.SubscribeDelivery(st.Message.ToSession),
				}
			}
			enqueued[i] = enqueuedItem{
				msg:           st.Message,
				lastSeenAt:    matchedRows[i].LastSeenAt,
				initialStatus: matchedRows[i].Status,
				handoff:       handoff,
			}
		}
	}
	s.storeMu.Unlock()

	echoRendered, err := s.echoRenderedFor(&fromSession)
	if err != nil {
		for _, item := range enqueued {
			if item.handoff != nil {
				item.handoff.guard.Close()
			}
		}
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	count := len(matchedIDs)
	if dryRun {
		s.emitAwarenessEvents(ctx, fromSession, dryRunMut)
		var rendered *string
		if echoRendered {
			items := make([]display.MultiRecipientItem, len(matchedIDs))
			for i, id := range matchedIDs {
				items[i] = display.MultiRecipientItem{SessionID: id.String()}
			}
			card := display.BuildMultiMessageCard(display.MultiMessageCard{
				Prefix:     s.display.OutboundPrefix,
				Recipients: items,
				ThreadID:   threadID,
				DryRun:     true,
			}, s.display)
			r := display.RenderMarkdown(card, s.display, nil)
			rendered = &r
		}
		rendered = s.attachAwarenessFooter(rendered, dryRunAwareness)
		return query.NewCommandEnvelopeWithAwareness(
			SendMessageResponse{
				MatchedSessions: matchedIDs,
				RecipientsCount: &count,
				DryRun:          true,
				EchoRendered:    echoRendered,
				Rendered:        rendered,
			},
			dryRunAwareness,
		), nil
	}

	deliveries := make([]RecipientDelivery, 0, len(enqueued))
	var pendingHandoffs []pendingDeliveryHandoff
	var warnings []string

	for _, item := range enqueued {
		sentEnv, sentErr := s.eventBuilder.MessageSent(eventlog.MessageSentInput{
			MessageID:         item.msg.ID.Int64(),
			FromSession:       item.msg.FromSession.String(),
			ToSession:         item.msg.ToSession.String(),
			ThreadID:          cloneStrPtr(item.msg.ThreadID),
			RequireAck:        item.msg.RequireAck,
			AckTimeoutSeconds: cloneUint64Ptr(item.msg.AckTimeoutSeconds),
			Deduplicated:      false,
			Body:              item.msg.Body,
		})
		s.emitEnvelope(ctx, sentEnv, sentErr)

		arrival := s.notifyLocalArrival(ctx, item.msg, LocalArrivalContext{
			Deduplicated:           false,
			HadMatchingWaiter:      item.handoff != nil,
			RecipientLastSeenAt:    item.lastSeenAt,
			RecipientExitedOrStale: item.initialStatus == core.RecipientStatusStale,
			EffectiveTTLSeconds:    effectiveTTL,
			Now:                    now,
		})
		if item.handoff != nil {
			if arrival.WokeWaiter() {
				pendingHandoffs = append(pendingHandoffs, *item.handoff)
			} else {
				item.handoff.guard.Close()
			}
		}
		warning := display.FormatRecipientWarning(item.msg.ToSession.String(), arrival.RecipientStatus, item.lastSeenAt, now, s.display)
		if warning != nil {
			warnings = append(warnings, *warning)
		}
		deliveries = append(deliveries, RecipientDelivery{
			Message:                SentMessageSummaryFromRecord(item.msg),
			PushedViaClaudeChannel: arrival.PushedViaClaudeChannel(),
			RecipientStatus:        arrival.RecipientStatus,
			RecipientLastSeenAt:    item.lastSeenAt,
			RecipientWarning:       warning,
		})
	}

	if len(pendingHandoffs) > 0 {
		refreshed := make(map[int]core.MessageRecord, len(pendingHandoffs))
		if err := s.awaitDeliveryHandoff(ctx, fromSession, pendingHandoffs, refreshed); err != nil {
			return query.CommandEnvelope[SendMessageResponse]{}, err
		}
		for idx, rec := range refreshed {
			if idx >= 0 && idx < len(deliveries) {
				deliveries[idx].Message = SentMessageSummaryFromRecord(rec)
			}
		}
	}

	cancelled := ctx.Err() != nil || s.IsShuttingDown()
	awarenessNow, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}
	var awareness *query.CallerAwareness
	if !cancelled {
		activeListeners := s.ActiveListeners()
		s.storeMu.Lock()
		for i := range deliveries {
			if deliveries[i].Message.State == core.DeliveryStatePending {
				if rec, getErr := s.store.GetMessage(fromSession, deliveries[i].Message.ID); getErr == nil {
					deliveries[i].Message = SentMessageSummaryFromRecord(rec)
				}
			}
		}
		var mut awarenessMutationEvents
		awareness, mut, err = s.takeCallerAwarenessLocked(fromSession, awarenessNow, activeListeners, true)
		s.storeMu.Unlock()
		if err != nil {
			return query.CommandEnvelope[SendMessageResponse]{}, err
		}
		s.emitAwarenessEvents(ctx, fromSession, mut)
	}

	var rendered *string
	if echoRendered {
		items := make([]display.MultiRecipientItem, len(deliveries))
		for i, d := range deliveries {
			id := d.Message.ID.Int64()
			items[i] = display.MultiRecipientItem{
				SessionID: d.Message.ToSession.String(),
				MessageID: &id,
			}
		}
		card := display.BuildMultiMessageCard(display.MultiMessageCard{
			Prefix:     s.display.OutboundPrefix,
			Recipients: items,
			ThreadID:   threadID,
		}, s.display)
		base := display.RenderMarkdown(card, s.display, nil)
		if len(warnings) > 0 {
			base = base + "\n\n" + strings.Join(warnings, "\n")
		}
		rendered = &base
	}
	rendered = s.attachAwarenessFooter(rendered, awareness)

	return query.NewCommandEnvelopeWithAwareness(
		SendMessageResponse{
			Deliveries:      deliveries,
			MatchedSessions: matchedIDs,
			RecipientsCount: &count,
			DryRun:          false,
			EchoRendered:    echoRendered,
			Rendered:        rendered,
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
	var prevState core.DeliveryState = core.DeliveryStatePending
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

func (s *BrokerService) emitDeliveredEvent(ctx context.Context, msg core.MessageRecord) {
	if msg.DeliveryAttempts > 1 {
		env, err := s.eventBuilder.MessageRedelivered(eventlog.MessageRedeliveredData{
			MessageID:       msg.ID.Int64(),
			FromSession:     msg.FromSession.String(),
			ToSession:       msg.ToSession.String(),
			ThreadID:        cloneStrPtr(msg.ThreadID),
			DeliveryAttempt: msg.DeliveryAttempts,
			Reason:          "ack_timeout",
		})
		s.emitEnvelope(ctx, env, err)
		return
	}
	env, err := s.eventBuilder.MessageDelivered(eventlog.MessageDeliveredData{
		MessageID:       msg.ID.Int64(),
		FromSession:     msg.FromSession.String(),
		ToSession:       msg.ToSession.String(),
		ThreadID:        cloneStrPtr(msg.ThreadID),
		DeliveryAttempt: msg.DeliveryAttempts,
		RequireAck:      msg.RequireAck,
	})
	s.emitEnvelope(ctx, env, err)
}

// Keep storage import referenced when needed in future extensions.
var _ storage.BrokerStore = nil
