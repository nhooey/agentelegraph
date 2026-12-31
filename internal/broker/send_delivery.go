package broker

import (
	"context"
	"slices"
	"time"

	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/eventlog"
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
