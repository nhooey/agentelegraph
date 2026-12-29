package broker

import (
	"context"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
)

// ValidateMessageBodyScope rejects message-body queries whose explicit from_session / to_session
// filters exclude caller from participating on either side.
func ValidateMessageBodyScope(q query.Query, caller core.SessionId) error {
	if !q.EffectiveIncludeBody() || q.Messages == nil {
		return nil
	}
	f := q.Messages
	fromAllows := f.FromSession == nil || core.GlobMatch(*f.FromSession, caller.String())
	toAllows := f.ToSession == nil || core.GlobMatch(*f.ToSession, caller.String())
	if !fromAllows && !toAllows {
		return newForbiddenBodyScopeError(caller)
	}
	return nil
}

type awarenessMutationEvents struct {
	surfacedIDs []int64
	oldestAgeMs uint64
	pendingCnt  int
	resolved    []query.ResolvedOutboundSummary
}

func (s *BrokerService) awarenessEnabled() bool {
	return s.display.OutboundUnreadFooter || s.display.InboundUnreadFooter
}

func (s *BrokerService) readRawCallerAwarenessLocked(
	caller core.SessionId,
	now core.TimestampMs,
) (query.RawCallerAwareness, *int, error) {
	if !s.awarenessEnabled() {
		return query.RawCallerAwareness{}, nil, nil
	}
	maxItems := 0
	if s.display.OutboundUnreadFooter {
		maxItems = s.display.OutboundUnreadMaxItems
	}
	req := query.CallerAwarenessRequest{
		SessionID:         caller,
		Now:               now,
		SessionTTLSeconds: s.sessionsConfig.TTLSeconds,
		MinAgeSeconds:     0,
		MaxItems:          maxItems,
		Order:             query.CallerAwarenessOldestFirst,
	}
	raw, err := s.store.CallerAwareness(req)
	if err != nil {
		return query.RawCallerAwareness{}, nil, wrapError(err)
	}

	var agedTotal *int
	if s.display.OutboundUnreadFooter &&
		s.display.OutboundUnreadMinAgeSeconds > 0 &&
		raw.PendingOutboundTotal > len(raw.PendingOutbound) &&
		len(raw.PendingOutbound) > 0 &&
		raw.PendingOutbound[len(raw.PendingOutbound)-1].AgeSeconds >= s.display.OutboundUnreadMinAgeSeconds {
		agedReq := req
		agedReq.MinAgeSeconds = s.display.OutboundUnreadMinAgeSeconds
		agedReq.MaxItems = 1
		aged, agedErr := s.store.CallerAwareness(agedReq)
		if agedErr != nil {
			return query.RawCallerAwareness{}, nil, wrapError(agedErr)
		}
		if aged.PendingOutboundTotal < raw.PendingOutboundTotal {
			v := aged.PendingOutboundTotal
			agedTotal = &v
		}
	}
	return raw, agedTotal, nil
}

func (s *BrokerService) computeCallerAwarenessLocked(
	caller core.SessionId,
	now core.TimestampMs,
	activeListeners map[core.SessionId]struct{},
) (*query.CallerAwareness, error) {
	if !s.awarenessEnabled() {
		return nil, nil
	}
	raw, agedTotal, err := s.readRawCallerAwarenessLocked(caller, now)
	if err != nil {
		return nil, err
	}
	return query.ProjectCallerAwareness(
		raw,
		agedTotal,
		nil,
		now,
		activeListeners,
		s.display.OutboundUnreadFooter,
		s.display.InboundUnreadFooter,
	), nil
}

func (s *BrokerService) takeCallerAwarenessLocked(
	caller core.SessionId,
	now core.TimestampMs,
	activeListeners map[core.SessionId]struct{},
	markSurfaced bool,
) (*query.CallerAwareness, awarenessMutationEvents, error) {
	raw, agedTotal, err := s.readRawCallerAwarenessLocked(caller, now)
	if err != nil {
		return nil, awarenessMutationEvents{}, err
	}
	unsurfaced := make(map[core.MessageId]uint64)
	for _, item := range raw.PendingOutbound {
		if item.UnreadSurfacedAt == nil {
			unsurfaced[item.MessageID] = core.ElapsedMsSince(now, item.CreatedAt)
		}
	}
	resolved, err := s.store.ClaimResolvedOutboundUnreads(caller, now)
	if err != nil {
		return nil, awarenessMutationEvents{}, wrapError(err)
	}

	awareness := query.ProjectCallerAwareness(
		raw,
		agedTotal,
		resolved,
		now,
		activeListeners,
		s.display.OutboundUnreadFooter,
		s.display.InboundUnreadFooter,
	)

	var mutEvents awarenessMutationEvents
	if len(resolved) > 0 {
		mutEvents.resolved = resolved
	}

	if markSurfaced && len(unsurfaced) > 0 && awareness != nil {
		if footer := display.BuildCallerAwarenessFooter(*awareness, s.display); footer != nil && footer.Outbound != nil {
			var newlySurfaced []core.MessageId
			var surfacedInt64 []int64
			var oldestAge uint64
			for _, item := range footer.Outbound.Items {
				if ageMs, ok := unsurfaced[item.MessageID]; ok {
					newlySurfaced = append(newlySurfaced, item.MessageID)
					surfacedInt64 = append(surfacedInt64, item.MessageID.Int64())
					if ageMs > oldestAge {
						oldestAge = ageMs
					}
				}
			}
			if len(newlySurfaced) > 0 {
				if _, err := s.store.MarkOutboundUnreadSurfaced(caller, newlySurfaced, now); err != nil {
					return nil, awarenessMutationEvents{}, wrapError(err)
				}
				mutEvents.surfacedIDs = surfacedInt64
				mutEvents.oldestAgeMs = oldestAge
				mutEvents.pendingCnt = awareness.PendingOutboundTotal
			}
		}
	}

	return awareness, mutEvents, nil
}

