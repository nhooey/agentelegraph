package broker

import (
	"context"
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
)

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