func (s *BrokerService) emitAwarenessEvents(ctx context.Context, caller core.SessionId, mut awarenessMutationEvents) {
	if len(mut.surfacedIDs) > 0 {
		env, err := s.eventBuilder.AwarenessOutboundSurfaced(eventlog.AwarenessOutboundSurfacedData{
			CallerSession:      caller.String(),
			PendingCount:       mut.pendingCnt,
			SurfacedMessageIDs: mut.surfacedIDs,
			OldestAgeMs:        mut.oldestAgeMs,
		})
		s.emitEnvelope(ctx, env, err)
	}
	for _, r := range mut.resolved {
		env, err := s.eventBuilder.AwarenessOutboundResolved(eventlog.AwarenessOutboundResolvedData{
			CallerSession: caller.String(),
			MessageID:     r.MessageID.Int64(),
			ToSession:     r.ToSession.String(),
			Resolution:    string(r.State),
		})
		s.emitEnvelope(ctx, env, err)
	}
}

func (s *BrokerService) takeCallerAwareness(
	ctx context.Context,
	caller core.SessionId,
	now core.TimestampMs,
	markSurfaced bool,
) (*query.CallerAwareness, error) {
	activeListeners := s.ActiveListeners()
	s.storeMu.Lock()
	awareness, mut, err := s.takeCallerAwarenessLocked(caller, now, activeListeners, markSurfaced)
	s.storeMu.Unlock()
	if err != nil {
		return nil, err
	}
	s.emitAwarenessEvents(ctx, caller, mut)
	return awareness, nil
}

// ComputeCallerAwareness computes a strictly read-only bounded CallerAwareness snapshot.
func (s *BrokerService) ComputeCallerAwareness(caller core.SessionId, now core.TimestampMs) (*query.CallerAwareness, error) {
	if !s.awarenessEnabled() {
		return nil, nil
	}
	activeListeners := s.ActiveListeners()
	s.storeMu.Lock()
	awareness, err := s.computeCallerAwarenessLocked(caller, now, activeListeners)
	s.storeMu.Unlock()
	return awareness, err
}

func (s *BrokerService) attachAwarenessFooter(rendered *string, awareness *query.CallerAwareness) *string {
	if rendered == nil {
		return nil
	}
	out := display.AppendAwarenessFooter(*rendered, awareness, s.display)
	return &out
}

// Query executes a non-destructive uniform read Query across sessions, messages, threads,
// or summary buckets, attaching optional piggybacked CallerAwareness when callerSession is known.
func (s *BrokerService) Query(
	ctx context.Context,
	q query.Query,
	callerSession *core.SessionId,
) (query.CommandEnvelope[query.QueryResponse], error) {
	return s.QueryWithAwarenessMode(ctx, q, callerSession, true)
}

// QueryWithAwarenessMode executes Query with explicit awareness consumption control.
func (s *BrokerService) QueryWithAwarenessMode(
	ctx context.Context,
	q query.Query,
	callerSession *core.SessionId,
	consumeAwareness bool,
) (query.CommandEnvelope[query.QueryResponse], error) {
	if err := q.Validate(); err != nil {
		return query.CommandEnvelope[query.QueryResponse]{}, wrapError(err)
	}
	if q.EffectiveIncludeBody() {
		if callerSession == nil {
			return query.CommandEnvelope[query.QueryResponse]{}, newSessionNotBoundError()
		}
		if err := ValidateMessageBodyScope(q, *callerSession); err != nil {
			return query.CommandEnvelope[query.QueryResponse]{}, err
		}
	}

	now, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[query.QueryResponse]{}, wrapError(err)
	}
	activeListeners := s.ActiveListeners()
	qctx := query.NewStorageQueryContext(now, s.sessionsConfig.TTLSeconds).
		WithCaller(callerSession).
		WithDefaultExcludeSelf(false).
		WithActiveListeners(activeListeners)

	s.storeMu.Lock()
	resp, err := s.store.Query(q, qctx)
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[query.QueryResponse]{}, wrapError(err)
	}
	var awareness *query.CallerAwareness
	var mut awarenessMutationEvents
	if callerSession != nil {
		if consumeAwareness {
			awareness, mut, err = s.takeCallerAwarenessLocked(*callerSession, now, activeListeners, true)
		} else {
			awareness, err = s.computeCallerAwarenessLocked(*callerSession, now, activeListeners)
		}
		if err != nil {
			s.storeMu.Unlock()
			return query.CommandEnvelope[query.QueryResponse]{}, err
		}
	}
	s.storeMu.Unlock()

	if callerSession != nil {
		s.emitAwarenessEvents(ctx, *callerSession, mut)
	}
	return query.NewCommandEnvelopeWithAwareness(resp, awareness), nil
}
